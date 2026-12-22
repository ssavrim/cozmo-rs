mod common;

use cozmo::{
    Client, Error, Frame, FrameType,
    connection::{Connection, MAX_INCOMING_PACKETS, State},
    lights::Color,
    protocol::*,
    robot::{Pose, status},
};
use std::{
    net::{SocketAddr, UdpSocket},
    thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(3);

fn send_robot(socket: &UdpSocket, peer: SocketAddr, seq: u16, ack: u16, packets: Vec<Packet>) {
    let frame = Frame {
        kind: FrameType::Robot,
        first_seq: seq,
        seq,
        ack,
        packets,
    };
    socket.send_to(&frame.to_bytes().unwrap(), peer).unwrap();
}
fn receive(socket: &UdpSocket) -> (Frame, SocketAddr) {
    let mut bytes = [0; 2048];
    let (n, peer) = socket.recv_from(&mut bytes).unwrap();
    (Frame::from_bytes(&bytes[..n]).unwrap(), peer)
}

#[test]
fn lost_command_retries_and_robot_messages_are_ordered_once() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let address = socket.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (reset, peer) = receive(&socket);
        assert_eq!(reset.kind, FrameType::Reset);
        send_robot(
            &socket,
            peer,
            0,
            OOB_SEQ,
            vec![Connect::default().to_packet().unwrap()],
        );
        let mut transmissions = 0;
        loop {
            let (frame, _) = receive(&socket);
            for packet in &frame.packets {
                if packet.id == SetRobotVolume::ID {
                    transmissions += 1;
                    assert_eq!(packet.seq, 0);
                    assert_eq!(packet.parse::<SetRobotVolume>().unwrap().level, 345);
                }
            }
            if transmissions == 2 {
                break;
            } // Drop the first transmission and its ACK.
        }
        // Reliable sequence 2 arrives before 1, then 1 is repeated.
        for (seq, serial) in [(2, 222), (1, 111), (1, 999)] {
            send_robot(
                &socket,
                peer,
                seq,
                0,
                vec![
                    HardwareInfo {
                        serial_number_head: serial,
                        ..Default::default()
                    }
                    .to_packet()
                    .unwrap(),
                ],
            );
        }
        loop {
            let (frame, _) = receive(&socket);
            if frame
                .packets
                .iter()
                .any(|p| p.kind == PacketType::Disconnect)
            {
                break;
            }
        }
        // No pings or retransmissions may follow the Disconnect datagram.
        socket
            .set_read_timeout(Some(Duration::from_millis(650)))
            .unwrap();
        let mut bytes = [0; 2048];
        assert!(socket.recv_from(&mut bytes).is_err());
    });
    let mut client = Connection::connect(address, TIMEOUT).unwrap();
    assert_eq!(
        client.poll(Duration::ZERO).unwrap().unwrap().kind,
        PacketType::Connect
    );
    client.send(&SetRobotVolume { level: 345 }).unwrap();
    client.flush(TIMEOUT).unwrap();
    let a = client
        .poll(TIMEOUT)
        .unwrap()
        .unwrap()
        .parse::<HardwareInfo>()
        .unwrap();
    let b = client
        .poll(TIMEOUT)
        .unwrap()
        .unwrap()
        .parse::<HardwareInfo>()
        .unwrap();
    assert_eq!((a.serial_number_head, b.serial_number_head), (111, 222));
    assert!(client.poll(Duration::from_millis(40)).unwrap().is_none());
    client.disconnect(TIMEOUT).unwrap();
    assert_eq!(client.state(), State::Closed);
    assert!(matches!(
        client.send(&Enable::default()),
        Err(Error::Disconnected)
    ));
    assert!(matches!(
        client.poll(Duration::from_millis(600)),
        Err(Error::Disconnected)
    ));
    drop(client);
    server.join().unwrap();
}

