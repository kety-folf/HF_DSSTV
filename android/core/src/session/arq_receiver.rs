//! Sans-IO connected-mode (ARQ) receiver: the callee side (port of `hf_dsstv/session/arq_receiver.py`).
//!
//! The engine creates one receiver for a CONNECT addressed to this station while no other
//! session runs, then calls `start()`. States: PENDING_USER (ask mode), ACCEPTING, RECEIVING,
//! COMPLETE (picture decoded, lingering so the sender hears the final Ack), DONE and FAILED.
//!
//! Half-duplex: while one of our Transmits is queued or playing no Ack is started. An Over or
//! data frame decoded while our Accept is on air is the sender's first burst; it is remembered
//! and answered when the Accept's `on_tx_done` arrives.
//!
//! Every Transmit carries a strictly increasing tx_id; `on_tx_done` acts only on the id waited on.
use super::actions::{Action, SessionEvent, Transmit};
use super::arq_config::{ArqConfig, ArqTimings};
use super::common::{control_frame, peer_reason, TxNumbering};
use super::profile_select::{choose_profile, DEFAULT_THRESHOLDS};
use crate::link::callsign;
use crate::link::control::{self, Accept, Ack, Connect, ControlMessage, Disconnect, DisconnectReason};
use crate::link::packets::{self, PacketType};
use crate::modem::frames::DecodedFrame;
use crate::modem::params::{profile_by_id, Profile};
use crate::picture::fountain::symbol_size;
use crate::picture::transfer::{ImageHeader, TransferEvent, TransferReceiver};

pub const TIMER_PENDING: &str = "pending";
pub const TIMER_IDLE: &str = "idle";
pub const TIMER_SILENCE: &str = "silence";
pub const TIMER_LINGER: &str = "linger";
pub const TIMER_TRANSFER: &str = "transfer";
const ALL_TIMERS: [&str; 5] = [TIMER_PENDING, TIMER_IDLE, TIMER_SILENCE, TIMER_LINGER, TIMER_TRANSFER];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiverState {
    PendingUser,
    Accepting,
    Receiving,
    Complete,
    Done,
    Failed,
}

impl ReceiverState {
    pub fn name(self) -> &'static str {
        match self {
            ReceiverState::PendingUser => "PENDING_USER",
            ReceiverState::Accepting => "ACCEPTING",
            ReceiverState::Receiving => "RECEIVING",
            ReceiverState::Complete => "COMPLETE",
            ReceiverState::Done => "DONE",
            ReceiverState::Failed => "FAILED",
        }
    }

    fn live(self) -> bool {
        matches!(self, ReceiverState::Accepting | ReceiverState::Receiving)
    }

    fn terminal(self) -> bool {
        matches!(self, ReceiverState::Done | ReceiverState::Failed)
    }
}

fn round_snr(v: f64) -> i8 {
    control::clamp_snr(v)
}

pub struct ArqReceiver {
    my_call: String,
    peer: String,
    session_id: u8,
    auto_accept: bool,
    cfg: ArqConfig,
    timings: ArqTimings,
    connect_snr_db: f64,
    profile: &'static Profile,
    accept: Accept,
    state: ReceiverState,
    started: bool,
    tx: TxNumbering,
    over_during_accept: bool,
    data_during_accept: bool,
    rx: TransferReceiver,
    header: Option<ImageHeader>,
    received: usize,
    image: Option<Vec<u8>>,
    snr_sum: f64,
    snr_n: u32,
    last_ctrl_snr: Option<f64>,
    failure_reason: Option<String>,
    bound_s: f64,
    bound_scaled: bool,
}

