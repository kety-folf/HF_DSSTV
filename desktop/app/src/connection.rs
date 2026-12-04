//! Connected-call view logic for the desktop UI: the top-bar connection chip (S4), the
//! incoming-call box, and the callsign check for a connected call. Pure functions of the
//! worker's [`SessionView`], so they test without egui.
use hfcore::link::callsign::normalize;

use crate::worker::SessionView;

/// How long a finished session's chip stays up, seconds.
pub const CHIP_LINGER_S: f64 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipKind {
    /// a session is running
    Active,
    /// the session delivered
    Done,
    /// the session failed
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Chip {
    pub text: String,
    pub kind: ChipKind,
}

fn is_terminal(state: &str) -> bool {
    state == "DONE" || state == "FAILED"
}

fn with_detail(base: String, detail: &str) -> String {
    if detail.is_empty() {
        base
    } else {
        format!("{base} ({detail})")
    }
}

/// The top-bar chip for the session: shown while the session runs, and for [`CHIP_LINGER_S`]
/// after it ends (`since_end_s`). `None` when there is no session to show.
pub fn connection_chip(view: Option<&SessionView>, since_end_s: Option<f64>) -> Option<Chip> {
    let v = view?;
    let peer = if v.peer.is_empty() { "the other station".to_string() } else { v.peer.clone() };
    if is_terminal(&v.state) {
        if !since_end_s.is_some_and(|t| t <= CHIP_LINGER_S) {
            return None;
        }
        return Some(if v.state == "DONE" {
            Chip { text: "Delivered".into(), kind: ChipKind::Done }
        } else {
            Chip { text: format!("Failed: lost contact with {peer}"), kind: ChipKind::Failed }
        });
    }
    let text = match (v.role.as_str(), v.state.as_str()) {
        ("sender", "CONNECTING") => with_detail(format!("Calling {peer}"), &v.detail),
        ("sender", _) => with_detail(format!("Sending to {peer}"), &v.detail),
        ("receiver", "PENDING_USER") => format!("Waiting for {peer}"),
        ("receiver", _) => with_detail(format!("Receiving from {peer}"), &v.detail),
        _ => return None,
    };
    Some(Chip { text, kind: ChipKind::Active })
}

/// The incoming-call box: shown only while the receiver session waits for the operator. Any
/// state change replaces the view, so the box goes away with it.
pub fn incoming_call_box(view: Option<&SessionView>) -> Option<String> {
    let v = view?;
    (v.role == "receiver" && v.state == "PENDING_USER").then(|| format!("{} wants to send you a picture", v.peer))
}

/// Why `typed` cannot be the callee of a connected call from `own`, or `None` when it can.
pub fn connected_call_problem(own: &str, typed: &str) -> Option<String> {
    let peer = match normalize(typed) {
        Ok(p) => p,
        Err(_) => return Some(format!("not a valid callsign: {}", typed.trim())),
    };
    if normalize(own).ok().as_deref() == Some(peer.as_str()) {
        return Some("cannot connect to your own callsign".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(role: &str, state: &str, peer: &str) -> SessionView {
        SessionView { role: role.into(), state: state.into(), peer: peer.into(), detail: String::new() }
    }

    #[test]
    fn connection_chip_shown_for_every_session_state() {
        // S4: every state of a session has a chip, and a finished one keeps it for the linger time
        for (role, state) in [("sender", "CONNECTING"), ("sender", "SENDING"), ("receiver", "PENDING_USER"), ("receiver", "RECEIVING")] {
            let c = connection_chip(Some(&view(role, state, "ZL1ABC")), None).expect("chip");
            assert_eq!(c.kind, ChipKind::Active, "{role} {state}");
        }
        let done = view("sender", "DONE", "ZL1ABC");
        assert_eq!(connection_chip(Some(&done), Some(0.0)).unwrap().text, "Delivered");
        assert!(connection_chip(Some(&done), Some(CHIP_LINGER_S + 0.1)).is_none());
        let failed = view("receiver", "FAILED", "ZL1ABC");
        let f = connection_chip(Some(&failed), Some(1.0)).unwrap();
        assert_eq!(f.kind, ChipKind::Failed);
        assert_eq!(f.text, "Failed: lost contact with ZL1ABC");
        assert!(connection_chip(None, None).is_none());
    }

    #[test]
    fn incoming_call_box_only_in_pending_state() {
        assert_eq!(
            incoming_call_box(Some(&view("receiver", "PENDING_USER", "ZL1ABC"))).as_deref(),
            Some("ZL1ABC wants to send you a picture")
        );
        assert!(incoming_call_box(Some(&view("receiver", "RECEIVING", "ZL1ABC"))).is_none());
        assert!(incoming_call_box(Some(&view("sender", "PENDING_USER", "ZL1ABC"))).is_none());
        assert!(incoming_call_box(None).is_none());
    }

    #[test]
    fn connected_call_needs_a_valid_peer_callsign() {
        assert!(connected_call_problem("ZL1AAA", "zl2bbb").is_none(), "a valid other call is fine");
        assert!(connected_call_problem("ZL1AAA", "not a call!").is_some());
        assert!(connected_call_problem("ZL1AAA", "").is_some());
        assert_eq!(
            connected_call_problem("ZL1AAA", "zl1aaa").as_deref(),
            Some("cannot connect to your own callsign")
        );
    }
}
