#![allow(clippy::too_many_arguments)] // Pose coordinates and an explicit time are separate arguments.
//! Known table edges, travelled floor and bounded cliff retreat. Distances in mm.
use crate::robot::status;
use rand::RngExt;
use std::collections::VecDeque;
pub const FRONT_MM: f64 = 22.1;
pub const REAR_MM: f64 = 55.9;
pub const HALF_WIDTH_MM: f64 = 27.1;
pub const SENSOR_MM: f64 = 20.;
pub const TURN_MARGIN_MM: f64 = 15.;
pub fn angle(v: f64) -> f64 {
    v.sin().atan2(v.cos())
}
/// Smallest sampling step, in mm, for the room and clearance walks: a tinier step would make
/// them run for an unbounded number of iterations.
const MIN_STEP_MM: f64 = 0.1;
/// Most samples a room or clearance walk may take, whatever the limit and step.
const MAX_SAMPLES: usize = 10_000;
fn finite(values: &[f64]) -> bool {
    values.iter().all(|v| v.is_finite())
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
        if !finite(&[x, y, heading, now]) {
            return;
        }
        let lifted = flags & (status::IS_PICKED_UP | status::IS_FALLING) != 0;
        if lifted {
            if now >= self.grace_until {
                self.edges
                    .retain(|e| e.seen.is_finite() && e.seen < now - 2.5);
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
        if !finite(&[x, y, h]) {
            return;
        }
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
        if !finite(&[x, y, h, now]) {
            return;
        }
        self.use_origin(origin);
        let (ex, ey) = (x + SENSOR_MM * h.cos(), y + SENSOR_MM * h.sin());
        if !finite(&[ex, ey]) {
            return;
        }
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
    /// Distance to the nearest known edge. An unknown answer is 0, never "clear": non-finite
    /// inputs, and edges recorded in another pose origin, say nothing about this pose.
    /// `INFINITY` only means that no edge is known in this origin.
    pub fn edge_distance(&self, x: f64, y: f64, origin: u32, now: f64) -> f64 {
        if !finite(&[x, y, now]) {
            return 0.;
        }
        match self.origin {
            None => return f64::INFINITY,
            Some(known) if known != origin => return 0.,
            _ => {}
        }
        self.edges
            .iter()
            .filter(|e| finite(&[e.x, e.y, e.heading, e.seen]) && now - e.seen <= 1800.)
            .map(|e| {
                let (ux, uy) = (-e.heading.sin(), e.heading.cos());
                let t = ((x - e.x) * ux + (y - e.y) * uy).clamp(-80., 80.);
                (x - e.x - t * ux).hypot(y - e.y - t * uy)
            })
            .filter(|d| d.is_finite())
            .fold(f64::INFINITY, f64::min)
    }
    pub fn can_turn(&self, x: f64, y: f64, origin: u32, now: f64) -> bool {
        self.edge_distance(x, y, origin, now) >= REAR_MM.hypot(HALF_WIDTH_MM) + TURN_MARGIN_MM
    }
    pub fn on_floor(&self, px: f64, py: f64, lateral: f64) -> bool {
        if !finite(&[px, py, lateral]) || lateral < 0. {
            return false;
        }
        self.poses.iter().any(|(x, y, h)| {
            if !finite(&[*x, *y, *h]) {
                return false;
            }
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
        if self.origin != Some(origin)
            || self.poses.is_empty()
            || !finite(&[x, y, h, limit, step, lateral])
            || step < MIN_STEP_MM
            || limit < 0.
            || lateral < 0.
        {
            return 0.;
        }
        let (s, c) = h.sin_cos();
        let mut room = 0.;
        let mut d = step;
        for _ in 0..MAX_SAMPLES {
            if d > limit + 1e-6 {
                break;
            }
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
            if !d.is_finite() {
                break;
            }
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
        if !finite(&[x, y, h, now, limit, step]) || step < MIN_STEP_MM || limit < 0. {
            return 0.;
        }
        let mut d = 0.;
        for _ in 0..MAX_SAMPLES {
            if d >= limit {
                break;
            }
            let nd = d + step;
            let (fx, fy) = (x + (nd + FRONT_MM) * h.cos(), y + (nd + FRONT_MM) * h.sin());
            if !finite(&[fx, fy]) || self.edge_distance(fx, fy, origin, now) < TURN_MARGIN_MM + 10.
            {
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
        let valid = finite(&[x, y, h, now, room]);
        Self {
            start: (x, y),
            started: now,
            goal: if valid { room.clamp(15., 60.) } else { 0. },
            phase: if valid { "backup" } else { "invalid" },
            target: h,
            sign: 1.,
        }
    }
    pub fn first(&self) -> Vec<RetreatCommand> {
        if self.phase == "invalid" {
            return vec![RetreatCommand::Stop, RetreatCommand::Done("invalid")];
        }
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
        rng: &mut impl RngExt,
    ) -> Vec<RetreatCommand> {
        use RetreatCommand::*;
        if self.phase == "done" {
            return vec![];
        }
        // Non-finite pose or time, a clock running backwards, or an unknown phase: the only
        // safe command left is to stop.
        if !finite(&[
            x,
            y,
            h,
            now,
            self.start.0,
            self.start.1,
            self.started,
            self.goal,
        ]) || now < self.started
            || !matches!(self.phase, "backup" | "turn")
        {
            self.phase = "done";
            return vec![Stop, Done("invalid")];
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
            self.sign = if rng.random_bool(0.5) { 1. } else { -1. };
            self.target = angle(h + self.sign * rng.random_range(110f64..=160f64).to_radians());
            self.phase = "turn";
            self.started = now;
            return vec![Stop, React, Wheels(-25. * self.sign, 25. * self.sign)];
        }
        if !finite(&[self.target, self.sign]) || self.sign == 0. {
            self.phase = "done";
            return vec![Stop, Done("invalid")];
        }
        let error = angle(self.target - h) * self.sign;
        if cliff || error <= 4f64.to_radians() || now - self.started > 6. {
            self.phase = "done";
            return vec![Stop, Done(if cliff { "stuck" } else { "safe" })];
        }
        vec![Wheels(-25. * self.sign, 25. * self.sign)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};

    fn table_with_edge() -> TableMemory {
        let mut table = TableMemory::default();
        table.note_edge(100., 0., 0., 1, 10.);
        table
    }

    #[test]
    fn non_finite_pose_or_time_is_never_clear() {
        let table = table_with_edge();
        for (x, y, now) in [
            (f64::NAN, 0., 10.),
            (0., f64::NAN, 10.),
            (0., 0., f64::NAN),
            (f64::INFINITY, 0., 10.),
            (0., 0., f64::INFINITY),
        ] {
            assert_eq!(table.edge_distance(x, y, 1, now), 0.);
            assert!(!table.can_turn(x, y, 1, now));
        }
        // Edges from another pose origin say nothing about this pose.
        assert_eq!(table.edge_distance(0., 0., 2, 10.), 0.);
        assert!(!table.can_turn(0., 0., 2, 10.));
    }

    #[test]
    fn non_finite_observations_are_not_recorded() {
        let mut table = TableMemory::default();
        table.observe(f64::NAN, 0., 0., 1, status::CLIFF_DETECTED, 10.);
        table.note_pose(0., f64::INFINITY, 0., 1);
        table.note_edge(0., 0., f64::NAN, 1, 10.);
        assert!(table.poses.is_empty());
        assert!(table.edges.is_empty());
        assert_eq!(table.origin, None);
    }

    #[test]
    fn walks_reject_non_finite_and_tiny_steps() {
        let mut table = TableMemory::default();
        for x in (0..=100).step_by(10) {
            table.note_pose(x as f64, 0., 0., 1);
        }
        assert_eq!(table.backup_room(f64::NAN, 0., 0., 1, 100., 5., 5.), 0.);
        assert_eq!(
            table.backup_room(100., 0., 0., 1, f64::INFINITY, 5., 5.),
            0.
        );
        assert_eq!(table.backup_room(100., 0., 0., 1, 100., 1e-9, 5.), 0.);
        assert_eq!(table.clear_ahead(0., 0., f64::NAN, 1, 10., 100., 10.), 0.);
        assert_eq!(table.clear_ahead(0., 0., 0., 1, 10., 100., 0.), 0.);
        assert!(!table.on_floor(f64::NAN, 0., 5.));
    }

    #[test]
    fn retreat_stops_on_non_finite_input() {
        let mut rng = StdRng::seed_from_u64(1);
        let retreat = CliffRetreat::new(f64::NAN, 0., 0., 0., 30.);
        assert_eq!(
            retreat.first(),
            [RetreatCommand::Stop, RetreatCommand::Done("invalid")]
        );
        let mut retreat = CliffRetreat::new(0., 0., 0., 10., 30.);
        assert_eq!(
            retreat.step(f64::NAN, 0., 0., false, 10., true, &mut rng),
            [RetreatCommand::Stop, RetreatCommand::Done("invalid")]
        );
        // A clock running backwards stops the retreat instead of extending it.
        let mut retreat = CliffRetreat::new(0., 0., 0., 10., 30.);
        assert_eq!(
            retreat.step(0., 0., 0., false, 9., true, &mut rng),
            [RetreatCommand::Stop, RetreatCommand::Done("invalid")]
        );
    }
}
