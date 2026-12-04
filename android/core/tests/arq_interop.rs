//! Port of the interop harness in `tests/session/test_arq_receiver.py`: an in-process
//! ArqSender (A, caller) <-> ArqReceiver (B, callee) simulation on a discrete event queue,
//! with chosen message drops, operator delay and random loss.
//!
//! The random streams are Rust's (xorshift), not Python's, so the cases check the same
//! invariants as the Python ones rather than the same seeds.
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use hfcore::link::control::{Ack, Connect, ControlMessage, Disconnect, DisconnectReason, Accept, Over};
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets::{self, PacketType};
use hfcore::modem::frames::{frame_seconds, DecodedFrame};
use hfcore::modem::params::profile_by_id;
use hfcore::picture::transfer::ImageHeader;
use hfcore::session::actions::{Action, SessionEvent};
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::arq_receiver::{ArqReceiver, ReceiverState};
use hfcore::session::arq_sender::{ArqSender, SenderState};
use hfcore::session::profile_select::Family;
use hfcore::link::control;

const ME: &str = "ZL2BBB";
const PEER: &str = "ZL1AAA";
const SID: u8 = 42;
const LEAD_US: i64 = 200_000;
const TAIL_US: i64 = 200_000;
const CW_US: i64 = 5_000_000;
const MAX_T_US: i64 = 3_000_000_000;

type Spec = (u8, FrameClass, Vec<Vec<u8>>);

/// Small deterministic PRNG (xorshift64*), so every run is reproducible.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo) as u64) as i64
    }
    fn chance(&mut self, p: f64) -> bool {
        (self.next() % 1_000_000) as f64 / 1_000_000.0 < p
    }
}

