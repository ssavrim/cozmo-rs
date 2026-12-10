//! Bounded robot tools and MCP 2025-11-25 JSON-RPC over stdio.
use crate::{
    Client, Error, Result,
    anim::PreprocessedClip,
    anim_controller::LEAD_FRAMES,
    lights::Color,
    protocol::{AnimBody, Message, TurnInPlaceAtAngularSpeed},
    robot::status,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::BufRead,
    path::PathBuf,
    time::{Duration, Instant},
};
/// Heading that the robot still turns after the stop of a turn at 60 degrees per second, in radians
/// (5.5 degrees). It depends on the speed and on the floor.
const TURN_COAST_RAD: f64 = 0.096;
/// Time allowed to a turn beyond its angle divided by its speed, for the acceleration.
const TURN_MARGIN_SECONDS: f64 = 1.5;
/// What the wheels do during a movement.
#[derive(Clone, Copy)]
enum Movement {
    /// Wheel speeds in mm/s.
    Wheels(f64, f64),
    /// Turn on the spot at `speed` radians per second until the heading has changed by `angle` radians.
    Turn { angle: f64, speed: f64 },
}
/// Animation tracks that drive the wheels.
const WHEEL_TRACKS: [&str; 2] = ["BodyMotionKeyFrame", "TurnToRecordedHeadingKeyFrame"];
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_drive_mm: f64,
    pub max_speed_mmps: f64,
    pub default_speed_mmps: f64,
    pub max_turn_deg: f64,
    pub turn_speed_dps: f64,
    pub max_seconds: f64,
    /// Extra time for animation scheduling and the completion report, in seconds.
    pub animation_seconds: f64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_drive_mm: 200.,
            max_speed_mmps: 60.,
            default_speed_mmps: 40.,
            max_turn_deg: 180.,
            turn_speed_dps: 60.,
            max_seconds: 6.,
            animation_seconds: 2.,
        }
    }
}
impl Limits {
    fn validate(&self) -> Result<Duration> {
        for (name, value) in [
            ("max_drive_mm", self.max_drive_mm),
            ("max_turn_deg", self.max_turn_deg),
            ("max_seconds", self.max_seconds),
            ("animation_seconds", self.animation_seconds),
        ] {
            if !value.is_finite() || value < 0. {
                return Err(Error::Detail(format!(
                    "{name} must be finite and nonnegative"
                )));
            }
        }
        for (name, value) in [
            ("max_speed_mmps", self.max_speed_mmps),
            ("default_speed_mmps", self.default_speed_mmps),
            ("turn_speed_dps", self.turn_speed_dps),
        ] {
            if !value.is_finite() || value <= 0. {
                return Err(Error::Detail(format!("{name} must be finite and positive")));
            }
        }
        Duration::try_from_secs_f64(self.animation_seconds)
            .map_err(|_| Error::Invalid("animation_seconds is too large"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnimationDirection {
    Forward,
    Reverse,
    Still,
}

#[derive(Default)]
struct AnimationWheelGuard {
    directions: BTreeMap<i64, AnimationDirection>,
}

impl AnimationWheelGuard {
    fn new(clip: &PreprocessedClip) -> Result<Self> {
        let start = clip.keyframes.keys().next().copied().unwrap_or(0);
        let mut guard = Self::default();
        for (&time, packets) in &clip.keyframes {
            for packet in packets.iter().filter(|p| p.id == AnimBody::ID) {
                let body = packet.parse::<AnimBody>()?;
                // Match the scheduler's rounding and last body command per frame.
                // Frame zero starts the stream, and keyframes begin at frame one.
                let frame = 1 + (f64::from(time - start) * 30. / 1000.).round_ties_even() as i64;
                let direction = if body.speed == 0 || body.curvature_radius_mm == 0 {
                    AnimationDirection::Still
                } else if body.speed < 0 {
                    AnimationDirection::Reverse
                } else {
                    AnimationDirection::Forward
                };
                guard.directions.insert(frame, direction);
            }
        }
        Ok(guard)
    }

    fn stop_reason(&self, client: &Client, start_frame: i64) -> Option<&'static str> {
        let s = client.robot_state.as_ref()?;
        let (x, y, heading) = (s.pose_x as f64, s.pose_y as f64, s.pose_angle_rad as f64);
        let origin = s.pose_origin_id;
        let now = client.now();
        let table = &client.table_memory;
        if !table.can_turn(x, y, origin, now) {
            return Some("known edge");
        }

        // Check the next command before polling can send it, as well as commands
        // still buffered on the robot. Wheel telemetry covers motion still in progress.
        let next = client.animation.frames_sent - start_frame;
        let lead = client
            .animation
            .lead()
            .unwrap_or(LEAD_FRAMES)
            .max(LEAD_FRAMES);
        let first = next.saturating_sub(lead);
        let active = self.directions.range(..first).next_back().map(|(_, d)| d);
        let moving = |direction| {
            active == Some(&direction)
                || self
                    .directions
                    .range(first..=next)
                    .any(|(_, &d)| d == direction)
        };
        let wheel_speed = f64::from(s.lwheel_speed_mmps) + f64::from(s.rwheel_speed_mmps);
        // Keep clearance for roughly the distance a 220 mm/s animation body command
        // can cover during the normal frame lead, in addition to the edge margin.
        const FORWARD_CLEARANCE_MM: f64 = 60.;
        if (wheel_speed > 0. || moving(AnimationDirection::Forward))
            && table.clear_ahead(x, y, heading, origin, now, FORWARD_CLEARANCE_MM, 10.)
                < FORWARD_CLEARANCE_MM
        {
            return Some("known edge");
        }
        if (wheel_speed < 0. || moving(AnimationDirection::Reverse))
            && table.backup_room(x, y, heading, origin, 15., 5., 10.) < 10.
        {
            return Some("unknown floor");
        }
        None
    }
}

/// Give the scheduler room to start and end the stream on 30 Hz frame boundaries.
const ANIMATION_FRAMING: Duration = Duration::from_millis(100);

/// Cancellation recorded by the stdio reader thread, in stream order.
///
/// Every request line gets a sequence number. A `stop` call cancels every movement whose
/// request came before it in the stream, and a `notifications/cancelled` cancels the one
/// request it names. Movements requested after the stop are unaffected, however long they
/// sat in the queue, and a stop can never be delayed behind queued requests: the reader
/// records it as soon as the line is read.
#[derive(Default)]
struct CancelState {
    stop_before: std::sync::atomic::AtomicU64,
    cancelled_requests: std::sync::Mutex<BTreeSet<u64>>,
}
impl CancelState {
    fn request_stop_before(&self, sequence: u64) {
        self.stop_before
            .fetch_max(sequence, std::sync::atomic::Ordering::SeqCst);
    }
    fn cancel_request(&self, sequence: u64) {
        let mut cancelled = self
            .cancelled_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cancelled.insert(sequence);
        // A cancellation for a request that already finished is never forgotten by the
        // handler: keep the set bounded anyway.
        if cancelled.len() > 4096 {
            cancelled.retain(|seq| *seq + 1024 >= sequence);
        }
    }
    fn is_cancelled(&self, sequence: u64) -> bool {
        sequence < self.stop_before.load(std::sync::atomic::Ordering::SeqCst)
            || self
                .cancelled_requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&sequence)
    }
    fn forget(&self, sequence: u64) {
        self.cancelled_requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&sequence);
    }
}
/// Whether the request `sequence` must stop now. The plain flag is the direct, in-process
/// stop: it is cleared when observed, so it cancels one movement, not the next.
fn stop_requested(
    flag: &std::sync::atomic::AtomicBool,
    state: &CancelState,
    sequence: u64,
) -> bool {
    flag.swap(false, std::sync::atomic::Ordering::SeqCst)
        || state.is_cancelled(sequence)
        || crate::run::shutdown_requested()
}
pub struct RobotController {
    pub client: Option<Client>,
    pub address: String,
    pub allow_drive: bool,
    pub edge_guard: bool,
    pub limits: Limits,
    pub resources: PathBuf,
    pub cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    cancel_state: std::sync::Arc<CancelState>,
    /// Sequence number of the stdio request being handled; `u64::MAX` for direct calls, which
    /// no stream stop can predate.
    current_request: u64,
}
fn color(name: &str) -> Result<Color> {
    match name.to_ascii_lowercase().as_str() {
        "off" => Ok(Color::OFF),
        "red" => Ok(Color::RED),
        "green" => Ok(Color::GREEN),
        "blue" => Ok(Color::BLUE),
        "white" => Ok(Color::WHITE),
        _ => Err(Error::Invalid("color; use off, red, green, blue or white")),
    }
}
fn finite(v: &Value, key: &str) -> Result<f64> {
    v[key]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| Error::Detail(format!("{key} must be a finite number")))
}
impl RobotController {
    pub fn new(address: String, allow_drive: bool) -> Self {
        Self {
            client: None,
            address,
            allow_drive,
            edge_guard: true,
            limits: Limits::default(),
            resources: crate::resources::resource_root(),
            cancelled: Default::default(),
            cancel_state: Default::default(),
            current_request: u64::MAX,
        }
    }
    fn client(&mut self) -> Result<&mut Client> {
        self.client.as_mut().ok_or(Error::Disconnected)
    }
    pub fn connect(&mut self) -> Result<Value> {
        if self.client.is_none() {
            let flag = self.cancelled.clone();
            let state = self.cancel_state.clone();
            let request = self.current_request;
            self.client = Some(Client::connect_cancellable(
                self.address.as_str(),
                Duration::from_secs(5),
                &mut || stop_requested(&flag, &state, request),
            )?);
        }
        self.status()
    }
    pub fn disconnect(&mut self) -> Result<Value> {
        if let Some(mut client) = self.client.take() {
            client.disconnect()?;
        }
        Ok(json!({"connected":false}))
    }
    pub fn status(&mut self) -> Result<Value> {
        let allow = self.allow_drive;
        let edge_guard = self.edge_guard;
        let client = self.client()?;
        let s = client
            .robot_state
            .as_ref()
            .ok_or(Error::Invalid("robot state"))?;
        let known_edges = client
            .table_memory
            .edges
            .iter()
            .filter(|e| {
                client.table_memory.origin == Some(s.pose_origin_id)
                    && client.now() - e.seen <= 1800.
            })
            .count();
        let backup = client.table_memory.backup_room(
            s.pose_x as f64,
            s.pose_y as f64,
            s.pose_angle_rad as f64,
            s.pose_origin_id,
            100.,
            5.,
            10.,
        );
        Ok(
            json!({"connected":true,"battery_percent":crate::sensors::estimate_battery_percent(s.battery_voltage as f64),"battery_volts":s.battery_voltage,"on_charger":s.status&status::IS_ON_CHARGER!=0,"charging":s.status&status::IS_CHARGING!=0,"picked_up":s.status&status::IS_PICKED_UP!=0,"cliff_detected":s.status&status::CLIFF_DETECTED!=0,"moving":s.status&status::IS_MOVING!=0,"head_angle_deg":s.head_angle_rad.to_degrees(),"pose_mm_deg":[s.pose_x,s.pose_y,s.pose_angle_rad.to_degrees()],"drive_allowed":allow,"edge_guard":edge_guard,"known_edges":known_edges,"backup_room_mm":backup,"cubes_available":client.available_objects.values().filter(|o|(1..=3).contains(&o.object_type.0)).map(|o|format!("0x{:08x}",o.factory_id)).collect::<Vec<_>>(),"cubes_connected":client.connected_objects.keys().collect::<Vec<_>>()}),
        )
    }
    fn check_can_drive(&self, backing: bool) -> Result<()> {
        if !self.allow_drive {
            return Err(Error::Invalid("wheels disabled; start with --allow-drive"));
        }
        let client = self.client.as_ref().ok_or(Error::Disconnected)?;
        let flags = client
            .robot_state
            .as_ref()
            .ok_or(Error::Invalid("missing robot state"))?
            .status;
        if client
            .state_age()
            .is_none_or(|age| age > Duration::from_millis(500))
        {
            return Err(Error::Invalid("stale robot state"));
        }
        if flags & (status::IS_PICKED_UP | status::IS_FALLING) != 0 {
            return Err(Error::Invalid("robot picked up or falling"));
        }
        if flags & status::CLIFF_DETECTED != 0 && !(backing && self.edge_guard) {
            return Err(Error::Invalid("cliff detected"));
        }
        Ok(())
    }
    fn run_wheels(&mut self, movement: Movement, seconds: f64, mut result: Value) -> Result<Value> {
        let backing = matches!(movement, Movement::Wheels(left, right) if left < 0. && right < 0.);
        self.check_can_drive(backing)?;
        let seconds = seconds.min(self.limits.max_seconds);
        let edge_guard = self.edge_guard;
        let cancel = self.cancelled.clone();
        let cancel_state = self.cancel_state.clone();
        let request = self.current_request;
        if stop_requested(&cancel, &cancel_state, request) {
            result["stopped_by"] = json!("stop");
            result["seconds"] = json!(0);
            return Ok(result);
        }
        let client = self.client()?;
        let mut heading = client
            .robot_state
            .as_ref()
            .ok_or(Error::Invalid("missing robot state"))?
            .pose_angle_rad as f64;
        let mut turned = 0f64;
        match movement {
            Movement::Wheels(left, right) => client.drive_wheels(left as f32, right as f32)?,
            Movement::Turn { angle, speed } => client.send(&TurnInPlaceAtAngularSpeed {
                speed_rad_per_sec: speed.copysign(angle) as f32,
                accel_rad_per_sec2: 10.,
            })?,
        }
        let mut reached = false;
        let start = Instant::now();
        let mut stopped_by = None;
        let outcome = (|| {
            while start.elapsed().as_secs_f64() < seconds {
                client.poll(Duration::from_millis(20))?;
                let s = client
                    .robot_state
                    .as_ref()
                    .ok_or(Error::Invalid("missing robot state"))?;
                if let Movement::Turn { angle, .. } = movement {
                    use std::f64::consts::{PI, TAU};
                    let new = s.pose_angle_rad as f64;
                    turned += (new - heading + PI).rem_euclid(TAU) - PI;
                    heading = new;
                    reached = turned * angle.signum()
                        >= angle.abs() - TURN_COAST_RAD.min(angle.abs() / 2.);
                }
                stopped_by = if stop_requested(&cancel, &cancel_state, request) {
                    Some("stop")
                } else if client
                    .state_age()
                    .is_none_or(|age| age > Duration::from_millis(500))
                {
                    Some("stale state")
                } else if s.status & status::IS_PICKED_UP != 0 {
                    Some("picked up")
                } else if s.status & status::IS_FALLING != 0 {
                    Some("falling")
                } else if s.status & status::CLIFF_DETECTED != 0 && !(backing && edge_guard) {
                    Some("cliff")
                } else if backing
                    && edge_guard
                    && client.table_memory.backup_room(
                        s.pose_x as f64,
                        s.pose_y as f64,
                        s.pose_angle_rad as f64,
                        s.pose_origin_id,
                        15.,
                        5.,
                        10.,
                    ) < 10.
                {
                    Some("unknown floor")
                } else {
                    None
                };
                if stopped_by.is_some() || reached {
                    break;
                }
            }
            Ok(())
        })();
        let stop = client.stop_all_motors_retry(Duration::from_millis(500));
        let flush = client.connection_flush(Duration::from_millis(500));
        outcome.and(stop).and(flush)?;
        result["seconds"] = json!(seconds);
        if matches!(movement, Movement::Turn { .. }) {
            // Let the robot come to rest, then report how far it has turned.
            client.wait(Duration::from_millis(300))?;
            if let Some(s) = client.robot_state.as_ref() {
                use std::f64::consts::{PI, TAU};
                turned += (s.pose_angle_rad as f64 - heading + PI).rem_euclid(TAU) - PI;
            }
            result["seconds"] = json!(start.elapsed().as_secs_f64());
            result["turned_deg"] = json!(turned.to_degrees());
            if !reached && stopped_by.is_none() {
                stopped_by = Some("time");
            }
        }
        result["stopped_by"] = json!(stopped_by);
        Ok(result)
    }
    pub fn drive(&mut self, mut distance: f64, speed: Option<f64>) -> Result<Value> {
        self.limits.validate()?;
        if !distance.is_finite() || speed.is_some_and(|s| !s.is_finite()) {
            return Err(Error::Invalid("drive values"));
        }
        let speed = speed
            .unwrap_or(self.limits.default_speed_mmps)
            .abs()
            .min(self.limits.max_speed_mmps);
        if speed <= 0. {
            return Err(Error::Invalid("zero drive speed"));
        }
        distance = distance.clamp(-self.limits.max_drive_mm, self.limits.max_drive_mm);
        self.check_can_drive(distance < 0.)?;
        let mut limited = None;
        // The wheels run max_seconds at most: the distance is what they cover in that time.
        let reach = speed * self.limits.max_seconds;
        if distance.abs() > reach {
            distance = reach.copysign(distance);
            limited = Some("time");
        }
        if self.edge_guard && distance != 0. {
            let c = self.client()?;
            let s = c.robot_state.as_ref().unwrap();
            if distance < 0. {
                let room = c.table_memory.backup_room(
                    s.pose_x as f64,
                    s.pose_y as f64,
                    s.pose_angle_rad as f64,
                    s.pose_origin_id,
                    -distance,
                    5.,
                    10.,
                );
                if room < 10. {
                    return Err(Error::Invalid("unknown floor behind robot"));
                }
                if room < -distance {
                    distance = -room;
                    limited = Some("known floor");
                }
            } else {
                let ahead = c.table_memory.clear_ahead(
                    s.pose_x as f64,
                    s.pose_y as f64,
                    s.pose_angle_rad as f64,
                    s.pose_origin_id,
                    c.now(),
                    distance,
                    10.,
                );
                if ahead < 10. {
                    return Err(Error::Invalid("known edge ahead"));
                }
                if ahead < distance {
                    distance = ahead;
                    limited = Some("known edge");
                }
            }
        }
        let seconds = distance.abs() / speed;
        let mut result = json!({"distance_mm":distance,"speed_mmps":speed});
        if let Some(limited) = limited {
            result["limited_by"] = json!(limited);
        }
        let wheel = distance.signum() * speed;
        self.run_wheels(Movement::Wheels(wheel, wheel), seconds, result)
    }
    pub fn turn(&mut self, angle: f64) -> Result<Value> {
        self.limits.validate()?;
        if !angle.is_finite() {
            return Err(Error::Invalid("turn angle"));
        }
        let mut angle = angle.clamp(-self.limits.max_turn_deg, self.limits.max_turn_deg);
        self.check_can_drive(false)?;
        if self.edge_guard && angle != 0. {
            let c = self.client()?;
            let s = c.robot_state.as_ref().unwrap();
            if !c
                .table_memory
                .can_turn(s.pose_x as f64, s.pose_y as f64, s.pose_origin_id, c.now())
            {
                return Err(Error::Invalid("known edge too close to turn"));
            }
        }
        if angle == 0. {
            return Ok(json!({"angle_deg":0.,"turned_deg":0.,"seconds":0.,"stopped_by":null}));
        }
        let speed = self.limits.turn_speed_dps;
        let reach = speed * self.limits.max_seconds;
        let limited = angle.abs() > reach;
        if limited {
            angle = reach.copysign(angle);
        }
        let mut result = json!({"angle_deg":angle});
        if limited {
            result["limited_by"] = json!("time");
        }
        // Wheel speeds computed from the width of the robot turn it less than half as far: its treads slip.
        let seconds = (angle.abs() / speed + TURN_MARGIN_SECONDS).min(self.limits.max_seconds);
        self.run_wheels(
            Movement::Turn {
                angle: angle.to_radians(),
                speed: speed.to_radians(),
            },
            seconds,
            result,
        )
    }
    /// Play one clip of an animation group until completion, a stop, or its duration plus
    /// a grace period. Wheel tracks are opt-in and checked throughout playback.
    pub fn play_animation(&mut self, name: &str, wheels: bool) -> Result<Value> {
        let margin = self.limits.validate()?;
        let cancel = self.cancelled.clone();
        let cancel_state = self.cancel_state.clone();
        let request = self.current_request;
        let cancelled = || stop_requested(&cancel, &cancel_state, request);
        let result = |clip: Option<&str>, duration_ms: Option<u64>, stopped_by: Option<&str>| {
            json!({"animation":name,"clip":clip,"duration_ms":duration_ms,"wheels":wheels,
                   "finished":stopped_by.is_none(),"stopped_by":stopped_by})
        };
        if cancelled() {
            return Ok(result(None, None, Some("stop")));
        }
        if wheels {
            self.check_can_drive(false)?;
        }
        let edge_guard = wheels && self.edge_guard;
        let root = self.resources.clone();
        let c = self.client()?;
        if c.animation_library.is_none() {
            c.load_anims(root)?;
        }
        let now = c.now();
        let head = c.robot_state.as_ref().map(|s| f64::from(s.head_angle_rad));
        let library = c
            .animation_library
            .as_mut()
            .ok_or(Error::Invalid("animations not loaded"))?;
        let group = library
            .triggers
            .get(name)
            .map(String::as_str)
            .unwrap_or(name);
        if !library.groups.contains_key(group) {
            return Err(Error::Detail(format!(
                "unknown animation group {name:?}; see list_animations"
            )));
        }
        let mut rng = rand::thread_rng();
        let clip = library
            .choose(name, head, "Default", now, false, &mut rng)
            .ok_or_else(|| {
                Error::Detail(format!(
                    "no animation of group {name:?} can be played now (cooldown or head angle)"
                ))
            })?;
        let raw = library
            .clips
            .get(&clip)
            .ok_or(Error::Invalid("clip name"))?;
        let duration_ms = raw
            .keyframes
            .iter()
            .map(|frame| u64::from(frame.at()) + u64::from(frame.duration()))
            .max()
            .unwrap_or(0);
        let last_joint_end = raw
            .keyframes
            .iter()
            .filter(|frame| {
                matches!(
                    frame.track.as_str(),
                    "HeadAngleKeyFrame" | "LiftHeightKeyFrame"
                )
            })
            .map(|frame| {
                frame
                    .at()
                    .saturating_add(frame.duration().min(u32::from(u16::MAX)))
            })
            .max();
        let allowed: BTreeSet<String> = crate::anim::TRACKS
            .iter()
            .filter(|track| wheels || !WHEEL_TRACKS.contains(track))
            .map(|track| track.to_string())
            .collect();
        let mut prepared = library.preprocess(&clip, Some(&allowed), &mut rng)?;
        // Head and lift packets carry their duration. Leave enough frames for the
        // last joint motion before the scheduler sends EndAnimation.
        if let Some(end) = last_joint_end {
            prepared.keyframes.entry(end).or_default();
        }
        // Prepared face and audio tracks can extend past the source keyframes.
        let duration_ms = duration_ms.max(u64::from(
            prepared.keyframes.keys().next_back().copied().unwrap_or(0),
        ));
        let timeout = margin
            .checked_add(Duration::from_millis(duration_ms) + ANIMATION_FRAMING)
            .ok_or(Error::Invalid("animation timeout is too large"))?;
        if cancelled() {
            return Ok(result(Some(&clip), Some(duration_ms), Some("stop")));
        }
        let guard = if edge_guard {
            Some(AnimationWheelGuard::new(&prepared)?)
        } else {
            None
        };
        if wheels {
            // Resource decoding did not service state updates. Refresh state before streaming.
            c.process_pending()?;
            self.check_can_drive(false)?;
        }
        let c = self.client()?;
        let start_frame = c.animation.frames_sent;
        if let Some(reason) = guard
            .as_ref()
            .and_then(|guard| guard.stop_reason(c, start_frame))
        {
            return Err(Error::Invalid(reason));
        }
        c.play_preprocessed(&prepared)?;
        // Forget the end of an earlier animation.
        c.animation.animation_completed = false;
        c.drain_events().for_each(drop);
        let start = Instant::now();
        let outcome = (|| -> Result<Option<&'static str>> {
            loop {
                if cancelled() {
                    return Ok(Some("stop"));
                }
                if wheels {
                    let s = c
                        .robot_state
                        .as_ref()
                        .ok_or(Error::Invalid("missing robot state"))?;
                    if c.state_age()
                        .is_none_or(|age| age > Duration::from_millis(500))
                    {
                        return Ok(Some("stale state"));
                    }
                    if s.status & status::IS_PICKED_UP != 0 {
                        return Ok(Some("picked up"));
                    }
                    if s.status & status::IS_FALLING != 0 {
                        return Ok(Some("falling"));
                    }
                    if s.status & status::CLIFF_DETECTED != 0 {
                        return Ok(Some("cliff"));
                    }
                    if let Some(reason) = guard
                        .as_ref()
                        .and_then(|guard| guard.stop_reason(c, start_frame))
                    {
                        return Ok(Some(reason));
                    }
                }
                if start.elapsed() >= timeout {
                    return Ok(Some("timeout"));
                }
                c.poll(Duration::from_millis(20))?;
                let completed = c
                    .drain_events()
                    .any(|e| matches!(e, crate::event::Event::AnimationCompleted));
                if completed
                    && !c.animation.streaming_animation
                    && c.animation.frames_sent > start_frame + 1
                {
                    return Ok(None);
                }
            }
        })();
        let needs_cancel = !matches!(outcome, Ok(None));
        let cleanup = if needs_cancel {
            c.cancel_anim()
        } else {
            Ok(())
        };
        let stop = if wheels || needs_cancel {
            c.stop_all_motors_retry(Duration::from_millis(500))
        } else {
            Ok(())
        };
        let flush = c.connection_flush(Duration::from_millis(500));
        let stopped_by = outcome?;
        cleanup.and(stop).and(flush)?;
        Ok(result(Some(&clip), Some(duration_ms), stopped_by))
    }
    pub fn capture_image(&mut self) -> Result<Vec<u8>> {
        let cancel = self.cancelled.clone();
        let cancel_state = self.cancel_state.clone();
        let request = self.current_request;
        let client = self.client()?;
        if client.camera_streaming_since(false).is_none() {
            client.enable_camera(true, false)?;
        }
        // The first images after the camera starts are distorted.
        let settled = client
            .camera_streaming_since(false)
            .map(|since| since + crate::camera::SETTLE_TIME)
            .ok_or(Error::Invalid("camera"))?;
        while Instant::now() < settled {
            if stop_requested(&cancel, &cancel_state, request) {
                return Err(Error::Cancelled);
            }
            client.poll(Duration::from_millis(20))?;
        }
        client.process_pending()?;
        let previous = client.latest_image.as_ref().map(|i| i.image_id);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if stop_requested(&cancel, &cancel_state, request) {
                return Err(Error::Cancelled);
            }
            client.poll(Duration::from_millis(20))?;
            if let Some(frame) = client
                .latest_image
                .as_ref()
                .filter(|i| Some(i.image_id) != previous)
            {
                let mut bytes = vec![];
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 85)
                    .encode_image(&image::DynamicImage::ImageRgb8(frame.image.clone()))?;
                return Ok(bytes);
            }
        }
        Err(Error::Timeout)
    }
    pub fn call(&mut self, name: &str, args: &Value) -> Result<Value> {
        match name {
            "connect" => self.connect(),
            "disconnect" => self.disconnect(),
            "status" => self.status(),
            "stop" => {
                self.cancelled
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                let c = self.client()?;
                let cancelled_anim = c.cancel_anim();
                // "stopped" is only reported once the motor stop is queued.
                let stopped = c.stop_all_motors_retry(Duration::from_millis(500));
                let flush = c.connection_flush(Duration::from_millis(500));
                cancelled_anim.and(stopped).and(flush)?;
                Ok(json!({"stopped":true}))
            }
            "move_head" => {
                let angle = finite(args, "angle_deg")?.clamp(-25., 44.5);
                self.client()?.set_head_angle(angle.to_radians() as f32)?;
                Ok(json!({"head_angle_deg":angle}))
            }
            "move_lift" => {
                let h = finite(args, "height")?.clamp(0., 1.);
                self.client()?.set_lift_height(32. + h as f32 * 60.)?;
                Ok(json!({"lift":h}))
            }
            "drive" => self.drive(
                finite(args, "distance_mm")?,
                args.get("speed_mmps")
                    .filter(|v| !v.is_null())
                    .map(|_| finite(args, "speed_mmps"))
                    .transpose()?,
            ),
            "turn" => self.turn(finite(args, "angle_deg")?),
            "set_backpack_color" => {
                let name = crate::config::string(args, "color")?;
                self.client()?.set_all_backpack_lights(color(name)?)?;
                Ok(json!({"backpack":name}))
            }
            "say" => {
                let text = crate::config::string(args, "text")?;
                if text.trim().is_empty() || text.chars().count() > 300 {
                    return Err(Error::Invalid("text length; expected 1..300"));
                }
                self.client()?.say_text(text, "en")?;
                Ok(json!({"said":text}))
            }
            "list_animations" => {
                let root = self.resources.clone();
                let c = self.client()?;
                if c.animation_library.is_none() {
                    c.load_anims(root)?;
                }
                Ok(json!(
                    c.animation_library
                        .as_ref()
                        .ok_or(Error::Invalid("animations not loaded"))?
                        .trigger_names()
                ))
            }
            "play_animation" => {
                let name = crate::config::string(args, "name")?;
                let wheels = match &args["wheels"] {
                    Value::Null => false,
                    value => value
                        .as_bool()
                        .ok_or(Error::Invalid("wheels; expected true or false"))?,
                };
                self.play_animation(name, wheels)
            }
            "camera_image" => {
                use base64::Engine;
                let data = self.capture_image()?;
                Ok(
                    json!({"content":[{"type":"image","data":base64::engine::general_purpose::STANDARD.encode(data),"mimeType":"image/jpeg"}],"isError":false}),
                )
            }
            "find_markers" => {
                let library = crate::markers::MarkerLibrary::load(
                    self.resources.join(crate::markers::LIBRARY_FILENAME),
                )?;
                let image = image::load_from_memory(&self.capture_image()?)?.to_luma8();
                let detector = crate::markers::MarkerDetector::new(library)?;
                Ok(json!(detector.detect(&image).iter().map(|m|json!({"marker_type":m.marker_type,"cube":crate::markers::cube_marker(m.marker_type).map(|c|c.0),"center_px":m.center(),"image_size":[image.width(),image.height()]})).collect::<Vec<_>>()))
            }
            "connect_cube" => {
                let cancel = self.cancelled.clone();
                let cancel_state = self.cancel_state.clone();
                let request = self.current_request;
                let c = self.client()?;
                let deadline = Instant::now() + Duration::from_secs(15);
                let mut factory = None;
                while Instant::now() < deadline {
                    if stop_requested(&cancel, &cancel_state, request) {
                        return Err(Error::Cancelled);
                    }
                    factory = c
                        .available_objects
                        .values()
                        .find(|o| (1..=3).contains(&o.object_type.0))
                        .map(|o| o.factory_id);
                    if factory.is_some() {
                        break;
                    }
                    c.poll(Duration::from_millis(50))?;
                }
                let id = factory.ok_or(Error::Invalid("no cube found; wake it by moving it"))?;
                c.set_object_connection(id, true)?;
                let deadline = Instant::now() + Duration::from_secs(10);
                while Instant::now() < deadline {
                    if stop_requested(&cancel, &cancel_state, request) {
                        return Err(Error::Cancelled);
                    }
                    c.poll(Duration::from_millis(20))?;
                    if let Some(o) = c.connected_objects.values().find(|o| o.factory_id == id) {
                        return Ok(
                            json!({"object_id":o.object_id,"factory_id":format!("0x{id:08x}")}),
                        );
                    }
                }
                Err(Error::Timeout)
            }
            "set_cube_color" => {
                let id = u32::try_from(
                    args["object_id"]
                        .as_u64()
                        .ok_or(Error::Invalid("cube ID"))?,
                )
                .map_err(|_| Error::Invalid("cube ID"))?;
                let name = crate::config::string(args, "color")?;
                let color = color(name)?;
                let c = self.client()?;
                if !c.connected_objects.contains_key(&id) {
                    return Err(Error::Invalid("cube not connected"));
                }
                c.set_cube_lights(id, std::array::from_fn(|_| color.solid(true)), 0, Some(128))?;
                Ok(json!({"object_id":id,"color":name}))
            }
            _ => Err(Error::Invalid("tool name")),
        }
    }
}
pub fn tools() -> Value {
    let specs = [
        ("connect", "Connect over Cozmo Wi-Fi", json!({}), vec![]),
        ("disconnect", "Stop and disconnect", json!({}), vec![]),
        ("status", "Read robot state", json!({}), vec![]),
        (
            "stop",
            "Stop the wheels, head, lift and animation at once, also during a drive, a turn or an animation",
            json!({}),
            vec![],
        ),
        (
            "move_head",
            "Set head angle in degrees",
            json!({"angle_deg":{"type":"number"}}),
            vec!["angle_deg"],
        ),
        (
            "move_lift",
            "Lift height ratio, 0..1",
            json!({"height":{"type":"number"}}),
            vec!["height"],
        ),
        (
            "drive",
            "Bounded straight drive; mm and mm/s",
            json!({"distance_mm":{"type":"number"},"speed_mmps":{"type":"number"}}),
            vec!["distance_mm"],
        ),
        (
            "turn",
            "Bounded point turn in degrees",
            json!({"angle_deg":{"type":"number"}}),
            vec!["angle_deg"],
        ),
        (
            "set_backpack_color",
            "Set backpack color",
            json!({"color":{"type":"string"}}),
            vec!["color"],
        ),
        (
            "say",
            "Speak with local eSpeak NG",
            json!({"text":{"type":"string","maxLength":300}}),
            vec!["text"],
        ),
        (
            "list_animations",
            "List prepared animation groups",
            json!({}),
            vec![],
        ),
        (
            "play_animation",
            "Play a clip and report its duration and outcome. With wheels=true, wheel tracks can run for the whole clip under continuous safety checks, with no preset distance limit.",
            json!({"name":{"type":"string"},"wheels":{"type":"boolean"}}),
            vec!["name"],
        ),
        (
            "camera_image",
            "Capture a JPEG camera frame",
            json!({}),
            vec![],
        ),
        (
            "find_markers",
            "Recognize cube and charger markers",
            json!({}),
            vec![],
        ),
        (
            "connect_cube",
            "Discover and connect a cube",
            json!({}),
            vec![],
        ),
        (
            "set_cube_color",
            "Set a connected cube color",
            json!({"object_id":{"type":"integer","minimum":0},"color":{"type":"string"}}),
            vec!["object_id", "color"],
        ),
    ];
    json!({"tools":specs.into_iter().map(|(name,description,properties,required)|json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})).collect::<Vec<_>>()})
}
pub fn handle(controller: &mut RobotController, request: Value) -> Option<Value> {
    let id = request.get("id")?.clone();
    if request["jsonrpc"] != "2.0" {
        return Some(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32600,"message":"Invalid Request"}}),
        );
    }
    let method = request["method"].as_str().unwrap_or("");
    let result = match method {
        "initialize" => Ok(
            json!({"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"cozmo-rs","version":env!("CARGO_PKG_VERSION")}}),
        ),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tools()),
        "tools/call" => {
            let params = &request["params"];
            let name = params["name"].as_str().unwrap_or("");
            match controller.call(name, &params["arguments"]) {
                Ok(v) if name == "camera_image" => Ok(v),
                Ok(value) => Ok(
                    json!({"content":[{"type":"text","text":serde_json::to_string(&value).unwrap()}],"isError":false}),
                ),
                Err(e) => {
                    Ok(json!({"content":[{"type":"text","text":e.to_string()}],"isError":true}))
                }
            }
        }
        _ => Err(Error::Invalid("method")),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
        Err(_) => {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found; supported MCP version: 2025-11-25"}})
        }
    })
}

