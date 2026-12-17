//! Shared parity vectors for the pure freeplay engine (same file as PyCozmo).

use cozmo::freeplay_engine::{
    ActivityGate, ActivitySpec, BehaviorCandidate, Decision, EventInput, FreeplayConfig,
    FreeplayEngine, Observation, ScoreGraph, ScoringContext, choose_priority_behavior,
    choose_scored_behavior, evaluate_behavior_score, score_activities, simple_mood,
};
use serde_json::Value;
use std::collections::BTreeMap;

fn num(value: &Value) -> f64 {
    value.as_f64().unwrap()
}

fn draws(step: &Value) -> Vec<f64> {
    step["draws"]
        .as_array()
        .map(|items| items.iter().map(num).collect())
        .unwrap_or_default()
}

fn config(step: &Value) -> FreeplayConfig {
    let mut config = FreeplayConfig::default();
    if let Some(overrides) = step["config"].as_object() {
        for (key, value) in overrides {
            match key.as_str() {
                "queue_capacity" => config.queue_capacity = value.as_u64().unwrap() as usize,
                "freeplay_first_delay_seconds" => config.freeplay_first_delay_seconds = num(value),
                "repetition_graph" => config.repetition_graph = Some(graph(value)),
                "running_penalty_graph" => config.running_penalty_graph = Some(graph(value)),
                "chooser_bonus_graph" => config.chooser_bonus_graph = Some(graph(value)),
                other => panic!("unsupported config override {other}"),
            }
        }
    }
    config
}

fn graph(value: &Value) -> ScoreGraph {
    ScoreGraph::new(
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|point| (num(&point[0]), num(&point[1])))
            .collect(),
    )
    .unwrap()
}

fn event_input(value: &Value) -> EventInput {
    let mut offered = EventInput::new(
        value["kind"].as_str().unwrap(),
        value["rank"].as_i64().unwrap(),
    );
    offered.situation = value["situation"].as_str().map(str::to_string);
    offered.source = value["source"].as_str().unwrap_or_default().into();
    offered.cooldown_seconds = value["cooldown_seconds"].as_f64().unwrap_or(0.);
    offered.probability = value["probability"].as_f64().unwrap_or(1.);
    offered.wheels = value["wheels"].as_bool().unwrap_or(false);
    offered.family = value["family"].as_str().map(str::to_string);
    offered.ttl_seconds = value["ttl_seconds"].as_f64();
    offered.merge_key = value["merge_key"].as_str().map(str::to_string);
    offered.merge_window_seconds = value["merge_window_seconds"].as_f64().unwrap_or(0.);
    offered.hold_seconds = value["hold_seconds"].as_f64().unwrap_or(0.);
    offered
}

