use cozmo::{anim_audio, audiokinetic, face_registry, markers, mcp_server, resources};
use rand::{SeedableRng, rngs::StdRng};
use serde_json::json;
use std::{io::Write, path::PathBuf};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("cozmo-tests-{:x}", rand::random::<u64>()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[test]
fn marker_library_loads_and_rotated_symbols_are_detected() {
    let lib = markers::MarkerLibrary::load(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/markers.npz"
    ))
    .unwrap();
    assert_eq!(lib.probes.len(), 12);
    let tmp = Temp::new();
    lib.save(tmp.0.join("roundtrip.npz")).unwrap();
    let loaded = markers::MarkerLibrary::load(tmp.0.join("roundtrip.npz")).unwrap();
    assert_eq!(lib.probes, loaded.probes);
    let detector = markers::MarkerDetector::new(lib).unwrap();
    for turn in 0..4 {
        let image = image::open(format!("tests/fixtures/marker_{turn}.png"))
            .unwrap()
            .to_luma8();
        let found = detector.detect(&image);
        assert!(
            found.iter().any(|m| m.marker_type == 2),
            "turn {turn}: {found:?}"
        );
    }
}
#[test]
fn markers_are_detected_in_a_dim_image() {
    let lib = markers::MarkerLibrary::load(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/markers.npz"
    ))
    .unwrap();
    let detector = markers::MarkerDetector::new(lib).unwrap();
    for turn in 0..4 {
        let mut image = image::open(format!("tests/fixtures/marker_{turn}.png"))
            .unwrap()
            .to_luma8();
        // Every pixel below the first fixed threshold.
        for pixel in image.pixels_mut() {
            pixel[0] = 10 + (u32::from(pixel[0]) * 45 / 255) as u8;
        }
        let found = detector.detect(&image);
        assert!(
            found.iter().any(|m| m.marker_type == 2),
            "turn {turn}: {found:?}"
        );
    }
}
#[test]
fn face_detector_finds_the_windows_of_opencv() {
    let detector =
        cozmo::vision::FaceDetector::load("tests/fixtures/haar_dark_middle.xml").unwrap();
    let image = image::open("tests/fixtures/haar_image.png")
        .unwrap()
        .to_luma8();
    let expected: std::collections::BTreeMap<String, Vec<[u32; 4]>> =
        serde_json::from_str(include_str!("fixtures/haar_expected.json")).unwrap();
    for neighbors in [0, 5] {
        let mut found = detector.detect_with(&image, 1.12, neighbors, 24);
        found.sort();
        assert_eq!(found, expected[&neighbors.to_string()], "{neighbors}");
    }
}
#[test]
fn lbph_descriptor_of_flat_areas_matches_opencv() {
    let image = image::open("tests/fixtures/lbph_flat.png")
        .unwrap()
        .to_luma8();
    let expected = include_bytes!("fixtures/lbph_flat_descriptor.bin");
    let actual = face_registry::lbph_descriptor(&image);
    assert_eq!(actual.len() * 4, expected.len());
    for (value, bytes) in actual.iter().zip(expected.chunks_exact(4)) {
        let expected = f64::from(f32::from_le_bytes(bytes.try_into().unwrap()));
        assert!((value - expected).abs() < 0.00001);
    }
}
#[test]
fn lbph_descriptor_matches_opencv() {
    let image = image::open("tests/fixtures/lbph_face.png")
        .unwrap()
        .to_luma8();
    let actual = face_registry::lbph_descriptor(&image);
    let bytes = include_bytes!("fixtures/lbph_descriptor.bin");
    let expected: Vec<_> = bytes
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64)
        .collect();
    assert_eq!(actual.len(), expected.len());
    let largest = actual
        .iter()
        .zip(expected)
        .map(|(a, b)| (a - b).abs())
        .fold(0., f64::max);
    assert!(largest < 0.00001, "largest histogram discrepancy {largest}");
    let tmp = Temp::new();
    let mut registry = face_registry::FaceRegistry::open(&tmp.0).unwrap();
    registry.enroll("Alice", &image).unwrap();
    assert_eq!(registry.identify(&image).as_deref(), Some("Alice"));
    std::fs::write(tmp.0.join("keep.txt"), "other data").unwrap();
    registry.clear().unwrap();
    assert!(tmp.0.join("keep.txt").exists());
    assert!(registry.identify(&image).is_none());
}
#[test]
fn wwise_hierarchy_resolves_shuffle_stop_seek_and_embedded_media() {
    let tmp = Temp::new();
    let bank = tmp.0.join("synthetic.bnk");
    std::fs::write(&bank, include_bytes!("fixtures/synthetic.bnk")).unwrap();
    let h = audiokinetic::Hierarchy::load([bank]).unwrap();
    assert!(h.unreadable.is_empty(), "{:?}", h.unreadable);
    assert_eq!(h.objects.len(), 20);
    let mut resolver = anim_audio::EventResolver::default();
    let mut rng = StdRng::seed_from_u64(2);
    let ids: std::collections::BTreeSet<_> = (0..3)
        .map(|_| resolver.resolve(&h, 1, &mut rng).voices[0].segments[0].source_id)
        .collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(resolver.resolve(&h, 3, &mut rng).stops[0].fade_ms, 100.);
    assert_eq!(resolver.resolve(&h, 5, &mut rng).seeks[0].value, 0.5);
    let store = audiokinetic::MediaStore::new(&tmp.0, h).unwrap();
    assert_eq!(store.read(1003).unwrap(), b"EMBEDDED");
}
fn obb(path: &std::path::Path, unsafe_name: Option<&str>) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for (name, body) in [
        ("assets/resources.txt", "version"),
        ("assets/cozmo_resources/config/cozmo_anim.fbs", "table T{}"),
        ("assets/cozmo_resources/assets/animations/test.bin", "bin"),
        (
            "assets/cozmo_resources/sound/AudioAssets/SoundbanksInfo.xml",
            "<SoundBanksInfo/>",
        ),
        ("assets/cozmo_resources/tts/voice.bin", "excluded"),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    if let Some(name) = unsafe_name {
        zip.start_file(name, options).unwrap();
        zip.write_all(b"bad").unwrap();
    }
    zip.finish().unwrap();
}
#[test]
fn resources_prepare_verify_and_detect_tampering() {
    let tmp = Temp::new();
    let source = tmp.0.join("main.1204.com.anki.cozmo.obb");
    obb(&source, None);
    let dest = tmp.0.join("assets");
    let options = resources::PrepareOptions {
        dest: Some(dest.clone()),
        ..Default::default()
    };
    let manifest = resources::prepare(source, &options).unwrap();
    assert_eq!(manifest.version_code, Some(1204));
    assert!(resources::verify(&dest).unwrap().is_empty());
    assert!(!dest.join("cozmo_resources/tts").exists());
    std::fs::write(dest.join("resources.txt"), "tampered").unwrap();
    assert!(!resources::verify(&dest).unwrap().is_empty());
}
#[test]
fn archive_traversal_is_rejected_without_replacing_existing_resources() {
    let tmp = Temp::new();
    let source = tmp.0.join("main.1204.com.anki.cozmo.obb");
    obb(&source, Some("assets/cozmo_resources/../../escape"));
    let dest = tmp.0.join("assets");
    std::fs::create_dir(&dest).unwrap();
    std::fs::write(dest.join("keep"), "original").unwrap();
    let options = resources::PrepareOptions {
        dest: Some(dest.clone()),
        force: true,
        ..Default::default()
    };
    assert!(resources::prepare(source, &options).is_err());
    assert_eq!(
        std::fs::read_to_string(dest.join("keep")).unwrap(),
        "original"
    );
    assert!(!tmp.0.join("escape").exists());
}
#[test]
fn mcp_negotiation_tool_schemas_and_disconnected_errors() {
    let mut controller = mcp_server::RobotController::new("127.0.0.1:1".into(), false);
    let init=mcp_server::handle(&mut controller,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}})).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let tools = mcp_server::tools();
    assert_eq!(tools["tools"].as_array().unwrap().len(), 16);
    for tool in tools["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
    let result=mcp_server::handle(&mut controller,json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status","arguments":{}}})).unwrap();
    assert_eq!(result["result"]["isError"], true);
    assert!(controller.drive(20., None).is_err());
    assert!(
        mcp_server::handle(
            &mut controller,
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .is_none()
    );
}
#[test]
fn debug_tables_keep_original_messages() {
    assert_eq!(
        cozmo::robot_debug::get_debug_message(7, 3, &[]).as_deref(),
        Some("HeadController: Initializing")
    );
    assert_eq!(
        cozmo::robot_debug::get_debug_message(409, 624, &[0, 17, 34, 51, 68, 85]).as_deref(),
        Some("macaddr.soft_ap: 00:11:22:33:44:55")
    );
}
#[test]
fn xml_parser_preserves_bank_tree_and_empty_nodes() {
    let tree=audiokinetic::InfoNode::parse("<SoundBanksInfo><SoundBanks><SoundBank Id=\"1\"><ShortName>A&amp;B</ShortName><Empty/></SoundBank></SoundBanks></SoundBanksInfo>").unwrap();
    let nodes = tree.descendants("SoundBank");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].child("ShortName").unwrap().text, "A&B");
    assert!(nodes[0].child("Empty").is_some());
}

