//! Parity with Python: every committed ARQ trace (`tests/golden/data/arq_trace_*.json`,
//! written by `make_golden.py arq` from the Python sender/receiver under the interop harness)
//! replays action-for-action through the Rust sessions. Runs without Python.
//! Comparison: exact for bytes, names, texts and ids; 1e-9 for delays.
use std::fs;
use std::path::Path;

use hfcore::link::control::{self, Connect};
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets;
use hfcore::modem::frames::DecodedFrame;
use hfcore::modem::params::profile_by_id;
use hfcore::picture::transfer::ImageHeader;
use hfcore::session::actions::{Action, SessionEvent};
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::arq_receiver::ArqReceiver;
use hfcore::session::arq_sender::ArqSender;
use hfcore::session::profile_select::Family;
use serde_json::{json, Value};

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn class_of(s: &str) -> FrameClass {
    match s {
        "control" => FrameClass::Control,
        "data" => FrameClass::Data,
        "header" => FrameClass::Header,
        other => panic!("unknown frame class {other}"),
    }
}

fn class_name(fc: &FrameClass) -> &'static str {
    match fc {
        FrameClass::Control => "control",
        FrameClass::Data => "data",
        FrameClass::Header => "header",
    }
}

fn header_of(v: &Value) -> ImageHeader {
    ImageHeader {
        from_call: v["from_call"].as_str().unwrap().into(),
        to_call: v["to_call"].as_str().unwrap().into(),
        transfer_id: v["transfer_id"].as_u64().unwrap() as _,
        profile_id: v["profile_id"].as_u64().unwrap() as _,
        width: v["width"].as_u64().unwrap() as _,
        height: v["height"].as_u64().unwrap() as _,
        length: v["length"].as_u64().unwrap() as _,
        strip_index: v["strip_index"].as_u64().unwrap() as _,
        strip_count: v["strip_count"].as_u64().unwrap() as _,
    }
}

fn header_json(h: &ImageHeader) -> Value {
    json!({
        "from_call": h.from_call, "to_call": h.to_call, "transfer_id": h.transfer_id,
        "profile_id": h.profile_id, "width": h.width, "height": h.height, "length": h.length,
        "strip_index": h.strip_index, "strip_count": h.strip_count,
    })
}

fn enc_action(a: &Action) -> Value {
    match a {
        Action::Transmit(t) => json!({
            "t": "transmit", "tx_id": t.tx_id, "cw_id": t.cw_id, "busy": t.needs_busy_check,
            "frames": t.frames.iter().map(|(pid, fc, pk)| json!({
                "profile": pid, "class": class_name(fc),
                "packets": pk.iter().map(|p| hex(p)).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }),
        Action::SetTimer { name, delay_s } => json!({"t": "set_timer", "name": name, "delay": delay_s}),
        Action::CancelTimer { name } => json!({"t": "cancel_timer", "name": name}),
        Action::Notify(ev) => match ev {
            SessionEvent::StateChanged { state, detail } => json!({
                "t": "notify", "kind": "state_changed", "state": state, "detail": detail}),
            SessionEvent::Progress { received, needed } => json!({
                "t": "notify", "kind": "progress", "received": received, "needed": needed}),
            SessionEvent::Completed { header } => json!({
                "t": "notify", "kind": "completed", "header": header_json(header)}),
            SessionEvent::Failed { reason } => json!({
                "t": "notify", "kind": "failed", "reason": reason}),
        },
    }
}

/// Python's floats compare to 1e-9; every other value must match exactly.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() <= 1e-9,
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).map_or(false, |w| same(v, w)))
        }
        _ => a == b,
    }
}

enum Station {
    Sender(ArqSender),
    Receiver(ArqReceiver),
}

