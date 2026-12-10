//! High-level reaction, mood, needs, activity and cube-light engine.
//! `update` runs from the application's polling loop; freeplay is opt-in.
use crate::{
    Client, Result,
    activity::{Activity, SelectionContext},
    behavior::{BehaviorConfig, ReactionTrigger, ReactionTriggerManager},
    cube_lights::CubeLightManager,
    emotions::Mood,
    event::Event,
    needs::NeedsModel,
    protocol::*,
    robot::status,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
/// Seconds between two hiccup reactions.
const HICCUP_PERIOD: f64 = 60.;
/// Oldest robot state under which the wheels may keep moving.
const STATE_FRESH: std::time::Duration = std::time::Duration::from_millis(500);
/// Animation tracks that drive the wheels.
const WHEEL_TRACKS: [&str; 2] = ["BodyMotionKeyFrame", "TurnToRecordedHeadingKeyFrame"];
pub struct Brain {
    pub freeplay: bool,
    pub mood: Mood,
    pub needs: NeedsModel,
    pub activities: BTreeMap<String, Activity>,
    pub behaviors: BTreeMap<String, BehaviorConfig>,
    pub reactions: ReactionTriggerManager,
    pub cube_lights: CubeLightManager,
    pub current_behavior: Option<String>,
    pub running_reaction: Option<String>,
    current_behavior_wheels: bool,
    safety_stopped: bool,
    last_tick: f64,
    last_hiccup: f64,
    last_cube_move: Option<f64>,
    chosen_activity: Option<String>,
    pub visible_markers: Vec<crate::markers::Marker>,
    marker_watcher: Option<crate::markers::MarkerWatcher>,
    marker_results: Option<std::sync::mpsc::Receiver<Vec<crate::markers::Marker>>>,
    object_seen: BTreeMap<String, f64>,
}
impl Brain {
    pub fn load(root: impl AsRef<Path>, freeplay: bool, now: f64) -> Result<Self> {
        let root = root.as_ref();
        Ok(Self {
            freeplay,
            mood: Mood::load(root, now)?,
            needs: NeedsModel::new(crate::needs::NeedsConfig::load(root)?, now),
            activities: Activity::load(root)?,
            behaviors: BehaviorConfig::load(root)?,
            reactions: ReactionTriggerManager::new(ReactionTrigger::load(root)?),
            cube_lights: CubeLightManager::load(root)?,
            current_behavior: None,
            running_reaction: None,
            current_behavior_wheels: false,
            safety_stopped: false,
            last_tick: now,
            last_hiccup: now,
            last_cube_move: None,
            chosen_activity: None,
            visible_markers: Vec::new(),
            marker_watcher: None,
            marker_results: None,
            object_seen: BTreeMap::new(),
        })
    }
    pub fn enable_markers(&mut self, root: impl AsRef<Path>) -> Result<()> {
        let library = crate::markers::MarkerLibrary::load(
            root.as_ref().join(crate::markers::LIBRARY_FILENAME),
        )?;
        let detector = crate::markers::MarkerDetector::new(library)?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.marker_watcher = Some(crate::markers::MarkerWatcher::spawn(
            detector,
            move |markers| {
                let _ = tx.try_send(markers);
            },
        ));
        self.marker_results = Some(rx);
        Ok(())
    }
    fn context(&mut self, client: &Client, now: f64, implemented: bool) -> SelectionContext {
        let flags = client.robot_state.as_ref().map(|s| s.status).unwrap_or(0);
        let runnable: BTreeSet<_> = self
            .behaviors
            .values()
            .filter(|b| {
                (!implemented || b.implemented())
                    && (b.id != "DriveOffCharger" || flags & status::IS_ON_CHARGER != 0)
            })
            .map(|b| b.id.clone())
            .collect();
        let mut context = SelectionContext {
            now,
            runnable: Some(runnable),
            running: self.current_behavior.iter().cloned().collect(),
            running_reaction: self.running_reaction.clone(),
            carrying_block: flags & status::IS_CARRYING_BLOCK != 0,
            mood: self.mood.values(now),
            ..Default::default()
        };
        context.set_needs(&self.needs);
        context
    }
    pub fn post_reaction(&mut self, trigger: &str, now: f64) {
        self.mood.apply_event(trigger, now);
        self.reactions.notify(trigger, now);
    }
    pub fn stop_behavior(&mut self, client: &mut Client, now: f64) -> Result<()> {
        let id = self.current_behavior.take();
        self.running_reaction = None;
        self.current_behavior_wheels = false;
        if let Some(activity) = self
            .chosen_activity
            .take()
            .and_then(|id| self.activities.get_mut(&id))
        {
            if let Some(chooser) = &mut activity.chooser {
                chooser.stopped(id.as_deref().unwrap_or_default(), now, true);
            }
        }
        // A behavior that is not implemented started nothing, but the motors are stopped either
        // way: stopping a behavior must never leave the wheels turning.
        let mut result = Ok(());
        if id
            .as_deref()
            .and_then(|id| self.behaviors.get(id))
            .is_some_and(BehaviorConfig::implemented)
        {
            result = client.cancel_anim();
        }
        let stopped = client.stop_all_motors_retry(std::time::Duration::from_millis(500));
        result.and(stopped)
    }
    /// Whether the wheel tracks of a behavior may play now: fresh state, on the treads, not at a
    /// cliff (unless the behavior is the cliff reaction itself), off the charger, and far enough
    /// from every known edge to turn.
    fn wheels_allowed(&self, client: &Client, cliff_reaction: bool) -> bool {
        let Some(state) = client.robot_state.as_ref() else {
            return false;
        };
        if client.state_age().is_none_or(|age| age > STATE_FRESH) {
            return false;
        }
        let flags = state.status;
        if flags & (status::IS_PICKED_UP | status::IS_FALLING | status::IS_ON_CHARGER) != 0 {
            return false;
        }
        if flags & status::CLIFF_DETECTED != 0 && !cliff_reaction {
            return false;
        }
        // The cliff reaction retreats from the edge it just found: that edge is known and
        // close by construction, so it must not filter the reaction's own wheel tracks.
        // The exemption only holds while the cliff is still detected.
        if cliff_reaction && flags & status::CLIFF_DETECTED != 0 {
            return true;
        }
        client.table_memory.can_turn(
            state.pose_x as f64,
            state.pose_y as f64,
            state.pose_origin_id,
            client.now(),
        )
    }
    /// Whether a pending safety reaction still describes the robot. A cliff, pick up, or
    /// fall that has already cleared must not fire late at the reaction tick.
    fn reaction_still_valid(&self, trigger: &str, client: &Client) -> bool {
        let flags = client.robot_state.as_ref().map(|s| s.status).unwrap_or(0);
        match trigger {
            "CliffDetected" => flags & status::CLIFF_DETECTED != 0,
            "RobotPickedUp" => flags & status::IS_PICKED_UP != 0,
            "RobotFalling" => flags & status::IS_FALLING != 0,
            _ => true,
        }
    }
    /// Stop at once when the robot is picked up, falling, at a cliff, or its state goes stale
    /// while a behavior may be driving the wheels. This runs on every update, not on the
    /// one-second reaction tick, and does not depend on a reaction being mapped or runnable.
    /// The cliff reaction itself is exempt from the cliff flag that triggered it.
    fn safety_stop(&mut self, client: &mut Client, now: f64) -> Result<()> {
        let stale = client.state_age().is_none_or(|age| age > STATE_FRESH);
        let flags = client.robot_state.as_ref().map(|s| s.status).unwrap_or(0);
        let cliff_reaction = self.running_reaction.as_deref() == Some("CliffDetected")
            || self
                .current_behavior
                .as_deref()
                .and_then(|id| self.behaviors.get(id))
                .is_some_and(|b| b.class_name == "ReactToCliff");
        let hazard = flags & (status::IS_PICKED_UP | status::IS_FALLING) != 0
            || (flags & status::CLIFF_DETECTED != 0 && !cliff_reaction);
        let needed = (stale && self.current_behavior.is_some())
            || (hazard && (self.current_behavior_wheels || self.current_behavior.is_none()));
        if !needed {
            self.safety_stopped = false;
            return Ok(());
        }
        if self.safety_stopped && self.current_behavior.is_none() {
            return Ok(());
        }
        self.stop_behavior(client, now)?;
        self.safety_stopped = true;
        Ok(())
    }
    pub fn activate_behavior(
        &mut self,
        id: &str,
        reaction: Option<String>,
        client: &mut Client,
        now: f64,
    ) -> Result<()> {
        let Some(config) = self.behaviors.get(id).cloned() else {
            return Ok(());
        };
        self.stop_behavior(client, now)?;
        self.current_behavior = Some(id.into());
        self.running_reaction = reaction;
        let trigger = match config.class_name.as_str() {
            "PlayAnim" | "PlayArbitraryAnim" => config.anim_triggers.first().cloned(),
            "ReactToCliff" => Some("ReactToCliff".into()),
            _ => None,
        };
        // Driving off the charger and the behaviors that are not implemented end at once, as in PyCozmo:
        // a behavior that never ends would keep all the others from running.
        let Some(trigger) = trigger else {
            client.emit(Event::BehaviorDone);
            return Ok(());
        };
        // When the wheels may not move, the behavior still plays, without its wheel tracks.
        let wheels = self.wheels_allowed(client, config.class_name == "ReactToCliff");
        self.current_behavior_wheels = wheels;
        let played = if wheels {
            client.play_anim_group(&trigger)
        } else {
            let allowed: BTreeSet<String> = crate::anim::TRACKS
                .iter()
                .filter(|track| !WHEEL_TRACKS.contains(track))
                .map(|track| track.to_string())
                .collect();
            client.play_anim_group_filtered(&trigger, Some(&allowed))
        };
        match played {
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                client.emit(Event::BehaviorDone);
                Ok(())
            }
            Err(e) => {
                // A behavior that fails to start must not keep the active slot.
                self.current_behavior = None;
                self.running_reaction = None;
                self.current_behavior_wheels = false;
                client.emit(Event::BehaviorDone);
                Err(e)
            }
        }
    }
    pub fn update(&mut self, client: &mut Client) -> Result<()> {
        let now = client.now();
        // Safety first, on the latest state, before any fallible event handling: a cube
        // light or animation error must not delay the stop.
        self.safety_stop(client, now)?;
        let mut deferred: Option<crate::Error> = None;
        let events: Vec<_> = client.drain_events().collect();
        for event in events {
            match event {
                Event::AnimationCompleted | Event::BehaviorDone => {
                    self.stop_behavior(client, now)?;
                }
                Event::Status { flag, active } => {
                    let flags = client.robot_state.as_ref().map(|s| s.status).unwrap_or(0);
                    let trigger = match (flag, active) {
                        // A cliff that a moving robot reaches: not the one seen by a robot held in the air.
                        (status::CLIFF_DETECTED, true)
                            if flags & status::IS_PICKED_UP == 0
                                && flags & status::IS_MOVING != 0 =>
                        {
                            Some("CliffDetected")
                        }
                        (status::IS_PICKED_UP, true) => Some("RobotPickedUp"),
                        (status::IS_FALLING, true) => Some("RobotFalling"),
                        (status::IS_ON_CHARGER, true) => Some("PlacedOnCharger"),
                        _ => None,
                    };
                    if let Some(t) = trigger {
                        self.post_reaction(t, now);
                    }
                }
                Event::Packet(packet) => {
                    if let Ok(connection) = packet.parse::<ObjectConnectionState>() {
                        if !connection.connected || (1..=3).contains(&connection.object_type.0) {
                            self.cube_lights
                                .connected(connection.object_id, connection.connected);
                            if connection.connected {
                                for (id, states, rotation) in self.cube_lights.play(
                                    "Connected",
                                    Some(connection.object_id),
                                    now,
                                ) {
                                    if let Err(e) =
                                        client.set_cube_lights(id, states, rotation, Some(128))
                                    {
                                        deferred.get_or_insert(e);
                                    }
                                }
                            }
                        }
                    }
                    if packet.id == ObjectMoved::ID
                        && self.last_cube_move.is_none_or(|at| now - at >= 2.)
                    {
                        self.last_cube_move = Some(now);
                        self.post_reaction("CubeMoved", now);
                    }
                }
                Event::Camera(frame) => {
                    if let Some(watcher) = &self.marker_watcher {
                        watcher.submit(image::DynamicImage::ImageRgb8(frame.image).to_luma8());
                    }
                }
                _ => {}
            }
        }
        self.safety_stop(client, now)?;
        let results = self
            .marker_results
            .as_ref()
            .and_then(|rx| rx.try_iter().last());
        if let Some(markers) = results {
            let mut newly_seen = false;
            for marker in &markers {
                let key = if let Some((cube, _)) = crate::markers::cube_marker(marker.marker_type) {
                    Some(format!("LIGHTCUBE{cube}"))
                } else if marker.marker_type == 2 {
                    Some("CHARGER".into())
                } else {
                    None
                };
                if let Some(key) = key {
                    if self
                        .object_seen
                        .insert(key, now)
                        .is_none_or(|last| now - last > 5.)
                    {
                        newly_seen = true;
                    }
                }
            }
            self.visible_markers = markers;
            if newly_seen {
                self.post_reaction("ObjectPositionUpdated", now);
            }
        }
        self.mood.values(now);
        for (id, states, rotation) in self.cube_lights.update(now) {
            if let Err(e) = client.set_cube_lights(id, states, rotation, Some(128)) {
                deferred.get_or_insert(e);
            }
        }
        if now - self.last_hiccup >= HICCUP_PERIOD {
            self.post_reaction("Hiccup", now);
            self.last_hiccup = now;
        }
        if now - self.last_tick < 1. {
            return deferred.map_or(Ok(()), Err);
        }
        self.last_tick = now;
        self.needs.update(now, &mut rand::thread_rng());
        // Bounded: a wants-to-run entry is not consumed by check, so an invalidated one
        // must not be retried forever.
        for _ in 0..=self.reactions.entries.len() {
            let context = self.context(client, now, false);
            let Some(entry) = self.reactions.check(&context).first().cloned() else {
                break;
            };
            if !self.reaction_still_valid(&entry.name, client) {
                // Invalidated while pending: discarded, try the next pending reaction.
                continue;
            }
            self.activate_behavior(&entry.behavior_id, Some(entry.name), client, now)?;
            break;
        }
        if self.freeplay && self.current_behavior.is_none() {
            let context = self.context(client, now, true);
            if let Some(id) = Activity::choose(
                "StrictPriorityFreeplay",
                &mut self.activities,
                &context,
                &mut rand::thread_rng(),
            ) {
                let activity = self
                    .activities
                    .get("StrictPriorityFreeplay")
                    .and_then(|a| a.current.clone());
                self.activate_behavior(&id, None, client, now)?;
                if let Some(a) = activity
                    .as_ref()
                    .and_then(|name| self.activities.get_mut(name))
                {
                    if let Some(c) = &mut a.chooser {
                        c.started(&id, now);
                    }
                }
                self.chosen_activity = activity;
            }
        }
        deferred.map_or(Ok(()), Err)
    }
    pub fn stop(&mut self, client: &mut Client) -> Result<()> {
        self.freeplay = false;
        if let Some(mut watcher) = self.marker_watcher.take() {
            watcher.stop();
        }
        let now = client.now();
        self.stop_behavior(client, now)?;
        let mut deferred: Option<crate::Error> = None;
        for (id, player) in &mut self.cube_lights.players {
            player.stop_all();
            if let Err(e) = client.set_cube_lights(
                *id,
                std::array::from_fn(|_| crate::lights::Color::OFF.solid(true)),
                0,
                Some(128),
            ) {
                deferred.get_or_insert(e);
            }
        }
        deferred.map_or(Ok(()), Err)
    }
}
