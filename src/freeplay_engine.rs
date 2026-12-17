//! Pure freeplay event scheduler, parity port of PyCozmo's
//! `pycozmo.freeplay_engine` (see `docs/freeplay-engine.md`).
//!
//! Deterministic decision engine: monotonic time and uniform draws in
//! `[0, 1)` are explicit inputs, state is an explicit object owned by the
//! caller, and every event removal is returned as a transition for the
//! caller to journal. No I/O, no clock, no platform RNG, no robot command
//! and no Brain equivalent. The caller owns observations, admission through
//! its safety gate, playback and product policy; this module owns only the
//! reusable scheduling mechanism. All shipped defaults are synthetic tuning
//! values, documented as such, and every one is overridable through
//! [`FreeplayConfig`]. Shared parity vectors pin the semantics: discrete
//! outputs match PyCozmo exactly, scores within 1e-9, and consuming one
//! draw more or fewer than a vector specifies is a failure.

use crate::{Error, Result};
use std::collections::BTreeMap;

/// Simple-mood thresholds, shared with [`crate::emotions::Mood::simple_mood`].
pub const SIMPLE_MOOD_HAPPY: f64 = 0.33;
/// Happy value below which the simple mood is Sad.
pub const SIMPLE_MOOD_SAD_HAPPY: f64 = -0.33;
/// Confident value below which the simple mood is Sad.
pub const SIMPLE_MOOD_SAD_CONFIDENT: f64 = -0.29;

const BRACKETS: [&str; 4] = ["Full", "Normal", "Warning", "Critical"];
const LOW_BRACKETS: [&str; 2] = ["Warning", "Critical"];
const ROUTES: [&str; 4] = ["alone", "face", "cube", "both"];

/// Classify mood values as "Happy", "Sad" or "Default"; Sad takes precedence.
pub fn simple_mood(happy: f64, confident: f64) -> &'static str {
    if confident < SIMPLE_MOOD_SAD_CONFIDENT || happy < SIMPLE_MOOD_SAD_HAPPY {
        "Sad"
    } else if happy > SIMPLE_MOOD_HAPPY {
        "Happy"
    } else {
        "Default"
    }
}

/// One freeplay activity family: synthetic score, duration bounds and routes.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityFamily {
    /// Family identifier.
    pub id: String,
    /// Base score before penalties, mood factor and noise.
    pub flat_score: f64,
    /// Minimum seconds before the family may be switched away from.
    pub min_seconds: f64,
    /// Maximum seconds before the family is ended (capped at 60).
    pub max_seconds: f64,
    /// Observation routes ("alone", "face", "cube", "both") it may run on.
    pub routes: Vec<String>,
    /// Whether scheduling this family needs available wheels.
    pub wheels: bool,
}

fn family(
    id: &str,
    flat: f64,
    min: f64,
    max: f64,
    routes: &[&str],
    wheels: bool,
) -> ActivityFamily {
    ActivityFamily {
        id: id.into(),
        flat_score: flat,
        min_seconds: min,
        max_seconds: max,
        routes: routes.iter().map(|route| (*route).into()).collect(),
        wheels,
    }
}

/// Synthetic shipped families; the caller may replace them wholesale.
pub fn default_families() -> Vec<ActivityFamily> {
    vec![
        family("social", 1.2, 3., 9., &["face", "both"], false),
        family("idle", 1.0, 3., 8., &ROUTES, false),
        family("objects", 1.15, 3., 10., &["cube", "both"], false),
        family("exploration", 1.05, 4., 12., &ROUTES, true),
        family("calm", 0.8, 5., 14., &ROUTES, false),
        family("games", 0.95, 3., 8., &["face", "cube", "both"], false),
        family("cube_play", 1.25, 0., 60., &["cube", "both"], true),
    ]
}

/// Synthetic defaults for the scheduler; every value is caller-overridable.
#[derive(Debug, Clone, PartialEq)]
pub struct FreeplayConfig {
    /// Maximum pending events before displacement/refusal.
    pub queue_capacity: usize,
    /// Rank at or above which an event may interrupt the active one.
    pub interrupt_rank: i64,
    /// Pending lifetime of urgent (interrupt-rank) events.
    pub urgent_ttl_seconds: f64,
    /// Pending lifetime of ordinary events.
    pub normal_ttl_seconds: f64,
    /// Delay before a requeued event may be reserved again.
    pub playback_retry_seconds: f64,
    /// Bound on a reservation the caller never admits or requeues.
    pub reserve_timeout_seconds: f64,
    /// Bound on an open-ended admission.
    pub max_active_seconds: f64,
    /// Grace after estimated playback end (and hold) before the watchdog.
    pub media_grace_seconds: f64,
    /// Continuous idle media-busy that unblocks scheduling once per episode.
    pub idle_media_timeout_seconds: f64,
    /// Silence with a face before a fallback expression.
    pub silence_face_seconds: f64,
    /// Silence alone before a fallback expression.
    pub silence_alone_seconds: f64,
    /// Time without interaction before a bored fallback.
    pub bored_alone_seconds: f64,
    /// Time without interaction before a boredom activity.
    pub boredom_activity_seconds: f64,
    /// Time without interaction before a boredom protest.
    pub boredom_protest_seconds: f64,
    /// Delay after a refused fallback before another is offered.
    pub fallback_retry_seconds: f64,
    /// Delay from creation (or a fallback) to the first freeplay opportunity.
    pub freeplay_first_delay_seconds: f64,
    /// Minimum interval between freeplay opportunities.
    pub freeplay_interval_min_seconds: f64,
    /// Random span added to the freeplay interval by one draw.
    pub freeplay_interval_span_seconds: f64,
    /// Rest period recorded in the cooldown ledger when a family ends.
    pub family_rest_seconds: f64,
    /// Largest noise added to a non-running family's score.
    pub score_noise: f64,
    /// Repetition factor immediately after a family stops.
    pub repetition_floor: f64,
    /// Seconds for the repetition factor to recover to 1.
    pub repetition_window_seconds: f64,
    /// Running factor at the family's maximum duration.
    pub running_floor: f64,
    /// Largest decaying bonus for the running family.
    pub running_bonus_max: f64,
    /// Seconds for the running bonus to decay to 0.
    pub running_bonus_window_seconds: f64,
    /// Constant added to the running family's score.
    pub running_bonus_const: f64,
    /// Smallest score of the running family.
    pub running_score_min: f64,
    /// Activity families available to scoring.
    pub families: Vec<ActivityFamily>,
}

