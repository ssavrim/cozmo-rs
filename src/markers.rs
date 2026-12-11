//! Marker library extraction, NPZ interchange, probe matching and planar pose geometry.
use crate::{Error, Result, config};
use image::GrayImage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, io::Write, path::Path};
pub const ENGINE_LIBRARY: &str = "lib/armeabi-v7a/libcozmoEngine.so";
pub const LIBRARY_FILENAME: &str = "cozmo_resources/config/engine/vision/markers.npz";
const ENGINE_SHA: &str = "02263c07f6bb60f4d7f351a3667dca84fd3e6c0fc6f838e18b5de7cf4e2989e1";
const MAX_MEMBER_BYTES: usize = 32 << 20;
// The reference library has 1024 probes, 598 symbols, 150 labels and 5 offsets.
const MAX_PROBES: usize = 4096;
const MAX_SYMBOLS: usize = 8192;
const MAX_OFFSETS: usize = 64;
/// The label of the symbols that are not a marker, and the type of the markers that are ignored.
const INVALID_LABEL: usize = 149;
const INVALID_TYPE: i32 = 3;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkerLibrary {
    pub probes: Vec<Vec<u8>>,
    pub labels: Vec<i16>,
    pub types: Vec<i32>,
    pub orientations: Vec<f32>,
    pub corner_orders: Vec<[usize; 4]>,
    pub centers_x: Vec<f32>,
    pub centers_y: Vec<f32>,
    pub offsets_x: Vec<f32>,
    pub offsets_y: Vec<f32>,
}
fn at<const N: usize>(data: &[u8], p: usize) -> Result<[u8; N]> {
    data.get(p..p.checked_add(N).ok_or(Error::LengthOverflow)?)
        .ok_or(Error::Truncated)?
        .try_into()
        .map_err(|_| Error::Truncated)
}
impl MarkerLibrary {
    pub fn validate(&self) -> Result<()> {
        let n = self.centers_x.len();
        if n == 0
            || self.centers_y.len() != n
            || self.probes.len() != self.labels.len()
            || self.probes.iter().any(|p| p.len() != n)
            || self.offsets_x.is_empty()
            || self.offsets_x.len() != self.offsets_y.len()
            || self.types.len() != self.orientations.len()
            || self.types.len() != self.corner_orders.len()
            || self
                .labels
                .iter()
                .any(|l| *l < 0 || *l as usize >= self.types.len())
            || self.corner_orders.iter().flatten().any(|n| *n > 3)
            || n > MAX_PROBES
            || self.probes.len() > MAX_SYMBOLS
            || self.types.len() > MAX_SYMBOLS
            || self.offsets_x.len() > MAX_OFFSETS
            || [
                &self.centers_x,
                &self.centers_y,
                &self.offsets_x,
                &self.offsets_y,
            ]
            .into_iter()
            .flatten()
            .any(|v| !v.is_finite())
        {
            return Err(Error::Invalid("marker library"));
        }
        // The entries of the labels that are never reported may hold anything.
        for (label, order) in self.corner_orders.iter().enumerate() {
            if label == INVALID_LABEL || self.types[label] == INVALID_TYPE {
                continue;
            }
            let mut sorted = *order;
            sorted.sort_unstable();
            if sorted != [0, 1, 2, 3] || !self.orientations[label].is_finite() {
                return Err(Error::Invalid("marker corner order or orientation"));
            }
        }
        Ok(())
    }
    pub fn extract(engine: &[u8], check_hash: bool) -> Result<Self> {
        if check_hash && crate::resources::hex(&Sha256::digest(engine)) != ENGINE_SHA {
            return Err(Error::Invalid("reference engine checksum"));
        }
        if engine.len() < 52 || &engine[..6] != b"\x7fELF\x01\x01" {
            return Err(Error::Invalid("ELF32 header"));
        }
        let ph = u32::from_le_bytes(at(engine, 28)?) as usize;
        let stride = u16::from_le_bytes(at(engine, 42)?) as usize;
        let count = u16::from_le_bytes(at(engine, 44)?) as usize;
        let mut segments = vec![];
        for i in 0..count {
            let p = ph
                .checked_add(i.checked_mul(stride).ok_or(Error::LengthOverflow)?)
                .ok_or(Error::LengthOverflow)?;
            if u32::from_le_bytes(at(engine, p)?) == 1 {
                segments.push((
                    u32::from_le_bytes(at(engine, p + 8)?) as usize,
                    u32::from_le_bytes(at(engine, p + 4)?) as usize,
                    u32::from_le_bytes(at(engine, p + 16)?) as usize,
                ));
            }
        }
        let read = |addr: usize, size: usize| -> Result<&[u8]> {
            for (v, o, n) in &segments {
                if addr >= *v && addr.checked_add(size).is_some_and(|end| end - v <= *n) {
                    let start = o.checked_add(addr - v).ok_or(Error::LengthOverflow)?;
                    let end = start.checked_add(size).ok_or(Error::LengthOverflow)?;
                    return engine.get(start..end).ok_or(Error::Truncated);
                }
            }
            Err(Error::Invalid("ELF virtual address"))
        };
        let p = read(0xdc7f64, 16)?;
        let grid = i32::from_le_bytes(at(p, 0)?);
        let probes = i32::from_le_bytes(at(p, 4)?);
        let bits = i32::from_le_bytes(at(p, 8)?);
        let points = i32::from_le_bytes(at(p, 12)?);
        if grid != 32 || probes != 1024 || bits != 15 || !(1..=5).contains(&points) {
            return Err(Error::Invalid("marker parameters"));
        }
        let shorts = |address, size| -> Result<Vec<f32>> {
            Ok(read(address, size * 2)?
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes(b.try_into().unwrap()) as f32 / 32768.)
                .collect())
        };
        let symbols = read(0xc9bca8, 598 * 1024)?
            .chunks_exact(1024)
            .map(|b| b.to_vec())
            .collect();
        let labels = read(0xdc6ca8, 598 * 2)?
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let types = read(0xdc7154, 150 * 4)?
            .chunks_exact(4)
            .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let orientations = read(0xdc7d0c, 150 * 4)?
            .chunks_exact(4)
            .map(|b| {
                let x = f32::from_le_bytes(b.try_into().unwrap());
                if x.abs() < 1e-6 { 0. } else { x }
            })
            .collect();
        let orders = read(0xdc73ac, 150 * 16)?
            .chunks_exact(16)
            .map(|b| {
                std::array::from_fn(|i| {
                    i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()) as usize
                })
            })
            .collect();
        let library = Self {
            probes: symbols,
            labels,
            types,
            orientations,
            corner_orders: orders,
            centers_x: shorts(0xdc7fec, 1024)?,
            centers_y: shorts(0xdc87ec, 1024)?,
            offsets_x: shorts(0xdc7f64 + 16, points as usize)?,
            offsets_y: shorts(0xdc7f64 + 26, points as usize)?,
        };
        library.validate()?;
        Ok(library)
    }
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        self.validate()?;
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path)?);
        let mut put = |name: &str, dtype: &str, shape: &[usize], bytes: Vec<u8>| -> Result<()> {
            zip.start_file(
                format!("{name}.npy"),
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated),
            )?;
            let dims = shape
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let mut header =
                format!("{{'descr': '{dtype}', 'fortran_order': False, 'shape': ({dims},), }}");
            while (10 + header.len() + 1) % 16 != 0 {
                header.push(' ');
            }
            header.push('\n');
            zip.write_all(b"\x93NUMPY\x01\0")?;
            zip.write_all(&(header.len() as u16).to_le_bytes())?;
            zip.write_all(header.as_bytes())?;
            zip.write_all(&bytes)?;
            Ok(())
        };
        put(
            "probes",
            "|u1",
            &[self.probes.len(), self.centers_x.len()],
            self.probes.concat(),
        )?;
        put(
            "labels",
            "<i2",
            &[self.labels.len()],
            self.labels.iter().flat_map(|n| n.to_le_bytes()).collect(),
        )?;
        put(
            "types",
            "<i4",
            &[self.types.len()],
            self.types.iter().flat_map(|n| n.to_le_bytes()).collect(),
        )?;
        put(
            "corner_orders",
            "<i4",
            &[self.corner_orders.len(), 4],
            self.corner_orders
                .iter()
                .flatten()
                .flat_map(|n| (*n as i32).to_le_bytes())
                .collect(),
        )?;
        for (name, v) in [
            ("orientations", &self.orientations),
            ("centers_x", &self.centers_x),
            ("centers_y", &self.centers_y),
            ("offsets_x", &self.offsets_x),
            ("offsets_y", &self.offsets_y),
        ] {
            put(
                name,
                "<f4",
                &[v.len()],
                v.iter().flat_map(|n| n.to_le_bytes()).collect(),
            )?;
        }
        zip.finish()?;
        Ok(())
    }
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
        let mut get = |name: &str, dtype: &str| -> Result<Vec<u8>> {
            let file = zip.by_name(&format!("{name}.npy"))?;
            if file.size() > MAX_MEMBER_BYTES as u64 {
                return Err(Error::LengthOverflow);
            }
            let b = config::read_capped_from(file, MAX_MEMBER_BYTES)?;
            if b.get(..6) != Some(b"\x93NUMPY") {
                return Err(Error::Invalid("NPY header"));
            }
            let (offset, len) = match *b.get(6).ok_or(Error::Truncated)? {
                1 => (10, u16::from_le_bytes(at(&b, 8)?) as usize),
                2 => (12, u32::from_le_bytes(at(&b, 8)?) as usize),
                _ => return Err(Error::Invalid("NPY version")),
            };
            let end = usize::checked_add(offset, len).ok_or(Error::LengthOverflow)?;
            let header = std::str::from_utf8(b.get(offset..end).ok_or(Error::Truncated)?)
                .map_err(|_| Error::Invalid("NPY encoding"))?;
            if !header.contains(dtype) || header.contains("True") {
                return Err(Error::Invalid("NPY dtype or order"));
            }
            Ok(b.get(end..).ok_or(Error::Truncated)?.to_vec())
        };
        let labels: Vec<i16> = get("labels", "i2")?
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let centers_x: Vec<f32> = get("centers_x", "f4")?
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        if centers_x.is_empty() || centers_x.len() > MAX_PROBES {
            return Err(Error::Invalid("marker center count"));
        }
        let probes = get("probes", "u1")?;
        if probes.len() / centers_x.len() > MAX_SYMBOLS {
            return Err(Error::LengthOverflow);
        }
        let probes = probes
            .chunks_exact(centers_x.len())
            .map(|b| b.to_vec())
            .collect();
        let types = get("types", "i4")?
            .chunks_exact(4)
            .map(|b| i32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        let corner_orders = get("corner_orders", "i4")?
            .chunks_exact(16)
            .map(|b| {
                std::array::from_fn(|i| {
                    i32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap()) as usize
                })
            })
            .collect();
        let mut floats = |name| -> Result<Vec<f32>> {
            Ok(get(name, "f4")?
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect())
        };
        let lib = Self {
            probes,
            labels,
            types,
            corner_orders,
            centers_x,
            centers_y: floats("centers_y")?,
            orientations: floats("orientations")?,
            offsets_x: floats("offsets_x")?,
            offsets_y: floats("offsets_y")?,
        };
        lib.validate()?;
        Ok(lib)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Marker {
    pub marker_type: i32,
    pub corners: [[f64; 2]; 4],
    pub orientation: f32,
    pub distance: i32,
}
impl Marker {
    pub fn center(&self) -> [f64; 2] {
        [
            self.corners.iter().map(|p| p[0]).sum::<f64>() / 4.,
            self.corners.iter().map(|p| p[1]).sum::<f64>() / 4.,
        ]
    }
}
pub fn cube_marker(t: i32) -> Option<(u8, &'static str)> {
    (4..=21).contains(&t).then(|| {
        (
            ((t - 4) / 6 + 1) as u8,
            ["BACK", "BOTTOM", "FRONT", "LEFT", "RIGHT", "TOP"][(t - 4) as usize % 6],
        )
    })
}
pub fn marker_size_mm(t: i32) -> Option<[f64; 2]> {
    if cube_marker(t).is_some() {
        Some([25., 25.])
    } else if t == 2 {
        Some([27., 20.])
    } else {
        None
    }
}
pub fn homography_from_corners(c: [[f64; 2]; 4]) -> Result<[[f64; 3]; 3]> {
    if c.iter().flatten().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("marker corners"));
    }
    let mut a = [[0.; 9]; 8];
    for (i, (x, y)) in [(0., 0.), (1., 0.), (1., 1.), (0., 1.)]
        .into_iter()
        .enumerate()
    {
        let [u, v] = c[i];
        a[2 * i] = [x, y, 1., 0., 0., 0., -x * u, -y * u, u];
        a[2 * i + 1] = [0., 0., 0., x, y, 1., -x * v, -y * v, v];
    }
    for i in 0..8 {
        let best = (i..8)
            .max_by(|x, y| a[*x][i].abs().total_cmp(&a[*y][i].abs()))
            .unwrap();
        a.swap(i, best);
        let pivot = a[i][i];
        if pivot.abs() < 1e-12 {
            return Err(Error::Invalid("degenerate marker quad"));
        }
        for value in &mut a[i][i..9] {
            *value /= pivot;
        }
        for k in 0..8 {
            if k == i {
                continue;
            }
            let factor = a[k][i];
            let pivot_row = a[i];
            for (value, pivot) in a[k][i..9].iter_mut().zip(&pivot_row[i..9]) {
                *value -= factor * pivot;
            }
        }
    }
    let h = [
        [a[0][8], a[1][8], a[2][8]],
        [a[3][8], a[4][8], a[5][8]],
        [a[6][8], a[7][8], 1.],
    ];
    if h.iter().flatten().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("degenerate marker quad"));
    }
    Ok(h)
}
/// Symbols compared while the corners are refined, and the distance (times the threshold) above which a quad is
/// not worth a closer look.
const CANDIDATES: usize = 12;
const POLISH_FACTOR: f64 = 1.3;
pub fn sample_probes(image: &GrayImage, h: [[f64; 3]; 3], library: &MarkerLibrary) -> Vec<u8> {
    library
        .centers_x
        .iter()
        .zip(&library.centers_y)
        .map(|(x, y)| {
            let sum: u32 = library
                .offsets_x
                .iter()
                .zip(&library.offsets_y)
                .map(|(dx, dy)| {
                    let (x, y) = (*x + dx, *y + dy);
                    let h = h.map(|r| r.map(|v| v as f32));
                    u32::from(pixel_at(image, h, x, y))
                })
                .sum();
            (sum / library.offsets_x.len().max(1) as u32) as u8
        })
        .collect()
}
/// The pixel at the point of the marker plane, clamped to the image.
fn pixel_at(image: &GrayImage, h: [[f32; 3]; 3], x: f32, y: f32) -> u8 {
    let w = h[2][0] * x + h[2][1] * y + h[2][2];
    let u = (h[0][0] * x + h[0][1] * y + h[0][2]) / w;
    let v = (h[1][0] * x + h[1][1] * y + h[1][2]) / w;
    let clamp = |value: f32, size: u32| {
        if value.is_finite() {
            value.round().clamp(0., size.saturating_sub(1) as f32) as u32
        } else {
            0
        }
    };
    image.get_pixel(clamp(u, image.width()), clamp(v, image.height()))[0]
}
pub fn classify_probes(probes: &[u8], library: &MarkerLibrary, threshold: i32) -> (i32, i32) {
    if probes.len() != library.centers_x.len() || probes.is_empty() {
        return (-1, threshold);
    }
    let low = *probes.iter().min().unwrap() as f64;
    let high = *probes.iter().max().unwrap() as f64;
    let p: Vec<i32> = probes
        .iter()
        .map(|v| {
            if high > low {
                ((*v as f64 - low) * 255. / (high - low)).round_ties_even() as i32
            } else {
                0
            }
        })
        .collect();
    let mut best = None;
    let (mut bd, mut second, mut sd) = (threshold, None, i32::MAX);
    for (i, row) in library.probes.iter().enumerate() {
        let d = row
            .iter()
            .zip(&p)
            .map(|(a, b)| (*a as i32 - b).abs())
            .sum::<i32>()
            / p.len() as i32;
        if d < bd {
            second = best;
            sd = bd;
            best = Some(i);
            bd = d;
        } else if d < sd {
            second = Some(i);
            sd = d;
        }
    }
    let Some(best) = best else {
        return (-1, threshold);
    };
    if let Some(second) = second {
        if library.labels[best] != library.labels[second] {
            let mut count = 0;
            let mut sum = 0;
            for (i, (a, b)) in library.probes[best]
                .iter()
                .zip(&library.probes[second])
                .enumerate()
            {
                if (*a as i32 - *b as i32).abs() > threshold {
                    sum += (p[i] - *a as i32).abs();
                    count += 1;
                }
            }
            if count > 0 && (sum / count) as f64 >= threshold as f64 * 1.25 {
                return (-1, bd);
            }
        }
    }
    (library.labels[best] as i32, bd)
}
/// Pixels darker than the mean of the `block` x `block` square around them by more than `offset`.
fn below_local_mean(image: &GrayImage, block: u32, offset: u64) -> Vec<bool> {
    let (w, h) = (image.width() as usize, image.height() as usize);
    // Summed area table, with a first row and column of zeros.
    let mut sums = vec![0u64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0;
        for x in 0..w {
            row += u64::from(image.get_pixel(x as u32, y as u32)[0]);
            sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
        }
    }
    let radius = block as usize / 2;
    let mut mask = Vec::with_capacity(w * h);
    for y in 0..h {
        let (top, bottom) = (y.saturating_sub(radius), (y + radius + 1).min(h));
        for x in 0..w {
            let (left, right) = (x.saturating_sub(radius), (x + radius + 1).min(w));
            let sum = sums[bottom * (w + 1) + right] + sums[top * (w + 1) + left]
                - sums[top * (w + 1) + right]
                - sums[bottom * (w + 1) + left];
            let area = ((bottom - top) * (right - left)) as u64;
            let value = u64::from(image.get_pixel(x as u32, y as u32)[0]);
            mask.push((value + offset) * area < sum);
        }
    }
    mask
}
fn polygon_area(points: &[[f64; 2]]) -> f64 {
    let twice: f64 = (0..points.len())
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % points.len()]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    twice.abs() / 2.
}
/// The corners of the convex polygon (of four points or more) that enclose the largest area.
fn largest_quad(polygon: &[[f64; 2]]) -> [[f64; 2]; 4] {
    let n = polygon.len();
    let side = |a: usize, b: usize, c: usize| {
        let (a, b, c) = (polygon[a], polygon[b], polygon[c]);
        ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs()
    };
    let mut best = (0., [0, 1, 2, 3]);
    // For each diagonal, the farthest corner on each of its sides.
    for i in 0..n {
        for k in i + 2..n {
            let near = (i + 1..k).max_by(|a, b| side(i, *a, k).total_cmp(&side(i, *b, k)));
            let far = (k + 1..n)
                .chain(0..i)
                .max_by(|a, b| side(i, *a, k).total_cmp(&side(i, *b, k)));
            if let (Some(j), Some(l)) = (near, far) {
                let area = side(i, j, k) + side(i, l, k);
                if area > best.0 {
                    let mut corners = [i, j, k, l];
                    // Keep the order of the polygon.
                    corners.sort_unstable();
                    best = (area, corners);
                }
            }
        }
    }
    best.1.map(|i| polygon[i])
}
fn hull(mut points: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    points.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    points.dedup();
    let cross = |a: [f64; 2], b: [f64; 2], c: [f64; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let mut lower = Vec::new();
    for p in &points {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], *p) <= 0. {
            lower.pop();
        }
        lower.push(*p);
    }
    let mut upper = Vec::new();
    for p in points.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], *p) <= 0. {
            upper.pop();
        }
        upper.push(*p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

pub struct MarkerDetector {
    pub library: MarkerLibrary,
    pub threshold: i32,
    pub refine_iterations: usize,
}
impl MarkerDetector {
    pub fn new(library: MarkerLibrary) -> Result<Self> {
        library.validate()?;
        Ok(Self {
            library,
            threshold: 50,
            refine_iterations: 5,
        })
    }
    pub fn find_quads(&self, image: &GrayImage) -> Vec<[[f64; 2]; 4]> {
        let (w, h) = image.dimensions();
        if w < 8 || h < 8 {
            return vec![];
        }
        let mut result = vec![];
        // Fixed thresholds miss the frame of a marker in a dim or uneven image: also compare each pixel with
        // the mean of its neighbourhood, as PyCozmo does.
        let big = 15.max((w.min(h) / 8) | 1);
        let masks = [60u8, 100, 140, 180]
            .into_iter()
            .map(|t| image.pixels().map(|p| p[0] <= t).collect::<Vec<_>>())
            .chain(
                [(big, 10), (big, 4), (15, 6), (31, 8)]
                    .into_iter()
                    .map(|(block, offset)| below_local_mean(image, block, offset)),
            );
        for dark in masks {
            let mut seen = vec![false; (w * h) as usize];
            for sy in 2..h - 2 {
                for sx in 2..w - 2 {
                    let index = (sy * w + sx) as usize;
                    if seen[index] || !dark[index] {
                        continue;
                    }
                    let mut queue = VecDeque::from([(sx, sy)]);
                    seen[index] = true;
                    let mut boundary = Vec::new();
                    let mut count = 0;
                    while let Some((x, y)) = queue.pop_front() {
                        count += 1;
                        let mut edge = false;
                        for (nx, ny) in [
                            (x.saturating_sub(1), y),
                            (x + 1, y),
                            (x, y.saturating_sub(1)),
                            (x, y + 1),
                        ] {
                            if nx >= w || ny >= h {
                                edge = true;
                                continue;
                            }
                            let i = (ny * w + nx) as usize;
                            if !dark[i] {
                                edge = true;
                            } else if !seen[i] {
                                seen[i] = true;
                                queue.push_back((nx, ny));
                            }
                        }
                        if edge {
                            boundary.push([x as f64, y as f64]);
                        }
                    }
                    if count < 100 || count > (w * h / 2) as usize || boundary.len() < 4 {
                        continue;
                    }
                    let polygon = hull(boundary);
                    if polygon.len() < 4 {
                        continue;
                    }
                    let outline = polygon_area(&polygon);
                    let mut quad = largest_quad(&polygon);
                    let start = (0..4)
                        .min_by(|a, b| {
                            (quad[*a][0] + quad[*a][1]).total_cmp(&(quad[*b][0] + quad[*b][1]))
                        })
                        .unwrap();
                    quad.rotate_left(start);
                    if quad.iter().any(|p| {
                        p[0] < 2. || p[1] < 2. || p[0] > w as f64 - 3. || p[1] > h as f64 - 3.
                    }) {
                        continue;
                    }
                    // Reject thin or very distorted shapes, as PyCozmo does.
                    let sides: [f64; 4] = std::array::from_fn(|i| {
                        let (a, b) = (quad[i], quad[(i + 1) % 4]);
                        (a[0] - b[0]).hypot(a[1] - b[1])
                    });
                    if sides.iter().copied().fold(f64::MAX, f64::min)
                        < 0.35 * sides.iter().copied().fold(0., f64::max)
                        || polygon_area(&quad) < 0.8 * outline
                    {
                        continue;
                    }
                    if !result.iter().any(|other: &[[f64; 2]; 4]| {
                        quad.iter()
                            .zip(other)
                            .all(|(a, b)| (a[0] - b[0]).abs() < 3. && (a[1] - b[1]).abs() < 3.)
                    }) {
                        result.push(quad);
                    }
                }
            }
        }
        result
    }
    /// Distance of the probes of the corners to the symbols of `rows`: on all the probes, or (`full` false) on
    /// a quarter of them, at their centers.
    fn distances(
        &self,
        image: &GrayImage,
        corners: [[f64; 2]; 4],
        full: bool,
        rows: &[usize],
    ) -> Vec<(i32, usize)> {
        let Ok(h) = homography_from_corners(corners) else {
            return vec![];
        };
        let count = self.library.centers_x.len();
        let side = (count as f64).sqrt().round() as usize;
        let indices: Vec<usize> = (0..count)
            .filter(|i| full || side * side != count || (i / side % 2 == 0 && i % side % 2 == 0))
            .collect();
        let probes: Vec<i32> = if full {
            sample_probes(image, h, &self.library)
                .into_iter()
                .map(i32::from)
                .collect()
        } else {
            let h = h.map(|r| r.map(|v| v as f32));
            indices
                .iter()
                .map(|i| {
                    let (x, y) = (self.library.centers_x[*i], self.library.centers_y[*i]);
                    i32::from(pixel_at(image, h, x, y))
                })
                .collect()
        };
        let low = probes.iter().copied().min().unwrap_or(0);
        let range = (probes.iter().copied().max().unwrap_or(0) - low).max(1);
        let probes: Vec<i32> = probes.iter().map(|p| (p - low) * 255 / range).collect();
        rows.iter()
            .map(|row| {
                let symbol = &self.library.probes[*row];
                let sum: i32 = indices
                    .iter()
                    .zip(&probes)
                    .map(|(i, p)| (i32::from(symbol[*i]) - p).abs())
                    .sum();
                (sum / indices.len().max(1) as i32, *row)
            })
            .collect()
    }
    fn closest(
        &self,
        image: &GrayImage,
        corners: [[f64; 2]; 4],
        full: bool,
        rows: &[usize],
    ) -> i32 {
        self.distances(image, corners, full, rows)
            .into_iter()
            .map(|d| d.0)
            .min()
            .unwrap_or(255)
    }
    fn search(
        &self,
        image: &GrayImage,
        mut corners: [[f64; 2]; 4],
        full: bool,
        rows: &[usize],
        mut step: f64,
        rounds: usize,
    ) -> [[f64; 2]; 4] {
        let mut best = self.closest(image, corners, full, rows);
        for _ in 0..rounds {
            let mut improved = false;
            for i in 0..4 {
                for axis in 0..2 {
                    for sign in [-1., 1.] {
                        let mut candidate = corners;
                        candidate[i][axis] += sign * step;
                        let distance = self.closest(image, candidate, full, rows);
                        if distance < best {
                            best = distance;
                            corners = candidate;
                            improved = true;
                        }
                    }
                }
            }
            if !improved {
                step /= 2.;
            }
        }
        corners
    }
    /// Move the corners to where the symbols fit best: the closest symbols on a quarter of the probes, then a
    /// last round of small steps on all of them.
    pub fn refine_corners(&self, image: &GrayImage, corners: [[f64; 2]; 4]) -> [[f64; 2]; 4] {
        let all: Vec<usize> = (0..self.library.probes.len()).collect();
        let mut distances = self.distances(image, corners, false, &all);
        distances.sort_unstable();
        if distances.first().is_none_or(|d| d.0 > 110) {
            return corners;
        }
        let rows: Vec<usize> = distances.iter().take(CANDIDATES).map(|d| d.1).collect();
        let corners = self.search(image, corners, false, &rows, 1.5, self.refine_iterations);
        if f64::from(self.closest(image, corners, false, &rows))
            > f64::from(self.threshold) * POLISH_FACTOR
        {
            return corners;
        }
        self.search(image, corners, true, &rows, 0.5, 2)
    }
    pub fn classify_quad(&self, image: &GrayImage, corners: [[f64; 2]; 4]) -> Option<Marker> {
        let corners = self.refine_corners(image, corners);
        let probes = sample_probes(image, homography_from_corners(corners).ok()?, &self.library);
        let (label, distance) = classify_probes(&probes, &self.library, self.threshold);
        if label < 0 || label as usize == INVALID_LABEL {
            return None;
        }
        let label = label as usize;
        let marker_type = *self.library.types.get(label)?;
        if marker_type == INVALID_TYPE {
            return None;
        }
        let z = [corners[0], corners[3], corners[1], corners[2]];
        Some(Marker {
            marker_type,
            corners: self.library.corner_orders[label].map(|i| z[i]),
            orientation: self.library.orientations[label],
            distance,
        })
    }
    pub fn detect(&self, image: &GrayImage) -> Vec<Marker> {
        let mut found: Vec<_> = self
            .find_quads(image)
            .into_iter()
            .filter_map(|c| self.classify_quad(image, c))
            .collect();
        found.sort_by_key(|m| m.distance);
        let mut kept: Vec<Marker> = vec![];
        for m in found {
            let size = (m.corners[0][0] - m.corners[3][0]).hypot(m.corners[0][1] - m.corners[3][1]);
            let center = m.center();
            if kept.iter().all(|o| {
                let c = o.center();
                (center[0] - c[0]).hypot(center[1] - c[1]) > 0.5 * size
            }) {
                kept.push(m);
            }
        }
        kept
    }
}
/// Planar homography decomposition. Returns Rodrigues rotation and translation in mm.
pub fn estimate_marker_pose(
    marker: &Marker,
    size: Option<[f64; 2]>,
    matrix: [[f64; 3]; 3],
) -> Result<Option<([f64; 3], [f64; 3])>> {
    let Some([width, height]) = size.or_else(|| marker_size_mm(marker.marker_type)) else {
        return Ok(None);
    };
    if matrix.iter().flatten().any(|v| !v.is_finite())
        || [width, height, matrix[0][0], matrix[1][1]]
            .iter()
            .any(|v| !v.is_finite() || *v <= 0.)
    {
        return Err(Error::Invalid("camera geometry"));
    }
    let c = marker.corners;
    let h = homography_from_corners([c[0], c[2], c[3], c[1]])?;
    let fx = matrix[0][0];
    let fy = matrix[1][1];
    let cx = matrix[0][2];
    let cy = matrix[1][2];
    let column = |i: usize| {
        [
            (h[0][i] - cx * h[2][i]) / fx,
            (h[1][i] - cy * h[2][i]) / fy,
            h[2][i],
        ]
    };
    let mut r1 = column(0).map(|v| v / width);
    let mut r2 = column(1).map(|v| v / height);
    let norm = |v: [f64; 3]| v.iter().map(|n| n * n).sum::<f64>().sqrt();
    let scale = 2. / (norm(r1) + norm(r2));
    let mut t = column(2).map(|v| v * scale);
    r1 = r1.map(|v| v * scale);
    let n = norm(r1);
    r1 = r1.map(|v| v / n);
    let dot = r1.iter().zip(r2).map(|(a, b)| a * b).sum::<f64>();
    r2 = std::array::from_fn(|i| r2[i] - dot * r1[i]);
    let n = norm(r2);
    r2 = r2.map(|v| v / n);
    let r3 = [
        r1[1] * r2[2] - r1[2] * r2[1],
        r1[2] * r2[0] - r1[0] * r2[2],
        r1[0] * r2[1] - r1[1] * r2[0],
    ];
    for i in 0..3 {
        t[i] += r1[i] * width / 2. + r2[i] * height / 2.;
    }
    let theta = ((r1[0] + r2[1] + r3[2] - 1.) / 2.).clamp(-1., 1.).acos();
    let r = if theta.abs() < 1e-8 {
        [0.; 3]
    } else {
        let f = theta / (2. * theta.sin());
        [
            (r2[2] - r3[1]) * f,
            (r3[0] - r1[2]) * f,
            (r1[1] - r2[0]) * f,
        ]
    };
    if r.iter().chain(&t).any(|v| !v.is_finite()) {
        return Err(Error::Invalid("marker pose"));
    }
    Ok(Some((r, t)))
}

/// Latest-frame marker worker. Replaces queued frames when detection is slower than input.
type MarkerQueue = std::sync::Arc<(
    std::sync::Mutex<(Option<GrayImage>, bool)>,
    std::sync::Condvar,
)>;
pub struct MarkerWatcher {
    shared: MarkerQueue,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl MarkerWatcher {
    pub fn spawn(
        detector: MarkerDetector,
        mut on_markers: impl FnMut(Vec<Marker>) + Send + 'static,
    ) -> Self {
        let shared = std::sync::Arc::new((
            std::sync::Mutex::new((None::<GrayImage>, false)),
            std::sync::Condvar::new(),
        ));
        let state = shared.clone();
        let worker = std::thread::spawn(move || {
            loop {
                let image = {
                    let mut guard = state.0.lock().unwrap();
                    while guard.0.is_none() && !guard.1 {
                        guard = state.1.wait(guard).unwrap();
                    }
                    if guard.1 {
                        break;
                    }
                    guard.0.take().unwrap()
                };
                on_markers(detector.detect(&image));
            }
        });
        Self {
            shared,
            worker: Some(worker),
        }
    }
    pub fn submit(&self, image: GrayImage) -> bool {
        if image.width() == 0 || image.height() == 0 {
            return false;
        }
        let mut state = self.shared.0.lock().unwrap();
        if state.1 {
            return false;
        }
        state.0 = Some(image);
        self.shared.1.notify_one();
        true
    }
    pub fn stop(&mut self) {
        self.shared.0.lock().unwrap().1 = true;
        self.shared.1.notify_all();
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != std::thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}
impl Drop for MarkerWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_quad_takes_the_corners_of_a_rounded_square() {
        // The hull of a square of side 50 whose corners are rounded.
        let polygon = hull(vec![
            [3., 0.],
            [25., 0.],
            [47., 0.],
            [49., 1.],
            [50., 3.],
            [50., 47.],
            [49., 49.],
            [47., 50.],
            [3., 50.],
            [1., 49.],
            [0., 47.],
            [0., 3.],
            [1., 1.],
        ]);
        let mut corners = largest_quad(&polygon);
        corners.sort_by(|a, b| a[1].total_cmp(&b[1]).then(a[0].total_cmp(&b[0])));
        for (corner, expected) in corners
            .iter()
            .zip([[0., 0.], [50., 0.], [0., 50.], [50., 50.]])
        {
            let error = (corner[0] - expected[0]).hypot(corner[1] - expected[1]);
            assert!(error < 4., "{corners:?}");
        }
        assert!(polygon_area(&largest_quad(&polygon)) > 2300.);
    }
}
