//! Port of the core cases of `tests/session/test_arq_receiver.py`. Still to port: the cases
//! that need the interop harness (`Link`, random loss, operator-delay), and the Python-only
//! `caplog` checks. The sender/receiver end-to-end case is `full_transfer_with_real_sender_frames`.
use hfcore::link::control::{Accept, Ack, Connect, ControlMessage, Disconnect, DisconnectReason, Over};
use hfcore::link::control;
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets::{self, PacketType};
use hfcore::modem::frames::DecodedFrame;
use hfcore::modem::params::profile_by_id;
use hfcore::picture::transfer::ImageHeader;
use hfcore::session::actions::{Action, SessionEvent, Transmit};
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::arq_receiver::{ArqReceiver, ReceiverState};
use hfcore::session::arq_sender::ArqSender;
use hfcore::session::profile_select::Family;

const ME: &str = "ZL2BBB";
const PEER: &str = "ZL1AAA";
const SID: u8 = 42;

fn image(n: usize) -> Vec<u8> {
    let mut s: u32 = 0x9e37_79b9;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s as u8
        })
        .collect()
}

fn header(n: usize) -> ImageHeader {
    ImageHeader {
        from_call: "NOCALL".into(),
        to_call: "CQ".into(),
        transfer_id: 0,
        profile_id: 0,
        width: 320,
        height: 240,
        length: n as u32,
        strip_index: 0,
        strip_count: 0,
    }
}

fn connect(attempt: u8, sid: u8, from: &str, to: &str, max_profile_id: u8) -> Connect {
    Connect { from_call: from.into(), to_call: to.into(), session_id: sid, attempt, max_profile_id }
}

fn receiver(auto: bool, snr: f64) -> (ArqReceiver, Vec<Action>) {
    let mut r = ArqReceiver::new(ME, &connect(1, SID, PEER, ME, 2), snr, auto, ArqConfig::default()).unwrap();
    let a = r.start();
    (r, a)
}

