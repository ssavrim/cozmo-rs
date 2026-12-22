//! Robot initialization and convenient commands over a manually polled connection.
use crate::{
    Error, Result,
    connection::{Connection, State},
    lights::{Color, side_light},
    protocol::*,
    robot::{self, status},
};
use std::{
    net::ToSocketAddrs,
    time::{Duration, Instant},
};

pub struct Client {
    connection: Connection,
    pub hardware_info: Option<HardwareInfo>,
    pub firmware_signature: Option<FirmwareSignature>,
    pub body_info: Option<BodyInfo>,
    pub robot_state: Option<RobotState>,
    state_received: Option<Instant>,
    /// Since when the camera streams, and in which color mode.
    camera_streaming: Option<(Instant, bool)>,
    initialized: bool,
    started: Instant,
    pub dispatcher: crate::event::Dispatcher,
    pub events: std::collections::VecDeque<crate::event::Event>,
    pub latest_image: Option<crate::camera::CameraFrame>,
    pub camera_config: Option<crate::camera::CameraConfig>,
    pub saved_objects: Vec<u32>,
    pub available_objects: std::collections::BTreeMap<u32, ObjectAvailable>,
    pub connected_objects: std::collections::BTreeMap<u32, ObjectConnectionState>,
    pub table_memory: crate::edges::TableMemory,
    pub animation: crate::anim_controller::AnimationController,
    pub animation_library: Option<crate::anim::AnimationLibrary>,
    camera: crate::camera::Assembler,
    orientation: crate::sensors::Orientation,
    taps: crate::sensors::TapDetector,
    cube_gamma: std::collections::BTreeMap<u32, u8>,
    /// The `event_id` of the last path sent by [`Client::go_to_pose`].
    path_event_id: u16,
}

/// Farthest goal accepted by [`Client::go_to_pose`], in millimetres from the current pose.
pub const MAX_PATH_DISTANCE: f32 = 1000.0;
/// Largest heading change accepted by [`Client::go_to_pose`] for a relative pose, in radians.
pub const MAX_PATH_TURN: f32 = 2.0 * std::f32::consts::PI;
/// Longest timeout accepted by [`Client::go_to_pose`].
pub const MAX_PATH_TIMEOUT: Duration = Duration::from_secs(60);

impl Client {
    /// Connect, enable, set the origin/time, and wait for a first robot state.
    /// One timeout covers both the UDP handshake and robot initialization.
    pub fn connect(address: impl ToSocketAddrs, timeout: Duration) -> Result<Self> {
        Self::connect_cancellable(address, timeout, &mut || false)
    }

