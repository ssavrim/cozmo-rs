//! Wwise event resolution and bounded, mixed 22320-Hz animation audio.
use crate::{
    Error, Result,
    anim::AnimClip,
    audio,
    audiokinetic::{Hierarchy, MediaStore, Node},
    config,
    protocol::OutputAudio,
};
use rand::RngExt;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::Arc,
};
const RATE: f64 = 22320.;
/// Sounds that one event, or all the events of one clip, may expand into (each voice has one or more).
const MAX_SEGMENTS: usize = 4096;
/// Objects, choices and actions that one event, or one clip, may visit.
const MAX_WORK: usize = 65_536;
/// Samples processed to render one clip, as a multiple of the longest track.
const MAX_RENDER_PASSES: usize = 64;
const MAX_CACHE_BYTES: usize = 32 << 20;
const MAX_CACHE_ENTRIES: usize = 256;
const MAX_DECODED_FILE_BYTES: u64 = 64 << 20;
const MAX_KEYFRAME_GAIN: f64 = 100.;
#[derive(Debug, Clone)]
pub struct Segment {
    pub source_id: u32,
    pub volume_db: f64,
    pub pitch_cents: f64,
    pub lpf: f64,
    pub hpf: f64,
    pub loops: u32,
    pub plugin_id: u32,
}
#[derive(Debug, Clone)]
pub struct Voice {
    pub start_ms: f64,
    pub segments: Vec<Segment>,
    pub targets: BTreeSet<u32>,
    pub gain: f64,
    pub endless: bool,
    pub looping_container: Option<u32>,
}
#[derive(Debug, Clone)]
pub struct StopCommand {
    pub at_ms: f64,
    pub target_id: u32,
    pub scope: u8,
    pub exceptions: Vec<u32>,
    pub fade_ms: f64,
}
#[derive(Debug, Clone)]
pub struct SeekCommand {
    pub at_ms: f64,
    pub target_id: u32,
    pub relative: bool,
    pub value: f64,
}
#[derive(Debug, Clone, Default)]
pub struct ResolvedEvent {
    pub voices: Vec<Voice>,
    pub stops: Vec<StopCommand>,
    pub seeks: Vec<SeekCommand>,
    pub notes: Vec<String>,
}
#[derive(Debug, Default)]
struct ContainerState {
    history: VecDeque<u32>,
    remaining: Vec<u32>,
    position: usize,
}
#[derive(Debug, Default)]
pub struct EventResolver {
    state: BTreeMap<u32, ContainerState>,
}
/// What is left of the expansion limits. Cycle detection alone does not stop a hierarchy that reaches the same
/// objects by many paths.
#[derive(Debug)]
struct Budget {
    work: usize,
    segments: usize,
    exhausted: bool,
}
impl Default for Budget {
    fn default() -> Self {
        Self {
            work: MAX_WORK,
            segments: MAX_SEGMENTS,
            exhausted: false,
        }
    }
}
impl Budget {
    fn charge(&mut self, work: usize, segments: usize, notes: &mut Vec<String>) -> bool {
        if !self.exhausted {
            match (
                self.work.checked_sub(work),
                self.segments.checked_sub(segments),
            ) {
                (Some(work), Some(segments)) => {
                    self.work = work;
                    self.segments = segments;
                }
                _ => {
                    self.exhausted = true;
                    notes.push("audio truncated: too many voices or segments".into());
                }
            }
        }
        !self.exhausted
    }
}
/// A random value between the bounds; `low` if they do not make a range, and 0 if they are not finite.
fn between(low: f64, high: f64, rng: &mut impl RngExt) -> f64 {
    if !low.is_finite() || !(high - low).is_finite() {
        0.
    } else if high > low {
        rng.random_range(low..=high)
    } else {
        low
    }
}
impl EventResolver {
    pub fn reset(&mut self) {
        self.state.clear();
    }
    fn value(node: &Node, prop: u8, default: f64, rng: &mut impl RngExt) -> f64 {
        node.props.get(&prop).copied().unwrap_or(default)
            + node
                .ranges
                .get(&prop)
                .map(|(lo, hi)| between(*lo, *hi, rng))
                .unwrap_or(0.)
    }
    fn segment(h: &Hierarchy, sound: &Node, rng: &mut impl RngExt) -> Segment {
        let (mut volume, mut pitch, mut lpf, mut hpf) = (0., 0., 0., 0.);
        for node in h.parents(sound.id) {
            volume += Self::value(node, 0, 0., rng) + Self::value(node, 6, 0., rng);
            pitch += Self::value(node, 2, 0., rng);
            lpf += Self::value(node, 3, 0., rng);
            hpf += Self::value(node, 4, 0., rng);
        }
        Segment {
            source_id: sound.source_id,
            volume_db: volume,
            pitch_cents: pitch,
            lpf: lpf.min(100.),
            hpf: hpf.min(100.),
            loops: sound.props.get(&0x3a).copied().unwrap_or(1.).max(0.) as u32,
            plugin_id: if sound.plugin_id & 15 == 2 {
                sound.plugin_id
            } else {
                0
            },
        }
    }
    fn pick(&mut self, node: &Node, rng: &mut impl RngExt) -> Option<u32> {
        let items = if node.playlist.is_empty() {
            node.children.iter().map(|id| (*id, 1)).collect()
        } else {
            node.playlist.clone()
        };
        if items.is_empty() {
            return None;
        }
        let state = self.state.entry(node.id).or_default();
        if node.mode == 1 {
            let chosen = items[state.position % items.len()].0;
            state.position += 1;
            return Some(chosen);
        }
        let avoid = (node.avoid_repeat as usize).min(items.len() - 1);
        if node.random_mode == 1 && state.remaining.is_empty() {
            state.remaining = items.iter().map(|i| i.0).collect();
        }
        let remaining: BTreeSet<_> = state.remaining.iter().copied().collect();
        let recent: BTreeSet<_> = state.history.iter().rev().take(avoid).copied().collect();
        let pool: Vec<_> = items
            .iter()
            .filter(|(id, _)| node.random_mode != 1 || remaining.contains(id))
            .copied()
            .collect();
        let mut candidates: Vec<_> = pool
            .iter()
            .filter(|(id, _)| !recent.contains(id))
            .copied()
            .collect();
        if candidates.is_empty() {
            candidates = pool;
        }
        let total: i64 = candidates.iter().map(|p| p.1.max(0) as i64).sum();
        let mut chosen = candidates.last()?.0;
        if total <= 0 {
            chosen = candidates[rng.random_range(0..candidates.len())].0;
        } else {
            let mut r = rng.random_range(0.0..1.0) * total as f64;
            for (id, w) in candidates {
                r -= w.max(0) as f64;
                if r < 0. {
                    chosen = id;
                    break;
                }
            }
        }
        state.remaining.retain(|id| *id != chosen);
        state.history.push_back(chosen);
        while state.history.len() > avoid.max(1) {
            state.history.pop_front();
        }
        Some(chosen)
    }
    fn expand(
        &mut self,
        h: &Hierarchy,
        id: u32,
        path: &[u32],
        rng: &mut impl RngExt,
        notes: &mut Vec<String>,
        budget: &mut Budget,
    ) -> Vec<Voice> {
        if !budget.charge(1, 0, notes) {
            return vec![];
        }
        if path.len() > 8 || path.contains(&id) {
            notes.push(format!("container nesting too deep at {id}"));
            return vec![];
        }
        let Some(n) = h.objects.get(&id) else {
            notes.push(format!("object {id} missing"));
            return vec![];
        };
        let mut path = path.to_vec();
        path.push(id);
        let targets = |path: &[u32]| -> BTreeSet<u32> {
            path.iter()
                .flat_map(|id| h.parents(*id).into_iter().map(|n| n.id))
                .chain(path.iter().copied())
                .collect()
        };
        // Choosing a child of a random or sequence container looks at all of them.
        let choices = n.children.len().max(n.playlist.len());
        match n.kind {
            2 => {
                if !budget.charge(0, 1, notes) {
                    return vec![];
                }
                let segment = Self::segment(h, n, rng);
                let endless = segment.loops == 0;
                vec![Voice {
                    start_ms: 0.,
                    segments: vec![segment],
                    targets: targets(&path),
                    gain: 1.,
                    endless,
                    looping_container: None,
                }]
            }
            5 => {
                if n.loop_count == 1 {
                    if !budget.charge(choices, 0, notes) {
                        return vec![];
                    }
                    return self
                        .pick(n, rng)
                        .map(|child| self.expand(h, child, &path, rng, notes, budget))
                        .unwrap_or_default();
                }
                let mut voices = vec![];
                let loops = if n.loop_count == 0 {
                    1
                } else {
                    n.loop_count as usize
                };
                let mut segments = vec![];
                for _ in 0..loops {
                    if !budget.charge(choices.max(1), 0, notes) {
                        break;
                    }
                    if let Some(child) = self.pick(n, rng) {
                        let expanded = self.expand(h, child, &path, rng, notes, budget);
                        if let Some(v) = expanded.into_iter().next() {
                            segments.extend(v.segments);
                        }
                    }
                }
                if !segments.is_empty() {
                    voices.push(Voice {
                        start_ms: 0.,
                        segments,
                        targets: targets(&path),
                        gain: 1.,
                        endless: n.loop_count == 0,
                        looping_container: (n.loop_count == 0).then_some(id),
                    });
                }
                voices
            }
            6 => {
                notes.push(format!("switch {id} plays its default"));
                let children = n
                    .switches
                    .get(&n.default_switch)
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| &n.children[..n.children.len().min(1)]);
                self.expand_all(h, children, &path, rng, notes, budget)
            }
            9 => self.expand_all(h, &n.children, &path, rng, notes, budget),
            _ => {
                notes.push(format!("object {id} type {} not played", n.kind));
                vec![]
            }
        }
    }
    /// Expand objects that play together, until the budget runs out.
    fn expand_all(
        &mut self,
        h: &Hierarchy,
        children: &[u32],
        path: &[u32],
        rng: &mut impl RngExt,
        notes: &mut Vec<String>,
        budget: &mut Budget,
    ) -> Vec<Voice> {
        let mut voices = vec![];
        for child in children {
            voices.extend(self.expand(h, *child, path, rng, notes, budget));
            if budget.exhausted {
                break;
            }
        }
        voices
    }
    /// The voices and commands of an event. Events that expand into too many are truncated, with a note.
    pub fn resolve(&mut self, h: &Hierarchy, event: u32, rng: &mut impl RngExt) -> ResolvedEvent {
        self.resolve_within(h, event, rng, &mut Budget::default())
    }
    fn resolve_within(
        &mut self,
        h: &Hierarchy,
        event: u32,
        rng: &mut impl RngExt,
        budget: &mut Budget,
    ) -> ResolvedEvent {
        let mut out = ResolvedEvent::default();
        let Some(event) = h.objects.get(&event).filter(|n| n.kind == 4) else {
            out.notes.push("audio event not found".into());
            return out;
        };
        for id in &event.action_ids {
            if !budget.charge(1, 0, &mut out.notes) {
                break;
            }
            let Some(action) = h.objects.get(id).filter(|n| n.kind == 3) else {
                out.notes.push(format!("action {id} not found"));
                continue;
            };
            let delay = Self::value(action, 0x0f, 0., rng).max(0.);
            match action.action_type {
                4 => {
                    let mut voices =
                        self.expand(h, action.target_id, &[], rng, &mut out.notes, budget);
                    for v in &mut voices {
                        let initial = v
                            .targets
                            .iter()
                            .filter_map(|id| h.objects.get(id))
                            .find(|n| n.kind == 2)
                            .and_then(|n| n.props.get(&0x3b))
                            .copied()
                            .unwrap_or(0.);
                        v.start_ms += delay + initial * 1000.;
                    }
                    out.voices.extend(voices);
                }
                1 => {
                    if !budget.charge(action.exceptions.len(), 0, &mut out.notes) {
                        break;
                    }
                    out.stops.push(StopCommand {
                        at_ms: delay,
                        target_id: action.target_id,
                        scope: action.scope,
                        exceptions: action.exceptions.clone(),
                        fade_ms: action.props.get(&0x10).copied().unwrap_or(30.),
                    });
                }
                30 => {
                    let value = f64::from(action.seek_value)
                        + between(action.seek_min.into(), action.seek_max.into(), rng);
                    if !value.is_finite() {
                        out.notes.push(format!("action {id} has an invalid seek"));
                        continue;
                    }
                    out.seeks.push(SeekCommand {
                        at_ms: delay,
                        target_id: action.target_id,
                        relative: action.seek_relative,
                        value: if action.seek_relative {
                            value.clamp(0., 1.)
                        } else {
                            value
                        },
                    });
                }
                _ => out.notes.push(format!("action {id} ignored")),
            }
        }
        out
    }
}
pub fn choose_audio_event(
    ids: &[i64],
    probabilities: &[f64],
    rng: &mut impl RngExt,
) -> Result<Option<u32>> {
    if ids.is_empty() {
        return Ok(None);
    }
    let p = if probabilities.is_empty() {
        vec![1. / ids.len() as f64; ids.len()]
    } else {
        probabilities.to_vec()
    };
    if p.len() != ids.len()
        || p.iter().any(|p| !p.is_finite() || *p < 0.)
        || p.iter().sum::<f64>() > 1. + 1e-6
    {
        return Err(Error::Invalid("audio probabilities"));
    }
    let r = rng.random_range(0.0..1.0);
    let mut acc = 0.;
    for (id, p) in ids.iter().zip(p) {
        acc += p;
        if r < acc {
            return Ok(Some(*id as u32));
        }
    }
    Ok(None)
}
#[derive(Debug, Default)]
pub struct AudioTrack {
    pub packets: BTreeMap<u32, OutputAudio>,
    pub log: Vec<String>,
}
pub type Decoder = Box<dyn FnMut(&[u8]) -> Result<Vec<f32>> + Send>;
pub struct AnimAudioRenderer {
    pub store: MediaStore,
    pub resolver: EventResolver,
    pub max_samples: usize,
    pub decoder: Decoder,
    cache: BTreeMap<u32, Arc<[f32]>>,
    order: VecDeque<u32>,
    cached_bytes: usize,
}
impl AnimAudioRenderer {
    pub fn with_decoder(store: MediaStore, decoder: Decoder) -> Self {
        Self {
            store,
            resolver: Default::default(),
            max_samples: (60. * RATE) as usize,
            decoder,
            cache: Default::default(),
            order: Default::default(),
            cached_bytes: 0,
        }
    }

