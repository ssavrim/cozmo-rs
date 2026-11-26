//! Animation JSON/FlatBuffers, preprocessing and trigger selection.
use crate::{
    Error, Result, config, flatbuffer, image as screen, lights::Color,
    procedural_face::ProceduralFace, protocol::*,
};
use rand::Rng;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
pub const TRACKS: [&str; 10] = [
    "LiftHeightKeyFrame",
    "ProceduralFaceKeyFrame",
    "HeadAngleKeyFrame",
    "RobotAudioKeyFrame",
    "BackpackLightsKeyFrame",
    "FaceAnimationKeyFrame",
    "EventKeyFrame",
    "BodyMotionKeyFrame",
    "RecordHeadingKeyFrame",
    "TurnToRecordedHeadingKeyFrame",
];
#[derive(Debug, Clone)]
pub struct Keyframe {
    pub track: String,
    pub data: Value,
}
impl Keyframe {
    pub fn at(&self) -> u32 {
        self.data["triggerTime_ms"].as_u64().unwrap_or(0) as u32
    }
    pub fn duration(&self) -> u32 {
        self.data["durationTime_ms"].as_u64().unwrap_or(0) as u32
    }
}
#[derive(Debug, Clone)]
pub struct AnimClip {
    pub name: String,
    pub keyframes: Vec<Keyframe>,
}
impl AnimClip {
    pub fn from_json(v: &Value) -> Result<Self> {
        let mut frames = Vec::new();
        for track in TRACKS {
            if let Some(a) = v["keyframes"][track].as_array() {
                for data in a {
                    if !data.is_object() {
                        return Err(Error::Invalid("keyframe"));
                    }
                    frames.push(Keyframe {
                        track: track.into(),
                        data: data.clone(),
                    });
                }
            }
        }
        Ok(Self {
            name: config::string(v, "Name")?.into(),
            keyframes: frames,
        })
    }
    pub fn to_json(&self) -> Value {
        let mut v = json!({"Name":self.name,"keyframes":{}});
        for track in TRACKS {
            v["keyframes"][track] = Value::Array(
                self.keyframes
                    .iter()
                    .filter(|k| k.track == track)
                    .map(|k| k.data.clone())
                    .collect(),
            );
        }
        v
    }
    pub fn tracks(&self) -> BTreeSet<String> {
        self.keyframes.iter().map(|k| k.track.clone()).collect()
    }
}
#[derive(Debug, Clone, Default)]
pub struct AnimClips {
    pub clips: Vec<AnimClip>,
}
impl AnimClips {
    pub fn from_json(v: &Value) -> Result<Self> {
        Ok(Self {
            clips: config::array(v, "clips")?
                .iter()
                .map(AnimClip::from_json)
                .collect::<Result<_>>()?,
        })
    }
    pub fn to_json(&self) -> Value {
        json!({"clips":self.clips.iter().map(AnimClip::to_json).collect::<Vec<_>>()})
    }
    pub fn from_flatbuffer(data: &[u8]) -> Result<Self> {
        Self::from_json(&flatbuffer::decode(data)?)
    }
    pub fn to_flatbuffer(&self) -> Result<Vec<u8>> {
        flatbuffer::encode(&self.to_json())
    }
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path.extension().is_some_and(|s| s == "bin") {
            Self::from_flatbuffer(&std::fs::read(path)?)
        } else {
            Self::from_json(&config::load(path)?)
        }
    }
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let data = if path.extension().is_some_and(|s| s == "bin") {
            self.to_flatbuffer()?
        } else {
            serde_json::to_vec_pretty(&self.to_json())?
        };
        std::fs::write(path, data)?;
        Ok(())
    }
}
pub fn body_motion_command(radius: &Value, speed: i64) -> Result<(i16, i16)> {
    let name = radius.as_str().unwrap_or("");
    if matches!(name, "TURN_IN_PLACE" | "POINT_TURN") {
        return Ok((speed.clamp(-300, 300) as i16, 0));
    }
    let radius = if name == "STRAIGHT" {
        32767.
    } else if let Some(n) = radius.as_f64() {
        n
    } else {
        name.parse::<f64>()
            .map_err(|_| Error::Invalid("body radius"))?
    };
    if !radius.is_finite() {
        return Err(Error::Invalid("body radius"));
    }
    let r = if radius >= 32768. {
        32767
    } else {
        (radius as i64).clamp(-32768, 32767)
    };
    Ok((speed.clamp(-220, 220) as i16, r as i16))
}
#[derive(Debug, Clone, Default)]
pub struct PreprocessedClip {
    pub keyframes: BTreeMap<u32, Vec<Packet>>,
}
impl PreprocessedClip {
    pub fn push<M: Message>(&mut self, at: u32, value: M) -> Result<()> {
        self.keyframes
            .entry(at)
            .or_default()
            .push(value.to_packet()?);
        Ok(())
    }
    pub fn from_clip(
        clip: &AnimClip,
        allowed: Option<&BTreeSet<String>>,
        face_dir: Option<&Path>,
        rng: &mut impl Rng,
    ) -> Result<Self> {
        let mut out = Self::default();
        let mut face_spans = vec![];
        let mut faces = BTreeMap::<u32, Vec<Packet>>::new();
        for k in &clip.keyframes {
            if allowed.is_some_and(|a| !a.contains(&k.track)) {
                continue;
            }
            let v = &k.data;
            let at = k.at();
            let duration = k.duration();
            let integer = |key: &str| v[key].as_i64().unwrap_or(0);
            match k.track.as_str() {
                "HeadAngleKeyFrame" => {
                    let spread = integer("angleVariability_deg").max(0);
                    let angle = integer("angle_deg")
                        + if spread > 0 {
                            rng.gen_range(-spread..=spread)
                        } else {
                            0
                        };
                    out.push(
                        at,
                        AnimHead {
                            duration_ms: duration.min(65535) as u16,
                            angle_deg: angle.clamp(-128, 127) as i8,
                        },
                    )?;
                }
                "LiftHeightKeyFrame" => {
                    let spread = integer("heightVariability_mm").max(0);
                    let height = integer("height_mm")
                        + if spread > 0 {
                            rng.gen_range(-spread..=spread)
                        } else {
                            0
                        };
                    out.push(
                        at,
                        AnimLift {
                            duration_ms: duration.min(65535) as u16,
                            height_mm: height.clamp(0, 255) as u8,
                        },
                    )?;
                }
                "RecordHeadingKeyFrame" => out.push(at, RecordHeading::default())?,
                "TurnToRecordedHeadingKeyFrame" => {
                    out.push(at, TurnToRecordedHeading::default())?
                }
                "BodyMotionKeyFrame" => {
                    let (speed, radius) = body_motion_command(&v["radius_mm"], integer("speed"))?;
                    out.push(
                        at,
                        AnimBody {
                            speed,
                            curvature_radius_mm: radius,
                        },
                    )?;
                    out.push(at.saturating_add(duration), AnimBody::default())?;
                }
                "BackpackLightsKeyFrame" => {
                    let mut colors = [0; 5];
                    for (i, key) in ["Left", "Front", "Middle", "Back", "Right"]
                        .iter()
                        .enumerate()
                    {
                        let a = config::array(v, key)?;
                        if a.len() != 4 {
                            return Err(Error::Invalid("backpack RGBA"));
                        }
                        // The components of a clip are fractions of the full intensity.
                        let component = |n: usize| {
                            (a[n].as_f64().unwrap_or(0.).clamp(0., 1.) * 255.).round() as u8
                        };
                        colors[i] =
                            Color::rgb(component(0), component(1), component(2)).encode(false);
                    }
                    out.push(at, AnimBackpackLights { colors })?;
                    out.push(at.saturating_add(duration), AnimBackpackLights::default())?;
                }
                "ProceduralFaceKeyFrame" => {
                    let mut p = [0.; 43];
                    p[..5].copy_from_slice(&[
                        v["faceCenterX"].as_f64().unwrap_or(0.),
                        v["faceCenterY"].as_f64().unwrap_or(0.),
                        v["faceScaleX"].as_f64().unwrap_or(1.),
                        v["faceScaleY"].as_f64().unwrap_or(1.),
                        v["faceAngle"].as_f64().unwrap_or(0.),
                    ]);
                    for (offset, key) in [(5, "leftEye"), (24, "rightEye")] {
                        let a = config::array(v, key)?;
                        if a.len() != 19 {
                            return Err(Error::Invalid("eye parameter count"));
                        }
                        for (i, n) in a.iter().enumerate() {
                            p[offset + i] = n.as_f64().ok_or(Error::Invalid("eye parameter"))?;
                        }
                    }
                    out.push(
                        at,
                        DisplayImage {
                            image: screen::encode(&ProceduralFace::new(p)?.screen())?,
                        },
                    )?;
                }
                "FaceAnimationKeyFrame" => {
                    if let Some(dir) = face_dir {
                        let name = config::string(v, "animName")?;
                        if Path::new(name)
                            .components()
                            .any(|c| !matches!(c, std::path::Component::Normal(_)))
                        {
                            return Err(Error::Invalid("face animation path"));
                        }
                        let path = dir.join(name);
                        if !path.is_dir() {
                            continue;
                        }
                        let files = config::files(path, "png")?;
                        face_spans.push((
                            at,
                            at.saturating_add(
                                (files.len() as f64 * 1000. / 30.).round_ties_even() as u32
                            ),
                        ));
                        for (i, file) in files.iter().enumerate() {
                            let im = image::open(file)?.to_luma8();
                            if im.dimensions() != (128, 64) {
                                return Err(Error::Invalid("face PNG dimensions"));
                            }
                            let pixels = std::array::from_fn(|j| {
                                u8::from(
                                    im.get_pixel((j % 128) as u32, (j / 128 * 2) as u32)[0] > 127,
                                )
                            });
                            if pixels.iter().any(|v| *v != 0) {
                                let when = at.saturating_add(
                                    (i as f64 * 1000. / 30.).round_ties_even() as u32,
                                );
                                faces.entry(when).or_default().push(
                                    DisplayImage {
                                        image: screen::encode(&pixels)?,
                                    }
                                    .to_packet()?,
                                );
                            }
                        }
                    }
                }
                "EventKeyFrame" => {
                    let id = match v["event_id"].as_str().unwrap_or("") {
                        "DEVICE_AUDIO_TRIGGER" => 0,
                        "ENERGY_DRAINCUBE_END" => 1,
                        "TAPPED_BLOCK" => 2,
                        _ => continue,
                    };
                    out.push(
                        at,
                        AnimEvent {
                            event_id: AnimEventType(id),
                        },
                    )?;
                }
                "RobotAudioKeyFrame" => {}
                _ => return Err(Error::Invalid("animation track")),
            }
        }
        for (at, packets) in &mut out.keyframes {
            if face_spans
                .iter()
                .any(|(start, end)| *start <= *at && *at < *end)
            {
                packets.retain(|p| p.id != DisplayImage::ID);
            }
        }
        for (at, packets) in faces {
            out.keyframes.entry(at).or_default().extend(packets);
        }
        out.keyframes.retain(|_, p| !p.is_empty());
        Ok(out)
    }
}
#[derive(Debug, Clone)]
pub struct AnimationGroupMember {
    pub name: String,
    pub weight: f64,
    pub cooldown_time: f64,
    pub mood: String,
    pub use_head_angle: bool,
    pub head_angle_min: f64,
    pub head_angle_max: f64,
}
impl AnimationGroupMember {
    pub fn from_json(v: &Value) -> Result<Self> {
        Ok(Self {
            name: config::string(v, "Name")?.into(),
            weight: config::number(v, "Weight")?,
            cooldown_time: config::number(v, "CooldownTime_Sec")?,
            mood: config::string(v, "Mood")?.into(),
            use_head_angle: v["UseHeadAngle"].as_bool().unwrap_or(false),
            head_angle_min: v["HeadAngleMin_Deg"].as_f64().unwrap_or(0.),
            head_angle_max: v["HeadAngleMax_Deg"].as_f64().unwrap_or(0.),
        })
    }
    fn in_range(&self, head: Option<f64>, tolerance: f64) -> bool {
        !self.use_head_angle
            || head.is_some_and(|h| {
                h >= self.head_angle_min.to_radians() - tolerance
                    && h <= self.head_angle_max.to_radians() + tolerance
            })
    }
}
#[derive(Debug, Clone)]
pub struct AnimationGroup {
    pub members: Vec<AnimationGroupMember>,
}
impl AnimationGroup {
    pub fn from_json(v: &Value) -> Result<Self> {
        Ok(Self {
            members: config::array(v, "Animations")?
                .iter()
                .map(AnimationGroupMember::from_json)
                .collect::<Result<_>>()?,
        })
    }
    pub fn select(
        &self,
        cooldowns: &mut BTreeMap<String, f64>,
        now: f64,
        head: Option<f64>,
        mood: &str,
        strict: bool,
        rng: &mut impl Rng,
    ) -> Option<String> {
        let eligible: Vec<_> = self
            .members
            .iter()
            .filter(|m| {
                m.mood == mood
                    && m.in_range(head, 0.)
                    && cooldowns.get(&m.name).copied().unwrap_or(f64::NEG_INFINITY) <= now
            })
            .collect();
        if !eligible.is_empty() {
            let total: f64 = eligible.iter().map(|m| m.weight).sum();
            let mut r = rng.gen_range(0.0..1.0) * total;
            let mut chosen = *eligible.last().unwrap();
            for m in eligible {
                r -= m.weight;
                if r < 0. {
                    chosen = m;
                    break;
                }
            }
            cooldowns.insert(chosen.name.clone(), now + chosen.cooldown_time);
            return Some(chosen.name.clone());
        }
        if mood != "Default" {
            return self.select(cooldowns, now, head, "Default", strict, rng);
        }
        if strict || !self.members.iter().any(|m| m.mood == "Default") {
            return None;
        }
        self.members
            .iter()
            .filter(|m| m.mood == "Default" && m.in_range(head, 0.05))
            .min_by(|a, b| {
                cooldowns
                    .get(&a.name)
                    .copied()
                    .unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&cooldowns.get(&b.name).copied().unwrap_or(f64::NEG_INFINITY))
            })
            .or_else(|| self.members.first())
            .map(|m| m.name.clone())
    }
}
#[derive(Default)]
pub struct AnimationLibrary {
    pub audio: Option<crate::anim_audio::AnimAudioRenderer>,
    pub root: PathBuf,
    pub clips: BTreeMap<String, AnimClip>,
    pub groups: BTreeMap<String, AnimationGroup>,
    pub triggers: BTreeMap<String, String>,
    pub cube_triggers: BTreeMap<String, String>,
    pub cooldowns: BTreeMap<String, f64>,
}
impl AnimationLibrary {
    pub fn load(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let mut lib = Self {
            root: root.into(),
            ..Default::default()
        };
        let assets = root.join("cozmo_resources/assets");
        lib.load_clips(assets.join("animations"))?;
        let groups = assets.join("animationGroups");
        if groups.is_dir() {
            for file in config::files(groups, "json")? {
                let name = file.file_stem().unwrap().to_string_lossy().into_owned();
                lib.groups
                    .insert(name, AnimationGroup::from_json(&config::load(file)?)?);
            }
        }
        for (name, target) in [
            (
                "animationGroupMaps/AnimationTriggerMap.json",
                &mut lib.triggers,
            ),
            (
                "cubeAnimationGroupMaps/CubeAnimationTriggerMap.json",
                &mut lib.cube_triggers,
            ),
        ] {
            let path = assets.join(name);
            if path.is_file() {
                for p in config::array(&config::load(path)?, "Pairs")? {
                    target.insert(
                        config::string(p, "CladEvent")?.into(),
                        config::string(p, "AnimName")?.into(),
                    );
                }
            }
        }
        Ok(lib)
    }
    pub fn load_clips(&mut self, dir: impl AsRef<Path>) -> Result<()> {
        for ext in ["bin", "json"] {
            for file in config::files(&dir, ext)? {
                for clip in AnimClips::load(file)?.clips {
                    self.clips.insert(clip.name.clone(), clip);
                }
            }
        }
        Ok(())
    }
    /// The triggers that name a group, sorted: the animations that a robot can be asked to play.
    pub fn trigger_names(&self) -> Vec<&str> {
        self.triggers
            .iter()
            .filter(|(_, group)| self.groups.contains_key(*group))
            .map(|(trigger, _)| trigger.as_str())
            .collect()
    }
    pub fn choose(
        &mut self,
        trigger: &str,
        head: Option<f64>,
        mood: &str,
        now: f64,
        strict: bool,
        rng: &mut impl Rng,
    ) -> Option<String> {
        let group = self
            .triggers
            .get(trigger)
            .map(String::as_str)
            .unwrap_or(trigger);
        self.groups
            .get(group)?
            .select(&mut self.cooldowns, now, head, mood, strict, rng)
    }
    pub fn enable_audio(&mut self, decoder: &str) -> Result<()> {
        self.audio = Some(crate::anim_audio::AnimAudioRenderer::from_audio_dir(
            crate::resources::audio_dir(&self.root),
            decoder,
        )?);
        Ok(())
    }
    pub fn preprocess(
        &mut self,
        name: &str,
        allowed: Option<&BTreeSet<String>>,
        rng: &mut impl Rng,
    ) -> Result<PreprocessedClip> {
        let clip = self.clips.get(name).ok_or(Error::Invalid("clip name"))?;
        let mut preprocessed = PreprocessedClip::from_clip(
            clip,
            allowed,
            Some(&self.root.join("cozmo_resources/assets/faceAnimations")),
            rng,
        )?;
        if allowed.is_none_or(|a| a.contains("RobotAudioKeyFrame")) {
            if let Some(renderer) = &mut self.audio {
                for (at, packet) in renderer.render(clip, rng)?.packets {
                    preprocessed.push(at, packet)?;
                }
            }
        }
        Ok(preprocessed)
    }
}
