use std::fs;
use std::path::Path;

use hfcore::link::frame_header::FrameClass;
use hfcore::picture::transfer::{plan_broadcast, ImageHeader};
use hfstation::actions::{Action, SessionEvent, Transmit};
use hfstation::broadcast::{BroadcastSender, BroadcastState};
use hfstation::session::{IgnoreConnects, Session, SessionFactory, TxNumbering};
use serde_json::Value;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn header_of(v: &Value) -> ImageHeader {
    let n = |k: &str| v[k].as_u64().unwrap();
    ImageHeader {
        from_call: v["from_call"].as_str().unwrap().into(),
        to_call: v["to_call"].as_str().unwrap().into(),
        transfer_id: n("transfer_id") as u8,
        profile_id: n("profile_id") as u8,
        width: n("width") as u16,
        height: n("height") as u16,
        length: n("length") as u32,
        strip_index: n("strip_index") as u8,
        strip_count: n("strip_count") as u8,
    }
}

fn class_of(n: u64) -> FrameClass {
    FrameClass::from_u8(n as u8).unwrap()
}

fn golden() -> Vec<Value> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/broadcast/expected.json");
    serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
}

fn only_transmit(acts: Vec<Action>) -> Transmit {
    assert_eq!(acts.len(), 1);
    match acts.into_iter().next().unwrap() {
        Action::Transmit(t) => t,
        other => panic!("expected Transmit, got {other:?}"),
    }
}

fn build(c: &Value) -> BroadcastSender {
    let call = c["call"].as_str().unwrap();
    let red = c["redundancy"].as_f64().unwrap();
    let cw = c["cw_id"].as_bool().unwrap();
    let bands: Vec<Vec<u8>> = c["bands_webp"].as_array().unwrap().iter().map(|b| unhex(b.as_str().unwrap())).collect();
    let headers: Vec<ImageHeader> = c["headers"].as_array().unwrap().iter().map(header_of).collect();
    match c["kind"].as_str().unwrap() {
        "striped" => BroadcastSender::striped(call, &bands, &headers, red, cw).unwrap(),
        _ => BroadcastSender::new(call, c["transfer_id"].as_u64().unwrap() as u32, &bands[0], &headers[0], red, cw).unwrap(),
    }
}

#[test]
fn start_frames_match_python_exactly() {
    let cases = golden();
    assert_eq!(cases.len(), 3);
    for c in &cases {
        let name = c["name"].as_str().unwrap();
        let mut s = build(c);
        assert_eq!(s.n_frames() as u64, c["n_frames"].as_u64().unwrap(), "{name}");
        assert_eq!(s.header(), header_of(&c["sender_header"]), "{name}: header");
        let tx = only_transmit(s.start());
        assert_eq!(tx.tx_id as u64, c["tx_id"].as_u64().unwrap(), "{name}");
        assert_eq!(tx.needs_busy_check, c["needs_busy_check"].as_bool().unwrap(), "{name}");
        assert_eq!(tx.cw_id, c["cw_id"].as_bool().unwrap(), "{name}");
        let want = c["frames"].as_array().unwrap();
        assert_eq!(tx.frames.len(), want.len(), "{name}: frame count");
        for (i, (got, w)) in tx.frames.iter().zip(want).enumerate() {
            assert_eq!(got.0 as u64, w["profile_id"].as_u64().unwrap(), "{name} frame {i} profile");
            assert_eq!(got.1, class_of(w["class"].as_u64().unwrap()), "{name} frame {i} class");
            let pk: Vec<Vec<u8>> = w["packets"].as_array().unwrap().iter().map(|p| unhex(p.as_str().unwrap())).collect();
            assert_eq!(got.2, pk, "{name} frame {i} packets");
        }
    }
}

fn whole() -> (Vec<u8>, ImageHeader) {
    let c = golden().into_iter().find(|c| c["name"] == "whole_standard").unwrap();
    let webp = unhex(c["bands_webp"][0].as_str().unwrap());
    let mut h = header_of(&c["headers"][0]);
    h.transfer_id = 7;
    (webp, h)
}

#[test]
fn test_broadcast_sender_transmits_plan_once() {
    let (webp, header) = whole();
    let mut bs = BroadcastSender::new("zl4dog", 7, &webp, &header, 0.25, true).unwrap();
    assert_eq!(bs.phase(), BroadcastState::Ready);
    assert_eq!(bs.state(), "READY");
    assert!(!bs.is_terminal());
    assert_eq!(bs.peer(), "CQ");
    let tx = only_transmit(bs.start());
    assert!(tx.needs_busy_check && tx.cw_id && tx.tx_id >= 1);
    assert_eq!(bs.pending_tx_id(), Some(tx.tx_id));
    let plan = plan_broadcast(&webp, &header, 0.25).unwrap();
    assert_eq!(tx.frames.len(), plan.len());
    for ((p, fc, pk), (pfc, ppk)) in tx.frames.iter().zip(&plan) {
        assert_eq!((*p, fc, pk), (1, pfc, ppk));
    }
    assert_eq!(bs.phase(), BroadcastState::Sending);
    assert!(bs.start().is_empty());
    assert!(bs.on_tx_done(tx.tx_id + 1).is_empty(), "not the awaited id");
    assert!(!bs.is_terminal());
    let out = bs.on_tx_done(tx.tx_id);
    assert_eq!(bs.phase(), BroadcastState::Done);
    assert!(bs.is_terminal());
    assert_eq!(
        out,
        vec![
            Action::Notify(SessionEvent::StateChanged { state: "DONE".into(), detail: "broadcast sent".into() }),
            Action::Notify(SessionEvent::Completed { header: bs.header() }),
        ]
    );
    assert!(bs.on_tx_done(tx.tx_id).is_empty());
    assert!(bs.abort().is_empty());
    assert_eq!(bs.phase(), BroadcastState::Done);
}

