//! Sans-IO connected-mode (ARQ) sender: the caller side (port of `hf_dsstv/session/arq_sender.py`).
//!
//! States: CONNECTING (CONNECT repeated until an Accept), SENDING (a burst is queued or playing),
//! WAIT_ACK (waiting for the receiver's report), DONE and FAILED. Timers: "transfer" (whole
//! transfer, scaled to the accepted profile), "connect" (between CONNECTs), "ack" (report wait).
//!
//! Every Transmit carries a strictly increasing tx_id; `on_tx_done` acts only on the id the
//! sender waits for. Every Disconnect the sender transmits is a final over with a CW ID
//! (Ruling R14). CONNECTs are busy-checked; bursts are not.
use super::actions::{Action, FrameSpec, SessionEvent, Transmit};
use super::arq_config::{ArqConfig, ArqTimings};
use super::common::{control_frame, peer_reason, TxNumbering};
use super::profile_select::{allowed_profiles, offer_max_profile_id, Family};
use super::rate::{family_of, RateSelector};
use crate::link::callsign;
use crate::link::control::{self, Accept, Ack, Connect, ControlMessage, Disconnect, DisconnectReason, Over};
use crate::link::frame_header::FrameClass;
use crate::link::packets;
use crate::modem::params::{profile_by_id, profile_by_name, Profile};
use crate::picture::fountain::{symbol_size, FountainEncoder};
use crate::picture::transfer::{
    compact_header_packet, data_packet, full_header_packet, ImageHeader, MAX_IMAGE_BYTES,
};

pub const TIMER_TRANSFER: &str = "transfer";
pub const TIMER_CONNECT: &str = "connect";
pub const TIMER_ACK: &str = "ack";
const ALL_TIMERS: [&str; 3] = [TIMER_TRANSFER, TIMER_CONNECT, TIMER_ACK];
/// Poll bursts after a silent report wait.
pub const POLL_FRAMES: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SenderState {
    Connecting,
    Sending,
    WaitAck,
    Done,
    Failed,
}

impl SenderState {
    pub fn name(self) -> &'static str {
        match self {
            SenderState::Connecting => "CONNECTING",
            SenderState::Sending => "SENDING",
            SenderState::WaitAck => "WAIT_ACK",
            SenderState::Done => "DONE",
            SenderState::Failed => "FAILED",
        }
    }
}

pub struct ArqSender {
    my_call: String,
    their_call: String,
    session_id: u8,
    image: Vec<u8>,
    header: ImageHeader,
    cfg: ArqConfig,
    timings: ArqTimings,
    max_profile_id: u8,
    allowed: Vec<u8>,
    state: SenderState,
    started: bool,
    attempt: u32,
    tx: TxNumbering,
    held_accept: Option<Accept>,
    profile: Option<&'static Profile>,
    rate: Option<RateSelector>,
    enc: Option<FountainEncoder>,
    order: usize,
    missed: u32,
    failure_reason: Option<String>,
    last_snr_db: Option<f64>,
    timeout_s: f64,
    timeout_profile: Option<u8>,
}

impl ArqSender {
    /// `header` supplies the picture's dimensions and size fields; from/to call, transfer id
    /// and length are set from the arguments (the profile is set on Accept).
    pub fn new(
        my_call: &str,
        their_call: &str,
        session_id: u8,
        image: &[u8],
        header: ImageHeader,
        cfg: ArqConfig,
        family: Family,
    ) -> Result<Self, String> {
        let my_call = callsign::normalize(my_call)?;
        let their_call = callsign::normalize(their_call)?;
        if image.is_empty() || image.len() > MAX_IMAGE_BYTES {
            return Err(format!("image must be 1..{MAX_IMAGE_BYTES} bytes"));
        }
        cfg.validate()?;
        let max_profile_id = offer_max_profile_id(family);
        let allowed = allowed_profiles(i32::from(max_profile_id))
            .into_iter()
            .flat_map(|(_, rungs)| rungs.into_iter().map(|p| p.id))
            .collect();
        let header = ImageHeader {
            from_call: my_call.clone(),
            to_call: their_call.clone(),
            transfer_id: session_id,
            length: image.len() as u32,
            ..header
        };
        let timings = cfg.resolved();
        let timeout_s = cfg.transfer_timeout_s;
        Ok(ArqSender {
            my_call,
            their_call,
            session_id,
            image: image.to_vec(),
            header,
            cfg,
            timings,
            max_profile_id,
            allowed,
            state: SenderState::Connecting,
            started: false,
            attempt: 0,
            tx: TxNumbering::default(),
            held_accept: None,
            profile: None,
            rate: None,
            enc: None,
            order: 0,
            missed: 0,
            failure_reason: None,
            last_snr_db: None,
            timeout_s,
            timeout_profile: None,
        })
    }

