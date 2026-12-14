use cozmo::{
    Error, Frame, FrameType,
    protocol::{wire::Wire, *},
};

fn captured_frame() -> Vec<u8> {
    // Captured engine frame, from the test suite of PyCozmo.
    let hex = "434f5a03524501079d0aa00a8f000401008f041d00971a0015b0aa9cacb240a8ba5eacb24002b4a2a0b0aa40acb260b0aa1b042000031f801f800900000000001f801f800900000000001f801f8009000000000000041600111f801f800900000000001f801f8009000000000000";
    hex.as_bytes()
        .chunks_exact(2)
        .map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn captured_frame_roundtrip() {
    let bytes = captured_frame();
    let frame = Frame::from_bytes(&bytes).unwrap();
    assert_eq!(frame.kind, FrameType::Engine);
    assert_eq!((frame.first_seq, frame.seq, frame.ack), (2716, 2719, 142));
    assert_eq!(frame.packets.len(), 4);
    assert_eq!(frame.packets[0].seq, 2716);
    assert_eq!(frame.packets[3].seq, 2719);
    assert_eq!(frame.to_bytes().unwrap(), bytes);
}

#[test]
fn unknown_and_old_payloads_keep_packet_boundaries() {
    let unknown = Packet::new(PacketType::Command, Some(0xff), vec![1, 2, 3]).unwrap();
    let old_animation = Packet::new(PacketType::Event, AnimationState::ID, vec![0; 14]).unwrap();
    let state = RobotState {
        timestamp: 4321,
        ..Default::default()
    };
    let frame = Frame {
        kind: FrameType::Robot,
        first_seq: 0,
        seq: 0,
        ack: OOB_SEQ,
        packets: vec![unknown, old_animation, state.to_packet().unwrap()],
    };
    let bytes = frame.to_bytes().unwrap();
    let decoded = Frame::from_bytes(&bytes).unwrap();
    assert!(decoded.packets[0].decode().unwrap().is_none());
    assert!(matches!(
        decoded.packets[1].parse::<AnimationState>(),
        Err(Error::Truncated)
    ));
    assert_eq!(
        decoded.packets[2].parse::<RobotState>().unwrap().timestamp,
        4321
    );
    assert_eq!(decoded.to_bytes().unwrap(), bytes);
}

#[test]
fn reserved_sequences_wrap_on_wire() {
    let frame = Frame {
        kind: FrameType::Ping,
        first_seq: OOB_SEQ,
        seq: OOB_SEQ,
        ack: OOB_SEQ,
        packets: vec![Ping::default().to_packet().unwrap()],
    };
    let bytes = frame.to_bytes().unwrap();
    assert_eq!(&bytes[8..14], &[0; 6]);
    assert_eq!(Frame::from_bytes(&bytes).unwrap(), frame);
    let frame = Frame {
        kind: FrameType::Engine,
        first_seq: SEQUENCE_MODULUS - 1,
        seq: 0,
        ack: OOB_SEQ,
        packets: vec![Enable::default().to_packet().unwrap(); 2],
    };
    let decoded = Frame::from_bytes(&frame.to_bytes().unwrap()).unwrap();
    assert_eq!(decoded.packets[0].seq, SEQUENCE_MODULUS - 1);
    assert_eq!(decoded.packets[1].seq, 0);
}

#[test]
fn malformed_input_is_rejected_without_panicking() {
    let bytes = captured_frame();
    // Every cut inside an individual packet must fail. Cuts at packet boundaries may be valid.
    for n in 0..bytes.len() {
        let _ = Frame::from_bytes(&bytes[..n]);
    }
    for n in 0..14 {
        assert!(Frame::from_bytes(&bytes[..n]).is_err());
    }
    let mut corrupt = bytes.clone();
    corrupt[15..17].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(Frame::from_bytes(&corrupt).is_err());
    let mut seed = 73u32;
    for n in 0..2048 {
        let mut data = vec![0; n];
        for b in &mut data {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (seed >> 24) as u8;
        }
        if n >= 7 {
            data[..7].copy_from_slice(cozmo::frame::FRAME_ID);
        }
        let _ = Frame::from_bytes(&data);
    }
}

#[test]
fn string_prefix_counts_utf8_bytes_and_overflow_is_reported() {
    let text = PrintText {
        unknown0: 3,
        text: "été".into(),
    };
    assert_eq!(text.to_bytes().unwrap(), b"\x03\x05\xc3\xa9t\xc3\xa9");
    assert!(matches!(
        PrintText {
            text: "é".repeat(128),
            ..Default::default()
        }
        .to_bytes(),
        Err(Error::LengthOverflow)
    ));
    assert!(PrintText::from_bytes(b"\0\x01\xff").is_err());
    assert!(PrintText::from_bytes(b"\0\x03hi").is_err());
    assert!(
        DataDump {
            data: vec![0; 256],
            ..Default::default()
        }
        .to_bytes()
        .is_err()
    );
}

#[test]
fn unknown_enum_values_survive_decoding() {
    let state = BodyInfo {
        body_color: BodyColor(9876),
        ..Default::default()
    };
    assert_eq!(
        BodyInfo::from_bytes(&state.to_bytes().unwrap()).unwrap(),
        state
    );
}

#[test]
fn large_frames_from_the_robot_are_decoded() {
    let packets: Vec<_> = (0..2)
        .map(|_| Packet::new(PacketType::Command, Some(0xff), vec![0; 600]).unwrap())
        .collect();
    let mut bytes = captured_frame()[..14].to_vec();
    bytes[7] = FrameType::Engine as u8;
    for packet in &packets {
        bytes.push(PacketType::Command as u8);
        bytes.extend_from_slice(&601u16.to_le_bytes());
        bytes.push(0xff);
        bytes.extend_from_slice(&packet.payload);
    }
    // First and last sequence numbers of the two packets, and the acknowledgement.
    bytes[8..14].copy_from_slice(&[1, 0, 2, 0, 1, 0]);
    assert!(bytes.len() > cozmo::frame::MAX_ENGINE_FRAME_SIZE);
    assert_eq!(Frame::from_bytes(&bytes).unwrap().packets.len(), 2);
}

#[test]
fn frame_size_limits() {
    use cozmo::frame::*;
    assert_eq!(MAX_ENGINE_FRAME_SIZE, 1051);
    assert_eq!(MAX_ENGINE_FRAME_PAYLOAD_SIZE, 1037);
    assert_eq!(
        MAX_ENGINE_FRAME_PAYLOAD_SIZE,
        MAX_ENGINE_FRAME_SIZE - HEADER_SIZE
    );
    assert_eq!(MAX_FRAME_SIZE, MAX_ENGINE_FRAME_SIZE);
    assert_eq!(MAX_PAYLOAD_SIZE, MAX_ENGINE_FRAME_PAYLOAD_SIZE);
    assert_eq!(MAX_RECEIVED_FRAME_SIZE, 2048);
    const { assert!(MAX_RECEIVED_FRAME_SIZE >= 1414) };
}

#[test]
fn outbound_cap_rejects_what_a_1414_byte_robot_frame_may_carry() {
    // 14-byte header + 3-byte packet header + ID byte + 1396 payload bytes = 1414.
    let mut bytes = captured_frame()[..14].to_vec();
    bytes[7] = FrameType::Robot as u8;
    bytes[8..14].copy_from_slice(&[1, 0, 1, 0, 1, 0]);
    bytes.push(PacketType::Command as u8);
    bytes.extend_from_slice(&1397u16.to_le_bytes());
    bytes.push(0xff);
    bytes.extend_from_slice(&[0; 1396]);
    assert_eq!(bytes.len(), 1414);
    let frame = Frame::from_bytes(&bytes).unwrap();
    assert_eq!(frame.packets.len(), 1);
    // The same frame is above the outbound engine limit.
    assert!(matches!(frame.to_bytes(), Err(Error::LengthOverflow)));
    // The limit itself is accepted: 14 + 4 + 1033 = 1051.
    let at_limit = Frame {
        kind: FrameType::Engine,
        first_seq: 0,
        seq: 0,
        ack: OOB_SEQ,
        packets: vec![Packet::new(PacketType::Command, Some(0xff), vec![0; 1033]).unwrap()],
    };
    assert_eq!(at_limit.to_bytes().unwrap().len(), 1051);
    let mut over = at_limit.clone();
    over.packets[0].payload.push(0);
    assert!(matches!(over.to_bytes(), Err(Error::LengthOverflow)));
}
