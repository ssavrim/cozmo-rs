//! The robot tools of the MCP server on a simulated robot.
mod common;
use common::{Robot, TIMEOUT};
use cozmo::{Client, mcp_server::RobotController, protocol::*, robot::status};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant},
};

/// Resources with the group `go`, whose clip drives the wheels for `seconds`, and the group `happy`, which has
/// no clip for the default mood.
struct Resources(PathBuf);

impl Resources {
    fn new(seconds: u32) -> Self {
        let root = std::env::temp_dir().join(format!("cozmo-mcp-{:x}", rand::random::<u64>()));
        let assets = root.join("cozmo_resources/assets");
        std::fs::create_dir_all(assets.join("animations")).unwrap();
        std::fs::create_dir_all(assets.join("animationGroups")).unwrap();
        let clip = json!({"clips":[{"Name":"go_01","keyframes":{
            "BodyMotionKeyFrame":[{"triggerTime_ms":0,"durationTime_ms":seconds * 1000,"radius_mm":"STRAIGHT","speed":50}],
            "HeadAngleKeyFrame":[
                {"triggerTime_ms":0,"durationTime_ms":100,"angle_deg":10},
                {"triggerTime_ms":seconds * 1000,"durationTime_ms":100,"angle_deg":0}
            ]
        }}]});
        std::fs::write(assets.join("animations/go.json"), clip.to_string()).unwrap();
        for (group, mood) in [("go", "Default"), ("happy", "Happy")] {
            let data = json!({"Animations":[{"Name":"go_01","Weight":1.0,"Mood":mood,"CooldownTime_Sec":0}]});
            std::fs::write(
                assets.join(format!("animationGroups/{group}.json")),
                data.to_string(),
            )
            .unwrap();
        }
        Self(root)
    }
}

impl Drop for Resources {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn controller(robot: &Robot, resources: &Resources, allow_drive: bool) -> RobotController {
    let mut controller = RobotController::new(robot.address.to_string(), allow_drive);
    controller.resources = resources.0.clone();
    controller.client = Some(Client::connect(robot.address, TIMEOUT).unwrap());
    controller
}

fn count(commands: &[u8], id: Option<u8>) -> usize {
    commands.iter().filter(|c| Some(**c) == id).count()
}

#[test]
fn play_anim_group_names_the_clip_and_filters_the_tracks() {
    let mut robot = Robot::start();
    let resources = Resources::new(1);
    let mut client = Client::connect(robot.address, TIMEOUT).unwrap();
    client.load_anims(&resources.0).unwrap();
    assert_eq!(client.play_anim_group("unknown").unwrap(), None);
    assert_eq!(client.play_anim_group("happy").unwrap(), None);
    let head = ["HeadAngleKeyFrame".to_string()].into();
    let clip = client.play_anim_group_filtered("go", Some(&head)).unwrap();
    assert_eq!(clip.as_deref(), Some("go_01"));
    client.wait(Duration::from_millis(400)).unwrap();
    client.disconnect().unwrap();
    let commands = robot.commands();
    assert!(count(&commands, AnimHead::ID) >= 1);
    assert_eq!(count(&commands, AnimBody::ID), 0);
}

#[test]
fn drive_and_turn_report_what_the_time_limit_allows() {
    let robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, true);
    c.edge_guard = false;
    c.limits.max_seconds = 0.3;
    c.limits.max_drive_mm = 1000.;
    let result = c.drive(-1000., Some(10.)).unwrap();
    assert_eq!(result["distance_mm"], -3.0);
    assert_eq!(result["limited_by"], "time");
    let result = c.turn(-90.).unwrap();
    assert_eq!(result["angle_deg"], -18.0);
    assert_eq!(result["limited_by"], "time");
    c.limits.max_seconds = 6.;
    assert!(c.turn(10.).unwrap().get("limited_by").is_none());
}