fn check(engine: &FreeplayEngine, decision: &Decision, expect: &Value, context: &str) {
    if let Some(transitions) = expect["transitions"].as_array() {
        let actual: Vec<Value> = decision
            .transitions
            .iter()
            .map(|t| {
                serde_json::json!([
                    t.event_id,
                    t.state,
                    t.reason.as_deref().map(Value::from).unwrap_or(Value::Null)
                ])
            })
            .collect();
        assert_eq!(&actual, transitions, "{context}: transitions");
    }
    if !expect["event_id"].is_null() || expect.get("event_id").is_some() {
        assert_eq!(
            decision.event.as_ref().map(|event| event.id),
            expect["event_id"].as_u64(),
            "{context}: event_id"
        );
    }
    if let Some(kind) = expect["event_kind"].as_str() {
        assert_eq!(decision.event.as_ref().unwrap().kind, kind, "{context}");
    }
    if let Some(situation) = expect["event_situation"].as_str() {
        assert_eq!(
            decision.event.as_ref().unwrap().situation,
            situation,
            "{context}"
        );
    }
    if let Some(family) = expect["event_family"].as_str() {
        assert_eq!(
            decision.event.as_ref().unwrap().family.as_deref(),
            Some(family),
            "{context}"
        );
    }
    if let Some(consumed) = expect["draws_consumed"].as_u64() {
        assert_eq!(decision.draws_consumed as u64, consumed, "{context}");
    }
    if let Some(blocks) = expect["media_blocks"].as_bool() {
        assert_eq!(decision.media_blocks, Some(blocks), "{context}");
    }
    if let Some(mood) = expect["mood"].as_str() {
        assert_eq!(decision.mood.as_deref(), Some(mood), "{context}");
    }
    if let Some(scores) = expect["scores"].as_array() {
        assert_eq!(decision.scores.len(), scores.len(), "{context}: scores");
        for ((name, score), expected) in decision.scores.iter().zip(scores) {
            assert_eq!(name, expected[0].as_str().unwrap(), "{context}");
            assert!(
                (score - num(&expected[1])).abs() <= 1e-9,
                "{context}: score {name} {score} != {}",
                num(&expected[1])
            );
        }
    }
    if let Some(pending) = expect["pending"].as_array() {
        let actual: Vec<u64> = engine.pending().iter().map(|event| event.id).collect();
        let expected: Vec<u64> = pending.iter().map(|id| id.as_u64().unwrap()).collect();
        assert_eq!(actual, expected, "{context}: pending");
    }
    if expect.get("active").is_some() {
        assert_eq!(
            engine.active().map(|event| event.id),
            expect["active"].as_u64(),
            "{context}: active"
        );
    }
    if expect.get("reserved").is_some() {
        assert_eq!(
            engine.reserved().map(|event| event.id),
            expect["reserved"].as_u64(),
            "{context}: reserved"
        );
    }
    if let Some(boredom) = expect["boredom"].as_u64() {
        assert_eq!(u64::from(engine.boredom()), boredom, "{context}");
    }
}

