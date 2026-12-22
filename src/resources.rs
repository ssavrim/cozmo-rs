//! Prepare and verify resources from the user's APK/XAPK/OBB, with bounded extraction.
//!
//! **No package signature is verified.** The only check on an APK is that the certificate
//! embedded in it is Anki's ("certificate present"). That certificate is public and can be
//! copied into a modified APK. The OBB, which holds the resources, is not covered by it at
//! all; compare [`ResourceManifest::obb_matches_reference`] before trusting its content.
use crate::{Error, Result, config};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use zip::ZipArchive;
pub const MANIFEST_FORMAT: &str = "cozmo-rs.resources.v1";
pub const MANIFEST_NAME: &str = "resources-manifest.json";
/// SHA-256 of the certificate of Anki. Finding it in an APK does not authenticate the APK.
pub const ANKI_SIGNER_SHA256: &str =
    "2f2e06275f965972119e72ffd4ac0a11f02a54cb28f21981a87c9499f535535a";
pub const REFERENCE_APK_SHA256: &str =
    "6f9f0a889a4bb1d0bbc89c9fa509adc809d6946f86228fec56b97353585f8544";
pub const REFERENCE_OBB_SHA256: &str =
    "0f86f75fa139bf492558f37a29073b7992f11834256ff636861f5ed184c6caef";