/// Requests admitted but not yet answered. Excess requests are rejected at once by the
/// reader, so pending payloads stay bounded without ever blocking the reader: a stop line
/// behind a flood is still read and recorded immediately, and stop itself is always admitted.
const MAX_PENDING_REQUESTS: usize = 64;

const MAX_REQUEST_BYTES: usize = 1 << 20;

fn parse_error() -> Value {
    json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})
}

fn write_reply(out: &std::sync::Mutex<std::io::Stdout>, reply: &Value) -> Result<()> {
    use std::io::Write;
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    serde_json::to_writer(&mut *out, reply)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

pub fn serve_stdio(mut controller: RobotController) -> Result<()> {
    use std::io::Read;
    use std::sync::atomic::Ordering;
    let (tx, rx) = std::sync::mpsc::channel::<(u64, Vec<u8>)>();
    let cancel_state = controller.cancel_state.clone();
    let pending = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reader_pending = pending.clone();
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(std::io::stdout()));
    let reader_stdout = stdout.clone();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        let mut sequence = 0u64;
        let mut line = Vec::new();
        // Request id -> sequence number, so a cancellation names exactly one request.
        let mut requests = BTreeMap::<String, u64>::new();
        loop {
            line.clear();
            match input
                .by_ref()
                .take((MAX_REQUEST_BYTES + 1) as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let terminated = line.last() == Some(&b'\n');
            if line.len() - usize::from(terminated) > MAX_REQUEST_BYTES {
                let reply = json!({"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"request exceeds 1 MiB"}});
                if write_reply(&reader_stdout, &reply).is_err() {
                    break;
                }
                // Discard the rest of this line without holding it in memory.
                if !terminated && input.skip_until(b'\n').is_err() {
                    break;
                }
                continue;
            }

            sequence += 1;
            let request: Value = match serde_json::from_slice(&line) {
                Ok(request) => request,
                Err(_) => {
                    if write_reply(&reader_stdout, &parse_error()).is_err() {
                        break;
                    }
                    continue;
                }
            };
            let is_tool = request["method"] == "tools/call";
            let is_stop = is_tool && request["params"]["name"] == "stop";
            if is_stop {
                cancel_state.request_stop_before(sequence);
            } else if request["method"] == "notifications/cancelled" {
                if let Some(seq) = request["params"]
                    .get("requestId")
                    .and_then(|id| requests.get(&id.to_string()))
                {
                    cancel_state.cancel_request(*seq);
                }
            }
            let Some(id) = request.get("id") else {
                continue;
            };
            if !is_stop && reader_pending.load(Ordering::SeqCst) >= MAX_PENDING_REQUESTS {
                let reply = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"too many pending requests"}});
                if write_reply(&reader_stdout, &reply).is_err() {
                    break;
                }
                continue;
            }
            if is_tool {
                requests.insert(id.to_string(), sequence);
                if requests.len() > 4096 {
                    requests.retain(|_, seq| *seq + 1024 >= sequence);
                }
            }
            reader_pending.fetch_add(1, Ordering::SeqCst);
            if tx.send((sequence, std::mem::take(&mut line))).is_err() {
                break;
            }
        }
    });
    while !crate::run::shutdown_requested() {
        if let Some(client) = controller.client.as_mut() {
            if let Err(e) = client.process_pending() {
                eprintln!("Cozmo connection: {e}");
                let _ = controller.disconnect();
            }
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok((sequence, line)) => {
                controller.current_request = sequence;
                let reply = match serde_json::from_slice(&line) {
                    Ok(request) => handle(&mut controller, request),
                    Err(_) => Some(parse_error()),
                };
                controller.cancel_state.forget(sequence);
                controller.current_request = u64::MAX;
                pending.fetch_sub(1, Ordering::SeqCst);
                if let Some(reply) = reply {
                    write_reply(&stdout, &reply)?;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    let _ = controller.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_cancels_earlier_requests_only() {
        let state = CancelState::default();
        state.request_stop_before(10);
        assert!(state.is_cancelled(9));
        assert!(!state.is_cancelled(10));
        assert!(!state.is_cancelled(11));
        // A later stop extends the range; an earlier one never shrinks it.
        state.request_stop_before(5);
        assert!(!state.is_cancelled(10));
        state.request_stop_before(20);
        assert!(state.is_cancelled(19));
    }

    #[test]
    fn cancellation_names_one_request() {
        let state = CancelState::default();
        state.cancel_request(3);
        assert!(state.is_cancelled(3));
        assert!(!state.is_cancelled(2));
        assert!(!state.is_cancelled(4));
        state.forget(3);
        assert!(!state.is_cancelled(3));
    }
}
