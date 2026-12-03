//! The status bar (mockup footer): busy detect, PTT, CW ID, last received, decode load.
use eframe::egui::{self, Color32, RichText};

use crate::theme;
use crate::worker::Snapshot;

/// (dot colour, text) of the busy-detect state.
pub fn busy_text(s: &Snapshot) -> (Color32, String) {
    if !s.station_on {
        (theme::DISABLED, "Station off".to_string())
    } else if !s.busy_ready {
        (theme::MUTED, "Learning the noise floor (busy detect)".to_string())
    } else if s.busy {
        (theme::WARN, format!("Channel busy {:.0} s: sending waits", s.busy_for_s))
    } else {
        (theme::RX_TEXT, "Channel clear (busy detect on)".to_string())
    }
}

pub fn show(ui: &mut egui::Ui, s: &Snapshot, cw_id: bool, last_rx: Option<&str>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        let small = |t: String, c: Color32| RichText::new(t).size(12.0).color(c);
        let (dot, text) = busy_text(s);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(small("●".into(), dot));
            ui.label(small(text, theme::MUTED));
        });
        let ptt = if s.ptt_stuck {
            small("PTT may still be keyed: un-key the radio by hand".into(), theme::TX)
        } else if s.keyed {
            small("PTT keyed".into(), theme::TX)
        } else {
            small("PTT released".into(), theme::MUTED)
        };
        ui.label(ptt);
        ui.label(small(if cw_id { "CW ID after each over" } else { "CW ID off" }.into(), theme::MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(r) = last_rx {
                ui.label(small(format!("Last received: {r}"), theme::MUTED));
            }
            if s.station_on {
                ui.label(small(format!("Decode load {:.0} ms per s", s.decode_ms_per_s), theme::MUTED));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_states() {
        let mut s = Snapshot::default();
        assert_eq!(busy_text(&s).1, "Station off");
        s.station_on = true;
        assert!(busy_text(&s).1.starts_with("Learning"));
        s.busy_ready = true;
        s.busy = true;
        s.busy_for_s = 12.2;
        assert_eq!(busy_text(&s).1, "Channel busy 12 s: sending waits");
    }
}