fn simulator(pickup_on_drive: bool) -> (SocketAddr, thread::JoinHandle<Vec<u8>>) {
    let mut connection = Connection::listen("127.0.0.1:0").unwrap();
    let address = connection.local_addr().unwrap();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut announced = false;
        let mut synced = false;
        let mut picked_up = false;
        let mut commands = Vec::new();
        let mut last_state = Instant::now();
        while Instant::now() < deadline {
            if let Some(packet) = connection.poll(Duration::from_millis(5)).unwrap() {
                if packet.kind == PacketType::Disconnect {
                    return commands;
                }
                if let Some(id) = packet.id {
                    commands.push(id);
                }
                if packet.id == SyncTime::ID {
                    synced = true;
                }
                if packet.id == DriveWheels::ID && pickup_on_drive {
                    picked_up = true;
                }
            }
            if connection.state() == State::Connected && !announced {
                connection
                    .send(&HardwareInfo {
                        serial_number_head: 0x12345678,
                        hw_version: 0x105,
                    })
                    .unwrap();
                connection
                    .send(&FirmwareSignature {
                        signature: r#"{"version":2381,"build":"RELEASE"}"#.into(),
                        ..Default::default()
                    })
                    .unwrap();
                announced = true;
            }
            if commands
                .iter()
                .filter(|id| **id == Enable::ID.unwrap())
                .count()
                == 2
                && !commands.contains(&SetOrigin::ID.unwrap())
            {
                // The duplicate announcement is deliberate; the client must initialize once.
                connection
                    .send(&BodyInfo {
                        serial_number: 99,
                        body_hw_version: 5,
                        ..Default::default()
                    })
                    .unwrap();
            }
            if synced && last_state.elapsed() > Duration::from_millis(20) {
                connection
                    .send(&RobotState {
                        battery_voltage: 3.9,
                        status: if picked_up {
                            cozmo::robot::status::IS_PICKED_UP
                        } else {
                            0
                        },
                        ..Default::default()
                    })
                    .unwrap();
                last_state = Instant::now();
            }
        }
        panic!("simulator timed out");
    });
    (address, server)
}

#[test]
fn high_level_initialization_commands_and_shutdown() {
    let (address, server) = simulator(false);
    let mut client = Client::connect(address, TIMEOUT).unwrap();
    assert!(client.is_ready());
    assert_eq!(
        client.hardware_info.as_ref().unwrap().serial_number_head,
        0x12345678
    );
    assert_eq!(client.body_info.as_ref().unwrap().serial_number, 99);
    client.set_head_angle(0.6).unwrap();
    client.set_lift_height(50.0).unwrap();
    client.set_all_backpack_lights(Color::GREEN).unwrap();
    client.set_volume(2000).unwrap();
    assert!(client.set_head_angle(f32::NAN).is_err());
    assert!(client.set_lift_height(100.0).is_err());
    assert!(client.drive_wheels(201.0, 0.0).is_err());
    client
        .drive_wheels_for(20.0, 20.0, Duration::from_millis(80))
        .unwrap();
    client.disconnect().unwrap();
    let commands = server.join().unwrap();
    assert_eq!(
        commands
            .iter()
            .filter(|id| **id == Enable::ID.unwrap())
            .count(),
        2
    );
    assert_eq!(
        commands
            .iter()
            .filter(|id| **id == SetOrigin::ID.unwrap())
            .count(),
        1
    );
    for id in [
        SetHeadAngle::ID,
        SetLiftHeight::ID,
        LightStateCenter::ID,
        LightStateSide::ID,
        SetRobotVolume::ID,
        DriveWheels::ID,
        StopAllMotors::ID,
    ] {
        assert!(commands.contains(&id.unwrap()));
    }
    assert_eq!(commands.last(), StopAllMotors::ID.as_ref());
}

#[test]
fn bounded_drive_stops_when_picked_up() {
    let (address, server) = simulator(true);
    let mut client = Client::connect(address, TIMEOUT).unwrap();
    let result = client.drive_wheels_for(20.0, 20.0, Duration::from_secs(1));
    assert!(matches!(
        result,
        Err(Error::Invalid("robot movement state"))
    ));
    client.disconnect().unwrap();
    let commands = server.join().unwrap();
    let drive = commands
        .iter()
        .position(|id| Some(*id) == DriveWheels::ID)
        .unwrap();
    assert!(commands[drive + 1..].contains(&StopAllMotors::ID.unwrap()));
}

