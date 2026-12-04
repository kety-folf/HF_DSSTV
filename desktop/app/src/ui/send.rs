//! The Send tab (mockup "Main"): choose a picture, size, profile, quality, redundancy and
//! strips; Send, Send to file…, Abort, "Send anyway (ignore busy)" while an over is held for a
//! busy channel, and the sticky "Ignore band plan" box. The preview shows the picture as it goes
//! out with its airtime, frames and the band-plan result.
//!
//! Loading the picture and working out the plan (prepare, WebP, frames) run on background
//! threads; every station action is a [`Command`] to the station thread (never the rig).
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, CornerRadius, FontId, Margin, RichText, Stroke, TextureHandle, Vec2};
use hfcore::modem::params::{profile_by_id, profile_by_name, Profile, PROFILES};
use hfcore::session::profile_select::{Family, DEFAULT_FAMILY};
use hfstation::config::StationConfig;
use hfstation::engine::plan_broadcast;
use hfstation::events::StationEvent;
use hfstation::picture::{load_image, SizePreset, MAX_ORIGINAL};
use hfstation::segments::UNVERIFIED_PREFIX;
use image::RgbImage;

use super::images;
use crate::connection;
use crate::theme;
use crate::worker::{Command, Snapshot};

/// The family's name as the Send tab shows it.
pub fn family_label(f: Family) -> &'static str {
    match f {
        Family::A => "A: robust",
        Family::B => "B: fast",
    }
}

/// Python's defaults: quality 60, QVGA, 16-row bands.
pub const DEFAULT_QUALITY: u8 = 60;
pub const DEFAULT_BAND_ROWS: u16 = 16;
/// The engine's reason when an over is held for a busy channel.
pub const BUSY_REASON: &str = "channel busy";
/// How long a local tick of "Ignore band plan" wins over a snapshot that has not seen it yet.
const PENDING_IGNORE: Duration = Duration::from_secs(2);
/// Abort stays enabled this long after Send (before the snapshot shows the session).
const SENT_GRACE: Duration = Duration::from_secs(2);

pub const PRESETS: [SizePreset; 4] = [SizePreset::Small, SizePreset::Qvga, SizePreset::Vga, SizePreset::Original];

/// Python's preset names.
pub fn preset_name(p: SizePreset) -> &'static str {
    match p {
        SizePreset::Small => "SMALL",
        SizePreset::Qvga => "QVGA",
        SizePreset::Vga => "VGA",
        SizePreset::Original => "ORIGINAL",
    }
}

pub fn preset_label(p: SizePreset) -> String {
    match p.dims() {
        Some((w, h)) => format!("{} · {w}×{h}", preset_name(p)),
        None => format!("{} · up to {}×{}", preset_name(p), MAX_ORIGINAL.0, MAX_ORIGINAL.1),
    }
}

/// "STANDARD · QPSK 1/2".
pub fn profile_label(p: &Profile) -> String {
    let m = match p.bits_per_cell {
        1 => "BPSK",
        2 => "QPSK",
        3 => "8PSK",
        4 => "16QAM",
        5 => "32QAM",
        _ => "?",
    };
    format!("{} · {m} {}", p.name, p.rate)
}

/// "2 min 10 s".
pub fn airtime(secs: f64) -> String {
    let t = secs.max(0.0).round() as u64;
    format!("{} min {:02} s", t / 60, t % 60)
}

// ------------------------------------------------------------------ view models
/// Why Send cannot be pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocker {
    NoCallsign,
    NoPicture,
    StationOff,
    Transferring,
}

impl Blocker {
    pub fn text(self) -> &'static str {
        match self {
            Blocker::NoCallsign => "Set your callsign in Settings first.",
            Blocker::NoPicture => "Choose a picture first.",
            Blocker::StationOff => "The station is off: sending is not possible.",
            Blocker::Transferring => "A transfer is running.",
        }
    }
}

/// What Send needs: a callsign, a loaded picture and a working station that is not busy with
/// another transfer.
#[derive(Clone, Copy, Debug, Default)]
pub struct SendGate {
    pub has_callsign: bool,
    pub has_picture: bool,
    pub station_on: bool,
    pub transferring: bool,
}

impl SendGate {
    pub fn new(callsign: &str, has_picture: bool, s: &Snapshot) -> Self {
        SendGate {
            has_callsign: !callsign.trim().is_empty(),
            has_picture,
            station_on: s.station_on,
            transferring: s.session_active || s.transmitting || s.keyed,
        }
    }