impl ArqReceiver {
    /// The receiver answering `connect`, which must be addressed to `my_call`.
    pub fn new(
        my_call: &str,
        connect: &Connect,
        connect_snr_db: f64,
        auto_accept: bool,
        cfg: ArqConfig,
    ) -> Result<Self, String> {
        let my_call = callsign::normalize(my_call)?;
        if callsign::normalize(&connect.to_call)? != my_call {
            return Err("CONNECT is not addressed to this station".into());
        }
        cfg.validate()?;
        let peer = callsign::normalize(&connect.from_call)?;
        // family from the connect SNR, capped at the offered family
        let profile = choose_profile(connect_snr_db, &DEFAULT_THRESHOLDS, i32::from(connect.max_profile_id));
        let accept = Accept {
            from_call: my_call.clone(),
            to_call: peer.clone(),
            session_id: connect.session_id,
            profile_id: profile.id,
            snr_db: round_snr(connect_snr_db),
        };
        let timings = cfg.resolved();
        let bound_s = cfg.transfer_timeout_s + timings.linger_s;
        Ok(ArqReceiver {
            my_call,
            peer,
            session_id: connect.session_id,
            auto_accept,
            cfg,
            timings,
            connect_snr_db,
            profile,
            accept,
            state: ReceiverState::PendingUser,
            started: false,
            tx: TxNumbering::default(),
            over_during_accept: false,
            data_during_accept: false,
            rx: TransferReceiver::new(200),
            header: None,
            received: 0,
            image: None,
            snr_sum: 0.0,
            snr_n: 0,
            last_ctrl_snr: None,
            failure_reason: None,
            bound_s,
            bound_scaled: false,
        })
    }

    pub fn state(&self) -> ReceiverState {
        self.state
    }

    pub fn peer(&self) -> &str {
        &self.peer
    }

