//! Interpret head-mounted IMU readings and estimate off-charger battery charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Orientation {
    #[default]
    Upright,
    OnBack,
    OnFace,
    OnLeftSide,
    OnRightSide,
    UpsideDown,
}

pub fn body_gravity(accel: [f64; 3], head_angle_rad: f64) -> [f64; 3] {
    let [x, y, z] = accel;
    let (s, c) = head_angle_rad.sin_cos();
    [x * c - z * s, y, x * s + z * c]
}
pub fn detect_orientation(
    accel: [f64; 3],
    head: f64,
    pitch: Option<f64>,
    previous: Orientation,
) -> Orientation {
    let [x, y, z] = body_gravity(accel, head);
    let g = (x * x + y * y + z * z).sqrt().max(1.0);
    // Upside down first: the pitch of an inverted robot is large too.
    if z / g < -0.7 {
        return Orientation::UpsideDown;
    }
    if pitch.is_some_and(|p| p > 1.0) {
        return Orientation::OnBack;
    }
    if pitch.is_some_and(|p| p < -1.0) {
        return Orientation::OnFace;
    }
    let limit = if previous == Orientation::Upright {
        0.55
    } else {
        0.8
    };
    if z / g > limit {
        Orientation::Upright
    } else if y.abs() / g > 0.7 {
        if y > 0.0 {
            Orientation::OnLeftSide
        } else {
            Orientation::OnRightSide
        }
    } else if x.abs() / g > 0.7 {
        // With the nose down, the forward axis measures minus gravity.
        if x < 0.0 {
            Orientation::OnFace
        } else {
            Orientation::OnBack
        }
    } else {
        previous
    }
}
pub fn estimate_battery_percent(voltage: f64) -> Option<u8> {
    const CURVE: [(f64, f64); 14] = [
        (3.45, 0.),
        (3.55, 5.),
        (3.60, 10.),
        (3.65, 18.),
        (3.70, 28.),
        (3.75, 40.),
        (3.80, 52.),
        (3.85, 63.),
        (3.90, 72.),
        (3.95, 80.),
        (4.00, 87.),
        (4.05, 93.),
        (4.10, 98.),
        (4.15, 100.),
    ];
    if !voltage.is_finite() || voltage <= 0.0 || voltage >= 10.0 {
        return None;
    }
    if voltage <= CURVE[0].0 {
        return Some(0);
    }
    for points in CURVE.windows(2) {
        let [(v0, p0), (v1, p1)] = [points[0], points[1]];
        if voltage <= v1 {
            return Some((p0 + (p1 - p0) * (voltage - v0) / (v1 - v0)).round_ties_even() as u8);
        }
    }
    Some(100)
}

#[derive(Debug, Default)]
pub struct TapDetector {
    baseline: Option<f64>,
    still_since: Option<f64>,
    last_tap: Option<f64>,
}
impl TapDetector {
    /// `now` is a monotonic timestamp in seconds. Feed only finite IMU values.
    pub fn update(&mut self, now: f64, accel: [f64; 3], gyro: [f64; 3], still: bool) -> bool {
        if !now.is_finite() || accel.iter().chain(gyro.iter()).any(|v| !v.is_finite()) {
            return false;
        }
        let magnitude = accel.iter().map(|a| a * a).sum::<f64>().sqrt();
        if !still {
            self.still_since = None;
            return false;
        }
        let Some(since) = self.still_since else {
            self.still_since = Some(now);
            self.baseline.get_or_insert(magnitude);
            return false;
        };
        let spin = gyro.iter().map(|g| g * g).sum::<f64>().sqrt();
        let baseline = self.baseline.get_or_insert(magnitude);
        let jolt = (magnitude - *baseline).abs();
        if now - since >= 0.6
            && (spin > 0.04 || jolt > 300.0)
            && self.last_tap.is_none_or(|at| now - at >= 1.0)
        {
            self.last_tap = Some(now);
            return true;
        }
        if spin <= 0.04 && jolt <= 300.0 {
            *baseline = 0.98 * *baseline + 0.02 * magnitude;
        }
        false
    }
}
