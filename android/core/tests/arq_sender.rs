//! Port of `tests/session/test_arq_sender.py` (the sender cases; the choose/timer cases are in
//! `session_config.rs`, and the end-to-end TransferReceiver case is in the sender/receiver
//! interop tests of Task 5).
use hfcore::link::control::{
    Accept, Ack, Connect, ControlMessage, Disconnect, DisconnectReason, Over,
};
use hfcore::link::control;
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets::{self, Packet, PacketType};
use hfcore::modem::params::profile_by_name;
use hfcore::session::actions::{Action, SessionEvent, Transmit};
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::arq_sender::{ArqSender, SenderState};
use hfcore::session::profile_select::Family;
use hfcore::picture::transfer::ImageHeader;

const ME: &str = "ZL1AAA";
const PEER: &str = "ZL2BBB";
const SID: u8 = 42;

fn image(n: usize) -> Vec<u8> {
    // deterministic bytes, no dependency needed
    let mut s: u32 = 0x1234_5678;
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

fn sender_with(n: usize, cfg: ArqConfig) -> ArqSender {
    ArqSender::new(ME, PEER, SID, &image(n), header(n), cfg, Family::B).unwrap()
}

fn sender(n: usize) -> ArqSender {
    sender_with(n, ArqConfig::default())
}

fn accept(pid: u8) -> ControlMessage {
    ControlMessage::Accept(Accept {
        from_call: PEER.into(),
        to_call: ME.into(),
        session_id: SID,
        profile_id: pid,
        snr_db: 9,
    })
}

fn ack(received: u16, needed: u16, decoded: bool) -> ControlMessage {
    ControlMessage::Ack(Ack {
        from_call: PEER.into(),
        to_call: ME.into(),
        session_id: SID,
        received,
        needed,
        decoded,
        snr_db: 8,
    })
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

fn timer(actions: &[Action], name: &str) -> Option<f64> {
    actions.iter().find_map(|a| match a {
        Action::SetTimer { name: n, delay_s } if n == name => Some(*delay_s),
        _ => None,
    })
}

fn cancels(actions: &[Action], name: &str) -> bool {
    actions
        .iter()
        .any(|a| matches!(a, Action::CancelTimer { name: n } if n == name))
}

fn notify_failed(reason: &str) -> Action {
    Action::Notify(SessionEvent::Failed { reason: reason.into() })
}

/// Every packet of a transmit, decoded: (frame class, packet).
fn packets_of(tx: &Transmit) -> Vec<(FrameClass, Packet)> {
    let mut out = Vec::new();
    for (prof_id, class, raws) in &tx.frames {
        let prof = hfcore::modem::params::profile_by_id(*prof_id).unwrap();
        assert_eq!(raws.len(), prof.codewords_per_frame);
        for raw in raws {
            assert_eq!(raw.len(), prof.info_bytes_per_codeword());
            out.push((*class, packets::unpack(raw).expect("valid packet")));
        }
    }
    out
}

fn data_orders(tx: &Transmit) -> Vec<u16> {
    packets_of(tx)
        .into_iter()
        .filter(|(_, p)| p.ptype == PacketType::Data)
        .map(|(_, p)| p.index)
        .collect()
}

fn controls(tx: &Transmit) -> Vec<ControlMessage> {
    packets_of(tx)
        .into_iter()
        .filter(|(_, p)| {
            !matches!(p.ptype, PacketType::Data | PacketType::ImageHeader | PacketType::CompactHeader)
        })
        .filter_map(|(_, p)| control::from_packet(&p))
        .collect()
}

fn done(s: &mut ArqSender) -> Vec<Action> {
    let id = s.pending_tx_id().expect("a transmit is pending");
    s.on_tx_done(id)
}

/// Started, CONNECT reported, Accept received: returns the first burst's actions.
fn connected(pid: u8, n: usize) -> (ArqSender, Vec<Action>) {
    let mut s = sender(n);
    s.start();
    done(&mut s);
    let a = s.on_control(&accept(pid), 10.0);
    (s, a)
}

fn ids(actions: &[Action]) -> Vec<u32> {
    txs(actions).iter().map(|t| t.tx_id).collect()
}

#[test]
fn start_sends_busy_checked_connect_and_transfer_timer() {
    let mut s = sender(5000);
    let a = s.start();
    let tx = one_tx(&a);
    assert!(tx.needs_busy_check && !tx.cw_id);
    assert_eq!(tx.frames.len(), 1);
    let (prof, class, _) = &tx.frames[0];
    assert_eq!(*prof, profile_by_name("ROBUST").unwrap().id);
    assert_eq!(*class, FrameClass::Control);
    // QAM32 (id 5) is the top of family B, the default offer
    assert_eq!(
        controls(&tx),
        vec![ControlMessage::Connect(Connect {
            from_call: ME.into(),
            to_call: PEER.into(),
            session_id: SID,
            attempt: 1,
            max_profile_id: 5,
        })]
    );
    assert_eq!(timer(&a, "transfer"), Some(600.0));
    assert_eq!(s.state(), SenderState::Connecting);
    assert!(s.start().is_empty());
}

#[test]
fn no_answer_six_connects_then_failed() {
    let mut s = sender(5000);
    let mut sent = vec![one_tx(&s.start())];
    let wait = ArqConfig::default().resolved().connect_wait_s;
    for _ in 0..5 {
        let a = done(&mut s);
        assert!((timer(&a, "connect").unwrap() - wait).abs() < 1e-9);
        sent.push(one_tx(&s.on_timer("connect")));
    }
    let a = done(&mut s);
    assert!((timer(&a, "connect").unwrap() - wait).abs() < 1e-9);
    let a = s.on_timer("connect");
    assert!(txs(&a).is_empty());
    assert_eq!(s.state(), SenderState::Failed);
    assert_eq!(s.failure_reason(), Some("no answer from ZL2BBB"));
    let attempts: Vec<u8> = sent
        .iter()
        .map(|t| match &controls(t)[0] {
            ControlMessage::Connect(c) => c.attempt,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(attempts, vec![1, 2, 3, 4, 5, 6]);
    assert!(sent.iter().all(|t| t.needs_busy_check));
    assert!(a.contains(&notify_failed("no answer from ZL2BBB")));
    assert!(cancels(&a, "transfer"));
    assert!(s.on_timer("connect").is_empty());
    assert!(s.pending_tx_id().is_none()); // nothing left to report once failed
}

#[test]
fn connect_timer_only_after_tx_done() {
    let mut s = sender(5000);
    s.start();
    assert!(s.on_timer("connect").is_empty());
    assert_eq!(s.state(), SenderState::Connecting);
}

#[test]
fn ignored_messages_while_connecting() {
    let others = [
        ControlMessage::Accept(Accept { from_call: PEER.into(), to_call: ME.into(), session_id: SID + 1, profile_id: 1, snr_db: 9 }),
        ControlMessage::Accept(Accept { from_call: "ZL3CCC".into(), to_call: ME.into(), session_id: SID, profile_id: 1, snr_db: 9 }),
        ControlMessage::Accept(Accept { from_call: PEER.into(), to_call: "ZL9ZZZ".into(), session_id: SID, profile_id: 1, snr_db: 9 }),
        accept(6),
        ControlMessage::Connect(Connect { from_call: PEER.into(), to_call: ME.into(), session_id: SID, attempt: 1, max_profile_id: 2 }),
        ControlMessage::Over(Over { from_call: PEER.into(), to_call: ME.into(), session_id: SID, frames_in_burst: 3 }),
        ack(1, 2, false),
        ControlMessage::Disconnect(Disconnect { from_call: "ZL3CCC".into(), to_call: ME.into(), session_id: SID, reason: DisconnectReason::Declined }),
        ControlMessage::Disconnect(Disconnect { from_call: PEER.into(), to_call: ME.into(), session_id: SID + 1, reason: DisconnectReason::Declined }),
    ];
    for msg in others {
        let mut s = sender(5000);
        s.start();
        done(&mut s);
        assert!(s.on_control(&msg, 5.0).is_empty(), "{msg:?}");
        assert_eq!(s.state(), SenderState::Connecting);
    }
}

#[test]
fn callsigns_normalised() {
    let img = image(5000);
    let mut s = ArqSender::new(" zl1aaa ", "zl2bbb", SID, &img, header(5000), ArqConfig::default(), Family::B).unwrap();
    s.start();
    done(&mut s);
    assert_eq!(txs(&s.on_control(&accept(1), 9.0)).len(), 1);
}

#[test]
fn happy_path_standard() {
    let (mut s, a) = connected(1, 5000);
    assert!(cancels(&a, "connect"));
    assert_eq!(s.state(), SenderState::Sending);
    let tx = one_tx(&a);
    assert!(!tx.needs_busy_check && !tx.cw_id);
    let std_id = profile_by_name("STANDARD").unwrap().id;
    assert!(tx.frames.iter().all(|(p, _, _)| *p == std_id));
    // one full header packet in a HEADER frame, transfer id = session id
    let pk = packets_of(&tx);
    let hdr: Vec<&Packet> = pk.iter().filter(|(_, p)| p.ptype == PacketType::ImageHeader).map(|(_, p)| p).collect();
    assert_eq!(hdr.iter().map(|p| p.index).collect::<Vec<_>>(), vec![0]);
    assert_eq!(tx.frames[0].1, FrameClass::Header);
    assert!(pk.iter().all(|(_, p)| p.transfer_id == SID));
    // then burst_frames = 8 DATA frames; the last one's second slot is the Over
    let body = &tx.frames[1..];
    assert_eq!(body.len(), 8);
    assert!(body.iter().all(|(_, c, _)| *c == FrameClass::Data));
    assert_eq!(data_orders(&tx), (0..15).collect::<Vec<u16>>());
    let last = packets::unpack(&body[7].2[1]).unwrap();
    assert_eq!(last.ptype, PacketType::Over);
    assert_eq!(
        control::from_packet(&last),
        Some(ControlMessage::Over(Over { from_call: ME.into(), to_call: PEER.into(), session_id: SID, frames_in_burst: tx.frames.len() as u8 }))
    );
    assert_eq!(s.header().transfer_id, SID);
    assert_eq!(s.header().to_call, PEER);
    assert_eq!(s.header().from_call, ME);
    assert_eq!(s.header().profile_id, 1);
    assert_eq!(s.profile().unwrap().name, "STANDARD");

    let a = done(&mut s);
    assert_eq!(s.state(), SenderState::WaitAck);
    assert!((timer(&a, "ack").unwrap() - ArqConfig::default().resolved().ack_wait_s).abs() < 1e-9);

    let a = s.on_control(&ack(10, 157, false), 8.0);
    assert!(cancels(&a, "ack"));
    assert!(a.contains(&Action::Notify(SessionEvent::Progress { received: 10, needed: 157 })));
    let tx2 = one_tx(&a);
    // deficit (157 - 10 + 4) / 2 = 76 frames, capped at max_burst_frames = 48
    assert_eq!(tx2.frames.len(), 48);
    assert!(tx2.frames.iter().all(|(_, c, _)| *c == FrameClass::Data));
    assert_eq!(data_orders(&tx2), (15..110).collect::<Vec<u16>>());
    assert_eq!(controls(&tx2), vec![ControlMessage::Over(Over { from_call: ME.into(), to_call: PEER.into(), session_id: SID, frames_in_burst: 48 })]);

    done(&mut s);
    let a = s.on_control(&ack(157, 157, true), 8.0);
    let tx3 = one_tx(&a);
    assert!(tx3.cw_id);
    assert_eq!(controls(&tx3), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Done })]);
    assert_eq!(tx3.frames[0].0, profile_by_name("ROBUST").unwrap().id);
    assert_eq!(tx3.frames[0].1, FrameClass::Control);
    assert_eq!(s.state(), SenderState::Done);
    assert_eq!(s.failure_reason(), None);
    assert!(cancels(&a, "transfer") && cancels(&a, "ack"));
    assert!(a.iter().any(|x| matches!(x, Action::Notify(SessionEvent::Completed { .. }))));
    assert!(s.on_control(&ack(157, 157, true), 8.0).is_empty());
}

#[test]
fn small_deficit_burst_size() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    let tx = one_tx(&s.on_control(&ack(150, 157, false), 8.0));
    assert_eq!(tx.frames.len(), 6); // ceil((157 - 150 + 4) / 2)
    assert_eq!(data_orders(&tx).len(), 2 * 6 - 1);
}

