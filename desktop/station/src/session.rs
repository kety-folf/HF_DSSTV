//! The session interface the station engine drives, and the factory that makes sessions for
//! incoming connects. `TxNumbering` (shared by every session) lives in `hfcore`.
pub use hfcore::session::common::TxNumbering;

use hfcore::link::control::{Connect, ControlMessage};
use hfcore::modem::frames::DecodedFrame;
use hfcore::picture::transfer::ImageHeader;

use crate::actions::Action;

/// A sans-IO session (see `actions.rs` for the contract). `Send` so the engine can run on a
/// worker thread.
pub trait Session: Send {
    fn start(&mut self) -> Vec<Action>;
    fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action>;
    fn abort(&mut self) -> Vec<Action>;
    /// A control message addressed to this session (the engine has already checked the call
    /// and session id rules that are common to every session).
    fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action>;
    /// A decoded frame carrying picture packets of this session's transfer. Sessions that
    /// receive no picture leave the default.
    fn on_data_frame(&mut self, _frame: &DecodedFrame) -> Vec<Action> {
        Vec::new()
    }
    /// The session id of the call this session belongs to (sender and receiver), if any.
    fn session_id(&self) -> Option<u8> {
        None
    }
    /// Operator accepts an incoming call (receiver sessions in ask mode).
    fn accept(&mut self) -> Vec<Action> {
        Vec::new()
    }
    /// Operator declines an incoming call.
    fn decline(&mut self) -> Vec<Action> {
        Vec::new()
    }
    /// The picture this session has received so far, once it is complete.
    fn received_picture(&self) -> Option<(&ImageHeader, &[u8])> {
        None
    }
    /// The effective transfer timeout of a connected sender, in seconds (harness reporting).
    fn transfer_timeout_s(&self) -> Option<f64> {
        None
    }
    /// The profile a connected transfer uses, by name, once known (harness reporting).
    fn profile_name(&self) -> Option<String> {
        None
    }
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

/// Makes the responder session for an incoming CONNECT addressed to us. `Ok(None)` ignores
/// it; `Err` is logged by the engine as "ignored a CONNECT".
pub trait SessionFactory: Send {
    fn on_connect(&mut self, msg: &Connect, snr_db: f64) -> Result<Option<Box<dyn Session>>, String>;
}

/// Ignores every CONNECT (the broadcast-only station, and the loopback default).
#[derive(Clone, Copy, Debug, Default)]
pub struct IgnoreConnects;

impl SessionFactory for IgnoreConnects {
    fn on_connect(&mut self, _msg: &Connect, _snr_db: f64) -> Result<Option<Box<dyn Session>>, String> {
        Ok(None)
    }
}