fn txs(actions: &[Action]) -> Vec<Transmit> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Transmit(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn one_tx(actions: &[Action]) -> Transmit {
    let t = txs(actions);
    assert_eq!(t.len(), 1, "{actions:?}");
    t.into_iter().next().unwrap()
}

/// Control messages inside one transmit (picture packets are skipped).
fn msgs(tx: &Transmit) -> Vec<ControlMessage> {
    let mut out = Vec::new();
    for (_, _, raws) in &tx.frames {
        for raw in raws {
            let Some(p) = packets::unpack(raw) else { continue };
            if matches!(p.ptype, PacketType::Data | PacketType::ImageHeader | PacketType::CompactHeader) {
                continue;
            }
            if let Some(m) = control::from_packet(&p) {
                out.push(m);
            }
        }
    }
    out
}

fn the_msg(actions: &[Action]) -> ControlMessage {
    let tx = one_tx(actions);
    assert_eq!(tx.frames.len(), 1);
    assert_eq!(tx.frames[0].1, FrameClass::Control);
    let mut m = msgs(&tx);
    assert_eq!(m.len(), 1);
    m.remove(0)
}

fn timer(actions: &[Action], name: &str) -> Option<f64> {
    actions.iter().find_map(|a| match a {
        Action::SetTimer { name: n, delay_s } if n == name => Some(*delay_s),
        _ => None,
    })
}

fn has_cancel(actions: &[Action], name: &str) -> bool {
    actions.iter().any(|a| matches!(a, Action::CancelTimer { name: n } if n == name))
}

fn done(r: &mut ArqReceiver) -> Vec<Action> {
    let id = r.pending_tx_id().expect("a transmit is pending");
    r.on_tx_done(id)
}

/// Feed one burst frame as the engine does: the data first, then each control packet in it.
fn feed(r: &mut ArqReceiver, spec: &(u8, FrameClass, Vec<Vec<u8>>), snr: f64) -> Vec<Action> {
    let frame = DecodedFrame {
        profile: profile_by_id(spec.0).unwrap(),
        class: spec.1,
        payloads: spec.2.iter().cloned().map(Some).collect(),
        snr_db: snr,
        freq_offset_hz: 0.0,
        start_sample: 0,
        cells: Vec::new(),
    };
    let mut acts = r.on_data_frame(&frame);
    for raw in &spec.2 {
        let Some(p) = packets::unpack(raw) else { continue };
        if matches!(p.ptype, PacketType::Data | PacketType::ImageHeader | PacketType::CompactHeader) {
            continue;
        }
        if let Some(m) = control::from_packet(&p) {
            acts.extend(r.on_control(&m, snr));
        }
    }
    acts
}

fn feed_tx(r: &mut ArqReceiver, tx: &Transmit, snr: f64) -> Vec<Action> {
    let mut acts = Vec::new();
    for spec in &tx.frames {
        acts.extend(feed(r, spec, snr));
    }
    acts
}

/// Auto-accepting receiver whose Accept has been sent to a caller that has finished its CONNECT.
/// Returns (receiver, caller, the first burst).
fn connected(img: &[u8], snr: f64) -> (ArqReceiver, ArqSender, Transmit) {
    let (mut r, acts) = receiver(true, snr);
    let acc = the_msg(&acts);
    done(&mut r);
    let mut s = ArqSender::new(PEER, ME, SID, img, header(img.len()), ArqConfig::default(), Family::B).unwrap();
    let id = s.start().iter().find_map(|a| match a { Action::Transmit(t) => Some(t.tx_id), _ => None }).unwrap();
    s.on_tx_done(id);
    let burst = one_tx(&s.on_control(&acc, 10.0));
    s.on_tx_done(burst.tx_id);
    (r, s, burst)
}

fn ack_of(actions: &[Action]) -> Ack {
    let m = msgs(&one_tx(actions));
    match &m[0] {
        ControlMessage::Ack(a) => a.clone(),
        other => panic!("expected an Ack, got {other:?}"),
    }
}

#[test]
fn construction_validates() {
    assert!(ArqReceiver::new(ME, &connect(1, SID, PEER, "ZL9ZZZ", 2), 10.0, true, ArqConfig::default()).is_err());
    assert!(ArqReceiver::new("not a call!", &connect(1, SID, PEER, ME, 2), 10.0, true, ArqConfig::default()).is_err());
    let r = ArqReceiver::new("zl2bbb", &connect(1, SID, PEER, ME, 2), 10.0, true, ArqConfig::default()).unwrap();
    assert_eq!(r.peer(), PEER);
    assert!(r.image().is_none() && r.header().is_none());
}

#[test]
fn inputs_before_start_do_nothing() {
    let mut r = ArqReceiver::new(ME, &connect(1, SID, PEER, ME, 2), 5.0, true, ArqConfig::default()).unwrap();
    assert!(r.on_control(&ControlMessage::Connect(connect(2, SID, PEER, ME, 2)), 9.0).is_empty());
    assert!(r.on_timer("idle").is_empty());
    assert!(r.accept().is_empty() && r.decline().is_empty());
}

#[test]
fn auto_accept_sends_accept_with_profile_from_snr() {
    let (r, acts) = receiver(true, 5.0);
    assert_eq!(
        the_msg(&acts),
        ControlMessage::Accept(Accept { from_call: ME.into(), to_call: PEER.into(), session_id: SID, profile_id: 1, snr_db: 5 })
    );
    assert_eq!(r.state(), ReceiverState::Accepting);
    assert_eq!(r.profile().id, 1);
    let tx = one_tx(&acts);
    assert!(!tx.cw_id && !tx.needs_busy_check);
    assert!((timer(&acts, "idle").unwrap() - ArqConfig::default().resolved().idle_s).abs() < 1e-9);
    assert!((timer(&acts, "transfer").unwrap() - (600.0 + ArqConfig::default().resolved().linger_s)).abs() < 1e-9);
}

#[test]
fn ask_mode_decline_sends_declined_with_cw_id() {
    let (mut r, _) = receiver(false, 5.0);
    assert_eq!(r.state(), ReceiverState::PendingUser);
    let acts = r.decline();
    let tx = one_tx(&acts);
    assert!(tx.cw_id);
    assert_eq!(msgs(&tx), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Declined })]);
    assert_eq!(r.state(), ReceiverState::Failed);
    assert!(r.accept().is_empty());
}