impl Default for FreeplayConfig {
    fn default() -> Self {
        Self {
            queue_capacity: 64,
            interrupt_rank: 65,
            urgent_ttl_seconds: 4.,
            normal_ttl_seconds: 35.,
            playback_retry_seconds: 0.5,
            reserve_timeout_seconds: 15.,
            max_active_seconds: 180.,
            media_grace_seconds: 3.,
            idle_media_timeout_seconds: 20.,
            silence_face_seconds: 20.,
            silence_alone_seconds: 30.,
            bored_alone_seconds: 30.,
            boredom_activity_seconds: 60.,
            boredom_protest_seconds: 120.,
            fallback_retry_seconds: 5.,
            freeplay_first_delay_seconds: 4.,
            freeplay_interval_min_seconds: 3.,
            freeplay_interval_span_seconds: 3.,
            family_rest_seconds: 6.,
            score_noise: 0.1,
            repetition_floor: 0.12,
            repetition_window_seconds: 45.,
            running_floor: 0.1,
            running_bonus_max: 0.2,
            running_bonus_window_seconds: 12.,
            running_bonus_const: 0.1,
            running_score_min: 0.01,
            families: default_families(),
        }
    }
}

impl FreeplayConfig {
    fn validate(&self) -> Result<()> {
        if self.queue_capacity < 1 {
            return Err(Error::Invalid("queue_capacity"));
        }
        for value in [
            self.urgent_ttl_seconds,
            self.normal_ttl_seconds,
            self.reserve_timeout_seconds,
            self.max_active_seconds,
            self.idle_media_timeout_seconds,
            self.repetition_window_seconds,
            self.running_bonus_window_seconds,
        ] {
            if !value.is_finite() || value <= 0. {
                return Err(Error::Invalid("freeplay config duration"));
            }
        }
        let mut ids: Vec<&str> = self.families.iter().map(|f| f.id.as_str()).collect();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Error::Invalid("family ids"));
        }
        for family in &self.families {
            if family.flat_score < 0.
                || family.min_seconds < 0.
                || family.max_seconds < family.min_seconds
                || family.routes.is_empty()
                || family
                    .routes
                    .iter()
                    .any(|route| !ROUTES.contains(&route.as_str()))
            {
                return Err(Error::Invalid("activity family"));
            }
        }
        Ok(())
    }
}

/// An event offered by the caller; rank and cooldown are product policy.
#[derive(Debug, Clone, PartialEq)]
pub struct EventInput {
    /// Event kind, chosen by the caller's policy.
    pub kind: String,
    /// Priority rank; higher wins, arrival order breaks ties.
    pub rank: i64,
    /// Situation label; defaults to the kind.
    pub situation: Option<String>,
    /// Source discriminator for the cooldown key (for example a cube id).
    pub source: String,
    /// Cooldown committed to the ledger at admission.
    pub cooldown_seconds: f64,
    /// Admission probability; below 1 consumes exactly one draw.
    pub probability: f64,
    /// Whether playback needs available wheels.
    pub wheels: bool,
    /// Freeplay family this event belongs to, if any.
    pub family: Option<String>,
    /// Pending lifetime; defaults by rank.
    pub ttl_seconds: Option<f64>,
    /// Merge identity: duplicates merge into queued/active/recent work.
    pub merge_key: Option<String>,
    /// Window after an admission during which duplicates still merge.
    pub merge_window_seconds: f64,
    /// Minimum hold included in the watchdog deadline.
    pub hold_seconds: f64,
}

impl EventInput {
    /// An ordinary event with default probability, TTL and no cooldown.
    pub fn new(kind: impl Into<String>, rank: i64) -> Self {
        Self {
            kind: kind.into(),
            rank,
            situation: None,
            source: String::new(),
            cooldown_seconds: 0.,
            probability: 1.,
            wheels: false,
            family: None,
            ttl_seconds: None,
            merge_key: None,
            merge_window_seconds: 0.,
            hold_seconds: 0.,
        }
    }
}

/// Scheduler state of one event. Copies are returned to the caller.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Serial identifier, unique within the engine.
    pub id: u64,
    /// Event kind.
    pub kind: String,
    /// Situation label.
    pub situation: String,
    /// Priority rank.
    pub rank: i64,
    /// Source discriminator.
    pub source: String,
    /// Cooldown ledger key.
    pub key: String,
    /// Time at which a pending event expires.
    pub expires_at: f64,
    /// Cooldown committed at admission.
    pub cooldown_seconds: f64,
    /// Whether playback needs available wheels.
    pub wheels: bool,
    /// Freeplay family, if any.
    pub family: Option<String>,
    /// Merge identity, if any.
    pub merge_key: Option<String>,
    /// Minimum hold included in the watchdog deadline.
    pub hold_seconds: f64,
    /// Current scheduler state.
    pub state: String,
    /// Earliest time a requeued event may be reserved again.
    pub retry_at: f64,
    /// Admission time, once admitted.
    pub admitted_at: Option<f64>,
    /// Estimated (or bounded) end of the active event.
    pub ends_at: Option<f64>,
    /// Watchdog deadline for a media-backed admission.
    pub media_deadline: Option<f64>,
    /// Bound on the current reservation.
    pub reserved_until: Option<f64>,
    /// Whether the admission was open-ended.
    pub open_ended: bool,
}

/// One journalable state change; no event leaves the queue without one.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    /// Event identifier (0 for the idle watchdog).
    pub event_id: u64,
    /// Event kind.
    pub kind: String,
    /// New state.
    pub state: String,
    /// Reason for terminal or merged transitions.
    pub reason: Option<String>,
}