/// Disk budget of one preparation: XAPK members and extracted files together.
pub const MAX_EXTRACTED_BYTES: u64 = 2 << 30;
/// Largest decoded size of a single archive entry.
pub const MAX_ENTRY_BYTES: u64 = 1 << 30;
/// Largest number of entries in an archive.
pub const MAX_ARCHIVE_ENTRIES: usize = 100_000;
const MAX_MANIFEST_BYTES: u64 = 1 << 20;
const MAX_ENGINE_BYTES: u64 = 128 << 20;
const REQUIRED: [&str; 4] = [
    "resources.txt",
    "cozmo_resources/config/cozmo_anim.fbs",
    "cozmo_resources/assets/animations",
    "cozmo_resources/sound/AudioAssets/SoundbanksInfo.xml",
];
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceManifest {
    pub version_name: Option<String>,
    pub version_code: Option<u32>,
    pub apk_sha256: Option<String>,
    pub obb_sha256: String,
    /// SHA-256 of the first certificate found in the APK. It only says that this
    /// certificate is present in the archive, not that it signed the content.
    #[serde(default, alias = "signer_sha256")]
    pub apk_certificate_sha256: Option<String>,
    /// Always false: APK signatures (v1 or v2) are not verified.
    #[serde(default)]
    pub apk_signature_verified: bool,
    /// Whether the OBB, the source of the resources, is byte for byte the reference one.
    #[serde(default)]
    pub obb_matches_reference: bool,
    pub prepared_at: String,
    pub tool_version: String,
    pub counts: BTreeMap<String, usize>,
    pub tree_sha256: String,
    #[serde(default)]
    pub include_firmware: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub format: String,
}
#[derive(Debug, Clone, Default)]
pub struct PrepareOptions {
    pub obb: Option<PathBuf>,
    pub dest: Option<PathBuf>,
    pub force: bool,
    pub include_firmware: bool,
    pub allow_other_version: bool,
    /// Accept an APK in which Anki's certificate is not present. The presence check is
    /// not a signature verification.
    pub allow_other_signer: bool,
}
pub fn resource_root() -> PathBuf {
    std::env::var_os("COZMO_RS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cozmo-rs")
        })
        .join("assets")
}
pub fn audio_dir(root: impl AsRef<Path>) -> PathBuf {
    let dir = root.as_ref().join("cozmo_resources/sound/AudioAssets");
    if dir.is_dir() {
        dir
    } else {
        root.as_ref().join("cozmo_resources/sound")
    }
}
pub fn load_manifest(root: impl AsRef<Path>) -> Result<Option<ResourceManifest>> {
    let path = root.as_ref().join(MANIFEST_NAME);
    if !path.exists() {
        return Ok(None);
    }
    let mut bytes = vec![];
    File::open(path)?
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(Error::LengthOverflow);
    }
    let manifest: ResourceManifest = serde_json::from_slice(&bytes)?;
    if manifest.format != MANIFEST_FORMAT {
        return Err(Error::Invalid("resource manifest format"));
    }
    Ok(Some(manifest))
}
/// Lowercase hexadecimal form of a digest.
pub(crate) fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn sha256_file(path: impl AsRef<Path>) -> Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut b = [0; 65536];
    loop {
        let n = f.read(&mut b)?;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
    }
    Ok(hex(&h.finalize()))
}
fn all_files(root: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    if root.is_symlink() {
        return Err(Error::Invalid("resource symlink"));
    }
    if root.is_dir() {
        for entry in std::fs::read_dir(root)? {
            all_files(&entry?.path(), out)?;
        }
    } else {
        out.push(root.into());
    }
    Ok(())
}
pub fn tree_sha256(root: impl AsRef<Path>) -> Result<String> {
    let root = root.as_ref();
    let mut files = vec![];
    all_files(&root.join("cozmo_resources"), &mut files)?;
    files.sort();
    files.insert(0, root.join("resources.txt"));
    let mut h = Sha256::new();
    for file in files {
        let name = file
            .strip_prefix(root)
            .map_err(|_| Error::Invalid("resource root"))?
            .to_string_lossy()
            .replace('\\', "/");
        h.update(name.as_bytes());
        h.update([0]);
        h.update(sha256_file(file)?.as_bytes());
        h.update(b"\n");
    }
    Ok(hex(&h.finalize()))
}
pub fn counts(root: impl AsRef<Path>) -> Result<BTreeMap<String, usize>> {
    let root = root.as_ref();
    let assets = root.join("cozmo_resources/assets");
    let audio = audio_dir(root);
    let mut out = BTreeMap::new();
    for (name, dir, ext) in [
        ("animations", assets.join("animations"), "bin"),
        ("animation_groups", assets.join("animationGroups"), "json"),
        (
            "face_animation_frames",
            assets.join("faceAnimations"),
            "png",
        ),
        ("sound_banks", audio.clone(), "bnk"),
        ("wem_files", audio, "wem"),
    ] {
        out.insert(
            name.into(),
            if dir.is_dir() {
                config::files(dir, ext)?.len()
            } else {
                0
            },
        );
    }
    for (name, path) in [
        (
            "animation_triggers",
            "animationGroupMaps/AnimationTriggerMap.json",
        ),
        (
            "cube_animation_triggers",
            "cubeAnimationGroupMaps/CubeAnimationTriggerMap.json",
        ),
    ] {
        let n = config::load(assets.join(path))
            .ok()
            .and_then(|v| v["Pairs"].as_array().map(Vec::len))
            .unwrap_or(0);
        out.insert(name.into(), n);
    }
    Ok(out)
}
pub fn verify(root: impl AsRef<Path>) -> Result<Vec<String>> {
    let root = root.as_ref();
    let Some(manifest) = load_manifest(root)? else {
        return Ok(vec!["No resource manifest; prepare resources again".into()]);
    };
    let mut problems = vec![];
    for p in REQUIRED {
        if !root.join(p).exists() {
            problems.push(format!("Missing: {p}"));
        }
    }
    let actual = counts(root)?;
    for (name, n) in &manifest.counts {
        if actual.get(name) != Some(n) {
            problems.push(format!(
                "{name}: {} (manifest: {n})",
                actual.get(name).unwrap_or(&0)
            ));
        }
    }
    if problems.is_empty() && tree_sha256(root)? != manifest.tree_sha256 {
        problems.push("File contents differ from the manifest".into());
    }
    Ok(problems)
}
/// Open an archive, refusing too many entries and entries that share a name.
fn open_archive(path: &Path) -> Result<ZipArchive<File>> {
    let archive = ZipArchive::new(File::open(path)?)?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(Error::LengthOverflow);
    }
    // The zip crate silently keeps only the last of two entries with the same name, so
    // count the records of the central directory ourselves.
    let mut file = BufReader::new(File::open(path)?);
    file.seek(SeekFrom::Start(archive.central_directory_start()))?;
    let mut records = 0;
    let mut header = [0; 46];
    while file.read_exact(&mut header).is_ok() && header.starts_with(b"PK\x01\x02") {
        records += 1;
        if records > MAX_ARCHIVE_ENTRIES {
            return Err(Error::LengthOverflow);
        }
        // Skip the name, the extra field and the comment.
        let skip = [28, 30, 32]
            .iter()
            .map(|&i| i64::from(u16::from_le_bytes([header[i], header[i + 1]])))
            .sum();
        file.seek_relative(skip)?;
    }
    if records != archive.len() {
        return Err(Error::Invalid("duplicate archive entry"));
    }
    Ok(archive)
}
/// Take an entry of `size` decoded bytes from the remaining disk budget.
fn charge(budget: &mut u64, size: u64) -> Result<()> {
    if size > MAX_ENTRY_BYTES {
        return Err(Error::LengthOverflow);
    }
    *budget = budget.checked_sub(size).ok_or(Error::LengthOverflow)?;
    Ok(())
}
/// Write an archive entry of `size` decoded bytes to a file, within the budget.
fn copy_entry(entry: impl Read, size: u64, target: &Path, budget: &mut u64) -> Result<()> {
    charge(budget, size)?;
    let mut out = File::create(target)?;
    if std::io::copy(&mut entry.take(size + 1), &mut out)? != size {
        return Err(Error::Truncated);
    }
    Ok(())
}
fn member<R: Read + Seek>(z: &mut ZipArchive<R>, name: &str, limit: u64) -> Result<Vec<u8>> {
    let mut file = z.by_name(name)?;
    if file.size() > limit {
        return Err(Error::LengthOverflow);
    }
    let mut bytes = vec![];
    (&mut file).take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(Error::LengthOverflow);
    }
    Ok(bytes)
}
fn extract<R: Read + Seek>(
    z: &mut ZipArchive<R>,
    dest: &Path,
    strip_assets: bool,
    firmware: bool,
    budget: &mut u64,
) -> Result<()> {
    // Files written from this archive. One from an earlier archive may be replaced.
    let mut written = HashSet::new();
    for i in 0..z.len() {
        let f = z.by_index(i)?;
        let name = f.name().to_string();
        if strip_assets
            && !(name == "assets/resources.txt" || name.starts_with("assets/cozmo_resources/"))
        {
            continue;
        }
        if strip_assets
            && (name.starts_with("assets/cozmo_resources/tts/")
                || (!firmware && name.starts_with("assets/cozmo_resources/config/engine/firmware")))
        {
            continue;
        }
        if name.split('/').any(|part| part == "..")
            || name.contains('\\')
            || name.starts_with('/')
            || name.as_bytes().get(1) == Some(&b':')
            || f.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
        {
            return Err(Error::Invalid("archive path or symlink"));
        }
        let enclosed = f
            .enclosed_name()
            .ok_or(Error::Invalid("archive path"))?
            .to_path_buf();
        let rel = if strip_assets {
            enclosed
                .strip_prefix("assets")
                .map_err(|_| Error::Invalid("assets path"))?
        } else {
            &enclosed
        };
        let target = dest.join(rel);
        if f.is_dir() {
            std::fs::create_dir_all(target)?;
            continue;
        }
        if !written.insert(target.clone()) {
            return Err(Error::Invalid("duplicate archive entry"));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let size = f.size();
        copy_entry(f, size, &target, budget)?;
    }
    Ok(())
}
fn der(data: &[u8], at: usize) -> Result<(u8, usize, usize)> {
    let tag = *data.get(at).ok_or(Error::Truncated)?;
    let n = *data.get(at + 1).ok_or(Error::Truncated)?;
    let mut pos = at + 2;
    let len = if n & 128 != 0 {
        let count = (n & 127) as usize;
        if count == 0 || count > 4 {
            return Err(Error::Invalid("DER length"));
        }
        let mut size = 0;
        for b in data.get(pos..pos + count).ok_or(Error::Truncated)? {
            size = (size << 8) | *b as usize;
        }
        pos += count;
        size
    } else {
        n as usize
    };
    let end = pos
        .checked_add(len)
        .filter(|n| *n <= data.len())
        .ok_or(Error::Truncated)?;
    Ok((tag, pos, end))
}
/// Certificates listed in a PKCS#7 signature block. Nothing is verified: neither the
/// signature nor what it covers.
pub fn signer_certificates(data: &[u8]) -> Result<Vec<Vec<u8>>> {
    let (tag, start, end) = der(data, 0)?;
    if tag != 0x30 {
        return Err(Error::Invalid("PKCS7"));
    }
    let (_, _, first_end) = der(data, start)?;
    let (tag, content, _) = der(data, first_end)?;
    if tag != 0xa0 {
        return Err(Error::Invalid("SignedData"));
    }
    let (tag, mut pos, signed_end) = der(data, content)?;
    if tag != 0x30 || signed_end > end {
        return Err(Error::Invalid("SignedData sequence"));
    }
    while pos < signed_end {
        let (tag, start, end) = der(data, pos)?;
        if tag == 0xa0 {
            let mut certs = vec![];
            let mut pos = start;
            while pos < end {
                let (_, _, next) = der(data, pos)?;
                if next > end {
                    return Err(Error::Truncated);
                }
                certs.push(data[pos..next].to_vec());
                pos = next;
            }
            return Ok(certs);
        }
        pos = end;
    }
    Ok(vec![])
}
/// SHA-256 of the first certificate present under `META-INF/`. No signature is checked.
fn embedded_certificate<R: Read + Seek>(z: &mut ZipArchive<R>) -> Result<Option<String>> {
    let names: Vec<_> = z
        .file_names()
        .filter(|s| {
            s.starts_with("META-INF/")
                && [".RSA", ".DSA", ".EC"]
                    .iter()
                    .any(|e| s.to_ascii_uppercase().ends_with(e))
        })
        .map(str::to_string)
        .collect();
    for name in names {
        let data = member(z, &name, 16 << 20)?;
        if let Some(cert) = signer_certificates(&data).unwrap_or_default().first() {
            return Ok(Some(hex(&Sha256::digest(cert))));
        }
    }
    Ok(None)
}
/// Version code declared by an XAPK manifest, as a number or a decimal string.
/// A value that does not fit is rejected rather than truncated or replaced.
fn declared_version_code(value: &Value) -> Result<Option<u32>> {
    let code = match value {
        Value::Null => return Ok(None),
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.parse().ok(),
        _ => None,
    };
    code.map(Some)
        .ok_or(Error::Invalid("resource version code"))
}
fn utc_timestamp() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = seconds / 86400 + 719468;
    let era = days / 146097;
    let doe = days - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        seconds % 86400 / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}
