//! Sans-IO broadcast "session": one over carrying a whole `plan_broadcast`
//! (port of `hf_dsstv/session/broadcast.py`).
//!
//! ```text
//! READY --start()--> SENDING  Transmit(plan frames, cw_id, needs_busy_check=true)
//! SENDING --on_tx_done(tx_id)--> DONE  (StateChanged, Completed)
//! abort() before DONE --> FAILED "aborted" (nothing more is transmitted)
//! ```
//!
//! A broadcast is a final over, so the engine passes `cw_id = true`; whether CW audio is
//! actually added is the station's `cw_id` setting.
use hfcore::link::callsign::normalize;
use hfcore::modem::params::profile_by_id;
use hfcore::picture::transfer::{plan_broadcast, ImageHeader};

use crate::actions::{Action, FrameSpec, SessionEvent};
use crate::session::{Session, TxNumbering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BroadcastState {
    Ready,
    Sending,
    Done,
    Failed,
}

impl BroadcastState {
    pub fn as_str(self) -> &'static str {
        match self {
            BroadcastState::Ready => "READY",
            BroadcastState::Sending => "SENDING",
            BroadcastState::Done => "DONE",
            BroadcastState::Failed => "FAILED",
        }
    }
}

pub struct BroadcastSender {
    pub my_call: String,
    pub transfer_id: u8,
    header: ImageHeader,
    frames: Vec<FrameSpec>,
    cw_id: bool,
    state: BroadcastState,
    failure_reason: Option<String>,
    tx: TxNumbering,
}

impl BroadcastSender {
    /// One whole picture. `transfer_id` must be 0..=255 (a wider type so that an out-of-range
    /// id is reported as an error, as in Python, instead of being impossible to express).
    pub fn new(
        my_call: &str,
        transfer_id: u32,
        webp: &[u8],
        header: &ImageHeader,
        redundancy: f64,
        cw_id: bool,
    ) -> Result<Self, String> {
        let my_call = normalize(my_call)?;
        let tid = u8::try_from(transfer_id).map_err(|_| "transfer_id must be in 0..255".to_string())?;
        let hdr = ImageHeader {
            from_call: my_call.clone(),
            transfer_id: tid,
            length: u32::try_from(webp.len()).map_err(|_| "image too large".to_string())?,
            ..header.clone()
        };
        let plan = plan_broadcast(webp, &hdr, redundancy)?;
        Self::setup(my_call, hdr, plan, cw_id)
    }

    /// One over carrying every band of a striped picture, band 0 first. `headers[i]` describes
    /// `bands[i]` (its strip index/count and its own transfer id); each band is planned exactly
    /// as a whole picture would be.
    pub fn striped(
        my_call: &str,
        bands: &[Vec<u8>],
        headers: &[ImageHeader],
        redundancy: f64,
        cw_id: bool,
    ) -> Result<Self, String> {
        if bands.is_empty() || bands.len() != headers.len() {
            return Err("bands and headers must be non-empty and the same length".into());
        }
        let my_call = normalize(my_call)?;
        let mut plan = Vec::new();
        for (webp, h) in bands.iter().zip(headers) {
            let hdr = ImageHeader {
                from_call: my_call.clone(),
                length: u32::try_from(webp.len()).map_err(|_| "image too large".to_string())?,
                ..h.clone()
            };
            plan.extend(plan_broadcast(webp, &hdr, redundancy)?);
        }
        let first = ImageHeader { from_call: my_call.clone(), ..headers[0].clone() };
        Self::setup(my_call, first, plan, cw_id)
    }

    fn setup(
        my_call: String,
        header: ImageHeader,
        plan: Vec<(hfcore::link::frame_header::FrameClass, Vec<Vec<u8>>)>,
        cw_id: bool,
    ) -> Result<Self, String> {
        let profile = profile_by_id(header.profile_id)
            .ok_or_else(|| format!("unknown profile id {}", header.profile_id))?;
        let frames = plan.into_iter().map(|(fc, pkts)| (profile.id, fc, pkts)).collect();
        Ok(BroadcastSender {
            my_call,
            transfer_id: header.transfer_id,
            header,
            frames,
            cw_id,
            state: BroadcastState::Ready,
            failure_reason: None,
            tx: TxNumbering::default(),
        })
    }

    /// The broadcast's own phase (the `Session::state` text is `phase().as_str()`).
    pub fn phase(&self) -> BroadcastState {
        self.state
    }

    pub fn failure_reason(&self) -> Option<&str> {
        self.failure_reason.as_deref()
    }

    pub fn header(&self) -> ImageHeader {
        self.header.clone()
    }

    pub fn n_frames(&self) -> usize {
        self.frames.len()
    }

    pub fn pending_tx_id(&self) -> Option<u32> {
        self.tx.pending_tx_id()
    }
}

impl Session for BroadcastSender {
    fn start(&mut self) -> Vec<Action> {
        if self.state != BroadcastState::Ready {
            return Vec::new();
        }
        self.state = BroadcastState::Sending;
        vec![Action::Transmit(self.tx.tx(self.frames.clone(), "broadcast", self.cw_id, true))]
    }

    fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action> {
        if self.tx.take_done(tx_id).is_none() || self.state != BroadcastState::Sending {
            return Vec::new();
        }
        self.state = BroadcastState::Done;
        vec![
            Action::Notify(SessionEvent::StateChanged {
                state: self.state.as_str().into(),
                detail: "broadcast sent".into(),
            }),
            Action::Notify(SessionEvent::Completed { header: self.header() }),
        ]
    }

    fn abort(&mut self) -> Vec<Action> {
        if matches!(self.state, BroadcastState::Done | BroadcastState::Failed) {
            return Vec::new();
        }
        self.state = BroadcastState::Failed;
        self.failure_reason = Some("aborted".into());
        self.tx.clear_pending();
        vec![
            Action::Notify(SessionEvent::StateChanged {
                state: self.state.as_str().into(),
                detail: "aborted".into(),
            }),
            Action::Notify(SessionEvent::Failed { reason: "aborted".into() }),
        ]
    }

    // uniform session interface: a broadcast takes no input
    fn on_control(&mut self, _msg: &hfcore::link::control::ControlMessage, _snr_db: f64) -> Vec<Action> {
        Vec::new()
    }

    fn on_timer(&mut self, _name: &str) -> Vec<Action> {
        Vec::new()
    }

    fn state(&self) -> &str {
        self.state.as_str()
    }

    fn peer(&self) -> &str {
        &self.header.to_call
    }

    fn is_terminal(&self) -> bool {
        matches!(self.state, BroadcastState::Done | BroadcastState::Failed)
    }

    fn pending_tx_id(&self) -> Option<u32> {
        self.tx.pending_tx_id()
    }
}
