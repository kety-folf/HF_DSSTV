//! The Receive tab (mockup "Receive"): the picture building band by band with its sender,
//! progress and SNR; signal tiles; the incoming-call box (disabled until connected mode);
//! recently received pictures; and, for a picture under the operator's own callsign, a 3 s
//! "Discard" (the Python CLI's D key, [`Command::DiscardOwn`]).
//!
//! Everything comes from station events and snapshots; the saved PNG is read on a background
//! thread.
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, CornerRadius, FontId, Margin, RichText, Stroke, TextureHandle, Vec2};
use hfcore::modem::params::profile_by_id;
use hfstation::engine::OWN_HOLD_S;
use hfstation::events::StationEvent;

use super::gallery::{picture_info_of, Gallery};
use crate::connection;
use super::images;
use super::send::tile;
use crate::theme;
use crate::worker::{Command, Snapshot};

/// The received picture is read at most this size.
pub const PICTURE_MAX: (u32, u32) = (1280, 1024);

/// The picture coming in (or the last one).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Incoming {
    pub from: String,
    pub profile: Option<String>,
    /// (band number from 1, bands) of a striped picture
    pub band: Option<(u32, u32)>,
    /// packets of the current band / picture
    pub packets: Option<(usize, usize)>,
    /// the saved PNG (the picture so far)
    pub path: Option<PathBuf>,
    /// Python `_picture_info` of the saved picture
    pub info: String,
    /// a picture arrived (at least one band saved)
    pub saved: bool,
}

/// What the tab asks of the window.
#[allow(clippy::large_enum_variant)]
pub enum ReceiveAction {
    Cmd(Command),
    OpenGallery,
    Open(PathBuf),
}

type PicMsg = (u64, Result<(ColorImage, String), String>);

pub struct ReceiveView {
    pub current: Option<Incoming>,
    own_hold_until: Option<Instant>,
    /// frames decoded since the station started
    pub frames: u64,
    texture: Option<TextureHandle>,
    gen: u64,
    tx: Sender<PicMsg>,
    rx: Receiver<PicMsg>,
}

impl Default for ReceiveView {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        ReceiveView { current: None, own_hold_until: None, frames: 0, texture: None, gen: 0, tx, rx }
    }
}

impl ReceiveView {
    fn incoming(&mut self, from: &str) -> &mut Incoming {
        if self.current.as_ref().is_none_or(|c| c.from != from) {
            self.current = Some(Incoming { from: from.to_string(), ..Incoming::default() });
            self.texture = None;
            self.gen += 1; // a load for the previous sender is dropped
        }
        self.current.get_or_insert_with(Incoming::default)
    }

    /// Update from a station event; a newly saved picture is read on a background thread.
    pub fn on_event(&mut self, ev: &StationEvent, now: Instant) {
        match ev {
            StationEvent::RxProgress { from, received, needed, .. } => {
                self.incoming(from).packets = Some((*received, *needed));
            }
            StationEvent::RxImage { from, header, path, decoded, .. } => {
                let c = self.incoming(from);
                c.profile = profile_by_id(header.profile_id).map(|p| p.name.to_string());
                c.band = (header.strip_count > 0).then(|| (header.strip_index as u32 + 1, header.strip_count as u32));
                c.path = path.clone();
                c.saved = true;
                if let (Some(p), true) = (path.clone(), *decoded) {
                    self.gen += 1;
                    images::spawn("hf-rx-picture", self.tx.clone(), self.gen, move || {
                        let img = images::load_scaled(&p, PICTURE_MAX)?;
                        Ok((img, picture_info_of(&p)))
                    });
                }
            }
            StationEvent::FrameSeen { .. } => self.frames += 1,
            StationEvent::OwnPictureHeld { .. } => {
                self.own_hold_until = Some(now + Duration::from_secs_f64(OWN_HOLD_S));
            }
            _ => {}
        }
    }

    /// Seconds left to discard an own-callsign picture (`None`: nothing held).
    pub fn discard_left(&self, now: Instant) -> Option<f64> {
        self.own_hold_until.filter(|&t| t > now).map(|t| (t - now).as_secs_f64())
    }

    /// The operator pressed Discard (the station drops the held picture).
    pub fn discarded(&mut self) {
        self.own_hold_until = None;
    }

    pub fn pump(&mut self, ctx: &egui::Context) {
        while let Ok((gen, r)) = self.rx.try_recv() {
            if gen != self.gen {
                continue;
            }
            if let Ok((img, info)) = r {
                self.texture = Some(ctx.load_texture("rx-picture", img, egui::TextureOptions::LINEAR));
                if let Some(c) = self.current.as_mut() {
                    c.info = info;
                }
            }
        }
    }