fn image(n: usize, seed: u64) -> Vec<u8> {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    (0..n).map(|_| r.next() as u8).collect()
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

/// Control messages carried by one burst frame (picture packets are skipped).
fn spec_msgs(spec: &Spec) -> Vec<ControlMessage> {
    let mut out = Vec::new();
    for raw in &spec.2 {
        let Some(p) = packets::unpack(raw) else { continue };
        if matches!(p.ptype, PacketType::Data | PacketType::ImageHeader | PacketType::CompactHeader) {
            continue;
        }
        if let Some(m) = control::from_packet(&p) {
            out.push(m);
        }
    }
    out
}

fn decoded_of(spec: &Spec, snr: f64) -> DecodedFrame {
    DecodedFrame {
        profile: profile_by_id(spec.0).unwrap(),
        class: spec.1,
        payloads: spec.2.iter().cloned().map(Some).collect(),
        snr_db: snr,
        freq_offset_hz: 0.0,
        start_sample: 0,
        cells: Vec::new(),
    }
}

#[derive(Clone, Debug)]
struct FrameInfo {
    over: usize,
    /// 0 = A (caller / ArqSender), 1 = B (callee / ArqReceiver).
    who: usize,
    index: usize,
    msgs: Vec<ControlMessage>,
    start: i64,
    n_frames: usize,
}

enum Ev {
    Timer { who: usize, name: String },
    TxDone { who: usize, tx_id: u32 },
    Deliver { to: usize, spec: Spec, fs: i64, fe: i64 },
    Operator,
}

type Drop = Box<dyn FnMut(&FrameInfo) -> bool>;

struct Link {
    cfg: ArqConfig,
    img: Vec<u8>,
    snr: f64,
    drop: Drop,
    rng: Rng,
    auto: bool,
    operator_delay_us: Option<i64>,
    t: i64,
    heap: BinaryHeap<Reverse<(i64, u64)>>,
    events: HashMap<u64, Ev>,
    seq: u64,
    timers: [HashMap<String, u64>; 2],
    pending: [Vec<(u64, Option<i64>)>; 2],
    iv: [Vec<(i64, i64)>; 2],
    notes: [Vec<SessionEvent>; 2],
    collisions: usize,
    over_no: usize,
    aired: Vec<FrameInfo>,
    snd: ArqSender,
    rcv: Option<ArqReceiver>,
}

impl Link {
    fn new(img: Vec<u8>, snr: f64, drop: Drop, seed: u64) -> Self {
        let cfg = ArqConfig::default();
        let snd = ArqSender::new(PEER, ME, SID, &img, header(img.len()), cfg.clone(), Family::B).unwrap();
        Link {
            cfg,
            img,
            snr,
            drop,
            rng: Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1),
            auto: true,
            operator_delay_us: None,
            t: 0,
            heap: BinaryHeap::new(),
            events: HashMap::new(),
            seq: 0,
            timers: [HashMap::new(), HashMap::new()],
            pending: [Vec::new(), Vec::new()],
            iv: [Vec::new(), Vec::new()],
            notes: [Vec::new(), Vec::new()],
            collisions: 0,
            over_no: 0,
            aired: Vec::new(),
            snd,
            rcv: None,
        }
    }

    fn at(&mut self, t: i64, ev: Ev) -> u64 {
        self.seq += 1;
        self.heap.push(Reverse((t, self.seq)));
        self.events.insert(self.seq, ev);
        self.seq
    }

    fn run(mut self) -> Self {
        let acts = self.snd.start();
        self.apply(0, acts);
        while let Some(Reverse((t, seq))) = self.heap.pop() {
            let Some(ev) = self.events.remove(&seq) else { continue };
            assert!(t < MAX_T_US, "simulation did not settle");
            self.t = t;
            match ev {
                Ev::Timer { who, name } => {
                    if self.timers[who].get(&name) == Some(&seq) {
                        self.timers[who].remove(&name);
                        let acts = if who == 0 {
                            self.snd.on_timer(&name)
                        } else {
                            self.rcv.as_mut().map(|r| r.on_timer(&name)).unwrap_or_default()
                        };
                        self.apply(who, acts);
                    }
                }
                Ev::TxDone { who, tx_id } => {
                    let acts = if who == 0 {
                        self.snd.on_tx_done(tx_id)
                    } else {
                        self.rcv.as_mut().map(|r| r.on_tx_done(tx_id)).unwrap_or_default()
                    };
                    self.apply(who, acts);
                }
                Ev::Deliver { to, spec, fs, fe } => self.deliver(to, &spec, fs, fe),
                Ev::Operator => {
                    let acts = self.rcv.as_mut().map(|r| r.accept()).unwrap_or_default();
                    self.apply(1, acts);
                }
            }
        }
        self
    }

    fn apply(&mut self, who: usize, acts: Vec<Action>) {
        for a in acts {
            match a {
                Action::Transmit(tx) => self.transmit(who, tx),
                Action::SetTimer { name, delay_s } => {
                    if let Some(old) = self.timers[who].remove(&name) {
                        self.events.remove(&old);
                    }
                    let id = self.at(self.t + (delay_s * 1e6) as i64, Ev::Timer { who, name: name.clone() });
                    self.timers[who].insert(name, id);
                }
                Action::CancelTimer { name } => {
                    if let Some(old) = self.timers[who].remove(&name) {
                        self.events.remove(&old);
                    }
                }
                Action::Notify(ev) => self.notes[who].push(ev),
            }
        }
    }

    fn transmit(&mut self, who: usize, tx: hfcore::session::actions::Transmit) {
        // a new transmit supersedes frames not yet fully aired and the pending tx_done
        let pend: Vec<(u64, Option<i64>)> = self.pending[who].drain(..).collect();
        for (tok, fe) in pend {
            if fe.map_or(true, |f| f > self.t) {
                self.events.remove(&tok);
            }
        }
        if let Some(last) = self.iv[who].last_mut() {
            if last.1 > self.t {
                last.1 = last.0.max(self.t);
            }
        }
        if tx.frames.is_empty() && !tx.cw_id {
            let acts = if who == 0 {
                self.snd.on_tx_done(tx.tx_id)
            } else {
                self.rcv.as_mut().map(|r| r.on_tx_done(tx.tx_id)).unwrap_or_default()
            };
            self.apply(who, acts);
            return;
        }
        let start = self.t + LEAD_US;
        let f_us = (frame_seconds(profile_by_id(0).unwrap()) * 1e6) as i64;
        let dur = tx.frames.len() as i64 * f_us + if tx.cw_id { CW_US } else { 0 };
        self.iv[who].push((start, start + dur));
        let over = self.over_no;
        self.over_no += 1;
        let other = 1 - who;
        for (i, spec) in tx.frames.iter().enumerate() {
            let fs = start + i as i64 * f_us;
            let fe = fs + f_us;
            let info = FrameInfo { over, who, index: i, msgs: spec_msgs(spec), start: fs, n_frames: tx.frames.len() };
            self.aired.push(info.clone());
            if (self.drop)(&info) {
                continue;
            }
            let lat = self.rng.range(600_000, 2_600_000);
            let tok = self.at(fe + lat, Ev::Deliver { to: other, spec: spec.clone(), fs, fe });
            self.pending[who].push((tok, Some(fe)));
        }
        let tok = self.at(start + dur + TAIL_US, Ev::TxDone { who, tx_id: tx.tx_id });
        self.pending[who].push((tok, None));
    }

    fn deliver(&mut self, to: usize, spec: &Spec, fs: i64, fe: i64) {
        if self.iv[to].iter().any(|&(a, b)| a < fe && fs < b) {
            self.collisions += 1;
            return;
        }
        let ms = spec_msgs(spec);
        if to == 0 {
            for m in &ms {
                let acts = self.snd.on_control(m, self.snr);
                self.apply(0, acts);
            }
            return;
        }
        if self.rcv.is_none() {
            for m in &ms {
                if let ControlMessage::Connect(c) = m {
                    if c.to_call == ME {
                        let r = ArqReceiver::new(ME, c, self.snr, self.auto, self.cfg.clone()).unwrap();
                        self.rcv = Some(r);
                        let acts = self.rcv.as_mut().unwrap().start();
                        self.apply(1, acts);
                        if let Some(d) = self.operator_delay_us {
                            let when = self.t + d;
                            self.at(when, Ev::Operator);
                        }
                        break;
                    }
                }
            }
            return;
        }
        let frame = decoded_of(spec, self.snr);
        let acts = self.rcv.as_mut().unwrap().on_data_frame(&frame);
        self.apply(1, acts);
        for m in &ms {
            let acts = self.rcv.as_mut().unwrap().on_control(m, self.snr);
            self.apply(1, acts);
        }
    }
}