    pub fn from_audio_dir(path: impl AsRef<Path>, executable: &str) -> Result<Self> {
        let path = path.as_ref();
        let hierarchy = Hierarchy::load(config::files(path, "bnk")?)?;
        let store = MediaStore::new(path, hierarchy)?;
        let executable = executable.to_string();
        let decoder = Box::new(move |data: &[u8]| {
            let tmp = audio::TempDir::new()?;
            let src = tmp.0.join("audio.wem");
            let dst = tmp.0.join("audio.wav");
            std::fs::write(&src, data)?;
            audio::run_decoder(
                std::process::Command::new(&executable)
                    .arg("-o")
                    .arg(&dst)
                    .arg(&src),
                None,
                &dst,
                MAX_DECODED_FILE_BYTES,
            )?;
            let wav = config::read_capped(dst, MAX_DECODED_FILE_BYTES as usize)?;
            audio::read_wav_pcm(&wav, 60., 22320)
        });
        Ok(Self::with_decoder(store, decoder))
    }
    /// The decoded samples of a sound, from a cache bounded in bytes.
    fn source(&mut self, id: u32) -> Result<Arc<[f32]>> {
        if let Some(v) = self.cache.get(&id) {
            return Ok(v.clone());
        }
        let data = self.store.read(id)?;
        let samples = (self.decoder)(&data)?;
        if samples.len() > self.max_samples {
            return Err(Error::LengthOverflow);
        }
        if samples.iter().any(|s| !s.is_finite()) {
            return Err(Error::Invalid("audio samples"));
        }
        let samples: Arc<[f32]> = samples.into();
        let size = std::mem::size_of_val(&*samples);
        if size <= MAX_CACHE_BYTES {
            while self.cached_bytes + size > MAX_CACHE_BYTES
                || self.order.len() >= MAX_CACHE_ENTRIES
            {
                let Some(old) = self.order.pop_front() else {
                    break;
                };
                if let Some(old) = self.cache.remove(&old) {
                    self.cached_bytes -= std::mem::size_of_val(&*old);
                }
            }
            self.cached_bytes += size;
            self.cache.insert(id, samples.clone());
            self.order.push_back(id);
        }
        Ok(samples)
    }
    fn segment(&mut self, segment: &Segment) -> Result<Arc<[f32]>> {
        if segment.plugin_id != 0 {
            return Ok(Vec::new().into());
        }
        let parameters = [
            segment.volume_db,
            segment.pitch_cents,
            segment.lpf,
            segment.hpf,
        ];
        if parameters.iter().any(|v| !v.is_finite()) {
            return Err(Error::Invalid("audio segment parameter"));
        }
        let gain = 10f64.powf(segment.volume_db / 20.) as f32;
        if !gain.is_finite() {
            return Err(Error::Invalid("audio volume"));
        }
        let source = self.source(segment.source_id)?;
        if segment.pitch_cents == 0. && segment.lpf <= 0. && segment.hpf <= 0. && gain == 1. {
            return Ok(source);
        }
        let mut samples;
        if segment.pitch_cents != 0. && !source.is_empty() {
            let step = 2f64.powf(segment.pitch_cents / 1200.);
            if !step.is_finite() || step <= 0. {
                return Err(Error::Invalid("audio pitch"));
            }
            let len = ((source.len() - 1) as f64 / step).ceil() as usize;
            if len > self.max_samples {
                return Err(Error::LengthOverflow);
            }
            samples = (0..len)
                .map(|i| {
                    let at = i as f64 * step;
                    let lo = (at as usize).min(source.len() - 1);
                    let hi = (lo + 1).min(source.len() - 1);
                    source[lo] + (source[hi] - source[lo]) * (at - at.floor()) as f32
                })
                .collect();
        } else {
            samples = source.to_vec();
        }
        for (amount, highpass) in [(segment.lpf, false), (segment.hpf, true)] {
            if amount <= 0. {
                continue;
            }
            let t = amount.clamp(0., 100.) / 100.;
            let cutoff = if highpass {
                20. * 500f64.powf(t)
            } else {
                20000. * 0.0025f64.powf(t)
            }
            .min(RATE / 2. - 1.);
            let alpha = (1. - (-2. * std::f64::consts::PI * cutoff / RATE).exp()) as f32;
            let mut acc = 0.;
            for value in &mut samples {
                acc += alpha * (*value - acc);
                *value = if highpass { *value - acc } else { acc };
            }
        }
        for x in &mut samples {
            *x *= gain;
        }
        Ok(samples.into())
    }
    pub fn render(&mut self, clip: &AnimClip, rng: &mut impl RngExt) -> Result<AudioTrack> {
        let mut track = AudioTrack::default();
        let (mut voices, mut stops, mut seeks) = (vec![], vec![], vec![]);
        let end_ms = clip
            .keyframes
            .iter()
            .map(|k| k.at().saturating_add(k.duration()))
            .max()
            .unwrap_or(0) as f64;
        let mut budget = Budget::default();
        let mut frames: Vec<_> = clip
            .keyframes
            .iter()
            .filter(|k| k.track == "RobotAudioKeyFrame")
            .collect();
        frames.sort_by_key(|k| k.at());
        for k in frames {
            let ids: Vec<_> = k.data["audioEventId"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|v| v.as_i64())
                .collect();
            let p: Vec<_> = k.data["probability"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter_map(|v| v.as_f64())
                .collect();
            let event = match choose_audio_event(&ids, &p, rng) {
                Ok(Some(id)) => id,
                Ok(None) => continue,
                Err(e) => {
                    track.log.push(e.to_string());
                    continue;
                }
            };
            let volume = match config::number_or(&k.data, "volume", 1.) {
                Ok(v) if (0. ..=MAX_KEYFRAME_GAIN).contains(&v) => v,
                _ => {
                    track.log.push("invalid audio volume".into());
                    continue;
                }
            };
            let mut resolved =
                self.resolver
                    .resolve_within(&self.store.hierarchy, event, rng, &mut budget);
            track.log.append(&mut resolved.notes);
            for mut v in resolved.voices {
                v.start_ms += k.at() as f64;
                v.gain *= volume;
                voices.push(v);
            }
            for mut s in resolved.stops {
                s.at_ms += k.at() as f64;
                stops.push(s);
            }
            for mut s in resolved.seeks {
                s.at_ms += k.at() as f64;
                seeks.push(s);
            }
        }
        stops.sort_by(|a, b| a.at_ms.total_cmp(&b.at_ms));
        let mut mix = Vec::<f32>::new();
        let mut samples_left = self.max_samples.saturating_mul(MAX_RENDER_PASSES);
        for v in voices {
            if samples_left == 0 {
                track.log.push("audio truncated: too much to mix".into());
                break;
            }
            let start = (v.start_ms * RATE / 1000.).round_ties_even() as usize;
            if start >= self.max_samples {
                continue;
            }
            let cut = stops
                .iter()
                .filter(|s| s.at_ms >= v.start_ms)
                .find(|s| match s.scope {
                    4 | 5 => true,
                    8 | 9 => !s.exceptions.iter().any(|id| v.targets.contains(id)),
                    _ => v.targets.contains(&s.target_id),
                })
                .map(|s| {
                    (
                        (s.at_ms * RATE / 1000.) as usize,
                        (s.fade_ms * RATE / 1000.).max(0.) as usize,
                    )
                })
                .or_else(|| {
                    v.endless.then_some((
                        (end_ms * RATE / 1000.) as usize,
                        (30. * RATE / 1000.) as usize,
                    ))
                });
            let limit = cut
                .map(|(at, fade)| at.saturating_sub(start).saturating_add(fade))
                .unwrap_or(self.max_samples - start)
                .min(self.max_samples - start)
                .min(samples_left);
            let offset = seeks
                .iter()
                .rfind(|s| {
                    s.relative
                        && s.at_ms <= v.start_ms + 1000. / 30.
                        && v.targets.contains(&s.target_id)
                })
                .map(|s| s.value)
                .unwrap_or(0.);
            let mut samples = Vec::new();
            let mut failed = false;
            let mut round = 0;
            let mut segments = v.segments.clone();
            let mut empty_rounds = 0;
            while samples.len() < limit && !failed && samples_left > 0 {
                if round > 0 {
                    if let Some(id) = v.looping_container {
                        let node = &self.store.hierarchy.objects[&id];
                        let choices = node.children.len().max(node.playlist.len());
                        if !budget.charge(choices, 0, &mut track.log) {
                            break;
                        }
                        if let Some(child) = self.resolver.pick(node, rng) {
                            let expanded = self.resolver.expand(
                                &self.store.hierarchy,
                                child,
                                &[id],
                                rng,
                                &mut track.log,
                                &mut budget,
                            );
                            segments = expanded
                                .into_iter()
                                .next()
                                .map(|voice| voice.segments)
                                .unwrap_or_default();
                        }
                    }
                }
                let before = samples.len();
                for (seg_i, seg) in segments.iter().enumerate() {
                    let segment = match self.segment(seg) {
                        Ok(s) => s,
                        Err(e) => {
                            track.log.push(e.to_string());
                            failed = true;
                            break;
                        }
                    };
                    if segment.is_empty() {
                        continue;
                    }
                    // Processing a segment costs its whole length, even if little of it is heard.
                    samples_left = samples_left.saturating_sub(segment.len());
                    let repeats = if seg.loops == 0 {
                        limit.div_ceil(segment.len()) as u32
                    } else {
                        seg.loops
                    };
                    for i in 0..repeats {
                        let skip = if round == 0 && seg_i == 0 && i == 0 {
                            (segment.len() as f64 * offset) as usize
                        } else {
                            0
                        };
                        let remain = limit - samples.len();
                        samples.extend(
                            segment
                                .iter()
                                .skip(skip)
                                .take(remain)
                                .map(|s| *s * v.gain as f32),
                        );
                        if samples.len() == limit {
                            break;
                        }
                    }
                    if samples.len() == limit || samples_left == 0 {
                        break;
                    }
                }
                round += 1;
                if samples.len() == before {
                    empty_rounds += 1;
                } else {
                    empty_rounds = 0;
                }
                if !v.endless || empty_rounds >= 8 {
                    break;
                }
            }
            if let Some((at, _)) = cut {
                let fade_start = at.saturating_sub(start).min(samples.len());
                let n = samples.len() - fade_start;
                for (i, s) in samples[fade_start..].iter_mut().enumerate() {
                    *s *= if n <= 1 {
                        1.
                    } else {
                        1. - i as f32 / (n - 1) as f32
                    };
                }
            }
            samples_left = samples_left.saturating_sub(samples.len());
            mix.resize(mix.len().max(start + samples.len()), 0.);
            for (i, s) in samples.iter().enumerate() {
                mix[start + i] += s;
            }
        }
        let knee = 0.8 * 32767.;
        let pcm: Vec<i16> = mix
            .into_iter()
            .map(|s| {
                let s = s as f64;
                let value = if s.abs() > knee {
                    s.signum()
                        * (knee + (32767. - knee) * ((s.abs() - knee) / (32767. - knee)).tanh())
                } else {
                    s
                };
                value.round_ties_even().clamp(-32768., 32767.) as i16
            })
            .collect();
        for (i, chunk) in pcm.chunks(744).enumerate() {
            if chunk.iter().all(|v| *v == 0) {
                continue;
            }
            let mut packet = OutputAudio::default();
            for (dst, sample) in packet.samples.iter_mut().zip(chunk) {
                *dst = audio::encode_sample(*sample);
            }
            track
                .packets
                .insert((i as f64 * 1000. / 30.).round_ties_even() as u32, packet);
        }
        Ok(track)
    }
}