/// Caller observations for one background step; values, never callbacks.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Observation {
    /// A face is visible.
    pub face: bool,
    /// A cube is available.
    pub cube: bool,
    /// Media playback is busy.
    pub media_busy: bool,
    /// Families the caller currently forbids.
    pub unavailable_families: Vec<String>,
    /// Need brackets by need name ("energy", "play", "repair").
    pub needs_brackets: BTreeMap<String, String>,
    /// Happy emotion value for the simple mood.
    pub happy: f64,
    /// Confident emotion value for the simple mood.
    pub confident: f64,
}

/// Result of one engine call: transitions to journal plus the decision.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decision {
    /// Transitions produced by this call, in order.
    pub transitions: Vec<Transition>,
    /// The event received, reserved, admitted or scheduled, if any.
    pub event: Option<Event>,
    /// Uniform draws consumed by this call.
    pub draws_consumed: usize,
    /// Whether media still blocks scheduling, when evaluated.
    pub media_blocks: Option<bool>,
    /// Activity scores, best first, when scoring ran.
    pub scores: Vec<(String, f64)>,
    /// Simple mood classification, on background steps.
    pub mood: Option<String>,
}

fn check_draws(draws: &[f64]) -> Result<()> {
    if draws
        .iter()
        .any(|draw| !draw.is_finite() || !(0. ..1.).contains(draw))
    {
        return Err(Error::Invalid("draws must be in [0, 1)"));
    }
    Ok(())
}

fn mood_factor(family_id: &str, mood: &str) -> f64 {
    match (mood, family_id) {
        ("Sad", "calm") => 1.25,
        ("Sad", "social") => 0.75,
        ("Happy", "social" | "games") => 1.1,
        _ => 1.,
    }
}

/// Inputs for [`score_activities`]: explicit time, eligibility, family
/// history and mood classification.
#[derive(Debug, Clone, PartialEq)]
pub struct ScoringContext {
    /// Current monotonic time in seconds.
    pub now: f64,
    /// Family identifiers eligible for scoring.
    pub eligible: Vec<String>,
    /// Running family, if any.
    pub current_family: Option<String>,
    /// When the running family started.
    pub family_started_at: Option<f64>,
    /// Last stop time per family, for the repetition penalty.
    pub last_stop: BTreeMap<String, f64>,
    /// Simple mood classification ("Happy", "Sad" or "Default").
    pub mood: String,
}

/// Score eligible families. One draw is consumed per eligible non-running
/// family with a positive base score, in configuration order; the running
/// family consumes none. Returns scores sorted best first (configuration
/// order breaks ties) and the number of draws consumed.
pub fn score_activities(
    config: &FreeplayConfig,
    context: &ScoringContext,
    draws: &[f64],
) -> Result<(Vec<(String, f64)>, usize)> {
    let now = context.now;
    let eligible = &context.eligible;
    let current_family = context.current_family.as_deref();
    let family_started_at = context.family_started_at;
    let last_stop = &context.last_stop;
    let mood = context.mood.as_str();
    check_draws(draws)?;
    let mut scored: Vec<(usize, String, f64)> = Vec::new();
    let mut consumed = 0;
    for (index, family) in config.families.iter().enumerate() {
        if !eligible.iter().any(|name| name == &family.id) {
            continue;
        }
        let mut base = family.flat_score * mood_factor(&family.id, mood);
        if base <= 0. {
            continue;
        }
        let score = if current_family == Some(family.id.as_str()) {
            match family_started_at {
                Some(started) => {
                    let age = (now - started).max(0.);
                    let span = family.max_seconds.max(1e-9);
                    let running = 1. - (1. - config.running_floor) * (age / span).min(1.);
                    let bonus = config.running_bonus_max
                        * (1. - (age / config.running_bonus_window_seconds).min(1.));
                    (base * running + bonus + config.running_bonus_const)
                        .max(config.running_score_min)
                }
                None => {
                    if consumed >= draws.len() {
                        return Err(Error::Invalid("not enough draws for scoring"));
                    }
                    let score = base + draws[consumed] * config.score_noise;
                    consumed += 1;
                    score
                }
            }
        } else {
            if let Some(stopped) = last_stop.get(&family.id) {
                let age = (now - stopped).max(0.);
                let factor = config.repetition_floor
                    + (1. - config.repetition_floor)
                        * (age / config.repetition_window_seconds).min(1.);
                base *= factor;
            }
            if consumed >= draws.len() {
                return Err(Error::Invalid("not enough draws for scoring"));
            }
            let score = base + draws[consumed] * config.score_noise;
            consumed += 1;
            score
        };
        scored.push((index, family.id.clone(), score));
    }
    scored.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
    Ok((
        scored
            .into_iter()
            .map(|(_, id, score)| (id, score))
            .collect(),
        consumed,
    ))
}

/// Explicit-state scheduler. Create one per session; [`Self::reset`] starts
/// fresh. State does not survive Stop unless the caller keeps the object:
/// [`Self::cancel`] empties the queue with a transition per event, and a
/// fresh engine has no carry-over. Cooldowns live in one ledger and commit
/// only at admission (family rest commits when a family ends).
#[derive(Debug, Clone)]
pub struct FreeplayEngine {
    config: FreeplayConfig,
    last_now: f64,
    serial: u64,
    pending: Vec<Event>,
    reserved: Option<Event>,
    active: Option<Event>,
    cooldowns: BTreeMap<String, f64>,
    last_admitted_merge: BTreeMap<String, (u64, f64)>,
    last_expression: f64,
    last_interaction: f64,
    boredom: u8,
    next_freeplay: f64,
    next_fallback: f64,
    media_busy_since: Option<f64>,
    media_timed_out: bool,
    current_family: Option<String>,
    family_started_at: Option<f64>,
    family_last_stop: BTreeMap<String, f64>,
    excluded_family: Option<String>,
    undelivered: Vec<Transition>,
    inflight: Option<Vec<Transition>>,
}

