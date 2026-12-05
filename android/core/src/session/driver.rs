//! Sans-IO connected-mode runner for the Android app: one session at a time, driven by the host's
//! clock, its decoded frames and its played-audio callbacks. The host keys the radio and plays the
//! audio of each [`DriverCommand::Play`], then calls [`ArqDriver::on_played`]. This type never
//! touches a rig, a clock or a file store. It is the one-session subset of the desktop station
//! engine (`desktop/station/src/engine.rs`): same over state machine, same guards, same timers.
use std::collections::VecDeque;

use crate::audio::resample::from_modem_rate;
use crate::link::callsign::normalize;
use crate::link::control::{self, Connect, ControlMessage};
use crate::link::frame_header::FrameClass;
use crate::link::packets::{self, PacketType};
use crate::modem::frames::{build_frame, DecodedFrame};
use crate::modem::params::{profile_by_id, FS};
use crate::picture::transfer::ImageHeader;
use crate::session::actions::{Action, SessionEvent, Transmit};
use crate::session::arq_config::ArqConfig;
use crate::session::arq_receiver::{ArqReceiver, ReceiverState};
use crate::session::arq_sender::ArqSender;
use crate::session::profile_select::Family;
use crate::station::busy::BusyDetector;
use crate::station::cwid::{cw_id_audio, cw_id_seconds};

/// Slack after an over's airtime before a missing `on_played` is treated as a stuck radio.
pub const PLAY_SLACK_S: f64 = 3.0;
/// How long a finished `(peer, session id)` is remembered, so late frames do not restart it.
pub const RECENT_S: f64 = 120.0;
/// Silence between a data over and its CW ID (as the engine).
pub const CW_GAP_S: f64 = 1.0;
/// A CW-only over that cannot get a clear channel is skipped after this long (engine `CW_CLEAR_CAP_S`).
pub const CW_CLEAR_CAP_S: f64 = 20.0;
/// The peer's CW ID is assumed at this speed at most (as the engine).
pub const CW_PEER_WPM: f64 = 5.0;
pub const CW_REPLY_MARGIN_S: f64 = 1.0;
pub const CW_REPLY_FALLBACK_S: f64 = 12.0;
/// A held over that needs a clear channel is sent anyway after this long (data), or skipped (CW).
pub const BUSY_HOLD_CAP_S: f64 = 20.0;
/// Extra time past `transfer bound + linger` before the watchdog gives up on a session.
pub const WATCHDOG_EXTRA_S: f64 = 60.0;

const EPS: f64 = 1e-9;
const MAX_ACTIONS: usize = 10_000;

/// What the host must do. Commands come back from [`ArqDriver::poll`] in the order they were made.
#[derive(Clone, Debug)]
pub enum DriverCommand {
    /// Key (through the host's transmit controller), play `pcm` (mono i16 at `rate`), un-key, then
    /// call `on_played(over_id)`. A new Play supersedes the previous one: the host stops it first.
    Play { over_id: u64, pcm: Vec<i16>, rate: u32, kind: &'static str },
    /// Stop the current over at once and un-key (abort, session gave up, watchdog).
    StopTx,
    Event(SessionEvent),
    /// A CONNECT arrived for this station and is waiting for accept/decline (ask mode) or was
    /// accepted automatically.
    Incoming { from: String },
    Log(String),
    /// The session ended and its picture (callee) is ready to save.
    Received { header: ImageHeader, webp: Vec<u8> },
}

#[derive(Clone, Debug)]
pub struct DriverConfig {
    pub my_call: String,
    pub auto_accept: bool,
    pub cw_id: bool,
    pub cw_wpm: u32,
    pub tx_level: f64,
    pub center_hz: f64,
    /// Sample rate of the `pcm` in `Play` commands.
    pub rate: u32,
    pub arq: ArqConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Sender,
    Receiver,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Role::Sender => "sender",
            Role::Receiver => "receiver",
        }
    }
}

/// The hfcore session behind the active role.
enum Sess {
    Sender(ArqSender),
    Receiver(ArqReceiver),
}