#[test]
fn surplus_ack_still_sends_one_frame() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    let tx = one_tx(&s.on_control(&ack(300, 157, false), 8.0));
    assert_eq!(tx.frames.len(), 1);
    assert_eq!(data_orders(&tx).len(), 1);
    assert_eq!(controls(&tx).len(), 1);
}

#[test]
fn robust_over_is_extra_control_frame() {
    let (mut s, a) = connected(0, 5000);
    let tx = one_tx(&a);
    let rob = profile_by_name("ROBUST").unwrap().id;
    assert!(tx.frames.iter().all(|(p, _, _)| *p == rob));
    assert_eq!(tx.frames.iter().filter(|(_, c, _)| *c == FrameClass::Data).count(), 8);
    assert_eq!(data_orders(&tx).len(), 8);
    assert_eq!(tx.frames.last().unwrap().1, FrameClass::Control);
    assert_eq!(controls(&tx), vec![ControlMessage::Over(Over { from_call: ME.into(), to_call: PEER.into(), session_id: SID, frames_in_burst: tx.frames.len() as u8 })]);
    done(&mut s);
    let tx2 = one_tx(&s.on_control(&ack(10, 157, false), 8.0));
    assert_eq!(tx2.frames.len(), 48 + 1);
    assert_eq!(data_orders(&tx2), (8..56).collect::<Vec<u16>>());
}

