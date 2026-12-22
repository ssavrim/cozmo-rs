//! Repair, energy and play needs with piecewise decay, fullness cooldowns and actions.
use crate::{Error, Result, config};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};
/// The largest change of a need level, or random spread around it, that one action may have.
const MAX_ACTION_CHANGE: f64 = 1e6;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum NeedId {
    Repair,
    Energy,
    Play,
}
impl NeedId {
    pub const ALL: [Self; 3] = [Self::Repair, Self::Energy, Self::Play];
    pub fn name(self) -> &'static str {
        match self {
            Self::Repair => "Repair",
            Self::Energy => "Energy",
            Self::Play => "Play",
        }
    }
    pub fn index(self) -> usize {
        self as usize
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bracket {
    Full,
    Normal,
    Warning,
    Critical,
}
#[derive(Debug, Clone)]
pub struct ThresholdRate {
    pub threshold: f64,
    pub decay_per_minute: f64,
}
#[derive(Debug, Clone)]
pub struct ThresholdModifier {
    pub threshold: f64,
    pub multipliers: BTreeMap<NeedId, f64>,
}
#[derive(Debug, Clone)]
pub struct ActionDelta {
    pub action_id: String,
    pub deltas: [f64; 3],
    pub ranges: [f64; 3],
    pub cooldown_secs: f64,
}
#[derive(Debug, Clone)]
pub struct NeedsConfig {
    pub maximum: f64,
    pub minimum: f64,
    pub decay_period_seconds: f64,
    pub initial_levels: [f64; 3],
    pub brackets: [[f64; 3]; 3],
    pub connected_rates: [Vec<ThresholdRate>; 3],
    pub unconnected_rates: [Vec<ThresholdRate>; 3],
    pub connected_modifiers: [Vec<ThresholdModifier>; 3],
    pub fullness_cooldown_seconds: [f64; 3],
    pub broken_part_thresholds: Vec<f64>,
    pub actions: BTreeMap<String, ActionDelta>,
}
impl NeedsConfig {
    pub fn load(root: impl AsRef<Path>) -> Result<Self> {
        let base = root.as_ref().join("cozmo_resources/config/engine");
        Self::from_json(
            &config::load(base.join("needs_config.json"))?,
            &config::load(base.join("needs_decay_config.json"))?,
            &config::load(base.join("needs_action_config.json"))?,
        )
    }
    pub fn from_json(
        main: &serde_json::Value,
        decay: &serde_json::Value,
        action: &serde_json::Value,
    ) -> Result<Self> {
        let mut config = Self {
            maximum: config::number(main, "MaximumNeedLevel")?,
            minimum: config::number(main, "MinimumNeedLevel")?,
            decay_period_seconds: config::number(main, "DecayPeriodSeconds")?,
            initial_levels: [0.; 3],
            brackets: [[0.; 3]; 3],
            connected_rates: std::array::from_fn(|_| vec![]),
            unconnected_rates: std::array::from_fn(|_| vec![]),
            connected_modifiers: std::array::from_fn(|_| vec![]),
            fullness_cooldown_seconds: [0.; 3],
            broken_part_thresholds: vec![],
            actions: BTreeMap::new(),
        };
        if config.minimum > config.maximum {
            return Err(Error::Invalid("need limits"));
        }
        for n in NeedId::ALL {
            let i = n.index();
            let name = n.name();
            config.initial_levels[i] = config::number(main, &format!("InitialNeedLevel{name}"))?;
            config.fullness_cooldown_seconds[i] =
                config::number(main, &format!("FullnessDecayCooldown{name}"))?;
            for (j, b) in ["Full", "Normal", "Warning"].iter().enumerate() {
                config.brackets[i][j] = config::number(main, &format!("BracketLevel{name}{b}"))?;
            }
            for (prefix, rates) in [
                ("Connected", &mut config.connected_rates[i]),
                ("Unconnected", &mut config.unconnected_rates[i]),
            ] {
                if let Some(entries) =
                    decay["DecayRates"][format!("{prefix}DecayRates{name}")].as_array()
                {
                    for e in entries {
                        rates.push(ThresholdRate {
                            threshold: config::number(e, "Threshold")?,
                            decay_per_minute: config::number(e, "DecayPerMinute")?,
                        });
                    }
                    rates.sort_by(|a, b| b.threshold.total_cmp(&a.threshold));
                }
            }
            if let Some(entries) =
                decay["DecayModifiers"][format!("ConnectedDecayModifiers{name}")].as_array()
            {
                for e in entries {
                    let mut multipliers = BTreeMap::new();
                    for other in config::array(e, "OtherNeedsAffected")? {
                        multipliers.insert(
                            serde_json::from_value(other["OtherNeedID"].clone())?,
                            config::number(other, "Multiplier")?,
                        );
                    }
                    config.connected_modifiers[i].push(ThresholdModifier {
                        threshold: config::number(e, "Threshold")?,
                        multipliers,
                    });
                }
                config.connected_modifiers[i].sort_by(|a, b| b.threshold.total_cmp(&a.threshold));
            }
        }
        if let Some(object) = main.as_object() {
            for (key, v) in object {
                if key.starts_with("BrokenPartThreshold") {
                    config
                        .broken_part_thresholds
                        .push(config::finite_number(v).ok_or(Error::Invalid("part threshold"))?);
                }
            }
        }
        config.broken_part_thresholds.sort_by(|a, b| b.total_cmp(a));
        for entry in config::array(action, "actionDeltas")? {
            let action_id = config::string(entry, "actionId")?.to_string();
            let (mut deltas, mut ranges) = ([0.; 3], [0.; 3]);
            for (i, need) in NeedId::ALL.into_iter().enumerate() {
                let name = need.name().to_lowercase();
                deltas[i] = config::number_or(entry, &format!("{name}Delta"), 0.)?;
                ranges[i] = config::number_or(entry, &format!("{name}Range"), 0.)?;
                if deltas[i].abs() > MAX_ACTION_CHANGE
                    || !(0. ..=MAX_ACTION_CHANGE).contains(&ranges[i])
                {
                    return Err(Error::Invalid("need action delta or range"));
                }
            }
            let cooldown_secs = config::number_or(entry, "cooldownSecs", 0.)?;
            if cooldown_secs < 0. {
                return Err(Error::Invalid("need action cooldown"));
            }
            config.actions.insert(
                action_id.clone(),
                ActionDelta {
                    action_id,
                    deltas,
                    ranges,
                    cooldown_secs,
                },
            );
        }
        Ok(config)
    }
}
#[derive(Debug, Clone)]
pub struct NeedsModel {
    pub config: NeedsConfig,
    pub connected: bool,
    pub levels: [f64; 3],
    pub damaged_parts: Vec<bool>,
    next_decay: f64,
    last_decay: [f64; 3],
    cooldowns: [Option<(f64, f64)>; 3],
}
impl NeedsModel {
    pub fn new(config: NeedsConfig, now: f64) -> Self {
        let levels = config.initial_levels;
        let count = config.broken_part_thresholds.len();
        let next_decay = now + config.decay_period_seconds;
        Self {
            config,
            connected: true,
            levels,
            damaged_parts: vec![false; count],
            next_decay,
            last_decay: [now; 3],
            cooldowns: [None; 3],
        }
    }
    pub fn num_damaged_parts(&self) -> usize {
        self.damaged_parts.iter().filter(|v| **v).count()
    }
    pub fn bracket(&self, n: NeedId) -> Bracket {
        let i = n.index();
        for (j, b) in [Bracket::Full, Bracket::Normal, Bracket::Warning]
            .into_iter()
            .enumerate()
        {
            if self.levels[i] >= self.config.brackets[i][j] {
                return b;
            }
        }
        Bracket::Critical
    }
    pub fn update(&mut self, now: f64, rng: &mut impl RngExt) {
        let period = self.config.decay_period_seconds;
        if !now.is_finite() || !period.is_finite() || period <= 0. || now < self.next_decay {
            return;
        }
        self.next_decay += ((now - self.next_decay) / period).floor() * period + period;
        let mut multipliers = [1.; 3];
        if self.connected {
            for i in 0..3 {
                if let Some(modifier) = self.config.connected_modifiers[i]
                    .iter()
                    .find(|m| m.threshold <= self.levels[i])
                {
                    for (target, factor) in &modifier.multipliers {
                        multipliers[target.index()] *= factor;
                    }
                }
            }
        }
        for (i, multiplier) in multipliers.into_iter().enumerate() {
            if let Some((start, end)) = self.cooldowns[i] {
                if now <= end {
                    continue;
                }
                self.last_decay[i] += end - start;
                self.cooldowns[i] = None;
            }
            let mut minutes = (now - self.last_decay[i]) / 60.;
            let rates = if self.connected {
                &self.config.connected_rates[i]
            } else {
                &self.config.unconnected_rates[i]
            };
            let mut level = self.levels[i];
            for rate in rates.iter().skip_while(|r| r.threshold > self.levels[i]) {
                let speed = rate.decay_per_minute * multiplier;
                if minutes <= 0. || speed <= 0. {
                    break;
                }
                let to_floor = (level - rate.threshold) / speed;
                if minutes <= to_floor {
                    level -= minutes * speed;
                    break;
                }
                minutes -= to_floor;
                level = rate.threshold;
            }
            self.levels[i] = level.max(self.config.minimum);
            self.last_decay[i] = now;
        }
        self.damage_parts(rng);
    }
    fn damage_parts(&mut self, rng: &mut impl RngExt) {
        let target = self
            .config
            .broken_part_thresholds
            .iter()
            .take_while(|t| **t >= self.levels[0])
            .count();
        while self.num_damaged_parts() < target {
            let candidates: Vec<_> = self
                .damaged_parts
                .iter()
                .enumerate()
                .filter_map(|(i, v)| (!v).then_some(i))
                .collect();
            if candidates.is_empty() {
                break;
            }
            self.damaged_parts[candidates[rng.random_range(0..candidates.len())]] = true;
        }
    }
    pub fn apply_action(
        &mut self,
        name: &str,
        predicted: bool,
        now: f64,
        rng: &mut impl RngExt,
    ) -> bool {
        let Some(action) = self.config.actions.get(name).cloned() else {
            return false;
        };
        if !now.is_finite() {
            return false;
        }
        self.update(now, rng);
        let part = match name {
            "RepairHead" => Some(0),
            "RepairLift" => Some(1),
            "RepairTreads" => Some(2),
            _ => None,
        };
        if !predicted {
            if let Some(i) = part {
                if let Some(damaged) = self.damaged_parts.get_mut(i) {
                    *damaged = false;
                }
            }
        }
        for i in 0..3 {
            let previous = self.levels[i];
            let spread = action.ranges[i];
            // The fields are public: a range that is empty or not finite adds nothing.
            let delta = action.deltas[i]
                + if spread > 0. && spread <= MAX_ACTION_CHANGE {
                    rng.random_range(0.0..=2. * spread) - spread
                } else {
                    0.
                };
            let delta = if delta.is_finite() { delta } else { 0. };
            // Unlike `clamp`, this does not panic on limits that were changed to be inconsistent.
            let mut level = (previous + delta)
                .max(self.config.minimum)
                .min(self.config.maximum);
            let full = self.config.brackets[i][0];
            let reached = delta > 0. && level >= full;
            if i == 1 && reached && previous < full {
                level = self.config.maximum;
            }
            if i == 0 {
                let damaged = self.num_damaged_parts();
                let thresholds = &self.config.broken_part_thresholds;
                if damaged > 0 {
                    let upper = thresholds[damaged.min(thresholds.len()) - 1];
                    if upper < level {
                        level = upper - 1e-5;
                    }
                }
                if damaged < thresholds.len() {
                    let lower = thresholds[damaged];
                    if level < lower {
                        level = lower + 1e-5;
                    }
                }
            }
            self.levels[i] = level;
            if delta < 0. && i == 0 {
                self.damage_parts(rng);
            }
            if reached && !predicted {
                let start = self.cooldowns[i].map(|v| v.0).unwrap_or(now);
                self.cooldowns[i] = Some((start, now + self.config.fullness_cooldown_seconds[i]));
            }
        }
        if part.is_some() && self.num_damaged_parts() == 0 {
            self.levels[0] = self.config.maximum;
        }
        true
    }
}
