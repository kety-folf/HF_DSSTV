//! Helpers shared by the ARQ sender and receiver (port of `hf_dsstv/session/common.py`).
use super::actions::{FrameSpec, Transmit};
use crate::link::control::{self, ControlMessage, DisconnectReason};
use crate::link::frame_header::FrameClass;
use crate::link::packets::pack;
use crate::modem::params::profile_by_name;

/// Failure text when the peer sends a Disconnect; `{call}` is the peer's callsign.
pub fn peer_reason(reason: DisconnectReason, call: &str) -> String {
    let text = match reason {
        DisconnectReason::Declined => "declined by {call}",
        DisconnectReason::Blocked => "{call} could not transmit",
        DisconnectReason::Abort => "aborted by {call}",
        DisconnectReason::Timeout => "{call} timed out",
        DisconnectReason::Done => "{call} ended the session",
    };
    text.replace("{call}", call)
}

/// One ROBUST CONTROL frame carrying a single control message.
pub fn control_frame(msg: &ControlMessage) -> FrameSpec {
    let robust = profile_by_name("ROBUST").expect("ROBUST profile");
    let packet = pack(&control::to_packet(msg), robust.info_bytes_per_codeword());
    (robust.id, FrameClass::Control, vec![packet])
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

    /// Kind of the Transmit whose on_tx_done is awaited (connect, urst, inal).
    pub fn pending_kind(&self) -> Option<&'static str> {
        self.pending.map(|(_, kind)| kind)
    }

    pub fn clear_pending(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_start_at_1_and_increase() {
        let mut n = TxNumbering::default();
        assert_eq!(n.tx(vec![], "a", false, false).tx_id, 1);
        assert_eq!(n.tx(vec![], "b", false, false).tx_id, 2);
        assert_eq!(n.pending_tx_id(), Some(2));
    }

    #[test]
    fn take_done_only_for_pending() {
        let mut n = TxNumbering::default();
        let t = n.tx(vec![], "over", false, true);
        assert_eq!(n.take_done(t.tx_id + 1), None);
        assert_eq!(n.take_done(t.tx_id), Some("over"));
        assert_eq!(n.pending_tx_id(), None);
        assert_eq!(n.take_done(t.tx_id), None);
    }

    #[test]
    fn wraps_past_u32_max_never_to_0() {
        let mut n = TxNumbering { next_id: u32::MAX, pending: None };
        assert_eq!(n.tx(vec![], "a", false, false).tx_id, u32::MAX);
        assert_eq!(n.tx(vec![], "b", false, false).tx_id, 1);
    }

    #[test]
    fn peer_reason_texts() {
        assert_eq!(peer_reason(DisconnectReason::Declined, "ZL1ABC"), "declined by ZL1ABC");
        assert_eq!(peer_reason(DisconnectReason::Blocked, "ZL1ABC"), "ZL1ABC could not transmit");
        assert_eq!(peer_reason(DisconnectReason::Abort, "ZL1ABC"), "aborted by ZL1ABC");
        assert_eq!(peer_reason(DisconnectReason::Timeout, "ZL1ABC"), "ZL1ABC timed out");
        assert_eq!(peer_reason(DisconnectReason::Done, "ZL1ABC"), "ZL1ABC ended the session");
    }

    /// Bytes from the Python golden (`control.json`, Over 48 frames, ROBUST slot).
    #[test]
    fn control_frame_matches_python_robust_bytes() {
        let msg = ControlMessage::Over(crate::link::control::Over {
            from_call: "ZL1ABC".into(),
            to_call: "ZL2XYZ".into(),
            session_id: 3,
            frames_in_burst: 48,
        });
        let (id, class, packets) = control_frame(&msg);
        assert_eq!(id, 0);
        assert_eq!(class, FrameClass::Control);
        assert_eq!(packets.len(), 1);
        let hex: String = packets[0].iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "0803000091608b30d00000009160e28e40000000300000000000000000000000000000000000000044f2"
        );
    }
}