impl Sess {
    fn start(&mut self) -> Vec<Action> {
        match self {
            Sess::Sender(s) => s.start(),
            Sess::Receiver(r) => r.start(),
        }
    }
    fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action> {
        match self {
            Sess::Sender(s) => s.on_tx_done(tx_id),
            Sess::Receiver(r) => r.on_tx_done(tx_id),
        }
    }
    fn on_timer(&mut self, name: &str) -> Vec<Action> {
        match self {
            Sess::Sender(s) => s.on_timer(name),
            Sess::Receiver(r) => r.on_timer(name),
        }
    }
    fn on_control(&mut self, msg: &ControlMessage, snr: f64) -> Vec<Action> {
        match self {
            Sess::Sender(s) => s.on_control(msg, snr),
            Sess::Receiver(r) => r.on_control(msg, snr),
        }
    }
    fn on_data_frame(&mut self, fr: &DecodedFrame) -> Vec<Action> {
        match self {
            Sess::Sender(_) => Vec::new(),
            Sess::Receiver(r) => r.on_data_frame(fr),
        }
    }
    fn accept(&mut self) -> Vec<Action> {
        match self {
            Sess::Sender(_) => Vec::new(),
            Sess::Receiver(r) => r.accept(),
        }
    }
    fn decline(&mut self) -> Vec<Action> {
        match self {
            Sess::Sender(_) => Vec::new(),
            Sess::Receiver(r) => r.decline(),
        }
    }
    fn abort(&mut self) -> Vec<Action> {
        match self {
            Sess::Sender(s) => s.abort(),
            Sess::Receiver(r) => r.abort(),
        }
    }
    fn state_name(&self) -> &'static str {
        match self {
            Sess::Sender(s) => s.state().name(),
            Sess::Receiver(r) => r.state().name(),
        }
    }
    fn is_terminal(&self) -> bool {
        match self {
            Sess::Sender(s) => s.is_terminal(),
            Sess::Receiver(r) => matches!(r.state(), ReceiverState::Done | ReceiverState::Failed),
        }
    }
    fn pending_tx_id(&self) -> Option<u32> {
        match self {
            Sess::Sender(s) => s.pending_tx_id(),
            Sess::Receiver(r) => r.pending_tx_id(),
        }
    }
    /// Longest the transfer may take; the watchdog allows this plus linger plus slack.
    fn bound_s(&self) -> f64 {
        match self {
            Sess::Sender(s) => s.transfer_timeout_s(),
            Sess::Receiver(r) => r.transfer_bound_s(),
        }
    }
}

struct Active {
    role: Role,
    sess: Sess,
    sid: u8,
    peer: String,
    started_s: f64,
    /// Session generation: overs carry it so a closed session's overs can be told apart.
    gen: u64,
    timers: Vec<(String, f64)>,
    /// The receiver's picture was already handed to the host.
    rx_saved: bool,
}

/// An over waiting for its guards (busy channel, CW window) before it is played.
struct Held {
    over_id: u64,
    tx: Transmit,
    gen: u64,
    since_s: f64,
}

/// The over on the air now.
struct Playing {
    over_id: u64,
    gen: u64,
    tx_id: u32,
    deadline_s: f64,
}

pub struct ArqDriver {
    cfg: DriverConfig,
    busy: BusyDetector,
    active: Option<Active>,
    gen: u64,
    next_over: u64,
    held: Option<Held>,
    playing: Option<Playing>,
    /// `(from_call, session id, expires_s)` of finished sessions.
    recent: Vec<(String, u8, f64)>,
    rng: u64,
    /// Last time a control message from another station was decoded (CW window start).
    last_peer_s: f64,
    out: VecDeque<DriverCommand>,
}

/// Scale so the peak is `level` (as the engine's `scale_to_peak`).
fn scale_to_peak(x: &[f64], level: f64) -> Vec<f64> {
    let peak = x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    if peak <= 0.0 {
        return vec![0.0; x.len()];
    }
    let k = level / peak;
    x.iter().map(|v| v * k).collect()
}