    /// Connect, giving up with [`Error::Cancelled`] as soon as `cancelled` returns true,
    /// including during the handshake and the wait for the first robot state.
    pub fn connect_cancellable(
        address: impl ToSocketAddrs,
        timeout: Duration,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self> {
        let start = Instant::now();
        let connection = Connection::connect_cancellable(address, timeout, cancelled)?;
        let mut client = Self {
            connection,
            hardware_info: None,
            firmware_signature: None,
            body_info: None,
            robot_state: None,
            state_received: None,
            camera_streaming: None,
            initialized: false,
            started: Instant::now(),
            dispatcher: Default::default(),
            events: Default::default(),
            latest_image: None,
            camera_config: None,
            saved_objects: Vec::new(),
            available_objects: Default::default(),
            connected_objects: Default::default(),
            table_memory: Default::default(),
            animation: Default::default(),
            animation_library: None,
            camera: Default::default(),
            orientation: Default::default(),
            taps: Default::default(),
            cube_gamma: Default::default(),
            path_event_id: 0,
        };
        while !client.is_ready() {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let remaining = timeout.checked_sub(start.elapsed()).ok_or(Error::Timeout)?;
            if remaining.is_zero() {
                return Err(Error::Timeout);
            }
            client.poll(remaining.min(Duration::from_millis(20)))?;
        }
        Ok(client)
    }
    pub fn is_ready(&self) -> bool {
        self.connection.state() == State::Connected
            && self.initialized
            && self.robot_state.is_some()
    }
    pub fn connection(&self) -> &Connection {
        &self.connection
    }
    /// Low-level commands share this connection's reliable send window.
    pub fn send<M: Message>(&mut self, message: &M) -> Result<()> {
        self.connection.send(message)
    }
    pub fn poll(&mut self, timeout: Duration) -> Result<Option<Packet>> {
        let now = self.started.elapsed().as_secs_f64();
        if self.connection.state() == State::Connected && self.connection.pending() < 48 {
            for packet in self.animation.tick(now)? {
                self.connection.send_packet(packet)?;
            }
        }
        if self.animation.animation_completed {
            self.animation.animation_completed = false;
            self.emit(crate::event::Event::AnimationCompleted);
        }
        if self.animation.audio_completed {
            self.animation.audio_completed = false;
            self.emit(crate::event::Event::AudioCompleted);
        }
        let Some(packet) = self.connection.poll(if self.animation.enabled {
            timeout.min(Duration::from_millis(10))
        } else {
            timeout
        })?
        else {
            return Ok(None);
        };
        self.animation.observe(&packet);
        self.emit(crate::event::Event::Packet(packet.clone()));
        // A firmware-specific message layout does not poison other packets in the frame.
        match packet.decode() {
            Ok(Some(DecodedPacket::HardwareInfo(value))) => self.hardware_info = Some(value),
            Ok(Some(DecodedPacket::FirmwareSignature(value))) => {
                if self.firmware_signature.is_none() {
                    self.send(&Enable::default())?;
                    self.send(&Enable::default())?;
                }
                self.firmware_signature = Some(value);
            }
            Ok(Some(DecodedPacket::BodyInfo(value))) => {
                if !self.initialized {
                    self.send(&NvStorageOp {
                        tag: NvEntryTag::NV_ENTRY_CAMERA_CALIB,
                        length: 1,
                        op: NvOperation::NVOP_READ,
                        ..Default::default()
                    })?;
                    self.send(&SetOrigin::default())?;
                    self.send(&SyncTime::default())?;
                    self.initialized = true;
                }
                self.body_info = Some(value);
                self.emit(crate::event::Event::RobotFound);
            }
            Ok(Some(DecodedPacket::RobotState(value))) => {
                if ![
                    value.pose_x,
                    value.pose_y,
                    value.pose_z,
                    value.pose_angle_rad,
                    value.pose_pitch_rad,
                    value.head_angle_rad,
                    value.lift_angle_rad,
                    value.accel_x,
                    value.accel_y,
                    value.accel_z,
                    value.gyro_x,
                    value.gyro_y,
                    value.gyro_z,
                    value.battery_voltage,
                    value.lwheel_speed_mmps,
                    value.rwheel_speed_mmps,
                ]
                .iter()
                .all(|v| v.is_finite())
                {
                    return Ok(Some(packet));
                }
                let old_flags = self.robot_state.as_ref().map(|s| s.status).unwrap_or(0);
                let first = self.robot_state.is_none();
                self.table_memory.observe(
                    value.pose_x as f64,
                    value.pose_y as f64,
                    value.pose_angle_rad as f64,
                    value.pose_origin_id,
                    value.status,
                    now,
                );
                let orientation = crate::sensors::detect_orientation(
                    [
                        value.accel_x as f64,
                        value.accel_y as f64,
                        value.accel_z as f64,
                    ],
                    value.head_angle_rad as f64,
                    Some(value.pose_pitch_rad as f64),
                    self.orientation,
                );
                if orientation != self.orientation {
                    self.orientation = orientation;
                    self.emit(crate::event::Event::Orientation(orientation));
                }
                let still = value.status
                    & (status::IS_PICKED_UP
                        | status::IS_MOVING
                        | status::IS_ANIMATING
                        | status::ARE_WHEELS_MOVING)
                    == 0
                    && value.status & (status::HEAD_IN_POS | status::LIFT_IN_POS)
                        == (status::HEAD_IN_POS | status::LIFT_IN_POS);
                if self.taps.update(
                    now,
                    [
                        value.accel_x as f64,
                        value.accel_y as f64,
                        value.accel_z as f64,
                    ],
                    [
                        value.gyro_x as f64,
                        value.gyro_y as f64,
                        value.gyro_z as f64,
                    ],
                    still,
                ) {
                    self.emit(crate::event::Event::RobotTapped);
                }
                for bit in 0..17 {
                    let flag = 1 << bit;
                    if (old_flags ^ value.status) & flag != 0 {
                        self.emit(crate::event::Event::Status {
                            flag,
                            active: value.status & flag != 0,
                        });
                    }
                }
                self.emit(crate::event::Event::RobotState(value.clone()));
                self.robot_state = Some(value);
                self.state_received = Some(Instant::now());
                if first {
                    self.emit(crate::event::Event::RobotReady);
                }
            }
            Ok(Some(DecodedPacket::ImageChunk(value))) => {
                if let Ok(Some(frame)) = self.camera.push(value) {
                    self.emit(crate::event::Event::Camera(frame.clone()));
                    self.latest_image = Some(frame);
                }
            }
            Ok(Some(DecodedPacket::ObjectAvailable(value))) => {
                self.available_objects
                    .entry(value.factory_id)
                    .or_insert(value);
            }
            Ok(Some(DecodedPacket::ObjectConnectionState(value))) => {
                self.cube_gamma.remove(&value.object_id);
                if value.connected {
                    self.connected_objects.insert(value.object_id, value);
                } else if self
                    .connected_objects
                    .get(&value.object_id)
                    .is_some_and(|old| value.factory_id == 0 || old.factory_id == value.factory_id)
                {
                    self.connected_objects.remove(&value.object_id);
                }
            }
            Ok(Some(DecodedPacket::NvStorageOpResult(value))) => {
                if value.op == NvOperation::NVOP_READ && value.result == NvResult::NV_OKAY {
                    if value.tag == NvEntryTag::NV_ENTRY_CAMERA_CALIB && value.data.len() == 56 {
                        let values: Vec<_> = value
                            .data
                            .chunks_exact(4)
                            .map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64)
                            .collect();
                        self.camera_config = Some(crate::camera::CameraConfig {
                            focal_length: [values[0], values[1]],
                            center: [values[2], values[3]],
                            fov_deg: [57.82, 45.],
                            exposure_ms: [1, 67],
                            gain: [0.1, 3.984375],
                        });
                        self.send(&NvStorageOp {
                            tag: NvEntryTag::NV_ENTRY_SAVED_CUBE_I_DS,
                            length: 28,
                            op: NvOperation::NVOP_READ,
                            ..Default::default()
                        })?;
                    } else if value.tag == NvEntryTag::NV_ENTRY_SAVED_CUBE_I_DS
                        && value.data.len() == 28
                    {
                        self.saved_objects = value
                            .data
                            .chunks_exact(4)
                            .skip(4)
                            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                            .filter(|n| *n != 0)
                            .collect();
                    }
                }
            }
            Ok(Some(DecodedPacket::AnimationEvent(value))) => {
                self.emit(crate::event::Event::AnimationEvent {
                    event_id: value.event_id.0,
                    timestamp: value.timestamp,
                })
            }
            _ => {}
        }
        Ok(Some(packet))
    }
    /// Process all the packets already received, without waiting. A loop that calls [`Self::poll`] once per
    /// turn falls behind a robot that sends faster than the loop turns: states get old and sound breaks up.
    pub fn process_pending(&mut self) -> Result<()> {
        // Bounded, so that continuous traffic cannot keep the caller here.
        for _ in 0..1024 {
            if self.poll(Duration::ZERO)?.is_none() {
                break;
            }
        }
        Ok(())
    }
    /// Keep pings, state updates and retransmissions active during a delay.
    pub fn wait(&mut self, duration: Duration) -> Result<()> {
        let deadline = Instant::now()
            .checked_add(duration)
            .ok_or(Error::Invalid("duration"))?;
        while Instant::now() < deadline {
            self.poll(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20)),
            )?;
        }
        Ok(())
    }
    pub fn set_head_angle(&mut self, radians: f32) -> Result<()> {
        if !(robot::MIN_HEAD_ANGLE..=robot::MAX_HEAD_ANGLE).contains(&radians) {
            return Err(Error::Invalid("head angle"));
        }
        self.send(&SetHeadAngle {
            angle_rad: radians,
            max_speed_rad_per_sec: 10.0,
            accel_rad_per_sec2: 10.0,
            ..Default::default()
        })
    }
    pub fn set_lift_height(&mut self, mm: f32) -> Result<()> {
        robot::LiftPosition::from_height(mm)?;
        self.send(&SetLiftHeight {
            height_mm: mm,
            max_speed_rad_per_sec: 10.0,
            accel_rad_per_sec2: 10.0,
            ..Default::default()
        })
    }
    /// Set wheel speeds in mm/s. The caller must continue polling and stop the motors.
    pub fn drive_wheels(&mut self, left: f32, right: f32) -> Result<()> {
        if !left.is_finite()
            || !right.is_finite()
            || left.abs() > robot::MAX_WHEEL_SPEED
            || right.abs() > robot::MAX_WHEEL_SPEED
        {
            return Err(Error::Invalid("wheel speed"));
        }
        self.send(&DriveWheels {
            lwheel_speed_mmps: left,
            rwheel_speed_mmps: right,
            ..Default::default()
        })
    }
    /// Drive for a duration, stop on pickup/fall/cliff/stale state, and always attempt a stop.
    pub fn drive_wheels_for(&mut self, left: f32, right: f32, duration: Duration) -> Result<()> {
        self.check_drive_state()?;
        let deadline = Instant::now()
            .checked_add(duration)
            .ok_or(Error::Invalid("drive duration"))?;
        self.drive_wheels(left, right)?;
        let drive_result = (|| {
            while Instant::now() < deadline {
                self.poll(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(20)),
                )?;
                self.check_drive_state()?;
            }
            Ok(())
        })();
        let stopped = self.stop_all_motors_retry(Duration::from_millis(500));
        let flushed = self.connection.flush(Duration::from_millis(500));
        drive_result.and(stopped).and(flushed)
    }
    fn check_drive_state(&self) -> Result<()> {
        let state = self
            .robot_state
            .as_ref()
            .ok_or(Error::Invalid("missing robot state"))?;
        if self
            .state_received
            .is_none_or(|at| at.elapsed() > Duration::from_millis(500))
        {
            return Err(Error::Invalid("stale robot state"));
        }
        if state.status & (status::IS_PICKED_UP | status::IS_FALLING | status::CLIFF_DETECTED) != 0
        {
            return Err(Error::Invalid("robot movement state"));
        }
        Ok(())
    }
    pub fn stop_all_motors(&mut self) -> Result<()> {
        self.send(&StopAllMotors::default())
    }
    /// Stop all motors, flushing and retrying while the reliable send window is full,
    /// until the stop is queued or `timeout` expires. An emergency stop must not be
    /// dropped because earlier commands have not been acknowledged yet.
    pub fn stop_all_motors_retry(&mut self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("timeout"))?;
        loop {
            match self.stop_all_motors() {
                Ok(()) => return Ok(()),
                Err(Error::WindowFull) if Instant::now() < deadline => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let _ = self.connection_flush(remaining.min(Duration::from_millis(50)));
                }
                Err(e) => return Err(e),
            }
        }
    }
    pub fn set_volume(&mut self, level: u16) -> Result<()> {
        self.send(&SetRobotVolume { level })
    }
    /// Send one encoded screen image. Complex images may exceed a UDP frame.
    pub fn display_image(&mut self, pixels: &[u8; crate::image::PIXELS]) -> Result<()> {
        let image = DisplayImage {
            image: crate::image::encode(pixels)?,
        };
        self.animation.display_image(image.clone())?;
        self.send(&image)
    }
    pub fn set_backpack_lights(&mut self, lights: [LightState; 5]) -> Result<()> {
        let [left, front, center, rear, right] = lights;
        self.send(&LightStateCenter {
            states: [front, center, rear],
            ..Default::default()
        })?;
        self.send(&LightStateSide {
            states: [left, right],
            ..Default::default()
        })
    }
    pub fn set_all_backpack_lights(&mut self, color: Color) -> Result<()> {
        let light = color.solid(false);
        let side = side_light(&light);
        self.set_backpack_lights([side.clone(), light.clone(), light.clone(), light, side])
    }
    pub fn enable_camera(&mut self, enabled: bool, color: bool) -> Result<()> {
        self.send(&EnableCamera {
            image_send_mode: if enabled {
                ImageSendMode::STREAM
            } else {
                ImageSendMode::OFF
            },
            ..Default::default()
        })?;
        self.send(&EnableColorImages { enable: color })?;
        let unchanged = self.camera_streaming.filter(|(_, mode)| *mode == color);
        self.camera_streaming =
            enabled.then(|| unchanged.unwrap_or_else(|| (Instant::now(), color)));
        Ok(())
    }
    /// Since when the camera has streamed in this color mode, if it does. The first images after it starts are
    /// distorted: see [`crate::camera::SETTLE_TIME`].
    pub fn camera_streaming_since(&self, color: bool) -> Option<Instant> {
        self.camera_streaming
            .filter(|(_, mode)| *mode == color)
            .map(|(since, _)| since)
    }
    pub fn disconnect(&mut self) -> Result<()> {
        if self.connection.state() != State::Connected {
            return Ok(());
        }
        self.animation.enabled = false;
        let stopped = self.stop_all_motors_retry(Duration::from_millis(500));
        let disconnected = self.connection.disconnect(Duration::from_millis(500));
        stopped.and(disconnected)
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.disconnect();
    }
}