#[test]
fn connection_to_silent_peer_times_out() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let result = Connection::connect(socket.local_addr().unwrap(), Duration::from_millis(60));
    assert!(matches!(result, Err(Error::Timeout)));
}

#[test]
fn firmware_transfer_and_finalize_against_simulated_peer() {
    let mut server = Connection::listen("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let peer = thread::spawn(move || {
        let mut chunks = vec![];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(packet) = server.poll(Duration::from_millis(10)).unwrap() {
                if let Ok(chunk) = packet.parse::<FirmwareUpdate>() {
                    chunks.push(chunk.chunk_id);
                    server
                        .send(&FirmwareUpdateResult {
                            chunk_id: chunk.chunk_id,
                            status: if chunk.chunk_id == 65535 { 10 } else { 0 },
                            ..Default::default()
                        })
                        .unwrap();
                }
                if packet.kind == PacketType::Disconnect {
                    return chunks;
                }
            }
        }
        panic!("OTA simulator timed out");
    });
    let mut client = Connection::connect(address, TIMEOUT).unwrap();
    let signature = br#"{"version":2381,"wifiSig":"test","rtipSig":"test","bodySig":"test"}"#;
    let mut data = vec![0; 3073];
    data[..signature.len()].copy_from_slice(signature);
    cozmo::firmware::update(&mut client, &data).unwrap();
    client.disconnect(TIMEOUT).unwrap();
    assert_eq!(peer.join().unwrap(), vec![0, 1, 2, 3, 65535]);
}

#[test]
fn stop_uses_the_reserved_window_slot_and_disconnect_still_goes_out() {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let address = socket.local_addr().unwrap();
    let connecting = thread::spawn(move || Connection::connect(address, TIMEOUT));
    let (reset, peer) = receive(&socket);
    assert_eq!(reset.kind, FrameType::Reset);
    send_robot(
        &socket,
        peer,
        0,
        OOB_SEQ,
        vec![Connect::default().to_packet().unwrap()],
    );
    let mut connection = connecting.join().unwrap().unwrap();
    // Fill every ordinary slot without acknowledging anything.
    for _ in 0..61 {
        connection.send(&SetRobotVolume::default()).unwrap();
    }
    assert!(matches!(
        connection.send(&SetRobotVolume::default()),
        Err(Error::WindowFull)
    ));
    // The emergency stop still fits in the reserved slot.
    connection.send(&StopAllMotors::default()).unwrap();
    assert_eq!(connection.pending(), 62);
    // With even the reserved slot taken, disconnect still emits a Fin closing
    // frame rather than closing only locally.
    let _ = connection.disconnect(Duration::ZERO);
    socket
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut saw_disconnect = false;
    let mut bytes = [0; 2048];
    while let Ok((n, _)) = socket.recv_from(&mut bytes) {
        let frame = Frame::from_bytes(&bytes[..n]).unwrap();
        if frame.kind == FrameType::Fin
            || frame
                .packets
                .iter()
                .any(|packet| packet.kind == PacketType::Disconnect)
        {
            saw_disconnect = true;
            break;
        }
    }
    assert!(saw_disconnect);
}

fn send_frame(
    socket: &UdpSocket,
    peer: SocketAddr,
    kind: FrameType,
    seq: u16,
    ack: u16,
    packets: Vec<Packet>,
) {
    let frame = Frame {
        kind,
        first_seq: seq,
        seq,
        ack,
        packets,
    };
    socket.send_to(&frame.to_bytes().unwrap(), peer).unwrap();
}

