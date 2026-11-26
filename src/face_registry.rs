//! Explicit local face enrollment and native LBPH recognition.
use crate::{Error, Result};
use image::{GrayImage, imageops::FilterType};
use std::path::{Path, PathBuf};
pub fn lbph_descriptor(image: &GrayImage) -> Vec<f64> {
    let im = image::imageops::resize(image, 128, 128, FilterType::Triangle);
    let mut hist = vec![0.; 8 * 8 * 256];
    // The eight points of the circle of radius 1: their cell of four pixels and the weights, computed in
    // single precision as OpenCV does. The rounding decides the comparisons in flat areas.
    let samples: [([i32; 4], [f32; 4]); 8] = std::array::from_fn(|n| {
        let angle = 2. * std::f64::consts::PI * n as f64 / 8.;
        let (dx, dy) = (angle.cos() as f32, (-angle.sin()) as f32);
        let (fx, fy) = (dx.floor(), dy.floor());
        let (tx, ty) = (dx - fx, dy - fy);
        (
            [fx as i32, dx.ceil() as i32, fy as i32, dy.ceil() as i32],
            [
                (1. - tx) * (1. - ty),
                tx * (1. - ty),
                (1. - tx) * ty,
                tx * ty,
            ],
        )
    });
    for y in 1..127usize {
        for x in 1..127usize {
            let center = f32::from(im.get_pixel(x as u32, y as u32)[0]);
            let mut code = 0;
            for (n, ([left, right, top, bottom], weights)) in samples.iter().enumerate() {
                let pixel = |dx: i32, dy: i32| {
                    f32::from(im.get_pixel((x as i32 + dx) as u32, (y as i32 + dy) as u32)[0])
                };
                let value = weights[0] * pixel(*left, *top)
                    + weights[1] * pixel(*right, *top)
                    + weights[2] * pixel(*left, *bottom)
                    + weights[3] * pixel(*right, *bottom);
                if value > center || (value - center).abs() < f32::EPSILON {
                    code |= 1 << n;
                }
            }
            let cx = (x - 1) / 15;
            let cy = (y - 1) / 15;
            if cx < 8 && cy < 8 {
                hist[(cy * 8 + cx) * 256 + code] += 1.;
            }
        }
    }
    for cell in hist.chunks_exact_mut(256) {
        let n = cell.iter().sum::<f64>();
        if n > 0. {
            for value in cell {
                *value /= n;
            }
        }
    }
    hist
}
#[derive(Debug)]
pub struct FaceRegistry {
    pub root: PathBuf,
    samples: Vec<(String, Vec<f64>)>,
}
impl FaceRegistry {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let mut registry = Self {
            root: root.as_ref().into(),
            samples: vec![],
        };
        registry.train()?;
        Ok(registry)
    }
    pub fn default_root() -> PathBuf {
        std::env::var_os("COZMO_RS_FACE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(".local/share/cozmo-rs/faces")
            })
    }
    fn train(&mut self) -> Result<()> {
        let mut samples = vec![];
        if self.root.is_dir() {
            let mut folders =
                std::fs::read_dir(&self.root)?.collect::<std::io::Result<Vec<_>>>()?;
            folders.sort_by_key(|e| e.path());
            for folder in folders {
                let path = folder.path();
                if path.is_symlink() || !path.is_dir() {
                    continue;
                }
                let name = std::fs::read_to_string(path.join("name.txt"));
                let face = image::open(path.join("face.png"));
                if let (Ok(name), Ok(face)) = (name, face) {
                    let name = name.trim();
                    if !name.is_empty() {
                        samples.push((name.into(), lbph_descriptor(&face.to_luma8())));
                    }
                }
            }
        }
        self.samples = samples;
        Ok(())
    }
    pub fn identify(&self, crop: &GrayImage) -> Option<String> {
        let h = lbph_descriptor(crop);
        self.samples
            .iter()
            .map(|(name, sample)| {
                let distance = 2.
                    * h.iter()
                        .zip(sample)
                        .filter(|(a, b)| **a + **b > 0.)
                        .map(|(a, b)| (a - b).powi(2) / (a + b))
                        .sum::<f64>();
                (name, distance)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, d)| *d < 60.)
            .map(|(n, _)| n.clone())
    }
    pub fn enroll(&mut self, name: &str, crop: &GrayImage) -> Result<()> {
        if name.trim().is_empty()
            || name.chars().count() > 40
            || crop.width() == 0
            || crop.height() == 0
        {
            return Err(Error::Invalid("face enrollment"));
        }
        std::fs::create_dir_all(&self.root)?;
        let mut bytes = rand::random::<[u8; 16]>();
        bytes[6] = (bytes[6] & 15) | 64;
        bytes[8] = (bytes[8] & 63) | 128;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let folder = self.root.join(id);
        std::fs::create_dir(&folder)?;
        let result = (|| {
            std::fs::write(folder.join("name.txt"), name.trim())?;
            crop.save(folder.join("face.png"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for p in [&self.root, &folder] {
                    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700))?;
                }
                for n in ["name.txt", "face.png"] {
                    std::fs::set_permissions(
                        folder.join(n),
                        std::fs::Permissions::from_mode(0o600),
                    )?;
                }
            }
            self.train()
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(folder);
        }
        result
    }
    pub fn clear(&mut self) -> Result<()> {
        if self.root.is_dir() {
            for entry in std::fs::read_dir(&self.root)? {
                let path = entry?.path();
                let Some(id) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if id.len() != 32
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    || id.as_bytes()[12] != b'4'
                    || !b"89ab".contains(&id.as_bytes()[16])
                    || path.is_symlink()
                    || !path.is_dir()
                {
                    continue;
                }
                let managed = std::fs::read_dir(&path)?.all(|e| {
                    e.is_ok_and(|e| e.file_name() == "name.txt" || e.file_name() == "face.png")
                });
                if managed {
                    std::fs::remove_dir_all(path)?;
                }
            }
            let _ = std::fs::remove_dir(&self.root);
        }
        self.train()
    }
}