fn first_matching(pred: impl Fn(&FrameInfo) -> bool + 'static) -> Drop {
    let mut hit = false;
    Box::new(move |i| {
        if !hit && pred(i) {
            hit = true;
            true
        } else {
            false
        }
    })
}

fn no_drop() -> Drop {
    Box::new(|_| false)
}

fn is_ack(info: &FrameInfo, decoded: Option<bool>) -> bool {
    info.who == 1
        && info.msgs.iter().any(|m| matches!(m, ControlMessage::Ack(a) if decoded.map_or(true, |d| a.decoded == d)))
}

fn has<F: Fn(&ControlMessage) -> bool>(msgs: &[ControlMessage], f: F) -> bool {
    msgs.iter().any(f)
}

fn assert_delivered(link: &Link) {
    assert_eq!(link.snd.state(), SenderState::Done, "{:?} {:?}", link.snd.failure_reason(), link.notes);
    let r = link.rcv.as_ref().expect("receiver was never created");
    assert_eq!(r.state(), ReceiverState::Done, "{:?}", r.failure_reason());
    assert_eq!(r.image().unwrap(), link.img.as_slice());
    assert!(link.notes[0].iter().any(|e| matches!(e, SessionEvent::Completed { .. })));
    assert!(link.notes[1].iter().any(|e| matches!(e, SessionEvent::Completed { .. })));
    assert!(link.timers[0].is_empty() && link.timers[1].is_empty());
}

#[test]
fn interop_clean_transfer() {
    for (snr, pname) in [(0.0, "ROBUST"), (5.0, "STANDARD"), (12.0, "FAST")] {
        let link = Link::new(image(1500, 1), snr, no_drop(), 1).run();
        assert_delivered(&link);
        assert_eq!(link.rcv.as_ref().unwrap().profile().name, pname);
        assert_eq!(link.collisions, 0);
        assert!(link.t < 400_000_000);
    }
}

#[test]
fn interop_first_ack_lost() {
    let link = Link::new(image(1500, 2), 10.0, first_matching(|i| is_ack(i, None)), 2).run();
    assert_delivered(&link);
    assert_eq!(link.collisions, 0);
    assert!(link.notes[0].iter().any(|e| matches!(e, SessionEvent::StateChanged { detail, .. } if detail.contains("polling"))));
}

#[test]
fn interop_final_ack_lost() {
    let link = Link::new(image(1500, 3), 10.0, first_matching(|i| is_ack(i, Some(true))), 3).run();
    assert_delivered(&link);
    assert_eq!(link.collisions, 0);
    // the lost one plus the answer to the sender's poll
    assert_eq!(link.aired.iter().filter(|i| is_ack(i, Some(true))).count(), 2);
}

#[test]
fn interop_first_accept_lost() {
    let drop = first_matching(|i| i.who == 1 && has(&i.msgs, |m| matches!(m, ControlMessage::Accept(_))));
    let link = Link::new(image(1500, 4), 10.0, drop, 4).run();
    assert_delivered(&link);
    assert_eq!(link.snd.attempt(), 2);
    assert_eq!(link.collisions, 0);
}

#[test]
fn interop_every_over_marker_lost_uses_silence() {
    // ROBUST: the Over is its own frame
    let drop: Drop = Box::new(|i| i.who == 0 && has(&i.msgs, |m| matches!(m, ControlMessage::Over(_))));
    let link = Link::new(image(1500, 5), 0.0, drop, 5).run();
    assert_delivered(&link);
    assert_eq!(link.collisions, 0);
}

