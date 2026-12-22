//! Native rasterization of Cozmo's 43 procedural face parameters.
use crate::{Error, Result, image::PIXELS};
use rand::RngExt;
#[derive(Debug, Clone)]
pub struct ProceduralFace {
    pub params: [f64; 43],
}
impl Default for ProceduralFace {
    fn default() -> Self {
        let mut p = [0.; 43];
        p[2] = 1.;
        p[3] = 1.;
        for offset in [5, 24] {
            p[offset + 2] = 1.;
            p[offset + 3] = 1.;
            for c in &mut p[offset + 5..offset + 13] {
                *c = 0.5;
            }
        }
        Self { params: p }
    }
}
impl ProceduralFace {
    pub fn new(params: [f64; 43]) -> Result<Self> {
        if params.iter().any(|v| !v.is_finite()) {
            return Err(Error::Invalid("face parameters"));
        }
        Ok(Self { params })
    }
    pub fn interpolate(&self, to: &Self, steps: usize) -> Result<Vec<Self>> {
        if steps < 2 {
            return Err(Error::Invalid("face interpolation steps"));
        }
        Ok((0..steps)
            .map(|i| {
                let t = i as f64 / (steps - 1) as f64;
                Self {
                    params: std::array::from_fn(|j| {
                        self.params[j] + t * (to.params[j] - self.params[j])
                    }),
                }
            })
            .collect())
    }
    fn transform(
        x: f64,
        y: f64,
        cx: f64,
        cy: f64,
        sx: f64,
        sy: f64,
        angle: f64,
    ) -> Option<(f64, f64)> {
        if sx <= 0. || sy <= 0. {
            return None;
        }
        let (s, c) = angle.to_radians().sin_cos();
        let (x, y) = ((x - cx) / sx, (y - cy) / sy);
        Some((x * c - y * s, x * s + y * c)).filter(|(x, y)| x.is_finite() && y.is_finite())
    }
    fn eye(&self, x: f64, y: f64, offset: usize, side: f64) -> bool {
        let p = &self.params;
        let Some((x, y)) = Self::transform(
            x,
            y,
            side + p[offset] * 0.55,
            p[offset + 1] * 0.25,
            p[offset + 2],
            p[offset + 3],
            p[offset + 4],
        ) else {
            return false;
        };
        if x.abs() > 14. || y.abs() > 20. {
            return false;
        }
        let corner = match (x >= 0., y >= 0.) {
            (true, true) => 5,
            (false, true) => 7,
            (true, false) => 9,
            (false, false) => 11,
        };
        let rx = (12.8 * p[offset + corner]).max(0.);
        let ry = (12.8 * p[offset + corner + 1]).max(0.);
        if rx > 0. && ry > 0. && x.abs() > 14. - rx && y.abs() > 20. - ry {
            let dx = (x.abs() - (14. - rx)) / rx;
            let dy = (y.abs() - (20. - ry)) / ry;
            if dx * dx + dy * dy > 1. {
                return false;
            }
        }
        for (bottom, lid) in [(false, 13usize), (true, 16usize)] {
            let angle = p[offset + lid + 1].to_radians();
            let (s, c) = angle.sin_cos();
            let yy = if bottom { -y } else { y };
            let boundary = -21. + 40. * p[offset + lid];
            let bend = (40. * (1. - p[offset + lid]) * p[offset + lid + 2]).max(0.);
            let xx = x * c - yy * s;
            let yrot = x * s + yy * c;
            let curve = if xx.abs() <= 16.8 {
                bend * (1. - (xx / 16.8).powi(2)).sqrt()
            } else {
                0.
            };
            // A comparison that cannot be made (NaN) leaves the pixel dark.
            if yrot.partial_cmp(&(boundary + curve)) != Some(std::cmp::Ordering::Greater) {
                return false;
            }
        }
        true
    }
    /// Render the face. The screen stays dark if a parameter is not finite.
    pub fn render(&self) -> [u8; 128 * 64] {
        let mut out = [0; 128 * 64];
        if self.params.iter().any(|v| !v.is_finite()) {
            return out;
        }
        for y in 0..64 {
            for x in 0..128 {
                let p = &self.params;
                if let Some((fx, fy)) = Self::transform(
                    x as f64 - 64.,
                    y as f64 - 32.,
                    p[0] * 0.55,
                    p[1] * 0.25,
                    p[2],
                    p[3],
                    p[4],
                ) {
                    out[y * 128 + x] =
                        u8::from(self.eye(fx, fy, 5, -25.) || self.eye(fx, fy, 24, 25.));
                }
            }
        }
        out
    }
    pub fn screen(&self) -> [u8; PIXELS] {
        let image = self.render();
        std::array::from_fn(|i| image[(i / 128) * 256 + i % 128])
    }
    pub fn expression(name: &str) -> Result<Self> {
        let all: serde_json::Value =
            serde_json::from_str(include_str!("../protocol/expressions.json"))?;
        let arr = all[name]
            .as_array()
            .ok_or(Error::Invalid("expression name"))?;
        let mut params = [0.; 43];
        for (i, n) in arr.iter().enumerate().take(43) {
            params[i] = n.as_f64().ok_or(Error::Invalid("expression parameter"))?;
        }
        Self::new(params)
    }
}
#[derive(Default)]
pub struct FaceGenerator {
    pub current: ProceduralFace,
    frames: std::collections::VecDeque<Option<ProceduralFace>>,
}
impl FaceGenerator {
    pub fn next_frame(&mut self, rng: &mut impl RngExt) -> Option<[u8; PIXELS]> {
        if self.frames.is_empty() {
            let mut target = ProceduralFace::default();
            target.params[0] = rng.random_range(-10. ..=10.);
            target.params[1] = rng.random_range(-50. ..=50.);
            target.params[5] += 12.;
            target.params[24] -= 12.;
            let scale1 = 1. + self.current.params[0].abs() * 0.25 / 10.;
            let scale2 = 1. - self.current.params[0].abs() * 0.25 / 50.;
            let side = if target.params[0] < 0. { 5 } else { 24 };
            let other = if side == 5 { 24 } else { 5 };
            target.params[side + 2] = scale1;
            target.params[side + 3] = scale1 - 0.2;
            target.params[other + 2] = scale2;
            target.params[other + 3] = scale2 - 0.2;
            self.frames.extend(
                self.current
                    .interpolate(&target, 6)
                    .unwrap()
                    .into_iter()
                    .map(Some),
            );
            self.current = target;
            self.frames
                .extend((0..rng.random_range(0..=60)).map(|_| None));
            if rng.random_range(0..=4) == 0 {
                let mut blink = self.current.clone();
                blink.params[3] = 0.01;
                for i in [5, 24] {
                    blink.params[i + 2] = 15.;
                    blink.params[i + 3] = 0.01;
                }
                self.frames.extend(
                    self.current
                        .interpolate(&blink, 5)
                        .unwrap()
                        .into_iter()
                        .map(Some),
                );
                self.frames.extend(
                    blink
                        .interpolate(&self.current, 5)
                        .unwrap()
                        .into_iter()
                        .map(Some),
                );
            }
        }
        self.frames.pop_front().flatten().map(|f| f.screen())
    }
}