    // -------------------------------------------------------------- drawing
    pub fn show(&mut self, ui: &mut egui::Ui, snap: &Snapshot, gallery: &Gallery, now: Instant) -> Vec<ReceiveAction> {
        let mut out = Vec::new();
        let view_h = ui.available_height();
        // the incoming call: only while the receiver waits for the operator (ask mode)
        if let Some(text) = connection::incoming_call_box(snap.session.as_ref()) {
            card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(text).font(FontId::new(15.0, theme::semibold())));
                    if ui.button("Accept").clicked() {
                        out.push(ReceiveAction::Cmd(Command::AcceptIncoming));
                    }
                    if ui.button("Decline").clicked() {
                        out.push(ReceiveAction::Cmd(Command::DeclineIncoming));
                    }
                });
            });
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.columns(ui, snap, gallery, now, view_h, &mut out));
        out
    }

    fn columns(&mut self, ui: &mut egui::Ui, snap: &Snapshot, gallery: &Gallery, now: Instant, view_h: f32, out: &mut Vec<ReceiveAction>) {
        let right_w = (ui.available_width() * 0.32).clamp(300.0, 400.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            let left_w = (ui.available_width() - right_w - 16.0).max(300.0);
            ui.allocate_ui_with_layout(Vec2::new(left_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                card(ui, |ui| self.picture_card(ui, snap, now, view_h, out));
            });
            ui.vertical(|ui| {
                ui.set_width(right_w);
                ui.spacing_mut().item_spacing.y = 16.0;
                card(ui, |ui| self.signal_card(ui, snap));
                egui::Frame::new()
                    .fill(theme::CARD)
                    .stroke(Stroke::new(1.0, theme::CONTROL_BORDER))
                    .corner_radius(CornerRadius::same(theme::R_LARGE))
                    .inner_margin(Margin::same(16))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new("Incoming call (connected mode, coming later)")
                                .font(FontId::new(14.0, theme::semibold()))
                                .color(theme::MUTED),
                        );
                        ui.horizontal(|ui| {
                            ui.add_enabled(false, egui::Button::new("Accept call"));
                            ui.add_enabled(false, egui::Button::new("Decline"));
                        });
                    });
                card(ui, |ui| recent(ui, gallery, out));
            });
        });
    }

    fn picture_card(&mut self, ui: &mut egui::Ui, snap: &Snapshot, now: Instant, view_h: f32, out: &mut Vec<ReceiveAction>) {
        let c = self.current.clone();
        ui.horizontal(|ui| {
            let title = match &c {
                Some(c) if c.band.is_some_and(|(b, n)| b < n) || !c.saved => format!("Receiving from {}", c.from),
                Some(c) => format!("From {}", c.from),
                None => "Waiting for a picture".into(),
            };
            ui.label(RichText::new(title).font(FontId::new(15.0, theme::semibold())));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(c) = &c {
                    let mut parts = Vec::new();
                    if let Some(t) = &self.texture {
                        let [w, h] = t.resolution();
                        parts.push(format!("{w}×{h}"));
                    }
                    if let Some(p) = &c.profile {
                        parts.push(p.clone());
                    }
                    if c.saved {
                        parts.push(if c.band.is_some() { "strips".into() } else { "whole".into() });
                    }
                    ui.label(RichText::new(parts.join(" · ")).size(12.0).color(theme::MUTED));
                }
            });
        });
        if let Some(left) = self.discard_left(now) {
            egui::Frame::new()
                .fill(theme::WARN_BG)
                .corner_radius(CornerRadius::same(theme::R_SMALL))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("A picture under your own callsign: it is kept unless you discard it.").color(theme::WARN));
                        if ui.button(format!("Discard ({:.0} s)", left.ceil())).clicked() {
                            self.discarded();
                            out.push(ReceiveAction::Cmd(Command::DiscardOwn));
                        }
                    });
                });
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        ui.add_space(8.0);
        let h = (view_h - 140.0).clamp(240.0, 640.0);
        let mut open = None;
        egui::Frame::new()
            .fill(Color32::from_rgb(0x0e, 0x10, 0x14))
            .corner_radius(CornerRadius::same(theme::R_MEDIUM))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(h);
                ui.centered_and_justified(|ui| match &self.texture {
                    Some(t) => {
                        let ts = t.resolution_vec2();
                        let avail = ui.available_size();
                        let s = (avail.x / ts.x).min(avail.y / ts.y);
                        let r = ui.add(
                            egui::Image::from_texture((t.id(), ts))
                                .fit_to_exact_size(ts * s)
                                .corner_radius(6)
                                .sense(egui::Sense::click()),
                        );
                        if r.on_hover_text("Open full size").clicked() {
                            open = c.as_ref().and_then(|c| c.path.clone());
                        }
                    }
                    None => {
                        let t = match &c {
                            Some(c) if c.saved && c.path.is_none() => "The picture could not be saved",
                            Some(_) => "Waiting for the first band…",
                            None => "Pictures being received appear here band by band",
                        };
                        ui.label(RichText::new(t).color(theme::DISABLED));
                    }
                });
            });
        if let Some(p) = open {
            out.push(ReceiveAction::Open(p));
        }
        ui.add_space(8.0);
        let Some(c) = c else { return };
        let mut left = Vec::new();
        if let Some((b, n)) = c.band {
            left.push(format!("band {b} of {n}"));
        }
        if let Some((r, n)) = c.packets {
            left.push(format!("packets {r}/{n}"));
        }
        if !c.info.is_empty() {
            left.push(c.info.clone());
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(left.join(" · ")).size(12.0).color(theme::MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(f) = &snap.last_frame {
                    ui.label(RichText::new(format!("SNR {:.1} dB", f.snr_db)).size(12.0).color(theme::MUTED));
                }
            });
        });
        let frac = match (c.band, c.packets) {
            (Some((b, n)), _) if n > 0 => b as f32 / n as f32,
            (None, Some((r, n))) if n > 0 => (r as f32 / n as f32).min(1.0),
            (None, _) if c.saved => 1.0,
            _ => 0.0,
        };
        ui.add(egui::ProgressBar::new(frac).desired_height(8.0).fill(theme::ACCENT));
    }

    fn signal_card(&self, ui: &mut egui::Ui, snap: &Snapshot) {
        let f = snap.last_frame.as_ref();
        let v = |o: Option<String>| o.unwrap_or_else(|| "—".into());
        let rows = [
            [("SNR", v(f.map(|f| format!("{:.1} dB", f.snr_db))), 20.0), ("Offset", v(f.map(|f| format!("{:+.1} Hz", f.offset_hz))), 20.0)],
            [("Profile", v(f.map(|f| f.profile.clone())), 16.0), ("Frames decoded", self.frames.to_string(), 16.0)],
        ];
        ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
        for row in rows {
            ui.columns(2, |c| {
                for (col, (t, val, size)) in c.iter_mut().zip(row) {
                    tile(col, t, &val, theme::TEXT, size);
                }
            });
        }
    }
}