fn is_picture(p: PacketType) -> bool {
    matches!(p, PacketType::Data | PacketType::ImageHeader | PacketType::CompactHeader)
}

/// Control messages carried by a transmit (for the played-over kind).
fn tx_messages(tx: &Transmit) -> Vec<ControlMessage> {
    let mut out = Vec::new();
    for (_, _, pkts) in &tx.frames {
        for raw in pkts {
            if let Some(pkt) = packets::unpack(raw).filter(|p| !is_picture(p.ptype)) {
                if let Some(msg) = control::from_packet(&pkt) {
                    out.push(msg);
                }
            }
        }
    }
    out
}

impl ArqDriver {
    /// A driver whose session ids are seeded from the clock (as the desktop engine's), so a new
    /// driver never repeats the ids of the one before it: the callee ignores a repeated
    /// `(caller, session id)` for `RECENT_S`, and the app rebuilds its driver on every Listen
    /// toggle and settings change.
    pub fn new(cfg: DriverConfig) -> Self {
        // A per-process count as well: two drivers made in one clock tick still differ.
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        Self::with_seed(cfg, nanos ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    /// A driver with a fixed session-id seed (tests; mixed with the callsign).
    pub fn with_seed(mut cfg: DriverConfig, seed: u64) -> Self {
        if let Ok(c) = normalize(&cfg.my_call) {
            cfg.my_call = c;
        }
        let seed = cfg.my_call.bytes().fold(0x9E37_79B9_7F4A_7C15u64 ^ seed, |h, b| {
            h.rotate_left(5) ^ u64::from(b)
        });
        let busy = BusyDetector::new(cfg.center_hz, 2.0, 3.0, 4.0, 10.0, 1.0 / 30.0);
        ArqDriver {
            cfg,
            busy,
            active: None,
            gen: 0,
            next_over: 1,
            held: None,
            playing: None,
            recent: Vec::new(),
            rng: seed | 1,
            last_peer_s: f64::NEG_INFINITY,
            out: VecDeque::new(),
        }
    }

    /// Start a caller session that sends `webp` to `their_call`.
    pub fn connect(
        &mut self,
        their_call: &str,
        webp: Vec<u8>,
        width: u16,
        height: u16,
        family: Family,
        now_s: f64,
    ) -> Result<(), String> {
        if self.active.is_some() {
            return Err("a session is already active".into());
        }
        let their = normalize(their_call)?;
        let sid = self.next_sid();
        let header = ImageHeader {
            from_call: self.cfg.my_call.clone(),
            to_call: their.clone(),
            transfer_id: sid,
            profile_id: 0,
            width,
            height,
            length: u32::try_from(webp.len()).map_err(|_| "image too large".to_string())?,
            strip_index: 0,
            strip_count: 0,
        };
        let sender = ArqSender::new(
            &self.cfg.my_call,
            &their,
            sid,
            &webp,
            header,
            self.cfg.arq.clone(),
            family,
        )?;
        self.start_active(Role::Sender, Sess::Sender(sender), sid, their, now_s);
        Ok(())
    }

    /// Frames decoded from the receive audio, with the control messages and picture packets they
    /// carry. Routed as the engine's `_route`.
    pub fn on_frames(&mut self, frames: &[DecodedFrame], now_s: f64) {
        for fr in frames {
            let mut tids: Vec<u8> = Vec::new();
            let mut controls: Vec<ControlMessage> = Vec::new();
            for raw in fr.payloads.iter().flatten() {
                let Some(pkt) = packets::unpack(raw) else { continue };
                if is_picture(pkt.ptype) {
                    if !tids.contains(&pkt.transfer_id) {
                        tids.push(pkt.transfer_id);
                    }
                } else if let Some(msg) = control::from_packet(&pkt) {
                    if msg.from_call() != self.cfg.my_call {
                        controls.push(msg);
                    }
                }
            }
            if !controls.is_empty() {
                self.last_peer_s = now_s;
            }
            if !tids.is_empty() {
                let to_session = self.active.as_ref().is_some_and(|a| {
                    a.role == Role::Receiver && tids.contains(&a.sid)
                });
                if to_session {
                    let acts = self.active.as_mut().map(|a| a.sess.on_data_frame(fr)).unwrap_or_default();
                    self.run(acts, now_s);
                }
            }
            for msg in controls {
                self.route_control(&msg, fr.snr_db, now_s);
            }
            self.after_step(now_s);
        }
    }

    /// Receive audio at 8 kHz (the modem rate). Ignored while this station is keyed.
    pub fn on_rx_audio(&mut self, x: &[f64]) {
        if self.playing.is_some() {
            return;
        }
        let v: Vec<f32> = x.iter().map(|&s| s as f32).collect();
        self.busy.feed(&v);
    }

    /// The host has finished playing over `over_id`. A stale id (superseded or stopped) is ignored.
    pub fn on_played(&mut self, over_id: u64, now_s: f64) {
        let Some(p) = self.playing.as_ref() else { return };
        if p.over_id != over_id {
            return;
        }
        let p = self.playing.take().expect("checked above");
        if let Some(a) = self.active.as_mut().filter(|a| a.gen == p.gen) {
            let acts = a.sess.on_tx_done(p.tx_id);
            self.run(acts, now_s);
        }
        self.after_step(now_s);
    }

    pub fn accept(&mut self, now_s: f64) {
        if let Some(a) = self.active.as_mut().filter(|a| a.role == Role::Receiver) {
            let acts = a.sess.accept();
            self.run(acts, now_s);
        }
        self.after_step(now_s);
    }

    pub fn decline(&mut self, now_s: f64) {
        if let Some(a) = self.active.as_mut().filter(|a| a.role == Role::Receiver) {
            let acts = a.sess.decline();
            self.run(acts, now_s);
        }
        self.after_step(now_s);
    }

    /// Operator abort: un-key now, drop any held over and end the session.
    pub fn abort(&mut self, now_s: f64) {
        self.end_locally("aborted by the operator", now_s);
    }

    /// Timers, the play deadline, held overs, the watchdog and session end. Returns the commands
    /// the host must carry out, in order.
    pub fn poll(&mut self, now_s: f64) -> Vec<DriverCommand> {
        for _ in 0..MAX_ACTIONS {
            let Some(a) = self.active.as_mut() else { break };
            let Some(i) = earliest(&a.timers) else { break };
            if a.timers[i].1 > now_s + EPS {
                break;
            }
            let (name, _) = a.timers.remove(i);
            let acts = a.sess.on_timer(&name);
            self.run(acts, now_s);
        }

        if let Some(p) = self.playing.as_ref() {
            if now_s >= p.deadline_s - EPS {
                let p = self.playing.take().expect("checked above");
                self.out.push_back(DriverCommand::StopTx);
                self.out.push_back(DriverCommand::Log("over did not finish playing; stopped".into()));
                if self.active.as_ref().is_some_and(|a| a.gen == p.gen) {
                    self.end_locally("the transmitter did not report the over as played", now_s);
                }
            }
        }

        if let Some(a) = self.active.as_ref() {
            let linger = self.cfg.arq.resolved().linger_s;
            let limit = a.sess.bound_s() + linger + WATCHDOG_EXTRA_S;
            if now_s - a.started_s >= limit {
                self.end_locally("watchdog: the session did not end in time", now_s);
            }
        }

        self.recent.retain(|r| r.2 > now_s);
        self.after_step(now_s);
        self.out.drain(..).collect()
    }

    /// The active session's role, state and peer, if any.
    pub fn state(&self) -> Option<(String, String, String)> {
        self.active
            .as_ref()
            .map(|a| (a.role.as_str().to_string(), a.sess.state_name().to_string(), a.peer.clone()))
    }

    // ---- internals

    fn next_sid(&mut self) -> u8 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        (x & 0xFF) as u8
    }

    fn start_active(&mut self, role: Role, sess: Sess, sid: u8, peer: String, now_s: f64) {
        self.gen += 1;
        self.active = Some(Active {
            role,
            sess,
            sid,
            peer,
            started_s: now_s,
            gen: self.gen,
            timers: Vec::new(),
            rx_saved: false,
        });
        let acts = self.active.as_mut().map(|a| a.sess.start()).unwrap_or_default();
        self.run(acts, now_s);
        self.after_step(now_s);
    }

    fn route_control(&mut self, msg: &ControlMessage, snr: f64, now_s: f64) {
        let Some(_) = self.active.as_ref() else {
            if let ControlMessage::Connect(c) = msg {
                if c.to_call == self.cfg.my_call && !self.is_recent(&c.from_call, c.session_id, now_s) {
                    self.incoming(c, snr, now_s);
                }
            }
            return;
        };
        let acts = self.active.as_mut().map(|a| a.sess.on_control(msg, snr)).unwrap_or_default();
        self.run(acts, now_s);
    }

    fn is_recent(&self, from: &str, sid: u8, now_s: f64) -> bool {
        self.recent.iter().any(|(f, s, exp)| f == from && *s == sid && *exp > now_s)
    }

    fn incoming(&mut self, c: &Connect, snr: f64, now_s: f64) {
        let r = match ArqReceiver::new(&self.cfg.my_call, c, snr, self.cfg.auto_accept, self.cfg.arq.clone()) {
            Ok(r) => r,
            Err(e) => {
                self.out.push_back(DriverCommand::Log(format!("ignored a CONNECT: {e}")));
                return;
            }
        };
        let peer = r.peer().to_string();
        self.out.push_back(DriverCommand::Incoming { from: peer.clone() });
        self.start_active(Role::Receiver, Sess::Receiver(r), c.session_id, peer, now_s);
    }

    /// Carry out the actions of the active session, in list order.
    fn run(&mut self, actions: Vec<Action>, now_s: f64) {
        let mut q: VecDeque<Action> = actions.into();
        let mut n = 0;
        while let Some(a) = q.pop_front() {
            n += 1;
            if n > MAX_ACTIONS {
                self.out.push_back(DriverCommand::Log("too many session actions in one step; dropped the rest".into()));
                return;
            }
            match a {
                Action::Transmit(t) => self.queue(t, now_s),
                Action::SetTimer { name, delay_s } => {
                    if let Some(act) = self.active.as_mut() {
                        let due = now_s + delay_s;
                        match act.timers.iter_mut().find(|(n, _)| *n == name) {
                            Some(t) => t.1 = due,
                            None => act.timers.push((name, due)),
                        }
                    }
                }
                Action::CancelTimer { name } => {
                    if let Some(act) = self.active.as_mut() {
                        act.timers.retain(|(n, _)| *n != name);
                    }
                }
                Action::Notify(ev) => self.out.push_back(DriverCommand::Event(ev)),
            }
        }
    }

    /// Accept an over from the active session. The engine's `queue_tx`.
    fn queue(&mut self, tx: Transmit, now_s: f64) {
        let Some(gen) = self.active.as_ref().map(|a| a.gen) else { return };
        if tx.frames.is_empty() && !tx.cw_id {
            // empty and not a CW ID: nothing to send, but the session still needs its answer
            if let Some(a) = self.active.as_mut() {
                let acts = a.sess.on_tx_done(tx.tx_id);
                self.run(acts, now_s);
            }
            return;
        }
        // a newer Transmit from the same session supersedes one still held
        if self.held.as_ref().is_some_and(|h| h.gen == gen) {
            self.held = None;
        }
        let over_id = self.next_over;
        self.next_over += 1;
        self.held = Some(Held { over_id, tx, gen, since_s: now_s });
        self.try_start(now_s);
    }

    /// Play the held over once its guards allow: the owner still pending, the channel clear (data)
    /// or the peer's CW window passed (CW only).
    fn try_start(&mut self, now_s: f64) {
        let Some(h) = self.held.as_ref() else { return };
        let Some(a) = self.active.as_ref() else {
            self.held = None;
            return;
        };
        if h.gen != a.gen || a.sess.pending_tx_id() != Some(h.tx.tx_id) {
            self.held = None; // superseded or no longer pending
            return;
        }
        let cw_only = h.tx.frames.is_empty();
        if cw_only {
            let not_before = self.last_peer_s + self.peer_cw_window();
            if now_s < not_before - EPS {
                return;
            }
        }
        let (needs_busy, since_s, gen, tx_id) = (h.tx.needs_busy_check, h.since_s, h.gen, h.tx.tx_id);
        if needs_busy && !(self.busy.ready() && !self.busy.is_busy()) {
            let cap = if cw_only { CW_CLEAR_CAP_S } else { BUSY_HOLD_CAP_S };
            if now_s - since_s < cap - EPS {
                return;
            }
            if cw_only {
                self.held = None;
                self.out.push_back(DriverCommand::Log("CW ID skipped: the channel did not clear".into()));
                if let Some(a) = self.active.as_mut().filter(|a| a.gen == gen) {
                    let acts = a.sess.on_tx_done(tx_id);
                    self.run(acts, now_s);
                }
                return;
            }
            // data over: key anyway (the held over stays in place and plays below)
            self.out.push_back(DriverCommand::Log("the channel did not clear; keying anyway".into()));
        }
        let Some(h) = self.held.take() else { return };
        self.play(h, now_s);
    }

    fn play(&mut self, h: Held, now_s: f64) {
        let pcm_8k = match self.build_audio(&h.tx) {
            Ok(x) => x,
            Err(e) => {
                self.out.push_back(DriverCommand::Log(format!("over not sent: {e}")));
                if let Some(a) = self.active.as_mut().filter(|a| a.gen == h.gen) {
                    let acts = a.sess.on_tx_done(h.tx.tx_id);
                    self.run(acts, now_s);
                }
                return;
            }
        };
        let duration_s = pcm_8k.len() as f64 / f64::from(FS as u32);
        let resampled = from_modem_rate(&pcm_8k, self.cfg.rate);
        let pcm: Vec<i16> = resampled
            .iter()
            .map(|v| (v * 32767.0).round().clamp(-32768.0, 32767.0) as i16)
            .collect();
        let kind = self.kind(&h.tx);
        self.playing = Some(Playing {
            over_id: h.over_id,
            gen: h.gen,
            tx_id: h.tx.tx_id,
            deadline_s: now_s + duration_s + PLAY_SLACK_S,
        });
        self.out.push_back(DriverCommand::Play { over_id: h.over_id, pcm, rate: self.cfg.rate, kind });
    }

    fn build_audio(&mut self, tx: &Transmit) -> Result<Vec<f64>, String> {
        let t = self.cfg.tx_level;
        let level = if t > 1e-6 { t.min(1.0) } else { 1e-6 };
        let mut parts: Vec<Vec<f64>> = Vec::new();
        if !tx.frames.is_empty() {
            let mut x: Vec<f64> = Vec::new();
            for (pid, fc, pkts) in &tx.frames {
                let p = profile_by_id(*pid).ok_or_else(|| format!("unknown profile id {pid}"))?;
                x.extend(build_frame(p, *fc, pkts, self.cfg.center_hz)?);
            }
            parts.push(scale_to_peak(&x, level));
        }
        if tx.cw_id && self.cfg.cw_id {
            match cw_id_audio(&self.cfg.my_call, self.cfg.cw_wpm, self.cfg.center_hz, level) {
                Err(e) => self.out.push_back(DriverCommand::Log(format!("CW ID skipped: {e}"))),
                Ok(cw) => {
                    if !parts.is_empty() {
                        parts.push(vec![0.0; (CW_GAP_S * FS as f64) as usize]);
                    }
                    let cw: Vec<f64> = cw.iter().map(|&v| f64::from(v)).collect();
                    parts.push(scale_to_peak(&cw, level));
                }
            }
        }
        Ok(parts.concat())
    }

    fn kind(&self, tx: &Transmit) -> &'static str {
        if tx.frames.iter().any(|f| f.1 != FrameClass::Control) {
            return "data";
        }
        match tx_messages(tx).first() {
            Some(msg) => msg.kind(),
            None => "cw",
        }
    }

