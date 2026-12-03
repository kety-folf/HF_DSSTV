//! Link-layer packets filling one LDPC codeword payload (port of `link/packets.py`).
//! Layout: type(1) | transfer_id(1) | index(2, big-endian) | payload (size-6,
//! zero-padded) | crc16(2, big-endian). The CRC covers all preceding bytes.

use super::crc::crc16;

pub const PACKET_OVERHEAD: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketType {
    ImageHeader = 1,
    Data = 2,
    Connect = 3,
    Accept = 4,
    Ack = 5,
    Disconnect = 6,
    CompactHeader = 7,
    Over = 8,
}

impl PacketType {
    pub fn from_u8(v: u8) -> Option<PacketType> {
        Some(match v {
            1 => PacketType::ImageHeader,
            2 => PacketType::Data,
            3 => PacketType::Connect,
            4 => PacketType::Accept,
            5 => PacketType::Ack,
            6 => PacketType::Disconnect,
            7 => PacketType::CompactHeader,
            8 => PacketType::Over,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub ptype: PacketType,
    pub transfer_id: u8,
    pub index: u16,
    pub payload: Vec<u8>,
}

/// Pack to exactly `size` bytes. Panics if `size < PACKET_OVERHEAD` or the payload
/// does not fit (the Python reference raises ValueError).
pub fn pack(pkt: &Packet, size: usize) -> Vec<u8> {
    assert!(size >= PACKET_OVERHEAD, "packet size must be at least {PACKET_OVERHEAD}");
    let capacity = size - PACKET_OVERHEAD;
    assert!(pkt.payload.len() <= capacity, "payload too long: {} > {capacity}", pkt.payload.len());
    let mut out = Vec::with_capacity(size);
    out.push(pkt.ptype as u8);
    out.push(pkt.transfer_id);
    out.extend_from_slice(&pkt.index.to_be_bytes());
    out.extend_from_slice(&pkt.payload);
    out.resize(4 + capacity, 0);
    let c = crc16(&out);
    out.extend_from_slice(&c.to_be_bytes());
    out
}

/// None if too short, CRC mismatch or unknown type.
pub fn unpack(data: &[u8]) -> Option<Packet> {
    if data.len() < PACKET_OVERHEAD {
        return None;
    }
    let (body, tail) = data.split_at(data.len() - 2);
    if crc16(body) != u16::from_be_bytes([tail[0], tail[1]]) {
        return None;
    }
    Some(Packet {
        ptype: PacketType::from_u8(body[0])?,
        transfer_id: body[1],
        index: u16::from_be_bytes([body[2], body[3]]),
        payload: body[4..].to_vec(),
    })
}