    pub fn blocker(&self) -> Option<Blocker> {
        if !self.has_callsign {
            Some(Blocker::NoCallsign)
        } else if !self.has_picture {
            Some(Blocker::NoPicture)
        } else if !self.station_on {
            Some(Blocker::StationOff)
        } else if self.transferring {
            Some(Blocker::Transferring)
        } else {
            None
        }
    }

    pub fn can_send(&self) -> bool {
        self.blocker().is_none()
    }
}

/// Whether an over is held for a busy channel (the engine's `Blocked{"channel busy"}`), so
/// "Send anyway (ignore busy)" is shown. The hold ends when the over goes out, another guard
/// blocks it, or the session is gone.
#[derive(Clone, Copy, Debug, Default)]
pub struct BusyHold {
    held: bool,
}

impl BusyHold {
    pub fn on_event(&mut self, ev: &StationEvent) {
        match ev {
            StationEvent::Blocked { reason } => self.held = reason == BUSY_REASON,
            StationEvent::TxStarted { .. } | StationEvent::TxFinished { .. } => self.held = false,
            _ => {}
        }
    }

    pub fn on_snapshot(&mut self, s: &Snapshot) {
        if !s.station_on || !s.session_active || s.transmitting || s.keyed {
            self.held = false;
        }
    }

    /// The operator aborted: nothing is held any more.
    pub fn clear(&mut self) {
        self.held = false;
    }

    pub fn visible(&self) -> bool {
        self.held
    }
}

/// (text, colour) of the preview's band-plan tile.
pub fn bandplan_tile(s: &Snapshot) -> (String, Color32) {
    if !s.station_on {
        ("Station off".into(), theme::MUTED)
    } else if s.ignore_bandplan {
        ("Check off".into(), theme::WARN)
    } else if s.freq_hz.is_none() {
        ("No frequency readout".into(), theme::MUTED)
    } else if s.bandplan.reason.starts_with(UNVERIFIED_PREFIX) {
        ("Not verified".into(), theme::WARN)
    } else if s.bandplan.ok {
        (format!("OK on {:.3} MHz", s.freq_hz.unwrap_or(0.0) / 1e6), theme::RX_TEXT)
    } else {
        ("Outside the segments".into(), theme::TX)
    }
}

// ------------------------------------------------------------------ the tab
/// The inputs of a plan; a new plan is worked out when they change.
#[derive(Clone, Debug, PartialEq)]
struct PlanKey {
    picture: u64,
    preset: SizePreset,
    quality: u8,
    profile_id: u8,
    redundancy_pct: u8,
    strips: Option<u16>,
}

/// A worked-out plan (made on a background thread).
pub struct PlanView {
    pub seconds: f64,
    pub frames: usize,
    pub bytes: usize,
    pub bands: usize,
    pub width: u32,
    pub height: u32,
    image: Option<ColorImage>,
}

/// What the tab asks of the window this frame (a few per frame at most).
#[allow(clippy::large_enum_variant)]
pub enum SendAction {
    Cmd(Command),
    Log(String),
    Warn(String),
}

type LoadMsg = (u64, Result<(PathBuf, Arc<RgbImage>), String>);
type PlanMsg = (PlanKey, Result<PlanView, String>);

pub struct SendTab {
    pub path: Option<PathBuf>,
    picture: Option<Arc<RgbImage>>,
    /// bumps with every picture chosen; results for an older one are dropped
    picture_gen: u64,
    loading: bool,
    pub preset: SizePreset,
    pub quality: u8,
    pub profile_id: u8,
    pub redundancy_pct: u8,
    pub strips: bool,
    pub band_rows: u16,
    /// send as a connected call to `peer` instead of a broadcast
    pub connected: bool,
    pub peer: String,
    pub family: Family,
    plan: Option<(PlanKey, Result<PlanView, String>)>,
    plan_running: Option<PlanKey>,
    preview: Option<TextureHandle>,
    load_tx: Sender<LoadMsg>,
    load_rx: Receiver<LoadMsg>,
    plan_tx: Sender<PlanMsg>,
    plan_rx: Receiver<PlanMsg>,
    pub hold: BusyHold,
    pending_ignore: Option<(bool, Instant)>,
    confirm_ignore: bool,
    sent_at: Option<Instant>,
}

