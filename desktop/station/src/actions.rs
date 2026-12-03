//! Sans-IO session primitives: the actions a session returns and the events it reports
//! (port of `hf_dsstv/session/actions.py`).
//!
//! A session never touches a clock, a thread, a socket or audio. The station engine feeds it
//! events (received control messages, decoded frames, `on_tx_done`, timer expiries) and
//! executes the actions it returns, in list order:
//!
//! - `Transmit`: key up and send `frames` back to back as one over, then call the session's
//!   `on_tx_done(tx_id)` with THIS Transmit's `tx_id` once its last sample has played. A session
//!   numbers its Transmits with strictly increasing ids (>= 1) and ignores `on_tx_done` for any
//!   id other than the one it is waiting on. A new Transmit from a session SUPERSEDES any
//!   Transmit of that session still queued (e.g. held by the busy check) or playing; a
//!   superseded Transmit may be reported with `on_tx_done` (ignored) or not at all. An empty
//!   `frames` list with `cw_id` is a CW-only over; empty without `cw_id` is skipped (and still
//!   answered with `on_tx_done(tx_id)`).
//! - `SetTimer`: (re)start the named one-shot timer; when it expires call `on_timer(name)`.
//! - `CancelTimer`: stop the named timer; cancelling a timer that is not running is a no-op.
//! - `Notify`: hand the event to the UI / log.
use hfcore::link::frame_header::FrameClass;
use hfcore::picture::transfer::ImageHeader;

/// (profile id, frame class, packets), as `build_frame` takes it.
pub type FrameSpec = (u8, FrameClass, Vec<Vec<u8>>);

#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    StateChanged { state: String, detail: String },
    Progress { received: usize, needed: usize },
    Completed { header: ImageHeader },
    Failed { reason: String },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transmit {
    pub frames: Vec<FrameSpec>,
    pub cw_id: bool,
    pub needs_busy_check: bool,
    /// Set by the session (>= 1, strictly increasing); echoed in `on_tx_done`.
    pub tx_id: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Transmit(Transmit),
    SetTimer { name: String, delay_s: f64 },
    CancelTimer { name: String },
    Notify(SessionEvent),
}
