//! A simulated robot shared by the tests.
#![allow(dead_code)]
use cozmo::{
    connection::{Connection, State},
    protocol::*,
};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub const TIMEOUT: Duration = Duration::from_secs(2);

/// A path event the robot reports after `ExecutePath`: `None` echoes the `event_id` of
/// the path, `Some` sends another one.
pub type PathEvent = (Option<u16>, PathEventType);

/// A robot on the loopback interface. It reports the status that the test sets, and the end of an animation
/// unless told not to.
pub struct Robot {
    pub address: SocketAddr,
    pub status: Arc<AtomicU32>,
    pub animations_end: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// States sent every 20 ms: more than one for a robot that also sends images and events.
    pub burst: Arc<AtomicU32>,
    /// The events reported for each path, started then completed by default.
    pub path_events: Arc<Mutex<Vec<PathEvent>>>,
    /// The factory ID and the slot of each object connection asked.
    pub object_connections: Arc<Mutex<Vec<(u32, u8)>>>,
    received: Arc<Mutex<Vec<u8>>>,
    server: Option<thread::JoinHandle<Vec<u8>>>,
}

impl Robot {
    pub fn start() -> Self {
        let mut connection = Connection::listen("127.0.0.1:0").unwrap();
        let address = connection.local_addr().unwrap();
        let status = Arc::new(AtomicU32::new(0));
        let animations_end = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let burst = Arc::new(AtomicU32::new(1));
        let (flags, ends, done) = (status.clone(), animations_end.clone(), stop.clone());
        let states = burst.clone();
        let path_events = Arc::new(Mutex::new(vec![
            (None, PathEventType::PATH_STARTED),
            (None, PathEventType::PATH_COMPLETED),
        ]));
        let paths = path_events.clone();
        let object_connections = Arc::new(Mutex::new(Vec::new()));
        let objects = object_connections.clone();
        let received = Arc::new(Mutex::new(Vec::new()));
        let received_thread = received.clone();
        let server = thread::spawn(move || {
            let (mut announced, mut animating) = (false, false);
            let (mut turning, mut heading) = (0f32, 0f32);
            let (mut camera, mut image_id) = (None::<Instant>, 0);
            let mut commands: Vec<u8> = Vec::new();
            let mut last_state = Instant::now();
            while !done.load(Ordering::SeqCst) {
                if let Some(packet) = connection.poll(Duration::from_millis(5)).unwrap() {
                    if packet.kind == PacketType::Disconnect {
                        break;
                    }
                    if let Some(id) = packet.id {
                        commands.push(id);
                        received_thread.lock().unwrap().push(id);
                    }
                    if packet.id == TurnInPlaceAtAngularSpeed::ID {
                        turning = packet
                            .parse::<TurnInPlaceAtAngularSpeed>()
                            .unwrap()
                            .speed_rad_per_sec;
                    }
                    if let Ok(path) = packet.parse::<ExecutePath>() {
                        for (event_id, event_type) in paths.lock().unwrap().clone() {
                            connection
                                .send(&PathFollowingEvent {
                                    event_id: event_id.unwrap_or(path.event_id),
                                    event_type,
                                })
                                .unwrap();
                        }
                    }
                    if let Ok(object) = packet.parse::<ObjectConnect>() {
                        objects
                            .lock()
                            .unwrap()
                            .push((object.factory_id, object.object_id));
                    }
                    if packet.id == StopAllMotors::ID {
                        turning = 0.;
                    }
                    if packet.id == EnableCamera::ID && camera.is_none() {
                        camera = Some(Instant::now());
                    }
                    animating |= packet.id == StartAnimation::ID;
                    if packet.id == EndAnimation::ID && animating && ends.load(Ordering::SeqCst) {
                        animating = false;
                        connection.send(&AnimationEnded::default()).unwrap();
                    }
                }
                if connection.state() == State::Connected && !announced {
                    connection.send(&HardwareInfo::default()).unwrap();
                    connection
                        .send(&FirmwareSignature {
                            signature: r#"{"version":2381}"#.into(),
                            ..Default::default()
                        })
                        .unwrap();
                    announced = true;
                }
                let enabled = commands
                    .iter()
                    .filter(|id| Some(**id) == Enable::ID)
                    .count();
                if enabled == 2 && !commands.contains(&SetOrigin::ID.unwrap()) {
                    connection.send(&BodyInfo::default()).unwrap();
                }
                if commands.contains(&SyncTime::ID.unwrap())
                    && last_state.elapsed() > Duration::from_millis(20)
                {
                    let elapsed = last_state.elapsed().as_secs_f32().min(0.1);
                    heading = (heading + turning * elapsed + std::f32::consts::PI)
                        .rem_euclid(std::f32::consts::TAU)
                        - std::f32::consts::PI;
                    if let Some(since) = camera {
                        // Black, then bright once the camera has settled.
                        let value = if since.elapsed() < Duration::from_millis(1600) {
                            0
                        } else {
                            200
                        };
                        image_id += 1;
                        // The client may already have disconnected: telemetry is then dropped.
                        let _ = connection.send(&ImageChunk {
                            image_id,
                            image_encoding: ImageEncoding::RAW_GRAY,
                            image_resolution: ImageResolution::VERIFICATION_SNAPSHOT,
                            image_chunk_count: 1,
                            data: vec![value; 256],
                            ..Default::default()
                        });
                    }
                    for _ in 0..states.load(Ordering::SeqCst) {
                        // The client may already have disconnected: telemetry is then dropped.
                        let _ = connection.send(&RobotState {
                            battery_voltage: 3.9,
                            status: flags.load(Ordering::SeqCst),
                            pose_angle_rad: heading,
                            ..Default::default()
                        });
                    }
                    last_state = Instant::now();
                }
            }
            commands
        });
        Self {
            address,
            status,
            animations_end,
            stop,
            burst,
            path_events,
            object_connections,
            received,
            server: Some(server),
        }
    }

    /// Set the status after a delay, from another thread.
    pub fn set_status_later(&self, flags: u32, delay: Duration) -> thread::JoinHandle<()> {
        let status = self.status.clone();
        thread::spawn(move || {
            thread::sleep(delay);
            status.store(flags, Ordering::SeqCst);
        })
    }

    /// The identifiers of the commands received so far, without stopping the robot:
    /// distinguishes a command sent during the test from disconnect cleanup.
    pub fn commands_snapshot(&self) -> Vec<u8> {
        thread::sleep(Duration::from_millis(100));
        self.received.lock().unwrap().clone()
    }

    /// The identifiers of the commands received.
    pub fn commands(&mut self) -> Vec<u8> {
        thread::sleep(Duration::from_millis(100));
        self.stop.store(true, Ordering::SeqCst);
        self.server.take().unwrap().join().unwrap()
    }
}