impl SendTab {
    pub fn new(cfg: Option<&StationConfig>) -> Self {
        let (load_tx, load_rx) = mpsc::channel();
        let (plan_tx, plan_rx) = mpsc::channel();
        let profile_id = cfg.and_then(|c| profile_by_name(&c.default_profile.to_uppercase())).map_or(1, |p| p.id);
        let redundancy_pct = cfg.map_or(25.0, |c| (c.redundancy * 100.0).round()).clamp(0.0, 100.0) as u8;
        SendTab {
            path: None,
            picture: None,
            picture_gen: 0,
            loading: false,
            preset: SizePreset::Qvga,
            quality: DEFAULT_QUALITY,
            profile_id,
            redundancy_pct,
            strips: true,
            band_rows: DEFAULT_BAND_ROWS,
            connected: false,
            peer: String::new(),
            family: DEFAULT_FAMILY,
            plan: None,
            plan_running: None,
            preview: None,
            load_tx,
            load_rx,
            plan_tx,
            plan_rx,
            hold: BusyHold::default(),
            pending_ignore: None,
            confirm_ignore: false,
            sent_at: None,
        }
    }

    pub fn has_picture(&self) -> bool {
        self.picture.is_some()
    }

    fn key(&self) -> Option<PlanKey> {
        self.picture.as_ref()?;
        Some(PlanKey {
            picture: self.picture_gen,
            preset: self.preset,
            quality: self.quality,
            profile_id: self.profile_id,
            redundancy_pct: self.redundancy_pct,
            strips: self.strips.then_some(self.band_rows),
        })
    }

    /// Read the picture on a background thread.
    pub fn load(&mut self, path: PathBuf) {
        self.picture_gen += 1;
        self.loading = images::spawn("hf-picture-load", self.load_tx.clone(), self.picture_gen, move || {
            load_image(&path).map(|img| (path, Arc::new(img)))
        });
    }

    /// Collect background results and start a new plan when the inputs changed (one at a time,
    /// so dragging a slider never piles up work).
    pub fn pump(&mut self, ctx: &egui::Context, callsign: &str) -> Vec<SendAction> {
        let mut out = Vec::new();
        while let Ok((gen, r)) = self.load_rx.try_recv() {
            if gen != self.picture_gen {
                continue;
            }
            self.loading = false;
            match r {
                Ok((path, img)) => {
                    out.push(SendAction::Log(format!(
                        "picture {} loaded ({}×{})",
                        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        img.width(),
                        img.height()
                    )));
                    self.path = Some(path);
                    self.picture = Some(img);
                    self.plan = None;
                    self.preview = None;
                }
                Err(e) => {
                    out.push(SendAction::Log(format!("could not load the picture: {e}")));
                    out.push(SendAction::Warn(format!("Could not load the picture: {e}")));
                }
            }
        }
        while let Ok((key, mut r)) = self.plan_rx.try_recv() {
            if self.plan_running.as_ref() == Some(&key) {
                self.plan_running = None;
            }
            if key.picture != self.picture_gen {
                continue;
            }
            if let Ok(p) = r.as_mut() {
                if let Some(img) = p.image.take() {
                    self.preview = Some(ctx.load_texture("send-preview", img, egui::TextureOptions::LINEAR));
                }
            }
            self.plan = Some((key, r));
        }
        if let (Some(key), None) = (self.key(), &self.plan_running) {
            if self.plan.as_ref().is_none_or(|(k, _)| *k != key) {
                self.start_plan(key, callsign);
            }
        }
        out
    }

    fn start_plan(&mut self, key: PlanKey, callsign: &str) {
        let Some(img) = self.picture.clone() else { return };
        self.plan_running = Some(key.clone());
        let call = callsign.to_string();
        let k = key.clone();
        let failed = key.clone();
        let started = images::spawn("hf-send-plan", self.plan_tx.clone(), key, move || {
            let red = k.redundancy_pct as f64 / 100.0;
            let p = plan_broadcast(&img, k.preset, k.quality, k.profile_id, red, k.strips, &call)?;
            let (width, height) = p.prepared.dimensions();
            let shown = images::fit_within(&p.prepared, 640, 496);
            Ok(PlanView {
                seconds: p.seconds,
                frames: p.frames,
                bytes: p.bytes,
                bands: p.bands,
                width,
                height,
                image: Some(images::color_image(&shown)),
            })
        });
        if !started {
            self.plan_running = None;
            self.plan = Some((failed, Err("could not start the estimate".into())));
        }
    }

