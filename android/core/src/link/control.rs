//! Connected-mode control messages carried in link packets (port of `link/control.py`).
//!
//! Payload layout (big-endian): from(8) | to(8) | fields. The session id is the packet's
//! `transfer_id`; `index` is always 0. Trailing payload bytes (zero padding to the slot
//! capacity) are ignored on decode.

use super::callsign;
use super::packets::{Packet, PacketType};

/// Why a session ends (wire byte 0..=4; values outside this range are rejected).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DisconnectReason {
    Done = 0,
    Abort = 1,
    Timeout = 2,
    Declined = 3,
    Blocked = 4,
}

impl DisconnectReason {
    pub fn from_u8(v: u8) -> Option<DisconnectReason> {
        Some(match v {
            0 => DisconnectReason::Done,
            1 => DisconnectReason::Abort,
            2 => DisconnectReason::Timeout,
            3 => DisconnectReason::Declined,
            4 => DisconnectReason::Blocked,
            _ => return None,
        })
    }
}

/// CONNECT: `attempt` (u8) and `max_profile_id` (u8). `max_profile_id` also carries the operator's
/// family choice (see `hfcore::session::profile_select`, Task 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connect {
    pub from_call: String,
    pub to_call: String,
    pub session_id: u8,
    pub attempt: u8,
    pub max_profile_id: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accept {
    pub from_call: String,
    pub to_call: String,
    pub session_id: u8,
    pub profile_id: u8,
    pub snr_db: i8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ack {
    pub from_call: String,
    pub to_call: String,
    pub session_id: u8,
    pub received: u16,
    pub needed: u16,
    pub decoded: bool,
    pub snr_db: i8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disconnect {
    pub from_call: String,
    pub to_call: String,
    pub session_id: u8,
    pub reason: DisconnectReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Over {
    pub from_call: String,
    pub to_call: String,
    pub session_id: u8,
    pub frames_in_burst: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlMessage {
    Connect(Connect),
    Accept(Accept),
    Ack(Ack),
    Disconnect(Disconnect),
    Over(Over),
}

/// Bytes of the two packed callsigns that open every control payload.
const CALLS: usize = 16;

impl ControlMessage {
    pub fn from_call(&self) -> &str {
        match self {
            ControlMessage::Connect(m) => &m.from_call,
            ControlMessage::Accept(m) => &m.from_call,
            ControlMessage::Ack(m) => &m.from_call,
            ControlMessage::Disconnect(m) => &m.from_call,
            ControlMessage::Over(m) => &m.from_call,
        }
    }

    pub fn to_call(&self) -> &str {
        match self {
            ControlMessage::Connect(m) => &m.to_call,
            ControlMessage::Accept(m) => &m.to_call,
            ControlMessage::Ack(m) => &m.to_call,
            ControlMessage::Disconnect(m) => &m.to_call,
            ControlMessage::Over(m) => &m.to_call,
        }
    }

    pub fn session_id(&self) -> u8 {
        match self {
            ControlMessage::Connect(m) => m.session_id,
            ControlMessage::Accept(m) => m.session_id,
            ControlMessage::Ack(m) => m.session_id,
            ControlMessage::Disconnect(m) => m.session_id,
            ControlMessage::Over(m) => m.session_id,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            ControlMessage::Connect(_) => "connect",
            ControlMessage::Accept(_) => "accept",
            ControlMessage::Ack(_) => "ack",
            ControlMessage::Disconnect(_) => "disconnect",
            ControlMessage::Over(_) => "over",
        }
    }

    fn packet_type(&self) -> PacketType {
        match self {
            ControlMessage::Connect(_) => PacketType::Connect,
            ControlMessage::Accept(_) => PacketType::Accept,
            ControlMessage::Ack(_) => PacketType::Ack,
            ControlMessage::Disconnect(_) => PacketType::Disconnect,
            ControlMessage::Over(_) => PacketType::Over,
        }
    }
}

/// Build the packet for a control message. Panics if a callsign is invalid (the Python
/// reference raises `ValueError`); callers validate callsigns with `callsign::normalize` first.
pub fn to_packet(msg: &ControlMessage) -> Packet {
    let mut payload = Vec::with_capacity(CALLS + 6);
    payload.extend_from_slice(&callsign::pack(msg.from_call()));
    payload.extend_from_slice(&callsign::pack(msg.to_call()));
    match msg {
        ControlMessage::Connect(m) => payload.extend_from_slice(&[m.attempt, m.max_profile_id]),
        ControlMessage::Accept(m) => payload.extend_from_slice(&[m.profile_id, m.snr_db as u8]),
        ControlMessage::Ack(m) => {
            payload.extend_from_slice(&m.received.to_be_bytes());
            payload.extend_from_slice(&m.needed.to_be_bytes());
            payload.push(m.decoded as u8);
            payload.push(m.snr_db as u8);
        }
        ControlMessage::Disconnect(m) => payload.push(m.reason as u8),
        ControlMessage::Over(m) => payload.push(m.frames_in_burst),
    }
    Packet {
        ptype: msg.packet_type(),
        transfer_id: msg.session_id(),
        index: 0,
        payload,
    }
}

/// Parse a control packet. `None` for non-control types, short payloads, invalid callsigns,
/// an ACK whose `decoded` byte is not 0 or 1, or a DISCONNECT reason outside 0..=4.
pub fn from_packet(pkt: &Packet) -> Option<ControlMessage> {
    let fields_len = match pkt.ptype {
        PacketType::Connect | PacketType::Accept => 2,
        PacketType::Ack => 6,
        PacketType::Disconnect | PacketType::Over => 1,
        _ => return None,
    };
    let p = &pkt.payload;
    if p.len() < CALLS + fields_len {
        return None;
    }
    let from_call = callsign::unpack(&p[0..8]);
    let to_call = callsign::unpack(&p[8..16]);
    if from_call.is_empty() || to_call.is_empty() {
        return None;
    }
    let f = &p[CALLS..CALLS + fields_len];
    let session_id = pkt.transfer_id;
    Some(match pkt.ptype {
        PacketType::Connect => ControlMessage::Connect(Connect {
            from_call,
            to_call,
            session_id,
            attempt: f[0],
            max_profile_id: f[1],
        }),
        PacketType::Accept => ControlMessage::Accept(Accept {
            from_call,
            to_call,
            session_id,
            profile_id: f[0],
            snr_db: f[1] as i8,
        }),
        PacketType::Ack => {
            if f[4] > 1 {
                return None;
            }
            ControlMessage::Ack(Ack {
                from_call,
                to_call,
                session_id,
                received: u16::from_be_bytes([f[0], f[1]]),
                needed: u16::from_be_bytes([f[2], f[3]]),
                decoded: f[4] == 1,
                snr_db: f[5] as i8,
            })
        }
        PacketType::Disconnect => ControlMessage::Disconnect(Disconnect {
            from_call,
            to_call,
            session_id,
            reason: DisconnectReason::from_u8(f[0])?,
        }),
        PacketType::Over => ControlMessage::Over(Over {
            from_call,
            to_call,
            session_id,
            frames_in_burst: f[0],
        }),
        _ => return None,
    })
}

/// Python's `_round_snr`: round half to even, clamp to -128..=127; non-finite values become 0.
pub fn clamp_snr(v: f64) -> i8 {
    if !v.is_finite() {
        return 0;
    }
    v.round_ties_even().clamp(-128.0, 127.0) as i8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::packets;

    fn through_slot(msg: &ControlMessage, size: usize) -> Option<ControlMessage> {
        let raw = packets::pack(&to_packet(msg), size);
        from_packet(&packets::unpack(&raw)?)
    }

    fn samples() -> Vec<ControlMessage> {
        vec![
            ControlMessage::Connect(Connect {
                from_call: "ZL1ABC".into(),
                to_call: "ZL2XYZ".into(),
                session_id: 7,
                attempt: 2,
                max_profile_id: 2,
            }),
            ControlMessage::Accept(Accept {
                from_call: "ZL2XYZ".into(),
                to_call: "ZL1ABC".into(),
                session_id: 7,
                profile_id: 1,
                snr_db: -5,
            }),
            ControlMessage::Ack(Ack {
                from_call: "ZL2XYZ".into(),
                to_call: "ZL1ABC".into(),
                session_id: 7,
                received: 300,
                needed: 1000,
                decoded: true,
                snr_db: 12,
            }),
            ControlMessage::Ack(Ack {
                from_call: "ZL2XYZ".into(),
                to_call: "ZL1ABC".into(),
                session_id: 255,
                received: 0,
                needed: 65535,
                decoded: false,
                snr_db: -128,
            }),
            ControlMessage::Disconnect(Disconnect {
                from_call: "ZL1ABC".into(),
                to_call: "ZL2XYZ".into(),
                session_id: 7,
                reason: DisconnectReason::Blocked,
            }),
            ControlMessage::Over(Over {
                from_call: "ZL1ABC".into(),
                to_call: "ZL2XYZ".into(),
                session_id: 7,
                frames_in_burst: 48,
            }),
        ]
    }

    #[test]
    fn roundtrip() {
        for msg in samples() {
            let pkt = to_packet(&msg);
            assert_eq!(pkt.transfer_id, msg.session_id());
            assert_eq!(pkt.index, 0);
            assert!(pkt.payload.len() <= 36);
            assert_eq!(through_slot(&msg, 42), Some(msg.clone()));
        }
    }

    #[test]
    fn over_roundtrips_in_fast_slot() {
        let msg = ControlMessage::Over(Over {
            from_call: "ZL1ABC".into(),
            to_call: "ZL2XYZ".into(),
            session_id: 3,
            frames_in_burst: 5,
        });
        assert_eq!(through_slot(&msg, 63), Some(msg.clone()));
    }

    #[test]
    fn snr_clamps() {
        assert_eq!(clamp_snr(300.0), 127);
        assert_eq!(clamp_snr(-300.0), -128);
        assert_eq!(clamp_snr(f64::NAN), 0);
        assert_eq!(clamp_snr(f64::INFINITY), 0);
        assert_eq!(clamp_snr(2.5), 2);
        assert_eq!(clamp_snr(3.5), 4);
    }

    #[test]
    fn packet_types() {
        assert_eq!(PacketType::Over as u8, 8);
        let over = ControlMessage::Over(Over {
            from_call: "A1A".into(),
            to_call: "B1B".into(),
            session_id: 1,
            frames_in_burst: 1,
        });
        assert_eq!(to_packet(&over).ptype, PacketType::Over);
        let connect = ControlMessage::Connect(Connect {
            from_call: "A1A".into(),
            to_call: "B1B".into(),
            session_id: 1,
            attempt: 0,
            max_profile_id: 2,
        });
        assert_eq!(to_packet(&connect).ptype, PacketType::Connect);
    }

    #[test]
    fn data_packet_is_none() {
        let pkt = Packet { ptype: PacketType::Data, transfer_id: 1, index: 0, payload: vec![0; 36] };
        assert!(from_packet(&pkt).is_none());
    }

    #[test]
    fn bad_callsign_code_is_none() {
        let mut payload = vec![0xff; 8];
        payload.extend_from_slice(&callsign::pack("B1B"));
        payload.extend_from_slice(&[0, 2]);
        let pkt = Packet { ptype: PacketType::Connect, transfer_id: 1, index: 0, payload };
        assert!(from_packet(&pkt).is_none());
    }

    #[test]
    fn empty_callsign_is_none() {
        let mut payload = vec![0u8; 8];
        payload.extend_from_slice(&callsign::pack("B1B"));
        payload.extend_from_slice(&[0, 2]);
        let pkt = Packet { ptype: PacketType::Connect, transfer_id: 1, index: 0, payload };
        assert!(from_packet(&pkt).is_none());
    }

    #[test]
    fn short_payload_is_none() {
        let mut payload = callsign::pack("A1A").to_vec();
        payload.extend_from_slice(&callsign::pack("B1B"));
        payload.push(0);
        let pkt = Packet { ptype: PacketType::Connect, transfer_id: 1, index: 0, payload };
        assert!(from_packet(&pkt).is_none());
    }

    #[test]
    fn bad_reason_is_none() {
        let mut payload = callsign::pack("A1A").to_vec();
        payload.extend_from_slice(&callsign::pack("B1B"));
        payload.push(9);
        let pkt = Packet { ptype: PacketType::Disconnect, transfer_id: 1, index: 0, payload };
        assert!(from_packet(&pkt).is_none());
    }

    #[test]
    fn bad_ack_decoded_byte_is_none() {
        let mut payload = callsign::pack("A1A").to_vec();
        payload.extend_from_slice(&callsign::pack("B1B"));
        payload.extend_from_slice(&[0, 1, 0, 2, 2, 0]);
        let pkt = Packet { ptype: PacketType::Ack, transfer_id: 1, index: 0, payload };
        assert!(from_packet(&pkt).is_none());
    }

    /// Deterministic pseudo-random field values (no extra dependency): every message must
    /// round-trip at both slot sizes.
    #[test]
    fn random_fields_roundtrip() {
        let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let calls = ["ZL1ABC", "W1AW", "VK2/ZL1ABC", "9A1CBL", "N0CALL"];
        for _ in 0..500 {
            let a = next();
            let from = calls[(a % 5) as usize].to_string();
            let to = calls[((a >> 8) % 5) as usize].to_string();
            let sid = (a >> 16) as u8;
            let msg = match (a >> 24) % 5 {
                0 => ControlMessage::Connect(Connect {
                    from_call: from, to_call: to, session_id: sid,
                    attempt: (a >> 32) as u8, max_profile_id: (a >> 40) as u8,
                }),
                1 => ControlMessage::Accept(Accept {
                    from_call: from, to_call: to, session_id: sid,
                    profile_id: (a >> 32) as u8, snr_db: (a >> 40) as i8,
                }),
                2 => ControlMessage::Ack(Ack {
                    from_call: from, to_call: to, session_id: sid,
                    received: (a >> 32) as u16, needed: (a >> 48) as u16,
                    decoded: (a >> 60) & 1 == 1, snr_db: (a >> 40) as i8,
                }),
                3 => ControlMessage::Disconnect(Disconnect {
                    from_call: from, to_call: to, session_id: sid,
                    reason: DisconnectReason::from_u8(((a >> 32) % 5) as u8).unwrap(),
                }),
                _ => ControlMessage::Over(Over {
                    from_call: from, to_call: to, session_id: sid,
                    frames_in_burst: (a >> 32) as u8,
                }),
            };
            assert_eq!(through_slot(&msg, 42), Some(msg.clone()), "{msg:?}");
            assert_eq!(through_slot(&msg, 63), Some(msg.clone()), "{msg:?}");
        }
    }
}