#[test]
fn fast_profile_symbol_size() {
    let (s, a) = connected(2, 5000);
    let tx = one_tx(&a);
    let fast = profile_by_name("FAST").unwrap();
    let d: Vec<Packet> = packets_of(&tx).into_iter().filter(|(_, p)| p.ptype == PacketType::Data).map(|(_, p)| p).collect();
    assert_eq!(d[0].payload.len(), fast.info_bytes_per_codeword() - 6);
    assert_eq!(s.header().profile_id, 2);
}

#[test]
fn duplicate_accept_ignored_after_connect() {
    let (mut s, _) = connected(1, 5000);
    assert!(s.on_control(&accept(1), 9.0).is_empty());
    done(&mut s);
    assert!(s.on_control(&accept(1), 9.0).is_empty());
    assert_eq!(s.state(), SenderState::WaitAck);
}

#[test]
fn ack_ignored_while_sending() {
    let (mut s, _) = connected(1, 5000);
    assert!(s.on_control(&ack(10, 157, false), 8.0).is_empty());
    assert_eq!(s.state(), SenderState::Sending);
}

#[test]
fn header_repeated_when_receiver_has_none() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    let tx = one_tx(&s.on_control(&ack(0, 0, false), 8.0));
    let hdr: Vec<u16> = packets_of(&tx).iter().filter(|(_, p)| p.ptype == PacketType::ImageHeader).map(|(_, p)| p.index).collect();
    assert_eq!(hdr, vec![0]);
    assert_eq!(tx.frames[0].1, FrameClass::Header);
    assert_eq!(tx.frames.len(), 1 + 8);
    assert_eq!(data_orders(&tx), (15..30).collect::<Vec<u16>>());
    done(&mut s);
    let tx2 = one_tx(&s.on_control(&ack(20, 157, false), 8.0));
    assert!(packets_of(&tx2).iter().all(|(_, p)| p.ptype != PacketType::ImageHeader && p.ptype != PacketType::CompactHeader));
}

