//! TransferReceiver lifecycle through the public API (ported from the behavioural parts of
//! tests/picture/test_transfer.py and tests/session/test_arq_sender.py).
use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames::DecodedFrame;
use hfcore::modem::params::profile_by_name;
use hfcore::picture::fountain::symbol_size;
use hfcore::picture::transfer::*;

type Plan = Vec<(FrameClass, Vec<Vec<u8>>)>;

fn rbytes(n: usize, seed: u64) -> Vec<u8> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 24) as u8
        })
        .collect()
}

fn hdr(tid: u8, length: u32, from: &str) -> ImageHeader {
    ImageHeader {
        from_call: from.into(),
        to_call: "CQ".into(),
        transfer_id: tid,
        profile_id: 1,
        width: 320,
        height: 240,
        length,
        strip_index: 0,
        strip_count: 0,
    }
}

fn plan(img: &[u8], tid: u8, from: &str) -> Plan {
    plan_broadcast(img, &hdr(tid, img.len() as u32, from), 0.4).unwrap()
}

fn frame(class: FrameClass, payloads: Vec<Option<Vec<u8>>>) -> DecodedFrame {
    DecodedFrame {
        profile: profile_by_name("STANDARD").unwrap(),
        class,
        payloads,
        snr_db: 10.0,
        freq_offset_hz: 0.0,
        start_sample: 0,
        cells: vec![],
    }
}

fn feed(rx: &mut TransferReceiver, plan: &[(FrameClass, Vec<Vec<u8>>)]) -> Vec<TransferEvent> {
    let mut ev = Vec::new();
    for (fc, pk) in plan {
        ev.extend(rx.add_frame(&frame(*fc, pk.iter().cloned().map(Some).collect())));
    }
    ev
}

/// n frames that carry nothing: they only advance the receiver's frame counter.
fn idle(rx: &mut TransferReceiver, n: usize) {
    for _ in 0..n {
        rx.add_frame(&frame(FrameClass::Data, vec![None, None]));
    }
}

fn completes(ev: &[TransferEvent]) -> Vec<&Vec<u8>> {
    ev.iter()
        .filter_map(|e| match e {
            TransferEvent::ImageComplete { webp, .. } => Some(webp),
            _ => None,
        })
        .collect()
}

fn conflicts(ev: &[TransferEvent]) -> usize {
    ev.iter().filter(|e| matches!(e, TransferEvent::TransferConflict { .. })).count()
}

fn interleave(a: &Plan, b: &Plan) -> Plan {
    a.iter().zip(b.iter()).flat_map(|(x, y)| [x.clone(), y.clone()]).collect()
}

#[test]
fn identical_rebroadcast_of_live_transfer_is_ignored() {
    let img = rbytes(500, 33);
    let p = plan(&img, 41, "ZL4DOG");
    let mut rx = TransferReceiver::new(200);
    assert_eq!(completes(&feed(&mut rx, &p)), vec![&img]);
    let again = feed(&mut rx, &p);
    assert!(!again.iter().any(|e| matches!(e, TransferEvent::HeaderReceived(_) | TransferEvent::ImageComplete { .. })));
}

#[test]
fn different_content_same_call_and_id_completes_again() {
    let (a, b) = (rbytes(500, 31), rbytes(700, 32));
    let mut rx = TransferReceiver::new(200);
    let e1 = feed(&mut rx, &plan(&a, 40, "ZL4DOG"));
    let e2 = feed(&mut rx, &plan(&b, 40, "ZL4DOG"));
    assert_eq!(completes(&e1), vec![&a]);
    assert_eq!(completes(&e2), vec![&b]);
}

#[test]
fn stale_partial_expires_and_does_not_complete_and_completed_is_accepted_after_expiry() {
    let img = rbytes(500, 34);
    let p = plan(&img, 42, "ZL4DOG");
    let mut rx = TransferReceiver::new(20);
    let half = p.len() / 2;
    assert!(completes(&feed(&mut rx, &p[..half])).is_empty());
    idle(&mut rx, 21); // the partial transfer is dropped
    // the second half alone (no header frame in it) cannot complete a dropped transfer
    let rest: Plan = p[half..].iter().filter(|f| f.0 == FrameClass::Data).cloned().collect();
    assert!(completes(&feed(&mut rx, &rest)).is_empty());

    // a completed transfer also expires; the same broadcast is then accepted afresh
    let mut rx2 = TransferReceiver::new(20);
    assert_eq!(completes(&feed(&mut rx2, &p)), vec![&img]);
    idle(&mut rx2, 21);
    assert_eq!(completes(&feed(&mut rx2, &p)), vec![&img]);
}

#[test]
fn forget_and_reset_allow_recompletion() {
    let img = rbytes(500, 36);
    let p = plan(&img, 44, "ZL4DOG");
    let mut rx = TransferReceiver::new(200);
    assert_eq!(completes(&feed(&mut rx, &p)).len(), 1);
    assert!(completes(&feed(&mut rx, &p)).is_empty());
    rx.forget("zl4dog", 44); // callsign is normalised
    assert_eq!(completes(&feed(&mut rx, &p)).len(), 1);
    rx.reset();
    assert_eq!(completes(&feed(&mut rx, &p)).len(), 1);
}

#[test]
fn data_before_header_is_buffered_then_completes() {
    let img = rbytes(1000, 8);
    let p = plan_broadcast(&img, &hdr(13, 1000, "ZL4DOG"), 0.5).unwrap();
    let data: Plan = p.iter().filter(|f| f.0 == FrameClass::Data).cloned().collect();
    let mut rx = TransferReceiver::new(200);
    assert!(completes(&feed(&mut rx, &data)).is_empty());
    let ev = feed(&mut rx, &p[..1]); // the full header frame
    assert_eq!(completes(&ev), vec![&img]);
}