/// A connected client and the raw socket that plays the robot.
fn connect_raw() -> (UdpSocket, SocketAddr, Connection) {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let address = socket.local_addr().unwrap();
    let connecting = thread::spawn(move || Connection::connect(address, TIMEOUT));
    let (reset, peer) = receive(&socket);
    assert_eq!(reset.kind, FrameType::Reset);
    send_robot(
        &socket,
        peer,
        0,
        OOB_SEQ,
        vec![Connect::default().to_packet().unwrap()],
    );
    let mut connection = connecting.join().unwrap().unwrap();
    assert_eq!(
        connection.poll(Duration::ZERO).unwrap().unwrap().kind,
        PacketType::Connect
    );
    (socket, peer, connection)
}

/// The frames the peer has sent so far, waiting `quiet` for each.
fn drain(socket: &UdpSocket, quiet: Duration) -> Vec<Frame> {
    socket.set_read_timeout(Some(quiet)).unwrap();
    let mut frames = vec![];
    let mut bytes = [0; 2048];
    while let Ok((n, _)) = socket.recv_from(&mut bytes) {
        frames.push(Frame::from_bytes(&bytes[..n]).unwrap());
    }
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    frames
}

fn pose(x: f32, y: f32, angle_rad: f32) -> Pose {
    Pose {
        x,
        y,
        z: 0.,
        angle_rad,
        origin_id: 0,
    }
}

const PATH_COMMANDS: [Option<u8>; 4] = [
    ClearPath::ID,
    AppendPathSegLine::ID,
    AppendPathSegPointTurn::ID,
    ExecutePath::ID,
];

#[test]
fn go_to_pose_validates_pose_timeout_and_state_before_sending() {
    let mut robot = common::Robot::start();
    let mut client = Client::connect(robot.address, TIMEOUT).unwrap();
    client.wait(Duration::from_millis(60)).unwrap();
    for bad in [
        pose(f32::NAN, 0., 0.),
        pose(0., f32::INFINITY, 0.),
        pose(0., 0., f32::NAN),
        pose(10_000., 0., 0.),
    ] {
        for relative in [false, true] {
            assert!(matches!(
                client.go_to_pose(bad, relative, TIMEOUT),
                Err(Error::Invalid(_))
            ));
        }
    }
    assert!(matches!(
        client.go_to_pose(pose(10., 0., 0.), true, Duration::ZERO),
        Err(Error::Invalid("path timeout"))
    ));
    assert!(matches!(
        client.go_to_pose(
            Pose {
                origin_id: 7,
                ..pose(10., 0., 0.)
            },
            false,
            TIMEOUT
        ),
        Err(Error::Invalid("pose origin"))
    ));
    robot
        .status
        .store(status::IS_PICKED_UP, std::sync::atomic::Ordering::SeqCst);
    client.wait(Duration::from_millis(100)).unwrap();
    assert!(matches!(
        client.go_to_pose(pose(10., 0., 0.), true, TIMEOUT),
        Err(Error::Invalid("robot movement state"))
    ));
    client.disconnect().unwrap();
    let commands = robot.commands();
    for id in PATH_COMMANDS {
        assert!(!commands.contains(&id.unwrap()), "{id:?} was sent");
    }
}

