//! The collapsible log panel under the tabs (the Python window's log view) and the texts it
//! shows for station events (Python `MainWindow._handle`). Every line also goes to
//! `desktop.log` through [`AppLog::persist`].
use eframe::egui::{self, FontId, Margin, RichText, Stroke};
use hfstation::events::StationEvent;

use crate::applog::AppLog;
use crate::theme;

/// Height of the open log's text (Python's splitter gives the log 160 px).
pub const LOG_HEIGHT: f32 = 120.0;

/// The Python window's log line for an event (`None`: the window does not log it).
pub fn event_text(ev: &StationEvent) -> Option<String> {
    Some(match ev {
        StationEvent::RxImage { from, path, .. } => match path {
            Some(p) => format!("picture from {from}: {}", p.display()),
            None => format!("picture from {from}: None"),
        },
        StationEvent::IncomingConnect { from } => format!("incoming call from {from}"),
        StationEvent::RigProblem { message } => format!("rig: {message}"),
        StationEvent::Blocked { reason } => format!("blocked: {reason}"),
        StationEvent::SessionUpdate { role, state, detail } => format!("{role} {state}: {detail}"),
        StationEvent::Log(m) => m.clone(),
        StationEvent::TxStarted { kind } => format!("transmitting: {kind}"),
        StationEvent::BusyWarning { busy_for_s } => format!("channel busy for {busy_for_s:.0} s"),
        _ => return None,
    })
}

/// Collapsible log; `open` is kept by the window.
pub fn show(ui: &mut egui::Ui, log: &AppLog, open: &mut bool) {
    let (_, lines) = log.snapshot();
    egui::Frame::new().fill(theme::BAR).inner_margin(Margin::symmetric(20, 6)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        let last = lines.last().cloned().unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log").size(12.0).font(FontId::new(12.0, theme::semibold())).color(theme::MUTED));
            let toggle = RichText::new(if *open { "Hide" } else { "Show" }).size(12.0).color(theme::ACCENT);
            if ui.add(egui::Button::new(toggle).frame(false)).on_hover_text("Show or hide the log").clicked() {
                *open = !*open;
            }
            if !*open {
                ui.add(egui::Label::new(RichText::new(last).size(12.0).color(theme::MUTED)).truncate());
            }
        });
        if *open {
            egui::Frame::new()
                .fill(theme::CARD)
                .stroke(Stroke::new(1.0, theme::BORDER))
                .corner_radius(egui::CornerRadius::same(theme::R_SMALL))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .max_height(LOG_HEIGHT)
                        .auto_shrink([false, true])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for l in &lines {
                                ui.add(egui::Label::new(RichText::new(l).font(theme::mono(12.0))).wrap());
                            }
                        });
                });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn texts_are_the_python_windows() {
        let t = |e: StationEvent| event_text(&e);
        assert_eq!(t(StationEvent::Blocked { reason: "channel busy".into() }).unwrap(), "blocked: channel busy");
        assert_eq!(t(StationEvent::TxStarted { kind: "broadcast".into() }).unwrap(), "transmitting: broadcast");
        assert_eq!(t(StationEvent::BusyWarning { busy_for_s: 61.4 }).unwrap(), "channel busy for 61 s");
        assert_eq!(t(StationEvent::RigProblem { message: "no answer".into() }).unwrap(), "rig: no answer");
        assert_eq!(
            t(StationEvent::SessionUpdate { role: "broadcast".into(), state: "READY".into(), detail: "x".into() }).unwrap(),
            "broadcast READY: x"
        );
        let img = StationEvent::RxImage {
            from: "ZL2BKW".into(),
            header: hfcore::picture::transfer::ImageHeader {
                from_call: "ZL2BKW".into(),
                to_call: "CQ".into(),
                transfer_id: 5,
                profile_id: 1,
                width: 160,
                height: 120,
                length: 0,
                strip_index: 0,
                strip_count: 0,
            },
            webp: vec![],
            path: Some(PathBuf::from("rx").join("ZL2BKW_5.png")),
            decoded: true,
        };
        assert_eq!(t(img).unwrap(), format!("picture from ZL2BKW: {}", PathBuf::from("rx").join("ZL2BKW_5.png").display()));
        assert!(t(StationEvent::RxProgress { from: "A".into(), tid: 1, received: 1, needed: 2 }).is_none());
        assert!(t(StationEvent::TxFinished { kind: "broadcast".into() }).is_none());
    }
}
