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
        self.reactions.notify(trigger);
    }
    pub fn stop_behavior(&mut self, client: &mut Client, now: f64) -> Result<()> {
        if let Some(id) = self.current_behavior.take() {
            // A behavior that is not implemented started nothing.
            if self
                .behaviors
                .get(&id)
                .is_some_and(BehaviorConfig::implemented)
            {
                client.cancel_anim()?;
            }
            if let Some(activity) = self
                .chosen_activity
                .take()
                .and_then(|id| self.activities.get_mut(&id))
            {
                if let Some(chooser) = &mut activity.chooser {
                    chooser.stopped(&id, now, true);
                }
            }
        }
        self.running_reaction = None;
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
        match config.class_name.as_str() {
            "PlayAnim" | "PlayArbitraryAnim" => {
                if let Some(trigger) = config.anim_triggers.first() {
                    if client.play_anim_group(trigger)?.is_none() {
                        client.emit(Event::BehaviorDone);
                    }
                } else {
                    client.emit(Event::BehaviorDone);
                }
            }
            "ReactToCliff" => {
                if client.play_anim_group("ReactToCliff")?.is_none() {
                    client.emit(Event::BehaviorDone);
                }
            }
            // Driving off the charger and the behaviors that are not implemented end at once, as in PyCozmo:
            // a behavior that never ends would keep all the others from running.
            _ => client.emit(Event::BehaviorDone),
        }
        Ok(())
    }
    pub fn update(&mut self, client: &mut Client) -> Result<()> {
        let now = client.now();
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
                                    client.set_cube_lights(id, states, rotation, Some(128))?;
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
            client.set_cube_lights(id, states, rotation, Some(128))?;
        }
        if now - self.last_hiccup >= HICCUP_PERIOD {
            self.post_reaction("Hiccup", now);
            self.last_hiccup = now;
        }
        if now - self.last_tick < 1. {
            return Ok(());
        }
        self.last_tick = now;
        self.needs.update(now, &mut rand::thread_rng());
        let context = self.context(client, now, false);
        if let Some(entry) = self.reactions.check(&context).last().cloned() {
            self.activate_behavior(&entry.behavior_id, Some(entry.name), client, now)?;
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
        Ok(())
    }
    pub fn stop(&mut self, client: &mut Client) -> Result<()> {
        self.freeplay = false;
        if let Some(mut watcher) = self.marker_watcher.take() {
            watcher.stop();
        }
        let now = client.now();
        self.stop_behavior(client, now)?;
        for (id, player) in &mut self.cube_lights.players {
            player.stop_all();
            client.set_cube_lights(
                *id,
                std::array::from_fn(|_| crate::lights::Color::OFF.solid(true)),
                0,
                Some(128),
            )?;
        }
        Ok(())
    }
}
