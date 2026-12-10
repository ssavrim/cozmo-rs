//! Explicit local face enrollment and native LBPH recognition.
//!
//! Recognition is a convenience, not authentication: see [`IDENTIFY_THRESHOLD`].
use crate::{Error, Result};
use image::{GrayImage, imageops::FilterType};
use std::{
    ffi::OsString,
    fmt,
    fs::File,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
};
/// LBPH histogram of a face image, as computed by OpenCV.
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
/// Largest distance between two descriptors for [`FaceRegistry::identify`] to name a face.
///
/// The distance is the symmetric chi-square distance between LBPH histograms (0 for
/// identical images, at most 256). This threshold has not been calibrated against a face
/// dataset and no false accept rate is known. A stranger can be given the name of an
/// enrolled person, more likely as samples are added, with similar lighting or poor
/// images. Never use a match as authentication or to authorize anything.
pub const IDENTIFY_THRESHOLD: f64 = 60.;
/// Largest number of face samples kept and compared.
pub const MAX_SAMPLES: usize = 256;
const NAME_FILE: &str = "name.txt";
const DESCRIPTOR_FILE: &str = "descriptor.bin";
const IMAGE_FILE: &str = "face.png";
const MANAGED_FILES: [&str; 3] = [NAME_FILE, DESCRIPTOR_FILE, IMAGE_FILE];
/// Prefix of a sample that is still being written.
const STAGING_PREFIX: &str = ".tmp-";
const DESCRIPTOR_LENGTH: usize = 8 * 8 * 256;
const MAX_NAME_CHARS: usize = 40;
const MAX_NAME_BYTES: u64 = 256;
const MAX_IMAGE_BYTES: u64 = 4 << 20;
const MAX_IMAGE_SIDE: u32 = 1024;