fn build(station: &str, ctor: &Value) -> Station {
    let cfg = ArqConfig::default();
    match station {
        "sender" => {
            let image = unhex(ctor["image"].as_str().unwrap());
            let s = ArqSender::new(
                ctor["my_call"].as_str().unwrap(),
                ctor["their_call"].as_str().unwrap(),
                ctor["session_id"].as_u64().unwrap() as u8,
                &image,
                header_of(&ctor["header"]),
                cfg,
                Family::B,
            )
            .unwrap();
            Station::Sender(s)
        }
        "receiver" => {
            let c = &ctor["connect"];
            let connect = Connect {
                from_call: c["from_call"].as_str().unwrap().into(),
                to_call: c["to_call"].as_str().unwrap().into(),
                session_id: c["session_id"].as_u64().unwrap() as u8,
                attempt: c["attempt"].as_u64().unwrap() as u8,
                max_profile_id: c["max_profile_id"].as_u64().unwrap() as u8,
            };
            let r = ArqReceiver::new(
                ctor["my_call"].as_str().unwrap(),
                &connect,
                ctor["snr"].as_f64().unwrap(),
                ctor["auto_accept"].as_bool().unwrap(),
                cfg,
            )
            .unwrap();
            Station::Receiver(r)
        }
        other => panic!("unknown station {other}"),
    }
}

fn control_of(packet: &Value) -> control::ControlMessage {
    let p = packets::unpack(&unhex(packet.as_str().unwrap())).expect("control packet unpacks");
    control::from_packet(&p).expect("control message decodes")
}

fn data_of(input: &Value) -> DecodedFrame {
    DecodedFrame {
        profile: profile_by_id(input["profile"].as_u64().unwrap() as u8).unwrap(),
        class: class_of(input["class"].as_str().unwrap()),
        payloads: input["payloads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().map(unhex))
            .collect(),
        snr_db: input["snr"].as_f64().unwrap(),
        freq_offset_hz: 0.0,
        start_sample: 0,
        cells: Vec::new(),
    }
}

fn feed(st: &mut Station, input: &Value) -> Vec<Action> {
    let op = input["op"].as_str().unwrap();
    match st {
        Station::Sender(s) => match op {
            "start" => s.start(),
            "tx_done" => s.on_tx_done(input["id"].as_u64().unwrap() as u32),
            "timer" => s.on_timer(input["name"].as_str().unwrap()),
            "control" => s.on_control(&control_of(&input["packet"]), input["snr"].as_f64().unwrap()),
            "abort" => s.abort(),
            other => panic!("sender cannot take {other}"),
        },
        Station::Receiver(r) => match op {
            "start" => r.start(),
            "accept" => r.accept(),
            "decline" => r.decline(),
            "abort" => r.abort(),
            "tx_done" => r.on_tx_done(input["id"].as_u64().unwrap() as u32),
            "timer" => r.on_timer(input["name"].as_str().unwrap()),
            "control" => r.on_control(&control_of(&input["packet"]), input["snr"].as_f64().unwrap()),
            "data" => r.on_data_frame(&data_of(input)),
            other => panic!("receiver cannot take {other}"),
        },
    }
}

#[test]
fn arq_traces_replay_identically() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/data");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            n.starts_with("arq_trace_") && n.ends_with(".json")
        })
        .collect();
    files.sort();
    assert_eq!(files.len(), 50, "expected 25 scenarios x 2 stations");

    let mut calls = 0usize;
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let doc: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        let mut st = build(doc["station"].as_str().unwrap(), &doc["ctor"]);
        for (i, step) in doc["steps"].as_array().unwrap().iter().enumerate() {
            let got: Vec<Value> = feed(&mut st, &step["in"]).iter().map(enc_action).collect();
            let want = step["out"].as_array().unwrap();
            let ok = got.len() == want.len() && got.iter().zip(want).all(|(g, w)| same(g, w));
            assert!(ok, "{name} call {i} ({}):\n got  {got:?}\n want {want:?}", step["in"]["op"]);
            calls += 1;
        }
    }
    assert!(calls > 500, "only {calls} calls replayed");
}
