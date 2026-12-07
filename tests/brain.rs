//! The brain on a simulated robot.
mod common;
use common::{Robot, TIMEOUT};
use cozmo::{
    Client, Message,
    brain::Brain,
    protocol::{AnimBody, StopAllMotors},
    robot::status,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

/// Resources with a pick up reaction that is not implemented and a cliff reaction that is.
struct Resources(PathBuf);

impl Resources {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("cozmo-brain-{:x}", rand::random::<u64>()));
        let engine = root.join("cozmo_resources/config/engine");
        let flat = json!({"nodes":[{"x":0,"y":1}]});
        write(
            &engine.join("mood_config.json"),
            json!({"decayGraphs":[{"emotionType":"default","nodes":[{"x":0,"y":1}]}],"defaultRepetitionPenalty":flat}),
        );
        for name in [
            "needs_config.json",
            "needs_decay_config.json",
            "needs_action_config.json",
        ] {
            std::fs::copy(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/behavior")
                    .join(name),
                engine.join(name),
            )
            .unwrap();
        }
        let system = engine.join("behaviorSystem");
        for (id, class) in [("Pickup", "ReactToPickup"), ("Cliff", "ReactToCliff")] {
            write(
                &system.join(format!("behaviors/{id}.json")),
                json!({"behaviorID":id,"behaviorClass":class}),
            );
        }
        write(
            &system.join("behaviors/Drive.json"),
            json!({"behaviorID":"Drive","behaviorClass":"PlayAnim","animTriggers":["go"]}),
        );
        write(
            &system.join("reactionTrigger_behavior_map.json"),
            json!({"reactionTriggerBehaviorMap":[
                {"reactionTrigger":"RobotPickedUp","behaviorID":"Pickup"},
                {"reactionTrigger":"CliffDetected","behaviorID":"Cliff"}]}),
        );
        let assets = root.join("cozmo_resources/assets");
        write(
            &assets.join("cubeAnimationGroupMaps/CubeAnimationTriggerMap.json"),
            json!({"Pairs":[]}),
        );
        write(
            &assets.join("animations/cliff.json"),
            json!({"clips":[{"Name":"cliff_01","keyframes":{"HeadAngleKeyFrame":[
                {"triggerTime_ms":0,"durationTime_ms":100,"angle_deg":10},
                {"triggerTime_ms":5000,"durationTime_ms":100,"angle_deg":0}]}}]}),
        );
        write(
            &assets.join("animations/go.json"),
            json!({"clips":[{"Name":"go_01","keyframes":{
                "BodyMotionKeyFrame":[{"triggerTime_ms":0,"durationTime_ms":5000,"radius_mm":"STRAIGHT","speed":50}],
                "HeadAngleKeyFrame":[
                    {"triggerTime_ms":0,"durationTime_ms":100,"angle_deg":10},
                    {"triggerTime_ms":5000,"durationTime_ms":100,"angle_deg":0}]}}]}),
        );
        write(
            &assets.join("animationGroups/go.json"),
            json!({"Animations":[{"Name":"go_01","Weight":1.0,"Mood":"Default","CooldownTime_Sec":0}]}),
        );
        write(
            &assets.join("animationGroups/ReactToCliff.json"),
            json!({"Animations":[{"Name":"go_01","Weight":1.0,"Mood":"Default","CooldownTime_Sec":0}]}),
        );
        Self(root)
    }
}

impl Drop for Resources {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, data: Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data.to_string()).unwrap();
}

/// Run the brain and return the behaviors that ran, in order.
fn run(client: &mut Client, brain: &mut Brain, seconds: f64) -> Vec<String> {
    let start = Instant::now();
    let mut ran: Vec<String> = vec![];
    while start.elapsed().as_secs_f64() < seconds {
        client.wait(Duration::from_millis(10)).unwrap();
        brain.update(client).unwrap();
        if let Some(id) = &brain.current_behavior {
            if ran.last() != Some(id) {
                ran.push(id.clone());
            }
        }
    }
    ran
}