fn recent(ui: &mut egui::Ui, gallery: &Gallery, out: &mut Vec<ReceiveAction>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Recently received").font(FontId::new(14.0, theme::semibold())));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.link(RichText::new("Open gallery").size(12.0)).clicked() {
                out.push(ReceiveAction::OpenGallery);
            }
        });
    });
    if gallery.entries.is_empty() {
        ui.label(RichText::new("Nothing received yet.").size(12.0).color(theme::MUTED));
        return;
    }
    ui.columns(3, |cols| {
        for (col, e) in cols.iter_mut().zip(gallery.entries.iter().take(3)) {
            let w = col.available_width();
            let r = gallery.thumb_widget(col, e, Vec2::new(w, w * 0.8));
            if r.on_hover_text(&e.info).clicked() {
                out.push(ReceiveAction::Open(e.open_target().to_path_buf()));
            }
            col.label(RichText::new(&e.from).size(12.0));
            let t = e.when.get(11..16).unwrap_or(&e.when).to_string();
            col.label(RichText::new(t).size(11.0).color(theme::MUTED));
        }
    });
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(theme::R_LARGE))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(add).inner
        })
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use hfcore::picture::transfer::ImageHeader;

    fn band(i: u8, n: u8) -> StationEvent {
        StationEvent::RxImage {
            from: "ZL2BKW".into(),
            header: ImageHeader {
                from_call: "ZL2BKW".into(),
                to_call: "CQ".into(),
                transfer_id: 9,
                profile_id: 4,
                width: 160,
                height: 16,
                length: 100,
                strip_index: i,
                strip_count: n,
            },
            webp: vec![],
            path: None,
            decoded: false,
        }
    }

    #[test]
    fn the_tile_follows_the_events() {
        let mut v = ReceiveView::default();
        let now = Instant::now();
        v.on_event(&StationEvent::RxProgress { from: "ZL2BKW".into(), tid: 9, received: 4, needed: 17 }, now);
        assert_eq!(v.current.as_ref().unwrap().packets, Some((4, 17)));
        assert!(!v.current.as_ref().unwrap().saved);
        v.on_event(&band(3, 8), now);
        let c = v.current.clone().unwrap();
        assert_eq!((c.band, c.profile.as_deref(), c.saved), (Some((4, 8)), Some("PSK8"), true));
        v.on_event(&StationEvent::RxProgress { from: "VK3ABC".into(), tid: 2, received: 1, needed: 9 }, now);
        assert_eq!(v.current.as_ref().unwrap().from, "VK3ABC", "a new sender starts a new tile");
        assert_eq!(v.current.as_ref().unwrap().band, None);
    }

    #[test]
    fn discard_is_offered_for_three_seconds() {
        let mut v = ReceiveView::default();
        let t0 = Instant::now();
        assert!(v.discard_left(t0).is_none());
        v.on_event(&StationEvent::OwnPictureHeld { from: "ZL4DOG".into(), until_s: 12.0 }, t0);
        assert!((v.discard_left(t0).unwrap() - 3.0).abs() < 1e-6);
        assert!(v.discard_left(t0 + Duration::from_millis(2900)).is_some());
        assert!(v.discard_left(t0 + Duration::from_millis(3001)).is_none());
        v.on_event(&StationEvent::OwnPictureHeld { from: "ZL4DOG".into(), until_s: 12.0 }, t0);
        v.discarded();
        assert!(v.discard_left(t0).is_none());
    }
}