#[test]
fn interop_two_consecutive_lost_frames_mid_burst_do_not_key_over_sender() {
    for seed in 0..8u64 {
        for snr in [0.0, 10.0, 20.0] {
            // in every data burst (>= 5 frames) frames 3 and 4 are lost: the receiver's silence
            // timer must hold until the burst (and its Over) has ended
            let drop: Drop = Box::new(|i| i.who == 0 && i.n_frames >= 5 && (i.index == 3 || i.index == 4));
            let link = Link::new(image(1500, seed), snr, drop, seed).run();
            assert_delivered(&link);
            assert_eq!(link.collisions, 0);
            let f_us = (frame_seconds(profile_by_id(0).unwrap()) * 1e6) as i64;
            let mut bursts: HashMap<usize, i64> = HashMap::new();
            for i in link.aired.iter().filter(|i| i.who == 0 && i.n_frames >= 5) {
                let e = bursts.entry(i.over).or_insert(0);
                *e = (*e).max(i.start + f_us);
            }
            assert!(!bursts.is_empty());
            for (&over, &end) in &bursts {
                let first = link.aired.iter().filter(|i| i.over == over).map(|i| i.start).min().unwrap();
                let clash = link
                    .aired
                    .iter()
                    .filter(|i| i.who == 1 && i.over != over)
                    .any(|i| first <= i.start && i.start < end);
                assert!(!clash, "callee transmitted inside the caller's burst (seed {seed}, snr {snr})");
            }
        }
    }
}

#[test]
fn interop_final_disconnect_lost_receiver_lingers_to_done() {
    let drop: Drop = Box::new(|i| i.who == 0 && has(&i.msgs, |m| matches!(m, ControlMessage::Disconnect(_))));
    let link = Link::new(image(1500, 6), 10.0, drop, 6).run();
    assert_delivered(&link);
}

#[test]
fn interop_ask_mode_operator_accepts_late() {
    let mut link = Link::new(image(1500, 7), 10.0, no_drop(), 7);
    link.auto = false;
    link.operator_delay_us = Some(25_000_000);
    let link = link.run();
    assert_delivered(&link);
    // the operator's click is not timed to the caller's retries, so the Accept may collide with
    // a CONNECT; the duplicate-CONNECT re-Accept repairs that
    assert!(link.snd.attempt() >= 2);
}

#[test]
fn interop_ask_mode_operator_never_answers() {
    let mut link = Link::new(image(1500, 8), 10.0, no_drop(), 8);
    link.auto = false;
    let link = link.run();
    assert_eq!(link.snd.state(), SenderState::Failed);
    assert!(link.snd.failure_reason().unwrap().contains("no answer"));
    assert_eq!(link.rcv.as_ref().unwrap().state(), ReceiverState::Failed);
    assert!(!link.aired.iter().any(|i| i.who == 1), "the callee never transmitted");
}

#[test]
fn interop_random_loss_invariants() {
    for seed in 0..12u64 {
        let mut rng = Rng(1000 + seed);
        let loss = 0.15 + 0.1 * (seed % 3) as f64;
        let snr = [0.0, 10.0, 20.0][(seed % 3) as usize];
        let drop: Drop = Box::new(move |_| rng.chance(loss));
        let link = Link::new(image(1200, seed), snr, drop, seed).run();
        let s = link.snd.state();
        assert!(s == SenderState::Done || s == SenderState::Failed);
        if let Some(r) = &link.rcv {
            assert!(r.state() == ReceiverState::Done || r.state() == ReceiverState::Failed);
            if r.state() == ReceiverState::Done {
                assert_eq!(r.image().unwrap(), link.img.as_slice());
            }
        }
        if s == SenderState::Done {
            let r = link.rcv.as_ref().unwrap();
            assert_eq!(r.state(), ReceiverState::Done);
            assert_eq!(r.image().unwrap(), link.img.as_slice());
        }
        assert!(link.timers[0].is_empty() && link.timers[1].is_empty());
    }
}

#[test]
fn interop_random_loss_mostly_delivers() {
    let mut ok = 0;
    for seed in 0..10u64 {
        let mut rng = Rng(seed + 1);
        let drop: Drop = Box::new(move |_| rng.chance(0.15));
        let link = Link::new(image(1200, seed), 10.0, drop, seed).run();
        if link.snd.state() == SenderState::Done {
            ok += 1;
        }
    }
    assert!(ok >= 8, "only {ok} of 10 delivered");
}

// Keep the imports used even when a case is cfg'd out.
#[allow(dead_code)]
fn _unused(_: Accept, _: Ack, _: Connect, _: Disconnect, _: DisconnectReason, _: Over, _: ImageHeader) {}
