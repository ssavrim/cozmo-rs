//! Hostile or broken input: decoded sizes are bounded and non-finite values are refused.
use cozmo::{
    Error,
    anim::{AnimClip, AnimClips, PreprocessedClip},
    anim_audio::{AnimAudioRenderer, EventResolver},
    anim_controller::AnimationController,
    audiokinetic::{Hierarchy, MediaStore, Node},
    config, flatbuffer, markers,
    needs::NeedsConfig,
    procedural_face::ProceduralFace,
    sensors::{Orientation, try_detect_orientation},
    vision::FaceDetector,
};
use rand::{SeedableRng, rngs::StdRng};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("cozmo-limits-{:x}", rand::random::<u64>()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Append a FlatBuffers table after its table of field offsets, and return its position.
fn table(data: &mut Vec<u8>, fields: &[u16]) -> usize {
    let vtable = data.len();
    let size = 4 + 4 * fields.iter().filter(|f| **f != 0).count() as u16;
    for n in [4 + 2 * fields.len() as u16, size]
        .iter()
        .chain(fields.iter())
    {
        data.extend_from_slice(&n.to_le_bytes());
    }
    let at = data.len();
    data.extend_from_slice(&((at - vtable) as i32).to_le_bytes());
    data.resize(at + size as usize, 0);
    at
}
fn point(data: &mut [u8], at: usize, target: usize) {
    data[at..at + 4].copy_from_slice(&((target - at) as u32).to_le_bytes());
}
/// Append a vector of `count` offsets, to be pointed at one table.
fn vector(data: &mut Vec<u8>, count: usize) -> usize {
    let at = data.len();
    data.extend_from_slice(&(count as u32).to_le_bytes());
    data.resize(at + 4 + 4 * count, 0);
    at
}

#[test]
fn aliased_flatbuffer_tables_exhaust_the_budget() {
    const COUNT: usize = 2000;
    let mut data = vec![0; 4];
    let root = table(&mut data, &[4]);
    point(&mut data, 0, root);
    let clips = vector(&mut data, COUNT);
    point(&mut data, root + 4, clips);
    let clip = table(&mut data, &[0, 4]);
    for i in 0..COUNT {
        point(&mut data, clips + 4 + 4 * i, clip);
    }
    let tracks = table(&mut data, &[0, 0, 4]);
    point(&mut data, clip + 4, tracks);
    let heads = vector(&mut data, COUNT);
    point(&mut data, tracks + 4, heads);
    let head = table(&mut data, &[]);
    for i in 0..COUNT {
        point(&mut data, heads + 4 + 4 * i, head);
    }
    assert!(data.len() < 17_000);
    assert!(matches!(
        flatbuffer::decode(&data),
        Err(Error::LengthOverflow)
    ));
    assert!(AnimClips::from_flatbuffer(&data).is_err());
}

fn head_clip(times: &[u32]) -> cozmo::Result<AnimClip> {
    let frames: Vec<_> = times
        .iter()
        .map(|t| json!({"triggerTime_ms": t, "durationTime_ms": 0}))
        .collect();
    AnimClip::from_json(&json!({"Name": "c", "keyframes": {"HeadAngleKeyFrame": frames}}))
}

#[test]
fn clip_duration_is_capped_well_above_long_animations() {
    assert!(matches!(
        head_clip(&[0, u32::MAX]),
        Err(Error::LengthOverflow)
    ));
    let clip = head_clip(&[0, 60_000]).unwrap();
    let clip =
        PreprocessedClip::from_clip(&clip, None, None, &mut StdRng::seed_from_u64(1)).unwrap();
    AnimationController::default().enqueue(&clip).unwrap();
}

#[test]
fn integer_extremes_in_animation_json_do_not_overflow() {
    let clip = AnimClip::from_json(&json!({"Name": "c", "keyframes": {
        "HeadAngleKeyFrame": [
            {"angle_deg": i64::MAX, "angleVariability_deg": i64::MAX},
            {"triggerTime_ms": 100, "angle_deg": i64::MIN, "angleVariability_deg": i64::MAX}],
        "LiftHeightKeyFrame": [
            {"height_mm": i64::MAX, "heightVariability_mm": i64::MAX},
            {"triggerTime_ms": 100, "height_mm": i64::MIN, "heightVariability_mm": i64::MAX}],
        "BodyMotionKeyFrame": [{"radius_mm": "STRAIGHT", "speed": i64::MIN}]
    }}))
    .unwrap();
    for seed in 0..20 {
        PreprocessedClip::from_clip(&clip, None, None, &mut StdRng::seed_from_u64(seed)).unwrap();
    }
}

/// An event (ID 1) that plays `target`.
fn play_event(target: u32) -> Hierarchy {
    let mut h = Hierarchy::default();
    h.objects.insert(
        1,
        Node {
            id: 1,
            kind: 4,
            action_ids: vec![2],
            ..Default::default()
        },
    );
    h.objects.insert(
        2,
        Node {
            id: 2,
            kind: 3,
            action_type: 4,
            target_id: target,
            ..Default::default()
        },
    );
    h
}
/// Eight containers of one kind, each holding the next one twenty times, above one sound.
fn dag(kind: u8, loop_count: u16) -> Hierarchy {
    let mut h = play_event(10);
    for id in 10..17 {
        h.objects.insert(
            id,
            Node {
                id,
                kind,
                loop_count,
                children: vec![id + 1; 20],
                ..Default::default()
            },
        );
    }
    h.objects.insert(
        17,
        Node {
            id: 17,
            kind: 2,
            source_id: 100,
            ..Default::default()
        },
    );
    h
}

#[test]
fn wwise_dags_are_truncated_with_a_note() {
    // A blend container plays all its children; a sequence repeats up to 65535 times.
    for (kind, loops) in [(9, 1), (5, u16::MAX)] {
        let h = dag(kind, loops);
        let resolved = EventResolver::default().resolve(&h, 1, &mut StdRng::seed_from_u64(1));
        let segments: usize = resolved.voices.iter().map(|v| v.segments.len()).sum();
        assert!(segments <= 4096, "{segments}");
        assert!(
            resolved.notes.iter().any(|n| n.contains("truncated")),
            "{kind} {loops}: {:?}",
            resolved.notes
        );
    }
}

#[test]
fn rendering_many_events_shares_one_budget() {
    let tmp = Temp::new();
    tmp.file("100.wem", b"sound");
    let store = MediaStore::new(&tmp.0, dag(9, 1)).unwrap();
    let mut renderer = AnimAudioRenderer::with_decoder(store, Box::new(|_| Ok(vec![1.; 100])));
    let frames: Vec<_> = (0..1000)
        .map(|i| json!({"triggerTime_ms": i, "audioEventId": [1]}))
        .collect();
    let clip =
        AnimClip::from_json(&json!({"Name": "c", "keyframes": {"RobotAudioKeyFrame": frames}}))
            .unwrap();
    let track = renderer
        .render(&clip, &mut StdRng::seed_from_u64(1))
        .unwrap();
    assert_eq!(
        track.log.iter().filter(|n| n.contains("truncated")).count(),
        1,
    );
}

/// A bank with an event (ID 1) and a seek action (ID 2) with these bounds.
fn seek_bank(min: f32, max: f32) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, tag: &[u8], body: &[u8]) {
        out.extend_from_slice(tag);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    let mut action = 2u32.to_le_bytes().to_vec();
    action.extend_from_slice(&(30u16 << 8).to_le_bytes());
    action.extend_from_slice(&7u32.to_le_bytes());
    action.extend_from_slice(&[0, 0, 0, 1]);
    for value in [0.5, min, max] {
        action.extend_from_slice(&f32::to_le_bytes(value));
    }
    action.push(0);
    action.extend_from_slice(&0u32.to_le_bytes());
    let mut event = 1u32.to_le_bytes().to_vec();
    event.extend_from_slice(&1u32.to_le_bytes());
    event.extend_from_slice(&2u32.to_le_bytes());
    let mut hirc = 2u32.to_le_bytes().to_vec();
    chunk_object(&mut hirc, 4, &event);
    chunk_object(&mut hirc, 3, &action);
    fn chunk_object(out: &mut Vec<u8>, kind: u8, body: &[u8]) {
        out.push(kind);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    let mut header = vec![];
    for n in [120u32, 1, 0, 0] {
        header.extend_from_slice(&n.to_le_bytes());
    }
    let mut bank = vec![];
    chunk(&mut bank, b"BKHD", &header);
    chunk(&mut bank, b"HIRC", &hirc);
    bank
}

#[test]
fn non_finite_wwise_seeks_are_rejected() {
    let load = |min, max| {
        let mut h = Hierarchy::default();
        h.add_bytes(&seek_bank(min, max), Path::new("seek.bnk"))
            .unwrap();
        h
    };
    let mut rng = StdRng::seed_from_u64(1);
    let valid = load(0., 0.);
    assert!(valid.unreadable.is_empty(), "{:?}", valid.unreadable);
    assert_eq!(
        EventResolver::default()
            .resolve(&valid, 1, &mut rng)
            .seeks
            .len(),
        1
    );
    for (min, max) in [(f32::NAN, 0.), (0., f32::INFINITY), (f32::NEG_INFINITY, 0.)] {
        let h = load(min, max);
        assert!(h.unreadable.contains_key(&2), "{min} {max}");
        let resolved = EventResolver::default().resolve(&h, 1, &mut rng);
        assert!(resolved.seeks.is_empty());
    }
    // A hierarchy built by hand does not panic either.
    let mut h = load(0., 0.);
    let action = h.objects.get_mut(&2).unwrap();
    action.seek_min = f32::NAN;
    action.ranges.insert(0x0f, (f64::NAN, f64::INFINITY));
    EventResolver::default().resolve(&h, 1, &mut rng);
}

fn needs(action: Value) -> cozmo::Result<NeedsConfig> {
    let parse = |text| serde_json::from_str::<Value>(text).unwrap();
    NeedsConfig::from_json(
        &parse(include_str!("fixtures/behavior/needs_config.json")),
        &parse(include_str!("fixtures/behavior/needs_decay_config.json")),
        &json!({"actionDeltas": [action]}),
    )
}

#[test]
fn needs_ranges_that_would_panic_are_rejected() {
    assert!(needs(json!({"actionId": "a", "repairRange": 0.1})).is_ok());
    for action in [
        json!({"actionId": "a", "repairRange": -1}),
        json!({"actionId": "a", "repairRange": 1e308}),
        json!({"actionId": "a", "playDelta": 1e308}),
        json!({"actionId": "a", "energyDelta": "much"}),
        json!({"actionId": "a", "cooldownSecs": -1}),
    ] {
        assert!(needs(action.clone()).is_err(), "{action}");
    }
    let mut config = needs(json!({"actionId": "a"})).unwrap();
    config.actions.get_mut("a").unwrap().ranges = [-1., f64::NAN, f64::MAX];
    config.maximum = f64::NAN;
    let mut model = cozmo::needs::NeedsModel::new(config, 0.);
    let mut rng = StdRng::seed_from_u64(1);
    assert!(model.apply_action("a", false, 1., &mut rng));
    assert!(!model.apply_action("a", false, f64::NAN, &mut rng));
}

#[test]
fn haar_cascades_must_be_complete_and_finite() {
    let good = include_str!("fixtures/haar_dark_middle.xml");
    let tmp = Temp::new();
    let load = |text: String| FaceDetector::load(tmp.file("cascade.xml", text.as_bytes()));
    let with = |from: &str, to: &str| {
        assert!(good.contains(from), "{from}");
        load(good.replacen(from, to, 1))
    };
    assert!(load(good.into()).is_ok());
    for (from, to) in [
        ("<leafValues>1. 0.", "<leafValues>NaN"),
        ("<leafValues>1. 0.", "<leafValues>"),
        ("<stageThreshold>0.5", "<stageThreshold>NaN"),
        ("<stageThreshold>0.5", "<stageThreshold>1e300"),
        ("0 -1 0 -0.2", "0 -1 0 inf"),
        ("0 -1 0 -0.2", "0 -1 0.5 -0.2"),
        ("0 -1 0 -0.2", "0 -1 9 -0.2"),
        ("0 0 20 20 -1.", "0 0 20.5 20 -1."),
        ("0 0 20 20 -1.", "0 0 0 20 -1."),
        ("0 0 20 20 -1.", "0 0 20 20 NaN"),
    ] {
        assert!(with(from, to).is_err(), "{to}");
    }
    let start = good.find("<stages>").unwrap();
    let end = good.find("</stages>").unwrap();
    let empty = format!("{}<stages>{}", &good[..start], &good[end..]);
    assert!(load(empty).is_err());
    // The most negative child index is a missing leaf, not an overflow.
    let detector = with("0 -1 0 -0.2", "-2147483648 -2147483648 0 -0.2").unwrap();
    let image = image::open("tests/fixtures/haar_image.png")
        .unwrap()
        .to_luma8();
    assert!(detector.detect_with(&image, 1.12, 0, 24).is_empty());
}

#[test]
fn marker_libraries_and_poses_reject_non_finite_values() {
    let library = markers::MarkerLibrary::load("tests/fixtures/markers.npz").unwrap();
    let mut broken = library.clone();
    broken.centers_x[0] = f32::NAN;
    assert!(broken.validate().is_err());
    let mut broken = library.clone();
    broken.offsets_y[0] = f32::INFINITY;
    assert!(broken.validate().is_err());
    let label = library.labels[0] as usize;
    let mut broken = library.clone();
    broken.corner_orders[label] = [0, 0, 0, 0];
    assert!(broken.validate().is_err());

    let corners = [[10., 10.], [10., 50.], [50., 10.], [50., 50.]];
    let marker = |corners| markers::Marker {
        marker_type: 2,
        corners,
        orientation: 0.,
        distance: 0,
    };
    let matrix = [[290., 0., 160.], [0., 290., 120.], [0., 0., 1.]];
    assert!(markers::estimate_marker_pose(&marker(corners), None, matrix).is_ok());
    let mut bad = corners;
    bad[2][0] = f64::NAN;
    assert!(markers::homography_from_corners(bad).is_err());
    assert!(markers::estimate_marker_pose(&marker(bad), None, matrix).is_err());
    let mut bad_matrix = matrix;
    bad_matrix[0][2] = f64::NAN;
    assert!(markers::estimate_marker_pose(&marker(corners), None, bad_matrix).is_err());
    assert!(
        markers::estimate_marker_pose(&marker(corners), Some([f64::NAN, 20.]), matrix).is_err()
    );
}

#[test]
fn non_finite_readings_give_no_orientation() {
    let upright = Orientation::Upright;
    assert_eq!(
        try_detect_orientation([0., 0., 9800.], 0., None, upright),
        Some(upright)
    );
    for (accel, head, pitch) in [
        ([f64::NAN, 0., 9800.], 0., None),
        ([0., f64::INFINITY, 0.], 0., None),
        ([0., 0., 9800.], f64::NAN, None),
        ([0., 0., 9800.], 0., Some(f64::NAN)),
    ] {
        assert_eq!(try_detect_orientation(accel, head, pitch, upright), None);
    }
}

#[test]
fn non_finite_faces_stay_dark() {
    assert!(ProceduralFace::default().render().contains(&1));
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for i in 0..43 {
            let mut face = ProceduralFace::default();
            face.params[i] = value;
            assert!(!face.render().contains(&1), "parameter {i} = {value}");
        }
    }
    // Finite but absurd values do not light the whole screen either.
    for i in 0..43 {
        for value in [f64::MAX, f64::MIN] {
            let mut face = ProceduralFace::default();
            face.params[i] = value;
            assert!(face.render().contains(&0), "parameter {i} = {value}");
        }
    }
}

