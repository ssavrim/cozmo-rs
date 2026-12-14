//! UDP datagram framing. Each packet is decoded inside its own length boundary.
use crate::{
    Error, Result,
    protocol::{
        OOB_SEQ, Packet, PacketType, SEQUENCE_MODULUS,
        wire::{Reader, Wire},
    },
};

pub const FRAME_ID: &[u8; 7] = b"COZ\x03RE\x01";
pub const HEADER_SIZE: usize = 14;
/// Largest frame the engine (this library, as a client) sends: 1051 bytes.
/// [`Frame::to_bytes`] rejects larger frames. A server conservatively applies the
/// same limit to the `Robot` frames it emits.
pub const MAX_ENGINE_FRAME_SIZE: usize = 1051;
/// Largest total packet payload of an outbound engine frame: the engine frame limit
/// minus the [`HEADER_SIZE`]-byte header (1037 bytes).
pub const MAX_ENGINE_FRAME_PAYLOAD_SIZE: usize = MAX_ENGINE_FRAME_SIZE - HEADER_SIZE;
/// Alias of [`MAX_ENGINE_FRAME_SIZE`]; it limits outbound frames only.
pub const MAX_FRAME_SIZE: usize = MAX_ENGINE_FRAME_SIZE;
/// Alias of [`MAX_ENGINE_FRAME_PAYLOAD_SIZE`]; it limits outbound frames only.
pub const MAX_PAYLOAD_SIZE: usize = MAX_ENGINE_FRAME_PAYLOAD_SIZE;
/// Largest datagram accepted (the receive buffer holds one byte more, to detect
/// oversized datagrams). It is distinct from
/// the outbound engine limit: the robot sends frames larger than 1051 bytes (camera
/// images; 1414 bytes have been observed), so it must stay at least 1414.
pub const MAX_RECEIVED_FRAME_SIZE: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    Reset = 1,
    ResetAck = 2,
    Fin = 3,
    EngineAct = 4,
    Engine = 7,
    Robot = 9,
    Ping = 11,
}
impl TryFrom<u8> for FrameType {
    type Error = Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Reset),
            2 => Ok(Self::ResetAck),
            3 => Ok(Self::Fin),
            4 => Ok(Self::EngineAct),
            7 => Ok(Self::Engine),
            9 => Ok(Self::Robot),
            11 => Ok(Self::Ping),
            _ => Err(Error::Invalid("frame type")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameType,
    pub first_seq: u16,
    pub seq: u16,
    pub ack: u16,
    pub packets: Vec<Packet>,
}
impl Frame {
    pub fn reset() -> Self {
        Self {
            kind: FrameType::Reset,
            first_seq: 0,
            seq: 0,
            ack: OOB_SEQ,
            packets: vec![],
        }
    }
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut out = FRAME_ID.to_vec();
        (self.kind as u8).write(&mut out)?;
        self.first_seq.wrapping_add(1).write(&mut out)?;
        self.seq.wrapping_add(1).write(&mut out)?;
        self.ack.wrapping_add(1).write(&mut out)?;
        match self.kind {
            FrameType::Engine | FrameType::Robot => {
                for packet in &self.packets {
                    if packet.kind.has_id() != packet.id.is_some() {
                        return Err(Error::Invalid("packet ID"));
                    }
                    (packet.kind as u8).write(&mut out)?;
                    let n = packet.payload.len() + usize::from(packet.id.is_some());
                    u16::try_from(n)
                        .map_err(|_| Error::LengthOverflow)?
                        .write(&mut out)?;
                    if let Some(id) = packet.id {
                        id.write(&mut out)?;
                    }
                    out.extend_from_slice(&packet.payload);
                }
            }
            FrameType::Ping => {
                let packet = self.single_packet()?;
                if packet.kind != PacketType::Ping || packet.payload.len() != 17 {
                    return Err(Error::Invalid("ping frame"));
                }
                out.extend_from_slice(&packet.payload);
            }
            FrameType::EngineAct => {
                let packet = self.single_packet()?;
                match packet.kind {
                    PacketType::Command => packet
                        .id
                        .ok_or(Error::Invalid("command ID"))?
                        .write(&mut out)?,
                    PacketType::Disconnect if packet.payload.is_empty() => 3u8.write(&mut out)?,
                    _ => return Err(Error::Invalid("action packet")),
                }
                out.extend_from_slice(&packet.payload);
            }
            FrameType::Reset | FrameType::ResetAck | FrameType::Fin => {
                if !self.packets.is_empty() {
                    return Err(Error::Invalid("control frame payload"));
                }
            }
        }
        if out.len() > MAX_ENGINE_FRAME_SIZE {
            return Err(Error::LengthOverflow);
        }
        Ok(out)
    }
    fn single_packet(&self) -> Result<&Packet> {
        if self.packets.len() != 1 {
            return Err(Error::Invalid("frame packet count"));
        }
        Ok(&self.packets[0])
    }
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        if data.len() > MAX_RECEIVED_FRAME_SIZE {
            return Err(Error::LengthOverflow);
        }
        let mut reader = Reader::new(data);
        if reader.take(7)? != FRAME_ID {
            return Err(Error::Invalid("frame magic"));
        }
        let kind = FrameType::try_from(u8::read(&mut reader)?)?;
        let first_seq = u16::read(&mut reader)?.wrapping_sub(1);
        let seq = u16::read(&mut reader)?.wrapping_sub(1);
        let ack = u16::read(&mut reader)?.wrapping_sub(1);
        let mut packets = Vec::new();
        let mut next = first_seq;
        match kind {
            FrameType::Engine | FrameType::Robot => {
                while reader.remaining() > 0 {
                    let packet_kind = PacketType::try_from(u8::read(&mut reader)?)?;
                    let length = u16::read(&mut reader)? as usize;
                    let mut payload = Reader::new(reader.take(length)?);
                    let id = if packet_kind.has_id() {
                        Some(u8::read(&mut payload)?)
                    } else {
                        None
                    };
                    let bytes = payload.take(payload.remaining())?.to_vec();
                    let mut packet = Packet::new(packet_kind, id, bytes)?;
                    packet.seq = next;
                    packet.ack = ack;
                    if !packet.is_oob() {
                        next = next_sequence(next)?;
                    }
                    packets.push(packet);
                }
                if seq != OOB_SEQ
                    && !packets.is_empty()
                    && next != next_sequence(seq)?
                    && packets.last().is_none_or(|p| p.kind != PacketType::Ping)
                {
                    return Err(Error::Invalid("frame sequence range"));
                }
            }
            FrameType::Ping => {
                let bytes = reader.take(17)?.to_vec();
                packets.push(Packet::new(PacketType::Ping, None, bytes)?);
            }
            FrameType::EngineAct => {
                let id = u8::read(&mut reader)?;
                let bytes = reader.take(reader.remaining())?.to_vec();
                let mut packet = if id == 3 && bytes.is_empty() {
                    Packet::new(PacketType::Disconnect, None, bytes)?
                } else {
                    Packet::new(PacketType::Command, Some(id), bytes)?
                };
                packet.seq = first_seq;
                packet.ack = ack;
                if seq != OOB_SEQ && seq != first_seq {
                    return Err(Error::Invalid("action frame sequence"));
                }
                packets.push(packet);
            }
            FrameType::Reset | FrameType::ResetAck | FrameType::Fin => {}
        }
        if reader.remaining() != 0 {
            return Err(Error::Invalid("trailing frame bytes"));
        }
        Ok(Self {
            kind,
            first_seq,
            seq,
            ack,
            packets,
        })
    }
}
pub(crate) fn next_sequence(seq: u16) -> Result<u16> {
    if seq >= SEQUENCE_MODULUS {
        return Err(Error::Invalid("reliable sequence"));
    }
    Ok(((seq as u32 + 1) % SEQUENCE_MODULUS as u32) as u16)
}
