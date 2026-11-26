//! Pure companion policy. Returned actions do not command motors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Halt,
    StopSearch,
    React,
    Greet,
    Search,
}
#[derive(Debug, Clone, Default)]
pub struct Observation {
    pub now: f64,
    pub link_ok: bool,
    pub camera_ok: bool,
    pub unsafe_state: bool,
    pub on_charger: bool,
    pub low_battery: bool,
    pub face: bool,
    pub poked: bool,
    pub cube_tapped: bool,
    pub motion: bool,
    pub searching: bool,
    pub search_reason: Option<String>,
}
#[derive(Debug, Clone)]
pub struct CompanionBrain {
    pub enabled: bool,
    pub state: &'static str,
    pub reason: String,
    pub started_at: f64,
    pub last_face_at: Option<f64>,
    pub last_greeting_at: Option<f64>,
    pub last_search_at: Option<f64>,
    pub search_attempts: usize,
    was_searching: bool,
    last_poke: Option<f64>,
    last_cube: Option<f64>,
    last_motion: Option<f64>,
}
impl Default for CompanionBrain {
    fn default() -> Self {
        Self {
            enabled: false,
            state: "off",
            reason: "Companion mode disabled".into(),
            started_at: 0.,
            last_face_at: None,
            last_greeting_at: None,
            last_search_at: None,
            search_attempts: 0,
            was_searching: false,
            last_poke: None,
            last_cube: None,
            last_motion: None,
        }
    }
}
impl CompanionBrain {
    pub fn start(&mut self, now: f64) {
        *self = Self::default();
        self.enabled = true;
        self.started_at = now;
        self.set("observing", "Observing surroundings");
    }
    pub fn stop(&mut self, reason: impl Into<String>) {
        self.enabled = false;
        self.state = "off";
        self.reason = reason.into();
    }
    fn set(&mut self, state: &'static str, reason: &str) {
        self.state = state;
        self.reason = reason.into();
    }
    pub fn step(&mut self, o: &Observation) -> Option<Action> {
        if !self.enabled {
            return None;
        }
        if !o.now.is_finite() || !o.link_ok || !o.camera_ok || o.unsafe_state {
            self.stop("Safety: link, camera or sensor unavailable");
            return Some(Action::Halt);
        }
        if o.low_battery {
            self.set(
                "resting",
                "Low battery: resting; automatic docking is unavailable",
            );
            return o.searching.then_some(Action::StopSearch);
        }
        if o.poked && self.last_poke.is_none_or(|at| o.now - at >= 10.) {
            self.last_poke = Some(o.now);
            self.set("reacting", "Touch detected");
            return Some(Action::React);
        }
        if o.cube_tapped && self.last_cube.is_none_or(|at| o.now - at >= 10.) {
            self.last_cube = Some(o.now);
            self.set("reacting", "Cube tapped");
            return Some(Action::React);
        }
        if o.face {
            self.last_face_at = Some(o.now);
            self.search_attempts = 0;
            self.set("interacting", "Face detected");
            if self.last_greeting_at.is_none_or(|at| o.now - at >= 45.) {
                self.last_greeting_at = Some(o.now);
                return Some(Action::Greet);
            }
            return None;
        }
        if o.motion && !o.searching && self.last_motion.is_none_or(|at| o.now - at >= 30.) {
            self.last_motion = Some(o.now);
            self.set("reacting", "Visible movement");
            return Some(Action::React);
        }
        if o.searching {
            self.was_searching = true;
            self.set("searching", "Searching for a person");
            return None;
        }
        if self.was_searching {
            self.was_searching = false;
            self.last_search_at = Some(o.now);
        }
        if o.on_charger {
            self.set("observing", "On charger: observing without movement");
            return None;
        }
        if o.now - self.last_face_at.unwrap_or(self.started_at) >= 12.
            && self.last_search_at.is_none_or(|at| o.now - at >= 20.)
            && self.search_attempts < 3
        {
            self.search_attempts += 1;
            self.last_search_at = Some(o.now);
            self.set("searching", "Searching for a person");
            return Some(Action::Search);
        }
        self.set(
            "observing",
            if self.search_attempts < 3 {
                "Observing surroundings"
            } else {
                "Paused after several searches"
            },
        );
        None
    }
}