#[test]
fn two_polls_then_lost_contact() {
    let (mut s, _) = connected(1, 5000);
    let wait = ArqConfig::default().resolved().ack_wait_s;
    done(&mut s);
    let mut polls = Vec::new();
    for i in 0..2 {
        let a = s.on_timer("ack");
        let tx = one_tx(&a);
        assert_eq!(tx.frames.len(), 2);
        assert!(!tx.cw_id);
        assert_eq!(data_orders(&tx).len(), 3);
        assert_eq!(controls(&tx), vec![ControlMessage::Over(Over { from_call: ME.into(), to_call: PEER.into(), session_id: SID, frames_in_burst: 2 })]);
        assert_eq!(s.missed_acks(), i + 1);
        polls.push(tx);
        assert!((timer(&done(&mut s), "ack").unwrap() - wait).abs() < 1e-9);
    }
    let a = s.on_timer("ack");
    let tx = one_tx(&a);
    assert!(tx.cw_id);
    assert_eq!(controls(&tx), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Timeout })]);
    assert_eq!(s.state(), SenderState::Failed);
    assert_eq!(s.failure_reason(), Some("lost contact with ZL2BBB"));
    assert!(a.contains(&notify_failed("lost contact with ZL2BBB")));
    assert_eq!(data_orders(&polls[0]), vec![15, 16, 17]);
    assert_eq!(data_orders(&polls[1]), vec![18, 19, 20]);
}

