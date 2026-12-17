//! Shared parity vectors for the pure freeplay engine (same file as PyCozmo).

use cozmo::freeplay_engine::{
    Decision, EventInput, FreeplayConfig, FreeplayEngine, Observation, ScoringContext,
    score_activities, simple_mood,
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
                other => panic!("unsupported config override {other}"),
            }
        }
    }
    config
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
                    let (scores, consumed) = score_activities(
                        &config,
                        &ScoringContext {
                            now,
                            eligible,
                            current_family: step["current_family"].as_str().map(str::to_string),
                            family_started_at: step["family_started_at"].as_f64(),
                            last_stop,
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
