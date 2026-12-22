//! Behavior configurations and reaction-trigger arbitration.
use crate::{Result, activity::SelectionContext, config, emotions::DecayGraph};
use rand::RngExt;
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
pub const REACTION_TRIGGER_ORDER: [&str; 21] = [
    "CliffDetected",
    "CubeMoved",
    "FacePositionUpdated",
    "FistBump",
    "Frustration",
    "Hiccup",
    "MotorCalibration",
    "NoPreDockPoses",
    "ObjectPositionUpdated",
    "PlacedOnCharger",
    "PetInitialDetection",
    "RobotFalling",
    "RobotPickedUp",
    "RobotPlacedOnSlope",
    "ReturnedToTreads",
    "RobotOnBack",
    "RobotOnFace",
    "RobotOnSide",
    "RobotShaken",
    "Sparked",
    "UnexpectedMovement",
];
/// Reactions that protect the robot or report that it is no longer safely on its treads. They are
/// arbitrated before every other reaction, in this order.
pub const SAFETY_REACTION_ORDER: [&str; 10] = [
    "CliffDetected",
    "RobotFalling",
    "RobotPickedUp",
    "RobotOnBack",
    "RobotOnFace",
    "RobotOnSide",
    "RobotShaken",
    "UnexpectedMovement",
    "Sparked",
    "RobotPlacedOnSlope",
];
/// Seconds a notified reaction stays pending while it cannot run yet. A reaction describes the
/// moment it was notified: playing it long afterwards would act on a situation that has passed.
pub const REACTION_NOTIFICATION_TTL_SECS: f64 = 5.;
fn reaction_priority(name: &str) -> (usize, usize) {
    if let Some(position) = SAFETY_REACTION_ORDER.iter().position(|s| *s == name) {
        (0, position)
    } else {
        (
            1,
            REACTION_TRIGGER_ORDER
                .iter()
                .position(|s| *s == name)
                .unwrap_or(REACTION_TRIGGER_ORDER.len()),
        )
    }
}
#[derive(Debug, Clone)]
pub struct BehaviorConfig {
    pub id: String,
    pub class_name: String,
    pub required_unlock_id: Option<String>,
    pub anim_triggers: Vec<String>,
    pub need: Option<String>,
    pub need_bracket: Option<String>,
    pub cooldown: Option<DecayGraph>,
    pub params: Value,
}
impl BehaviorConfig {
    pub fn from_json(v: &Value) -> Result<Self> {
        Ok(Self {
            id: config::string(v, "behaviorID")?.into(),
            class_name: config::string(v, "behaviorClass")?.into(),
            required_unlock_id: v["requiredUnlockId"].as_str().map(str::to_string),
            anim_triggers: v["animTriggers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            need: v["need"].as_str().map(str::to_string),
            need_bracket: v["needBracket"].as_str().map(str::to_string),
            cooldown: v.get("cooldown").map(DecayGraph::from_json).transpose()?,
            params: v.clone(),
        })
    }
    pub fn implemented(&self) -> bool {
        matches!(
            self.class_name.as_str(),
            "PlayAnim" | "PlayArbitraryAnim" | "ReactToCliff" | "DriveOffCharger"
        )
    }
    pub fn load(root: impl AsRef<Path>) -> Result<BTreeMap<String, Self>> {
        let mut out = BTreeMap::new();
        for file in config::files(
            root.as_ref()
                .join("cozmo_resources/config/engine/behaviorSystem/behaviors"),
            "json",
        )? {
            let b = Self::from_json(&config::load(file)?)?;
            out.insert(b.id.clone(), b);
        }
        Ok(out)
    }
}
#[derive(Debug, Clone)]
pub struct ObjectiveTriggerParams {
    pub objective: String,
    pub cooldown_secs: f64,
    pub probability: f64,
    pub expiration_secs: f64,
}
#[derive(Debug, Clone)]
pub struct ReactionTrigger {
    pub name: String,
    pub behavior_id: String,
    pub should_resume_last: bool,
    pub objective_triggers: Option<Vec<ObjectiveTriggerParams>>,
    pub max_confidence: Option<f64>,
    pub cooldown_secs: Option<f64>,
    pub wants_to_run_type: Option<String>,
}
impl ReactionTrigger {
    pub fn from_json(v: &Value) -> Result<Self> {
        let objectives = v
            .get("behaviorObjectiveTriggerParams")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|v| {
                        Ok(ObjectiveTriggerParams {
                            objective: config::string(v, "behaviorObjective")?.into(),
                            cooldown_secs: config::number(v, "triggerCooldownTime_s")?,
                            probability: config::number(v, "triggerProbability")?,
                            expiration_secs: config::number(v, "triggerExpiration_s")?,
                        })
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;
        Ok(Self {
            name: config::string(v, "reactionTrigger")?.into(),
            behavior_id: config::string(v, "behaviorID")?.into(),
            should_resume_last: v["genericStrategyParams"]["shouldResumeLast"]
                .as_bool()
                .unwrap_or(false),
            objective_triggers: objectives,
            max_confidence: v["frustrationParams"]["maxConfidence"].as_f64(),
            cooldown_secs: v["frustrationParams"]["cooldownTime_s"].as_f64(),
            wants_to_run_type: v["wantsToRunStrategyConfig"]["strategyType"]
                .as_str()
                .map(str::to_string),
        })
    }
    pub fn load(root: impl AsRef<Path>) -> Result<Vec<Self>> {
        config::array(
            &config::load(root.as_ref().join(
                "cozmo_resources/config/engine/behaviorSystem/reactionTrigger_behavior_map.json",
            ))?,
            "reactionTriggerBehaviorMap",
        )?
        .iter()
        .map(Self::from_json)
        .collect()
    }
}
#[derive(Debug)]
pub struct ReactionTriggerManager {
    pub entries: Vec<ReactionTrigger>,
    locks: BTreeMap<String, usize>,
    notified: Vec<Option<f64>>,
    armed: BTreeMap<usize, f64>,
    last_fist: Option<f64>,
    last_frustration: BTreeMap<usize, f64>,
}
impl ReactionTriggerManager {
    pub fn new(mut entries: Vec<ReactionTrigger>) -> Self {
        entries.sort_by_key(|e| reaction_priority(&e.name));
        let n = entries.len();
        Self {
            entries,
            locks: BTreeMap::new(),
            notified: vec![None; n],
            armed: BTreeMap::new(),
            last_fist: None,
            last_frustration: BTreeMap::new(),
        }
    }
    pub fn lock(&mut self, trigger: &str) {
        *self.locks.entry(trigger.into()).or_default() += 1;
    }
    pub fn unlock(&mut self, trigger: &str) {
        if let Some(n) = self.locks.get_mut(trigger) {
            *n = n.saturating_sub(1);
        }
    }
    pub fn notify(&mut self, trigger: &str, now: f64) {
        if !now.is_finite() {
            return;
        }
        self.notified.resize(self.entries.len(), None);
        for (i, e) in self.entries.iter().enumerate() {
            if e.name == trigger {
                self.notified[i] = Some(now);
            }
        }
    }
    pub fn objective_achieved(&mut self, objective: &str, now: f64, rng: &mut impl RngExt) {
        if !now.is_finite() {
            return;
        }
        for (i, e) in self.entries.iter().enumerate() {
            for p in e.objective_triggers.iter().flatten() {
                if p.objective == objective
                    && p.cooldown_secs >= 0.
                    && p.probability > 0.
                    && p.probability <= 1.
                    && p.expiration_secs > 0.
                    && self.last_fist.is_none_or(|at| now - at > p.cooldown_secs)
                    && rng.random_range(0.0..1.0) < p.probability
                {
                    self.armed.insert(i, now + p.expiration_secs);
                }
            }
        }
    }
    /// Arbitrate the pending reactions and return the single winner, if any.
    ///
    /// Only the winner is consumed. The others stay pending until they win a later check or their
    /// notification expires, so a safety reaction can never be silently eaten by a less urgent
    /// one that happened to fire in the same tick.
    pub fn check(&mut self, c: &SelectionContext) -> Vec<ReactionTrigger> {
        if !c.now.is_finite() {
            return Vec::new();
        }
        self.notified.resize(self.entries.len(), None);
        for i in 0..self.entries.len() {
            let e = self.entries[i].clone();
            if self.notified[i]
                .is_some_and(|at| at > c.now || c.now - at > REACTION_NOTIFICATION_TTL_SECS)
            {
                self.notified[i] = None;
            }
            if c.running_reaction.as_deref() == Some(e.name.as_str()) {
                // The reaction is already running: a fresh notification of the same trigger must
                // not restart it, now or after it ends.
                self.notified[i] = None;
                continue;
            }
            if self.locks.get(&e.name).copied().unwrap_or(0) > 0 {
                continue;
            }
            if c.running_reaction.as_ref().is_some_and(|running| {
                !c.interruptible.contains(&(e.name.clone(), running.clone()))
            }) {
                continue;
            }
            let running = c.running.contains(&e.behavior_id);
            let runnable = running || c.is_runnable(&e.behavior_id);
            let trigger = if e.objective_triggers.is_some() {
                if self.armed.get(&i).is_some_and(|end| c.now > *end) {
                    self.armed.remove(&i);
                }
                self.armed.contains_key(&i)
                    && !running
                    && !c.carrying_block
                    && c.is_runnable(&e.behavior_id)
            } else if let Some(max) = e.max_confidence {
                c.running_reaction.as_deref() != Some("Frustration")
                    && c.mood.get("Confident").is_some_and(|v| *v < max)
                    && e.cooldown_secs.is_none_or(|cd| {
                        self.last_frustration
                            .get(&i)
                            .is_none_or(|at| c.now - at > cd)
                    })
                    && runnable
            } else if let Some(kind) = &e.wants_to_run_type {
                c.wants_to_run.contains(kind) && runnable
            } else {
                self.notified[i].is_some() && runnable
            };
            if !trigger {
                continue;
            }
            self.notified[i] = None;
            if e.objective_triggers.is_some() {
                self.armed.remove(&i);
                self.last_fist = Some(c.now);
            }
            if e.max_confidence.is_some() {
                self.last_frustration.insert(i, c.now);
            }
            return vec![e];
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> ReactionTrigger {
        ReactionTrigger {
            name: name.into(),
            behavior_id: format!("{name}Behavior"),
            should_resume_last: false,
            objective_triggers: None,
            max_confidence: None,
            cooldown_secs: None,
            wants_to_run_type: None,
        }
    }
    fn context(now: f64) -> SelectionContext {
        SelectionContext {
            now,
            ..Default::default()
        }
    }
    fn names(fired: Vec<ReactionTrigger>) -> Vec<String> {
        fired.into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn safety_reaction_wins_and_the_loser_stays_pending() {
        let mut manager =
            ReactionTriggerManager::new(vec![entry("Hiccup"), entry("CliffDetected")]);
        manager.notify("Hiccup", 10.);
        manager.notify("CliffDetected", 10.);
        assert_eq!(names(manager.check(&context(10.))), ["CliffDetected"]);
        // The hiccup was not consumed by the cliff reaction: it fires on the next check.
        assert_eq!(names(manager.check(&context(11.))), ["Hiccup"]);
        assert!(manager.check(&context(12.)).is_empty());
    }

    #[test]
    fn picked_up_wins_over_hiccup() {
        let mut manager =
            ReactionTriggerManager::new(vec![entry("Hiccup"), entry("RobotPickedUp")]);
        manager.notify("Hiccup", 0.);
        manager.notify("RobotPickedUp", 0.);
        assert_eq!(names(manager.check(&context(0.))), ["RobotPickedUp"]);
    }

    #[test]
    fn pending_reaction_expires() {
        let mut manager = ReactionTriggerManager::new(vec![entry("Hiccup")]);
        manager.notify("Hiccup", 0.);
        manager.lock("Hiccup");
        assert!(manager.check(&context(1.)).is_empty());
        manager.unlock("Hiccup");
        assert!(
            manager
                .check(&context(REACTION_NOTIFICATION_TTL_SECS + 1.))
                .is_empty()
        );
    }

    #[test]
    fn running_reaction_is_not_restarted_by_its_own_trigger() {
        let mut manager = ReactionTriggerManager::new(vec![entry("CliffDetected")]);
        manager.notify("CliffDetected", 0.);
        let mut running = context(0.);
        running.running_reaction = Some("CliffDetected".into());
        running.running.insert("CliffDetectedBehavior".into());
        assert!(manager.check(&running).is_empty());
        // Nor does it fire again once the reaction has ended.
        assert!(manager.check(&context(1.)).is_empty());
    }

    #[test]
    fn non_finite_time_fires_nothing() {
        let mut manager = ReactionTriggerManager::new(vec![entry("CliffDetected")]);
        manager.notify("CliffDetected", f64::NAN);
        assert!(manager.check(&context(0.)).is_empty());
        manager.notify("CliffDetected", 0.);
        assert!(manager.check(&context(f64::NAN)).is_empty());
        assert_eq!(names(manager.check(&context(0.))), ["CliffDetected"]);
    }
}