    pub fn state(&self) -> SenderState {
        self.state
    }

    pub fn profile(&self) -> Option<&'static Profile> {
        self.profile
    }

    pub fn header(&self) -> &ImageHeader {
        &self.header
    }

    /// Effective transfer timeout (scaled to the airtime once the profile is known).
    pub fn transfer_timeout_s(&self) -> f64 {
        self.timeout_s
    }

    pub fn attempt(&self) -> u32 {
        self.attempt
    }

    pub fn missed_acks(&self) -> u32 {
        self.missed
    }

    pub fn packets_sent(&self) -> usize {
        self.order
    }

    pub fn failure_reason(&self) -> Option<&str> {
        self.failure_reason.as_deref()
    }

    pub fn last_snr_db(&self) -> Option<f64> {
        self.last_snr_db
    }

    pub fn pending_tx_id(&self) -> Option<u32> {
        self.tx.pending_tx_id()
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.state, SenderState::Done | SenderState::Failed)
    }

    pub fn timings(&self) -> ArqTimings {
        self.timings
    }

    pub fn start(&mut self) -> Vec<Action> {
        if self.started || self.is_terminal() {
            return vec![];
        }
        self.started = true;
        let mut out = vec![set_timer(TIMER_TRANSFER, self.cfg.transfer_timeout_s)];
        out.extend(self.send_connect());
        out
    }

    pub fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action> {
        let Some(kind) = self.tx.take_done(tx_id) else {
            return vec![];
        };
        if kind == "connect" && self.state == SenderState::Connecting {
            if let Some(accept) = self.held_accept.clone() {
                return self.start_transfer(&accept);
            }
            return vec![set_timer(TIMER_CONNECT, self.timings.connect_wait_s)];
        }
        if kind == "burst" && self.state == SenderState::Sending {
            self.state = SenderState::WaitAck;
            return vec![
                set_timer(TIMER_ACK, self.timings.ack_wait_s),
                notify_state(SenderState::WaitAck, format!("waiting for {} to report", self.their_call)),
            ];
        }
        vec![]
    }

    pub fn on_timer(&mut self, name: &str) -> Vec<Action> {
        if !self.started || self.is_terminal() {
            return vec![];
        }
        match name {
            TIMER_TRANSFER => {
                let disconnect = self.peer_accepted().then_some(DisconnectReason::Timeout);
                self.fail("transfer timed out", disconnect)
            }
            TIMER_CONNECT => {
                if self.state != SenderState::Connecting
                    || self.tx.pending_kind().is_some()
                    || self.held_accept.is_some()
                {
                    return vec![];
                }
                if self.attempt >= self.cfg.connect_attempts {
                    let reason = format!("no answer from {}", self.their_call);
                    return self.fail(&reason, None);
                }
                self.send_connect()
            }
            TIMER_ACK => {
                if self.state != SenderState::WaitAck {
                    return vec![];
                }
                self.missed += 1;
                if self.missed >= self.cfg.max_missed_acks {
                    let reason = format!("lost contact with {}", self.their_call);
                    return self.fail(&reason, Some(DisconnectReason::Timeout));
                }
                let mut out = vec![notify_state(
                    SenderState::Sending,
                    format!(
                        "no report from {} ({}/{}), polling",
                        self.their_call, self.missed, self.cfg.max_missed_acks
                    ),
                )];
                out.extend(self.burst(POLL_FRAMES, false));
                out
            }
            _ => vec![],
        }
    }

    /// Handle a decoded control message. Messages not for this session are ignored.
    pub fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action> {
        if !self.started || self.is_terminal() || !self.for_us(msg) {
            return vec![];
        }
        self.last_snr_db = Some(snr_db);
        match msg {
            ControlMessage::Disconnect(d) => {
                let reason = peer_reason(d.reason, &self.their_call);
                self.fail(&reason, None)
            }
            ControlMessage::Accept(a) => self.on_accept(a),
            ControlMessage::Ack(a) => self.on_ack(a),
            ControlMessage::Connect(_) | ControlMessage::Over(_) => vec![],
        }
    }

    pub fn abort(&mut self) -> Vec<Action> {
        if self.is_terminal() {
            return vec![];
        }
        if !self.peer_accepted() {
            return self.fail("aborted", None);
        }
        self.fail("aborted", Some(DisconnectReason::Abort))
    }

    fn peer_accepted(&self) -> bool {
        self.state != SenderState::Connecting || self.held_accept.is_some()
    }

    fn for_us(&self, msg: &ControlMessage) -> bool {
        match msg {
            ControlMessage::Accept(_) | ControlMessage::Ack(_) | ControlMessage::Disconnect(_) => {
                msg.session_id() == self.session_id
                    && msg.from_call() == self.their_call
                    && msg.to_call() == self.my_call
            }
            _ => false,
        }
    }

    fn on_accept(&mut self, msg: &Accept) -> Vec<Action> {
        if self.state != SenderState::Connecting || self.held_accept.is_some() {
            return vec![]; // duplicate Accept (answer to a repeated CONNECT)
        }
        let Some(prof) = profile_by_id(msg.profile_id) else {
            return vec![];
        };
        if !self.allowed.contains(&prof.id) {
            return vec![];
        }
        if self.tx.pending_kind() == Some("connect") {
            // A CONNECT is still queued or playing: hold the Accept; the first burst goes out
            // from that CONNECT's on_tx_done.
            self.held_accept = Some(msg.clone());
            self.profile = Some(prof);
            let mut out = vec![
                Action::CancelTimer { name: TIMER_CONNECT.into() },
                notify_state(
                    SenderState::Connecting,
                    format!("accepted by {}, finishing the current call", self.their_call),
                ),
            ];
            out.extend(self.scale_timeout(prof));
            return out;
        }
        self.start_transfer(msg)
    }

    /// Restart the transfer timer with the airtime-scaled timeout when that is longer than the
    /// current one, counted from now (a deadline only ever moves later).
    fn scale_timeout(&mut self, prof: &'static Profile) -> Vec<Action> {
        if self.timeout_profile == Some(prof.id) {
            return vec![];
        }
        self.timeout_profile = Some(prof.id);
        let mut hdr = self.header.clone();
        hdr.profile_id = prof.id;
        let eff = self.cfg.transfer_timeout_for(self.image.len(), &hdr);
        if eff <= self.timeout_s {
            return vec![];
        }
        self.timeout_s = eff;
        vec![set_timer(TIMER_TRANSFER, eff)]
    }

    fn start_transfer(&mut self, msg: &Accept) -> Vec<Action> {
        let Some(prof) = profile_by_id(msg.profile_id) else {
            return vec![];
        };
        self.held_accept = None;
        self.profile = Some(prof);
        self.header.profile_id = prof.id;
        // The accepted profile's family, restricted to the rungs the offer allows: the rate
        // cannot leave the family mid-picture.
        let rungs: Vec<&'static str> = family_of(prof.name)
            .unwrap_or(&[])
            .iter()
            .copied()
            .filter(|n| profile_by_name(n).is_some_and(|p| self.allowed.contains(&p.id)))
            .collect();
        self.rate = RateSelector::new(prof.name, &rungs).ok();
        self.enc = FountainEncoder::new(&self.image, symbol_size(prof)).ok();
        let detail = format!(
            "connected to {}, {} (they hear us at {} dB)",
            self.their_call, prof.name, msg.snr_db
        );
        let mut out = vec![
            Action::CancelTimer { name: TIMER_CONNECT.into() },
            notify_state(SenderState::Sending, detail),
        ];
        out.extend(self.scale_timeout(prof));
        out.extend(self.burst(self.cfg.burst_frames as usize, true));
        out
    }

    /// Apply the rate selector's choice within the current symbol-size family. A change across
    /// symbol sizes would need a new fountain encoder mid-picture, so it is skipped.
    fn maybe_switch(&mut self, want: &'static Profile) {
        let Some(current) = self.profile else {
            return;
        };
        if want.id == current.id || symbol_size(want) != symbol_size(current) {
            return;
        }
        self.profile = Some(want);
        self.header.profile_id = want.id;
    }

    fn on_ack(&mut self, msg: &Ack) -> Vec<Action> {
        if self.state != SenderState::WaitAck {
            return vec![];
        }
        self.missed = 0;
        let mut out = vec![Action::CancelTimer { name: TIMER_ACK.into() }];
        if let Some(rate) = self.rate.as_mut() {
            let want = rate.on_feedback(f64::from(msg.snr_db));
            self.maybe_switch(want);
        }
        if msg.decoded {
            out.extend(self.done());
            return out;
        }
        let received = msg.received as usize;
        let needed = msg.needed as usize;
        if needed == 0 {
            // The receiver has no header yet: repeat it (Ruling R20).
            out.extend(self.burst(self.cfg.burst_frames as usize, true));
            return out;
        }
        out.push(Action::Notify(SessionEvent::Progress { received, needed }));
        let cw = self.profile.map_or(1, |p| p.codewords_per_frame) as f64;
        let deficit = (needed as f64 - received as f64 + f64::from(self.cfg.margin_packets)) / cw;
        // deficit-sized burst (Ruling R7), at least one frame and at most max_burst_frames
        let n = deficit.ceil().clamp(1.0, f64::from(self.cfg.max_burst_frames)) as usize;
        out.extend(self.burst(n, false));
        out
    }

    fn send_connect(&mut self) -> Vec<Action> {
        self.attempt += 1;
        let msg = ControlMessage::Connect(Connect {
            from_call: self.my_call.clone(),
            to_call: self.their_call.clone(),
            session_id: self.session_id,
            attempt: self.attempt.min(255) as u8,
            max_profile_id: self.max_profile_id,
        });
        let detail = format!(
            "calling {} (attempt {}/{})",
            self.their_call, self.attempt, self.cfg.connect_attempts
        );
        let tx = self.tx.tx(vec![control_frame(&msg)], "connect", false, true);
        vec![notify_state(SenderState::Connecting, detail), Action::Transmit(tx)]
    }

    /// One burst of `n_frames` data frames (plus the Over), optionally preceded by the header
    /// frames. Fresh fountain packets only; the burst is shortened when the pool runs low.
    fn burst(&mut self, n_frames: usize, with_header: bool) -> Vec<Action> {
        let Some(prof) = self.profile else {
            return vec![];
        };
        let pool = self.enc.as_ref().map_or(0, FountainEncoder::pool_size);
        let avail = pool.saturating_sub(self.order);
        if avail == 0 {
            return self.fail("ran out of fresh packets", Some(DisconnectReason::Timeout));
        }
        let cw = prof.codewords_per_frame;
        let size = prof.info_bytes_per_codeword();
        let tid = self.session_id;
        let compact = compact_header_packet(&self.header, size).expect("compact header");

        let mut frames: Vec<FrameSpec> = Vec::new();
        if with_header {
            let full = full_header_packet(&self.header, size).expect("full header");
            let mut slots = vec![full];
            slots.extend(std::iter::repeat_n(compact.clone(), cw - 1));
            frames.push((prof.id, FrameClass::Header, slots));
        }

        let (n_data, n_body) = if cw == 1 {
            let n = n_frames.min(avail);
            (n, n + 1) // + the ROBUST CONTROL Over frame
        } else {
            let n = (n_frames * cw - 1).min(avail);
            (n, (n + 1).div_ceil(cw))
        };
        let over = Over {
            from_call: self.my_call.clone(),
            to_call: self.their_call.clone(),
            session_id: tid,
            frames_in_burst: (frames.len() + n_body).min(255) as u8,
        };

        let mut data = Vec::with_capacity(n_data);
        for i in 0..n_data {
            let order = self.order + i;
            let payload = self
                .enc
                .as_mut()
                .expect("encoder")
                .packet(order)
                .expect("fountain packet");
            let order16 = u16::try_from(order).expect("packet index fits the header");
            data.push(data_packet(tid, order16, payload, size).expect("data packet"));
        }
        self.order += n_data;

        if cw == 1 {
            for d in data {
                frames.push((prof.id, FrameClass::Data, vec![d]));
            }
            frames.push(control_frame(&ControlMessage::Over(over)));
        } else {
            let mut slots = data;
            slots.push(packets::pack(&control::to_packet(&ControlMessage::Over(over)), size));
            while slots.len() % cw != 0 {
                slots.push(compact.clone());
            }
            for chunk in slots.chunks(cw) {
                frames.push((prof.id, FrameClass::Data, chunk.to_vec()));
            }
        }

        self.state = SenderState::Sending;
        let tx: Transmit = self.tx.tx(frames, "burst", false, false);
        vec![Action::Transmit(tx)]
    }

    fn done(&mut self) -> Vec<Action> {
        self.state = SenderState::Done;
        let msg = ControlMessage::Disconnect(Disconnect {
            from_call: self.my_call.clone(),
            to_call: self.their_call.clone(),
            session_id: self.session_id,
            reason: DisconnectReason::Done,
        });
        let mut out: Vec<Action> = ALL_TIMERS
            .iter()
            .map(|t| Action::CancelTimer { name: (*t).into() })
            .collect();
        let tx = self.tx.tx(vec![control_frame(&msg)], "final", true, false);
        out.push(Action::Transmit(tx));
        out.push(notify_state(
            SenderState::Done,
            format!("picture delivered to {}", self.their_call),
        ));
        out.push(Action::Notify(SessionEvent::Completed { header: self.header.clone() }));
        out
    }

    fn fail(&mut self, reason: &str, disconnect: Option<DisconnectReason>) -> Vec<Action> {
        self.state = SenderState::Failed;
        self.failure_reason = Some(reason.to_string());
        let mut out: Vec<Action> = ALL_TIMERS
            .iter()
            .map(|t| Action::CancelTimer { name: (*t).into() })
            .collect();
        self.held_accept = None;
        match disconnect {
            Some(d) => {
                let msg = ControlMessage::Disconnect(Disconnect {
                    from_call: self.my_call.clone(),
                    to_call: self.their_call.clone(),
                    session_id: self.session_id,
                    reason: d,
                });
                out.push(Action::Transmit(self.tx.tx(vec![control_frame(&msg)], "final", true, false)));
            }
            None => self.tx.clear_pending(),
        }
        out.push(notify_state(SenderState::Failed, reason.to_string()));
        out.push(Action::Notify(SessionEvent::Failed { reason: reason.to_string() }));
        out
    }
}

fn set_timer(name: &str, delay_s: f64) -> Action {
    Action::SetTimer { name: name.into(), delay_s }
}

fn notify_state(state: SenderState, detail: String) -> Action {
    Action::Notify(SessionEvent::StateChanged { state: state.name().into(), detail })
}