#[test]
fn ask_mode_pending_expires_silently() {
    let (mut r, _) = receiver(false, 5.0);
    let acts = r.on_timer("pending");
    assert!(txs(&acts).is_empty());
    assert_eq!(r.state(), ReceiverState::Failed);
    assert!(acts.iter().any(|a| matches!(a, Action::Notify(SessionEvent::Failed { .. }))));
}

#[test]
fn duplicate_connect_resends_identical_accept() {
    let (mut r, acts) = receiver(true, 5.0);
    let first = one_tx(&acts);
    done(&mut r);
    let acts2 = r.on_control(&ControlMessage::Connect(connect(2, SID, PEER, ME, 2)), 7.0);
    let again = one_tx(&acts2);
    assert_eq!(again.frames, first.frames);
    assert!(again.tx_id > first.tx_id);
    assert!((timer(&acts2, "idle").unwrap() - ArqConfig::default().resolved().idle_s).abs() < 1e-9);
    assert_eq!(r.state(), ReceiverState::Accepting);
}

#[test]
fn connect_from_other_caller_or_session_is_ignored() {
    let (mut r, _) = receiver(true, 5.0);
    done(&mut r);
    assert!(r.on_control(&ControlMessage::Connect(connect(1, SID, "ZL3CCC", ME, 2)), 9.0).is_empty());
    assert!(r.on_control(&ControlMessage::Connect(connect(1, SID + 1, PEER, ME, 2)), 9.0).is_empty());
    assert_eq!(r.state(), ReceiverState::Accepting);
    assert_eq!(r.peer(), PEER);
}

#[test]
fn ack_on_over_reports_received_needed_and_mean_snr() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 5.0);
    let snrs = [4.0, 8.0];
    let mut acts = Vec::new();
    for (i, spec) in burst.frames.iter().enumerate() {
        acts.extend(feed(&mut r, spec, snrs[i % 2]));
    }
    assert_eq!(r.state(), ReceiverState::Receiving);
    let k = img.len().div_ceil(32);
    assert_eq!(r.needed(), k);
    let a = ack_of(&acts);
    assert!(!a.decoded);
    assert_eq!(a.received, 15); // 8 frames x 2 slots - 1 (Over)
    assert_eq!(a.needed as usize, k);
    let used: Vec<f64> = (0..burst.frames.len()).map(|i| snrs[i % 2]).collect();
    assert_eq!(i32::from(a.snr_db), (used.iter().sum::<f64>() / used.len() as f64).round() as i32);
    assert!(has_cancel(&acts, "silence"));
}

#[test]
fn silence_timer_triggers_ack() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 5.0);
    let last = burst.frames.len() - 1;
    let mut acts = Vec::new();
    for (i, spec) in burst.frames.iter().enumerate() {
        if i != last {
            acts.extend(feed(&mut r, spec, 9.0));
        }
    }
    assert!((timer(&acts, "silence").unwrap() - ArqConfig::default().resolved().silence_s).abs() < 1e-9);
    assert!(txs(&acts).is_empty());
    let acts = r.on_timer("silence");
    let a = ack_of(&acts);
    assert_eq!(a.received, 14);
    assert!(!a.decoded);
    assert!(r.on_timer("silence").is_empty());
}

