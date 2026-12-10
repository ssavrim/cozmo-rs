//! Guards on the reference data of this directory, and tests of small pure functions.
//!
//! Cargo builds this file as the `fixtures` test target: `cargo test --test fixtures`.
use cozmo::{
    Error, Frame, FrameType,
    camera::{self, Assembler},
    capture::read_pcap,
    config,
    cube_lights::{CubeLightManager, CubeLightPlayer, LightAnimation, LightPattern},
    filter::Filter,
    lights::Color,
    protocol::{ImageChunk, ImageEncoding, ImageResolution},
    util,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

/// Messages of the firmware protocol. Change it together with `protocol/schema.json`.
const MESSAGES: usize = 156;

#[test]
fn every_message_has_one_default_and_one_sample_encoding() {
    let schema: Value =
        serde_json::from_str(include_str!("../../protocol/schema.json")).expect("schema");
    let mut expected = BTreeMap::new();
    for packet in schema["packets"].as_array().expect("packets") {
        let name = packet["name"].as_str().expect("message name");
        for label in ["default", "sample"] {
            assert!(
                expected.insert((name, label), 0).is_none(),
                "{name} is declared twice"
            );
        }
    }
    assert_eq!(expected.len(), 2 * MESSAGES);

    for (number, line) in include_str!("packets.tsv").lines().enumerate() {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(fields.len(), 6, "packets.tsv line {}", number + 1);
        let count = expected
            .get_mut(&(fields[0], fields[1]))
            .unwrap_or_else(|| panic!("packets.tsv line {}: unknown entry", number + 1));
        *count += 1;
    }
    let wrong: Vec<_> = expected.iter().filter(|(_, count)| **count != 1).collect();
    assert!(wrong.is_empty(), "missing or repeated encodings: {wrong:?}");
}

#[test]
fn every_fixture_is_listed_in_the_provenance_manifest() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let manifest = include_str!("README.md");
    let mut pending = vec![root.clone()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let name = path.strip_prefix(&root).unwrap().to_str().unwrap();
            let name = name.replace('\\', "/");
            if name != "README.md" && name != "main.rs" {
                assert!(
                    manifest.contains(&format!("`{name}`")),
                    "{name} is not described in tests/fixtures/README.md"
                );
            }
        }
    }
}

/// A classic PCAP file holding the given link-layer packets, one second apart.
fn pcap(little: bool, nanos: bool, link: u32, packets: &[Vec<u8>]) -> Vec<u8> {
    let word = |v: u32| {
        if little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    };
    let magic: u32 = if nanos { 0xa1b2_3c4d } else { 0xa1b2_c3d4 };
    let mut out = word(magic).to_vec();
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&word(link));
    for (i, packet) in packets.iter().enumerate() {
        let fraction = if nanos { 500_000_000 } else { 500_000 };
        for value in [i as u32, fraction, packet.len() as u32, packet.len() as u32] {
            out.extend_from_slice(&word(value));
        }
        out.extend_from_slice(packet);
    }
    out
}

/// An IPv4 packet carrying `payload` over UDP.
fn udp(payload: &[u8]) -> Vec<u8> {
    let mut ip = vec![0; 28];
    ip[0] = 0x45;
    ip[9] = 17;
    ip[24..26].copy_from_slice(&(payload.len() as u16 + 8).to_be_bytes());
    ip.extend_from_slice(payload);
    ip
}

#[test]
fn capture_reads_both_byte_orders_and_time_resolutions() {
    let reset = Frame::reset().to_bytes().unwrap();
    for little in [false, true] {
        for nanos in [false, true] {
            let data = pcap(little, nanos, 101, &[udp(&reset), udp(&reset)]);
            let frames = read_pcap(&data).unwrap();
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0].frame.kind, FrameType::Reset);
            assert!((frames[0].timestamp - 0.5).abs() < 1e-9);
            assert!((frames[1].timestamp - 1.5).abs() < 1e-9);
        }
    }
}

#[test]
fn capture_unwraps_ethernet_vlan_and_linux_cooked_headers() {
    let ip = udp(&Frame::reset().to_bytes().unwrap());
    let with_header = |mut header: Vec<u8>| {
        header.extend_from_slice(&ip);
        header
    };
    let mut ethernet = vec![0; 12];
    ethernet.extend_from_slice(&[8, 0]);
    let mut vlan = vec![0; 12];
    vlan.extend_from_slice(&[0x81, 0, 0, 1, 8, 0]);
    let mut cooked = vec![0; 14];
    cooked.extend_from_slice(&[8, 0]);
    for (link, header) in [(1, ethernet), (1, vlan), (113, cooked)] {
        let frames = read_pcap(&pcap(true, false, link, &[with_header(header)])).unwrap();
        assert_eq!(frames.len(), 1, "link type {link}");
    }
}