    /// The station's events that change the tab (the busy hold).
    pub fn on_event(&mut self, ev: &StationEvent) {
        self.hold.on_event(ev);
    }

    pub fn on_snapshot(&mut self, s: &Snapshot) {
        self.hold.on_snapshot(s);
        if let Some((want, at)) = self.pending_ignore {
            if s.ignore_bandplan == want || at.elapsed() > PENDING_IGNORE {
                self.pending_ignore = None;
            }
        }
    }

    /// The box shows the station's state, or a tick the station has not reported yet.
    pub fn ignore_bandplan_shown(&self, s: &Snapshot) -> bool {
        self.pending_ignore.map_or(s.ignore_bandplan, |(v, _)| v)
    }

    /// The latest plan of the chosen picture (while a newer one is worked out, the previous
    /// one stays on screen rather than flicker).
    fn current_plan(&self) -> Option<&Result<PlanView, String>> {
        self.plan.as_ref().filter(|(k, _)| self.picture.is_some() && k.picture == self.picture_gen).map(|(_, p)| p)
    }

    // -------------------------------------------------------------- drawing
    pub fn show(&mut self, ui: &mut egui::Ui, snap: &Snapshot, callsign: &str) -> Vec<SendAction> {
        let mut out = Vec::new();
        let view_h = ui.available_height();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let left_w = (ui.available_width() * 0.42).clamp(360.0, 460.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                ui.allocate_ui_with_layout(Vec2::new(left_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    card(ui, |ui| self.settings_card(ui, snap, callsign, &mut out));
                });
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    card(ui, |ui| self.preview_card(ui, snap, view_h));
                });
            });
        });
        self.confirm_dialog(ui.ctx(), &mut out);
        out
    }

    fn settings_card(&mut self, ui: &mut egui::Ui, snap: &Snapshot, callsign: &str, out: &mut Vec<SendAction>) {
        ui.spacing_mut().item_spacing.y = 9.0;
        // two equal columns (the mockup's 2 x 2 grid of Size / Profile / Quality / Redundancy)
        let w = ((ui.available_width() - 12.0) / 2.0).max(150.0);
        ui.spacing_mut().slider_width = w - 10.0;
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new("Choose picture…").min_size(Vec2::new(0.0, 36.0))).clicked() {
                if let Some(p) = rfd::FileDialog::new()
                    .set_title("Choose a picture")
                    .add_filter("Pictures", &["bmp", "png", "jpg", "jpeg", "webp"])
                    .pick_file()
                {
                    self.load(p);
                }
            }
            let name = if self.loading {
                "loading…".to_string()
            } else {
                self.path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map_or("No picture chosen".into(), |n| n.to_string_lossy().into_owned())
            };
            ui.add(egui::Label::new(RichText::new(name).color(theme::MUTED)).truncate());
        });
        egui::Grid::new("send-grid").num_columns(2).spacing(Vec2::new(12.0, 8.0)).min_col_width(w).show(ui, |ui| {
            field(ui, "Size", |ui| {
                egui::ComboBox::from_id_salt("send-size").width(w).selected_text(preset_label(self.preset)).show_ui(ui, |ui| {
                    for p in PRESETS {
                        ui.selectable_value(&mut self.preset, p, preset_label(p));
                    }
                });
            });
            field(ui, "Profile", |ui| {
                let sel = profile_by_id(self.profile_id).map_or("?".into(), profile_label);
                egui::ComboBox::from_id_salt("send-profile").width(w).selected_text(sel).show_ui(ui, |ui| {
                    for p in PROFILES.iter() {
                        ui.selectable_value(&mut self.profile_id, p.id, profile_label(p));
                    }
                })
                .response
                .on_hover_text("Broadcast speed. Connected mode picks its speed at connect.");
            });
            ui.end_row();
            field(ui, &format!("Quality {}", self.quality), |ui| {
                ui.add(egui::Slider::new(&mut self.quality, 1..=100).show_value(false));
            });
            field(ui, &format!("Redundancy {} %", self.redundancy_pct), |ui| {
                ui.add(egui::Slider::new(&mut self.redundancy_pct, 0..=100).show_value(false));
            });
            ui.end_row();
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.strips, "Send as strips");
            ui.add_space(8.0);
            ui.add_enabled_ui(self.strips, |ui| {
                ui.label(RichText::new("Band height").color(theme::MUTED));
                ui.add(egui::DragValue::new(&mut self.band_rows).range(1..=255));
                ui.label(RichText::new("rows").color(theme::MUTED));
            });
        });
        egui::Frame::new()
            .stroke(Stroke::new(1.0, theme::BORDER))
            .corner_radius(CornerRadius::same(theme::R_MEDIUM))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Send to").size(12.0).color(theme::MUTED));
                    let _ = ui.radio(true, "Broadcast (anyone listening)");
                });
                ui.horizontal(|ui| {
                    ui.add_enabled(false, egui::RadioButton::new(false, "Connected call to"));
                    let mut none = String::new();
                    ui.add_enabled(false, egui::TextEdit::singleline(&mut none).hint_text("callsign").desired_width(110.0));
                    ui.label(RichText::new("(coming later)").size(12.0).color(theme::DISABLED));
                });
            });
        let mut ignore = self.ignore_bandplan_shown(snap);
        let r = ui
            .add_enabled(snap.station_on, egui::Checkbox::new(&mut ignore, "Ignore band plan (transmit on any segment)"))
            .on_hover_text(
                "Skips the band-plan segment check until unticked. Only tick this if you know the frequency is allowed. \
                 Cleared when the station restarts.",
            );
        if r.changed() {
            if ignore {
                self.confirm_ignore = true;
            } else {
                self.pending_ignore = Some((false, Instant::now()));
                out.push(SendAction::Cmd(Command::SetIgnoreBandplan(false)));
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.checkbox(&mut self.connected, "Connected call to");
            ui.add_enabled(
                self.connected,
                egui::TextEdit::singleline(&mut self.peer).desired_width(110.0).hint_text("callsign"),
            );
            egui::ComboBox::from_id_salt("send-family")
                .width(120.0)
                .selected_text(family_label(self.family))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.family, Family::B, family_label(Family::B));
                    ui.selectable_value(&mut self.family, Family::A, family_label(Family::A));
                });
        });
        let peer_problem = if self.connected { connection::connected_call_problem(callsign, &self.peer) } else { None };
        if let Some(p) = &peer_problem {
            ui.colored_label(theme::TX, p);
        }

        let gate = SendGate::new(callsign, self.has_picture(), snap);
        let busy_now = snap.session_active || snap.transmitting || snap.keyed || snap.ptt_stuck;
        let abort_on = snap.station_on && (busy_now || self.sent_at.is_some_and(|t| t.elapsed() < SENT_GRACE));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let send = egui::Button::new(RichText::new("Send").color(theme::ON_ACCENT).font(FontId::new(14.0, theme::bold())))
                .fill(if gate.can_send() { theme::ACCENT } else { theme::ACCENT.gamma_multiply(0.35) })
                .corner_radius(CornerRadius::same(theme::R_MEDIUM))
                .min_size(Vec2::new(90.0, 44.0));
            let can = gate.can_send() && peer_problem.is_none();
            let r = ui.add_enabled(can, send);
            let r = match gate.blocker() {
                Some(b) => r.on_disabled_hover_text(b.text()),
                None => r,
            };
            if r.clicked() {
                if self.connected {
                    if let Some(p) = self.path.clone() {
                        self.sent_at = Some(Instant::now());
                        out.push(SendAction::Cmd(Command::Connect {
                            call: self.peer.trim().to_string(),
                            path: p,
                            preset: self.preset,
                            quality: self.quality,
                            family: self.family,
                        }));
                    }
                } else if let Some(img) = &self.picture {
                    self.sent_at = Some(Instant::now());
                    out.push(SendAction::Cmd(Command::Send {
                        image: (**img).clone(),
                        preset: self.preset,
                        quality: self.quality,
                        profile_id: self.profile_id,
                        redundancy: self.redundancy_pct as f64 / 100.0,
                        strips: self.strips.then_some(self.band_rows),
                    }));
                }
            }
            let big = |t: &str| egui::Button::new(t).corner_radius(CornerRadius::same(theme::R_MEDIUM)).min_size(Vec2::new(0.0, 44.0));
            if ui.add_enabled(self.path.is_some(), big("Send to file…")).clicked() {
                self.send_to_file(callsign, out);
            }
            if ui.add_enabled(abort_on, big("Abort")).on_hover_text("Stop sending and un-key now").clicked() {
                self.hold.clear();
                self.sent_at = None;
                out.push(SendAction::Cmd(Command::Abort));
            }
            if self.hold.visible() {
                let b = big("Send anyway (ignore busy)");
                if ui
                    .add(b)
                    .on_hover_text(
                        "Transmit the next over even if the channel reads busy (band noise too high). \
                         Only that one over; the band plan check still applies.",
                    )
                    .clicked()
                {
                    out.push(SendAction::Cmd(Command::SendBusyAnyway));
                }
            }
        });
        if let Some(b) = gate.blocker() {
            if b != Blocker::Transferring {
                ui.label(RichText::new(b.text()).size(12.0).color(theme::MUTED));
            }
        }
        if let Some((done, total)) = snap.tx_progress.filter(|(_, t)| *t > 0.0) {
            let f = (done / total).clamp(0.0, 1.0) as f32;
            ui.add(egui::ProgressBar::new(f).text(format!("Sending on air: {:.0}%", f * 100.0)).fill(theme::TX));
        }
    }

    /// Python's "Send to file…": the CLI `tx` with this picture, size, quality and profile
    /// (the config's redundancy and 16-row strips, as Python's export).
    fn send_to_file(&mut self, callsign: &str, out: &mut Vec<SendAction>) {
        let Some(image) = self.path.clone() else {
            out.push(SendAction::Warn(Blocker::NoPicture.text().into()));
            return;
        };
        if callsign.trim().is_empty() {
            out.push(SendAction::Warn(Blocker::NoCallsign.text().into()));
            return;
        }
        let Some(mut dest) = rfd::FileDialog::new().set_title("Save transmission").add_filter("WAV audio", &["wav"]).save_file()
        else {
            return;
        };
        if dest.extension().is_none() {
            dest.set_extension("wav");
        }
        let profile = profile_by_id(self.profile_id).map_or("STANDARD", |p| p.name).to_string();
        out.push(SendAction::Log(format!("exporting {} to {}…", image.display(), dest.display())));
        out.push(SendAction::Cmd(Command::SendToFile { image, out: dest, preset: self.preset, quality: self.quality, profile }));
    }

    /// `view_h`: height of the tab's view (the picture area fills what the tiles leave).
    fn preview_card(&mut self, ui: &mut egui::Ui, snap: &Snapshot, view_h: f32) {
        let plan = self.current_plan();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Preview, as it goes out").font(FontId::new(15.0, theme::semibold())));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(Ok(p)) = plan {
                    let kb = p.bytes as f64 / 1000.0;
                    ui.label(RichText::new(format!("WebP · {}×{} · {kb:.1} kB", p.width, p.height)).size(12.0).color(theme::MUTED));
                }
                if self.plan_running.is_some() {
                    ui.label(RichText::new("updating…").size(12.0).color(theme::DISABLED));
                }
            });
        });
        ui.add_space(8.0);
        let h = (view_h - 230.0).clamp(220.0, 560.0);
        egui::Frame::new()
            .fill(Color32::from_rgb(0x0e, 0x10, 0x14))
            .corner_radius(CornerRadius::same(theme::R_MEDIUM))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(h);
                ui.centered_and_justified(|ui| match (&self.preview, plan) {
                    (Some(t), Some(Ok(p))) => {
                        let ts = t.resolution_vec2();
                        let avail = ui.available_size();
                        let s = (avail.x / ts.x).min(avail.y / ts.y).min(480.0 / ts.x.max(1.0) * 1.5);
                        let caption = if p.bands > 0 {
                            format!("{} strips of {} rows", p.bands, self.band_rows)
                        } else {
                            "whole picture".into()
                        };
                        ui.add(egui::Image::from_texture((t.id(), ts)).fit_to_exact_size(ts * s).corner_radius(6))
                            .on_hover_text(caption);
                    }
                    _ => {
                        let t = if self.loading {
                            "Loading the picture…"
                        } else if self.picture.is_none() {
                            "Choose a picture to see it as it goes out"
                        } else if matches!(plan, Some(Err(_))) {
                            "This picture cannot be sent with these settings"
                        } else {
                            "Preparing the preview…"
                        };
                        ui.label(RichText::new(t).color(theme::DISABLED));
                    }
                });
            });
        ui.add_space(8.0);
        let (airtime_t, frames_t) = match plan {
            Some(Ok(p)) => (airtime(p.seconds), p.frames.to_string()),
            _ => ("—".into(), "—".into()),
        };
        let (bp, bp_c) = bandplan_tile(snap);
        ui.columns(3, |c| {
            tile(&mut c[0], "Airtime", &airtime_t, theme::TEXT, 20.0);
            tile(&mut c[1], "Frames", &frames_t, theme::TEXT, 20.0);
            tile(&mut c[2], "Band plan", &bp, bp_c, 15.0).on_hover_text(&snap.bandplan.reason);
        });
        let profile = profile_by_id(self.profile_id).map_or("?", |p| p.name);
        let eta = match plan {
            Some(Ok(p)) => {
                let t = p.seconds.round() as u64;
                format!("Estimated on-air time: about {} min {:02} s at {profile}. Excludes CW ID and tail.", t / 60, t % 60)
            }
            Some(Err(e)) => format!("Estimated time: not available for this picture ({e})"),
            None => String::new(),
        };
        if !eta.is_empty() {
            ui.add(egui::Label::new(RichText::new(eta).size(12.0).color(theme::MUTED)).wrap());
        }
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context, out: &mut Vec<SendAction>) {
        if !self.confirm_ignore {
            return;
        }
        let (mut yes, mut no) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("ignore-bandplan")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.label(RichText::new("Ignore band plan").font(FontId::new(15.0, theme::semibold())));
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    "Transmit without the band-plan check? The app will no longer stop you transmitting outside the \
                     digital segments. Continue?",
                )
                .wrap(),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                yes = ui.button("Yes").clicked();
                no = ui.button("No").clicked();
            });
        });
        if yes {
            self.pending_ignore = Some((true, Instant::now()));
            out.push(SendAction::Cmd(Command::SetIgnoreBandplan(true)));
        }
        if yes || no || m.should_close() {
            self.confirm_ignore = false;
        }
    }
}