impl Client {
    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
    pub fn state_age(&self) -> Option<Duration> {
        self.state_received.map(|at| at.elapsed())
    }
    pub fn emit(&mut self, event: crate::event::Event) {
        self.dispatcher.dispatch(&event);
        if self.events.len() >= 1024 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
    pub fn drain_events(&mut self) -> impl Iterator<Item = crate::event::Event> + '_ {
        self.events.drain(..)
    }
    /// Connect a discovered cube or charger to one of the robot's four object slots (0 to 3), so that
    /// several can be connected at once. A factory ID of 0 disconnects the object in the slot.
    ///
    /// Completion is asynchronous: the robot answers with `ObjectConnectionState`, whose object ID
    /// addresses the cube.
    pub fn set_object_connection(&mut self, factory_id: u32, slot: u8) -> Result<()> {
        if slot > 3 {
            return Err(Error::Invalid("object slot"));
        }
        self.send(&ObjectConnect {
            factory_id,
            object_id: slot,
        })
    }
    pub fn set_object_accel_stream(&mut self, object_id: u32, enable: bool) -> Result<()> {
        self.send(&StreamObjectAccel { object_id, enable })
    }
    pub fn set_cube_lights(
        &mut self,
        object_id: u32,
        states: [LightState; 4],
        rotation_period_frames: u8,
        gamma: Option<u8>,
    ) -> Result<()> {
        if let Some(gamma) = gamma {
            if self.cube_gamma.get(&object_id) != Some(&gamma) {
                self.send(&SetCubeGamma { gamma })?;
                self.cube_gamma.insert(object_id, gamma);
            }
        }
        self.send(&CubeId {
            object_id,
            rotation_period_frames,
        })?;
        self.send(&CubeLights { states })
    }
    pub fn move_head(&mut self, speed: f32) -> Result<()> {
        if !speed.is_finite() {
            return Err(Error::Invalid("head speed"));
        }
        self.send(&MoveHead {
            speed_rad_per_sec: speed,
        })
    }
    pub fn move_lift(&mut self, speed: f32) -> Result<()> {
        if !speed.is_finite() {
            return Err(Error::Invalid("lift speed"));
        }
        self.send(&MoveLift {
            speed_rad_per_sec: speed,
        })
    }
    /// Drive along a straight line to `pose`, then turn to its heading, and wait until
    /// the robot reports the path completed.
    ///
    /// With `relative`, `pose` is a translation and a heading change in the robot's
    /// frame; otherwise it is an absolute pose with the robot's current origin. The goal
    /// must be finite and at most [`MAX_PATH_DISTANCE`] away, a relative heading change at
    /// most [`MAX_PATH_TURN`], and `timeout` neither zero nor above [`MAX_PATH_TIMEOUT`].
    /// The robot state must be fresh, with the robot neither picked up, falling nor at a
    /// cliff. All of this is checked before anything is sent.
    ///
    /// Only a `PATH_COMPLETED` event for this path is success: events carrying the
    /// `event_id` of another path are ignored. An interruption, an unknown event, a
    /// timeout, a pick up, a fall, a cliff or a stale state stops the motors and returns
    /// an error.
    pub fn go_to_pose(
        &mut self,
        pose: robot::Pose,
        relative: bool,
        timeout: Duration,
    ) -> Result<()> {
        if timeout.is_zero() || timeout > MAX_PATH_TIMEOUT {
            return Err(Error::Invalid("path timeout"));
        }
        if ![pose.x, pose.y, pose.z, pose.angle_rad]
            .iter()
            .all(|v| v.is_finite())
        {
            return Err(Error::Invalid("pose"));
        }
        self.check_drive_state()?;
        let state = self
            .robot_state
            .as_ref()
            .ok_or(Error::Invalid("missing robot state"))?;
        let start = robot::Pose {
            x: state.pose_x,
            y: state.pose_y,
            z: state.pose_z,
            angle_rad: state.pose_angle_rad,
            origin_id: state.pose_origin_id,
        };
        if relative && pose.angle_rad.abs() > MAX_PATH_TURN {
            return Err(Error::Invalid("pose heading"));
        }
        if !relative && pose.origin_id != start.origin_id {
            return Err(Error::Invalid("pose origin"));
        }
        let goal = if relative { start.relative(pose) } else { pose };
        // Normalize the heading to [-pi, pi).
        let angle_rad = (goal.angle_rad + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
            - std::f32::consts::PI;
        if ![goal.x, goal.y, angle_rad].iter().all(|v| v.is_finite())
            || (goal.x - start.x).hypot(goal.y - start.y) > MAX_PATH_DISTANCE
        {
            return Err(Error::Invalid("pose distance"));
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or(Error::Invalid("path timeout"))?;
        // Four reliable packets, plus the slot reserved for the stop: never leave half a
        // path queued on the robot.
        if self.connection.pending() + 4 >= crate::window::WINDOW_SIZE {
            return Err(Error::WindowFull);
        }
        // Each path has its own event identifier, so that a late event of an earlier
        // path cannot conclude this one.
        self.path_event_id = self.path_event_id.wrapping_add(1).max(1);
        let event_id = self.path_event_id;
        // Discard the segments a failed earlier attempt may have left on the robot.
        self.send(&ClearPath::default())?;
        self.send(&AppendPathSegLine {
            from_x: start.x,
            from_y: start.y,
            to_x: goal.x,
            to_y: goal.y,
            speed_mmps: 100.,
            accel_mmps2: 20.,
            decel_mmps2: 20.,
        })?;
        self.send(&AppendPathSegPointTurn {
            x: goal.x,
            y: goal.y,
            angle_rad,
            angle_tolerance_rad: 0.01,
            speed_mmps: 40.,
            accel_mmps2: 20.,
            decel_mmps2: 20.,
            ..Default::default()
        })?;
        let result = (|| {
            self.send(&ExecutePath {
                event_id,
                ..Default::default()
            })?;
            while Instant::now() < deadline {
                let wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20));
                if let Some(p) = self.poll(wait)? {
                    if let Ok(event) = p.parse::<PathFollowingEvent>() {
                        if event.event_id == event_id {
                            match event.event_type {
                                PathEventType::PATH_COMPLETED => return Ok(()),
                                PathEventType::PATH_STARTED => {}
                                PathEventType::PATH_INTERRUPTED => {
                                    return Err(Error::Detail("path interrupted".into()));
                                }
                                PathEventType(other) => {
                                    return Err(Error::Detail(format!(
                                        "unknown path event type {other}"
                                    )));
                                }
                            }
                        }
                    }
                }
                self.check_drive_state()?;
            }
            Err(Error::Timeout)
        })();
        if result.is_err() {
            let _ = self.stop_all_motors_retry(Duration::from_millis(500));
        }
        result
    }
    pub fn enable_animations(&mut self, enabled: bool) -> Result<()> {
        if enabled {
            self.send(&InitAnimController::default())?;
        }
        self.animation.enabled = enabled;
        Ok(())
    }
    pub fn enable_procedural_face(&mut self, enabled: bool) -> Result<()> {
        self.animation.procedural_face_enabled = enabled;
        if enabled {
            self.enable_animations(true)?;
        }
        Ok(())
    }
    pub fn clear_screen(&mut self) -> Result<()> {
        self.animation.clear_screen();
        self.send(&DisplayImage {
            image: vec![63, 63],
        })
    }
    pub fn play_audio_packets(&mut self, packets: Vec<OutputAudio>) -> Result<()> {
        self.enable_animations(true)?;
        self.animation.play_audio(packets)
    }
    pub fn play_audio(&mut self, path: impl AsRef<std::path::Path>) -> Result<()> {
        // One minute of CD-quality stereo is about 10 MiB.
        let wav = crate::config::read_capped(path, 64 << 20)?;
        self.play_audio_packets(crate::audio::decode_wav(&wav)?)
    }
    pub fn play_wem(&mut self, path: impl AsRef<std::path::Path>, decoder: &str) -> Result<()> {
        self.play_audio_packets(crate::audio::load_wem(path, decoder)?)
    }
    pub fn say_text(&mut self, text: &str, voice: &str) -> Result<()> {
        self.play_audio_packets(crate::audio::synthesize_speech(
            text,
            voice,
            175,
            "espeak-ng",
        )?)
    }
    pub fn load_anims(&mut self, root: impl AsRef<std::path::Path>) -> Result<()> {
        self.animation_library = Some(crate::anim::AnimationLibrary::load(root)?);
        Ok(())
    }
    pub fn play_anim(&mut self, name: &str) -> Result<u8> {
        let clip = self
            .animation_library
            .as_mut()
            .ok_or(Error::Invalid("animations not loaded"))?
            .preprocess(name, None, &mut rand::rng())?;
        self.play_preprocessed(&clip)
    }
    pub fn play_preprocessed(&mut self, clip: &crate::anim::PreprocessedClip) -> Result<u8> {
        self.cancel_anim()?;
        self.enable_animations(true)?;
        self.animation.enqueue(clip)
    }
    pub fn cancel_anim(&mut self) -> Result<()> {
        for p in self.animation.cancel()? {
            self.connection.send_packet(p)?;
        }
        Ok(())
    }
    /// Play a clip of a group or trigger. Returns the name of the clip that plays, or `None` when the group is
    /// unknown or none of its clips can play now.
    pub fn play_anim_group(&mut self, name: &str) -> Result<Option<String>> {
        self.play_anim_group_filtered(name, None)
    }
    /// Like [`Self::play_anim_group`], with the keyframes of the `allowed` tracks only (all of them with `None`).
    pub fn play_anim_group_filtered(
        &mut self,
        name: &str,
        allowed: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<Option<String>> {
        let head = self.robot_state.as_ref().map(|s| s.head_angle_rad as f64);
        let now = self.now();
        let selected = self
            .animation_library
            .as_mut()
            .ok_or(Error::Invalid("animations not loaded"))?
            .choose(name, head, "Default", now, false, &mut rand::rng());
        let Some(selected) = selected else {
            return Ok(None);
        };
        let clip = self
            .animation_library
            .as_mut()
            .ok_or(Error::Invalid("animations not loaded"))?
            .preprocess(&selected, allowed, &mut rand::rng())?;
        self.play_preprocessed(&clip)?;
        Ok(Some(selected))
    }
}

impl Client {
    pub fn connection_flush(&mut self, timeout: Duration) -> Result<()> {
        self.connection.flush(timeout)
    }
}

impl Client {
    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}