#[test]
fn stop_ends_a_drive_and_does_not_cancel_the_next() {
    let mut robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, true);
    c.edge_guard = false;
    c.call("stop", &json!({})).unwrap();
    assert!(c.drive(4., Some(40.)).unwrap()["stopped_by"].is_null());
    let cancelled = c.cancelled.clone();
    let interrupt = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        cancelled.store(true, Ordering::SeqCst);
    });
    let start = Instant::now();
    assert_eq!(c.drive(100., Some(40.)).unwrap()["stopped_by"], "stop");
    assert!(start.elapsed() < Duration::from_secs(1));
    interrupt.join().unwrap();
    c.disconnect().unwrap();
    // The first stop also ends the animation.
    let commands = robot.commands();
    assert!(count(&commands, EndAnimation::ID) >= 1);
    assert!(count(&commands, StopAllMotors::ID) >= 3);
}

#[test]
fn animation_leaves_the_wheels_alone_by_default() {
    let mut robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, false);
    // A cliff does not stop an animation that does not move the wheels.
    robot.status.store(status::CLIFF_DETECTED, Ordering::SeqCst);
    c.client
        .as_mut()
        .unwrap()
        .wait(Duration::from_millis(100))
        .unwrap();
    assert!(c.play_animation("go", true).is_err());
    for _ in 0..2 {
        let start = Instant::now();
        let result = c.call("play_animation", &json!({"name":"go"})).unwrap();
        assert_eq!(
            result,
            json!({"animation":"go","clip":"go_01","duration_ms":1100,"wheels":false,"finished":true,"stopped_by":null})
        );
        // The end of the first animation is not taken for the end of the second.
        assert!(start.elapsed() > Duration::from_millis(900));
    }
    c.disconnect().unwrap();
    let commands = robot.commands();
    assert_eq!(count(&commands, AnimHead::ID), 4);
    assert_eq!(count(&commands, AnimBody::ID), 0);
}

#[test]
fn animations_that_cannot_play_are_refused_at_once() {
    let mut robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, true);
    let start = Instant::now();
    for name in ["unknown", "happy"] {
        assert!(c.play_animation(name, false).is_err());
    }
    for wheels in [json!("yes"), json!(1)] {
        let args = json!({"name":"go","wheels":wheels});
        assert!(c.call("play_animation", &args).is_err());
    }
    assert!(start.elapsed() < Duration::from_secs(1));
    c.disconnect().unwrap();
    assert_eq!(count(&robot.commands(), StartAnimation::ID), 0);
}

#[test]
fn clip_longer_than_the_completion_margin_plays_in_full() {
    let robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, false);
    let client = c.client.as_mut().unwrap();
    client.load_anims(&resources.0).unwrap();
    let frames = &mut client
        .animation_library
        .as_mut()
        .unwrap()
        .clips
        .get_mut("go_01")
        .unwrap()
        .keyframes;
    frames.retain(|frame| frame.track == "HeadAngleKeyFrame" && frame.at() == 0);
    frames[0].data["durationTime_ms"] = json!(1000);
    // This would have cut the clip short when the limit was used as the entire timeout.
    c.limits.animation_seconds = 0.25;
    let start = Instant::now();
    let result = c.play_animation("go", false).unwrap();
    assert_eq!(result["duration_ms"], 1000);
    assert_eq!(result["finished"], true);
    assert!(result["stopped_by"].is_null());
    assert!(start.elapsed() >= Duration::from_secs(1));
}

#[test]
fn invalid_limits_are_rejected_before_acting() {
    let mut c = RobotController::new("127.0.0.1:41000".into(), true);
    for value in [-1., f64::NAN, f64::INFINITY] {
        c.limits.max_drive_mm = value;
        assert!(
            c.drive(10., None)
                .unwrap_err()
                .to_string()
                .contains("max_drive_mm")
        );
        c.limits = Default::default();
        c.limits.max_turn_deg = value;
        assert!(
            c.turn(10.)
                .unwrap_err()
                .to_string()
                .contains("max_turn_deg")
        );
        c.limits = Default::default();
        c.limits.animation_seconds = value;
        assert!(
            c.play_animation("go", false)
                .unwrap_err()
                .to_string()
                .contains("animation_seconds")
        );
        c.limits = Default::default();
    }
}

#[test]
fn animation_that_does_not_end_is_cancelled() {
    let mut robot = Robot::start();
    robot.animations_end.store(false, Ordering::SeqCst);
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, false);
    c.limits.animation_seconds = 0.5;
    let result = c.play_animation("go", false).unwrap();
    assert_eq!(result["finished"], false);
    assert_eq!(result["stopped_by"], "timeout");
    assert_eq!(result["duration_ms"], 1100);
    c.disconnect().unwrap();
    // The usual start/end pair is followed by a cancellation.
    assert_eq!(count(&robot.commands(), EndAnimation::ID), 3);
}

