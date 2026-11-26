//! Behavior configurations and reaction-trigger arbitration.
use crate::{Result, activity::SelectionContext, config, emotions::DecayGraph};
use rand::Rng;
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
    notified: Vec<bool>,
    armed: BTreeMap<usize, f64>,
    last_fist: Option<f64>,
    last_frustration: BTreeMap<usize, f64>,
}
impl ReactionTriggerManager {
    pub fn new(mut entries: Vec<ReactionTrigger>) -> Self {
        entries.sort_by_key(|e| {
            REACTION_TRIGGER_ORDER
                .iter()
                .position(|s| *s == e.name)
                .unwrap_or(REACTION_TRIGGER_ORDER.len())
        });
        let n = entries.len();
        Self {
            entries,
            locks: BTreeMap::new(),
            notified: vec![false; n],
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
    pub fn notify(&mut self, trigger: &str) {
        for (i, e) in self.entries.iter().enumerate() {
            if e.name == trigger {
                self.notified[i] = true;
            }
        }
    }
    pub fn objective_achieved(&mut self, objective: &str, now: f64, rng: &mut impl Rng) {
        for (i, e) in self.entries.iter().enumerate() {
            for p in e.objective_triggers.iter().flatten() {
                if p.objective == objective
                    && p.cooldown_secs >= 0.
                    && p.probability > 0.
                    && p.probability <= 1.
                    && p.expiration_secs > 0.
                    && self.last_fist.is_none_or(|at| now - at > p.cooldown_secs)
                    && rng.gen_range(0.0..1.0) < p.probability
                {
                    self.armed.insert(i, now + p.expiration_secs);
                }
            }
        }
    }
    pub fn check(&mut self, c: &SelectionContext) -> Vec<ReactionTrigger> {
        let mut fired = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            if self.locks.get(&e.name).copied().unwrap_or(0) > 0 {
                continue;
            }
            if let Some(running) = &c.running_reaction {
                if running != &e.name
                    && !c.interruptible.contains(&(e.name.clone(), running.clone()))
                {
                    continue;
                }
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
                self.notified[i] && runnable
            };
            if !trigger {
                continue;
            }
            fired.push(e.clone());
            self.notified[i] = false;
            if e.objective_triggers.is_some() {
                self.armed.remove(&i);
                self.last_fist = Some(c.now);
            }
            if e.max_confidence.is_some() {
                self.last_frustration.insert(i, c.now);
            }
        }
        fired
    }
}
