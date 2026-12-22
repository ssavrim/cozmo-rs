use cozmo::{
    activity::*, anim::*, camera, companion::*, edges::*, emotions::*, needs::*, protocol::*,
};
use rand::{SeedableRng, rngs::StdRng};
use serde_json::{Value, json};
use std::collections::BTreeSet;
#[test]
fn flatbuffers_decode_and_roundtrip() {
    let clips =
        AnimClips::from_flatbuffer(include_bytes!("fixtures/animation_reference.bin")).unwrap();
    assert_eq!(clips.clips[0].name, "synthetic-parity");
    assert_eq!(clips.clips[0].keyframes.len(), 10);
    let encoded = clips.to_flatbuffer().unwrap();
    assert_eq!(
        AnimClips::from_flatbuffer(&encoded).unwrap().to_json(),
        clips.to_json()
    );
}
#[test]
fn preprocessed_tracks_match_reference_packets() {
    let clips =
        AnimClips::from_flatbuffer(include_bytes!("fixtures/animation_reference.bin")).unwrap();
    let allowed: BTreeSet<_> = [
        "HeadAngleKeyFrame",
        "LiftHeightKeyFrame",
        "BodyMotionKeyFrame",
        "BackpackLightsKeyFrame",
        "EventKeyFrame",
        "RecordHeadingKeyFrame",
        "TurnToRecordedHeadingKeyFrame",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let pp = PreprocessedClip::from_clip(
        &clips.clips[0],
        Some(&allowed),
        None,
        &mut StdRng::seed_from_u64(1),
    )
    .unwrap();
    let expected: Value =
        serde_json::from_str(include_str!("fixtures/animation_packets.json")).unwrap();
    assert_eq!(pp.keyframes.len(), expected.as_object().unwrap().len());
    for (at, packets) in pp.keyframes {
        let rows = expected[at.to_string()].as_array().unwrap();
        assert_eq!(rows.len(), packets.len());
        for (p, row) in packets.iter().zip(rows) {
            assert_eq!(p.id.unwrap() as u64, row["id"].as_u64().unwrap());
            let hex: String = p.payload.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex, row["payload"]);
        }
    }
}
#[test]
fn a_turn_to_the_recorded_heading_keeps_its_values_and_defaults() {
    let turn = |data: Value| {
        let clip = AnimClip::from_json(&json!({
            "Name": "turn", "keyframes": {"TurnToRecordedHeadingKeyFrame": [data]}
        }))
        .unwrap();
        let clip =
            PreprocessedClip::from_clip(&clip, None, None, &mut StdRng::seed_from_u64(1)).unwrap();
        clip.keyframes[&0][0]
            .parse::<TurnToRecordedHeading>()
            .unwrap()
    };
    assert_eq!(
        turn(json!({
            "triggerTime_ms": 0, "durationTime_ms": 100, "offset_deg": -30, "speed_degPerSec": 90,
            "accel_degPerSec2": 500, "decel_degPerSec2": 600, "tolerance_deg": 4, "numHalfRevs": 3,
            "useShortestDir": true
        })),
        TurnToRecordedHeading {
            offset_deg: -30,
            speed_deg_per_sec: 90,
            accel_deg_per_sec_2: 500,
            decel_deg_per_sec_2: 600,
            tolerance_deg: 4,
            num_half_revs: 3,
            use_shortest_dir: true,
        }
    );
    let sparse = turn(json!({"triggerTime_ms": 0, "durationTime_ms": 100, "speed_degPerSec": 90}));
    assert_eq!(
        (
            sparse.accel_deg_per_sec_2,
            sparse.decel_deg_per_sec_2,
            sparse.tolerance_deg
        ),
        (1000, 1000, 2)
    );
}
#[test]
fn needs_decay_matches_reference_trace() {
    let main: Value =
        serde_json::from_str(include_str!("fixtures/behavior/needs_config.json")).unwrap();
    let decay: Value =
        serde_json::from_str(include_str!("fixtures/behavior/needs_decay_config.json")).unwrap();
    let action: Value =
        serde_json::from_str(include_str!("fixtures/behavior/needs_action_config.json")).unwrap();
    let config = NeedsConfig::from_json(&main, &decay, &action).unwrap();
    let mut needs = NeedsModel::new(config, 0.);
    let mut rng = StdRng::seed_from_u64(3);
    let trace: Value =
        serde_json::from_str(include_str!("fixtures/behavior/needs_trace.json")).unwrap();
    for row in trace.as_array().unwrap() {
        needs.update(row["now"].as_f64().unwrap(), &mut rng);
        for (i, v) in needs.levels.iter().enumerate() {
            assert!((v - row["levels"][i].as_f64().unwrap()).abs() < 1e-9);
        }
        assert_eq!(
            needs.num_damaged_parts() as u64,
            row["damaged"].as_u64().unwrap()
        );
    }
}
#[test]
fn mood_weakening_and_repetition() {
    let graph =
        DecayGraph::from_json(&json!({"nodes":[{"x":0,"y":1},{"x":10,"y":1},{"x":20,"y":0}]}))
            .unwrap();
    let mut e = EmotionType::new("Happy", graph, DecayGraph::constant(1.), 0.);
    e.add(0.8, 0.);
    e.add(-0.1, 15.);
    assert!((e.value - 0.3).abs() < 1e-9);
    assert_eq!(e.age, 15.);
    e.update(20.);
    assert_eq!(e.value, 0.);
}
#[test]
fn companion_cooldowns_and_safety() {
    let mut brain = CompanionBrain::default();
    brain.start(0.);
    let mut o = Observation {
        now: 12.,
        link_ok: true,
        camera_ok: true,
        ..Default::default()
    };
    assert_eq!(brain.step(&o), Some(Action::Search));
    o.face = true;
    assert_eq!(brain.step(&o), Some(Action::Greet));
    o.now = 20.;
    assert_eq!(brain.step(&o), None);
    o.unsafe_state = true;
    assert_eq!(brain.step(&o), Some(Action::Halt));
    assert!(!brain.enabled);
}
#[test]
fn edge_memory_tracks_floor_lifts_and_origins() {
    let mut table = TableMemory::default();
    for x in (0..=100).step_by(10) {
        table.note_pose(x as f64, 0., 0., 1);
    }
    assert!(table.backup_room(100., 0., 0., 1, 100., 5., 5.) >= 90.);
    table.note_edge(100., 0., 0., 1, 10.);
    assert!(!table.can_turn(100., 0., 1, 10.));
    assert!(table.clear_ahead(0., 0., 0., 1, 10., 300., 10.) < 100.);
    table.observe(100., 0., 0., 1, cozmo::robot::status::IS_PICKED_UP, 11.);
    assert!(table.edges.is_empty());
    table.note_pose(0., 0., 0., 2);
    assert_eq!(table.poses.len(), 1);
}
#[test]
fn camera_drops_gaps_then_recovers() {
    let mut asm = camera::Assembler::default();
    let base = ImageChunk {
        image_id: 1,
        image_encoding: ImageEncoding::RAW_GRAY,
        image_resolution: ImageResolution::VERIFICATION_SNAPSHOT,
        image_chunk_count: 2,
        data: vec![10; 128],
        ..Default::default()
    };
    assert!(asm.push(base.clone()).unwrap().is_none());
    let mut second = base.clone();
    second.chunk_id = 1;
    assert_eq!(
        asm.push(second).unwrap().unwrap().image.dimensions(),
        (16, 16)
    );
    let mut bad = base.clone();
    bad.chunk_id = 1;
    assert!(asm.push(bad).unwrap().is_none());
    assert!(asm.push(base).unwrap().is_none());
}
#[test]
fn camera_takes_the_chunk_count_from_the_last_chunk() {
    let mut asm = camera::Assembler::default();
    let mut chunk = ImageChunk {
        image_id: 1,
        image_encoding: ImageEncoding::RAW_GRAY,
        image_resolution: ImageResolution::VERIFICATION_SNAPSHOT,
        data: vec![10; 64],
        ..Default::default()
    };
    for id in 0..3 {
        chunk.chunk_id = id;
        assert!(asm.push(chunk.clone()).unwrap().is_none());
    }
    chunk.chunk_id = 3;
    chunk.image_chunk_count = 4;
    assert!(asm.push(chunk).unwrap().is_some());
}
#[test]
fn late_ticks_keep_the_frame_rate() {
    let mut controller = cozmo::anim_controller::AnimationController::default();
    controller.enabled = true;
    // A poll every 10 ms during 10 s, as from the client: 30 frames per second.
    for step in 0..1000 {
        controller.tick(100. + step as f64 * 0.01).unwrap();
    }
    assert!(
        (299..=302).contains(&controller.frames_sent),
        "{}",
        controller.frames_sent
    );
    // No burst after a pause.
    controller.tick(200.).unwrap();
    assert!(controller.tick(200.001).unwrap().is_empty());
}
#[test]
fn animation_frames_share_timing_and_wrap_ids() {
    let mut pp = PreprocessedClip::default();
    pp.push(
        0,
        AnimHead {
            duration_ms: 100,
            angle_deg: 1,
        },
    )
    .unwrap();
    pp.push(
        1,
        AnimHead {
            duration_ms: 200,
            angle_deg: 2,
        },
    )
    .unwrap();
    pp.push(
        33,
        AnimLift {
            duration_ms: 100,
            height_mm: 60,
        },
    )
    .unwrap();
    let mut controller = cozmo::anim_controller::AnimationController::default();
    assert_eq!(controller.enqueue(&pp).unwrap(), 1);
    let first = controller.tick(0.).unwrap();
    assert!(first.iter().any(|p| p.id == StartAnimation::ID));
    let frame = controller.tick(1. / 30.).unwrap();
    let heads: Vec<_> = frame
        .iter()
        .filter_map(|p| p.parse::<AnimHead>().ok())
        .collect();
    assert_eq!(heads.len(), 1);
    assert_eq!(heads[0].angle_deg, 2);
    assert!(
        controller
            .tick(2. / 30.)
            .unwrap()
            .iter()
            .any(|p| p.id == AnimLift::ID)
    );
}
#[test]
fn strict_chooser_keeps_running_and_scoring_penalizes() {
    let mut c = SelectionContext {
        runnable: Some(BTreeSet::from(["B".into()])),
        ..Default::default()
    };
    let mut chooser =
        BehaviorChooser::from_json(&json!({"type":"StrictPriority","behaviors":["A","B"]}))
            .unwrap();
    let mut rng = StdRng::seed_from_u64(4);
    assert_eq!(chooser.choose(&c, &mut rng).as_deref(), Some("B"));
    chooser.started("A", 0.);
    assert_eq!(chooser.choose(&c, &mut rng).as_deref(), Some("A"));
    c.runnable = None;
    let mut scored=BehaviorChooser::from_json(&json!({"type":"Scoring","behaviors":[{"behaviorID":"A","scoring":{"flatScore":2,"repetitionPenalty":{"nodes":[{"x":0,"y":0},{"x":10,"y":1}]}}},{"behaviorID":"B","scoring":{"flatScore":1}}]})).unwrap();
    scored.stopped("A", 0., true);
    assert_eq!(scored.choose(&c, &mut rng).as_deref(), Some("B"));
    c.now = 20.;
    assert_eq!(scored.choose(&c, &mut rng).as_deref(), Some("A"));
}
#[test]
fn procedural_expressions_produce_distinct_finite_screens() {
    let neutral = cozmo::procedural_face::ProceduralFace::expression("Neutral").unwrap();
    let happy = cozmo::procedural_face::ProceduralFace::expression("Happiness").unwrap();
    assert!(neutral.screen().iter().any(|v| *v != 0));
    assert_ne!(neutral.screen(), happy.screen());
    assert_eq!(neutral.interpolate(&happy, 5).unwrap().len(), 5);
}

#[test]
fn flatbuffer_writer_accepts_numeric_json_and_rejects_bad_ranges() {
    let good = json!({"clips":[{"Name":"numbers","keyframes":{"LiftHeightKeyFrame":[{"height_mm":50.0}]}}]});
    let decoded = cozmo::flatbuffer::decode(&cozmo::flatbuffer::encode(&good).unwrap()).unwrap();
    assert_eq!(
        decoded["clips"][0]["keyframes"]["LiftHeightKeyFrame"][0]["height_mm"],
        50
    );
    let bad =
        json!({"clips":[{"Name":"bad","keyframes":{"LiftHeightKeyFrame":[{"height_mm":-1}]}}]});
    assert!(cozmo::flatbuffer::encode(&bad).is_err());
}
