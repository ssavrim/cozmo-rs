//! Typed event dispatch, one-shot handlers and child dispatchers.
use crate::{
    camera::CameraFrame,
    protocol::{Packet, RobotState},
    sensors::Orientation,
};
#[derive(Debug, Clone)]
pub enum Event {
    RobotFound,
    RobotReady,
    Packet(Packet),
    Camera(CameraFrame),
    RobotState(RobotState),
    Status { flag: u32, active: bool },
    Orientation(Orientation),
    RobotTapped,
    AudioCompleted,
    AnimationCompleted,
    AnimationEvent { event_id: u8, timestamp: u32 },
    ReactionTrigger(String),
    BehaviorDone,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    RobotFound,
    RobotReady,
    Packet,
    Camera,
    RobotState,
    Status,
    Orientation,
    RobotTapped,
    AudioCompleted,
    AnimationCompleted,
    AnimationEvent,
    ReactionTrigger,
    BehaviorDone,
}
impl Event {
    pub fn kind(&self) -> EventKind {
        match self {
            Self::RobotFound => EventKind::RobotFound,
            Self::RobotReady => EventKind::RobotReady,
            Self::Packet(_) => EventKind::Packet,
            Self::Camera(_) => EventKind::Camera,
            Self::RobotState(_) => EventKind::RobotState,
            Self::Status { .. } => EventKind::Status,
            Self::Orientation(_) => EventKind::Orientation,
            Self::RobotTapped => EventKind::RobotTapped,
            Self::AudioCompleted => EventKind::AudioCompleted,
            Self::AnimationCompleted => EventKind::AnimationCompleted,
            Self::AnimationEvent { .. } => EventKind::AnimationEvent,
            Self::ReactionTrigger(_) => EventKind::ReactionTrigger,
            Self::BehaviorDone => EventKind::BehaviorDone,
        }
    }
}
struct Handler {
    id: u64,
    kind: EventKind,
    once: bool,
    callback: Box<dyn FnMut(&Event) + Send>,
}
#[derive(Default)]
pub struct Dispatcher {
    handlers: Vec<Handler>,
    next: u64,
    pub children: Vec<Dispatcher>,
}
impl Dispatcher {
    pub fn add_handler(
        &mut self,
        kind: EventKind,
        once: bool,
        callback: impl FnMut(&Event) + Send + 'static,
    ) -> u64 {
        self.next += 1;
        self.handlers.push(Handler {
            id: self.next,
            kind,
            once,
            callback: Box::new(callback),
        });
        self.next
    }
    pub fn remove_handler(&mut self, id: u64) {
        self.handlers.retain(|h| h.id != id);
    }
    pub fn clear(&mut self) {
        self.handlers.clear();
        self.children.clear();
    }
    pub fn dispatch(&mut self, event: &Event) {
        for handler in &mut self.handlers {
            if handler.kind == event.kind() {
                (handler.callback)(event);
            }
        }
        self.handlers.retain(|h| !h.once || h.kind != event.kind());
        for child in &mut self.children {
            child.dispatch(event);
        }
    }
}
