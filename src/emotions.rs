//! Mood decay and repetition penalties, driven by explicit monotonic timestamps.
use crate::{Error, Result, config};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub x: f64,
    pub y: f64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecayGraph {
    pub nodes: Vec<Node>,
}
impl DecayGraph {
    pub fn constant(value: f64) -> Self {
        Self {
            nodes: vec![Node { x: 0., y: value }],
        }
    }
    pub fn from_json(value: &serde_json::Value) -> Result<Self> {
        let graph: Self = serde_json::from_value(value.clone())?;
        if graph.nodes.is_empty()
            || graph
                .nodes
                .iter()
                .any(|n| !n.x.is_finite() || !n.y.is_finite())
            || graph.nodes.windows(2).any(|w| w[0].x > w[1].x)
        {
            return Err(Error::Invalid("decay graph"));
        }
        Ok(graph)
    }
    pub fn evaluate(&self, x: f64) -> f64 {
        let Some(first) = self.nodes.first() else {
            return 0.;
        };
        if x <= first.x {
            return first.y;
        }
        for w in self.nodes.windows(2) {
            if x < w[1].x {
                return w[0].y + (w[1].y - w[0].y) * (x - w[0].x) / (w[1].x - w[0].x);
            }
        }
        self.nodes.last().unwrap().y
    }
}
#[derive(Debug, Clone)]
pub struct EmotionType {
    pub name: String,
    pub decay_graph: DecayGraph,
    pub repetition_penalty: DecayGraph,
    pub min: f64,
    pub max: f64,
    pub age: f64,
    pub last_update: f64,
    pub value: f64,
}
impl EmotionType {
    pub fn new(name: impl Into<String>, graph: DecayGraph, penalty: DecayGraph, now: f64) -> Self {
        Self {
            name: name.into(),
            decay_graph: graph,
            repetition_penalty: penalty,
            min: -1.,
            max: 1.,
            age: 0.,
            last_update: now,
            value: 0.,
        }
    }
    pub fn update(&mut self, now: f64) {
        let dt = (now - self.last_update).max(0.);
        self.last_update = now;
        if dt == 0. {
            return;
        }
        let before = self.decay_graph.evaluate(self.age);
        self.age += dt;
        let after = self.decay_graph.evaluate(self.age);
        let ratio = if before > 1e-5 { after / before } else { after };
        self.value = (self.value * ratio).clamp(self.min, self.max);
    }
    pub fn set(&mut self, value: f64, now: f64) {
        self.update(now);
        self.age = 0.;
        self.value = value.clamp(self.min, self.max);
    }
    pub fn add(&mut self, delta: f64, now: f64) {
        self.update(now);
        let previous = self.value;
        self.value = (previous + delta).clamp(self.min, self.max);
        if (previous >= 0.) != (self.value >= 0.)
            || (delta.abs() > 0.05 && (previous >= 0.) == (delta >= 0.))
        {
            self.age = 0.;
        }
    }
}
#[derive(Debug, Clone)]
pub struct EmotionEvent {
    pub name: String,
    pub affectors: BTreeMap<String, f64>,
    pub repetition_penalty: Option<DecayGraph>,
}
impl EmotionEvent {
    pub fn from_json(v: &serde_json::Value) -> Result<Self> {
        let affectors = config::array(v, "emotionAffectors")?
            .iter()
            .map(|a| {
                Ok((
                    config::string(a, "emotionType")?.into(),
                    config::number(a, "value")?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            name: config::string(v, "name")?.into(),
            affectors,
            repetition_penalty: v
                .get("repetitionPenalty")
                .map(DecayGraph::from_json)
                .transpose()?,
        })
    }
}
#[derive(Debug, Clone)]
pub struct Mood {
    pub emotions: BTreeMap<String, EmotionType>,
    pub events: BTreeMap<String, EmotionEvent>,
    pub default_penalty: DecayGraph,
    last_events: BTreeMap<String, f64>,
}
impl Mood {
    pub fn new(
        emotions: BTreeMap<String, EmotionType>,
        events: BTreeMap<String, EmotionEvent>,
    ) -> Self {
        let default_penalty = emotions
            .values()
            .next()
            .map(|e| e.repetition_penalty.clone())
            .unwrap_or(DecayGraph {
                nodes: vec![Node { x: 0., y: 0. }, Node { x: 30., y: 1. }],
            });
        Self {
            emotions,
            events,
            default_penalty,
            last_events: BTreeMap::new(),
        }
    }
    pub fn apply_event(&mut self, name: &str, now: f64) -> bool {
        let Some(event) = self.events.get(name) else {
            return false;
        };
        let last = self.last_events.insert(name.into(), now);
        let penalty = event
            .repetition_penalty
            .as_ref()
            .unwrap_or(&self.default_penalty)
            .evaluate(last.map(|at| now - at).unwrap_or(f64::INFINITY));
        for (name, delta) in &event.affectors {
            if let Some(emotion) = self.emotions.get_mut(name) {
                emotion.add(penalty * delta, now);
            }
        }
        true
    }
    pub fn values(&mut self, now: f64) -> BTreeMap<String, f64> {
        self.emotions
            .iter_mut()
            .map(|(name, e)| {
                e.update(now);
                (name.clone(), e.value)
            })
            .collect()
    }
    pub fn simple_mood(&mut self, now: f64) -> &'static str {
        let values = self.values(now);
        let happy = values.get("Happy").copied().unwrap_or(0.);
        let confident = values.get("Confident").copied().unwrap_or(0.);
        if confident < -0.29 || happy < -0.33 {
            "Sad"
        } else if happy > 0.33 {
            "Happy"
        } else {
            "Default"
        }
    }
    pub fn load(root: impl AsRef<Path>, now: f64) -> Result<Self> {
        let base = root.as_ref().join("cozmo_resources/config/engine");
        let data = config::load(base.join("mood_config.json"))?;
        let graphs = config::array(&data, "decayGraphs")?
            .iter()
            .map(|g| {
                Ok((
                    config::string(g, "emotionType")?.to_string(),
                    DecayGraph::from_json(g)?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let penalty = DecayGraph::from_json(&data["defaultRepetitionPenalty"])?;
        let mut emotions = BTreeMap::new();
        for name in [
            "Happy",
            "Calm",
            "Brave",
            "Confident",
            "Charged",
            "Excited",
            "Social",
            "Winning",
            "WantToPlay",
        ] {
            let graph = graphs
                .get(name)
                .or_else(|| graphs.get("default"))
                .ok_or(Error::Invalid("default mood graph"))?;
            emotions.insert(
                name.into(),
                EmotionType::new(name, graph.clone(), penalty.clone(), now),
            );
        }
        let mut events = BTreeMap::new();
        for file in config::files(base.join("emotionevents"), "json")? {
            let value = config::load(file)?;
            let entries = value["emotionEvents"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![value]);
            for v in entries {
                let event = EmotionEvent::from_json(&v)?;
                events.insert(event.name.clone(), event);
            }
        }
        Ok(Self::new(emotions, events))
    }
}