#[test]
fn robust_poll_is_two_data_frames_plus_over() {
    let (mut s, _) = connected(0, 5000);
    done(&mut s);
    let tx = one_tx(&s.on_timer("ack"));
    let classes: Vec<FrameClass> = tx.frames.iter().map(|(_, c, _)| *c).collect();
    assert_eq!(classes, vec![FrameClass::Data, FrameClass::Data, FrameClass::Control]);
}

#[test]
fn any_ack_resets_missed_count() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    s.on_timer("ack");
    done(&mut s);
    s.on_timer("ack");
    done(&mut s);
    assert_eq!(s.missed_acks(), 2);
    s.on_control(&ack(30, 157, false), 8.0);
    assert_eq!(s.missed_acks(), 0);
    done(&mut s);
    for _ in 0..2 {
        let tx = one_tx(&s.on_timer("ack"));
        assert!(matches!(controls(&tx).last(), Some(ControlMessage::Over(_))));
        done(&mut s);
    }
    s.on_timer("ack");
    assert_eq!(s.state(), SenderState::Failed);
}

#[test]
fn ack_timer_ignored_outside_wait_ack() {
    let (mut s, _) = connected(1, 5000);
    assert!(s.on_timer("ack").is_empty());
    assert_eq!(s.state(), SenderState::Sending);
}

#[test]
fn transfer_timeout_after_connect() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    let a = s.on_timer("transfer");
    let tx = one_tx(&a);
    assert!(tx.cw_id);
    assert_eq!(controls(&tx), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Timeout })]);
    assert_eq!(s.state(), SenderState::Failed);
    assert_eq!(s.failure_reason(), Some("transfer timed out"));
}

#[test]
fn transfer_timeout_while_connecting_is_silent() {
    let mut s = sender(5000);
    s.start();
    let a = s.on_timer("transfer");
    assert!(txs(&a).is_empty());
    assert_eq!(s.state(), SenderState::Failed);
    assert_eq!(s.failure_reason(), Some("transfer timed out"));
}

#[test]
fn transfer_timeout_while_sending() {
    let (mut s, _) = connected(1, 5000);
    let a = s.on_timer("transfer");
    assert!(one_tx(&a).cw_id);
    assert_eq!(s.state(), SenderState::Failed);
}

#[test]
fn peer_disconnect_while_connecting() {
    let cases = [
        (DisconnectReason::Declined, "declined by ZL2BBB"),
        (DisconnectReason::Blocked, "ZL2BBB could not transmit"),
        (DisconnectReason::Abort, "aborted by ZL2BBB"),
        (DisconnectReason::Timeout, "ZL2BBB timed out"),
    ];
    for (reason, text) in cases {
        let mut s = sender(5000);
        s.start();
        done(&mut s);
        let a = s.on_control(&ControlMessage::Disconnect(Disconnect { from_call: PEER.into(), to_call: ME.into(), session_id: SID, reason }), 5.0);
        assert!(txs(&a).is_empty());
        assert_eq!(s.state(), SenderState::Failed);
        assert_eq!(s.failure_reason(), Some(text));
        assert!(cancels(&a, "connect"));
    }
}

#[test]
fn peer_abort_mid_transfer() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    let a = s.on_control(&ControlMessage::Disconnect(Disconnect { from_call: PEER.into(), to_call: ME.into(), session_id: SID, reason: DisconnectReason::Abort }), 5.0);
    assert!(txs(&a).is_empty());
    assert_eq!(s.state(), SenderState::Failed);
    assert!(s.failure_reason().unwrap().contains("aborted"));
}

#[test]
fn abort_before_accept_sends_nothing() {
    let mut s = sender(5000);
    s.start();
    let a = s.abort();
    assert!(txs(&a).is_empty());
    assert_eq!(s.state(), SenderState::Failed);
    assert_eq!(s.failure_reason(), Some("aborted"));
    assert!(s.abort().is_empty());
}

#[test]
fn abort_before_start() {
    let mut s = sender(5000);
    assert!(txs(&s.abort()).is_empty());
    assert_eq!(s.state(), SenderState::Failed);
    assert!(s.start().is_empty());
}

#[test]
fn abort_after_accept_sends_disconnect() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    let tx = one_tx(&s.abort());
    assert!(tx.cw_id);
    assert_eq!(controls(&tx), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Abort })]);
    assert_eq!(s.state(), SenderState::Failed);
    assert!(s.on_control(&ack(1, 2, false), 1.0).is_empty());
    assert!(s.on_timer("ack").is_empty());
}

