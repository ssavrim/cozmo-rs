//! Four-LED cube patterns and resumable animation stacks.
use crate::{
    Error, Result, config,
    lights::{Color, make_light_state, ms_to_frames},
    protocol::LightState,
};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
#[derive(Debug, Clone)]
pub struct LightPattern {
    pub on_colors: [Color; 4],
    pub off_colors: [Color; 4],
    pub on_ms: [i32; 4],
    pub off_ms: [i32; 4],
    pub transition_on: [i32; 4],
    pub transition_off: [i32; 4],
    pub offset: [i32; 4],
    pub rotation_ms: i32,
    pub duration_ms: u32,
    pub can_be_overridden: bool,
    pub name: String,
}
impl LightPattern {
    pub fn from_json(entry: &Value, name: &str) -> Result<Self> {
        fn four(v: &Value, key: &str) -> Result<[i32; 4]> {
            let arr = config::array(v, key)?;
            if arr.len() != 4 {
                return Err(Error::Invalid("four LED values"));
            }
            let mut out = [0; 4];
            for (i, n) in arr.iter().enumerate() {
                out[i] = i32::try_from(n.as_i64().ok_or(Error::Invalid("LED value"))?)
                    .map_err(|_| Error::Invalid("LED value"))?;
            }
            Ok(out)
        }
        fn colors(v: &Value, key: &str) -> Result<[Color; 4]> {
            let a = config::array(v, key)?;
            if a.len() != 4 {
                return Err(Error::Invalid("four LED colors"));
            }
            let mut out = [Color::OFF; 4];
            for (i, v) in a.iter().enumerate() {
                let arr = v
                    .as_array()
                    .filter(|a| a.len() == 4)
                    .ok_or(Error::Invalid("RGBA color"))?;
                let mut c = [0; 4];
                for (j, v) in arr.iter().enumerate() {
                    c[j] = u8::try_from(v.as_u64().ok_or(Error::Invalid("color channel"))?)
                        .map_err(|_| Error::Invalid("color channel"))?;
                }
                out[i] = Color::rgba(c[0], c[1], c[2], c[3]);
            }
            Ok(out)
        }
        let p = &entry["pattern"];
        Ok(Self {
            on_colors: colors(p, "onColors")?,
            off_colors: colors(p, "offColors")?,
            on_ms: four(p, "onPeriod_ms")?,
            off_ms: four(p, "offPeriod_ms")?,
            transition_on: four(p, "transitionOnPeriod_ms")?,
            transition_off: four(p, "transitionOffPeriod_ms")?,
            offset: four(p, "offset")?,
            rotation_ms: config::number(p, "rotationPeriod_ms")? as i32,
            duration_ms: config::number(entry, "duration_ms")? as u32,
            can_be_overridden: entry["canBeOverridden"].as_bool().unwrap_or(true),
            name: entry["patternDebugName"].as_str().unwrap_or(name).into(),
        })
    }
    pub fn states(&self) -> ([LightState; 4], u8) {
        (
            std::array::from_fn(|i| {
                make_light_state(
                    self.on_colors[i],
                    self.off_colors[i],
                    self.on_ms[i],
                    self.off_ms[i],
                    self.transition_on[i],
                    self.transition_off[i],
                    self.offset[i],
                )
            }),
            ms_to_frames(self.rotation_ms),
        )
    }
}
#[derive(Debug, Clone)]
pub struct LightAnimation {
    pub name: String,
    pub patterns: Vec<LightPattern>,
}
impl LightAnimation {
    pub fn can_be_overridden(&self) -> bool {
        self.patterns.first().is_none_or(|p| p.can_be_overridden)
    }
}
#[derive(Debug, Clone)]
struct Playing {
    animation: LightAnimation,
    index: usize,
    deadline: Option<f64>,
}
#[derive(Debug, Clone, Default)]
pub struct CubeLightPlayer {
    stack: Vec<Playing>,
    pub completed: Vec<String>,
}
impl CubeLightPlayer {
    pub fn current(&self) -> Option<&LightAnimation> {
        self.stack.last().map(|p| &p.animation)
    }
    pub fn play(&mut self, animation: LightAnimation, now: f64) -> Option<([LightState; 4], u8)> {
        if animation.patterns.is_empty() || self.current().is_some_and(|a| !a.can_be_overridden()) {
            return None;
        }
        if animation.patterns[0].duration_ms == 0 {
            self.stack.clear();
        }
        let duration = animation.patterns[0].duration_ms;
        let result = animation.patterns[0].states();
        self.stack.push(Playing {
            animation,
            index: 0,
            deadline: (duration != 0).then_some(now + duration as f64 / 1000.),
        });
        Some(result)
    }
    pub fn stop(&mut self) -> Option<([LightState; 4], u8)> {
        self.stack.pop();
        self.stack
            .last()
            .map(|p| p.animation.patterns[p.index].states())
    }
    pub fn stop_all(&mut self) {
        self.stack.clear();
    }
    pub fn update(&mut self, now: f64) -> Option<([LightState; 4], u8)> {
        let playing = self.stack.last_mut()?;
        if playing.deadline.is_none_or(|end| end > now) {
            return None;
        }
        playing.index += 1;
        if playing.index == playing.animation.patterns.len() {
            self.completed.push(playing.animation.name.clone());
            self.stack.pop();
            return self
                .stack
                .last()
                .map(|p| p.animation.patterns[p.index].states());
        }
        let pattern = &playing.animation.patterns[playing.index];
        playing.deadline =
            (pattern.duration_ms != 0).then_some(now + pattern.duration_ms as f64 / 1000.);
        Some(pattern.states())
    }
}
#[derive(Debug, Default)]
pub struct CubeLightManager {
    pub animations: BTreeMap<String, LightAnimation>,
    pub triggers: BTreeMap<String, String>,
    pub players: BTreeMap<u32, CubeLightPlayer>,
}
impl CubeLightManager {
    pub fn load(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let mut manager = Self::default();
        for file in config::files(
            root.join("cozmo_resources/config/engine/lights/cubeLights"),
            "json",
        )? {
            let data = config::load(file)?;
            let Some((name, entries)) = data.as_object().and_then(|o| o.iter().next()) else {
                continue;
            };
            let patterns = entries
                .as_array()
                .ok_or(Error::Invalid("cube patterns"))?
                .iter()
                .enumerate()
                .map(|(i, e)| LightPattern::from_json(e, &format!("{name}{i}")))
                .collect::<Result<Vec<_>>>();
            if let Ok(patterns) = patterns {
                manager.animations.insert(
                    name.clone(),
                    LightAnimation {
                        name: name.clone(),
                        patterns,
                    },
                );
            }
        }
        let map = config::load(
            root.join("cozmo_resources/assets/cubeAnimationGroupMaps/CubeAnimationTriggerMap.json"),
        )?;
        for p in config::array(&map, "Pairs")? {
            manager.triggers.insert(
                config::string(p, "CladEvent")?.into(),
                config::string(p, "AnimName")?.into(),
            );
        }
        Ok(manager)
    }
    pub fn connected(&mut self, id: u32, connected: bool) {
        if connected {
            self.players.insert(id, CubeLightPlayer::default());
        } else {
            self.players.remove(&id);
        }
    }
    pub fn play(
        &mut self,
        name: &str,
        id: Option<u32>,
        now: f64,
    ) -> Vec<(u32, [LightState; 4], u8)> {
        let name = self.triggers.get(name).map(String::as_str).unwrap_or(name);
        let Some(animation) = self.animations.get(name) else {
            return vec![];
        };
        self.players
            .iter_mut()
            .filter(|(i, _)| id.is_none_or(|id| id == **i))
            .filter_map(|(id, p)| p.play(animation.clone(), now).map(|(s, r)| (*id, s, r)))
            .collect()
    }
    pub fn update(&mut self, now: f64) -> Vec<(u32, [LightState; 4], u8)> {
        self.players
            .iter_mut()
            .filter_map(|(id, p)| p.update(now).map(|(s, r)| (*id, s, r)))
            .collect()
    }
}
