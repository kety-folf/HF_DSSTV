mod common;
use common::load_fixture;
use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames::DecodedFrame;
use hfcore::modem::params::profile_by_name;
use hfcore::picture::strips::{strip_header, strip_tid, StripAssembler};
use hfcore::picture::transfer::*;
use serde_json::Value;

fn header_from(v: &Value) -> ImageHeader {
    ImageHeader {
        from_call: v["from"].as_str().unwrap().into(),
        to_call: v["to"].as_str().unwrap().into(),
        transfer_id: v["transfer_id"].as_u64().unwrap() as u8,
        profile_id: v["profile_id"].as_u64().unwrap() as u8,
        width: v["width"].as_u64().unwrap() as u16,
        height: v["height"].as_u64().unwrap() as u16,
        length: v["length"].as_u64().unwrap() as u32,
        strip_index: v["strip_index"].as_u64().unwrap() as u8,
        strip_count: v["strip_count"].as_u64().unwrap() as u8,
    }
}

fn frame(profile: &str, class: FrameClass, pkts: &[Vec<u8>]) -> DecodedFrame {
    DecodedFrame {
        profile: profile_by_name(profile).unwrap(),
        class,
        payloads: pkts.iter().cloned().map(Some).collect(),
        snr_db: 10.0,
        freq_offset_hz: 0.0,
        start_sample: 0,
        cells: vec![],
    }
}

/// Plan for (webp, header) must equal the fixture's packets; returns it.
fn check_plan(fx: &common::Fixture, prefix: &str, meta: &Value, profile: &str) -> (Vec<u8>, Vec<(FrameClass, Vec<Vec<u8>>)>) {
    let webp = fx.u8s(&format!("{prefix}webp"));
    let classes = fx.u8s(&format!("{prefix}frame_classes"));
    let packets = fx.u8s(&format!("{prefix}packets"));
    let shape = fx.shape(&format!("{prefix}packets"));
    let header = header_from(&meta["header"]);
    let red = meta["redundancy"].as_f64().unwrap();
    let plan = plan_broadcast(&webp, &header, red).unwrap();
    assert_eq!(plan.len(), shape[0], "{profile} frame count");
    let psize = shape[2];
    for (f, (fc, pkts)) in plan.iter().enumerate() {
        assert_eq!(*fc as u8, classes[f], "{profile} frame {f} class");
        assert_eq!(pkts.len(), shape[1]);
        for (c, p) in pkts.iter().enumerate() {
            let off = (f * shape[1] + c) * psize;
            assert_eq!(p.as_slice(), &packets[off..off + psize], "{profile} frame {f} cw {c}");
        }
    }
    let secs = estimate_airtime_s(webp.len(), &header, red).unwrap();
    assert!((secs - plan.len() as f64 * hfcore::modem::params::FRAME_SECONDS).abs() < 1e-9);
    (webp, plan)
}

fn run_rx(profile: &str, webp: &[u8], plan: &[(FrameClass, Vec<Vec<u8>>)], header: &ImageHeader, drop_data_pct: usize) {
    let mut rx = TransferReceiver::new(200);
    let (mut got_header, mut got_progress, mut done) = (false, false, None);
    let mut n = 0usize;
    for (fc, pkts) in plan {
        let mut pk: Vec<Vec<u8>> = pkts.clone();
        if *fc == FrameClass::Data && drop_data_pct > 0 {
            for p in pk.iter_mut() {
                n += 1;
                if n % (100 / drop_data_pct) == 0 {
                    *p = vec![0u8; p.len()]; // lost (bad CRC)
                }
            }
        }
        for ev in rx.add_frame(&frame(profile, *fc, &pk)) {
            match ev {
                TransferEvent::HeaderReceived(h) => {
                    assert_eq!(h.from_call, header.from_call);
                    assert_eq!(h.to_call, "CQ");
                    assert_eq!(h.length, header.length);
                    got_header = true;
                }
                TransferEvent::Progress { k, .. } => {
                    assert!(k > 0);
                    got_progress = true;
                }
                TransferEvent::ImageComplete { webp: w, transfer_id, .. } => {
                    assert_eq!(transfer_id, header.transfer_id);
                    done = Some(w);
                }
                TransferEvent::TransferConflict { .. } => panic!("unexpected conflict"),
            }
        }
    }
    assert!(got_header && got_progress, "{profile}");
    assert_eq!(done.as_deref(), Some(webp), "{profile} drop {drop_data_pct}%");
}

#[test]
fn plans_match_python_and_reassemble() {
    for name in ["ROBUST", "STANDARD", "FAST", "HYPER", "PSK8", "QAM32"] {
        let fx = load_fixture(&format!("plan_{name}"));
        let (webp, plan) = check_plan(&fx, "", &fx.meta, name);
        assert_eq!(webp.len(), 1242);
        let header = header_from(&fx.meta["header"]);
        assert_eq!(header.transfer_id, whole_transfer_id(&webp));
        run_rx(name, &webp, &plan, &header, 0);
        run_rx(name, &webp, &plan, &header, 20);
    }
}

#[test]
fn striped_plan_matches_python_and_assembles() {
    let fx = load_fixture("plan_strips_STANDARD");
    let base = fx.meta["base_tid"].as_u64().unwrap() as u8;
    let count = fx.meta["bands"].as_u64().unwrap() as usize;
    let mut bands = vec![];
    let mut asm = StripAssembler::new();
    let mut last = None;
    for i in 0..count {
        let (webp, plan) = check_plan(&fx, &format!("band{i}_"), &fx.meta[format!("band{i}")], "STANDARD");
        let header = header_from(&fx.meta[format!("band{i}")]["header"]);
        assert_eq!(header.transfer_id, strip_tid(base, i));
        assert_eq!(header, strip_header("ZL1ABC", base, i as u8, count as u8, 1, 160, webp.len(), 16));
        run_rx("STANDARD", &webp, &plan, &header, 20);
        last = asm.add(&header, &webp);
        bands.push(webp);
    }
    assert_eq!(striped_base_id(&bands), base);
    let st = last.unwrap();
    assert!(st.complete && st.missing.is_empty() && st.received == vec![0, 1, 2]);
    assert_eq!((st.base_tid, st.count, st.rows, st.width), (base, 3, 16, 160));
}

#[test]
fn strip_assembler_rules() {
    let h = |idx: u8, tid: u8, w: u16| ImageHeader {
        from_call: "ZL1ABC".into(), to_call: "CQ".into(), transfer_id: tid, profile_id: 1,
        width: w, height: 16, length: 10, strip_index: idx, strip_count: 4,
    };
    let mut a = StripAssembler::new();
    let s = a.add(&h(2, 12, 160), b"x").unwrap();
    assert_eq!((s.base_tid, s.received.clone(), s.missing.clone()), (10, vec![2], vec![0, 1, 3]));
    assert!(a.add(&h(2, 12, 160), b"x").is_none()); // duplicate
    assert!(a.add(&h(5, 15, 160), b"x").is_none()); // index out of range
    let mut whole = h(0, 1, 160);
    whole.strip_count = 0;
    assert!(a.add(&whole, b"x").is_none());
    assert_eq!(a.add(&h(3, 13, 160), b"y").unwrap().received, vec![2, 3]);
    // width change restarts the picture
    assert_eq!(a.add(&h(0, 10, 320), b"z").unwrap().received, vec![0]);
    // base id wraps
    assert_eq!(a.add(&h(1, 0, 160), b"w").unwrap().base_tid, 255);
}