impl FreeplayEngine {
    /// Create an engine whose silence and interaction clocks start at `now`.
    pub fn new(now: f64, config: FreeplayConfig) -> Result<Self> {
        config.validate()?;
        if !now.is_finite() {
            return Err(Error::Invalid("now"));
        }
        let mut engine = Self {
            config,
            last_now: now,
            serial: 0,
            pending: Vec::new(),
            reserved: None,
            active: None,
            cooldowns: BTreeMap::new(),
            last_admitted_merge: BTreeMap::new(),
            last_expression: now,
            last_interaction: now,
            boredom: 0,
            next_freeplay: now,
            next_fallback: f64::NEG_INFINITY,
            media_busy_since: None,
            media_timed_out: false,
            current_family: None,
            family_started_at: None,
            family_last_stop: BTreeMap::new(),
            excluded_family: None,
            undelivered: Vec::new(),
            inflight: None,
        };
        engine.reset(now)?;
        Ok(engine)
    }

    /// Start fresh at `now`, with no carry-over from previous state.
    pub fn reset(&mut self, now: f64) -> Result<()> {
        if !now.is_finite() {
            return Err(Error::Invalid("now"));
        }
        self.last_now = now;
        self.serial = 0;
        self.pending.clear();
        self.reserved = None;
        self.active = None;
        self.cooldowns.clear();
        self.last_admitted_merge.clear();
        self.last_expression = now;
        self.last_interaction = now;
        self.boredom = 0;
        self.next_freeplay = now + self.config.freeplay_first_delay_seconds;
        self.next_fallback = f64::NEG_INFINITY;
        self.media_busy_since = None;
        self.media_timed_out = false;
        self.current_family = None;
        self.family_started_at = None;
        self.family_last_stop.clear();
        self.excluded_family = None;
        self.undelivered.clear();
        self.inflight = None;
        Ok(())
    }

    /// Transitions produced before a call raised (for example a missing draw
    /// after expiries already happened). Drain and journal them; the queue
    /// never discards an event silently, even on a caller error.
    pub fn drain_transitions(&mut self) -> Vec<Transition> {
        std::mem::take(&mut self.undelivered)
    }

    /// Pending events, in arrival order.
    pub fn pending(&self) -> &[Event] {
        &self.pending
    }

    /// The reserved event, if any.
    pub fn reserved(&self) -> Option<&Event> {
        self.reserved.as_ref()
    }

    /// The active event, if any.
    pub fn active(&self) -> Option<&Event> {
        self.active.as_ref()
    }

    /// The single cooldown ledger.
    pub fn cooldowns(&self) -> &BTreeMap<String, f64> {
        &self.cooldowns
    }

    /// Boredom stage: 0 none, 1 bored, 2 activity, 3 protest.
    pub fn boredom(&self) -> u8 {
        self.boredom
    }

    /// The running freeplay family, if any.
    pub fn current_family(&self) -> Option<&str> {
        self.current_family.as_deref()
    }

    fn tick(&mut self, now: f64) -> Result<()> {
        if !now.is_finite() {
            return Err(Error::Invalid("now"));
        }
        if now < self.last_now {
            return Err(Error::Invalid("now must be monotonic"));
        }
        self.last_now = now;
        Ok(())
    }

    fn transition(
        transitions: &mut Vec<Transition>,
        event: &mut Event,
        state: &str,
        reason: Option<String>,
    ) {
        event.state = state.into();
        transitions.push(Transition {
            event_id: event.id,
            kind: event.kind.clone(),
            state: state.into(),
            reason,
        });
    }

    fn end_family(&mut self, now: f64, family: Option<&str>) {
        let target = match family {
            Some(name) => Some(name.to_string()),
            None => self.current_family.clone(),
        };
        let Some(target) = target else { return };
        self.family_last_stop.insert(target.clone(), now);
        self.cooldowns.insert(
            format!("family:{target}"),
            now + self.config.family_rest_seconds,
        );
        if self.current_family.as_deref() == Some(target.as_str()) {
            self.current_family = None;
            self.family_started_at = None;
        }
    }

    fn refuse(
        &mut self,
        transitions: &mut Vec<Transition>,
        event: &mut Event,
        now: f64,
        reason: &str,
    ) {
        Self::transition(transitions, event, "refused", Some(reason.into()));
        if event.kind == "fallback" {
            self.next_fallback = now + self.config.fallback_retry_seconds;
        }
        if let Some(family) = event.family.clone() {
            self.end_family(now, Some(&family));
        }
    }