#[test]
fn shared_vectors() {
    let data: Value =
        serde_json::from_str(include_str!("fixtures/freeplay_engine_vectors.json")).unwrap();
    assert_eq!(data["version"], 1);
    for scenario in data["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let config = config(scenario);
        let mut engine = FreeplayEngine::new(num(&scenario["start"]), config.clone()).unwrap();
        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let context = format!("{name} step {index}");
            let now = num(&step["now"]);
            let decision = match step["op"].as_str().unwrap() {
                "receive" => engine
                    .receive(now, &event_input(&step["event"]), &draws(step))
                    .unwrap(),
                "reserve" => engine
                    .reserve(
                        now,
                        step["wheels_available"].as_bool().unwrap_or(true),
                        step["busy"].as_bool().unwrap_or(false),
                        step["media_busy"].as_bool().unwrap_or(false),
                        &step["not_ready_kinds"]
                            .as_array()
                            .map(|items| {
                                items
                                    .iter()
                                    .map(|item| item.as_str().unwrap().to_string())
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default(),
                    )
                    .unwrap(),
                "admit" => engine
                    .admit(
                        now,
                        step["id"].as_u64().unwrap(),
                        step["ends_at"].as_f64(),
                        step["media_watchdog"].as_bool().unwrap_or(true),
                    )
                    .unwrap(),
                "advance" => engine
                    .advance(now, step["media_busy"].as_bool().unwrap_or(false))
                    .unwrap(),
                "requeue" => engine
                    .requeue(
                        now,
                        step["id"].as_u64().unwrap(),
                        step["reason"].as_str().unwrap(),
                    )
                    .unwrap(),
                "cancel" => engine
                    .cancel(now, step["reason"].as_str().unwrap())
                    .unwrap(),
                "interacted" => engine.interacted(now).unwrap(),
                "change_family" => engine.change_family(now).unwrap(),
                "background" => {
                    let observation = &step["observation"];
                    let mut needs_brackets = BTreeMap::new();
                    if let Some(brackets) = observation["needs_brackets"].as_object() {
                        for (need, bracket) in brackets {
                            needs_brackets
                                .insert(need.clone(), bracket.as_str().unwrap().to_string());
                        }
                    }
                    engine
                        .background(
                            now,
                            &Observation {
                                face: observation["face"].as_bool().unwrap_or(false),
                                cube: observation["cube"].as_bool().unwrap_or(false),
                                media_busy: observation["media_busy"].as_bool().unwrap_or(false),
                                unavailable_families: observation["unavailable_families"]
                                    .as_array()
                                    .map(|items| {
                                        items
                                            .iter()
                                            .map(|item| item.as_str().unwrap().to_string())
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                needs_brackets,
                                happy: observation["happy"].as_f64().unwrap_or(0.),
                                confident: observation["confident"].as_f64().unwrap_or(0.),
                            },
                            &draws(step),
                        )
                        .unwrap()
                }
                "score" => {
                    let eligible: Vec<String> = step["eligible"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|item| item.as_str().unwrap().to_string())
                        .collect();
                    let mut last_stop = BTreeMap::new();
                    if let Some(stops) = step["last_stop"].as_object() {
                        for (family, at) in stops {
                            last_stop.insert(family.clone(), num(at));
                        }
                    }
                    let mut last_stop_clean = BTreeMap::new();
                    if let Some(flags) = step["last_stop_clean"].as_object() {
                        for (family, clean) in flags {
                            last_stop_clean.insert(family.clone(), clean.as_bool().unwrap());
                        }
                    }
                    let mut accumulated_bonuses = BTreeMap::new();
                    if let Some(bonuses) = step["accumulated_bonuses"].as_object() {
                        for (family, bonus) in bonuses {
                            accumulated_bonuses.insert(family.clone(), num(bonus));
                        }
                    }
                    let (scores, consumed) = score_activities(
                        &config,
                        &ScoringContext {
                            now,
                            eligible,
                            current_family: step["current_family"].as_str().map(str::to_string),
                            family_started_at: step["family_started_at"].as_f64(),
                            last_stop,
                            last_stop_clean,
                            accumulated_bonuses,
                            mood: step["mood"].as_str().unwrap_or("Default").into(),
                        },
                        &draws(step),
                    )
                    .unwrap();
                    Decision {
                        scores,
                        draws_consumed: consumed,
                        ..Decision::default()
                    }
                }
                other => panic!("unknown op {other} in {name}"),
            };
            check(&engine, &decision, &step["expect"], &context);
        }
    }
}

#[test]
fn simple_mood_thresholds_straddle_boundaries() {
    assert_eq!(simple_mood(0.34, 0.), "Happy");
    assert_eq!(simple_mood(0.33, 0.), "Default");
    assert_eq!(simple_mood(-0.34, 0.), "Sad");
    assert_eq!(simple_mood(0.9, -0.30), "Sad");
    assert_eq!(simple_mood(0., -0.29), "Default");
}

#[test]
fn probability_draw_is_required_and_validated() {
    let mut engine = FreeplayEngine::new(0., FreeplayConfig::default()).unwrap();
    let mut offered = EventInput::new("hiccup", 20);
    offered.probability = 0.15;
    assert!(engine.receive(0., &offered, &[]).is_err());
    assert!(engine.receive(0., &offered, &[1.]).is_err());
    assert!(engine.pending().is_empty());
}

#[test]
fn cooldown_commits_only_at_admission() {
    let mut engine = FreeplayEngine::new(0., FreeplayConfig::default()).unwrap();
    let mut offered = EventInput::new("face", 40);
    offered.cooldown_seconds = 45.;
    engine.receive(0., &offered, &[]).unwrap();
    let reserved = engine.reserve(0., true, false, false, &[]).unwrap();
    assert!(engine.cooldowns().is_empty());
    engine
        .requeue(0.1, reserved.event.as_ref().unwrap().id, "playback_blocked")
        .unwrap();
    assert!(engine.cooldowns().is_empty());
    engine.reserve(1., true, false, false, &[]).unwrap();
    engine
        .admit(1., reserved.event.as_ref().unwrap().id, Some(2.), true)
        .unwrap();
    assert_eq!(engine.cooldowns().get("face:"), Some(&46.));
}

#[test]
fn missing_background_draws_never_lose_transitions() {
    let mut engine = FreeplayEngine::new(0., FreeplayConfig::default()).unwrap();
    let mut offered = EventInput::new("face", 40);
    offered.ttl_seconds = Some(4.);
    engine.receive(0., &offered, &[]).unwrap();
    let observation = Observation {
        face: true,
        ..Observation::default()
    };
    assert!(engine.background(5., &observation, &[]).is_err());
    let drained = engine.drain_transitions();
    assert_eq!(drained.len(), 1);
    assert_eq!(
        (
            drained[0].event_id,
            drained[0].state.as_str(),
            drained[0].reason.as_deref()
        ),
        (1, "expired", Some("expired"))
    );
    assert!(engine.drain_transitions().is_empty());
}

fn candidate(value: &Value) -> BehaviorCandidate {
    let mut candidate = BehaviorCandidate::new(value["id"].as_i64().unwrap());
    candidate.name = value["name"].as_str().unwrap_or_default().into();
    candidate.constant_score = value["constant_score"].as_f64().unwrap_or(0.);
    candidate.mood_score = value["mood_score"].as_f64();
    candidate.running_score = value["running_score"].as_f64();
    candidate.accumulated_bonus = value["accumulated_bonus"].as_f64().unwrap_or(0.);
    candidate.running = value["running"].as_bool().unwrap_or(false);
    candidate.base_runnable = value["base_runnable"].as_bool().unwrap_or(true);
    candidate.condition_runnable = value["condition_runnable"].as_bool().unwrap_or(true);
    candidate.started_at = value["started_at"].as_f64();
    candidate.last_stopped_at = value["last_stopped_at"].as_f64();
    candidate.stopped_cleanly = value["stopped_cleanly"].as_bool().unwrap_or(false);
    candidate.repetition_penalty_enabled = value["repetition_penalty_enabled"]
        .as_bool()
        .unwrap_or(true);
    candidate.running_penalty_enabled = value["running_penalty_enabled"].as_bool().unwrap_or(true);
    if !value["repetition_graph"].is_null() {
        candidate.repetition_graph = graph(&value["repetition_graph"]);
    }
    if !value["running_graph"].is_null() {
        candidate.running_graph = graph(&value["running_graph"]);
    }
    candidate.cooldown_until = value["cooldown_until"].as_f64();
    candidate
}

#[test]
fn shared_formula_vectors() {
    let data: Value =
        serde_json::from_str(include_str!("fixtures/freeplay_engine_vectors.json")).unwrap();
    for case in data["formula_vectors"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let now = num(&case["now"]);
        let candidates: Vec<BehaviorCandidate> = case["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(candidate)
            .collect();
        let draws: Vec<f64> = case["draws"].as_array().unwrap().iter().map(num).collect();
        let decision =
            choose_scored_behavior(&candidates, now, &graph(&case["bonus_graph"]), &draws).unwrap();
        let expect = &case["expect"];
        assert_eq!(decision.winner_id, expect["winner_id"].as_i64(), "{name}");
        assert_eq!(
            decision.draws_consumed as u64,
            expect["draws_consumed"].as_u64().unwrap(),
            "{name}"
        );
        assert_eq!(
            decision.multiple_running,
            expect["multiple_running"].as_bool().unwrap(),
            "{name}"
        );
        let adjusted = expect["adjusted_scores"].as_array().unwrap();
        assert_eq!(decision.adjusted_scores.len(), adjusted.len(), "{name}");
        for ((id, score), expected) in decision.adjusted_scores.iter().zip(adjusted) {
            assert_eq!(*id, expected[0].as_i64().unwrap(), "{name}");
            assert!((score - num(&expected[1])).abs() <= 1e-9, "{name}: {score}");
        }
        for (candidate, expected) in candidates
            .iter()
            .zip(expect["raw_scores"].as_array().unwrap())
        {
            assert_eq!(candidate.id, expected[0].as_i64().unwrap(), "{name}");
            let raw = evaluate_behavior_score(candidate, now).unwrap();
            assert!((raw - num(&expected[1])).abs() <= 1e-9, "{name}: {raw}");
        }
        assert_eq!(
            choose_priority_behavior(&candidates, now),
            expect["priority_winner_id"].as_i64(),
            "{name}"
        );
    }
}

#[test]
fn shared_activity_vectors() {
    let data: Value =
        serde_json::from_str(include_str!("fixtures/freeplay_engine_vectors.json")).unwrap();
    for case in data["activity_vectors"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let spec = &case["spec"];
        let gate_spec = ActivitySpec {
            cooldown_base_seconds: num(&spec["cooldown_base_seconds"]),
            cooldown_span_seconds: num(&spec["cooldown_span_seconds"]),
            mood_threshold: num(&spec["mood_threshold"]),
            can_finish_after_seconds: num(&spec["can_finish_after_seconds"]),
            must_finish_after_seconds: spec["must_finish_after_seconds"]
                .as_f64()
                .unwrap_or(f64::INFINITY),
            start_in_cooldown: spec["start_in_cooldown"].as_bool().unwrap_or(false),
        };
        let create_draws: Vec<f64> = case["create_draws"]
            .as_array()
            .unwrap()
            .iter()
            .map(num)
            .collect();
        let mut gate =
            ActivityGate::new(num(&case["create_now"]), gate_spec, &create_draws).unwrap();
        assert_eq!(
            gate.cooldown_until(),
            case["expect_create"]["cooldown_until"].as_f64(),
            "{name}"
        );
        assert_eq!(
            gate.draws_consumed() as u64,
            case["expect_create"]["draws_consumed"].as_u64().unwrap(),
            "{name}"
        );
        for step in case["steps"].as_array().unwrap() {
            let now = num(&step["now"]);
            let expect = &step["expect"];
            match step["op"].as_str().unwrap() {
                "wants_to_start" => {
                    let draws: Vec<f64> =
                        step["draws"].as_array().unwrap().iter().map(num).collect();
                    let (wants, consumed) = gate
                        .wants_to_start(now, num(&step["mood"]), &draws)
                        .unwrap();
                    assert_eq!(wants, expect["wants"].as_bool().unwrap(), "{name}");
                    assert_eq!(
                        consumed as u64,
                        expect["draws_consumed"].as_u64().unwrap(),
                        "{name}"
                    );
                    assert_eq!(
                        gate.cooldown_until(),
                        expect["cooldown_until"].as_f64(),
                        "{name}"
                    );
                }
                "start" => {
                    gate.start(now).unwrap();
                    assert_eq!(gate.started_at(), expect["started_at"].as_f64(), "{name}");
                }
                "finish" => {
                    gate.finish(now).unwrap();
                    assert_eq!(gate.started_at(), expect["started_at"].as_f64(), "{name}");
                }
                "can_finish" => assert_eq!(
                    gate.can_finish(now),
                    expect["value"].as_bool().unwrap(),
                    "{name}"
                ),
                "must_finish" => assert_eq!(
                    gate.must_finish(now),
                    expect["value"].as_bool().unwrap(),
                    "{name}"
                ),
                other => panic!("unknown op {other} in {name}"),
            }
        }
    }
}

#[test]
fn graph_and_chooser_validation() {
    assert!(ScoreGraph::new(vec![]).is_err());
    assert!(ScoreGraph::new(vec![(1., 0.5), (1., 0.6)]).is_err());
    let mut first = BehaviorCandidate::new(1);
    first.constant_score = 1.;
    let mut duplicate = BehaviorCandidate::new(1);
    duplicate.constant_score = 2.;
    assert!(
        choose_scored_behavior(
            &[first.clone(), duplicate],
            0.,
            &ScoreGraph::constant(0.),
            &[0., 0.]
        )
        .is_err()
    );
    assert!(choose_scored_behavior(&[first], 0., &ScoreGraph::constant(0.), &[]).is_err());
    assert!(
        ActivityGate::new(
            0.,
            ActivitySpec {
                start_in_cooldown: true,
                ..ActivitySpec::default()
            },
            &[]
        )
        .is_err()
    );
    let mut gate = ActivityGate::new(0., ActivitySpec::default(), &[]).unwrap();
    assert!(gate.wants_to_start(0., 0., &[]).is_err());
}

#[test]
fn accumulated_bonus_resets_when_the_family_ends() {
    let mut engine = FreeplayEngine::new(0., FreeplayConfig::default()).unwrap();
    assert!(engine.increase_score_while_acting(0.5).is_err());
    engine
        .background(4., &Observation::default(), &[0., 0., 0., 0.])
        .unwrap();
    let reserved = engine.reserve(4., true, false, false, &[]).unwrap();
    let event = reserved.event.unwrap();
    assert!(event.family.is_some());
    engine.admit(4., event.id, Some(5.), true).unwrap();
    engine.increase_score_while_acting(0.3).unwrap();
    engine.increase_score_while_acting(0.2).unwrap();
    assert!((engine.running_bonus() - 0.5).abs() <= 1e-9);
    engine.finish(5., None).unwrap();
    assert!((engine.running_bonus() - 0.5).abs() <= 1e-9); // next choice
    engine
        .background(7., &Observation::default(), &[0.])
        .unwrap();
    let reserved = engine.reserve(7., true, false, false, &[]).unwrap();
    let event = reserved.event.unwrap();
    engine.admit(7., event.id, Some(8.), true).unwrap();
    assert_eq!(engine.running_bonus(), 0.); // new action starts clean
    engine.increase_score_while_acting(0.4).unwrap();
    engine.change_family(7.).unwrap();
    assert_eq!(engine.running_bonus(), 0.);
}

#[test]
fn current_family_without_start_is_running_and_nan_consumes_no_draw() {
    use cozmo::freeplay_engine::ActivityFamily;
    let family = |id: &str, flat_score: f64| ActivityFamily {
        id: id.into(),
        flat_score,
        min_seconds: 3.,
        max_seconds: 9.,
        routes: vec!["alone".into()],
        wheels: false,
    };
    let config = FreeplayConfig {
        families: vec![
            family("idle", 1.),
            family("social", 1.2),
            family("broken_score", f64::NAN),
        ],
        ..FreeplayConfig::default()
    };
    let (scores, consumed) = score_activities(
        &config,
        &ScoringContext {
            now: 10.,
            eligible: vec!["idle".into(), "social".into(), "broken_score".into()],
            current_family: Some("idle".into()),
            family_started_at: None,
            last_stop: BTreeMap::from([("idle".to_string(), 9.9)]),
            last_stop_clean: BTreeMap::new(),
            accumulated_bonuses: BTreeMap::new(),
            mood: "Default".into(),
        },
        &[0.],
    )
    .unwrap();
    // Running with no start: unit penalty, bonus graph at 0 (0.2), +0.1,
    // no draw; the NaN family is ignored without a draw either.
    assert_eq!(scores.len(), 2);
    assert_eq!(scores[0].0, "idle");
    assert!((scores[0].1 - 1.3).abs() <= 1e-9);
    assert_eq!(scores[1], ("social".to_string(), 1.2));
    assert_eq!(consumed, 1);
}