    fn peer_cw_window(&self) -> f64 {
        let wpm = (f64::from(self.cfg.cw_wpm)).min(CW_PEER_WPM);
        let peer = self.active.as_ref().map(|a| a.peer.clone()).unwrap_or_default();
        let cw = cw_id_seconds(&peer, wpm).unwrap_or(CW_REPLY_FALLBACK_S);
        CW_GAP_S + cw + CW_REPLY_MARGIN_S
    }

    /// Stop a session now: stop the over on the air if it belongs to it, drop its held over, abort
    /// it and forget it. Its Transmits are dropped, so nothing more goes out for it.
    fn end_locally(&mut self, reason: &str, now_s: f64) {
        let Some(mut a) = self.active.take() else { return };
        self.out.push_back(DriverCommand::Log(format!("session ended: {reason}")));
        if self.playing.as_ref().is_some_and(|p| p.gen == a.gen) {
            self.playing = None;
            self.out.push_back(DriverCommand::StopTx);
        }
        if self.held.as_ref().is_some_and(|h| h.gen == a.gen) {
            self.held = None;
        }
        let acts: Vec<Action> = a
            .sess
            .abort()
            .into_iter()
            .filter(|x| !matches!(x, Action::Transmit(_)))
            .collect();
        for x in acts {
            if let Action::Notify(ev) = x {
                self.out.push_back(DriverCommand::Event(ev));
            }
        }
        self.recent.push((a.peer.clone(), a.sid, now_s + RECENT_S));
    }

