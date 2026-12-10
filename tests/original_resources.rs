//! Opt-in audit of the user's prepared resources; no proprietary fixture is bundled.
#[test]
#[ignore = "requires COZMO_TEST_RESOURCES pointing at prepared application 3.4.0 assets"]
fn original_animation_and_sound_bank_content() {
    let root = std::env::var("COZMO_TEST_RESOURCES").expect("COZMO_TEST_RESOURCES");
    let library = cozmo::anim::AnimationLibrary::load(&root).unwrap();
    assert_eq!(library.clips.len(), 993);
    assert_eq!(library.groups.len(), 507);
    assert_eq!(library.triggers.len(), 573);
    let banks = cozmo::config::files(cozmo::resources::audio_dir(&root), "bnk").unwrap();
    let hierarchy = cozmo::audiokinetic::Hierarchy::load(banks).unwrap();
    assert!(
        hierarchy.unreadable.is_empty(),
        "{:?}",
        hierarchy.unreadable
    );
}

// Everything below uses synthetic archives and runs by default.

use cozmo::{Error, resources};
use std::{
    io::{Cursor, Write},
    path::{Path, PathBuf},
};
use zip::write::SimpleFileOptions;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("cozmo-archives-{:x}", rand::random::<u64>()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn obb() -> Vec<u8> {
    archive(&[
        ("assets/resources.txt", b"version"),
        ("assets/cozmo_resources/config/cozmo_anim.fbs", b"table T{}"),
        ("assets/cozmo_resources/assets/animations/test.bin", b"bin"),
        (
            "assets/cozmo_resources/sound/AudioAssets/SoundbanksInfo.xml",
            b"<SoundBanksInfo/>",
        ),
    ])
}
/// A PKCS#7 skeleton holding one dummy certificate.
const SIGNATURE_BLOCK: &[u8] = &[
    0x30, 0x0e, 0x06, 0x01, 0x00, 0xa0, 0x09, 0x30, 0x07, 0xa0, 0x05, 0x30, 0x03, 0x02, 0x01, 0x01,
];
fn xapk(dir: &Path, version_code: &str, apk: &[u8]) -> PathBuf {
    let manifest = format!(r#"{{"package_name":"com.anki.cozmo","version_code":{version_code}}}"#);
    let path = dir.join("app.xapk");
    let data = archive(&[
        ("manifest.json", manifest.as_bytes()),
        ("app.apk", apk),
        ("main.1204.com.anki.cozmo.obb", &obb()),
    ]);
    std::fs::write(&path, data).unwrap();
    path
}
fn prepare(source: &Path, dest: &Path) -> cozmo::Result<resources::ResourceManifest> {
    resources::prepare(
        source,
        &resources::PrepareOptions {
            dest: Some(dest.into()),
            force: true,
            allow_other_signer: true,
            ..Default::default()
        },
    )
}

#[test]
fn a_copied_certificate_is_reported_as_unverified() {
    let tmp = Temp::new();
    let mut certificates = vec![];
    for content in [b"original".as_slice(), b"modified"] {
        let apk = archive(&[
            ("AndroidManifest.xml", content),
            ("META-INF/CERT.RSA", SIGNATURE_BLOCK),
        ]);
        let source = xapk(&tmp.0, "1204", &apk);
        let manifest = prepare(&source, &tmp.0.join("assets")).unwrap();
        assert!(!manifest.apk_signature_verified);
        assert!(!manifest.obb_matches_reference);
        assert!(
            manifest
                .warnings
                .iter()
                .any(|w| w.contains("signature not verified"))
        );
        certificates.push(manifest.apk_certificate_sha256.unwrap());
    }
    // The certificate says nothing about the content.
    assert_eq!(certificates[0], certificates[1]);
}

#[test]
fn out_of_range_version_codes_are_rejected() {
    let tmp = Temp::new();
    let apk = archive(&[("AndroidManifest.xml", b"x")]);
    // 1204 + 2^32, also not to be replaced by the version of the OBB file name.
    for code in ["4294968500", "\"4294968500\"", "-1", "1204.5", "true"] {
        let source = xapk(&tmp.0, code, &apk);
        assert!(prepare(&source, &tmp.0.join("assets")).is_err(), "{code}");
    }
}

#[test]
fn old_manifests_still_load() {
    let tmp = Temp::new();
    std::fs::write(
        tmp.0.join(resources::MANIFEST_NAME),
        r#"{"version_name":null,"version_code":1204,"apk_sha256":null,"obb_sha256":"",
        "signer_sha256":"abc","prepared_at":"","tool_version":"","counts":{},
        "tree_sha256":"","format":"cozmo-rs.resources.v1"}"#,
    )
    .unwrap();
    let manifest = resources::load_manifest(&tmp.0).unwrap().unwrap();
    assert_eq!(manifest.apk_certificate_sha256.as_deref(), Some("abc"));
    assert!(!manifest.apk_signature_verified);
}

#[test]
fn oversized_manifest_is_rejected() {
    let tmp = Temp::new();
    std::fs::write(tmp.0.join(resources::MANIFEST_NAME), vec![b' '; 2 << 20]).unwrap();
    assert!(matches!(
        resources::load_manifest(&tmp.0),
        Err(Error::LengthOverflow)
    ));
}

#[test]
fn duplicated_archive_entries_are_rejected() {
    let tmp = Temp::new();
    let mut data = archive(&[
        ("assets/resources.txt", b"a"),
        ("assets/resources.txu", b"b"),
    ]);
    // The writer refuses duplicates, so rename the second entry afterwards.
    let from = b"assets/resources.txu";
    let positions: Vec<_> = (0..data.len() - from.len())
        .filter(|&i| &data[i..i + from.len()] == from)
        .collect();
    assert_eq!(positions.len(), 2);
    for i in positions {
        data[i + from.len() - 1] = b't';
    }
    let source = tmp.0.join("main.1204.com.anki.cozmo.obb");
    std::fs::write(&source, data).unwrap();
    assert!(matches!(
        prepare(&source, &tmp.0.join("assets")),
        Err(Error::Invalid("duplicate archive entry"))
    ));
}

#[test]
fn two_entries_for_one_file_are_rejected() {
    let tmp = Temp::new();
    let source = tmp.0.join("main.1204.com.anki.cozmo.obb");
    let data = archive(&[
        ("assets/resources.txt", b"a"),
        ("assets/cozmo_resources/x", b"a"),
        ("assets/cozmo_resources//x", b"b"),
    ]);
    std::fs::write(&source, data).unwrap();
    assert!(matches!(
        prepare(&source, &tmp.0.join("assets")),
        Err(Error::Invalid("duplicate archive entry"))
    ));
}

#[test]
fn the_audio_archive_may_replace_a_file_of_the_obb() {
    let tmp = Temp::new();
    let audio = archive(&[("SoundbanksInfo.xml", b"<FromAudioArchive/>")]);
    let data = archive(&[
        ("assets/resources.txt", b"version"),
        ("assets/cozmo_resources/config/cozmo_anim.fbs", b"table T{}"),
        ("assets/cozmo_resources/assets/animations/test.bin", b"bin"),
        (
            "assets/cozmo_resources/sound/AudioAssets/SoundbanksInfo.xml",
            b"<SoundBanksInfo/>",
        ),
        ("assets/cozmo_resources/sound/AudioAssets.zip", &audio),
    ]);
    let source = tmp.0.join("main.1204.com.anki.cozmo.obb");
    std::fs::write(&source, data).unwrap();
    let dest = tmp.0.join("assets");
    prepare(&source, &dest).unwrap();
    assert_eq!(
        std::fs::read(resources::audio_dir(&dest).join("SoundbanksInfo.xml")).unwrap(),
        b"<FromAudioArchive/>"
    );
}

#[test]
fn archives_with_too_many_entries_are_rejected() {
    let tmp = Temp::new();
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("assets/resources.txt", SimpleFileOptions::default())
        .unwrap();
    // Setting up a compressor for each empty entry is very slow in debug builds.
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..resources::MAX_ARCHIVE_ENTRIES {
        zip.start_file(format!("e{i}"), stored).unwrap();
    }
    let source = tmp.0.join("main.1204.com.anki.cozmo.obb");
    std::fs::write(&source, zip.finish().unwrap().into_inner()).unwrap();
    assert!(matches!(
        prepare(&source, &tmp.0.join("assets")),
        Err(Error::LengthOverflow)
    ));
}