#[test]
fn stop_interrupts_a_long_animation_over_stdio() {
    let robot = Robot::start();
    let resources = Resources::new(25);
    let mut server = Server::start_with(robot.address.to_string(), Some(&resources));
    server.send("connect", json!({}));
    server.receive();
    server.send("play_animation", json!({"name":"go","wheels":true}));
    let start = Instant::now();
    loop {
        if count(&robot.commands_snapshot(), AnimBody::ID) != 0 {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "animation never started"
        );
    }
    let stop = Instant::now();
    server.send("stop", json!({}));
    let result = server.receive();
    assert_eq!(result["stopped_by"], "stop");
    assert_eq!(result["finished"], false);
    assert_eq!(result["duration_ms"], 25_100);
    assert_eq!(server.receive()["stopped"], true);
    assert!(stop.elapsed() < Duration::from_secs(2));
}

#[test]
fn animation_with_wheels_runs_under_the_checks_of_a_drive() {
    let mut robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, true);
    let result = c.play_animation("go", true).unwrap();
    assert_eq!(result["wheels"], true);
    assert_eq!(result["finished"], true);
    for flag in [status::IS_PICKED_UP, status::CLIFF_DETECTED] {
        robot.status.store(flag, Ordering::SeqCst);
        c.client
            .as_mut()
            .unwrap()
            .wait(Duration::from_millis(100))
            .unwrap();
        assert!(c.play_animation("go", true).is_err());
    }
    c.disconnect().unwrap();
    let commands = robot.commands();
    assert_eq!(count(&commands, StartAnimation::ID), 1);
    assert!(count(&commands, AnimBody::ID) >= 1);
}

#[test]
fn pick_up_or_cliff_stops_an_animation_with_wheels() {
    for (flag, reason) in [
        (status::IS_PICKED_UP, "picked up"),
        (status::CLIFF_DETECTED, "cliff"),
    ] {
        let mut robot = Robot::start();
        let resources = Resources::new(5);
        let mut c = controller(&robot, &resources, true);
        let change = robot.set_status_later(flag, Duration::from_millis(300));
        let start = Instant::now();
        let result = c.play_animation("go", true).unwrap();
        assert_eq!(result["stopped_by"], reason);
        assert!(start.elapsed() < Duration::from_secs(2));
        change.join().unwrap();
        c.disconnect().unwrap();
        assert!(count(&robot.commands(), StopAllMotors::ID) >= 2);
    }
}

#[test]
fn animation_with_wheels_needs_a_clear_distance_from_a_known_edge() {
    let robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, true);
    let client = c.client.as_mut().unwrap();
    let now = client.now();
    client.table_memory.note_edge(0., 0., 0., 0, now);
    assert!(c.play_animation("go", true).is_err());
    assert_eq!(c.play_animation("go", false).unwrap()["finished"], true);
}

#[test]
fn wheel_animation_stops_as_the_robot_approaches_a_known_edge() {
    use cozmo::connection::Connection;

    // This peer lets the test change the reported pose when the first body frame arrives.
    let mut peer = Connection::listen("127.0.0.1:41001").unwrap();
    let address = peer.local_addr().unwrap();
    let simulated = thread::spawn(move || {
        let start = Instant::now();
        let mut pose_x = 0.;
        let mut announced = false;
        let mut synced = false;
        let mut last_state = Instant::now();
        let mut stopped_after_moving = false;
        while start.elapsed() < Duration::from_secs(4) {
            if let Some(packet) = peer.poll(Duration::from_millis(5)).unwrap() {
                if packet.kind == PacketType::Disconnect {
                    return stopped_after_moving;
                } else if packet.id == Enable::ID && !synced {
                    peer.send(&BodyInfo::default()).unwrap();
                } else if packet.id == SyncTime::ID {
                    synced = true;
                } else if packet.parse::<AnimBody>().is_ok_and(|body| body.speed > 0) {
                    pose_x = 75.;
                } else if packet.id == StopAllMotors::ID && pose_x > 0. {
                    stopped_after_moving = true;
                }
            }
            if peer.state() == cozmo::connection::State::Connected && !announced {
                peer.send(&FirmwareSignature {
                    signature: r#"{"version":2381}"#.into(),
                    ..Default::default()
                })
                .unwrap();
                announced = true;
            }
            if synced && last_state.elapsed() >= Duration::from_millis(20) {
                peer.send(&RobotState {
                    pose_x,
                    ..Default::default()
                })
                .unwrap();
                last_state = Instant::now();
            }
        }
        stopped_after_moving
    });
    let resources = Resources::new(25);
    let mut c = RobotController::new(address.to_string(), true);
    c.resources = resources.0.clone();
    c.connect().unwrap();
    let client = c.client.as_mut().unwrap();
    client.table_memory.note_edge(155., 0., 0., 0, client.now());
    let result = c.play_animation("go", true).unwrap();
    assert_eq!(result["stopped_by"], "known edge");
    assert_eq!(result["finished"], false);
    c.disconnect().unwrap();
    assert!(simulated.join().unwrap());
}