    /// The receiver's picture as soon as the session has it; a finished session closes once its
    /// last over has played.
    fn after_step(&mut self, now_s: f64) {
        self.try_start(now_s);
        if let Some(a) = self.active.as_mut() {
            if a.role == Role::Receiver && !a.rx_saved {
                if let Sess::Receiver(r) = &a.sess {
                    if let (Some(h), Some(img)) = (r.header(), r.image()) {
                        self.out.push_back(DriverCommand::Received { header: h.clone(), webp: img.to_vec() });
                        a.rx_saved = true;
                    }
                }
            }
        }
        let Some(a) = self.active.as_ref() else { return };
        if !a.sess.is_terminal() {
            return;
        }
        let gen = a.gen;
        if self.playing.as_ref().is_some_and(|p| p.gen == gen) || self.held.as_ref().is_some_and(|h| h.gen == gen) {
            return; // its final over is still to go out
        }
        if let Some(a) = self.active.take() {
            self.recent.push((a.peer, a.sid, now_s + RECENT_S));
        }
    }
}

fn earliest(timers: &[(String, f64)]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, t) in timers.iter().enumerate() {
        match best {
            Some(b) if timers[b].1 <= t.1 => {}
            _ => best = Some(i),
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> DriverConfig {
        DriverConfig {
            my_call: "K1ABC".into(),
            auto_accept: true,
            cw_id: false,
            cw_wpm: 20,
            tx_level: 0.5,
            center_hz: 1500.0,
            rate: 8000,
            arq: ArqConfig::default(),
        }
    }

    fn first_sids(d: &mut ArqDriver) -> Vec<u8> {
        (0..4).map(|_| d.next_sid()).collect()
    }

    #[test]
    fn a_rebuilt_driver_does_not_repeat_session_ids() {
        // The app rebuilds its driver on every Listen toggle or settings change, and the callee
        // ignores a repeated (caller, session id) for RECENT_S: a call made right after a rebuild
        // must not reuse the ids of the driver before it.
        let a = first_sids(&mut ArqDriver::new(cfg()));
        let b = first_sids(&mut ArqDriver::new(cfg()));
        assert_ne!(a, b, "two drivers with the same callsign drew the same session ids");
    }

    #[test]
    fn a_fixed_seed_is_repeatable() {
        let a = first_sids(&mut ArqDriver::with_seed(cfg(), 7));
        let b = first_sids(&mut ArqDriver::with_seed(cfg(), 7));
        assert_eq!(a, b);
    }
}