#[test]
fn go_to_pose_succeeds_only_on_the_completion_of_its_own_path() {
    let mut robot = common::Robot::start();
    let mut client = Client::connect(robot.address, TIMEOUT).unwrap();
    client.wait(Duration::from_millis(60)).unwrap();
    let set_events = |events: Vec<common::PathEvent>| *robot.path_events.lock().unwrap() = events;

    client
        .go_to_pose(pose(50., 0., 0.5), true, TIMEOUT)
        .unwrap();

    set_events(vec![
        (None, PathEventType::PATH_STARTED),
        (None, PathEventType::PATH_INTERRUPTED),
    ]);
    let interrupted = client.go_to_pose(pose(50., 0., 0.), true, TIMEOUT);
    assert!(matches!(interrupted, Err(Error::Detail(ref s)) if s == "path interrupted"));

    // A completion with another event_id is ignored: the interruption of this path counts.
    set_events(vec![
        (Some(1000), PathEventType::PATH_COMPLETED),
        (None, PathEventType::PATH_INTERRUPTED),
    ]);
    let stale = client.go_to_pose(pose(50., 0., 0.), true, TIMEOUT);
    assert!(matches!(stale, Err(Error::Detail(ref s)) if s == "path interrupted"));
    set_events(vec![
        (Some(1000), PathEventType::PATH_INTERRUPTED),
        (None, PathEventType::PATH_COMPLETED),
    ]);
    client.go_to_pose(pose(50., 0., 0.), true, TIMEOUT).unwrap();

    set_events(vec![(None, PathEventType(7))]);
    assert!(matches!(
        client.go_to_pose(pose(50., 0., 0.), true, TIMEOUT),
        Err(Error::Detail(_))
    ));
    set_events(vec![(Some(1000), PathEventType::PATH_COMPLETED)]);
    assert!(matches!(
        client.go_to_pose(pose(50., 0., 0.), true, Duration::from_millis(300)),
        Err(Error::Timeout)
    ));
    let commands = robot.commands_snapshot();
    client.disconnect().unwrap();
    robot.commands();
    // Every failed path is followed by a stop before the next path starts.
    let mut paths = commands.split(|id| Some(*id) == ExecutePath::ID).skip(1);
    assert!(!paths.next().unwrap().contains(&StopAllMotors::ID.unwrap()));
    for failed in paths.by_ref().take(2) {
        assert!(failed.contains(&StopAllMotors::ID.unwrap()));
    }
    assert!(!paths.next().unwrap().contains(&StopAllMotors::ID.unwrap()));
    for failed in paths {
        assert!(failed.contains(&StopAllMotors::ID.unwrap()));
    }
}