#[test]
fn expired_pending_data_is_not_reused() {
    let p = plan(&rbytes(500, 35), 43, "ZL4DOG");
    let data: Plan = p.iter().filter(|f| f.0 == FrameClass::Data).take(3).cloned().collect();
    let header: Plan = p[..1].to_vec();

    // control: the buffered data is replayed when the header arrives in time
    let mut rx = TransferReceiver::new(5);
    feed(&mut rx, &data);
    let ev = feed(&mut rx, &header);
    assert!(ev.iter().any(|e| matches!(e, TransferEvent::Progress { received, .. } if *received > 0)));

    // after expiry the header starts from nothing
    let mut rx = TransferReceiver::new(5);
    feed(&mut rx, &data);
    idle(&mut rx, 6);
    let ev = feed(&mut rx, &header);
    assert!(ev.iter().any(|e| matches!(e, TransferEvent::HeaderReceived(_))));
    assert!(!ev.iter().any(|e| matches!(e, TransferEvent::Progress { .. })));
}

#[test]
fn pending_data_is_capped_at_2000_packets() {
    let prof = profile_by_name("STANDARD").unwrap();
    let size = prof.info_bytes_per_codeword();
    let sym = symbol_size(prof);
    let mut rx = TransferReceiver::new(10_000);
    // 3000 distinct valid DATA packets for an id with no header: only 2000 may be kept
    for i in 0..1500u16 {
        let a = data_packet(77, 2 * i, vec![0; sym + 4], size).unwrap();
        let b = data_packet(77, 2 * i + 1, vec![0; sym + 4], size).unwrap();
        rx.add_frame(&frame(FrameClass::Data, vec![Some(a), Some(b)]));
    }
    // a header for a picture far too big to finish from 2000 symbols replays what was kept
    let h = hdr(77, 200_000, "ZL4DOG");
    let ev = rx.add_frame(&frame(FrameClass::Header, vec![Some(full_header_packet(&h, size).unwrap())]));
    let received = ev
        .iter()
        .find_map(|e| match e {
            TransferEvent::Progress { received, .. } => Some(*received),
            _ => None,
        })
        .expect("progress after the header");
    assert_eq!(received, 2000);
}

#[test]
fn conflict_fires_once_and_realerts_once_after_expiry() {
    let pa = plan(&rbytes(500, 41), 46, "ZL4DOG");
    let pb = plan(&rbytes(600, 42), 46, "VK2ABC");
    let mixed = interleave(&pa, &pb);
    let mut rx = TransferReceiver::new(200);
    let ev = feed(&mut rx, &mixed);
    assert_eq!(conflicts(&ev), 1);
    match ev.iter().find(|e| matches!(e, TransferEvent::TransferConflict { .. })).unwrap() {
        TransferEvent::TransferConflict { transfer_id, calls } => {
            assert_eq!(*transfer_id, 46);
            let mut c = [calls.0.clone(), calls.1.clone()];
            c.sort();
            assert_eq!(c, ["VK2ABC".to_string(), "ZL4DOG".to_string()]);
        }
        _ => unreachable!(),
    }

    // pruned when both transfers expire; the same conflict then re-alerts exactly once
    let pa = plan(&rbytes(500, 41), 47, "ZL4DOG");
    let pb = plan(&rbytes(600, 42), 47, "VK2ABC");
    let first4: Plan = interleave(&pa, &pb)[..4].to_vec();
    let mut rx = TransferReceiver::new(20);
    assert_eq!(conflicts(&feed(&mut rx, &first4)), 1);
    assert_eq!(conflicts(&feed(&mut rx, &first4)), 0); // still live: not repeated
    idle(&mut rx, 21);
    assert_eq!(conflicts(&feed(&mut rx, &first4)), 1);
}

#[test]
fn lossy_broadcast_completes_across_repeats() {
    // arq_sender's burst test, without the sender: 30 % of the frames are lost, the plan is
    // repeated until the picture is complete
    let img = rbytes(3000, 1);
    let p = plan_broadcast(&img, &hdr(5, 3000, "ZL4DOG"), 0.6).unwrap();
    let mut rng = 12345u64;
    let mut rx = TransferReceiver::new(200);
    let mut done = None;
    'outer: for _ in 0..30 {
        for f in &p {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            if (rng % 100) < 30 {
                continue;
            }
            for e in rx.add_frame(&frame(f.0, f.1.iter().cloned().map(Some).collect())) {
                if let TransferEvent::ImageComplete { webp, .. } = e {
                    done = Some(webp);
                    break 'outer;
                }
            }
        }
    }
    assert_eq!(done.as_deref(), Some(&img[..]));
}

#[test]
fn plan_and_airtime_reject_bad_redundancy_and_lengths() {
    let img = rbytes(100, 50);
    let h = hdr(1, 100, "ZL4DOG");
    for bad in [-0.1, 1.5] {
        assert!(plan_broadcast(&img, &h, bad).is_err());
        assert!(estimate_airtime_s(100, &h, bad).is_err());
    }
    assert!(estimate_airtime_s(0, &h, 0.25).is_err());
    assert!(plan_broadcast(&img, &hdr(1, 101, "ZL4DOG"), 0.25).is_err());
    assert!(plan_broadcast(&img, &h, 1.0).is_ok() && plan_broadcast(&img, &h, 0.0).is_ok());
}
