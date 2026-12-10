//! The top bar (mockup header): app name, callsign, dial frequency and mode, band-plan badge,
//! rig, RX/TX light, Monitor, Settings and the "⋯" menu (the Python File menu).
use eframe::egui::{self, Color32, CornerRadius, FontId, Margin, RichText, Stroke, Vec2};
use hfstation::config::{Backend, StationConfig};
use hfstation::segments::UNVERIFIED_PREFIX;

use crate::connection::{Chip, ChipKind};
use crate::theme;
use crate::worker::Snapshot;

/// What the operator chose in the top bar this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Abort the connected session (un-keys at once)
    Abort,
    ToggleMonitor,
    Settings,
    Export,
    Decode,
    OpenFolder,
    Quit,
}

/// "7.081.000" (MHz.kHz.Hz).
pub fn format_freq(hz: f64) -> String {
    let n = hz.max(0.0).round() as u64;
    format!("{}.{:03}.{:03}", n / 1_000_000, (n / 1000) % 1000, n % 1000)
}

/// (text, text colour, fill) of the band-plan badge, `None` with the station off.
pub fn bandplan_badge(s: &Snapshot) -> Option<(String, Color32, Color32)> {
    if !s.station_on {
        return None;
    }
    Some(if s.ignore_bandplan {
        ("Band plan check off".into(), theme::WARN, theme::WARN_BG)
    } else if s.freq_hz.is_none() {
        ("Band plan: no frequency readout".into(), theme::MUTED, theme::CONTROL)
    } else if s.bandplan.reason.starts_with(UNVERIFIED_PREFIX) {
        ("Band plan not verified".into(), theme::WARN, theme::WARN_BG)
    } else if s.bandplan.ok {
        ("Digital segment".into(), theme::RX_TEXT, theme::RX_BG)
    } else {
        ("Outside the digital segments".into(), theme::TX, theme::TX_BG)
    })
}

/// "PMR-171 · COM5", "hamlib · 127.0.0.1:4532", "VOX", …
pub fn rig_label(c: &StationConfig) -> String {
    let r = &c.rig;
    let port = hfrig::rig_port(r);
    match r.backend {
        Backend::Pmr171 => format!("PMR-171 · {}", if r.serial_port.is_empty() { "no port" } else { &r.serial_port }),
        Backend::Civ => format!(
            "{} · {}",
            hfrig::civ::radio_label(r.civ_addr).unwrap_or("CI-V"),
            if r.serial_port.is_empty() { "no port" } else { &r.serial_port }
        ),
        Backend::Serial => format!("Serial PTT · {} {}", r.serial_port, r.serial_line.as_str()),
        Backend::Hamlib => format!("hamlib · {}:{port}", r.host),
        Backend::Flrig => format!("flrig · {}:{port}", r.host),
        Backend::Vox => "VOX".into(),
    }
}

/// (text, colour, fill) of the RX/TX light.
pub fn tx_light(s: &Snapshot, decoding: bool) -> (&'static str, Color32, Color32) {
    if s.ptt_stuck {
        ("PTT STUCK", theme::TX, theme::TX_BG)
    } else if s.keyed {
        ("TX", theme::TX, theme::TX_BG)
    } else if !s.station_on {
        ("Off", theme::MUTED, theme::CONTROL)
    } else if decoding {
        ("RX · decoding", theme::RX_TEXT, theme::RX_BG)
    } else {
        ("RX", theme::RX_TEXT, theme::RX_BG)
    }
}

fn pill(ui: &mut egui::Ui, fill: Color32, stroke: Option<Color32>, radius: u8, add: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    egui::Frame::new()
        .fill(fill)
        .stroke(stroke.map_or(Stroke::NONE, |c| Stroke::new(1.0, c)))
        .corner_radius(CornerRadius::same(radius))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.horizontal(add)
        })
        .response
}

#[derive(Clone, Copy)]
enum Icon {
    Gear,
    More,
}

/// A 36 × 36 icon button (the mockup's Settings and "⋯" buttons), drawn with lines so it
/// does not depend on a font having the symbol.
fn icon_button(ui: &mut egui::Ui, icon: Icon) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(36.0), egui::Sense::click());
    let v = ui.style().interact(&resp);
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(theme::R_SMALL), v.bg_fill, v.bg_stroke, egui::StrokeKind::Inside);
    let c = rect.center();
    let ink = Stroke::new(2.0, theme::TEXT);
    match icon {
        Icon::Gear => {
            p.circle_stroke(c, 6.0, ink);
            p.circle_stroke(c, 2.2, Stroke::new(1.5, theme::TEXT));
            for i in 0..8 {
                let d = Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
                p.line_segment([c + d * 6.0, c + d * 9.0], Stroke::new(3.0, theme::TEXT));
            }
        }
        Icon::More => {
            for dx in [-6.0, 0.0, 6.0] {
                p.circle_filled(c + Vec2::new(dx, 0.0), 1.8, theme::TEXT);
            }
        }
    }
    resp
}

fn dot(ui: &mut egui::Ui, c: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 4.0, c);
}

pub struct Model<'a> {
    pub callsign: &'a str,
    pub snap: &'a Snapshot,
    pub rig: &'a str,
    pub decoding: bool,
    pub monitor_open: bool,
    /// the connection chip (S4): a running or just-ended connected session
    pub chip: Option<&'a Chip>,
}