    /// Profile chosen for the Accept (from the CONNECT's SNR).
    pub fn profile(&self) -> &'static Profile {
        self.profile
    }

    /// The received picture (WebP bytes) once COMPLETE.
    pub fn image(&self) -> Option<&[u8]> {
        self.image.as_deref()
    }

    pub fn header(&self) -> Option<&ImageHeader> {
        self.header.as_ref()
    }

    /// The hard session bound: transfer timeout + linger, scaled once the header is known.
    pub fn transfer_bound_s(&self) -> f64 {
        self.bound_s
    }

    pub fn received(&self) -> usize {
        self.received
    }

    /// Fountain k for the picture, or 0 with no header yet.
    pub fn needed(&self) -> usize {
        match &self.header {
            None => 0,
            Some(h) => {
                let prof = profile_by_id(h.profile_id).unwrap_or(self.profile);
                (h.length as usize).div_ceil(symbol_size(prof))
            }
        }
    }

    pub fn failure_reason(&self) -> Option<&str> {
        self.failure_reason.as_deref()
    }

    pub fn pending_tx_id(&self) -> Option<u32> {
        self.tx.pending_tx_id()
    }

    pub fn start(&mut self) -> Vec<Action> {
        if self.started || self.state.terminal() {
            return vec![];
        }
        self.started = true;
        let mut out = vec![set_timer(TIMER_TRANSFER, self.bound_s)];
        if self.auto_accept {
            out.extend(self.go_accepting());
        } else {
            out.push(set_timer(TIMER_PENDING, self.timings.pending_s));
            out.push(notify_state(
                ReceiverState::PendingUser,
                format!("{} wants to send you a picture", self.peer),
            ));
        }
        out
    }

    /// Operator accepted a pending call.
    pub fn accept(&mut self) -> Vec<Action> {
        if !self.started || self.state != ReceiverState::PendingUser {
            return vec![];
        }
        let mut out = vec![Action::CancelTimer { name: TIMER_PENDING.into() }];
        out.extend(self.go_accepting());
        out
    }

    /// Operator declined a pending call.
    pub fn decline(&mut self) -> Vec<Action> {
        if !self.started || self.state != ReceiverState::PendingUser {
            return vec![];
        }
        self.fail("declined", Some(DisconnectReason::Declined))
    }

    pub fn abort(&mut self) -> Vec<Action> {
        if !self.started || self.state.terminal() {
            return vec![];
        }
        if self.state == ReceiverState::Complete {
            let tx = self.disconnect_tx(DisconnectReason::Abort);
            return self.done(Some(tx));
        }
        self.fail("aborted", Some(DisconnectReason::Abort))
    }

    pub fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action> {
        let Some(kind) = self.tx.take_done(tx_id) else {
            return vec![];
        };
        let over = self.over_during_accept;
        let data = self.data_during_accept;
        self.over_during_accept = false;
        self.data_during_accept = false;
        let mut out = Vec::new();
        if self.state.live() {
            out.push(set_timer(TIMER_IDLE, self.timings.idle_s));
        }
        if kind == "accept" && matches!(self.state, ReceiverState::Receiving | ReceiverState::Complete) {
            // the sender's burst arrived while our (re-sent) Accept was on air
            if over {
                out.extend(self.end_of_over());
            } else if data {
                out.push(set_timer(TIMER_SILENCE, self.timings.silence_s));
            }
        }
        out
    }

    pub fn on_timer(&mut self, name: &str) -> Vec<Action> {
        if !self.started || self.state.terminal() {
            return vec![];
        }
        let st = self.state;
        match name {
            TIMER_PENDING => {
                if st != ReceiverState::PendingUser {
                    return vec![];
                }
                let reason = format!("call from {} not answered", self.peer);
                self.fail(&reason, None)
            }
            TIMER_IDLE => {
                if !st.live() {
                    return vec![];
                }
                let reason = format!("lost contact with {}", self.peer);
                self.fail(&reason, None)
            }
            TIMER_SILENCE => {
                if !matches!(st, ReceiverState::Receiving | ReceiverState::Complete) {
                    return vec![];
                }
                self.end_of_over()
            }
            TIMER_LINGER => {
                if st != ReceiverState::Complete {
                    return vec![];
                }
                self.done(None)
            }
            TIMER_TRANSFER => {
                if st == ReceiverState::Complete {
                    return self.done(None);
                }
                self.fail("transfer timed out", None)
            }
            _ => vec![],
        }
    }

    /// Handle a decoded control message addressed to this session.
    pub fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action> {
        if !self.started || self.state.terminal() || !self.for_us(msg) {
            return vec![];
        }
        if let ControlMessage::Disconnect(d) = msg {
            return self.on_disconnect(d);
        }
        if self.state == ReceiverState::PendingUser {
            return vec![]; // duplicate CONNECTs wait for the operator
        }
        match msg {
            ControlMessage::Connect(_) => {
                let mut out = self.peer_activity();
                if self.state.live() && self.tx.pending_tx_id().is_none() {
                    let accept = self.accept.clone();
                    out.push(self.tx_action(vec![control_frame(&ControlMessage::Accept(accept))], "accept", false));
                }
                out
            }
            ControlMessage::Over(_) => {
                self.last_ctrl_snr = Some(snr_db);
                let mut out = self.peer_activity();
                if self.state == ReceiverState::Accepting {
                    self.state = ReceiverState::Receiving;
                    out.push(notify_state(ReceiverState::Receiving, format!("receiving from {}", self.peer)));
                }
                out.extend(self.end_of_over());
                out
            }
            _ => self.peer_activity(), // Accept / Ack from the peer: not part of this role
        }
    }

    /// A decoded frame from the channel (picture packets are fed to the transfer decoder).
    pub fn on_data_frame(&mut self, frame: &DecodedFrame) -> Vec<Action> {
        if !self.started || !(self.state.live() || self.state == ReceiverState::Complete) {
            return vec![];
        }
        let mut relevant = false;
        let mut ours: Vec<Option<Vec<u8>>> = Vec::with_capacity(frame.payloads.len());
        for raw in &frame.payloads {
            let keep = raw.as_ref().and_then(|bytes| packets::unpack(bytes)).is_some_and(|pkt| {
                matches!(pkt.ptype, PacketType::Data | PacketType::ImageHeader | PacketType::CompactHeader)
                    && pkt.transfer_id == self.session_id
            });
            if keep {
                relevant = true;
                ours.push(raw.clone());
            } else {
                ours.push(None);
            }
        }
        if !relevant {
            return vec![]; // control-only frame or another transfer
        }

        let mut out = self.peer_activity();
        if frame.snr_db.is_finite() {
            self.snr_sum += frame.snr_db;
            self.snr_n += 1;
        }
        if self.state == ReceiverState::Accepting {
            self.state = ReceiverState::Receiving;
            out.push(notify_state(ReceiverState::Receiving, format!("receiving from {}", self.peer)));
        }
        match self.tx.pending_tx_id() {
            None => out.push(set_timer(TIMER_SILENCE, self.timings.silence_s)),
            Some(_) if self.tx.pending_kind() == Some("accept") => self.data_during_accept = true,
            Some(_) => {}
        }
        if self.state == ReceiverState::Complete {
            return out;
        }

        let filtered = DecodedFrame { payloads: ours, ..frame.clone() };
        let mut progressed = false;
        for ev in self.rx.add_frame(&filtered) {
            match ev {
                TransferEvent::HeaderReceived(h) => {
                    if h.from_call == self.peer && h.to_call == self.my_call {
                        out.extend(self.scale_bound(&h));
                        self.header = Some(h);
                    } else {
                        // a header from someone else that reuses this id: not ours
                        self.rx.forget(&h.from_call, h.transfer_id);
                    }
                }
                TransferEvent::Progress { received, .. } => {
                    if self.header.is_some() {
                        self.received = received.min(0xFFFF);
                        progressed = true;
                    }
                }
                TransferEvent::ImageComplete { header, webp, .. } => {
                    if header.from_call == self.peer && header.to_call == self.my_call {
                        out.extend(self.complete(header, webp));
                        return out;
                    }
                }
                TransferEvent::TransferConflict { .. } => {}
            }
        }
        if progressed {
            out.push(Action::Notify(SessionEvent::Progress { received: self.received, needed: self.needed() }));
        }
        out
    }

    fn go_accepting(&mut self) -> Vec<Action> {
        self.state = ReceiverState::Accepting;
        let detail = format!("accepting {}, {}", self.peer, self.profile.name);
        let accept = self.accept.clone();
        let tx = self.tx_action(vec![control_frame(&ControlMessage::Accept(accept))], "accept", false);
        vec![
            notify_state(ReceiverState::Accepting, detail),
            tx,
            set_timer(TIMER_IDLE, self.timings.idle_s),
        ]
    }

    fn for_us(&self, msg: &ControlMessage) -> bool {
        msg.session_id() == self.session_id && msg.from_call() == self.peer && msg.to_call() == self.my_call
    }

    /// Restart the lost-contact (idle) or linger timer on anything from the peer.
    fn peer_activity(&self) -> Vec<Action> {
        if self.state.live() {
            return vec![set_timer(TIMER_IDLE, self.timings.idle_s)];
        }
        if self.state == ReceiverState::Complete {
            return vec![set_timer(TIMER_LINGER, self.timings.linger_s)];
        }
        vec![]
    }

    fn on_disconnect(&mut self, msg: &Disconnect) -> Vec<Action> {
        if self.state == ReceiverState::Complete {
            if msg.reason == DisconnectReason::Done {
                // both stations ID at the end: a CW-only final over (Ruling R14)
                let tx = self.tx.tx(vec![], "final", true, false);
                return self.done(Some(tx));
            }
            return self.done(None);
        }
        let reason = peer_reason(msg.reason, &self.peer);
        self.fail(&reason, None)
    }

    /// Scale the hard bound once, from the first header: counted from now, so it only moves later.
    fn scale_bound(&mut self, h: &ImageHeader) -> Vec<Action> {
        if self.bound_scaled {
            return vec![];
        }
        self.bound_scaled = true;
        let bound = self.cfg.transfer_timeout_for(h.length as usize, h) + self.timings.linger_s;
        if bound <= self.bound_s {
            return vec![];
        }
        self.bound_s = bound;
        vec![set_timer(TIMER_TRANSFER, bound)]
    }

    fn complete(&mut self, header: ImageHeader, webp: Vec<u8>) -> Vec<Action> {
        self.image = Some(webp);
        self.header = Some(header);
        self.received = self.needed();
        self.state = ReceiverState::Complete;
        let mut out = vec![
            Action::CancelTimer { name: TIMER_IDLE.into() },
            set_timer(TIMER_LINGER, self.timings.linger_s),
            Action::Notify(SessionEvent::Progress { received: self.received, needed: self.needed() }),
            notify_state(ReceiverState::Complete, format!("picture received from {}", self.peer)),
        ];
        if self.tx.pending_kind() == Some("ack") {
            // our plain Ack is still on air: replace it with the good news now
            out.push(Action::CancelTimer { name: TIMER_SILENCE.into() });
            out.push(self.ack_action());
        }
        out
    }

    /// The peer's over ended (Over or silence): answer it with one Ack.
    fn end_of_over(&mut self) -> Vec<Action> {
        if self.tx.pending_tx_id().is_some() {
            if self.tx.pending_kind() == Some("accept") {
                self.over_during_accept = true; // answer it when the Accept ends
            }
            return vec![]; // already answering this over (or a stale decode)
        }
        vec![Action::CancelTimer { name: TIMER_SILENCE.into() }, self.ack_action()]
    }

    fn ack_action(&mut self) -> Action {
        let snr = if self.snr_n > 0 {
            self.snr_sum / f64::from(self.snr_n)
        } else {
            self.last_ctrl_snr.unwrap_or(self.connect_snr_db)
        };
        self.snr_sum = 0.0;
        self.snr_n = 0;
        self.last_ctrl_snr = None;
        let (received, needed, decoded, kind) = if self.state == ReceiverState::Complete {
            let k = self.needed().min(0xFFFF) as u16;
            (k, k, true, "ack_decoded")
        } else if self.header.is_none() {
            (0, 0, false, "ack") // no header yet: ask for it again (Ruling R20)
        } else {
            let r = self.received.min(0xFFFF) as u16;
            let n = self.needed().min(0xFFFF) as u16;
            (r, n, false, "ack")
        };
        let msg = ControlMessage::Ack(Ack {
            from_call: self.my_call.clone(),
            to_call: self.peer.clone(),
            session_id: self.session_id,
            received,
            needed,
            decoded,
            snr_db: round_snr(snr),
        });
        self.tx_action(vec![control_frame(&msg)], kind, false)
    }

    fn disconnect_tx(&mut self, reason: DisconnectReason) -> Transmit {
        let msg = ControlMessage::Disconnect(Disconnect {
            from_call: self.my_call.clone(),
            to_call: self.peer.clone(),
            session_id: self.session_id,
            reason,
        });
        self.tx.tx(vec![control_frame(&msg)], "final", true, false)
    }

    fn tx_action(&mut self, frames: Vec<super::actions::FrameSpec>, kind: &'static str, cw_id: bool) -> Action {
        Action::Transmit(self.tx.tx(frames, kind, cw_id, false))
    }

    fn done(&mut self, tx: Option<Transmit>) -> Vec<Action> {
        self.state = ReceiverState::Done;
        let mut out: Vec<Action> = ALL_TIMERS
            .iter()
            .map(|t| Action::CancelTimer { name: (*t).into() })
            .collect();
        match tx {
            Some(t) => out.push(Action::Transmit(t)),
            None => self.tx.clear_pending(),
        }
        out.push(notify_state(ReceiverState::Done, format!("picture received from {}", self.peer)));
        if let Some(h) = self.header.clone() {
            out.push(Action::Notify(SessionEvent::Completed { header: h }));
        }
        out
    }

    fn fail(&mut self, reason: &str, disconnect: Option<DisconnectReason>) -> Vec<Action> {
        self.state = ReceiverState::Failed;
        self.failure_reason = Some(reason.to_string());
        let mut out: Vec<Action> = ALL_TIMERS
            .iter()
            .map(|t| Action::CancelTimer { name: (*t).into() })
            .collect();
        match disconnect {
            Some(d) => {
                let tx = self.disconnect_tx(d);
                out.push(Action::Transmit(tx));
            }
            None => self.tx.clear_pending(),
        }
        out.push(notify_state(ReceiverState::Failed, reason.to_string()));
        out.push(Action::Notify(SessionEvent::Failed { reason: reason.to_string() }));
        out
    }
}

fn set_timer(name: &str, delay_s: f64) -> Action {
    Action::SetTimer { name: name.into(), delay_s }
}

fn notify_state(state: ReceiverState, detail: String) -> Action {
    Action::Notify(SessionEvent::StateChanged { state: state.name().into(), detail })
}