#[test]
fn connect_fails_fast_when_the_robot_closes_during_the_handshake() {
    for close in [
        Frame {
            kind: FrameType::Fin,
            first_seq: OOB_SEQ,
            seq: OOB_SEQ,
            ack: OOB_SEQ,
            packets: vec![],
        },
        Frame {
            kind: FrameType::Robot,
            first_seq: 0,
            seq: 0,
            ack: OOB_SEQ,
            packets: vec![Disconnect::default().to_packet().unwrap()],
        },
    ] {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        let address = socket.local_addr().unwrap();
        let start = Instant::now();
        let connecting =
            thread::spawn(move || Connection::connect(address, Duration::from_secs(10)));
        let (_, peer) = receive(&socket);
        socket.send_to(&close.to_bytes().unwrap(), peer).unwrap();
        assert!(matches!(
            connecting.join().unwrap(),
            Err(Error::Disconnected)
        ));
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}

#[test]
fn incoming_queue_stays_bounded_during_a_flood_and_the_ack_still_lands() {
    let (socket, peer, mut connection) = connect_raw();
    connection.send(&SetRobotVolume { level: 7 }).unwrap();
    let event = Packet::new(PacketType::Event, Some(0xb0), vec![]).unwrap();
    // 5000 minimal events, far beyond the queue capacity, then the acknowledgement.
    for _ in 0..20 {
        send_robot(&socket, peer, OOB_SEQ, OOB_SEQ, vec![event.clone(); 250]);
    }
    send_robot(&socket, peer, OOB_SEQ, 0, vec![]);
    connection.flush(TIMEOUT).unwrap();
    assert_eq!(connection.pending(), 0);
    let queued = connection.queued();
    assert!(queued <= MAX_INCOMING_PACKETS);
    assert!(connection.dropped() > 0);
    let mut polled = 0;
    while connection.poll(Duration::ZERO).unwrap().is_some() {
        polled += 1;
    }
    assert_eq!(polled, queued);
}

#[test]
fn oversized_datagram_is_rejected_instead_of_truncated() {
    let (socket, peer, mut connection) = connect_raw();
    // A valid frame of exactly 2048 bytes: header, then one event of 2030 payload bytes.
    let mut bytes = cozmo::frame::FRAME_ID.to_vec();
    bytes.push(FrameType::Robot as u8);
    bytes.extend([0; 6]); // Out-of-band sequences and no acknowledgement.
    bytes.push(PacketType::Event as u8);
    bytes.extend(2031u16.to_le_bytes());
    bytes.push(0xb0);
    bytes.extend([0x55; 2030]);
    assert_eq!(bytes.len(), 2048);
    let mut oversized = bytes.clone();
    oversized.push(0);
    socket.send_to(&oversized, peer).unwrap();
    assert!(
        connection
            .poll(Duration::from_millis(100))
            .unwrap()
            .is_none()
    );
    socket.send_to(&bytes, peer).unwrap();
    let packet = connection.poll(TIMEOUT).unwrap().unwrap();
    assert_eq!(packet.payload.len(), 2030);
}

#[test]
fn wrong_direction_frames_are_neither_delivered_nor_acknowledged() {
    let (socket, peer, mut connection) = connect_raw();
    connection.send(&SetRobotVolume { level: 1 }).unwrap();
    let info = HardwareInfo {
        serial_number_head: 5,
        ..Default::default()
    }
    .to_packet()
    .unwrap();
    // An engine frame, a robot frame carrying a command for the robot, and a ResetAck:
    // each carries the acknowledgement of the command.
    send_frame(&socket, peer, FrameType::Engine, 1, 0, vec![info.clone()]);
    send_robot(
        &socket,
        peer,
        1,
        0,
        vec![SetRobotVolume { level: 2 }.to_packet().unwrap()],
    );
    send_frame(&socket, peer, FrameType::ResetAck, OOB_SEQ, 0, vec![]);
    assert!(
        connection
            .poll(Duration::from_millis(150))
            .unwrap()
            .is_none()
    );
    assert_eq!(connection.pending(), 1);
    // Robot sequence 1 was not consumed: the client still acknowledges only Connect.
    for frame in drain(&socket, Duration::from_millis(50)) {
        if frame.kind != FrameType::Reset {
            assert_eq!(frame.ack, 0);
        }
    }
    send_robot(&socket, peer, 1, 0, vec![info]);
    let packet = connection.poll(TIMEOUT).unwrap().unwrap();
    assert_eq!(
        packet.parse::<HardwareInfo>().unwrap().serial_number_head,
        5
    );
    assert_eq!(connection.pending(), 0);
}

#[test]
fn retransmission_runs_at_30_hz_and_a_silent_robot_closes_the_connection() {
    let (socket, _peer, mut connection) = connect_raw();
    connection.set_peer_timeout(None);
    connection.send(&SetRobotVolume { level: 9 }).unwrap();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        assert!(
            connection
                .poll(Duration::from_millis(20))
                .unwrap()
                .is_none()
        );
    }
    // The first transmission, a retransmission at 100 ms, then one every 1/30 s: about
    // 28 in the first second (a fixed 100 ms interval would send about ten).
    let transmissions = drain(&socket, Duration::from_millis(50))
        .iter()
        .filter(|frame| frame.packets.iter().any(|p| p.id == SetRobotVolume::ID))
        .count();
    assert!((15..=32).contains(&transmissions), "{transmissions}");
    // The robot has been silent for over a second.
    connection.set_peer_timeout(Some(Duration::from_millis(300)));
    let packet = connection
        .poll(Duration::from_millis(100))
        .unwrap()
        .unwrap();
    assert_eq!(packet.kind, PacketType::Disconnect);
    assert_eq!(connection.state(), State::Closed);
    assert!(matches!(
        connection.poll(Duration::ZERO),
        Err(Error::Disconnected)
    ));
}

fn engine_frame(socket: &UdpSocket, server: SocketAddr, seq: u16, packet: Packet) {
    send_frame(
        socket,
        server,
        FrameType::Engine,
        seq,
        OOB_SEQ,
        vec![packet],
    );
}

