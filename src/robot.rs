//! Robot geometry, physical limits and status bits, in millimetres and radians.
use crate::{Error, Result};
pub const MIN_HEAD_ANGLE: f32 = -25.0 * std::f32::consts::PI / 180.0;
pub const MAX_HEAD_ANGLE: f32 = 44.5 * std::f32::consts::PI / 180.0;
pub const MIN_LIFT_HEIGHT: f32 = 32.0;
pub const MAX_LIFT_HEIGHT: f32 = 92.0;
pub const LIFT_ARM_LENGTH: f32 = 66.0;
pub const LIFT_PIVOT_HEIGHT: f32 = 45.0;
pub const MAX_WHEEL_SPEED: f32 = 200.0;
pub const TRACK_WIDTH: f32 = 45.0;
pub const FRAME_RATE: u32 = 30;

pub mod status {
    pub const IS_MOVING: u32 = 0x1;
    pub const IS_CARRYING_BLOCK: u32 = 0x2;
    pub const IS_PICKING_OR_PLACING: u32 = 0x4;
    pub const IS_PICKED_UP: u32 = 0x8;
    pub const IS_BODY_ACC_MODE: u32 = 0x10;
    pub const IS_FALLING: u32 = 0x20;
    pub const IS_ANIMATING: u32 = 0x40;
    pub const IS_PATHING: u32 = 0x80;
    pub const LIFT_IN_POS: u32 = 0x100;
    pub const HEAD_IN_POS: u32 = 0x200;
    pub const IS_ANIM_BUFFER_FULL: u32 = 0x400;
    pub const IS_ANIMATING_IDLE: u32 = 0x800;
    pub const IS_ON_CHARGER: u32 = 0x1000;
    pub const IS_CHARGING: u32 = 0x2000;
    pub const CLIFF_DETECTED: u32 = 0x4000;
    pub const ARE_WHEELS_MOVING: u32 = 0x8000;
    pub const IS_CHARGER_OOS: u32 = 0x10000;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiftPosition {
    height_mm: f32,
}
impl LiftPosition {
    pub fn from_height(height_mm: f32) -> Result<Self> {
        if !(MIN_LIFT_HEIGHT..=MAX_LIFT_HEIGHT).contains(&height_mm) {
            return Err(Error::Invalid("lift height"));
        }
        Ok(Self { height_mm })
    }
    pub fn from_ratio(ratio: f32) -> Result<Self> {
        if !(0.0..=1.0).contains(&ratio) {
            return Err(Error::Invalid("lift ratio"));
        }
        Self::from_height(MIN_LIFT_HEIGHT + ratio * (MAX_LIFT_HEIGHT - MIN_LIFT_HEIGHT))
    }
    pub fn height_mm(self) -> f32 {
        self.height_mm
    }
    pub fn ratio(self) -> f32 {
        (self.height_mm - MIN_LIFT_HEIGHT) / (MAX_LIFT_HEIGHT - MIN_LIFT_HEIGHT)
    }
    pub fn angle_rad(self) -> f32 {
        ((self.height_mm - LIFT_PIVOT_HEIGHT) / LIFT_ARM_LENGTH).asin()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub angle_rad: f32,
    pub origin_id: u32,
}
impl Pose {
    /// Apply a translation and heading in this pose's local coordinate frame.
    pub fn relative(self, local: Self) -> Self {
        let (sin, cos) = self.angle_rad.sin_cos();
        Self {
            x: self.x + local.x * cos - local.y * sin,
            y: self.y + local.x * sin + local.y * cos,
            z: self.z + local.z,
            angle_rad: self.angle_rad + local.angle_rad,
            origin_id: self.origin_id,
        }
    }
}