pub fn show(ui: &mut egui::Ui, m: &Model<'_>) -> Option<Action> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(12.0, 8.0);
        ui.label(RichText::new("HF DSSTV").font(FontId::new(17.0, theme::bold())));
        let call = if m.callsign.is_empty() { "no callsign" } else { m.callsign };
        pill(ui, theme::CONTROL, None, theme::R_PILL, |ui| {
            ui.label(RichText::new(call).font(FontId::new(14.0, theme::semibold())));
        });
        if m.snap.station_on {
            pill(ui, theme::CONTROL, None, theme::R_SMALL, |ui| {
                match m.snap.freq_hz {
                    Some(f) => ui.label(RichText::new(format_freq(f)).font(theme::mono(14.0))),
                    None => ui.label(RichText::new("no readout").font(theme::mono(14.0)).color(theme::MUTED)),
                };
                if let Some(mode) = &m.snap.mode {
                    ui.label(RichText::new(mode).font(theme::mono(14.0)).color(theme::MUTED));
                }
            })
            .on_hover_text("Dial frequency and mode, read from the rig every 5 s while receiving");
        }
        if let Some((text, fg, bg)) = bandplan_badge(m.snap) {
            pill(ui, bg, None, theme::R_SMALL, |ui| {
                ui.label(RichText::new(text).color(fg));
            })
            .on_hover_text(&m.snap.bandplan.reason);
        }
        let rig_colour = match (m.snap.station_on, m.snap.rig_ok) {
            (false, _) => theme::DISABLED,
            (true, true) => theme::RX,
            (true, false) => theme::TX,
        };
        pill(ui, Color32::TRANSPARENT, Some(theme::BORDER), theme::R_SMALL, |ui| {
            dot(ui, rig_colour);
            ui.label(m.rig);
        });
        if let Some(chip) = m.chip {
            let (fg, bg) = match chip.kind {
                ChipKind::Active => (theme::ON_ACCENT, theme::ACCENT),
                ChipKind::Done => (theme::ON_ACCENT, theme::RX),
                ChipKind::Failed => (theme::ON_ACCENT, theme::TX),
            };
            pill(ui, bg, None, theme::R_SMALL, |ui| {
                ui.label(RichText::new(&chip.text).color(fg).font(FontId::new(14.0, theme::semibold())));
            });
        }

        // right-aligned group
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            // Abort is reachable for the whole of a connected session (S4)
            if m.snap.session_active || m.chip.is_some() {
                if ui.button("Abort").on_hover_text("Stop the connected session and un-key now").clicked() {
                    action = Some(Action::Abort);
                }
            }
            let more = icon_button(ui, Icon::More).on_hover_text("More: export, decode, received folder, quit");
            egui::Popup::menu(&more).show(|ui| {
                ui.set_min_width(220.0);
                for (text, a) in [
                    ("Export transmission (WAV)…", Action::Export),
                    ("Decode audio file…", Action::Decode),
                    ("Open received folder", Action::OpenFolder),
                ] {
                    if ui.button(text).clicked() {
                        action = Some(a);
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    action = Some(Action::Quit);
                    ui.close();
                }
            });
            if icon_button(ui, Icon::Gear).on_hover_text("Settings").clicked() {
                action = Some(Action::Settings);
            }
            let mon = egui::Button::new("Monitor").selected(m.monitor_open);
            if ui.add(mon).on_hover_text("Large waterfall and constellation window").clicked() {
                action = Some(Action::ToggleMonitor);
            }
            let (text, fg, bg) = tx_light(m.snap, m.decoding);
            pill(ui, bg, None, theme::R_PILL, |ui| {
                // right-to-left here: the text first puts the dot on its left
                ui.label(RichText::new(text).color(fg).font(FontId::new(14.0, theme::semibold())));
                dot(ui, if fg == theme::RX_TEXT { theme::RX } else { fg });
            });
        });
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use hfstation::segments::GuardResult;

    #[test]
    fn frequency_is_grouped_like_the_mockup() {
        assert_eq!(format_freq(7_081_000.0), "7.081.000");
        assert_eq!(format_freq(14_230_500.4), "14.230.500");
        assert_eq!(format_freq(475.0), "0.000.475");
    }

    #[test]
    fn badge_follows_the_guard() {
        let mut s = Snapshot { station_on: true, freq_hz: Some(7.081e6), ..Snapshot::default() };
        s.bandplan = GuardResult { ok: true, reason: "x inside 40m segment".into() };
        assert_eq!(bandplan_badge(&s).unwrap().0, "Digital segment");
        s.bandplan = GuardResult { ok: false, reason: "not inside".into() };
        assert_eq!(bandplan_badge(&s).unwrap().1, theme::TX);
        s.bandplan = GuardResult { ok: true, reason: format!("{UNVERIFIED_PREFIX}x") };
        assert_eq!(bandplan_badge(&s).unwrap().0, "Band plan not verified");
        s.ignore_bandplan = true;
        assert_eq!(bandplan_badge(&s).unwrap().0, "Band plan check off");
        s.station_on = false;
        assert!(bandplan_badge(&s).is_none());
    }

    #[test]
    fn tx_light_states() {
        let mut s = Snapshot { station_on: true, ..Snapshot::default() };
        assert_eq!(tx_light(&s, false).0, "RX");
        s.keyed = true;
        assert_eq!(tx_light(&s, false).0, "TX");
        s.ptt_stuck = true;
        assert_eq!(tx_light(&s, false).0, "PTT STUCK");
    }

    #[test]
    fn rig_labels() {
        let mut c = StationConfig::default();
        assert_eq!(rig_label(&c), "VOX");
        c.rig.backend = Backend::Pmr171;
        c.rig.serial_port = "COM5".into();
        assert_eq!(rig_label(&c), "PMR-171 · COM5");
        c.rig.backend = Backend::Hamlib;
        assert_eq!(rig_label(&c), "hamlib · 127.0.0.1:4532");
    }
}