/// An enrolled sample, as returned by [`FaceRegistry::list`].
#[derive(Clone, PartialEq, Eq)]
pub struct FaceEntry {
    /// Identifier to give to [`FaceRegistry::remove`].
    pub id: String,
    /// Name given at enrollment.
    pub name: String,
}
impl fmt::Debug for FaceEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FaceEntry").finish_non_exhaustive()
    }
}
struct Sample {
    id: String,
    name: String,
    descriptor: Vec<f64>,
}
/// Faces enrolled on this machine. Names and descriptors are personal biometric data;
/// `Debug` shows neither.
pub struct FaceRegistry {
    /// Directory holding one subdirectory per sample.
    pub root: PathBuf,
    samples: Vec<Sample>,
}
impl fmt::Debug for FaceRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FaceRegistry")
            .field("samples", &self.samples.len())
            .finish_non_exhaustive()
    }
}
/// Identifiers are random version 4 UUIDs in 32 lowercase hexadecimal digits.
fn is_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 32
        && b.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && b[12] == b'4'
        && b"89ab".contains(&b[16])
}
/// Create a directory that only its owner can enter, from the start.
fn create_private_dir(path: &Path, recursive: bool) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}
/// Create a new file that only its owner can read, from the start.
fn create_private_file(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = create_private_file(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
/// Read a regular file of at most `limit` bytes, `None` if it does not exist.
/// Symlinks, devices and pipes are refused without being opened.
fn read_regular(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !metadata.is_file() {
        return Err(Error::Invalid("face registry file: not a regular file"));
    }
    let file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        if (opened.dev(), opened.ino()) != (metadata.dev(), metadata.ino()) {
            return Err(Error::Invalid("face registry file: replaced while opening"));
        }
    }
    let mut bytes = vec![];
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::LengthOverflow);
    }
    Ok(Some(bytes))
}
fn decode_image(bytes: &[u8]) -> Option<GrayImage> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(16 << 20);
    reader.limits(limits);
    Some(reader.decode().ok()?.to_luma8())
}
/// Load one sample, `None` if it is incomplete or its content is unreadable.
fn load_sample(folder: &Path, id: &str) -> Result<Option<Sample>> {
    let Some(name) = read_regular(&folder.join(NAME_FILE), MAX_NAME_BYTES)? else {
        return Ok(None);
    };
    let Ok(name) = String::from_utf8(name) else {
        return Ok(None);
    };
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Ok(None);
    }
    let length = DESCRIPTOR_LENGTH * 4;
    let descriptor =
        if let Some(bytes) = read_regular(&folder.join(DESCRIPTOR_FILE), length as u64)? {
            if bytes.len() != length {
                return Ok(None);
            }
            let values: Vec<_> = bytes
                .chunks_exact(4)
                .map(|b| f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])))
                .collect();
            if values.iter().any(|v| !(0. ..=1.).contains(v)) {
                return Ok(None);
            }
            values
        } else {
            // Samples enrolled by earlier versions only have the image.
            let Some(bytes) = read_regular(&folder.join(IMAGE_FILE), MAX_IMAGE_BYTES)? else {
                return Ok(None);
            };
            let Some(image) = decode_image(&bytes) else {
                return Ok(None);
            };
            lbph_descriptor(&image)
        };
    Ok(Some(Sample {
        id: id.into(),
        name: name.into(),
        descriptor,
    }))
}
/// Delete the files of a sample, then its directory if nothing else is in it.
fn delete_sample(folder: &Path) -> Result<()> {
    for name in MANAGED_FILES {
        // `remove_file` removes a symlink itself, never its target.
        match std::fs::remove_file(folder.join(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    if std::fs::read_dir(folder)?.next().is_none() {
        std::fs::remove_dir(folder)?;
    }
    Ok(())
}
impl FaceRegistry {
    /// Load the samples under `root`, which need not exist yet.
    ///
    /// Only directories named like an identifier are read, at most [`MAX_SAMPLES`] of
    /// them. A symlink or an oversized file inside one is an error.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let mut registry = Self {
            root: root.as_ref().into(),
            samples: vec![],
        };
        registry.train()?;
        Ok(registry)
    }
    /// `$COZMO_RS_FACE_DIR`, or `$HOME/.local/share/cozmo-rs/faces`.
    ///
    /// Fails if neither gives a location, rather than using the working directory.
    pub fn default_root() -> Result<PathBuf> {
        root_from(
            std::env::var_os("COZMO_RS_FACE_DIR"),
            std::env::var_os("HOME"),
        )
    }
    /// Sample directories, sorted by identifier. Symlinks are left out.
    fn folders(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut folders = vec![];
        if self.root.is_dir() {
            for entry in std::fs::read_dir(&self.root)? {
                let entry = entry?;
                let Ok(id) = entry.file_name().into_string() else {
                    continue;
                };
                // `file_type` does not follow symlinks.
                if is_id(&id) && entry.file_type()?.is_dir() {
                    folders.push((id, entry.path()));
                }
            }
        }
        folders.sort();
        Ok(folders)
    }
    fn train(&mut self) -> Result<()> {
        let mut samples = vec![];
        for (id, path) in self.folders()? {
            if samples.len() == MAX_SAMPLES {
                break;
            }
            if let Some(sample) = load_sample(&path, &id)? {
                samples.push(sample);
            }
        }
        self.samples = samples;
        Ok(())
    }
    /// Name of the closest enrolled sample, if it is closer than [`IDENTIFY_THRESHOLD`].
    /// A match is a guess: see the threshold for its false accepts.
    pub fn identify(&self, crop: &GrayImage) -> Option<String> {
        if self.samples.is_empty() {
            return None;
        }
        let h = lbph_descriptor(crop);
        self.samples
            .iter()
            .map(|sample| {
                let distance = 2.
                    * h.iter()
                        .zip(&sample.descriptor)
                        .filter(|(a, b)| **a + **b > 0.)
                        .map(|(a, b)| (a - b).powi(2) / (a + b))
                        .sum::<f64>();
                (&sample.name, distance)
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, d)| *d < IDENTIFY_THRESHOLD)
            .map(|(n, _)| n.clone())
    }
    /// The loaded samples. A person enrolled several times appears several times.
    pub fn list(&self) -> Vec<FaceEntry> {
        self.samples
            .iter()
            .map(|s| FaceEntry {
                id: s.id.clone(),
                name: s.name.clone(),
            })
            .collect()
    }
    /// Store the name and the descriptor of a face; the image itself is not kept.
    /// [`list`](Self::list) gives the identifier of the new sample.
    pub fn enroll(&mut self, name: &str, crop: &GrayImage) -> Result<()> {
        self.store(name, crop, false)
    }
    /// Like [`enroll`](Self::enroll), but also keep the face image on disk as a PNG.
    pub fn enroll_keeping_image(&mut self, name: &str, crop: &GrayImage) -> Result<()> {
        self.store(name, crop, true)
    }
    fn store(&mut self, name: &str, crop: &GrayImage, keep_image: bool) -> Result<()> {
        let name = name.trim();
        if name.is_empty()
            || name.chars().count() > MAX_NAME_CHARS
            || crop.width() == 0
            || crop.height() == 0
            || (keep_image && crop.width().max(crop.height()) > MAX_IMAGE_SIDE)
        {
            return Err(Error::Invalid("face enrollment"));
        }
        self.prepare_root()?;
        if self.folders()?.len() >= MAX_SAMPLES {
            return Err(Error::Invalid(
                "face enrollment: registry is full; remove samples first",
            ));
        }
        let mut bytes = rand::random::<[u8; 16]>();
        bytes[6] = (bytes[6] & 15) | 64;
        bytes[8] = (bytes[8] & 63) | 128;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        // Written aside, then renamed: an interrupted enrollment is never loaded.
        let staging = self.root.join(format!("{STAGING_PREFIX}{id}"));
        create_private_dir(&staging, false)?;
        let descriptor = lbph_descriptor(crop);
        let result = (|| {
            write_private(&staging.join(NAME_FILE), name.as_bytes())?;
            let encoded: Vec<u8> = descriptor
                .iter()
                .flat_map(|v| (*v as f32).to_le_bytes())
                .collect();
            write_private(&staging.join(DESCRIPTOR_FILE), &encoded)?;
            if keep_image {
                let mut png = Cursor::new(vec![]);
                crop.write_to(&mut png, image::ImageFormat::Png)?;
                write_private(&staging.join(IMAGE_FILE), png.get_ref())?;
            }
            std::fs::rename(&staging, self.root.join(&id))?;
            Ok::<_, Error>(())
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_dir_all(staging);
            return Err(e);
        }
        self.samples.push(Sample {
            id,
            name: name.into(),
            descriptor,
        });
        Ok(())
    }
    /// Create the root, or restrict an existing one to its owner, before writing in it.
    fn prepare_root(&self) -> Result<()> {
        if self.root.is_symlink() {
            return Err(Error::Invalid("face registry root: symlink"));
        }
        create_private_dir(&self.root, true)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(&self.root)?.permissions().mode() & 0o077 != 0 {
                // Fails, and nothing is written, if the directory belongs to someone else.
                std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }
    /// Delete one sample. Returns false if there is no sample with this identifier.
    pub fn remove(&mut self, id: &str) -> Result<bool> {
        if !is_id(id) {
            return Err(Error::Invalid("face identifier"));
        }
        let folder = self.root.join(id);
        let found = std::fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir());
        // Forget it first, so that it is not identified even if deletion fails.
        self.samples.retain(|s| s.id != id);
        if found {
            delete_sample(&folder)?;
        }
        Ok(found)
    }
    /// Delete every sample, including interrupted enrollments. Other files are kept.
    ///
    /// The samples are forgotten even if deleting some of them fails.
    pub fn clear(&mut self) -> Result<()> {
        self.samples.clear();
        if !self.root.is_dir() {
            return Ok(());
        }
        let mut failure = None;
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let managed = name
                .to_str()
                .is_some_and(|n| is_id(n.strip_prefix(STAGING_PREFIX).unwrap_or(n)));
            if managed && entry.file_type()?.is_dir() {
                // Go on after an error: delete as much as possible.
                if let Err(e) = delete_sample(&entry.path()) {
                    failure.get_or_insert(e);
                }
            }
        }
        let _ = std::fs::remove_dir(&self.root);
        match failure {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}
fn root_from(configured: Option<OsString>, home: Option<OsString>) -> Result<PathBuf> {
    if let Some(root) = configured.filter(|v| !v.is_empty()) {
        return Ok(root.into());
    }
    home.map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".local/share/cozmo-rs/faces"))
        .ok_or(Error::Invalid(
            "face registry location: set HOME or COZMO_RS_FACE_DIR",
        ))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_home_never_means_the_working_directory() {
        assert!(root_from(None, None).is_err());
        assert!(root_from(Some("".into()), Some("".into())).is_err());
        assert!(root_from(None, Some("relative".into())).is_err());
        assert_eq!(
            root_from(None, Some("/home/x".into())).unwrap(),
            Path::new("/home/x/.local/share/cozmo-rs/faces")
        );
    }

    /// What a process killed right after creation, before any other call, leaves behind.
    #[cfg(unix)]
    #[test]
    fn modes_are_restrictive_as_soon_as_created() {
        use std::os::unix::fs::PermissionsExt;
        let base = crate::audio::TempDir::new().unwrap();
        let dir = base.0.join("a/b");
        create_private_dir(&dir, true).unwrap();
        let file = dir.join("f");
        drop(create_private_file(&file).unwrap());
        for path in [base.0.join("a"), dir, file] {
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{path:?}: {mode:o}");
        }
    }
}
