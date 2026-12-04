//! The session interface the station engine drives, and the factory that makes sessions for
//! incoming connects. `TxNumbering` (shared by every session) lives in `hfcore`.
pub use hfcore::session::common::TxNumbering;

use crate::actions::Action;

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