/// Poll the server until `done` holds.
fn poll_until(server: &mut Connection, done: impl Fn(&Connection) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done(server) {
        assert!(Instant::now() < deadline, "server condition not reached");
        // A closed server reports Disconnected until the next session starts.
        if server.poll(Duration::from_millis(10)).is_err() {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The first Connect the server sends to `socket`, by sequence number.
fn receive_connect(socket: &UdpSocket) -> u16 {
    loop {
        let (frame, _) = receive(socket);
        if let Some(packet) = frame.packets.iter().find(|p| p.kind == PacketType::Connect) {
            return packet.seq;
        }
    }
}

fn reset(socket: &UdpSocket, server: SocketAddr) {
    socket
        .send_to(&Frame::reset().to_bytes().unwrap(), server)
        .unwrap();
}

#[test]
fn listen_serves_successive_sessions_and_peer_restarts() {
    let mut server = Connection::listen("127.0.0.1:0").unwrap();
    let address = server.local_addr().unwrap();
    let engine = || {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        socket
    };
    let volume = |level| SetRobotVolume { level }.to_packet().unwrap();
    let next_volume = |server: &mut Connection| {
        server
            .poll(TIMEOUT)
            .unwrap()
            .unwrap()
            .parse::<SetRobotVolume>()
            .unwrap()
            .level
    };

    // First session, closed by a Disconnect.
    let first = engine();
    reset(&first, address);
    poll_until(&mut server, |s| s.state() == State::Connected);
    assert_eq!(server.session(), 1);
    assert_eq!(server.peer_addr(), first.local_addr().ok());
    assert_eq!(receive_connect(&first), 0);
    engine_frame(&first, address, 0, volume(1));
    assert_eq!(next_volume(&mut server), 1);
    // A robot frame is the wrong direction for a server.
    send_robot(&first, address, 1, OOB_SEQ, vec![volume(99)]);
    assert!(server.poll(Duration::from_millis(50)).unwrap().is_none());
    engine_frame(
        &first,
        address,
        1,
        Disconnect::default().to_packet().unwrap(),
    );
    assert_eq!(
        server.poll(TIMEOUT).unwrap().unwrap().kind,
        PacketType::Disconnect
    );
    assert_eq!(server.state(), State::Closed);

    // Second session from another address on the same listener.
    let second = engine();
    reset(&second, address);
    poll_until(&mut server, |s| s.state() == State::Connected);
    assert_eq!(server.session(), 2);
    assert_eq!(server.peer_addr(), second.local_addr().ok());
    assert_eq!(receive_connect(&second), 0);
    engine_frame(&second, address, 0, volume(2));
    assert_eq!(next_volume(&mut server), 2);

    // The peer restarts mid-session with its sequences reset.
    reset(&second, address);
    poll_until(&mut server, |s| s.session() == 3);
    assert_eq!(receive_connect(&second), 0);
    engine_frame(&second, address, 0, volume(3));
    assert_eq!(next_volume(&mut server), 3);

    // Another address cannot take over an active peer, only a silent one.
    let third = engine();
    reset(&third, address);
    assert!(server.poll(Duration::from_millis(50)).unwrap().is_none());
    assert_eq!(server.session(), 3);
    assert_eq!(server.peer_addr(), second.local_addr().ok());
    server.set_peer_timeout(Some(Duration::from_millis(200)));
    thread::sleep(Duration::from_millis(250));
    reset(&third, address);
    poll_until(&mut server, |s| s.session() == 4);
    assert_eq!(server.peer_addr(), third.local_addr().ok());
    assert_eq!(receive_connect(&third), 0);
}

#[test]
fn objects_connect_to_a_slot_from_0_to_3() {
    let mut robot = common::Robot::start();
    let mut client = cozmo::Client::connect(robot.address, common::TIMEOUT).unwrap();
    for slot in 0..4u8 {
        client
            .set_object_connection(0x100 + slot as u32, slot)
            .unwrap();
    }
    assert!(client.set_object_connection(0x100, 4).is_err());
    client.wait(Duration::from_millis(200)).unwrap();
    client.disconnect().unwrap();
    drop(client);
    let sent: Vec<_> = robot.commands();
    assert_eq!(
        sent.iter()
            .filter(|id| Some(**id) == ObjectConnect::ID)
            .count(),
        4
    );
    let slots = robot.object_connections.lock().unwrap().clone();
    assert_eq!(slots, [(0x100, 0), (0x101, 1), (0x102, 2), (0x103, 3)]);
}
