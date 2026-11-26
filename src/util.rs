//! Units, vectors, quaternions, transforms and monotonic frame timing.
use std::{
    ops::{Add, Div, Mul, Sub},
    time::{Duration, Instant},
};
macro_rules! unit {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd)]
        pub struct $name(pub f64);
        impl Add for $name {
            type Output = Self;
            fn add(self, rhs: Self) -> Self {
                Self(self.0 + rhs.0)
            }
        }
        impl Sub for $name {
            type Output = Self;
            fn sub(self, rhs: Self) -> Self {
                Self(self.0 - rhs.0)
            }
        }
        impl Mul<f64> for $name {
            type Output = Self;
            fn mul(self, n: f64) -> Self {
                Self(self.0 * n)
            }
        }
        impl Div<f64> for $name {
            type Output = Self;
            fn div(self, n: f64) -> Self {
                Self(self.0 / n)
            }
        }
    };
}
unit!(Angle);
unit!(Distance);
unit!(Speed);
impl Angle {
    pub fn radians(n: f64) -> Self {
        Self(n)
    }
    pub fn degrees(n: f64) -> Self {
        Self(n.to_radians())
    }
    pub fn as_degrees(self) -> f64 {
        self.0.to_degrees()
    }
    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }
}
impl Distance {
    pub fn mm(n: f64) -> Self {
        Self(n)
    }
    pub fn inches(n: f64) -> Self {
        Self(n * 25.4)
    }
    pub fn as_inches(self) -> f64 {
        self.0 / 25.4
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vector2 {
    pub x: f64,
    pub y: f64,
}
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vector3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}
macro_rules! vector{($name:ident,$($f:ident),+)=>{impl Add for $name{type Output=Self;fn add(self,b:Self)->Self{Self{$($f:self.$f+b.$f),+}}}impl Sub for $name{type Output=Self;fn sub(self,b:Self)->Self{Self{$($f:self.$f-b.$f),+}}}impl Mul<f64> for $name{type Output=Self;fn mul(self,n:f64)->Self{Self{$($f:self.$f*n),+}}}impl Div<f64> for $name{type Output=Self;fn div(self,n:f64)->Self{Self{$($f:self.$f/n),+}}}};}
vector!(Vector2, x, y);
vector!(Vector3, x, y, z);
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix44(pub [[f64; 4]; 4]);
impl Default for Matrix44 {
    fn default() -> Self {
        Self(std::array::from_fn(|r| {
            std::array::from_fn(|c| f64::from(r == c))
        }))
    }
}
impl Matrix44 {
    pub fn transform(self, p: Vector3) -> Vector3 {
        let v = [p.x, p.y, p.z, 1.];
        let row = |i: usize| self.0[i].iter().zip(v).map(|(a, b)| a * b).sum::<f64>();
        Vector3 {
            x: row(0),
            y: row(1),
            z: row(2),
        }
    }
    pub fn row_order(self) -> [f64; 16] {
        std::array::from_fn(|i| self.0[i / 4][i % 4])
    }
    pub fn column_order(self) -> [f64; 16] {
        std::array::from_fn(|i| self.0[i % 4][i / 4])
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quaternion {
    pub q0: f64,
    pub q1: f64,
    pub q2: f64,
    pub q3: f64,
}
impl Default for Quaternion {
    fn default() -> Self {
        Self {
            q0: 1.,
            q1: 0.,
            q2: 0.,
            q3: 0.,
        }
    }
}
impl Quaternion {
    pub fn from_angle_z(angle: Angle) -> Self {
        Self {
            q0: (angle.0 / 2.).cos(),
            q3: (angle.0 / 2.).sin(),
            ..Default::default()
        }
    }
    pub fn euler_angles(self) -> [f64; 3] {
        let (w, x, y, z) = (self.q0, self.q1, self.q2, self.q3);
        [
            (2. * (w * x + y * z)).atan2(1. - 2. * (x * x + y * y)),
            (2. * (w * y - z * x)).clamp(-1., 1.).asin(),
            (2. * (w * z + x * y)).atan2(1. - 2. * (y * y + z * z)),
        ]
    }
    pub fn angle_z(self) -> Angle {
        Angle(self.euler_angles()[2])
    }
    pub fn to_matrix(self, position: Vector3) -> Matrix44 {
        let (w, x, y, z) = (self.q0, self.q1, self.q2, self.q3);
        Matrix44([
            [
                1. - 2. * (y * y + z * z),
                2. * (x * y - z * w),
                2. * (x * z + y * w),
                position.x,
            ],
            [
                2. * (x * y + z * w),
                1. - 2. * (x * x + z * z),
                2. * (y * z - x * w),
                position.y,
            ],
            [
                2. * (x * z - y * w),
                2. * (y * z + x * w),
                1. - 2. * (x * x + y * y),
                position.z,
            ],
            [0., 0., 0., 1.],
        ])
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub position: Vector3,
    pub rotation: Quaternion,
    pub origin_id: i32,
}
impl Pose {
    pub fn new(x: f64, y: f64, z: f64, angle: Angle, origin_id: i32) -> Self {
        Self {
            position: Vector3 { x, y, z },
            rotation: Quaternion::from_angle_z(angle),
            origin_id,
        }
    }
    pub fn is_valid(self) -> bool {
        self.origin_id >= 0
    }
    pub fn invalidate(&mut self) {
        self.origin_id = -1;
    }
    pub fn is_comparable(self, other: Self) -> bool {
        self.is_valid() && other.is_valid() && self.origin_id == other.origin_id
    }
    pub fn define_pose_relative_this(self, local: Self) -> Self {
        let position = self
            .rotation
            .to_matrix(self.position)
            .transform(local.position);
        Self {
            position,
            rotation: Quaternion::from_angle_z(self.rotation.angle_z() + local.rotation.angle_z()),
            origin_id: self.origin_id,
        }
    }
    pub fn to_matrix(self) -> Matrix44 {
        self.rotation.to_matrix(self.position)
    }
}
pub struct FpsTimer {
    period: Duration,
    next: Instant,
}
impl FpsTimer {
    pub fn new(fps: u32) -> crate::Result<Self> {
        if fps == 0 {
            return Err(crate::Error::Invalid("frame rate"));
        }
        let period = Duration::from_secs_f64(1. / fps as f64);
        Ok(Self {
            period,
            next: Instant::now() + period,
        })
    }
    pub fn sleep(&mut self) {
        let now = Instant::now();
        if self.next > now {
            std::thread::sleep(self.next - now);
        }
        self.next += self.period;
        if self.next < Instant::now() {
            self.next = Instant::now() + self.period;
        }
    }
}
pub fn hex_dump(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}
pub fn hex_load(text: &str) -> crate::Result<Vec<u8>> {
    let clean: String = text
        .chars()
        .filter(|c| *c != ':' && !c.is_whitespace())
        .collect();
    if clean.len() % 2 != 0 || !clean.is_ascii() {
        return Err(crate::Error::Invalid("hexadecimal string"));
    }
    clean
        .as_bytes()
        .chunks_exact(2)
        .map(|b| {
            u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16)
                .map_err(|_| crate::Error::Invalid("hexadecimal byte"))
        })
        .collect()
}