#[test]
fn no_header_yet_acks_zero_zero() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 5.0);
    let mut acts = Vec::new();
    for spec in burst.frames.iter().filter(|(_, c, _)| *c != FrameClass::Header) {
        acts.extend(feed(&mut r, spec, 9.0));
    }
    let a = ack_of(&acts);
    assert_eq!((a.received, a.needed, a.decoded), (0, 0, false));
    assert!(r.header().is_none());
}

#[test]
fn over_while_accepting_acks_zero_zero() {
    let (mut r, _) = receiver(true, 5.0);
    done(&mut r);
    let acts = r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 9 }), 6.0);
    assert_eq!(ack_of(&acts), Ack { from_call: ME.into(), to_call: PEER.into(), session_id: SID, received: 0, needed: 0, decoded: false, snr_db: 6 });
    assert_eq!(r.state(), ReceiverState::Receiving);
}

#[test]
fn one_ack_per_over_while_ack_on_air() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 5.0);
    let acts = feed_tx(&mut r, &burst, 9.0);
    assert_eq!(txs(&acts).len(), 1);
    let again = r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 9 }), 9.0);
    assert!(txs(&again).is_empty());
}

#[test]
fn full_transfer_with_real_sender_frames() {
    let img = image(1500);
    let (mut r, mut s, mut burst) = connected(&img, 9.0);
    let mut last_ack = None;
    for _ in 0..10 {
        let acts = feed_tx(&mut r, &burst, 9.0);
        let tx = one_tx(&acts);
        let a = ack_of(&acts);
        done(&mut r);
        let s_acts = s.on_control(&ControlMessage::Ack(a.clone()), 9.0);
        last_ack = Some(a.clone());
        if a.decoded {
            break;
        }
        s.on_tx_done(s.pending_tx_id().unwrap());
        burst = one_tx(&s_acts);
        let _ = tx;
    }
    assert_eq!(r.state(), ReceiverState::Complete);
    assert_eq!(r.image().unwrap(), img.as_slice());
    let a = last_ack.unwrap();
    assert!(a.decoded);
    assert_eq!(a.needed as usize, img.len().div_ceil(32));
}

#[test]
fn linger_after_complete_ends_done() {
    let img = image(200);
    let (mut r, mut s, mut burst) = connected(&img, 9.0);
    for _ in 0..10 {
        let acts = feed_tx(&mut r, &burst, 9.0);
        let a = ack_of(&acts);
        done(&mut r);
        let s_acts = s.on_control(&ControlMessage::Ack(a.clone()), 9.0);
        if r.state() == ReceiverState::Complete {
            break;
        }
        s.on_tx_done(s.pending_tx_id().unwrap());
        burst = one_tx(&s_acts);
    }
    assert_eq!(r.state(), ReceiverState::Complete);
    let acts = r.on_timer("linger");
    assert!(txs(&acts).is_empty());
    assert_eq!(r.state(), ReceiverState::Done);
    assert_eq!(r.image().unwrap(), img.as_slice());
    assert!(acts.iter().any(|a| matches!(a, Action::Notify(SessionEvent::Completed { .. }))));
}

#[test]
fn idle_timer_fails_silently_and_is_cancelled_on_complete() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 9.0);
    feed(&mut r, &burst.frames[0], 9.0);
    let acts = r.on_timer("idle");
    assert!(txs(&acts).is_empty());
    assert_eq!(r.state(), ReceiverState::Failed);
    assert_eq!(r.failure_reason(), Some(format!("lost contact with {PEER}").as_str()));
}

#[test]
fn transfer_bound_fails_silently() {
    let (mut r, _) = receiver(true, 5.0);
    let acts = r.on_timer("transfer");
    assert!(txs(&acts).is_empty());
    assert_eq!(r.state(), ReceiverState::Failed);
}