fn card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(theme::R_LARGE))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(add).inner
        })
        .inner
}

fn field(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(RichText::new(label).size(12.0).color(theme::MUTED));
        add(ui);
    });
}

/// A small stat tile (the mockup's Airtime / Frames / SNR boxes).
pub fn tile(ui: &mut egui::Ui, title: &str, value: &str, colour: Color32, size: f32) -> egui::Response {
    egui::Frame::new()
        .fill(theme::SURFACE)
        .corner_radius(CornerRadius::same(theme::R_MEDIUM))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(RichText::new(title).size(12.0).color(theme::MUTED));
                ui.add(egui::Label::new(RichText::new(value).font(FontId::new(size, theme::bold())).color(colour)).truncate());
            });
        })
        .response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(on: bool) -> Snapshot {
        Snapshot { station_on: on, ..Snapshot::default() }
    }

    #[test]
    fn send_is_disabled_without_callsign_picture_or_a_working_station() {
        let ok = SendGate::new("ZL4DOG", true, &snap(true));
        assert!(ok.can_send());
        assert_eq!(SendGate::new("", true, &snap(true)).blocker(), Some(Blocker::NoCallsign));
        assert_eq!(SendGate::new("  ", true, &snap(true)).blocker(), Some(Blocker::NoCallsign));
        assert_eq!(SendGate::new("ZL4DOG", false, &snap(true)).blocker(), Some(Blocker::NoPicture));
        assert_eq!(SendGate::new("ZL4DOG", true, &snap(false)).blocker(), Some(Blocker::StationOff));
        let busy = Snapshot { session_active: true, ..snap(true) };
        assert_eq!(SendGate::new("ZL4DOG", true, &busy).blocker(), Some(Blocker::Transferring));
        assert!(!SendGate::new("", false, &snap(false)).can_send());
    }

    #[test]
    fn a_new_tab_without_a_picture_cannot_send() {
        let tab = SendTab::new(Some(&StationConfig { callsign: "ZL4DOG".into(), ..Default::default() }));
        assert!(!SendGate::new("ZL4DOG", tab.has_picture(), &snap(true)).can_send());
        assert_eq!(tab.profile_id, 1); // STANDARD, the config default
        assert_eq!(tab.redundancy_pct, 25);
    }

    #[test]
    fn send_anyway_shows_only_while_an_over_is_held_busy() {
        let held = Snapshot { session_active: true, busy: true, busy_ready: true, ..snap(true) };
        let mut h = BusyHold::default();
        assert!(!h.visible());
        h.on_event(&StationEvent::SessionUpdate { role: "broadcast".into(), state: "SENDING".into(), detail: String::new() });
        h.on_snapshot(&held);
        assert!(!h.visible(), "a session alone is not a busy hold");
        h.on_event(&StationEvent::Blocked { reason: "outside the segment".into() });
        assert!(!h.visible(), "only the busy hold shows it");
        h.on_event(&StationEvent::Blocked { reason: BUSY_REASON.into() });
        h.on_snapshot(&held);
        assert!(h.visible());
        // the over goes out
        h.on_event(&StationEvent::TxStarted { kind: "broadcast".into() });
        assert!(!h.visible());
        // held again, then the session ends (aborted, blocked, done)
        h.on_event(&StationEvent::Blocked { reason: BUSY_REASON.into() });
        assert!(h.visible());
        h.on_snapshot(&snap(true));
        assert!(!h.visible());
        // held, then keyed (snapshot)
        h.on_event(&StationEvent::Blocked { reason: BUSY_REASON.into() });
        h.on_snapshot(&Snapshot { keyed: true, ..held.clone() });
        assert!(!h.visible());
        // held, then the station stops
        h.on_event(&StationEvent::Blocked { reason: BUSY_REASON.into() });
        h.on_snapshot(&Snapshot::default());
        assert!(!h.visible());
    }

    /// Pump until `done` (the work runs on background threads), at most 20 s.
    fn pump_until(tab: &mut SendTab, ctx: &egui::Context, done: impl Fn(&SendTab, &[SendAction]) -> bool) -> Vec<SendAction> {
        let t0 = Instant::now();
        let mut all = Vec::new();
        while t0.elapsed() < Duration::from_secs(20) {
            all.extend(tab.pump(ctx, "ZL4DOG"));
            if done(tab, &all) {
                return all;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("background work did not finish");
    }

    #[test]
    fn a_chosen_picture_is_loaded_and_planned_in_the_background() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("pic.png");
        RgbImage::from_fn(640, 480, |x, y| image::Rgb([x as u8, y as u8, 90])).save(&p).unwrap();
        let ctx = egui::Context::default();
        let mut tab = SendTab::new(None);
        tab.preset = SizePreset::Small;
        tab.load(p);
        assert!(!tab.has_picture(), "load returns at once");
        pump_until(&mut tab, &ctx, |t, _| matches!(t.current_plan(), Some(Ok(_))));
        let Some(Ok(plan)) = tab.current_plan() else { unreachable!() };
        assert_eq!((plan.width, plan.height, plan.bands), (160, 120, 8));
        assert!(plan.frames > 0 && plan.seconds > 0.0);
        assert!(tab.preview.is_some());
        // a new setting gives a new plan
        tab.strips = false;
        pump_until(&mut tab, &ctx, |t, _| matches!(&t.plan, Some((k, Ok(p))) if k.strips.is_none() && p.bands == 0));
    }

    #[test]
    fn a_picture_that_will_not_load_is_reported() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("bad.png");
        std::fs::write(&p, b"not a picture").unwrap();
        let ctx = egui::Context::default();
        let mut tab = SendTab::new(None);
        tab.load(p);
        let acts = pump_until(&mut tab, &ctx, |_, a| a.iter().any(|a| matches!(a, SendAction::Warn(_))));
        assert!(acts.iter().any(|a| matches!(a, SendAction::Log(t) if t.starts_with("could not load the picture"))));
        assert!(!tab.has_picture());
    }

    #[test]
    fn labels() {
        assert_eq!(preset_label(SizePreset::Qvga), "QVGA · 320×240");
        assert_eq!(profile_label(profile_by_id(1).unwrap()), "STANDARD · QPSK 1/2");
        assert_eq!(airtime(130.4), "2 min 10 s");
    }

    #[test]
    fn the_ignore_box_follows_the_station_after_a_local_tick() {
        let mut tab = SendTab::new(None);
        tab.pending_ignore = Some((true, Instant::now()));
        assert!(tab.ignore_bandplan_shown(&snap(true)), "a fresh tick wins over a stale snapshot");
        tab.on_snapshot(&Snapshot { ignore_bandplan: true, ..snap(true) });
        assert!(!tab.ignore_bandplan_shown(&snap(true)), "after the station reported it, the station rules (restart resets it)");
    }
}