#[test]
fn packet_indices_strictly_increasing_across_bursts() {
    let (mut s, a) = connected(1, 5000);
    let mut orders = data_orders(&one_tx(&a));
    done(&mut s);
    orders.extend(data_orders(&one_tx(&s.on_timer("ack"))));
    done(&mut s);
    orders.extend(data_orders(&one_tx(&s.on_control(&ack(0, 0, false), 8.0))));
    done(&mut s);
    orders.extend(data_orders(&one_tx(&s.on_control(&ack(40, 157, false), 8.0))));
    done(&mut s);
    orders.extend(data_orders(&one_tx(&s.on_control(&ack(140, 157, false), 8.0))));
    assert!(orders.len() > 50);
    assert!(orders.windows(2).all(|w| w[1] > w[0]));
    assert_eq!(orders, (0..orders.len() as u16).collect::<Vec<u16>>());
}

#[test]
fn pool_exhausted_fails_cleanly() {
    // 100 B at STANDARD: k = 4, pool = max(16, 68) = 68 packets
    let (mut s, a) = connected(1, 100);
    let mut orders = data_orders(&one_tx(&a));
    let mut last = a;
    for _ in 0..40 {
        done(&mut s);
        last = s.on_control(&ack(0, 4, false), 8.0);
        if s.state() == SenderState::Failed {
            break;
        }
        orders.extend(data_orders(&one_tx(&last)));
    }
    assert_eq!(s.state(), SenderState::Failed);
    assert_eq!(s.failure_reason(), Some("ran out of fresh packets"));
    let tx = one_tx(&last);
    assert!(tx.cw_id);
    assert_eq!(controls(&tx), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Timeout })]);
    assert_eq!(orders, (0..68).collect::<Vec<u16>>());
}

#[test]
fn pool_exhausted_by_poll() {
    let (mut s, a) = connected(1, 100);
    let mut sent = data_orders(&one_tx(&a)).len();
    done(&mut s);
    while sent < 68 {
        let tx = one_tx(&s.on_control(&ack(0, 4, false), 8.0));
        sent += data_orders(&tx).len();
        done(&mut s);
    }
    let a = s.on_timer("ack");
    assert_eq!(s.state(), SenderState::Failed);
    assert_eq!(s.failure_reason(), Some("ran out of fresh packets"));
    assert_eq!(controls(&one_tx(&a)), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason: DisconnectReason::Timeout })]);
}

#[test]
fn extreme_ack_values_never_panic() {
    let (mut s, _) = connected(1, 5000);
    done(&mut s);
    let a = s.on_control(&ack(u16::MAX, 0, false), 127.0);
    assert!(a.is_empty() || !txs(&a).is_empty());
    assert_ne!(s.state(), SenderState::Connecting);
    assert!(s.on_tx_done(0).is_empty());
    assert!(s.on_timer("nonsense").is_empty());
}

#[test]
fn accept_while_connect_pending_is_held_until_that_connect_finishes() {
    let mut s = sender(5000);
    let id1 = s.start().iter().find_map(|a| match a { Action::Transmit(t) => Some(t.tx_id), _ => None }).unwrap();
    done(&mut s);
    let id2 = one_tx(&s.on_timer("connect")).tx_id;
    assert!(id2 > id1);
    assert_eq!(s.pending_tx_id(), Some(id2));
    let a = s.on_control(&accept(1), 9.0);
    assert!(txs(&a).is_empty());
    assert!(cancels(&a, "connect"));
    assert_eq!(s.state(), SenderState::Connecting);
    assert_eq!(s.profile().unwrap().name, "STANDARD");
    assert!(s.on_control(&accept(1), 9.0).is_empty());
    assert!(s.on_tx_done(id1).is_empty());
    let a = s.on_tx_done(id2);
    assert!(timer(&a, "ack").is_none() && timer(&a, "connect").is_none());
    let tx = one_tx(&a);
    assert!(tx.tx_id > id2);
    assert_eq!(s.state(), SenderState::Sending);
    assert_eq!(data_orders(&tx), (0..15).collect::<Vec<u16>>());
    assert!(s.on_timer("connect").is_empty());
    let a = s.on_tx_done(tx.tx_id);
    assert_eq!(s.state(), SenderState::WaitAck);
    assert!(timer(&a, "ack").is_some());
}