#[test]
fn capture_skips_unrelated_traffic() {
    let reset = Frame::reset().to_bytes().unwrap();
    let mut tcp = udp(&reset);
    tcp[9] = 6;
    let mut fragment = udp(&reset);
    fragment[6] = 0x20;
    let mut cut = udp(&reset);
    cut.pop();
    let packets = [tcp, fragment, cut, udp(b"not a Cozmo frame"), vec![0; 3]];
    assert!(
        read_pcap(&pcap(true, false, 101, &packets))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn capture_rejects_malformed_files() {
    let good = pcap(
        true,
        false,
        101,
        &[udp(&Frame::reset().to_bytes().unwrap())],
    );
    assert!(matches!(read_pcap(&good[..10]), Err(Error::Truncated)));
    assert!(matches!(
        read_pcap(&good[..good.len() - 1]),
        Err(Error::Truncated)
    ));
    assert!(matches!(read_pcap(&good[..30]), Err(Error::Truncated)));
    assert!(matches!(read_pcap(&[0; 24]), Err(Error::Invalid(_))));
    assert!(read_pcap(&pcap(true, false, 999, &[vec![0; 40]])).is_err());
}

#[test]
fn json_line_comments_are_removed() {
    let text = "// header\n{\n  \"a\": 1, // one\n  \"b\": 2\n} // no final newline";
    assert_eq!(config::parse(text).unwrap(), json!({"a": 1, "b": 2}));
}

#[test]
fn json_strings_keep_their_slashes() {
    let text = r#"{"url": "http://x//y", "quote": "\"//", "backslash": "\\"} // "end""#;
    assert_eq!(
        config::parse(text).unwrap(),
        json!({"url": "http://x//y", "quote": "\"//", "backslash": "\\"})
    );
}

#[test]
fn json_other_comment_forms_stay_errors() {
    for text in ["{/* block */}", "{} / /", "{\"a\": // 1}"] {
        assert!(config::parse(text).is_err(), "{text}");
    }
}

fn pattern_json(duration_ms: u32, name: &str, can_be_overridden: bool) -> Value {
    let red = json!([255, 0, 0, 255]);
    let off = json!([0, 0, 0, 0]);
    json!({
        "pattern": {
            "onColors": [red, red, red, red],
            "offColors": [off, off, off, off],
            "onPeriod_ms": [300, 300, 300, 300],
            "offPeriod_ms": [300, 300, 300, 300],
            "transitionOnPeriod_ms": [0, 0, 0, 0],
            "transitionOffPeriod_ms": [0, 0, 0, 0],
            "offset": [0, 0, 0, 0],
            "rotationPeriod_ms": 0
        },
        "duration_ms": duration_ms,
        "canBeOverridden": can_be_overridden,
        "patternDebugName": name
    })
}

fn animation(name: &str, durations: &[u32], can_be_overridden: bool) -> LightAnimation {
    LightAnimation {
        name: name.into(),
        patterns: durations
            .iter()
            .map(|d| {
                LightPattern::from_json(&pattern_json(*d, name, can_be_overridden), name).unwrap()
            })
            .collect(),
    }
}

#[test]
fn cube_light_patterns_are_parsed_and_validated() {
    let entry = pattern_json(500, "blink", false);
    let pattern = LightPattern::from_json(&entry, "unused").unwrap();
    assert_eq!(pattern.name, "blink");
    assert_eq!(pattern.duration_ms, 500);
    assert!(!pattern.can_be_overridden);
    assert_eq!(pattern.on_colors[3], Color::RED);
    assert_eq!(pattern.states().0[0].on_color, Color::RED.encode(false));

    for (key, bad) in [
        ("onColors", json!([[255, 0, 0, 255]])),
        (
            "offColors",
            json!([[256, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]]),
        ),
        ("onPeriod_ms", json!([1, 2, 3])),
        ("offset", json!([0, 0, 0, 3_000_000_000u32])),
        ("rotationPeriod_ms", json!("fast")),
    ] {
        let mut entry = pattern_json(500, "bad", true);
        entry["pattern"][key] = bad;
        assert!(LightPattern::from_json(&entry, "bad").is_err(), "{key}");
    }
}

#[test]
fn cube_light_animations_resume_the_one_they_interrupted() {
    let mut player = CubeLightPlayer::default();
    assert!(player.play(animation("empty", &[], true), 0.).is_none());
    assert!(player.play(animation("base", &[0], true), 0.).is_some());
    assert!(
        player
            .play(animation("flash", &[100, 200], true), 1.)
            .is_some()
    );
    assert!(player.update(1.05).is_none());
    assert!(player.update(1.2).is_some());
    assert_eq!(player.current().unwrap().name, "flash");
    assert!(player.update(1.5).is_some());
    assert_eq!(player.current().unwrap().name, "base");
    assert_eq!(player.completed, ["flash"]);
    // A pattern without a duration never ends by itself.
    assert!(player.update(1000.).is_none());
    assert!(player.stop().is_none());
    assert!(player.current().is_none());
}

#[test]
fn cube_light_manager_targets_connected_cubes() {
    let mut manager = CubeLightManager::default();
    manager
        .animations
        .insert("locked".into(), animation("locked", &[100], false));
    manager.triggers.insert("Event".into(), "locked".into());
    assert!(manager.play("Event", None, 0.).is_empty());
    manager.connected(1, true);
    manager.connected(2, true);
    assert_eq!(manager.play("Event", Some(2), 0.).len(), 1);
    // Cube 2 is busy with an animation that cannot be overridden.
    let started = manager.play("locked", None, 0.);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].0, 1);
    assert!(manager.play("unknown", None, 0.).is_empty());
    manager.connected(1, false);
    assert_eq!(manager.players.len(), 1);
}