#[test]
fn wheel_animation_checks_floor_before_sending_a_reverse_frame() {
    let mut robot = Robot::start();
    let resources = Resources::new(25);
    let mut c = controller(&robot, &resources, true);
    let client = c.client.as_mut().unwrap();
    client.load_anims(&resources.0).unwrap();
    let body = client
        .animation_library
        .as_mut()
        .unwrap()
        .clips
        .get_mut("go_01")
        .unwrap()
        .keyframes
        .iter_mut()
        .find(|frame| frame.track == "BodyMotionKeyFrame")
        .unwrap();
    body.data["triggerTime_ms"] = json!(150);
    body.data["speed"] = json!(-50);
    let result = c.play_animation("go", true).unwrap();
    assert_eq!(result["stopped_by"], "unknown floor");
    assert_eq!(result["finished"], false);
    c.disconnect().unwrap();
    let commands = robot.commands();
    assert_eq!(count(&commands, StartAnimation::ID), 1);
    assert_eq!(count(&commands, AnimBody::ID), 0);
}

/// `cozmo mcp` on its standard input and output.
struct Server {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: u32,
}

impl Server {
    fn start(robot: &Robot) -> Self {
        Self::start_at(robot.address.to_string())
    }
    fn start_at(address: String) -> Self {
        Self::start_with(address, None)
    }
    fn start_with(address: String, resources: Option<&Resources>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cozmo"));
        command
            .args(["mcp", "--allow-drive", "--no-edge-guard", "--address"])
            .arg(address);
        if let Some(resources) = resources {
            command.arg("--resources").arg(&resources.0);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
            id: 0,
        }
    }
    fn write(&mut self, message: Value) {
        writeln!(self.input.as_mut().unwrap(), "{message}").unwrap();
    }
    fn send(&mut self, tool: &str, arguments: Value) {
        self.id += 1;
        let id = self.id;
        self.write(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":arguments}}));
    }
    fn receive_raw(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn receive(&mut self) -> Value {
        let reply = self.receive_raw();
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.input = None;
        let _ = self.child.wait();
    }
}

#[test]
fn stop_is_served_while_a_drive_runs() {
    let robot = Robot::start();
    let mut server = Server::start(&robot);
    server.send("connect", json!({}));
    server.receive();
    let start = Instant::now();
    server.send("drive", json!({"distance_mm":200,"speed_mmps":40}));
    thread::sleep(Duration::from_millis(300));
    server.send("stop", json!({}));
    assert_eq!(server.receive()["stopped_by"], "stop");
    assert_eq!(server.receive()["stopped"], true);
    assert!(start.elapsed() < Duration::from_millis(1500));
    // A cancellation that arrives when nothing runs does not cancel the next movement.
    server.write(
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}),
    );
    thread::sleep(Duration::from_millis(200));
    server.send("drive", json!({"distance_mm":4,"speed_mmps":40}));
    assert!(server.receive()["stopped_by"].is_null());
}