    /// Offer an event. Probability below 1 consumes exactly one draw.
    pub fn receive(&mut self, now: f64, offered: &EventInput, draws: &[f64]) -> Result<Decision> {
        self.tick(now)?;
        check_draws(draws)?;
        if offered.kind.is_empty() {
            return Err(Error::Invalid("kind"));
        }
        if !(0. ..=1.).contains(&offered.probability) {
            return Err(Error::Invalid("probability"));
        }
        if offered.cooldown_seconds < 0. || offered.hold_seconds < 0. {
            return Err(Error::Invalid("cooldown and hold"));
        }
        if let Some(family) = &offered.family {
            if !self.config.families.iter().any(|f| &f.id == family) {
                return Err(Error::Invalid("unknown family"));
            }
        }
        let mut consumed = 0;
        if offered.probability < 1. {
            if draws.is_empty() {
                return Err(Error::Invalid("a probability draw is required"));
            }
            consumed = 1;
        }
        let ttl = offered
            .ttl_seconds
            .unwrap_or(if offered.rank >= self.config.interrupt_rank {
                self.config.urgent_ttl_seconds
            } else {
                self.config.normal_ttl_seconds
            });
        if ttl <= 0. {
            return Err(Error::Invalid("ttl"));
        }
        self.serial += 1;
        let mut event = Event {
            id: self.serial,
            kind: offered.kind.clone(),
            situation: offered
                .situation
                .clone()
                .unwrap_or_else(|| offered.kind.clone()),
            rank: offered.rank,
            source: offered.source.clone(),
            key: format!("{}:{}", offered.kind, offered.source),
            expires_at: now + ttl,
            cooldown_seconds: offered.cooldown_seconds,
            wheels: offered.wheels,
            family: offered.family.clone(),
            merge_key: offered.merge_key.clone(),
            hold_seconds: offered.hold_seconds,
            state: "received".into(),
            retry_at: f64::NEG_INFINITY,
            admitted_at: None,
            ends_at: None,
            media_deadline: None,
            reserved_until: None,
            open_ended: false,
        };
        let mut transitions = Vec::new();
        Self::transition(&mut transitions, &mut event, "received", None);
        if let Some(merge_key) = &offered.merge_key {
            let queued = self
                .pending
                .iter()
                .chain(self.reserved.iter())
                .chain(self.active.iter())
                .find(|queued| queued.merge_key.as_deref() == Some(merge_key.as_str()))
                .map(|queued| queued.id);
            if let Some(into) = queued {
                Self::transition(
                    &mut transitions,
                    &mut event,
                    "merged",
                    Some(format!("merged_into_{into}")),
                );
                return Ok(Decision {
                    transitions,
                    event: Some(event),
                    draws_consumed: consumed,
                    ..Decision::default()
                });
            }
            if let Some(&(into, at)) = self.last_admitted_merge.get(merge_key) {
                if offered.merge_window_seconds > 0. && now - at < offered.merge_window_seconds {
                    Self::transition(
                        &mut transitions,
                        &mut event,
                        "merged",
                        Some(format!("merged_into_{into}")),
                    );
                    return Ok(Decision {
                        transitions,
                        event: Some(event),
                        draws_consumed: consumed,
                        ..Decision::default()
                    });
                }
            }
        }
        if consumed == 1 && draws[0] >= offered.probability {
            self.refuse(&mut transitions, &mut event, now, "probability");
            return Ok(Decision {
                transitions,
                event: Some(event),
                draws_consumed: consumed,
                ..Decision::default()
            });
        }
        if self.pending.len() >= self.config.queue_capacity {
            let lowest = self
                .pending
                .iter()
                .enumerate()
                .min_by_key(|(_, item)| (item.rank, item.id))
                .map(|(index, item)| (index, item.rank));
            if let Some((index, rank)) = lowest {
                if rank >= event.rank {
                    self.refuse(&mut transitions, &mut event, now, "queue_full");
                    return Ok(Decision {
                        transitions,
                        event: Some(event),
                        draws_consumed: consumed,
                        ..Decision::default()
                    });
                }
                let mut displaced = self.pending.remove(index);
                self.refuse(
                    &mut transitions,
                    &mut displaced,
                    now,
                    "displaced_by_higher_rank",
                );
            }
        }
        Self::transition(&mut transitions, &mut event, "pending", None);
        self.pending.push(event.clone());
        Ok(Decision {
            transitions,
            event: Some(event),
            draws_consumed: consumed,
            ..Decision::default()
        })
    }

    /// Expire pending events, finish or watchdog-release the active event,
    /// bound a stale reservation, and report whether media still blocks
    /// scheduling. The watchdog never truncates a clip before its estimated
    /// end plus hold plus grace, and an idle busy episode unblocks once.
    pub fn advance(&mut self, now: f64, media_busy: bool) -> Result<Decision> {
        self.tick(now)?;
        let mut transitions = Vec::new();
        let media_blocks = self.watchdog(now, media_busy, &mut transitions);
        if let Some(reserved) = &self.reserved {
            if reserved.reserved_until.is_some_and(|until| now >= until) {
                let mut stale = self.reserved.take().unwrap();
                self.refuse(&mut transitions, &mut stale, now, "reservation_timeout");
            }
        }
        let mut index = 0;
        while index < self.pending.len() {
            if now >= self.pending[index].expires_at {
                let mut event = self.pending.remove(index);
                let reason = if self.active.is_some() && !self.can_interrupt(&event) {
                    "lower_rank_while_busy"
                } else {
                    "expired"
                };
                Self::transition(&mut transitions, &mut event, "expired", Some(reason.into()));
                if event.family.is_some()
                    && event.family.as_deref() == self.current_family.as_deref()
                {
                    self.end_family(now, None);
                }
            } else {
                index += 1;
            }
        }
        Ok(Decision {
            transitions,
            media_blocks: Some(media_blocks),
            ..Decision::default()
        })
    }

    fn watchdog(&mut self, now: f64, media_busy: bool, transitions: &mut Vec<Transition>) -> bool {
        if !media_busy {
            self.media_busy_since = None;
            self.media_timed_out = false;
            if self
                .active
                .as_ref()
                .is_some_and(|active| active.ends_at.is_some_and(|ends| now >= ends))
            {
                self.finish_active(transitions, now, None);
            }
            return false;
        }
        if self.media_timed_out {
            return false;
        }
        if self.active.is_some() {
            self.media_busy_since = None;
            let (deadline, ends, open_ended) = {
                let active = self.active.as_ref().unwrap();
                (active.media_deadline, active.ends_at, active.open_ended)
            };
            if let Some(deadline) = deadline {
                if now >= deadline {
                    self.finish_active(transitions, now, Some("watchdog/media_busy_timeout"));
                    self.media_timed_out = true;
                    return false;
                }
                if let Some(ends) = ends {
                    self.active.as_mut().unwrap().ends_at = Some(deadline.min(ends.max(now + 0.1)));
                }
            } else if open_ended && ends.is_some_and(|ends| now >= ends) {
                self.finish_active(transitions, now, Some("active_timeout"));
            }
            return true;
        }
        let since = *self.media_busy_since.get_or_insert(now);
        if now - since >= self.config.idle_media_timeout_seconds {
            transitions.push(Transition {
                event_id: 0,
                kind: "watchdog".into(),
                state: "timeout".into(),
                reason: Some("watchdog/media_busy_timeout_no_active".into()),
            });
            self.media_timed_out = true;
            return false;
        }
        true
    }

    fn can_interrupt(&self, event: &Event) -> bool {
        event.rank >= self.config.interrupt_rank
            && self
                .active
                .as_ref()
                .is_none_or(|active| event.rank > active.rank)
    }

