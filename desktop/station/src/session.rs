//! The session interface the station engine drives, the factory that makes sessions for
//! incoming connects, and the Transmit numbering shared by every session
//! (`TxNumbering` of `hf_dsstv/session/common.py`).
use crate::actions::{Action, FrameSpec, Transmit};

/// A sans-IO session (see `actions.rs` for the contract). `Send` so the engine can run on a
/// worker thread.
pub trait Session: Send {
    fn start(&mut self) -> Vec<Action>;
    fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action>;
    fn abort(&mut self) -> Vec<Action>;
    /// `msg` is a raw control packet until phase 2 adds `hfcore::link::control`.
    fn on_control(&mut self, msg: &[u8], snr_db: f64) -> Vec<Action>;
    fn on_timer(&mut self, name: &str) -> Vec<Action>;
    fn state(&self) -> &str;
    fn peer(&self) -> &str;
    fn is_terminal(&self) -> bool;
    /// tx_id of the Transmit whose `on_tx_done` the session waits for (`TxNumbering`). The
    /// engine drops a held over whose id is no longer pending (the session gave up on it).
    /// Returning `None` therefore drops EVERY held over before it is keyed: a session must
    /// report the id of each Transmit it returns until that Transmit's `on_tx_done`.
    fn pending_tx_id(&self) -> Option<u32>;
}

/// Makes the responder session for an incoming Connect, or `None` to ignore it.
pub trait SessionFactory: Send {
    fn on_connect(&mut self, from: &str, to: &str, pkt: &[u8]) -> Option<Box<dyn Session>>;
}

/// Phase 1 has no ARQ: every Connect is ignored.
#[derive(Clone, Copy, Debug, Default)]
pub struct IgnoreConnects;

impl SessionFactory for IgnoreConnects {
    fn on_connect(&mut self, _from: &str, _to: &str, _pkt: &[u8]) -> Option<Box<dyn Session>> {
        None
    }
}

/// Numbers a session's Transmits (strictly increasing ids >= 1) and tracks the one whose
/// `on_tx_done` the session waits for.
#[derive(Clone, Debug)]
pub struct TxNumbering {
    next_id: u32,
    pending: Option<(u32, &'static str)>,
}

impl Default for TxNumbering {
    fn default() -> Self {
        TxNumbering { next_id: 1, pending: None }
    }
}

impl TxNumbering {
    /// tx_id of the Transmit whose `on_tx_done` the session is waiting for.
    pub fn pending_tx_id(&self) -> Option<u32> {
        self.pending.map(|(id, _)| id)
    }

    /// New Transmit with the next tx_id; it supersedes any earlier one.
    pub fn tx(&mut self, frames: Vec<FrameSpec>, kind: &'static str, cw_id: bool, needs_busy_check: bool) -> Transmit {
        let tx = Transmit { frames, cw_id, needs_busy_check, tx_id: self.next_id };
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.pending = Some((tx.tx_id, kind));
        tx
    }

    /// If `tx_id` is the awaited one, clear it and return its kind, else `None`.
    pub fn take_done(&mut self, tx_id: u32) -> Option<&'static str> {
        match self.pending {
            Some((id, kind)) if id == tx_id => {
                self.pending = None;
                Some(kind)
            }
            _ => None,
        }
    }

    pub fn clear_pending(&mut self) {
        self.pending = None;
    }
}
