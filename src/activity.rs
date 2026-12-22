//! Pure activity and behavior selection with explicit observations and time.
use crate::{
    Error, Result, config,
    emotions::DecayGraph,
    needs::{Bracket, NeedId, NeedsModel},
};
use rand::RngExt;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
#[derive(Debug, Clone, Default)]
pub struct SelectionContext {
    pub now: f64,
    pub need_levels: BTreeMap<NeedId, f64>,
    pub need_brackets: BTreeMap<NeedId, Bracket>,
    pub mood: BTreeMap<String, f64>,
    pub runnable: Option<BTreeSet<String>>,
    pub running: BTreeSet<String>,
    pub last_on_treads: Option<f64>,
    pub running_reaction: Option<String>,
    pub interruptible: BTreeSet<(String, String)>,
    pub carrying_block: bool,
    pub wants_to_run: BTreeSet<String>,
}
impl SelectionContext {
    pub fn is_runnable(&self, id: &str) -> bool {
        self.runnable.as_ref().is_none_or(|set| set.contains(id))
    }
    pub fn set_needs(&mut self, needs: &NeedsModel) {
        for n in NeedId::ALL {
            self.need_levels.insert(n, needs.levels[n.index()]);
            self.need_brackets.insert(n, needs.bracket(n));
        }
    }
}
fn graph(v: Option<&Value>) -> Result<Option<DecayGraph>> {
    v.filter(|v| !v.is_null())
        .map(DecayGraph::from_json)
        .transpose()
}
#[derive(Debug, Clone, Default)]
struct BehaviorState {
    running: bool,
    start: f64,
    last_stop: Option<f64>,
    no_penalty_until: f64,
}
#[derive(Debug, Clone)]
struct Choice {
    id: String,
    flat: f64,
    repetition: Option<DecayGraph>,
    running: Option<DecayGraph>,
}
#[derive(Debug, Clone)]
pub struct BehaviorChooser {
    pub choice_type: String,
    pub iteration: usize,
    bonus: Option<DecayGraph>,
    entries: Vec<Choice>,
    states: BTreeMap<String, BehaviorState>,
}
impl BehaviorChooser {
    pub fn from_json(v: &Value) -> Result<Self> {
        let mut entries = vec![];
        for b in v["behaviors"].as_array().cloned().unwrap_or_default() {
            let id = b
                .as_str()
                .map(str::to_string)
                .or_else(|| b["behaviorID"].as_str().map(str::to_string))
                .ok_or(Error::Invalid("behavior choice"))?;
            entries.push(Choice {
                id,
                flat: b["scoring"]["flatScore"].as_f64().unwrap_or(0.),
                repetition: graph(b["scoring"].get("repetitionPenalty"))?,
                running: graph(b["scoring"].get("runningPenalty"))?,
            });
        }
        let states = entries
            .iter()
            .map(|e| (e.id.clone(), BehaviorState::default()))
            .collect();
        Ok(Self {
            choice_type: config::string(v, "type")?.into(),
            iteration: 0,
            bonus: graph(v.get("scoreBonusForCurrentBehavior"))?,
            entries,
            states,
        })
    }
    pub fn reset(&mut self) {
        self.iteration = 0;
        for state in self.states.values_mut() {
            *state = Default::default();
        }
    }
    pub fn started(&mut self, id: &str, now: f64) {
        if let Some(s) = self.states.get_mut(id) {
            s.running = true;
            s.start = now;
        }
    }
    pub fn stopped(&mut self, id: &str, now: f64, immediate: bool) {
        if let Some(s) = self.states.get_mut(id) {
            s.running = false;
            s.last_stop = Some(now);
            if !immediate {
                s.no_penalty_until = now + 1.;
            }
        }
    }
    pub fn score(&self, id: &str, c: &SelectionContext) -> f64 {
        let Some(e) = self.entries.iter().find(|e| e.id == id) else {
            return 0.;
        };
        let state = &self.states[id];
        if state.running {
            return e.flat
                * e.running
                    .as_ref()
                    .map(|g| g.evaluate(c.now - state.start))
                    .unwrap_or(1.);
        }
        if !c.is_runnable(id) {
            return 0.;
        }
        e.flat
            * if let (Some(graph), Some(at)) = (&e.repetition, state.last_stop) {
                if c.now >= state.no_penalty_until {
                    graph.evaluate(c.now - at)
                } else {
                    1.
                }
            } else {
                1.
            }
    }
    pub fn sorted_choices(
        &self,
        c: &SelectionContext,
        rng: &mut impl RngExt,
    ) -> Option<Vec<String>> {
        if self.choice_type == "Selection" {
            return None;
        }
        if self.choice_type == "StrictPriority" {
            return Some(
                self.entries
                    .iter()
                    .filter(|e| self.states[&e.id].running || c.is_runnable(&e.id))
                    .map(|e| e.id.clone())
                    .collect(),
            );
        }
        let mut scores = Vec::new();
        if self.choice_type == "Scoring" {
            for e in &self.entries {
                let mut score = self.score(&e.id, c);
                if score <= 0. {
                    continue;
                }
                let state = &self.states[&e.id];
                if state.running {
                    score = (self
                        .bonus
                        .as_ref()
                        .map(|g| g.evaluate(c.now - state.start))
                        .unwrap_or(0.)
                        + score
                        + 0.1)
                        .max(0.01);
                } else {
                    score += rng.random_range(0.0..=0.1);
                }
                scores.push((e.id.clone(), score));
            }
            scores.sort_by(|a, b| b.1.total_cmp(&a.1));
        }
        Some(scores.into_iter().map(|(id, _)| id).collect())
    }
    pub fn choose(&self, c: &SelectionContext, rng: &mut impl RngExt) -> Option<String> {
        self.sorted_choices(c, rng)?.into_iter().next()
    }
}
#[derive(Debug, Clone)]
pub struct ActivityStrategy {
    pub kind: String,
    pub can_end: f64,
    pub should_end: f64,
    pub cooldown_base: f64,
    pub cooldown_randomness: f64,
    pub cooldown: f64,
    pub recent_treads: f64,
    pub need: Option<NeedId>,
    need_cooldown: Option<DecayGraph>,
    need_randomness: Option<DecayGraph>,
    wants: Option<Value>,
    higher: Option<Value>,
}
impl ActivityStrategy {
    pub fn from_json(v: &Value) -> Result<Self> {
        let base = v["cooldownBaseSecs"].as_f64().unwrap_or(-1.);
        Ok(Self {
            kind: config::string(v, "type")?.into(),
            can_end: v["activityCanEndDurationSecs"].as_f64().unwrap_or(-1.),
            should_end: v["activityShouldEndDurationSecs"].as_f64().unwrap_or(60.),
            cooldown_base: base,
            cooldown_randomness: v["cooldownRandomnessSecs"].as_f64().unwrap_or(0.),
            cooldown: base,
            recent_treads: v["requiredRecentOnTreadsEventSecs"].as_f64().unwrap_or(-1.),
            need: v
                .get("needId")
                .filter(|v| !v.is_null())
                .map(|v| serde_json::from_value(v.clone()))
                .transpose()?,
            need_cooldown: graph(v.get("needCooldownGraph"))?,
            need_randomness: graph(v.get("needCooldownRandomnessGraph"))?,
            wants: v.get("wantsToRunStrategyConfig").cloned(),
            higher: v.get("higherPriorityStrategyConfig").cloned(),
        })
    }
    fn unsupported(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "SevereNeedTransition" | "Spark" | "Pyramid" | "PlayWithHumans"
        )
    }
    fn in_bracket(c: &SelectionContext, v: Option<&Value>) -> bool {
        let Some(v) = v else {
            return false;
        };
        if v["strategyType"] != "InNeedsBracket" {
            return false;
        }
        let Ok(need) = serde_json::from_value::<NeedId>(v["need"].clone()) else {
            return false;
        };
        let bracket = match v["needBracket"].as_str().unwrap_or("") {
            "Full" => Bracket::Full,
            "Normal" => Bracket::Normal,
            "Warning" => Bracket::Warning,
            "Critical" => Bracket::Critical,
            _ => return false,
        };
        c.need_brackets.get(&need) == Some(&bracket)
    }
    pub fn update_needs(&mut self, c: &SelectionContext) {
        if self.kind != "NeedBasedCooldown" {
            return;
        }
        if let Some(level) = self.need.and_then(|n| c.need_levels.get(&n)) {
            if let Some(g) = &self.need_cooldown {
                self.cooldown_base = g.evaluate(*level);
                self.cooldown = self.cooldown_base;
            }
            if let Some(g) = &self.need_randomness {
                self.cooldown_randomness = g.evaluate(*level);
            }
        }
    }
    pub fn wants_to_start(
        &mut self,
        c: &SelectionContext,
        last_end: Option<f64>,
        rng: &mut impl RngExt,
    ) -> bool {
        if self.unsupported() {
            return false;
        }
        if self.cooldown > 1e-5 {
            if let Some(at) = last_end {
                if c.now < at + self.cooldown {
                    return false;
                }
                self.cooldown =
                    self.cooldown_base + rng.random_range(0.0..=self.cooldown_randomness.max(0.));
            }
        }
        if self.recent_treads > 1e-5 {
            let Some(at) = c.last_on_treads else {
                return false;
            };
            if at <= 1e-5
                || last_end.is_some_and(|end| at <= end)
                || c.now - at >= self.recent_treads
            {
                return false;
            }
        }
        self.kind != "Needs" || Self::in_bracket(c, self.wants.as_ref())
    }
    pub fn wants_to_end(&self, c: &SelectionContext, start: f64) -> bool {
        if self.unsupported() {
            return true;
        }
        if self.can_end > 1e-5 && c.now < start + self.can_end - 1e-5 {
            return false;
        }
        if self.should_end > 1e-5 && start + self.should_end + 1e-5 < c.now {
            return true;
        }
        self.kind == "Needs"
            && (Self::in_bracket(c, self.higher.as_ref())
                || !Self::in_bracket(c, self.wants.as_ref()))
    }
}
#[derive(Debug, Clone)]
pub struct Activity {
    pub id: String,
    pub activity_type: String,
    pub strategy: ActivityStrategy,
    pub chooser: Option<BehaviorChooser>,
    pub params: Value,
    pub sub_activities: Vec<(String, i64)>,
    pub current: Option<String>,
    start: f64,
    last_end: BTreeMap<String, f64>,
}
impl Activity {
    pub fn from_json(v: &Value) -> Result<Self> {
        let typ = config::string(v, "activityType")?;
        let chooser = if matches!(typ, "BehaviorsOnly" | "Socialize" | "NeedsExpression") {
            v.get("behaviorChooser")
                .map(BehaviorChooser::from_json)
                .transpose()?
        } else if typ == "Feeding" {
            v.get("universalChooser")
                .map(|a| {
                    BehaviorChooser::from_json(
                        &serde_json::json!({"type":"StrictPriority","behaviors":a["behaviors"]}),
                    )
                })
                .transpose()?
        } else {
            None
        };
        let mut sub = Vec::new();
        if let Some(list) = v["subActivities"].as_array() {
            for s in list {
                sub.push((
                    config::string(s, "activityID")?.into(),
                    s["activityPriority"].as_i64().unwrap_or(0),
                ));
            }
        }
        sub.sort_by_key(|s| s.1);
        Ok(Self {
            id: config::string(v, "activityID")?.into(),
            activity_type: typ.into(),
            strategy: ActivityStrategy::from_json(&v["activityStrategy"])?,
            chooser,
            params: v.clone(),
            sub_activities: sub,
            current: None,
            start: 0.,
            last_end: BTreeMap::new(),
        })
    }
    pub fn choose(
        id: &str,
        map: &mut BTreeMap<String, Activity>,
        c: &SelectionContext,
        rng: &mut impl RngExt,
    ) -> Option<String> {
        Self::choose_depth(id, map, c, rng, 0)
    }
    fn choose_depth(
        id: &str,
        map: &mut BTreeMap<String, Activity>,
        c: &SelectionContext,
        rng: &mut impl RngExt,
        depth: usize,
    ) -> Option<String> {
        if depth > 16 {
            return None;
        }
        let mut activity = map.remove(id)?;
        let result = if activity.activity_type != "StrictPriority" {
            activity.chooser.as_ref().and_then(|ch| ch.choose(c, rng))
        } else {
            let mut result = None;
            for _ in 0..5 {
                if let Some(current) = activity.current.clone() {
                    if map
                        .get(&current)
                        .is_some_and(|a| !a.strategy.wants_to_end(c, activity.start))
                    {
                        result = Self::choose_depth(&current, map, c, rng, depth + 1);
                        if result.is_some() {
                            break;
                        }
                    }
                    activity.last_end.insert(current, c.now);
                }
                activity.current = None;
                for (sub, _) in &activity.sub_activities {
                    if let Some(a) = map.get_mut(sub) {
                        a.strategy.update_needs(c);
                        if a.strategy
                            .wants_to_start(c, activity.last_end.get(sub).copied(), rng)
                        {
                            activity.current = Some(sub.clone());
                            activity.start = c.now;
                            break;
                        }
                    }
                }
                if activity.current.is_none() {
                    break;
                }
            }
            result
        };
        map.insert(id.into(), activity);
        result
    }
    pub fn load(root: impl AsRef<Path>) -> Result<BTreeMap<String, Self>> {
        let base = root
            .as_ref()
            .join("cozmo_resources/config/engine/behaviorSystem");
        let mut files = Vec::new();
        for name in ["activities_config.json", "behavior_system_config.json"] {
            let path = base.join(name);
            if path.is_file() {
                files.push(path);
            }
        }
        if base.join("activities").is_dir() {
            files.extend(config::files(base.join("activities"), "json")?);
        }
        let mut map = BTreeMap::new();
        for path in files {
            let v = config::load(path)?;
            let values = v.as_array().cloned().unwrap_or_else(|| vec![v]);
            for v in values {
                let a = Self::from_json(&v)?;
                map.insert(a.id.clone(), a);
            }
        }
        Ok(map)
    }
}