    /// Reserve the highest-ranked admissible event (rank, then arrival).
    /// Cooldown and wheel refusals are terminal transitions; busy, retry and
    /// not-ready events stay pending and are never discarded here.
    pub fn reserve(
        &mut self,
        now: f64,
        wheels_available: bool,
        busy: bool,
        media_busy: bool,
        not_ready_kinds: &[String],
    ) -> Result<Decision> {
        let advanced = self.advance(now, media_busy)?;
        let mut transitions = advanced.transitions;
        if self.reserved.is_some() {
            return Ok(Decision {
                transitions,
                media_blocks: advanced.media_blocks,
                ..Decision::default()
            });
        }
        'scan: loop {
            let mut order: Vec<usize> = (0..self.pending.len()).collect();
            order.sort_by_key(|&index| {
                let event = &self.pending[index];
                (std::cmp::Reverse(event.rank), event.id)
            });
            for index in order {
                let event = &self.pending[index];
                let reason = if event.wheels && !wheels_available {
                    Some("wheels_disabled")
                } else if now
                    < self
                        .cooldowns
                        .get(&event.key)
                        .copied()
                        .unwrap_or(f64::NEG_INFINITY)
                {
                    Some("cooldown")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    let mut refused = self.pending.remove(index);
                    self.refuse(&mut transitions, &mut refused, now, reason);
                    continue 'scan;
                }
                let event = &self.pending[index];
                if now >= event.retry_at
                    && !not_ready_kinds.iter().any(|kind| kind == &event.kind)
                    && (!busy && self.active.is_none() || self.can_interrupt(event))
                {
                    let mut event = self.pending.remove(index);
                    event.reserved_until = Some(
                        event
                            .expires_at
                            .min(now + self.config.reserve_timeout_seconds),
                    );
                    Self::transition(&mut transitions, &mut event, "reserved", None);
                    self.reserved = Some(event.clone());
                    return Ok(Decision {
                        transitions,
                        event: Some(event),
                        media_blocks: advanced.media_blocks,
                        ..Decision::default()
                    });
                }
            }
            return Ok(Decision {
                transitions,
                media_blocks: advanced.media_blocks,
                ..Decision::default()
            });
        }
    }

    /// Return a reserved event to pending, or terminate it explicitly.
    pub fn requeue(&mut self, now: f64, event_id: u64, reason: &str) -> Result<Decision> {
        self.tick(now)?;
        if self.reserved.as_ref().map(|event| event.id) != Some(event_id) {
            return Err(Error::Invalid("event is not reserved"));
        }
        let mut transitions = Vec::new();
        let mut event = self.reserved.take().unwrap();
        event.reserved_until = None;
        if now >= event.expires_at {
            Self::transition(&mut transitions, &mut event, "expired", Some(reason.into()));
        } else if self.pending.len() >= self.config.queue_capacity {
            self.refuse(&mut transitions, &mut event, now, "queue_full");
        } else {
            event.retry_at = now + self.config.playback_retry_seconds;
            Self::transition(&mut transitions, &mut event, "pending", Some(reason.into()));
            self.pending.push(event.clone());
        }
        Ok(Decision {
            transitions,
            event: Some(event),
            ..Decision::default()
        })
    }

    /// Admit a reserved event after the caller's gate accepted playback.
    /// This is the only point where its cooldown commits. `ends_at=None`
    /// is an open-ended window (for example feeding): no media deadline, but
    /// still bounded by `max_active_seconds`.
    pub fn admit(
        &mut self,
        now: f64,
        event_id: u64,
        ends_at: Option<f64>,
        media_watchdog: bool,
    ) -> Result<Decision> {
        self.tick(now)?;
        if self.reserved.as_ref().map(|event| event.id) != Some(event_id) {
            return Err(Error::Invalid("event is not reserved"));
        }
        if ends_at.is_some_and(|ends| !ends.is_finite() || ends < now) {
            return Err(Error::Invalid("ends_at"));
        }
        let mut transitions = Vec::new();
        let mut event = self.reserved.take().unwrap();
        event.reserved_until = None;
        if self.active.is_some() {
            let reason = format!("interrupted_by_{}", event.kind);
            self.finish_active(&mut transitions, now, Some(&reason));
        }
        if event.cooldown_seconds != 0. {
            self.cooldowns
                .insert(event.key.clone(), now + event.cooldown_seconds);
        }
        if let Some(merge_key) = &event.merge_key {
            self.last_admitted_merge
                .insert(merge_key.clone(), (event.id, now));
        }
        self.last_expression = now;
        event.admitted_at = Some(now);
        event.open_ended = ends_at.is_none();
        event.ends_at = Some(ends_at.unwrap_or(now + self.config.max_active_seconds));
        event.media_deadline = if media_watchdog && ends_at.is_some() {
            Some(
                now.max(event.ends_at.unwrap())
                    .max(now + event.hold_seconds)
                    + self.config.media_grace_seconds,
            )
        } else {
            None
        };
        let family = event.family.clone();
        let situation = event.situation.clone();
        let kind = event.kind.clone();
        Self::transition(&mut transitions, &mut event, "admitted", None);
        self.active = Some(event.clone());
        // A newly admitted clip starts its own watchdog episode, even if the
        // previous one timed out while media stayed busy.
        self.media_timed_out = false;
        self.media_busy_since = None;
        match family {
            Some(family) => {
                if self.current_family.as_deref() != Some(family.as_str()) {
                    self.end_family(now, None);
                    self.current_family = Some(family);
                    self.family_started_at = Some(now);
                    self.excluded_family = None;
                }
            }
            None => self.end_family(now, None),
        }
        if situation == "bored" && now - self.last_interaction >= self.config.bored_alone_seconds {
            self.boredom = self.boredom.max(1);
        }
        if kind == "boredom_activity" {
            self.boredom = 2;
        }
        if kind == "boredom_protest" {
            self.boredom = 3;
        }
        Ok(Decision {
            transitions,
            event: Some(event),
            ..Decision::default()
        })
    }

    fn finish_active(&mut self, transitions: &mut Vec<Transition>, now: f64, reason: Option<&str>) {
        let Some(mut event) = self.active.take() else {
            return;
        };
        Self::transition(
            transitions,
            &mut event,
            if reason.is_some() {
                "interrupted"
            } else {
                "done"
            },
            reason.map(str::to_string),
        );
        self.last_expression = now;
        if reason.is_some() {
            self.end_family(now, None);
        }
        if event.family.is_none() {
            self.next_freeplay = now;
        }
    }

    /// Finish the active event (done, or interrupted with a reason).
    pub fn finish(&mut self, now: f64, reason: Option<&str>) -> Result<Decision> {
        self.tick(now)?;
        let mut transitions = Vec::new();
        self.finish_active(&mut transitions, now, reason);
        Ok(Decision {
            transitions,
            ..Decision::default()
        })
    }

    /// Stop: terminate active, reserved and pending, each with a transition.
    pub fn cancel(&mut self, now: f64, reason: &str) -> Result<Decision> {
        self.tick(now)?;
        let mut transitions = Vec::new();
        self.finish_active(&mut transitions, now, Some(reason));
        if let Some(mut reserved) = self.reserved.take() {
            self.refuse(&mut transitions, &mut reserved, now, reason);
        }
        while !self.pending.is_empty() {
            let mut event = self.pending.remove(0);
            self.refuse(&mut transitions, &mut event, now, reason);
        }
        self.end_family(now, None);
        Ok(Decision {
            transitions,
            ..Decision::default()
        })
    }

    /// End the current family and exclude it from the next choice.
    pub fn change_family(&mut self, now: f64) -> Result<Decision> {
        self.tick(now)?;
        self.excluded_family = self.current_family.clone();
        self.end_family(now, None);
        Ok(Decision::default())
    }

    /// Record interaction: boredom resets, bored pending work is refused.
    pub fn interacted(&mut self, now: f64) -> Result<Decision> {
        self.tick(now)?;
        let mut transitions = Vec::new();
        self.last_interaction = now;
        self.boredom = 0;
        let mut index = 0;
        while index < self.pending.len() {
            let event = &self.pending[index];
            if event.kind.starts_with("boredom")
                || (event.kind == "fallback" && event.situation == "bored")
            {
                let mut event = self.pending.remove(index);
                self.refuse(&mut transitions, &mut event, now, "interaction");
            } else {
                index += 1;
            }
        }
        Ok(Decision {
            transitions,
            ..Decision::default()
        })
    }

    fn eligible_families(&self, observation: &Observation, now: f64) -> Result<Vec<String>> {
        let route = if observation.face && observation.cube {
            "both"
        } else if observation.face {
            "face"
        } else if observation.cube {
            "cube"
        } else {
            "alone"
        };
        let mut brackets: BTreeMap<String, String> = BTreeMap::new();
        for (need, bracket) in &observation.needs_brackets {
            let normalized = capitalize(bracket);
            if !BRACKETS.contains(&normalized.as_str()) {
                return Err(Error::Invalid("need bracket"));
            }
            brackets.insert(need.to_lowercase(), normalized);
        }
        let mut eligible: Vec<String> = self
            .config
            .families
            .iter()
            .filter(|family| {
                family.routes.iter().any(|name| name == route)
                    && !observation
                        .unavailable_families
                        .iter()
                        .any(|name| name == &family.id)
                    && self.excluded_family.as_deref() != Some(family.id.as_str())
                    && self
                        .cooldowns
                        .get(&format!("family:{}", family.id))
                        .copied()
                        .unwrap_or(f64::NEG_INFINITY)
                        <= now
            })
            .map(|family| family.id.clone())
            .collect();
        if brackets
            .get("energy")
            .is_some_and(|bracket| LOW_BRACKETS.contains(&bracket.as_str()))
        {
            eligible.retain(|name| name != "exploration" && name != "cube_play");
        }
        Ok(eligible)
    }

    fn schedule_family(
        &mut self,
        transitions: &mut Vec<Transition>,
        now: f64,
        family_id: &str,
        kind: &str,
    ) -> Result<Event> {
        let wheels = self
            .config
            .families
            .iter()
            .find(|family| family.id == family_id)
            .is_some_and(|family| family.wheels);
        let mut offered = EventInput::new(kind, 10);
        offered.situation = Some(family_id.into());
        offered.family = Some(family_id.into());
        offered.wheels = wheels;
        let decision = self.receive(now, &offered, &[])?;
        transitions.extend(decision.transitions);
        Ok(decision.event.unwrap())
    }

    /// Anti-silence, boredom progression and freeplay activity choice.
    /// Draw order: one interval draw at a freeplay opportunity, then one
    /// scoring draw per eligible non-running family in configuration order.
    /// A critical need strictly prioritizes the calm family when eligible.
    pub fn background(
        &mut self,
        now: f64,
        observation: &Observation,
        draws: &[f64],
    ) -> Result<Decision> {
        match self.background_inner(now, observation, draws) {
            Ok(decision) => {
                self.inflight = None;
                Ok(decision)
            }
            Err(error) => {
                if let Some(inflight) = self.inflight.take() {
                    self.undelivered.extend(inflight);
                }
                Err(error)
            }
        }
    }

    fn background_inner(
        &mut self,
        now: f64,
        observation: &Observation,
        draws: &[f64],
    ) -> Result<Decision> {
        check_draws(draws)?;
        let mood = simple_mood(observation.happy, observation.confident);
        let advanced = self.advance(now, observation.media_busy)?;
        let mut transitions = advanced.transitions;
        self.inflight = Some(transitions.clone());
        let media_blocks = advanced.media_blocks;
        let base = |transitions: Vec<Transition>| Decision {
            transitions,
            media_blocks,
            mood: Some(mood.into()),
            ..Decision::default()
        };
        if self.active.is_some() || self.reserved.is_some() || !self.pending.is_empty() {
            return Ok(base(transitions));
        }
        let ignored = now - self.last_interaction;
        if (self.boredom == 1 || self.boredom == 2)
            && ignored >= self.config.boredom_protest_seconds
            && now >= self.next_fallback
        {
            self.next_fallback = now + 30.;
            let mut offered = EventInput::new("boredom_protest", 10);
            offered.situation = Some("bored_protest".into());
            let decision = self.receive(now, &offered, &[])?;
            transitions.extend(decision.transitions);
            self.inflight = Some(transitions.clone());
            let mut result = base(transitions);
            result.event = decision.event;
            return Ok(result);
        }
        let mut eligible = self.eligible_families(observation, now)?;
        if self.boredom == 1
            && ignored >= self.config.boredom_activity_seconds
            && now >= self.next_freeplay
        {
            let family = if observation.cube {
                "cube_play"
            } else {
                "exploration"
            };
            if eligible.iter().any(|name| name == family) {
                let event =
                    self.schedule_family(&mut transitions, now, family, "boredom_activity")?;
                self.inflight = Some(transitions.clone());
                let mut result = base(transitions);
                result.event = Some(event);
                return Ok(result);
            }
        }
        if self.boredom == 0
            && !observation.face
            && ignored >= self.config.bored_alone_seconds
            && now >= self.next_fallback
        {
            let mut offered = EventInput::new("fallback", 10);
            offered.situation = Some("bored".into());
            let decision = self.receive(now, &offered, &[])?;
            transitions.extend(decision.transitions);
            self.inflight = Some(transitions.clone());
            self.next_freeplay = now + self.config.freeplay_first_delay_seconds;
            let mut result = base(transitions);
            result.event = decision.event;
            return Ok(result);
        }
        let silence = if observation.face {
            self.config.silence_face_seconds
        } else {
            self.config.silence_alone_seconds
        };
        if now - self.last_expression >= silence {
            if now >= self.next_fallback {
                let mut offered = EventInput::new("fallback", 10);
                offered.situation = Some(
                    if observation.face {
                        "social_glance"
                    } else {
                        "bored"
                    }
                    .into(),
                );
                let decision = self.receive(now, &offered, &[])?;
                transitions.extend(decision.transitions);
                self.inflight = Some(transitions.clone());
                self.next_freeplay = now + self.config.freeplay_first_delay_seconds;
                let mut result = base(transitions);
                result.event = decision.event;
                return Ok(result);
            }
            return Ok(base(transitions));
        }
        if now < self.next_freeplay {
            return Ok(base(transitions));
        }
        let brackets: Vec<String> = observation
            .needs_brackets
            .values()
            .map(|bracket| capitalize(bracket))
            .collect();
        let critical = brackets.iter().any(|bracket| bracket == "Critical");
        let mut critical_winner = if critical && eligible.iter().any(|name| name == "calm") {
            Some("calm".to_string())
        } else {
            None
        };
        let current = self.current_family.clone();
        let mut keep_current = false;
        let mut end_current = false;
        if let (Some(current_name), Some(started)) = (&current, self.family_started_at) {
            let spec = self
                .config
                .families
                .iter()
                .find(|family| &family.id == current_name)
                .unwrap()
                .clone();
            let age = now - started;
            if !eligible.iter().any(|name| name == current_name)
                || age >= spec.max_seconds.min(60.)
                || critical_winner
                    .as_deref()
                    .is_some_and(|winner| winner != current_name.as_str())
            {
                end_current = true;
            } else if age < spec.min_seconds {
                keep_current = true;
            }
        }
        // Validate the draw count before mutating family or schedule state:
        // one interval draw, plus one scoring draw per eligible non-running
        // family when neither keeping the current family nor strict priority.
        let eligible_after: Vec<String> = eligible
            .iter()
            .filter(|name| !end_current || Some(name.as_str()) != current.as_deref())
            .cloned()
            .collect();
        let critical_after = if critical && eligible_after.iter().any(|name| name == "calm") {
            Some("calm".to_string())
        } else {
            None
        };
        let mut needed = 1;
        if !keep_current && critical_after.is_none() {
            let running = if end_current {
                None
            } else {
                current.as_deref()
            };
            needed += self
                .config
                .families
                .iter()
                .filter(|family| {
                    eligible_after.iter().any(|name| name == &family.id)
                        && Some(family.id.as_str()) != running
                        && family.flat_score > 0.
                })
                .count();
        }
        if draws.len() < needed {
            return Err(Error::Invalid("not enough draws for freeplay opportunity"));
        }
        if end_current {
            self.end_family(now, None);
            eligible = self.eligible_families(observation, now)?;
            critical_winner = critical_after;
        }
        self.next_freeplay = now
            + self.config.freeplay_interval_min_seconds
            + draws[0] * self.config.freeplay_interval_span_seconds;
        if keep_current {
            if let Some(current_name) = &current {
                let event =
                    self.schedule_family(&mut transitions, now, current_name, "freeplay")?;
                self.inflight = Some(transitions.clone());
                let mut result = base(transitions);
                result.event = Some(event);
                result.draws_consumed = 1;
                return Ok(result);
            }
        }
        if let Some(winner) = &critical_winner {
            let event = self.schedule_family(&mut transitions, now, winner, "freeplay")?;
            self.inflight = Some(transitions.clone());
            let mut result = base(transitions);
            result.event = Some(event);
            result.draws_consumed = 1;
            return Ok(result);
        }
        let (scores, consumed) = score_activities(
            &self.config.clone(),
            &ScoringContext {
                now,
                eligible: eligible.clone(),
                current_family: self.current_family.clone(),
                family_started_at: self.family_started_at,
                last_stop: self.family_last_stop.clone(),
                mood: mood.into(),
            },
            &draws[1..],
        )?;
        if scores.is_empty() {
            let mut result = base(transitions);
            result.draws_consumed = 1 + consumed;
            result.scores = scores;
            return Ok(result);
        }
        let winner = scores[0].0.clone();
        let event = self.schedule_family(&mut transitions, now, &winner, "freeplay")?;
        self.inflight = Some(transitions.clone());
        let mut result = base(transitions);
        result.event = Some(event);
        result.draws_consumed = 1 + consumed;
        result.scores = scores;
        Ok(result)
    }
}

fn capitalize(value: &str) -> String {
    let lower = value.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}
