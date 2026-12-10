use cozmo::{
    Client, Error, Frame, FrameType,
    connection::{Connection, State},
    lights::Color,
    protocol::*,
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
