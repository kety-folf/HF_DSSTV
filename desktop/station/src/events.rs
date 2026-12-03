//! What the station engine reports to the UI / CLI (the event dataclasses of
//! `hf_dsstv/station/engine.py`). Drained with `Station::take_events()`.
use std::path::PathBuf;

use hfcore::picture::transfer::ImageHeader;

#[derive(Clone, Debug, PartialEq)]
pub enum StationEvent {
    Log(String),
    /// A guard (segment, mode, busy) or the rig stopped an over.
    Blocked { reason: String },
    /// `kind`: broadcast | connect | accept | ack | disconnect | over | data | cw.
    TxStarted { kind: String },
    /// The over is off the air and the transmitter is un-keyed (or the un-key is retried).
    TxFinished { kind: String },
    /// Broadcast receive progress of transfer `tid` (one band of a striped picture).
    RxProgress { from: String, tid: u8, received: usize, needed: usize },
    /// Every decoded frame, for the monitor view (SNR meter, constellation).
    /// `cells`: the equalised data cells as `[re, im]`; `codewords_ok` of the frame's
    /// `codewords` passed their check.
    FrameSeen { profile: String, snr_db: f64, offset_hz: f64, cells: Vec<[f32; 2]>, codewords_ok: usize, codewords: usize },
    /// A received picture (or one band of a striped picture). `path`: the PNG, or the raw
    /// `.webp` when the bytes would not decode (`decoded == false`); `None` if not saved.
    /// For a band, `header.transfer_id` is the picture's base id.
    RxImage { from: String, header: ImageHeader, webp: Vec<u8>, path: Option<PathBuf>, decoded: bool },
    IncomingConnect { from: String },
    /// `role`: sender | receiver | broadcast (or "?").
    SessionUpdate { role: String, state: String, detail: String },
    RigProblem { message: String },
    /// The peer's report during a connected send.
    TxProgress { to: String, received: usize, needed: usize },
    /// A busy-held over has waited longer than `StationConfig::busy_warn_s`; if the band
    /// noise has risen, `Station::reseed_busy()` relearns the floor.
    BusyWarning { busy_for_s: f64 },
    /// How far the current over's audio has played (sent while it is on the air).
    TxAudioProgress { done_s: f64, total_s: f64 },
    /// A picture from our own callsign arrived; it is held (not saved) until clock time
    /// `until_s` and `Station::discard_own_picture()` drops it before then. Nothing is
    /// written during the hold, so there is no path yet.
    OwnPictureHeld { from: String, until_s: f64 },
}