#[test]
fn pipelined_stop_cancels_the_drive_before_it() {
    let robot = Robot::start();
    let mut server = Server::start(&robot);
    server.send("connect", json!({}));
    server.receive();
    // No pause between the drive and the stop: both are in the stream before either runs.
    let start = Instant::now();
    server.send("drive", json!({"distance_mm":200,"speed_mmps":40}));
    server.send("stop", json!({}));
    assert_eq!(server.receive()["stopped_by"], "stop");
    assert_eq!(server.receive()["stopped"], true);
    assert!(start.elapsed() < Duration::from_millis(1500));
    // The stop does not cancel a drive requested after it.
    server.send("drive", json!({"distance_mm":4,"speed_mmps":40}));
    assert!(server.receive()["stopped_by"].is_null());
}

#[test]
fn stop_is_not_delayed_by_a_full_queue() {
    let robot = Robot::start();
    let mut server = Server::start(&robot);
    server.send("connect", json!({}));
    server.receive();
    let start = Instant::now();
    for _ in 0..40 {
        server.send("drive", json!({"distance_mm":200,"speed_mmps":40}));
    }
    server.send("stop", json!({}));
    for _ in 0..40 {
        assert_eq!(server.receive()["stopped_by"], "stop");
    }
    assert_eq!(server.receive()["stopped"], true);
    assert!(start.elapsed() < Duration::from_secs(3));
    server.send("drive", json!({"distance_mm":4,"speed_mmps":40}));
    assert!(server.receive()["stopped_by"].is_null());
}

#[test]
fn cancellation_notification_cancels_the_named_drive() {
    let robot = Robot::start();
    let mut server = Server::start(&robot);
    server.send("connect", json!({}));
    server.receive();
    let start = Instant::now();
    server.send("drive", json!({"distance_mm":200,"speed_mmps":40}));
    // The drive is request 2; a cancellation for another request must not stop it, this one must.
    server.write(
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}),
    );
    server.write(
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}),
    );
    assert_eq!(server.receive()["stopped_by"], "stop");
    assert!(start.elapsed() < Duration::from_millis(1500));
    server.send("drive", json!({"distance_mm":4,"speed_mmps":40}));
    assert!(server.receive()["stopped_by"].is_null());
}

#[test]
fn idle_server_keeps_up_with_the_robot() {
    let robot = Robot::start();
    // 300 packets per second.
    robot.burst.store(6, Ordering::SeqCst);
    let mut server = Server::start(&robot);
    server.send("connect", json!({}));
    server.receive();
    thread::sleep(Duration::from_secs(2));
    robot.status.store(status::IS_PICKED_UP, Ordering::SeqCst);
    thread::sleep(Duration::from_millis(300));
    server.send("status", json!({}));
    assert_eq!(server.receive()["picked_up"], true);
}

#[test]
fn turn_stops_at_the_heading_asked() {
    let mut robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, true);
    // The simulated robot stops at once: it ends short by the coast that a real robot adds.
    for angle in [90., -90., 180., -180.] {
        let result = c.turn(angle).unwrap();
        let turned = result["turned_deg"].as_f64().unwrap();
        assert!(
            (turned - (angle - 5.5 * angle.signum())).abs() < 6.,
            "{result}"
        );
        assert!(result["stopped_by"].is_null(), "{result}");
    }
    c.disconnect().unwrap();
    let commands = robot.commands();
    assert_eq!(count(&commands, TurnInPlaceAtAngularSpeed::ID), 4);
    assert_eq!(count(&commands, DriveWheels::ID), 0);
}

#[test]
fn camera_image_waits_for_the_camera_to_settle() {
    let robot = Robot::start();
    let resources = Resources::new(1);
    let mut c = controller(&robot, &resources, false);
    for first in [true, false] {
        let start = Instant::now();
        let image = image::load_from_memory(&c.capture_image().unwrap()).unwrap();
        assert!(image.to_luma8().get_pixel(8, 8)[0] > 150);
        // Only the first image after the camera starts has to wait.
        assert_eq!(start.elapsed() > Duration::from_millis(1500), first);
    }
}

#[test]
fn sound_stays_within_the_buffer_of_the_robot() {
    use cozmo::anim_controller::{AnimationController, LEAD_FRAMES};
    let mut controller = AnimationController::default();
    controller.enabled = true;
    let state = |played| {
        AnimationState {
            num_audio_frames_played: played,
            ..Default::default()
        }
        .to_packet()
        .unwrap()
    };
    controller.observe(&state(0));
    // A robot that plays nothing: only the lead is sent in a burst.
    for step in 0..30 {
        controller.tick(100. + step as f64 * 0.001).unwrap();
    }
    assert!(
        controller.frames_sent <= LEAD_FRAMES + 1,
        "{}",
        controller.frames_sent
    );
}