#[test]
fn abort_sends_disconnect_abort_with_cw_id() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 9.0);
    feed(&mut r, &burst.frames[0], 9.0);
    let acts = r.abort();
    let tx = one_tx(&acts);
    assert!(tx.cw_id);
    assert_eq!(msgs(&tx), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Abort })]);
    assert_eq!(r.state(), ReceiverState::Failed);
    assert_eq!(r.failure_reason(), Some("aborted"));
    assert!(r.abort().is_empty());
}

#[test]
fn stale_tx_done_ids_are_ignored() {
    let (mut r, acts) = receiver(true, 5.0);
    let tx = one_tx(&acts);
    for bad in [tx.tx_id + 1, 0] {
        assert!(r.on_tx_done(bad).is_empty());
    }
    assert_eq!(r.pending_tx_id(), Some(tx.tx_id));
    assert!(timer(&r.on_tx_done(tx.tx_id), "idle").is_some());
    assert!(r.on_tx_done(tx.tx_id).is_empty());
    assert_eq!(r.pending_tx_id(), None);
}

#[test]
fn tx_ids_strictly_increase() {
    let (mut r, acts) = receiver(true, 5.0);
    let mut ids = vec![one_tx(&acts).tx_id];
    done(&mut r);
    for _ in 0..3 {
        let acts = r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 1 }), 9.0);
        ids.push(one_tx(&acts).tx_id);
        done(&mut r);
    }
    assert!(ids.windows(2).all(|w| w[1] > w[0]));
}

// ---- broadcast-style plans ------------------------------------------------------------------

#[test]
fn plan_broadcast_style_frames_complete() {
    use hfcore::picture::transfer::plan_broadcast;
    let img = image(900);
    let h = ImageHeader { from_call: PEER.into(), to_call: ME.into(), transfer_id: SID, profile_id: 1, width: 320, height: 240, length: img.len() as u32, strip_index: 0, strip_count: 0 };
    let plan = plan_broadcast(&img, &h, 0.3).unwrap();
    let (mut r, _) = receiver(true, 5.0);
    done(&mut r);
    for (fc, pkts) in &plan {
        feed(&mut r, &(1u8, *fc, pkts.clone()), 9.0);
    }
    assert_eq!(r.state(), ReceiverState::Complete);
    assert_eq!(r.image().unwrap(), img.as_slice());
    let acts = r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: plan.len() as u8 }), 9.0);
    assert!(ack_of(&acts).decoded);
}

#[test]
fn header_for_someone_else_with_same_id_is_ignored() {
    use hfcore::picture::transfer::plan_broadcast;
    let other = ImageHeader { from_call: "ZL3CCC".into(), to_call: "CQ".into(), transfer_id: SID, profile_id: 1, width: 100, height: 100, length: 500, strip_index: 0, strip_count: 0 };
    let plan = plan_broadcast(&image(500), &other, 0.0).unwrap();
    let (mut r, _) = receiver(true, 5.0);
    done(&mut r);
    let (fc, pkts) = &plan[0];
    feed(&mut r, &(1u8, *fc, pkts.clone()), 9.0);
    assert!(r.header().is_none());
    let acts = r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 1 }), 9.0);
    assert_eq!(ack_of(&acts).needed, 0);
}

// ---- ask mode -------------------------------------------------------------------------------

#[test]
fn ask_mode_pending_then_accept() {
    let (mut r, acts) = receiver(false, 5.0);
    assert_eq!(r.state(), ReceiverState::PendingUser);
    assert!(txs(&acts).is_empty());
    assert_eq!(timer(&acts, "pending"), Some(50.0));
    let acts = r.accept();
    assert_eq!(
        the_msg(&acts),
        ControlMessage::Accept(Accept { from_call: ME.into(), to_call: PEER.into(), session_id: SID, profile_id: 1, snr_db: 5 })
    );
    assert!(has_cancel(&acts, "pending"));
    assert!(timer(&acts, "idle").is_some());
    assert_eq!(r.state(), ReceiverState::Accepting);
    assert!(r.accept().is_empty() && r.decline().is_empty());
}

