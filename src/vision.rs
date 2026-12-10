//! Haar cascade detection, bounded latest-frame worker and motion observations.
use crate::{Error, Result, audiokinetic::InfoNode, config, face_registry::FaceRegistry};
use image::{GrayImage, RgbImage, imageops::FilterType};
use std::{
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
    time::Instant,
};
const MAX_CASCADE_BYTES: usize = 16 << 20;
const MAX_STAGES: usize = 256;
const MAX_FEATURES: usize = 100_000;
const MAX_CLASSIFIERS: usize = 100_000;
const MAX_NODES: usize = 64;
/// Windows accepted in one image before the search stops: grouping them takes quadratic time.
const MAX_WINDOWS: usize = 4096;
#[derive(Debug, Clone)]
struct Feature {
    rects: Vec<(usize, usize, usize, usize, f64)>,
}
#[derive(Debug, Clone)]
struct Weak {
    nodes: Vec<(i32, i32, usize, f64)>,
    leaves: Vec<f64>,
}
#[derive(Debug, Clone)]
struct Stage {
    threshold: f64,
    classifiers: Vec<Weak>,
}
#[derive(Debug, Clone)]
pub struct FaceDetector {
    width: u32,
    height: u32,
    features: Vec<Feature>,
    stages: Vec<Stage>,
}
/// A number that stays finite in the single precision used by the detector.
fn parse_number(text: &str) -> Result<f64> {
    text.trim()
        .parse()
        .ok()
        .filter(|n: &f64| (*n as f32).is_finite())
        .ok_or(Error::Invalid("cascade number"))
}
fn numbers(node: &InfoNode) -> Result<Vec<f64>> {
    node.text.split_whitespace().map(parse_number).collect()
}
fn integer(n: f64) -> Result<i32> {
    if n.fract() != 0. || n < f64::from(i32::MIN) || n > f64::from(i32::MAX) {
        return Err(Error::Invalid("cascade integer"));
    }
    Ok(n as i32)
}
struct Integral {
    sum: Vec<f64>,
    square: Vec<f64>,
    stride: usize,
}
impl Integral {
    fn new(image: &GrayImage) -> Self {
        let stride = image.width() as usize + 1;
        let mut sum = vec![0.; stride * (image.height() as usize + 1)];
        let mut square = sum.clone();
        for y in 0..image.height() as usize {
            let (mut row, mut row2) = (0., 0.);
            for x in 0..image.width() as usize {
                let v = image.get_pixel(x as u32, y as u32)[0] as f64;
                row += v;
                row2 += v * v;
                sum[(y + 1) * stride + x + 1] = sum[y * stride + x + 1] + row;
                square[(y + 1) * stride + x + 1] = square[y * stride + x + 1] + row2;
            }
        }
        Self {
            sum,
            square,
            stride,
        }
    }
    fn rect(&self, x: usize, y: usize, w: usize, h: usize, squared: bool) -> f64 {
        let data = if squared { &self.square } else { &self.sum };
        data[y * self.stride + x] + data[(y + h) * self.stride + x + w]
            - data[y * self.stride + x + w]
            - data[(y + h) * self.stride + x]
    }
}
impl FaceDetector {
    /// Load an OpenCV Haar cascade. Its numbers must be finite, and it needs at least one stage and
    /// classifier: an empty cascade would accept every window.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = config::read_capped(path, MAX_CASCADE_BYTES)?;
        let xml = InfoNode::parse(config::utf8(&bytes)?)?;
        let cascade = *xml
            .descendants("cascade")
            .first()
            .ok_or(Error::Invalid("Haar cascade"))?;
        let number = |key| -> Result<u32> {
            cascade
                .child(key)
                .ok_or(Error::Invalid("cascade size"))?
                .text
                .parse()
                .map_err(|_| Error::Invalid("cascade dimension"))
        };
        let width = number("width")?;
        let height = number("height")?;
        if width < 3 || height < 3 || width > 256 || height > 256 {
            return Err(Error::Invalid("cascade window"));
        }
        let mut features = vec![];
        let feature_nodes = &cascade
            .child("features")
            .ok_or(Error::Invalid("cascade features"))?
            .children;
        if feature_nodes.is_empty() || feature_nodes.len() > MAX_FEATURES {
            return Err(Error::Invalid("cascade feature count"));
        }
        for f in feature_nodes {
            if f.child("tilted").is_some_and(|n| n.text != "0") {
                return Err(Error::Invalid("tilted Haar features"));
            }
            let mut rects = vec![];
            let rect_nodes = &f
                .child("rects")
                .ok_or(Error::Invalid("Haar rectangles"))?
                .children;
            // OpenCV features have two or three rectangles.
            if rect_nodes.is_empty() || rect_nodes.len() > 3 {
                return Err(Error::Invalid("Haar rectangle count"));
            }
            for r in rect_nodes {
                let n = numbers(r)?;
                if n.len() != 5
                    || n[..4].iter().any(|v| v.fract() != 0.)
                    || n[0] < 0.
                    || n[1] < 0.
                    || n[2] < 1.
                    || n[3] < 1.
                    || n[0] + n[2] > width as f64
                    || n[1] + n[3] > height as f64
                {
                    return Err(Error::Invalid("Haar feature rectangle"));
                }
                rects.push((
                    n[0] as usize,
                    n[1] as usize,
                    n[2] as usize,
                    n[3] as usize,
                    n[4],
                ));
            }
            features.push(Feature { rects });
        }
        let mut stages = vec![];
        let stage_nodes = &cascade
            .child("stages")
            .ok_or(Error::Invalid("cascade stages"))?
            .children;
        if stage_nodes.is_empty() || stage_nodes.len() > MAX_STAGES {
            return Err(Error::Invalid("cascade stage count"));
        }
        let mut classifier_count = 0;
        for s in stage_nodes {
            let threshold = parse_number(
                &s.child("stageThreshold")
                    .ok_or(Error::Invalid("stage threshold"))?
                    .text,
            )?;
            let mut classifiers = vec![];
            let weak_nodes = &s
                .child("weakClassifiers")
                .ok_or(Error::Invalid("weak classifiers"))?
                .children;
            classifier_count += weak_nodes.len();
            if weak_nodes.is_empty() || classifier_count > MAX_CLASSIFIERS {
                return Err(Error::Invalid("cascade classifier count"));
            }
            for weak in weak_nodes {
                let n = numbers(
                    weak.child("internalNodes")
                        .ok_or(Error::Invalid("internal nodes"))?,
                )?;
                let leaves = numbers(
                    weak.child("leafValues")
                        .ok_or(Error::Invalid("Haar leaves"))?,
                )?;
                if n.is_empty() || n.len() % 4 != 0 || n.len() / 4 > MAX_NODES || leaves.is_empty()
                {
                    return Err(Error::Invalid("Haar node size"));
                }
                let nodes = n
                    .chunks_exact(4)
                    .map(|n| {
                        let feature = usize::try_from(integer(n[2])?)
                            .ok()
                            .filter(|i| *i < features.len())
                            .ok_or(Error::Invalid("Haar feature index"))?;
                        Ok((integer(n[0])?, integer(n[1])?, feature, n[3]))
                    })
                    .collect::<Result<_>>()?;
                classifiers.push(Weak { nodes, leaves });
            }
            stages.push(Stage {
                threshold,
                classifiers,
            });
        }
        Ok(Self {
            width,
            height,
            features,
            stages,
        })
    }
    /// Whether the window at `x`, `y` shows the object; the second value is the stage that rejected it.
    fn evaluate(&self, integral: &Integral, x: usize, y: usize) -> (bool, usize) {
        let (w, h) = (self.width as usize - 2, self.height as usize - 2);
        let area = (w * h) as f64;
        let sum = integral.rect(x + 1, y + 1, w, h, false);
        let squares = integral.rect(x + 1, y + 1, w, h, true);
        let spread = area * squares - sum * sum;
        // A flat window shows nothing.
        if spread <= 0. || area / spread.sqrt() >= 0.1 {
            return (false, usize::MAX);
        }
        let norm = 1. / spread.sqrt();
        for (number, stage) in self.stages.iter().enumerate() {
            let mut total = 0f32;
            for weak in &stage.classifiers {
                let mut index = 0usize;
                let mut leaf = None;
                for _ in 0..weak.nodes.len() + 1 {
                    let Some((left, right, feature, threshold)) = weak.nodes.get(index) else {
                        return (false, number);
                    };
                    let Some(feature) = self.features.get(*feature) else {
                        return (false, number);
                    };
                    let value = feature
                        .rects
                        .iter()
                        .map(|(rx, ry, w, h, weight)| {
                            integral.rect(x + rx, y + ry, *w, *h, false) as f32 * *weight as f32
                        })
                        .sum::<f32>();
                    let child = if f64::from(value * norm as f32) < f64::from(*threshold as f32) {
                        *left
                    } else {
                        *right
                    };
                    if child <= 0 {
                        leaf = weak.leaves.get(child.unsigned_abs() as usize);
                        break;
                    }
                    index = child as usize;
                }
                let Some(leaf) = leaf else {
                    return (false, number);
                };
                total += *leaf as f32;
            }
            if f64::from(total) < f64::from(stage.threshold as f32 - 1e-5) {
                return (false, number);
            }
        }
        (true, self.stages.len())
    }
    /// The faces of an image, with the settings that PyCozmo uses: scales 1.12 apart, 6 overlapping windows at
    /// least, 24 pixels at least.
    pub fn detect(&self, image: &GrayImage) -> Vec<[u32; 4]> {
        self.detect_with(image, 1.12, 5, 24)
    }
    /// Search the image as OpenCV does: scales `scale_factor` apart, faces of `min_size` pixels or more, and
    /// groups of more than `min_neighbors` windows (every window with 0). The search stops after 4096 windows.
    pub fn detect_with(
        &self,
        image: &GrayImage,
        scale_factor: f64,
        min_neighbors: usize,
        min_size: u32,
    ) -> Vec<[u32; 4]> {
        let mut found = vec![];
        let mut factor = 1.;
        if !scale_factor.is_finite() || scale_factor <= 1. {
            return found;
        }
        'scales: loop {
            let (w, h) = (
                (image.width() as f64 / factor).round_ties_even() as u32,
                (image.height() as f64 / factor).round_ties_even() as u32,
            );
            if w < self.width || h < self.height {
                break;
            }
            let window = [
                (self.width as f64 * factor).round_ties_even() as u32,
                (self.height as f64 * factor).round_ties_even() as u32,
            ];
            let step = if factor > 2. { 1 } else { 2 };
            let current = factor;
            factor *= scale_factor;
            if window[0] > image.width() || window[1] > image.height() {
                break;
            }
            if window[0] < min_size || window[1] < min_size {
                continue;
            }
            let integral = Integral::new(&resize_bilinear(image, w, h));
            for y in (0..=h - self.height).step_by(step) {
                let mut x = 0;
                while x <= w - self.width {
                    let (accepted, stage) = self.evaluate(&integral, x as usize, y as usize);
                    if accepted {
                        let left = (x as f64 * current).round_ties_even() as u32;
                        let top = (y as f64 * current).round_ties_even() as u32;
                        // Rounding may take a window past the edge of the image.
                        found.push([
                            left,
                            top,
                            window[0].min(image.width().saturating_sub(left)),
                            window[1].min(image.height().saturating_sub(top)),
                        ]);
                        if found.len() >= MAX_WINDOWS {
                            break 'scales;
                        }
                    } else if stage == 0 {
                        // Nothing at all here: skip the next window too.
                        x += step as u32;
                    }
                    x += step as u32;
                }
            }
        }
        if min_neighbors == 0 {
            found
        } else {
            group_rectangles(&found, min_neighbors, 0.2)
        }
    }
}
/// Bilinear resize without smoothing, with the pixel centers aligned.
fn resize_bilinear(image: &GrayImage, width: u32, height: u32) -> GrayImage {
    let axis = |position: u32, from: u32, to: u32| {
        let source = (f64::from(position) + 0.5) * f64::from(from) / f64::from(to) - 0.5;
        let source = source.clamp(0., f64::from(from - 1));
        let low = source.floor() as u32;
        // Weights in 256ths, as the exact bilinear resize of OpenCV.
        let weight = ((source - f64::from(low)) * 256.).round() / 256.;
        (low, (low + 1).min(from - 1), weight)
    };
    GrayImage::from_fn(width, height, |x, y| {
        let (x0, x1, tx) = axis(x, image.width(), width);
        let (y0, y1, ty) = axis(y, image.height(), height);
        let value = |x, y| f64::from(image.get_pixel(x, y)[0]);
        let top = value(x0, y0) * (1. - tx) + value(x1, y0) * tx;
        let bottom = value(x0, y1) * (1. - tx) + value(x1, y1) * tx;
        image::Luma([(top * (1. - ty) + bottom * ty).round() as u8])
    })
}
/// Merge the windows that cover the same place, keep the groups of more than `threshold` windows, and drop the
/// groups inside a stronger one (the grouping of OpenCV).
fn group_rectangles(rects: &[[u32; 4]], threshold: usize, eps: f64) -> Vec<[u32; 4]> {
    fn root(parents: &mut [usize], mut i: usize) -> usize {
        while parents[i] != i {
            parents[i] = parents[parents[i]];
            i = parents[i];
        }
        i
    }
    let similar = |a: [u32; 4], b: [u32; 4]| {
        let [a, b] = [a, b].map(|r| r.map(f64::from));
        let delta = eps * (a[2].min(b[2]) + a[3].min(b[3])) * 0.5;
        (a[0] - b[0]).abs() <= delta
            && (a[1] - b[1]).abs() <= delta
            && (a[0] + a[2] - b[0] - b[2]).abs() <= delta
            && (a[1] + a[3] - b[1] - b[3]).abs() <= delta
    };
    let mut parents: Vec<usize> = (0..rects.len()).collect();
    for i in 0..rects.len() {
        for j in 0..i {
            if similar(rects[i], rects[j]) {
                let (a, b) = (root(&mut parents, i), root(&mut parents, j));
                parents[a] = b;
            }
        }
    }
    let mut groups: std::collections::BTreeMap<usize, ([u64; 4], usize)> = Default::default();
    for (i, rect) in rects.iter().enumerate() {
        let group = groups.entry(root(&mut parents, i)).or_default();
        for (total, value) in group.0.iter_mut().zip(rect) {
            *total += u64::from(*value);
        }
        group.1 += 1;
    }
    let groups: Vec<([u32; 4], usize)> = groups
        .into_values()
        .map(|(total, n)| {
            (
                total.map(|t| (t as f64 / n as f64).round_ties_even() as u32),
                n,
            )
        })
        .collect();
    groups
        .iter()
        .enumerate()
        .filter(|(_, (_, n))| *n > threshold)
        .filter(|(i, (r, n))| {
            !groups.iter().enumerate().any(|(j, (outer, m))| {
                let [r, o] = [*r, *outer].map(|r| r.map(i64::from));
                let (dx, dy) = (
                    (o[2] as f64 * eps).round_ties_even() as i64,
                    (o[3] as f64 * eps).round_ties_even() as i64,
                );
                j != *i
                    && *m > threshold
                    && r[0] >= o[0] - dx
                    && r[1] >= o[1] - dy
                    && r[0] + r[2] <= o[0] + o[2] + dx
                    && r[1] + r[3] <= o[1] + o[3] + dy
                    && (*m > 3.max(*n) || *n < 3)
            })
        })
        .map(|(_, (r, _))| *r)
        .collect()
}
#[derive(Debug, Clone)]
pub struct Detection {
    pub faces: Vec<[u32; 4]>,
    pub width: u32,
    pub height: u32,
    pub now: f64,
    pub identity: Option<String>,
    pub motion: f64,
}
#[derive(Default)]
struct State {
    frame: Option<RgbImage>,
    closed: bool,
    crop: Option<GrayImage>,
    crop_at: f64,
}
pub struct FaceVision {
    state: Arc<(Mutex<State>, Condvar)>,
    pub registry: Arc<Mutex<FaceRegistry>>,
    worker: Option<JoinHandle<()>>,
    epoch: Instant,
}
impl FaceVision {
    pub fn new(
        detector: FaceDetector,
        registry: FaceRegistry,
        mut callback: impl FnMut(Detection) + Send + 'static,
    ) -> Self {
        let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let registry = Arc::new(Mutex::new(registry));
        let shared = state.clone();
        let reg = registry.clone();
        let epoch = Instant::now();
        let worker = std::thread::spawn(move || {
            let mut previous: Option<GrayImage> = None;
            loop {
                let image = {
                    let (lock, condition) = &*shared;
                    let mut state = lock.lock().unwrap();
                    while state.frame.is_none() && !state.closed {
                        state = condition.wait(state).unwrap();
                    }
                    if state.closed {
                        break;
                    }
                    state.frame.take().unwrap()
                };
                let gray = image::DynamicImage::ImageRgb8(image.clone()).to_luma8();
                let small = image::imageops::blur(
                    &image::imageops::resize(&gray, 80, 60, FilterType::Triangle),
                    1.1,
                );
                let motion = previous
                    .as_ref()
                    .map(|p| {
                        small
                            .pixels()
                            .zip(p.pixels())
                            .filter(|(a, b)| (a[0] as i16 - b[0] as i16).abs() > 25)
                            .count() as f64
                            / 4800.
                    })
                    .unwrap_or(0.);
                previous = Some(small);
                let faces = detector.detect(&gray);
                let crop = faces.iter().max_by_key(|r| r[2] * r[3]).map(|r| {
                    image::imageops::resize(
                        &image::imageops::crop_imm(
                            &gray,
                            r[0],
                            r[1],
                            r[2].min(gray.width() - r[0]),
                            r[3].min(gray.height() - r[1]),
                        )
                        .to_image(),
                        128,
                        128,
                        FilterType::Triangle,
                    )
                });
                let identity = crop.as_ref().and_then(|c| reg.lock().unwrap().identify(c));
                let now = epoch.elapsed().as_secs_f64();
                {
                    let mut state = shared.0.lock().unwrap();
                    state.crop = crop;
                    state.crop_at = now;
                }
                callback(Detection {
                    faces,
                    width: image.width(),
                    height: image.height(),
                    now,
                    identity,
                    motion,
                });
            }
        });
        Self {
            state,
            registry,
            worker: Some(worker),
            epoch,
        }
    }
    pub fn submit(&self, image: RgbImage) -> bool {
        if image.width() == 0 || image.height() == 0 {
            return false;
        }
        let mut state = self.state.0.lock().unwrap();
        if state.closed {
            return false;
        }
        state.frame = Some(image);
        self.state.1.notify_one();
        true
    }
    pub fn enroll(&self, name: &str) -> Result<()> {
        let state = self.state.0.lock().unwrap();
        if self.epoch.elapsed().as_secs_f64() - state.crop_at > 2. {
            return Err(Error::Invalid("no recent face"));
        }
        let crop = state.crop.clone().ok_or(Error::Invalid("no recent face"))?;
        drop(state);
        self.registry.lock().unwrap().enroll(name, &crop)
    }
    pub fn close(&mut self) {
        self.state.0.lock().unwrap().closed = true;
        self.state.1.notify_all();
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != std::thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}
impl Drop for FaceVision {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_output_is_capped() {
        // A cascade that accepts every window with some contrast.
        let detector = FaceDetector {
            width: 20,
            height: 20,
            features: vec![],
            stages: vec![],
        };
        let image = GrayImage::from_fn(640, 480, |x, y| image::Luma([((x + y) % 2) as u8 * 255]));
        assert_eq!(detector.detect_with(&image, 1.12, 0, 24).len(), MAX_WINDOWS);
    }
}
