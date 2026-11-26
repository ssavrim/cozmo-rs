//! RGB/IR encoding and firmware-compatible light timing.
use crate::protocol::LightState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub alpha: u8,
}
impl Color {
    pub const OFF: Self = Self::rgba(0, 0, 0, 0);
    pub const RED: Self = Self::rgb(255, 0, 0);
    pub const GREEN: Self = Self::rgb(0, 255, 0);
    pub const BLUE: Self = Self::rgb(0, 0, 255);
    pub const WHITE: Self = Self::rgb(255, 255, 255);
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }
    pub const fn rgba(r: u8, g: u8, b: u8, alpha: u8) -> Self {
        Self { r, g, b, alpha }
    }
    pub fn white_balance(self) -> Self {
        if self.r == 0 {
            return self;
        }
        let scale = |v: u8| (((v as f32 * 0.003_921_569) * 0.6) * 255.0) as u8;
        Self {
            g: scale(self.g),
            b: scale(self.b),
            ..self
        }
    }
    pub fn encode(self, balance: bool) -> u16 {
        let c = if balance { self.white_balance() } else { self };
        ((c.r as u16 >> 3) << 10)
            | ((c.g as u16 >> 3) << 5)
            | (c.b as u16 >> 3)
            | if c.alpha != 0 { 0x8000 } else { 0 }
    }
    pub fn decode(value: u16) -> Self {
        Self::rgb(
            (((value >> 10) & 31) * 255 / 31) as u8,
            (((value >> 5) & 31) * 255 / 31) as u8,
            ((value & 31) * 255 / 31) as u8,
        )
    }
    pub fn solid(self, balance: bool) -> LightState {
        let color = self.encode(balance);
        LightState {
            on_color: color,
            off_color: color,
            ..Default::default()
        }
    }
}
pub fn ms_to_frames(ms: i32) -> u8 {
    if ms == -1 {
        255
    } else {
        ((ms as u32).wrapping_add(29) / 30) as u8
    }
}
pub fn offset_to_frames(ms: i32) -> i16 {
    if ms == -1 {
        255
    } else {
        ((ms as i64 + 29) / 30) as i16
    }
}
pub fn is_white_shade(color: u16) -> bool {
    let channels = [(color >> 10) & 31, (color >> 5) & 31, color & 31];
    let max = *channels.iter().max().unwrap();
    let min = *channels.iter().min().unwrap();
    max > 0 && max - min <= 2
}
/// Side backpack LEDs are red only; suppress white/grey as in PyCozmo.
pub fn side_light(light: &LightState) -> LightState {
    if is_white_shade(light.on_color) || is_white_shade(light.off_color) {
        Color::OFF.solid(false)
    } else {
        light.clone()
    }
}
/// Construct a cube LED state, including solid-color period normalization.
pub fn make_light_state(
    mut on: Color,
    mut off: Color,
    mut on_ms: i32,
    mut off_ms: i32,
    transition_on: i32,
    transition_off: i32,
    offset: i32,
) -> LightState {
    if on_ms == 0 {
        if off_ms == 0 {
            on = Color::OFF;
            off = Color::OFF;
            off_ms = i32::MAX;
        } else {
            on = off;
        }
        on_ms = i32::MAX;
    } else if off_ms == 0 {
        off = on;
        off_ms = i32::MAX;
    }
    LightState {
        on_color: on.encode(true),
        off_color: off.encode(true),
        on_frames: ms_to_frames(on_ms),
        off_frames: ms_to_frames(off_ms),
        transition_on_frames: ms_to_frames(transition_on),
        transition_off_frames: ms_to_frames(transition_off),
        offset: offset_to_frames(offset),
    }
}