#[test]
fn animation_audio_mixes_loop_stop_fade_and_encodes_frames() {
    use cozmo::anim::*;
    let tmp = Temp::new();
    let bank = tmp.0.join("synthetic.bnk");
    std::fs::write(&bank, include_bytes!("fixtures/synthetic.bnk")).unwrap();
    std::fs::write(tmp.0.join("1004.wem"), b"1004").unwrap();
    let h = audiokinetic::Hierarchy::load([bank]).unwrap();
    let store = audiokinetic::MediaStore::new(&tmp.0, h).unwrap();
    let mut renderer =
        anim_audio::AnimAudioRenderer::with_decoder(store, Box::new(|_| Ok(vec![4000.; 11160])));
    let clip=AnimClip::from_json(&json!({"Name":"audio-test","keyframes":{"RobotAudioKeyFrame":[{"triggerTime_ms":0,"audioEventId":[2]},{"triggerTime_ms":600,"audioEventId":[3]}],"HeadAngleKeyFrame":[{"triggerTime_ms":1000,"durationTime_ms":0}]}})).unwrap();
    let track = renderer
        .render(&clip, &mut StdRng::seed_from_u64(1))
        .unwrap();
    assert!(track.log.is_empty(), "{:?}", track.log);
    assert_eq!(track.packets.len(), 21);
    assert_eq!(
        track.packets[&0].samples[0],
        cozmo::audio::encode_sample(4000)
    );
    assert!(track.packets.keys().all(|t| *t < 700));
}

