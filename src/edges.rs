#![allow(clippy::too_many_arguments)] // Pose coordinates and an explicit time are separate arguments.
//! Known table edges, travelled floor and bounded cliff retreat. Distances in mm.
use crate::robot::status;
use rand::Rng;
use std::collections::VecDeque;
pub const FRONT_MM: f64 = 22.1;
pub const REAR_MM: f64 = 55.9;
pub const HALF_WIDTH_MM: f64 = 27.1;
pub const SENSOR_MM: f64 = 20.;
pub const TURN_MARGIN_MM: f64 = 15.;
pub fn angle(v: f64) -> f64 {
    v.sin().atan2(v.cos())
}
#[derive(Debug, Clone, Copy)]
pub struct Edge {
    pub x: f64,
    pub y: f64,
    pub heading: f64,
    pub seen: f64,
}
#[derive(Debug, Clone, Default)]
pub struct TableMemory {
    pub origin: Option<u32>,
    pub poses: VecDeque<(f64, f64, f64)>,
    pub edges: VecDeque<Edge>,
    grace_until: f64,
}
impl TableMemory {
    fn use_origin(&mut self, origin: u32) {
        if self.origin != Some(origin) {
            self.origin = Some(origin);
            self.poses.clear();
            self.edges.clear();
        }
    }
    pub fn observe(&mut self, x: f64, y: f64, heading: f64, origin: u32, flags: u32, now: f64) {
        let lifted = flags & (status::IS_PICKED_UP | status::IS_FALLING) != 0;
        if lifted {
            if now >= self.grace_until {
                self.edges.retain(|e| e.seen < now - 2.5);
            }
            self.grace_until = now + 1.5;
        } else {
            self.note_pose(x, y, heading, origin);
        }
        if flags & status::CLIFF_DETECTED != 0
            && !lifted
            && flags & status::IS_ON_CHARGER == 0
            && now >= self.grace_until
        {
            self.note_edge(x, y, heading, origin, now);
        }
    }
    pub fn note_pose(&mut self, x: f64, y: f64, h: f64, origin: u32) {
        self.use_origin(origin);
        if self.poses.back().is_some_and(|(px, py, ph)| {
            (x - px).hypot(y - py) < 10. && angle(h - ph).abs() < 10f64.to_radians()
        }) {
            return;
        }
        if self.poses.len() == 600 {
            self.poses.pop_front();
        }
        self.poses.push_back((x, y, h));
    }
    pub fn note_edge(&mut self, x: f64, y: f64, h: f64, origin: u32, now: f64) {
        self.use_origin(origin);
        let (ex, ey) = (x + SENSOR_MM * h.cos(), y + SENSOR_MM * h.sin());
        if let Some(edge) = self
            .edges
            .iter_mut()
            .find(|e| (ex - e.x).hypot(ey - e.y) < 15.)
        {
            edge.seen = now;
            return;
        }
        if self.edges.len() == 24 {
            self.edges.pop_front();
        }
        self.edges.push_back(Edge {
            x: ex,
            y: ey,
            heading: h,
            seen: now,
        });
    }
    pub fn edge_distance(&self, x: f64, y: f64, origin: u32, now: f64) -> f64 {
        if self.origin != Some(origin) {
            return f64::INFINITY;
        }
        self.edges
            .iter()
            .filter(|e| now - e.seen <= 1800.)
            .map(|e| {
                let (ux, uy) = (-e.heading.sin(), e.heading.cos());
                let t = ((x - e.x) * ux + (y - e.y) * uy).clamp(-80., 80.);
                (x - e.x - t * ux).hypot(y - e.y - t * uy)
            })
            .fold(f64::INFINITY, f64::min)
    }
    pub fn can_turn(&self, x: f64, y: f64, origin: u32, now: f64) -> bool {
        self.edge_distance(x, y, origin, now) >= REAR_MM.hypot(HALF_WIDTH_MM) + TURN_MARGIN_MM
    }
    pub fn on_floor(&self, px: f64, py: f64, lateral: f64) -> bool {
        self.poses.iter().any(|(x, y, h)| {
            let (s, c) = h.sin_cos();
            let (dx, dy) = (px - x, py - y);
            let along = dx * c + dy * s;
            let across = -dx * s + dy * c;
            (-REAR_MM - 5. ..=FRONT_MM + 5.).contains(&along)
                && across.abs() <= HALF_WIDTH_MM + lateral
        })
    }
    pub fn backup_room(
        &self,
        x: f64,
        y: f64,
        h: f64,
        origin: u32,
        limit: f64,
        step: f64,
        lateral: f64,
    ) -> f64 {
        if self.origin != Some(origin) || self.poses.is_empty() || step <= 0. || !limit.is_finite()
        {
            return 0.;
        }
        let (s, c) = h.sin_cos();
        let mut room = 0.;
        let mut d = step;
        while d <= limit + 1e-6 {
            let back = REAR_MM + d;
            if ![-HALF_WIDTH_MM, 0., HALF_WIDTH_MM].iter().all(|across| {
                self.on_floor(
                    x - back * c - across * s,
                    y - back * s + across * c,
                    lateral,
                )
            }) {
                break;
            }
            room = d;
            d += step;
        }
        room
    }
    pub fn clear_ahead(
        &self,
        x: f64,
        y: f64,
        h: f64,
        origin: u32,
        now: f64,
        limit: f64,
        step: f64,
    ) -> f64 {
        if step <= 0. || !limit.is_finite() {
            return 0.;
        }
        let mut d = 0.;
        while d < limit {
            let nd = d + step;
            let (fx, fy) = (x + (nd + FRONT_MM) * h.cos(), y + (nd + FRONT_MM) * h.sin());
            if self.edge_distance(fx, fy, origin, now) < TURN_MARGIN_MM + 10. {
                break;
            }
            d = nd;
        }
        d
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum RetreatCommand {
    Stop,
    Wheels(f64, f64),
    React,
    Done(&'static str),
}
#[derive(Debug, Clone)]
pub struct CliffRetreat {
    start: (f64, f64),
    started: f64,
    goal: f64,
    pub phase: &'static str,
    target: f64,
    sign: f64,
}
impl CliffRetreat {
    pub fn new(x: f64, y: f64, h: f64, now: f64, room: f64) -> Self {
        Self {
            start: (x, y),
            started: now,
            goal: room.clamp(15., 60.),
            phase: "backup",
            target: h,
            sign: 1.,
        }
    }
    pub fn first(&self) -> Vec<RetreatCommand> {
        vec![RetreatCommand::Stop, RetreatCommand::Wheels(-40., -40.)]
    }
    pub fn step(
        &mut self,
        x: f64,
        y: f64,
        h: f64,
        cliff: bool,
        now: f64,
        can_turn: bool,
        rng: &mut impl Rng,
    ) -> Vec<RetreatCommand> {
        use RetreatCommand::*;
        if self.phase == "done" {
            return vec![];
        }
        if self.phase == "backup" {
            if (x - self.start.0).hypot(y - self.start.1) < self.goal && now - self.started < 4. {
                return vec![Wheels(-40., -40.)];
            }
            if cliff {
                self.phase = "done";
                return vec![Stop, Done("stuck")];
            }
            if !can_turn {
                self.phase = "done";
                return vec![Stop, React, Done("backed")];
            }
            self.sign = if rng.gen_bool(0.5) { 1. } else { -1. };
            self.target = angle(h + self.sign * rng.gen_range(110f64..=160f64).to_radians());
            self.phase = "turn";
            self.started = now;
            return vec![Stop, React, Wheels(-25. * self.sign, 25. * self.sign)];
        }
        let error = angle(self.target - h) * self.sign;
        if cliff || error <= 4f64.to_radians() || now - self.started > 6. {
            self.phase = "done";
            return vec![Stop, Done(if cliff { "stuck" } else { "safe" })];
        }
        vec![Wheels(-25. * self.sign, 25. * self.sign)]
    }
}