#[test]
fn accept_during_first_connect_is_held() {
    let mut s = sender(5000);
    let id1 = s.start().iter().find_map(|a| match a { Action::Transmit(t) => Some(t.tx_id), _ => None }).unwrap();
    let a = s.on_control(&accept(0), 9.0);
    assert!(txs(&a).is_empty());
    let tx = one_tx(&s.on_tx_done(id1));
    assert_eq!(tx.frames[0].0, profile_by_name("ROBUST").unwrap().id);
    assert_eq!(tx.frames[0].1, FrameClass::Header);
}

#[test]
fn held_accept_then_abort_or_timeout_tells_the_peer() {
    for (reason, is_abort) in [(DisconnectReason::Abort, true), (DisconnectReason::Timeout, false)] {
        let mut s = sender(5000);
        s.start();
        s.on_control(&accept(1), 9.0);
        let a = if is_abort { s.abort() } else { s.on_timer("transfer") };
        let tx = one_tx(&a);
        assert!(tx.cw_id);
        assert_eq!(controls(&tx), vec![ControlMessage::Disconnect(Disconnect { from_call: ME.into(), to_call: PEER.into(), session_id: SID, reason })]);
        assert_eq!(s.state(), SenderState::Failed);
    }
}

#[test]
fn stale_tx_done_for_superseded_transmit_is_ignored() {
    let (mut s, a) = connected(1, 5000);
    let burst = one_tx(&a).tx_id;
    assert!(s.on_tx_done(burst + 100).is_empty());
    assert!(s.on_tx_done(burst - 1).is_empty());
    assert_eq!(s.state(), SenderState::Sending);
    let disc = one_tx(&s.on_timer("transfer")).tx_id;
    assert!(disc > burst);
    assert!(s.on_tx_done(burst).is_empty());
    assert!(s.on_tx_done(disc).is_empty());
    assert_eq!(s.state(), SenderState::Failed);
}

#[test]
fn tx_ids_strictly_increasing_and_tx_done_once() {
    let mut s = sender(5000);
    let mut all = ids(&s.start());
    done(&mut s);
    all.extend(ids(&s.on_control(&accept(1), 9.0)));
    let first = *all.last().unwrap();
    assert!((timer(&done(&mut s), "ack").unwrap() - ArqConfig::default().resolved().ack_wait_s).abs() < 1e-9);
    assert!(s.on_tx_done(first).is_empty());
    all.extend(ids(&s.on_timer("ack")));
    done(&mut s);
    all.extend(ids(&s.on_control(&ack(1, 157, true), 9.0)));
    assert_eq!(all.len(), 4);
    assert!(all.windows(2).all(|w| w[1] > w[0]));
    assert!(all[0] >= 1);
}

/// A rate change follows the receiver's SNR inside the accepted family only.
#[test]
fn dynamic_rate_follows_changing_snr_inside_fast_family() {
    let (mut s, _) = connected(2, 60000);
    let mut profs = Vec::new();
    for snr in [25i8, 25, 25, 5, 5, 5, 25, 25] {
        done(&mut s);
        s.on_control(&ControlMessage::Ack(Ack { from_call: PEER.into(), to_call: ME.into(), session_id: SID, received: 10, needed: 200, decoded: false, snr_db: snr }), 0.0);
        profs.push(s.profile().unwrap().name);
    }
    assert!(profs.iter().all(|p| *p == "FAST" || *p == "HYPER"));
    assert_eq!(&profs[..3], &["FAST", "HYPER", "HYPER"]);
    assert_eq!(profs[3], "FAST");
    assert_eq!(profs[profs.len() - 1], "HYPER");
}

#[test]
fn dynamic_rate_never_leaves_robust_family_either() {
    let (mut s, _) = connected(0, 60000);
    let mut profs = Vec::new();
    for snr in [20i8, 20, 20, 20, -20, -20] {
        done(&mut s);
        s.on_control(&ControlMessage::Ack(Ack { from_call: PEER.into(), to_call: ME.into(), session_id: SID, received: 10, needed: 200, decoded: false, snr_db: snr }), 0.0);
        profs.push(s.profile().unwrap().name);
    }
    assert!(profs.iter().all(|p| ["ROBUST", "STANDARD", "PSK8"].contains(p)));
    assert!(profs.contains(&"STANDARD"));
}