#[test]
fn malformed_binary_formats_fail_without_panicking() {
    let bytes = include_bytes!("fixtures/synthetic.bnk");
    for n in (0..bytes.len()).step_by(7) {
        let mut h = audiokinetic::Hierarchy::default();
        let _ = h.add_bytes(&bytes[..n], std::path::Path::new("truncated"));
    }
    let flat = include_bytes!("fixtures/animation_reference.bin");
    for n in (0..flat.len()).step_by(13) {
        let _ = cozmo::flatbuffer::decode(&flat[..n]);
    }
    assert!(resources::signer_certificates(b"\x30\xff").is_err());
}

#[test]
fn xapk_preparation_keeps_the_manifest_version_and_extracts_nested_archives() {
    let tmp = Temp::new();
    let obb_path = tmp.0.join("main.1204.com.anki.cozmo.obb");
    obb(&obb_path, None);
    let mut apk = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    apk.start_file(
        "AndroidManifest.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    apk.write_all(b"synthetic manifest").unwrap();
    let apk = apk.finish().unwrap().into_inner();
    let source = tmp.0.join("app.xapk");
    let mut archive = zip::ZipWriter::new(std::fs::File::create(&source).unwrap());
    for (name, data) in [
        (
            "manifest.json",
            br#"{"package_name":"com.anki.cozmo","version_code":1204,"version_name":"3.4.0"}"#
                .to_vec(),
        ),
        ("app.apk", apk),
        (
            "Android/obb/com.anki.cozmo/main.1204.com.anki.cozmo.obb",
            std::fs::read(obb_path).unwrap(),
        ),
    ] {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(&data).unwrap();
    }
    archive.finish().unwrap();
    let root = tmp.0.join("prepared");
    let manifest = resources::prepare(
        &source,
        &resources::PrepareOptions {
            dest: Some(root.clone()),
            allow_other_signer: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(manifest.version_code, Some(1204));
    assert!(manifest.apk_sha256.is_some());
    assert!(resources::verify(root).unwrap().is_empty());
}