#[test]
fn test_broadcast_sender_abort_and_validation() {
    let (webp, header) = whole();
    let mut bs = BroadcastSender::new("ZL4DOG", 7, &webp, &header, 0.25, false).unwrap();
    let tx = only_transmit(bs.start());
    assert!(!tx.cw_id);
    let out = bs.abort();
    assert_eq!(
        out,
        vec![
            Action::Notify(SessionEvent::StateChanged { state: "FAILED".into(), detail: "aborted".into() }),
            Action::Notify(SessionEvent::Failed { reason: "aborted".into() }),
        ]
    );
    assert_eq!(bs.phase(), BroadcastState::Failed);
    assert_eq!(bs.failure_reason(), Some("aborted"));
    assert!(bs.is_terminal());
    assert!(bs.on_tx_done(tx.tx_id).is_empty());
    assert!(bs.abort().is_empty());
    // validation (same Python test)
    assert!(BroadcastSender::new("ZL4DOG", 300, &webp, &header, 0.25, false).is_err());
    assert!(BroadcastSender::new("ZL4DOG", 7, &webp, &header, 2.0, false).is_err());
    assert!(BroadcastSender::new("bad call!", 7, &webp, &header, 0.25, false).is_err());
    let mut unknown = header.clone();
    unknown.profile_id = 99;
    assert!(BroadcastSender::new("ZL4DOG", 7, &webp, &unknown, 0.25, false).is_err());
    assert!(BroadcastSender::striped("ZL4DOG", &[], &[], 0.25, false).is_err());
    assert!(BroadcastSender::striped("ZL4DOG", &[webp.clone()], &[], 0.25, false).is_err());
}

#[test]
fn abort_before_start_fails_without_transmitting() {
    let (webp, header) = whole();
    let mut bs = BroadcastSender::new("ZL4DOG", 7, &webp, &header, 0.25, false).unwrap();
    assert_eq!(bs.abort().len(), 2);
    assert!(bs.start().is_empty());
}

#[test]
fn normalises_call_and_stamps_header() {
    let (webp, mut header) = whole();
    header.from_call = "OTHER".into();
    header.length = 1;
    let bs = BroadcastSender::new("  zl4dog/p ", 9, &webp, &header, 0.25, false).unwrap();
    let h = bs.header();
    assert_eq!((h.from_call.as_str(), h.transfer_id, h.length as usize), ("ZL4DOG/P", 9, webp.len()));
    assert_eq!(bs.my_call, "ZL4DOG/P");
    assert_eq!(bs.transfer_id, 9);
}

#[test]
fn striped_sender_uses_first_band_header() {
    let c = golden().into_iter().find(|c| c["name"] == "striped_standard").unwrap();
    let s = build(&c);
    let h = s.header();
    assert_eq!((h.strip_index, h.strip_count, h.transfer_id), (0, 3, 40));
    assert_eq!(s.transfer_id, 40);
}

#[test]
fn tx_numbering_is_strictly_increasing_and_attributable() {
    let mut n = TxNumbering::default();
    assert_eq!(n.pending_tx_id(), None);
    let a = n.tx(vec![], "a", false, false);
    let b = n.tx(vec![], "b", true, true);
    assert_eq!((a.tx_id, b.tx_id), (1, 2));
    assert!(b.cw_id && b.needs_busy_check);
    assert_eq!(n.take_done(a.tx_id), None, "superseded");
    assert_eq!(n.take_done(b.tx_id), Some("b"));
    assert_eq!(n.take_done(b.tx_id), None, "only once");
    let c = n.tx(vec![], "c", false, false);
    assert_eq!(c.tx_id, 3);
    n.clear_pending();
    assert_eq!(n.take_done(c.tx_id), None);
}

#[test]
fn ignore_connects_declines() {
    let c = hfcore::link::control::Connect {
        from_call: "ZL1ABC".into(),
        to_call: "ZL4DOG".into(),
        session_id: 1,
        attempt: 0,
        max_profile_id: 3,
    };
    assert!(matches!(IgnoreConnects.on_connect(&c, 10.0), Ok(None)));
}