#[test]
fn sound_waits_for_room_on_the_robot() {
    use cozmo::anim_controller::{AnimationController, BUFFER_BYTES, STALL_TIMEOUT};
    let mut controller = AnimationController::default();
    // Ten frames reported as played, so that the lead alone would let many more go.
    let state = |frames, bytes| {
        AnimationState {
            num_audio_frames_played: frames,
            num_anim_bytes_played: bytes,
            ..Default::default()
        }
        .to_packet()
        .unwrap()
    };
    controller.observe(&state(0, 1000));
    let sound = OutputAudio { samples: [0; 744] };
    controller.play_audio(vec![sound; 30]).unwrap();
    let run = |controller: &mut AnimationController, from: f64| {
        for step in 0..100 {
            controller.tick(from + step as f64 * 0.001).unwrap();
        }
        controller.frames_sent
    };
    let first = run(&mut controller, 100.);
    assert_eq!(first, 8);
    assert!(controller.bytes_pending().unwrap() <= BUFFER_BYTES);
    // Two frames of 750 bytes played, and many frames according to the frame counter: two more can go.
    controller.observe(&state(20, 2500));
    assert_eq!(run(&mut controller, 100.2), first + 2);
    // The robot plays nothing more: the bytes counted as waiting are lost.
    assert!(
        !controller
            .tick(100.2 + STALL_TIMEOUT + 0.01)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn list_animations_gives_the_triggers_that_name_a_group() {
    let robot = Robot::start();
    let resources = Resources::new(1);
    let maps = resources
        .0
        .join("cozmo_resources/assets/animationGroupMaps");
    std::fs::create_dir_all(&maps).unwrap();
    let map = json!({"Pairs":[
        {"CladEvent":"Walk","AnimName":"go"},
        {"CladEvent":"Gone","AnimName":"missing"},
        {"CladEvent":"Cheer","AnimName":"happy"}]});
    std::fs::write(maps.join("AnimationTriggerMap.json"), map.to_string()).unwrap();
    let mut c = controller(&robot, &resources, false);
    let names = c.call("list_animations", &json!({})).unwrap();
    assert_eq!(names, json!(["Cheer", "Walk"]));
    assert_eq!(c.play_animation("Walk", false).unwrap()["clip"], "go_01");
}

#[test]
fn stop_cancels_a_pending_connect() {
    // A silent peer: the connection attempt would otherwise block for five seconds.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = silent.local_addr().unwrap().to_string();
    let mut server = Server::start_at(address);
    let start = Instant::now();
    server.send("connect", json!({}));
    server.send("stop", json!({}));
    let connect = server.receive_raw();
    let text = connect["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("cancelled"), "{text}");
    // The stop is then answered too; with no client it cannot claim to have stopped.
    let stop = server.receive_raw();
    assert_eq!(stop["result"]["isError"], true);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn flood_is_rejected_but_stop_is_always_admitted() {
    let robot = Robot::start();
    let mut server = Server::start(&robot);
    server.send("connect", json!({}));
    server.receive();
    let start = Instant::now();
    for _ in 0..500 {
        server.send("drive", json!({"distance_mm":200,"speed_mmps":40}));
    }
    server.send("stop", json!({}));
    let (mut rejected, mut stopped, mut drives) = (0, 0, 0);
    for _ in 0..501 {
        let reply = server.receive_raw();
        if reply["error"]["message"] == "too many pending requests" {
            rejected += 1;
        } else {
            let value: Value =
                serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                    .unwrap();
            if value["stopped"] == true {
                stopped += 1;
            } else {
                assert_eq!(value["stopped_by"], "stop");
                drives += 1;
            }
        }
    }
    assert!(rejected >= 1, "excess requests are rejected, not queued");
    assert_eq!(stopped, 1);
    assert!(drives >= 1);
    assert!(start.elapsed() < Duration::from_secs(5));
    server.send("drive", json!({"distance_mm":4,"speed_mmps":40}));
    assert!(server.receive()["stopped_by"].is_null());
}
