//! Firmware v2381 payloads, with little-endian codecs generated from PyCozmo.
mod generated;
pub mod wire;
use crate::{Error, Result};
pub use generated::*;
use wire::Wire;

pub const FIRMWARE_VERSION: u16 = 2381;
/// Sequence modulus (0..65534); 65534 and 65535 are reserved by the transport.
pub const SEQUENCE_MODULUS: u16 = 0xfffe;
pub const OOB_SEQ: u16 = 0xffff;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketType {
    Connect = 2,
    Disconnect = 3,
    Command = 4,
    Event = 5,
    Keyframe = 10,
    Ping = 11,
}
impl TryFrom<u8> for PacketType {
    type Error = Error;
    fn try_from(value: u8) -> Result<Self> {
        match value {
            2 => Ok(Self::Connect),
            3 => Ok(Self::Disconnect),
            4 => Ok(Self::Command),
            5 => Ok(Self::Event),
            10 => Ok(Self::Keyframe),
            11 => Ok(Self::Ping),
            _ => Err(Error::Invalid("packet type")),
        }
    }
}
impl PacketType {
    pub fn is_oob(self) -> bool {
        (self as u8) >= Self::Event as u8
    }
    pub fn has_id(self) -> bool {
        matches!(self, Self::Command | Self::Event)
    }
}

/// A raw packet retains unknown message IDs and firmware-specific payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub kind: PacketType,
    pub id: Option<u8>,
    pub payload: Vec<u8>,
    pub seq: u16,
    pub ack: u16,
}
impl Packet {
    pub fn new(kind: PacketType, id: Option<u8>, payload: Vec<u8>) -> Result<Self> {
        if kind.has_id() != id.is_some() {
            return Err(Error::Invalid("packet ID"));
        }
        Ok(Self {
            kind,
            id,
            payload,
            seq: OOB_SEQ,
            ack: OOB_SEQ,
        })
    }
    pub fn is_oob(&self) -> bool {
        self.kind.is_oob()
    }
    pub fn is_from_robot(&self) -> bool {
        match self.id {
            Some(id) => id >= 0xb0,
            None => {
                self.kind == PacketType::Connect || (self.kind == PacketType::Ping && self.seq > 0)
            }
        }
    }
    pub fn parse<M: Message>(&self) -> Result<M> {
        if self.kind != M::PACKET_TYPE || self.id != M::ID {
            return Err(Error::Invalid("message type"));
        }
        M::from_bytes(&self.payload)
    }
}
pub trait Message: Wire {
    const PACKET_TYPE: PacketType;
    const ID: Option<u8>;
    fn to_packet(&self) -> Result<Packet> {
        Packet::new(Self::PACKET_TYPE, Self::ID, self.to_bytes()?)
    }
}