#[test]
fn oversized_files_are_rejected_before_they_are_read() {
    let tmp = Temp::new();
    // Sparse files: nothing is written to the disk.
    let sparse = |name, size| {
        let path = tmp.0.join(name);
        std::fs::File::create(&path).unwrap().set_len(size).unwrap();
        path
    };
    let large = 1 << 30;
    assert!(matches!(
        config::load(sparse("a.json", large)),
        Err(Error::LengthOverflow)
    ));
    assert!(matches!(
        AnimClips::load(sparse("a.bin", large)),
        Err(Error::LengthOverflow)
    ));
    assert!(matches!(
        Hierarchy::default().add_bank(sparse("a.bnk", large)),
        Err(Error::LengthOverflow)
    ));
    assert!(matches!(
        cozmo::audiokinetic::load_soundbanksinfo(sparse("a.xml", large)),
        Err(Error::LengthOverflow)
    ));
    assert!(matches!(
        FaceDetector::load(sparse("cascade.xml", large)),
        Err(Error::LengthOverflow)
    ));
    sparse("5.wem", large);
    let store = MediaStore::new(&tmp.0, Hierarchy::default()).unwrap();
    assert!(matches!(store.read(5), Err(Error::LengthOverflow)));
}

#[test]
fn a_capture_interface_cannot_be_an_option() {
    assert!(matches!(
        cozmo::capture::capture_live("-w/tmp/x", 1., "true"),
        Err(Error::Invalid("capture arguments"))
    ));
}

#[test]
fn xml_entities_stay_part_of_their_text_and_attributes() {
    let root = cozmo::audiokinetic::InfoNode::parse(
        "<a>\n  <b name=\"R&amp;D &#233;\">  salt &amp; pepper &lt;&#x41;&gt;  </b>\n</a>",
    )
    .unwrap();
    let b = root.descendants("b")[0];
    assert_eq!(b.text, "salt & pepper <A>");
    assert_eq!(b.attributes["name"], "R&D é");
    assert_eq!(root.descendants("a")[0].text, "");
    assert!(cozmo::audiokinetic::InfoNode::parse("<a>&unknown;</a>").is_err());
}
