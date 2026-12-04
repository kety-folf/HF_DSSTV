//! Parity with Python `hf_dsstv.link.control` (fixture: `tests/golden/data/control.json`).
mod common;
use common::{hex, load_json, to_hex};
use hfcore::link::control::{
    self, Accept, Ack, Connect, ControlMessage, Disconnect, DisconnectReason, Over,
};
use hfcore::link::packets::{self, Packet, PacketType};

fn build(case: &serde_json::Value) -> ControlMessage {
    let from_call = case["from_call"].as_str().unwrap().to_string();
    let to_call = case["to_call"].as_str().unwrap().to_string();
    let session_id = case["session_id"].as_u64().unwrap() as u8;
    let u = |k: &str| case[k].as_i64().unwrap();
    match case["kind"].as_str().unwrap() {
        "connect" => ControlMessage::Connect(Connect {
            from_call,
            to_call,
            session_id,
            attempt: u("attempt") as u8,
            max_profile_id: u("max_profile_id") as u8,
        }),
        "accept" => ControlMessage::Accept(Accept {
            from_call,
            to_call,
            session_id,
            profile_id: u("profile_id") as u8,
            snr_db: u("snr_db") as i8,
        }),
        "ack" => ControlMessage::Ack(Ack {
            from_call,
            to_call,
            session_id,
            received: u("received") as u16,
            needed: u("needed") as u16,
            decoded: case["decoded"].as_bool().unwrap(),
            snr_db: u("snr_db") as i8,
        }),
        "disconnect" => ControlMessage::Disconnect(Disconnect {
            from_call,
            to_call,
            session_id,
            reason: DisconnectReason::from_u8(u("reason") as u8).unwrap(),
        }),
        "over" => ControlMessage::Over(Over {
            from_call,
            to_call,
            session_id,
            frames_in_burst: u("frames_in_burst") as u8,
        }),
        other => panic!("unknown kind {other}"),
    }
}

#[test]
fn control_messages_match_python_bytes() {
    let fx = load_json("control");
    let cases = fx["messages"].as_array().unwrap();
    assert!(cases.len() >= 10);
    for case in cases {
        let msg = build(case);
        let pkt = control::to_packet(&msg);
        assert_eq!(pkt.ptype as u8 as u64, case["ptype"].as_u64().unwrap());
        assert_eq!(to_hex(&pkt.payload), case["payload_hex"].as_str().unwrap(), "{}", msg.kind());
        for (slot, size) in [("robust", 42usize), ("fast", 63usize)] {
            let raw = packets::pack(&pkt, size);
            assert_eq!(to_hex(&raw), case["packed"][slot].as_str().unwrap(), "{} {slot}", msg.kind());
            // Python's bytes decode back to the same message.
            let back = control::from_packet(&packets::unpack(&hex(case["packed"][slot].as_str().unwrap())).unwrap());
            assert_eq!(back, Some(msg.clone()));
        }
    }
}

#[test]
fn rejected_packets_match_python() {
    let fx = load_json("control");
    for case in fx["rejected"].as_array().unwrap() {
        let ptype = PacketType::from_u8(case["ptype"].as_u64().unwrap() as u8).unwrap();
        let pkt = Packet {
            ptype,
            transfer_id: case["transfer_id"].as_u64().unwrap() as u8,
            index: 0,
            payload: hex(case["payload_hex"].as_str().unwrap()),
        };
        let none = control::from_packet(&pkt).is_none();
        assert_eq!(none, case["from_packet_is_none"].as_bool().unwrap(), "{}", case["name"]);
    }
}