#[test]
fn minimized_jpeg_gets_a_header_stuffing_and_an_end_marker() {
    // The first byte is the color flag; trailing 0xff bytes are padding.
    let jpeg = camera::minimized_to_jpeg(&[0, 1, 0xff, 2, 0xff, 0xff], 320, 240, false).unwrap();
    assert_eq!(jpeg[..2], [0xff, 0xd8]);
    assert_eq!(jpeg[0x5e..0x62], [0, 240, 1, 64]);
    assert!(jpeg.ends_with(&[1, 0xff, 0, 2, 0xff, 0xd9]));
}

#[test]
fn minimized_jpeg_rejects_impossible_input() {
    for (data, width, height) in [
        (&[][..], 40, 30),
        (&[0, 1][..], 0, 30),
        (&[0, 1][..], 40, 0),
        (&[0, 1][..], 65536, 30),
    ] {
        assert!(camera::minimized_to_jpeg(data, width, height, false).is_err());
    }
}

#[test]
fn minimized_gray_camera_frame_is_decoded() {
    // 40x30 pixels are 20 blocks. With the Huffman tables of the header, "001010" is a
    // block without any difference from mid gray; four of them fill three bytes.
    let mut data = vec![0];
    data.extend([0x28, 0xa2, 0x8a].repeat(5));
    let frame = Assembler::default()
        .push(ImageChunk {
            image_id: 7,
            image_encoding: ImageEncoding::JPEG_MINIMIZED_GRAY,
            image_resolution: ImageResolution(1),
            image_chunk_count: 1,
            data,
            ..Default::default()
        })
        .unwrap()
        .expect("a complete frame");
    assert_eq!(frame.image_id, 7);
    assert_eq!(frame.image.dimensions(), (40, 30));
    assert!(frame.image.pixels().all(|p| p.0 == [128, 128, 128]));
}

#[test]
fn filter_denies_first_then_restricts_to_the_allowed_ids() {
    // `filter` returns true for the identifiers to leave out.
    let mut filter = Filter::default();
    assert!(!filter.filter(1));
    filter.deny_ids([1]);
    assert!(filter.filter(1));
    assert!(!filter.filter(2));
    filter.allow_ids([1, 3]);
    assert!(filter.filter(1));
    assert!(filter.filter(2));
    assert!(!filter.filter(3));
}

#[test]
fn hexadecimal_text_round_trips_and_rejects_garbage() {
    assert_eq!(util::hex_dump(&[0, 15, 255]), "00:0f:ff");
    assert_eq!(util::hex_load("00:0f ff").unwrap(), [0, 15, 255]);
    for text in ["0", "zz", "é0"] {
        assert!(util::hex_load(text).is_err(), "{text}");
    }
}

#[test]
fn units_and_poses_follow_their_definitions() {
    use util::{Angle, Distance, Pose, Vector3};
    assert!((Angle::degrees(180.).0 - std::f64::consts::PI).abs() < 1e-12);
    assert_eq!(Distance::inches(1.), Distance::mm(25.4));
    let robot = Pose::new(10., 0., 0., Angle::degrees(90.), 1);
    let ahead = robot.define_pose_relative_this(Pose::new(5., 0., 0., Angle::radians(0.), 1));
    let Vector3 { x, y, .. } = ahead.position;
    assert!((x - 10.).abs() < 1e-9 && (y - 5.).abs() < 1e-9);
    assert!((ahead.rotation.angle_z().as_degrees() - 90.).abs() < 1e-9);
    let mut lost = robot;
    lost.invalidate();
    assert!(!lost.is_comparable(robot));
    assert!(util::FpsTimer::new(0).is_err());
}