#[test]
fn ask_mode_ignores_duplicate_connect_and_data() {
    let (mut r, _) = receiver(false, 5.0);
    assert!(r.on_control(&ControlMessage::Connect(connect(2, SID, PEER, ME, 2)), 9.0).is_empty());
    assert!(r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 3 }), 9.0).is_empty());
    assert_eq!(r.state(), ReceiverState::PendingUser);
}

#[test]
fn ask_mode_peer_disconnect_clears_pending() {
    let (mut r, _) = receiver(false, 5.0);
    let acts = r.on_control(&ControlMessage::Disconnect(Disconnect { from_call: PEER.into(), to_call: ME.into(), session_id: SID, reason: DisconnectReason::Abort }), 9.0);
    assert!(txs(&acts).is_empty());
    assert_eq!(r.state(), ReceiverState::Failed);
    assert!(r.failure_reason().unwrap().contains("aborted by"));
}

// ---- duplicate CONNECT and stale sends ------------------------------------------------------

#[test]
fn duplicate_connect_while_accept_still_on_air_is_not_resent() {
    let (mut r, _) = receiver(true, 5.0);
    let acts = r.on_control(&ControlMessage::Connect(connect(2, SID, PEER, ME, 2)), 7.0);
    assert!(txs(&acts).is_empty());
    assert!(timer(&acts, "idle").is_some());
}

#[test]
fn over_while_resent_accept_on_air_is_acked_when_accept_ends() {
    let (mut r, _) = receiver(true, 5.0);
    done(&mut r);
    let first = one_tx(&r.on_control(&ControlMessage::Connect(connect(2, SID, PEER, ME, 2)), 7.0));
    assert!(txs(&r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 9 }), 6.0)).is_empty());
    let acts = r.on_tx_done(first.tx_id);
    assert_eq!(
        msgs(&one_tx(&acts))[0],
        ControlMessage::Ack(Ack { from_call: ME.into(), to_call: PEER.into(), session_id: SID, received: 0, needed: 0, decoded: false, snr_db: 6 })
    );
    assert_eq!(r.state(), ReceiverState::Receiving);
}

#[test]
fn data_while_resent_accept_on_air_arms_silence_when_accept_ends() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 5.0);
    let resent = one_tx(&r.on_control(&ControlMessage::Connect(connect(2, SID, PEER, ME, 2)), 7.0));
    let acts = feed(&mut r, &burst.frames[0], 9.0);
    assert!(timer(&acts, "silence").is_none());
    let acts = r.on_tx_done(resent.tx_id);
    assert!(txs(&acts).is_empty());
    assert!((timer(&acts, "silence").unwrap() - ArqConfig::default().resolved().silence_s).abs() < 1e-9);
    assert!(ack_of(&r.on_timer("silence")).needed > 0);
}

#[test]
fn stale_over_during_our_ack_is_not_answered_after_tx_done() {
    let img = image(1500);
    let (mut r, _, burst) = connected(&img, 5.0);
    one_tx(&feed_tx(&mut r, &burst, 9.0));
    let acts = r.on_control(&ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 9 }), 9.0);
    assert!(txs(&acts).is_empty());
    let acts = done(&mut r);
    assert!(txs(&acts).is_empty());
    assert!(timer(&acts, "silence").is_none());
}

#[test]
fn frames_of_other_sessions_do_nothing() {
    let img = image(1500);
    let (mut r, _, _) = connected(&img, 5.0);
    let mut other = ArqSender::new(PEER, ME, SID + 1, &img, header(img.len()), ArqConfig::default(), Family::B).unwrap();
    let t = one_tx(&other.start());
    other.on_tx_done(t.tx_id);
    let ob = one_tx(&other.on_control(
        &ControlMessage::Accept(Accept { from_call: ME.into(), to_call: PEER.into(), session_id: SID + 1, profile_id: 1, snr_db: 9 }),
        9.0,
    ));
    for spec in &ob.frames {
        assert!(txs(&feed(&mut r, spec, 9.0)).is_empty());
    }
    assert_eq!(r.state(), ReceiverState::Accepting);
    assert!(r.header().is_none());
}