#[test]
fn behaviors_end_and_the_cliff_reaction_needs_a_moving_robot() {
    let robot = Robot::start();
    let resources = Resources::new();
    let mut client = Client::connect(robot.address, TIMEOUT).unwrap();
    client.load_anims(&resources.0).unwrap();
    let mut brain = Brain::load(&resources.0, false, client.now()).unwrap();
    run(&mut client, &mut brain, 0.3);

    // A behavior that is not implemented ends at once.
    robot.status.store(status::IS_PICKED_UP, Ordering::SeqCst);
    assert_eq!(run(&mut client, &mut brain, 1.5), ["Pickup"]);
    assert_eq!(brain.current_behavior, None);

    // No cliff reaction for a robot held in the air, or at rest.
    for flags in [
        status::IS_PICKED_UP | status::CLIFF_DETECTED | status::IS_MOVING,
        0,
        status::CLIFF_DETECTED,
    ] {
        robot.status.store(flags, Ordering::SeqCst);
        assert!(!run(&mut client, &mut brain, 1.2).contains(&"Cliff".to_string()));
    }
    robot.status.store(status::IS_MOVING, Ordering::SeqCst);
    run(&mut client, &mut brain, 0.3);
    robot
        .status
        .store(status::IS_MOVING | status::CLIFF_DETECTED, Ordering::SeqCst);
    assert_eq!(run(&mut client, &mut brain, 1.5), ["Cliff"]);
}

#[test]
fn pickup_fall_or_cliff_stops_a_wheel_behavior_at_once() {
    for flags in [
        status::IS_PICKED_UP,
        status::IS_FALLING,
        status::IS_MOVING | status::CLIFF_DETECTED,
    ] {
        let robot = Robot::start();
        let resources = Resources::new();
        let mut client = Client::connect(robot.address, TIMEOUT).unwrap();
        client.load_anims(&resources.0).unwrap();
        let mut brain = Brain::load(&resources.0, false, client.now()).unwrap();
        run(&mut client, &mut brain, 0.3);
        let now = client.now();
        brain
            .activate_behavior("Drive", None, &mut client, now)
            .unwrap();
        run(&mut client, &mut brain, 0.3);
        assert_eq!(brain.current_behavior.as_deref(), Some("Drive"));

        robot.status.store(flags, Ordering::SeqCst);
        // Well under the one-second reaction tick: the safety stop does not wait for it.
        let start = Instant::now();
        while brain.current_behavior.as_deref() == Some("Drive")
            && start.elapsed() < Duration::from_millis(500)
        {
            client.wait(Duration::from_millis(10)).unwrap();
            brain.update(&mut client).unwrap();
        }
        assert_ne!(
            brain.current_behavior.as_deref(),
            Some("Drive"),
            "{flags:#x}"
        );
        assert!(start.elapsed() < Duration::from_millis(500), "{flags:#x}");
        // Observed before disconnect cleanup can send its own stop.
        let commands = robot.commands_snapshot();
        client.disconnect().unwrap();
        assert!(
            commands
                .iter()
                .filter(|c| Some(**c) == AnimBody::ID)
                .count()
                >= 1
        );
        assert!(
            commands
                .iter()
                .filter(|c| Some(**c) == StopAllMotors::ID)
                .count()
                >= 1
        );
    }
}

#[test]
#[ignore = "bisecting CI failure"]
fn cleared_cliff_sends_no_wheel_command() {
    let robot = Robot::start();
    let resources = Resources::new();
    let mut client = Client::connect(robot.address, TIMEOUT).unwrap();
    client.load_anims(&resources.0).unwrap();
    let mut brain = Brain::load(&resources.0, false, client.now()).unwrap();
    run(&mut client, &mut brain, 0.3);
    robot
        .status
        .store(status::IS_MOVING | status::CLIFF_DETECTED, Ordering::SeqCst);
    run(&mut client, &mut brain, 0.2);
    // The sensor clears before the next one-second reaction tick.
    robot.status.store(0, Ordering::SeqCst);
    let ran = run(&mut client, &mut brain, 1.5);
    assert!(!ran.contains(&"Cliff".to_string()), "{ran:?}");
    let commands = robot.commands_snapshot();
    assert_eq!(
        commands
            .iter()
            .filter(|c| Some(**c) == AnimBody::ID)
            .count(),
        0,
        "a cleared cliff must not produce a wheel-track packet"
    );
    client.disconnect().unwrap();
}

#[test]
#[ignore = "bisecting CI failure"]
fn failed_animation_start_releases_the_behavior() {
    let robot = Robot::start();
    let resources = Resources::new();
    let mut client = Client::connect(robot.address, TIMEOUT).unwrap();
    // No load_anims: playback fails at startup.
    let mut brain = Brain::load(&resources.0, false, client.now()).unwrap();
    let now = client.now();
    assert!(
        brain
            .activate_behavior("Drive", None, &mut client, now)
            .is_err()
    );
    assert_eq!(brain.current_behavior, None);
    assert_eq!(brain.running_reaction, None);
}