/// Extract the resources of an XAPK, APK (with its OBB) or OBB into the destination.
///
/// The version is the one the package declares, and no signature is verified: see the
/// module documentation.
pub fn prepare(source: impl AsRef<Path>, options: &PrepareOptions) -> Result<ResourceManifest> {
    let source = source.as_ref();
    let dest = options.dest.clone().unwrap_or_else(resource_root);
    if dest.exists() && !options.force && std::fs::read_dir(&dest)?.next().is_some() {
        return Err(Error::Invalid("nonempty resource destination; use force"));
    }
    let work = crate::audio::TempDir::new()?;
    let mut zip = open_archive(source)?;
    let mut budget = MAX_EXTRACTED_BYTES;
    let names: Vec<_> = zip.file_names().map(str::to_string).collect();
    let mut apk = None;
    let mut obb = options.obb.clone();
    let mut version_name = None;
    let mut version_code = None;
    if names.iter().any(|n| n == "manifest.json") && names.iter().any(|n| n.ends_with(".obb")) {
        if obb.is_some() {
            return Err(Error::Invalid("XAPK already contains OBB"));
        }
        let manifest: Value =
            serde_json::from_slice(&member(&mut zip, "manifest.json", MAX_MANIFEST_BYTES)?)?;
        if manifest["package_name"] != "com.anki.cozmo" {
            return Err(Error::Invalid("application package"));
        }
        version_code = declared_version_code(&manifest["version_code"])?;
        version_name = manifest["version_name"].as_str().map(str::to_string);
        for (ext, target) in [(".apk", &mut apk), (".obb", &mut obb)] {
            let name = names
                .iter()
                .find(|n| n.ends_with(ext))
                .ok_or(Error::Invalid("XAPK members"))?;
            let path = work.0.join(if ext == ".apk" {
                "app.apk"
            } else {
                Path::new(name)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or(Error::Invalid("OBB member name"))?
            });
            let entry = zip.by_name(name)?;
            let size = entry.size();
            copy_entry(entry, size, &path, &mut budget)?;
            *target = Some(path);
        }
    } else if names.iter().any(|n| n == "AndroidManifest.xml") {
        apk = Some(source.into());
        if obb.is_none() {
            return Err(Error::Invalid("APK requires OBB path"));
        }
    } else if names.iter().any(|n| n == "assets/resources.txt") {
        if obb.is_some() {
            return Err(Error::Invalid("source already is OBB"));
        }
        obb = Some(source.into());
    } else {
        return Err(Error::Invalid("Cozmo archive"));
    }
    let obb = obb.ok_or(Error::Invalid("missing OBB"))?;
    if version_code.is_none() {
        version_code = obb
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|s| s.strip_prefix("main."))
            .and_then(|s| s.strip_suffix(".com.anki.cozmo.obb"))
            .and_then(|s| s.parse().ok());
    }
    let mut warnings = Vec::new();
    if version_code != Some(1204) {
        if !options.allow_other_version {
            return Err(Error::Invalid("resource version; expected 1204"));
        }
        warnings.push("Resource version differs from 1204".into());
    }
    let mut apk_certificate_sha256 = None;
    let mut apk_sha256 = None;
    if let Some(path) = &apk {
        apk_sha256 = Some(sha256_file(path)?);
        apk_certificate_sha256 = embedded_certificate(&mut open_archive(path)?)?;
        if apk_certificate_sha256.as_deref() != Some(ANKI_SIGNER_SHA256) {
            if !options.allow_other_signer {
                return Err(Error::Invalid(
                    "APK certificate: Anki certificate not present",
                ));
            }
            warnings.push("Anki certificate not present in the APK".into());
        }
        warnings.push(
            "APK signature not verified (certificate presence only): content may be modified"
                .into(),
        );
        if apk_sha256.as_deref() != Some(REFERENCE_APK_SHA256) {
            warnings.push("APK differs from reference package".into());
        }
    }
    let obb_sha256 = sha256_file(&obb)?;
    let obb_matches_reference = obb_sha256 == REFERENCE_OBB_SHA256;
    if !obb_matches_reference {
        warnings.push("OBB differs from reference package: resources are unverified".into());
    }
    let parent = dest
        .parent()
        .ok_or(Error::Invalid("resource destination"))?;
    std::fs::create_dir_all(parent)?;
    let staging = parent.join(format!(
        ".cozmo-staging-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    std::fs::create_dir(&staging)?;
    let result = (|| {
        extract(
            &mut open_archive(&obb)?,
            &staging,
            true,
            options.include_firmware,
            &mut budget,
        )?;
        let audio_zip = staging.join("cozmo_resources/sound/AudioAssets.zip");
        if audio_zip.is_file() {
            extract(
                &mut open_archive(&audio_zip)?,
                &staging.join("cozmo_resources/sound/AudioAssets"),
                false,
                false,
                &mut budget,
            )?;
            std::fs::remove_file(audio_zip)?;
        }
        for required in REQUIRED {
            if !staging.join(required).exists() {
                return Err(Error::Detail(format!("Incomplete resources: {required}")));
            }
        }
        if let Some(apk) = &apk {
            let mut z = open_archive(apk)?;
            match member(&mut z, crate::markers::ENGINE_LIBRARY, MAX_ENGINE_BYTES)
                .and_then(|engine| crate::markers::MarkerLibrary::extract(&engine, true))
            {
                Ok(library) => library.save(staging.join(crate::markers::LIBRARY_FILENAME))?,
                Err(e) => warnings.push(format!("Marker library unavailable: {e}")),
            }
        } else {
            warnings.push("Marker library needs the APK".into());
        }
        let manifest = ResourceManifest {
            version_name: version_name
                .or_else(|| (version_code == Some(1204)).then(|| "3.4.0".into())),
            version_code,
            apk_sha256,
            obb_sha256,
            apk_certificate_sha256,
            apk_signature_verified: false,
            obb_matches_reference,
            prepared_at: utc_timestamp(),
            tool_version: env!("CARGO_PKG_VERSION").into(),
            counts: counts(&staging)?,
            tree_sha256: tree_sha256(&staging)?,
            include_firmware: options.include_firmware,
            warnings,
            format: MANIFEST_FORMAT.into(),
        };
        std::fs::write(
            staging.join(MANIFEST_NAME),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        let old = parent.join(format!(
            ".cozmo-old-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let existed = dest.exists();
        if existed {
            std::fs::rename(&dest, &old)?;
        }
        if let Err(e) = std::fs::rename(&staging, &dest) {
            if existed {
                let _ = std::fs::rename(&old, &dest);
            }
            return Err(e.into());
        }
        if existed {
            let _ = std::fs::remove_dir_all(old);
        }
        Ok(manifest)
    })();
    let _ = std::fs::remove_dir_all(staging);
    result
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_written_as_lowercase_hexadecimal() {
        // SHA-256 of "abc" (FIPS 180-2), which has bytes below 0x10.
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn entry_and_total_sizes_are_bounded() {
        let mut budget = MAX_EXTRACTED_BYTES;
        assert!(matches!(
            charge(&mut budget, MAX_ENTRY_BYTES + 1),
            Err(Error::LengthOverflow)
        ));
        charge(&mut budget, MAX_ENTRY_BYTES).unwrap();
        charge(&mut budget, MAX_ENTRY_BYTES).unwrap();
        assert!(matches!(charge(&mut budget, 1), Err(Error::LengthOverflow)));
    }
}