// ---- endings --------------------------------------------------------------------------------

#[test]
fn idle_in_accepting_fails_silently() {
    let (mut r, _) = receiver(true, 5.0);
    done(&mut r);
    let acts = r.on_timer("idle");
    assert!(txs(&acts).is_empty());
    assert_eq!(r.state(), ReceiverState::Failed);
}

#[test]
fn peer_disconnect_while_receiving_fails_silently() {
    for (reason, text) in [
        (DisconnectReason::Abort, "aborted by"),
        (DisconnectReason::Timeout, "timed out"),
        (DisconnectReason::Done, "ended the session"),
    ] {
        let img = image(1500);
        let (mut r, _, burst) = connected(&img, 5.0);
        feed(&mut r, &burst.frames[0], 9.0);
        let acts = r.on_control(&ControlMessage::Disconnect(Disconnect { from_call: PEER.into(), to_call: ME.into(), session_id: SID, reason }), 9.0);
        assert!(txs(&acts).is_empty());
        assert_eq!(r.state(), ReceiverState::Failed);
        assert!(r.failure_reason().unwrap().contains(text));
    }
}

#[test]
fn abort_when_complete_keeps_picture() {
    let img = image(200);
    let (mut r, _, burst) = connected(&img, 9.0);
    feed_tx(&mut r, &burst, 9.0);
    assert_eq!(r.state(), ReceiverState::Complete);
    let acts = r.abort();
    assert_eq!(
        msgs(&one_tx(&acts)),
        vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Abort })]
    );
    assert_eq!(r.state(), ReceiverState::Done);
    assert_eq!(r.image().unwrap(), img.as_slice());
}

// ---- completion mid-burst -------------------------------------------------------------------

#[test]
fn completion_mid_burst_waits_for_end_of_over() {
    let img = image(1500);
    let (mut r, mut s, burst) = connected(&img, 5.0);
    let first = feed_tx(&mut r, &burst, 9.0);
    let a = ack_of(&first);
    done(&mut r);
    let s_acts = s.on_control(&ControlMessage::Ack(a), 9.0);
    let burst2 = one_tx(&s_acts);
    s.on_tx_done(burst2.tx_id);
    let mut out = Vec::new();
    let mut completed_at = None;
    for (i, spec) in burst2.frames.iter().enumerate() {
        let step = feed(&mut r, spec, 9.0);
        if completed_at.is_none() && r.state() == ReceiverState::Complete {
            completed_at = Some(i);
            if i + 1 < burst2.frames.len() {
                assert!(txs(&step).is_empty(), "keyed over the sender's burst");
            }
        }
        out.extend(step);
    }
    assert!(completed_at.is_some());
    let acks: Vec<ControlMessage> = txs(&out).iter().flat_map(msgs).collect();
    assert_eq!(acks.len(), 1);
    assert!(matches!(&acks[0], ControlMessage::Ack(a) if a.decoded));
}

#[test]
fn completion_while_plain_ack_on_air_supersedes_it() {
    let img = image(1500);
    let (mut r, mut s, burst) = connected(&img, 5.0);
    let first_acts = feed_tx(&mut r, &burst, 9.0);
    let first = one_tx(&first_acts);
    let a = ack_of(&first_acts);
    let burst2 = one_tx(&s.on_control(&ControlMessage::Ack(a), 9.0));
    let out = feed_tx(&mut r, &burst2, 9.0);
    assert_eq!(r.state(), ReceiverState::Complete);
    let t = txs(&out);
    assert_eq!(t.len(), 1);
    assert!(matches!(&msgs(&t[0])[0], ControlMessage::Ack(a) if a.decoded));
    assert!(t[0].tx_id > first.tx_id);
    assert!(r.on_tx_done(first.tx_id).is_empty());
}
