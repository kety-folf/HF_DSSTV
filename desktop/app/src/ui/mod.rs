//! The main window: top bar, waterfall strip, Send / Receive / Gallery tabs, the log, status
//! bar, banners, the "⋯" menu actions, and the PTT watchdog.
//!
//! The UI thread only draws and sends commands: rig, sound card and DSP live on the station
//! thread ([`crate::worker`]); file export / decode, picture loading, the send estimate and the
//! gallery run on their own threads.
pub mod gallery;
pub mod images;
pub mod log;
pub mod monitor;
pub mod receive;
pub mod send;
pub mod settings;
pub mod status;
pub mod top_bar;
pub mod waterfall;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, FontId, Margin, RichText, Stroke, Vec2};
use hfcore::modem::params::profile_by_id;
use hfstation::config::{effective_rx_dir, StationConfig};
use hfstation::events::StationEvent;
use hfstation::picture::SizePreset;

use crate::applog::AppLog;
use crate::files::{decode_audio_file, spawn_job, FileResult};
use crate::theme;
use crate::uistate::{self, UiState, WindowGeom};
use crate::worker::{stop_and_unkey, Command, Snapshot, StopReport, Watchdog, WorkerHandle, WorkerMsg, JOIN_WAIT};
use waterfall::Waterfall;

/// The UI redraws at least this often (station snapshots arrive every 100 ms).
pub const REPAINT: Duration = Duration::from_millis(50);
/// "RX · decoding" and the waterfall's sender label last this long after a frame.
pub const DECODING_HOLD: Duration = Duration::from_secs(10);
pub const SENDER_LABEL_HOLD: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Send,
    Receive,
    Gallery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Main,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerKind {
    Error,
    Warn,
    Info,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Banner {
    pub kind: BannerKind,
    /// one banner per key (a newer one replaces it)
    pub key: String,
    pub text: String,
    pub dismissable: bool,
}

/// What `main` hands the window.
pub struct Startup {
    pub cfg_path: PathBuf,
    /// The config, or why it cannot be used (the station then stays off).
    pub cfg: Result<StationConfig, String>,
    pub cfg_warnings: Vec<String>,
    pub ui_path: PathBuf,
    pub ui_state: UiState,
    pub log: AppLog,
    /// Starts the station thread for a config saved in Settings when none runs (the config
    /// file was unusable at startup); `None`: Settings only saves.
    pub spawn: Option<Spawner>,
}

/// Starts the station thread with a config (main: the real sound card and rig).
pub type Spawner = Box<dyn Fn(StationConfig) -> WorkerHandle>;

pub struct HfApp {
    cfg_path: PathBuf,
    cfg: Option<StationConfig>,
    /// the config the station thread runs (the watchdog opens this rig)
    running_cfg: Option<StationConfig>,
    /// The one stop of this session (outer Some: it ran; inner: its report, None = no station).
    stop_report: Option<Option<StopReport>>,
    /// Opens a fresh rig for the un-key after a failed stop (a fake in tests).
    rig_factory: RigFactory,
    worker: Option<WorkerHandle>,
    watchdog: Watchdog,
    log: AppLog,
    snap: Snapshot,
    /// when the last connected session was seen ended (its chip lingers, S4)
    session_done_at: Option<std::time::Instant>,
    waterfall: Waterfall,
    tab: Tab,
    page: Page,
    banners: Vec<Banner>,
    ui_path: PathBuf,
    ui_state: UiState,
    jobs: Vec<Receiver<FileResult>>,
    last_rx: Option<String>,
    last_sender: Option<(String, Instant)>,
    last_frame_at: Option<Instant>,
    send: send::SendTab,
    receive: receive::ReceiveView,
    /// the received pictures (its `dirty` flag makes it reload)
    pub gallery: gallery::Gallery,
    log_open: bool,
    monitor: monitor::Monitor,
    settings: settings::SettingsPage,
    spawn: Option<Spawner>,
    /// why the config file could not be used at startup (until Settings saves a good one)
    cfg_error: Option<String>,
    /// the UI clock's start (monitor markers)
    epoch: Instant,
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic".into())
}

/// Open a folder in the system file manager (does not wait for it).
pub fn open_folder(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    open_path(dir)
}

/// Open a file with its default program, or a folder in the file manager (does not wait).
pub fn open_path(path: &Path) -> Result<(), String> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot open {}: {e}", path.display()))
}

type RigFactory = Arc<dyn Fn(&StationConfig) -> Result<Box<dyn hfstation::ports::Rig>, String> + Send + Sync>;

impl HfApp {
    pub fn new(s: Startup, worker: Option<WorkerHandle>) -> Self {
        let mut app = HfApp {
            cfg_path: s.cfg_path,
            cfg: None,
            running_cfg: None,
            stop_report: None,
            rig_factory: Arc::new(|c: &StationConfig| hfrig::make_rig(&c.rig).map_err(|e| e.to_string())),
            worker,
            watchdog: Watchdog::new(),
            log: s.log,
            snap: Snapshot::default(),
            session_done_at: None,
            waterfall: Waterfall::default(),
            tab: Tab::Send,
            page: Page::Main,
            banners: Vec::new(),
            ui_path: s.ui_path,
            ui_state: s.ui_state,
            jobs: Vec::new(),
            last_rx: None,
            last_sender: None,
            last_frame_at: None,
            send: send::SendTab::new(s.cfg.as_ref().ok()),
            receive: receive::ReceiveView::default(),
            gallery: gallery::Gallery::default(),
            // collapsed: its newest line still shows (the tabs need the height)
            log_open: false,
            monitor: monitor::Monitor::default(),
            settings: settings::SettingsPage::default(),
            spawn: s.spawn,
            cfg_error: None,
            epoch: Instant::now(),
        };
        if app.worker.is_none() {
            app.log.persist("station not running: sending and receiving are off; export and decode still work");
        }
        for w in &s.cfg_warnings {
            app.log.persist(&format!("warning: config file {}: {w} (removed if the file is saved)", app.cfg_path.display()));
        }
        match s.cfg {
            Ok(c) => {
                if c.callsign.is_empty() {
                    app.banner(BannerKind::Info, "callsign", "No callsign set: receive only. Set your callsign in Settings to send.", true);
                }
                app.cfg = Some(c.clone());
                app.running_cfg = Some(c);
            }
            Err(e) => {
                let text = format!(
                    "Cannot use the config file {}: {e}. Sending and receiving are off until the file is fixed.",
                    app.cfg_path.display()
                );
                app.log.persist(&text);
                app.banner(BannerKind::Error, "config", &text, false);
                app.cfg_error = Some(e);
            }
        }
        app
    }

    pub fn banners(&self) -> &[Banner] {
        &self.banners
    }

    fn banner(&mut self, kind: BannerKind, key: &str, text: &str, dismissable: bool) {
        self.banners.retain(|b| b.key != key);
        self.banners.push(Banner { kind, key: key.into(), text: text.into(), dismissable });
    }

    fn clear_banner(&mut self, key: &str) {
        self.banners.retain(|b| b.key != key);
    }

    fn center_hz(&self) -> f64 {
        self.cfg.as_ref().map_or(1500.0, |c| c.center_hz)
    }

    fn rx_dir(&self) -> PathBuf {
        effective_rx_dir(self.cfg.as_ref().unwrap_or(&StationConfig::default()))
    }

    /// Send new settings to the station thread (applied when no transfer runs).
    pub fn apply_settings(&mut self, c: StationConfig) {
        self.cfg = Some(c.clone());
        if let Some(w) = &self.worker {
            w.send(Command::ApplySettings(c));
        }
    }

    /// Settings wrote config.json with `c` (Python `open_settings`): an unchanged config is
    /// only logged; otherwise the station applies it after the current transfer (the station
    /// thread says when), or starts with it if none runs yet. After a stop (a window error) no
    /// station is started again: that needs a restart.
    fn settings_saved(&mut self, c: StationConfig) {
        self.clear_banner("config");
        self.cfg_error = None;
        if c.callsign.is_empty() {
            self.banner(BannerKind::Info, "callsign", "No callsign set: receive only. Set your callsign in Settings to send.", true);
        } else {
            self.clear_banner("callsign");
        }
        // unchanged: nothing to apply, unless the station is off (then it tries the devices again)
        if self.cfg.as_ref() == Some(&c) && (self.snap.station_on || self.worker.is_none()) {
            self.log.persist("settings saved");
            return;
        }
        if self.worker.is_some() {
            self.apply_settings(c);
            return;
        }
        self.cfg = Some(c.clone());
        match (&self.spawn, &self.stop_report) {
            (Some(spawn), None) => {
                self.worker = Some(spawn(c.clone()));
                self.running_cfg = Some(c);
                self.log.persist("settings saved; starting the station");
            }
            _ => self.log.persist("settings saved; restart HF DSSTV to start the station"),
        }
    }

    /// Send a command; a dead station thread is reported (the watchdog handles PTT).
    pub fn command(&mut self, c: Command) {
        let ok = self.worker.as_ref().is_some_and(|w| w.send(c));
        if !ok {
            self.banner(BannerKind::Warn, "command", "The station is not running.", true);
        }
    }

    // ------------------------------------------------------------ per frame
    /// Drain station messages, run the watchdog, collect finished file jobs and the tabs'
    /// background work.
    pub fn pump(&mut self, ctx: &egui::Context) {
        let mut msgs = Vec::new();
        if let Some(w) = self.worker.as_mut() {
            while let Some(m) = w.try_recv() {
                msgs.push(m);
            }
        }
        for m in msgs {
            self.on_msg(m);
        }
        self.run_watchdog();
        let mut done = Vec::new();
        self.jobs.retain(|rx| match rx.try_recv() {
            Ok(r) => {
                done.push(r);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                done.push(FileResult { what: "file job", ok: false, text: "error: the job stopped unexpectedly".into() });
                false
            }
        });
        for r in done {
            self.on_file_done(r);
        }
        let callsign = self.cfg.as_ref().map(|c| c.callsign.clone()).unwrap_or_default();
        let acts = self.send.pump(ctx, &callsign);
        self.on_send_actions(acts);
        self.receive.pump(ctx);
        self.settings.pump();
        let rx_dir = self.rx_dir();
        let outs = self.gallery.pump(ctx, &rx_dir);
        self.on_gallery(outs);
    }

    fn on_send_actions(&mut self, acts: Vec<send::SendAction>) {
        for a in acts {
            match a {
                send::SendAction::Cmd(c) => self.command(c),
                send::SendAction::Log(t) => self.log.persist(&t),
                send::SendAction::Warn(t) => self.banner(BannerKind::Warn, "send", &t, true),
            }
        }
    }

    fn on_gallery(&mut self, outs: Vec<gallery::Outcome>) {
        for o in outs {
            match o {
                gallery::Outcome::Log(t) => self.log.persist(&t),
                gallery::Outcome::Warn(t) => {
                    self.log.persist(&t);
                    self.banner(BannerKind::Warn, "gallery", &t, true);
                }
                gallery::Outcome::Open(p) => self.open(&p),
                gallery::Outcome::OpenFolder => {
                    if let Err(e) = open_folder(&self.rx_dir()) {
                        self.banner(BannerKind::Warn, "folder", &e, true);
                    }
                }
            }
        }
    }

    fn open(&mut self, p: &Path) {
        if let Err(e) = open_path(p) {
            self.banner(BannerKind::Warn, "folder", &e, true);
        }
    }

    fn run_watchdog(&mut self) {
        let (Some(w), Some(c)) = (self.worker.as_ref(), self.running_cfg.as_ref()) else { return };
        // the same factory the stop path uses (a fake one in tests)
        let (make, cfg) = (self.rig_factory.clone(), c.clone());
        if self.watchdog.check(w, move || make(&cfg)) {
            self.log.persist("the station thread stopped unexpectedly; sending PTT off through a new rig connection");
            self.snap = Snapshot::default();
            self.banner(
                BannerKind::Error,
                "station-died",
                "The station stopped after an internal error. Sending PTT off to the rig…",
                false,
            );
        }
        if let Some(result) = self.watchdog.take_result() {
            self.log.persist(&result);
            self.banner(BannerKind::Error, "station-died", &result, false);
        }
    }

    fn on_msg(&mut self, m: WorkerMsg) {
        match m {
            WorkerMsg::Snapshot(mut s) => {
                self.monitor.push_rows(&s.spectrum_rows);
                self.waterfall.push_rows(std::mem::take(&mut s.spectrum_rows));
                self.send.on_snapshot(&s);
                self.snap = s;
            }
            WorkerMsg::Event(ev) => self.on_event(ev),
            WorkerMsg::StationOn { rig } => {
                self.clear_banner("station-off");
                self.log.persist(&format!("station on (rig: {rig})"));
            }
            WorkerMsg::StationOff { reason } => {
                self.snap = Snapshot::default();
                self.send.on_snapshot(&self.snap);
                self.waterfall.clear();
                self.monitor.clear();
                let text = format!("Sending and receiving are off: {reason}");
                self.log.persist(&text);
                self.banner(BannerKind::Error, "station-off", &text, false);
            }
            WorkerMsg::SettingsDeferred => self.log.persist("settings saved; they apply when the current transfer ends"),
            WorkerMsg::Unkeyed(Ok(())) | WorkerMsg::NoRig => {}
            WorkerMsg::Unkeyed(Err(e)) => self.log.persist(&format!("the station thread could not un-key: {e}. Check the radio.")),
            WorkerMsg::SettingsApplied(applied) => {
                self.running_cfg = Some(applied);
                self.log.persist("station restarted with the new settings");
            }
            WorkerMsg::CommandFailed { what, error } => {
                self.log.persist(&format!("{what}: {error}"));
                self.banner(BannerKind::Warn, "command", &format!("{}: {error}", capitalise(&what)), true);
            }
            WorkerMsg::FileDone(r) => self.on_file_done(r),
        }
    }

    fn on_event(&mut self, ev: StationEvent) {
        let now = Instant::now();
        let ui_s = (now - self.epoch).as_secs_f64();
        match &ev {
            StationEvent::FrameSeen { profile, snr_db, .. } => {
                self.last_frame_at = Some(now);
                self.monitor.on_frame(profile, *snr_db, &crate::applog::utc_hms(), ui_s);
            }
            StationEvent::RxProgress { from, .. } => {
                self.last_sender = Some((from.clone(), now));
                self.monitor.note_sender(from, ui_s);
            }
            StationEvent::RxImage { from, header, .. } => {
                self.last_sender = Some((from.clone(), now));
                self.monitor.note_sender(from, ui_s);
                let profile = profile_by_id(header.profile_id).map_or("?", |p| p.name);
                let snr = self.snap.last_frame.as_ref().map(|f| format!(" · {:.1} dB", f.snr_db)).unwrap_or_default();
                let hm = crate::applog::utc_hms();
                self.last_rx = Some(format!("{from} · {profile}{snr} · {} UTC", &hm[..5]));
                self.gallery.dirty = true;
            }
            StationEvent::RigProblem { message } => {
                self.banner(BannerKind::Warn, "rig", &format!("Rig: {message}"), true);
            }
            _ => {}
        }
        self.send.on_event(&ev);
        self.receive.on_event(&ev, now);
        if let Some(text) = log::event_text(&ev) {
            self.log.persist(&text);
        }
    }

    fn on_file_done(&mut self, r: FileResult) {
        for line in r.text.lines() {
            self.log.persist(line);
        }
        if r.what == "decode" {
            self.gallery.dirty = true;
        }
        let last = r.text.lines().last().unwrap_or("").to_string();
        let (kind, title) = if r.ok { (BannerKind::Info, "done") } else { (BannerKind::Warn, "failed") };
        self.banner(kind, "file", &format!("{} {title}: {last}", capitalise(r.what)), true);
    }

    // ------------------------------------------------------------ menu
    fn menu(&mut self, a: top_bar::Action, ctx: &egui::Context) {
        use top_bar::Action;
        match a {
            Action::Abort => self.command(Command::Abort),
            Action::ToggleMonitor => {
                self.ui_state.monitor_open = !self.ui_state.monitor_open;
                self.save_ui_state();
            }
            Action::Settings => {
                if self.page == Page::Settings {
                    self.page = Page::Main;
                } else {
                    match (&self.cfg, &self.cfg_error) {
                        (Some(c), _) => self.settings.open(c),
                        // the file was unusable: keep what can be read of it, and say so
                        (None, why) => {
                            let why = why.clone().unwrap_or_else(|| "it could not be used".into());
                            self.settings.open_unreadable(&self.cfg_path, &why)
                        }
                    }
                    self.page = Page::Settings;
                }
            }
            Action::Export => self.export(),
            Action::Decode => self.decode(),
            Action::OpenFolder => {
                if let Err(e) = open_folder(&self.rx_dir()) {
                    self.banner(BannerKind::Warn, "folder", &e, true);
                }
            }
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// Python's File > Export transmission: the picture as a WAV file (16-row strips).
    fn export(&mut self) {
        let Some(cfg) = self.cfg.clone() else {
            self.banner(BannerKind::Warn, "file", "Export needs a working config file (callsign, profile).", true);
            return;
        };
        let Some(image) = rfd::FileDialog::new()
            .set_title("Choose the picture to export")
            .add_filter("Pictures", &["jpg", "jpeg", "png", "bmp"])
            .pick_file()
        else {
            return;
        };
        let Some(mut out) =
            rfd::FileDialog::new().set_title("Save transmission").add_filter("WAV audio", &["wav"]).save_file()
        else {
            return;
        };
        if out.extension().is_none() {
            out.set_extension("wav");
        }
        self.log.persist(&format!("exporting {} to {}…", image.display(), out.display()));
        self.command(Command::SendToFile { image, out, preset: SizePreset::Qvga, quality: 60, profile: cfg.default_profile });
    }

    /// Python's File > Decode audio file: pictures go to the received folder (gallery).
    fn decode(&mut self) {
        let Some(input) = rfd::FileDialog::new()
            .set_title("Decode an audio file")
            .add_filter("Audio", &["wav", "flac"])
            .pick_file()
        else {
            return;
        };
        let (outdir, center) = (self.rx_dir(), self.center_hz());
        self.log.persist(&format!("decoding {}…", input.display()));
        self.jobs.push(spawn_job("hf-decode", move || decode_audio_file(&input, &outdir, center)));
    }

    // ------------------------------------------------------------ window state
    fn note_geometry(&mut self, ctx: &egui::Context) {
        let (outer, inner, minimized) =
            ctx.input(|i| (i.viewport().outer_rect, i.viewport().inner_rect, i.viewport().minimized));
        if minimized == Some(true) {
            return;
        }
        if let (Some(o), Some(i)) = (outer, inner) {
            self.ui_state.window = Some(WindowGeom { x: o.min.x, y: o.min.y, w: i.width(), h: i.height() });
        }
    }

    pub fn save_ui_state(&mut self) {
        if let Err(e) = uistate::save(&self.ui_path, &self.ui_state) {
            self.log.persist(&format!("could not save {}: {e}", self.ui_path.display()));
        }
    }

    /// Stop the station thread (it un-keys and closes the rig and sound card). If its un-key
    /// failed or it did not answer, PTT off goes through a fresh rig of the applied config.
    /// The true outcome goes to desktop.log; `None` when no station was ever started.
    /// Runs once per session: later calls (a repeating panic, then on_exit) return the first
    /// report and never open the rig again.
    fn stop_worker(&mut self) -> Option<StopReport> {
        if let Some(r) = &self.stop_report {
            return r.clone();
        }
        if self.watchdog.fired() {
            // the thread died and the watchdog already sent PTT off through a new rig: do not
            // open the rig a second time, and report what the watchdog found
            self.worker = None;
            let r = match self.watchdog.confirmed() {
                Some(true) => StopReport {
                    ok: true,
                    text: "the station thread had stopped earlier; PTT off was sent through a new rig connection then".into(),
                },
                _ => StopReport {
                    ok: false,
                    text: "the station thread had stopped earlier and PTT off could not be confirmed. UN-KEY THE RADIO BY HAND."
                        .into(),
                },
            };
            self.log.persist(&r.text);
            self.stop_report = Some(Some(r.clone()));
            return Some(r);
        }
        let r = self.running_cfg.clone().map(|cfg| {
            let make = self.rig_factory.clone();
            let r = stop_and_unkey(self.worker.take(), move || make(&cfg), JOIN_WAIT);
            self.log.persist(&r.text);
            r
        });
        self.stop_report = Some(r.clone());
        r
    }

    /// A panic in the window code: stop the station, un-key, and say what really happened.
    fn ui_panicked(&mut self, msg: &str) {
        if self.stop_report.is_some() {
            // already stopped: keep the first banner, do not touch the rig again
            self.log.persist(&format!("internal error in the window again: {msg}"));
            return;
        }
        self.log.persist(&format!("internal error in the window: {msg}; stopping the station"));
        let ptt = match self.stop_worker() {
            Some(r) if r.ok => format!("{}.", capitalise(&r.text)),
            Some(r) => capitalise(&r.text),
            None => "No station was running.".into(),
        };
        self.snap = Snapshot::default();
        self.banner(
            BannerKind::Error,
            "ui-panic",
            &format!("Internal error in the window ({msg}). {ptt} Restart HF DSSTV."),
            false,
        );
    }
    // ------------------------------------------------------------ drawing
    fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.note_geometry(&ctx);
        ctx.request_repaint_after(REPAINT);
        let now = Instant::now();
        let decoding = self.last_frame_at.is_some_and(|t| now - t < DECODING_HOLD);

        let callsign = self.cfg.as_ref().map(|c| c.callsign.clone()).unwrap_or_default();
        let rig = self.cfg.as_ref().map(top_bar::rig_label).unwrap_or_else(|| "no rig".into());
        let terminal = self.snap.session.as_ref().is_some_and(|s| s.state == "DONE" || s.state == "FAILED");
        if terminal {
            self.session_done_at.get_or_insert(now);
        } else {
            self.session_done_at = None;
        }
        let since = self.session_done_at.map(|t| now.duration_since(t).as_secs_f64());
        let chip = crate::connection::connection_chip(self.snap.session.as_ref(), since);
        let bar = egui::Frame::new().fill(theme::BAR).inner_margin(Margin::symmetric(20, 12));
        let action = egui::Panel::top("top_bar")
            .frame(bar)
            .show(ui, |ui| {
                top_bar::show(
                    ui,
                    &top_bar::Model {
                        callsign: &callsign,
                        snap: &self.snap,
                        rig: &rig,
                        decoding,
                        monitor_open: self.ui_state.monitor_open,
                        chip: chip.as_ref(),
                    },
                )
            })
            .inner;
        if let Some(a) = action {
            self.menu(a, &ctx);
        }
        if !self.banners.is_empty() {
            egui::Panel::top("banners")
                .frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin { left: 20, right: 20, top: 10, bottom: 0 }))
                .show_separator_line(false)
                .show(ui, |ui| self.draw_banners(ui));
        }
        egui::Panel::bottom("status_bar")
            .frame(egui::Frame::new().fill(theme::BAR).inner_margin(Margin::symmetric(20, 10)))
            .show(ui, |ui| {
                let cw = self.cfg.as_ref().is_some_and(|c| c.cw_id);
                status::show(ui, &self.snap, cw, self.last_rx.as_deref());
            });
        egui::Panel::bottom("log")
            .frame(egui::Frame::new().fill(theme::BAR))
            .show(ui, |ui| log::show(ui, &self.log, &mut self.log_open));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::BG)).show(ui, |ui| match self.page {
            Page::Main => self.draw_main(ui, now),
            Page::Settings => self.draw_settings(ui),
        });
        if self.ui_state.monitor_open {
            self.draw_monitor(&ctx);
        }
    }

    fn draw_banners(&mut self, ui: &mut egui::Ui) {
        let mut dismiss = None;
        for (i, b) in self.banners.iter().enumerate() {
            let (fg, bg) = match b.kind {
                BannerKind::Error => (theme::TX, theme::TX_BG),
                BannerKind::Warn => (theme::WARN, theme::WARN_BG),
                BannerKind::Info => (theme::ACCENT, theme::CONTROL),
            };
            egui::Frame::new()
                .fill(bg)
                .stroke(Stroke::new(1.0, fg.gamma_multiply(0.5)))
                .corner_radius(CornerRadius::same(theme::R_MEDIUM))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if b.dismissable {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("×").on_hover_text("Dismiss").clicked() {
                                    dismiss = Some(i);
                                }
                                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(&b.text).color(fg)).wrap());
                                });
                            });
                        } else {
                            ui.add(egui::Label::new(RichText::new(&b.text).color(fg)).wrap());
                        }
                    });
                });
            ui.add_space(6.0);
        }
        if let Some(i) = dismiss {
            self.banners.remove(i);
        }
    }

    fn draw_main(&mut self, ui: &mut egui::Ui, now: Instant) {
        // waterfall strip
        egui::Frame::new().inner_margin(Margin { left: 20, right: 20, top: 14, bottom: 0 }).show(ui, |ui| {
            let center = self.center_hz();
            let label = match (&self.last_sender, &self.snap.last_frame) {
                (Some((call, at)), Some(f)) if now - *at < SENDER_LABEL_HOLD => format!("{call} · {:+.1} Hz", f.offset_hz),
                _ => format!("{center:.0} Hz · {:.0} Hz wide", 2.0 * waterfall::PASSBAND_HALF_HZ),
            };
            let off = (!self.snap.station_on).then_some("receiver off");
            self.waterfall.show(ui, center, &label, off);
        });
        // tabs
        egui::Frame::new().inner_margin(Margin { left: 20, right: 20, top: 14, bottom: 0 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for (t, name) in [(Tab::Send, "Send"), (Tab::Receive, "Receive"), (Tab::Gallery, "Gallery")] {
                    if tab_button(ui, name, self.tab == t).clicked() {
                        self.tab = t;
                    }
                }
            });
        });
        let line_y = ui.min_rect().bottom();
        ui.painter().hline(ui.max_rect().x_range(), line_y, Stroke::new(1.0, theme::BORDER));
        let callsign = self.cfg.as_ref().map(|c| c.callsign.clone()).unwrap_or_default();
        egui::Frame::new().fill(theme::SURFACE).inner_margin(Margin::symmetric(20, 16)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            match self.tab {
                Tab::Send => {
                    let acts = self.send.show(ui, &self.snap, &callsign);
                    self.on_send_actions(acts);
                }
                Tab::Receive => {
                    for a in self.receive.show(ui, &self.snap, &self.gallery, now) {
                        match a {
                            receive::ReceiveAction::Cmd(c) => self.command(c),
                            receive::ReceiveAction::OpenGallery => self.tab = Tab::Gallery,
                            receive::ReceiveAction::Open(p) => self.open(&p),
                        }
                    }
                }
                Tab::Gallery => {
                    let outs = self.gallery.show(ui);
                    self.on_gallery(outs);
                }
            }
        });
    }

    fn draw_settings(&mut self, ui: &mut egui::Ui) {
        let cfg_path = self.cfg_path.clone();
        for a in self.settings.show(ui, &self.snap, &cfg_path) {
            match a {
                settings::SettingsAction::Back => self.page = Page::Main,
                settings::SettingsAction::Saved(c) => self.settings_saved(*c),
            }
        }
    }

    fn draw_monitor(&mut self, ctx: &egui::Context) {
        let id = egui::ViewportId::from_hash_of("monitor");
        let builder = egui::ViewportBuilder::default()
            .with_title(monitor::TITLE)
            .with_inner_size([1040.0, 680.0])
            .with_min_inner_size([640.0, 420.0]);
        let mut close = false;
        let center = self.center_hz();
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            ui.ctx().request_repaint_after(REPAINT);
            self.monitor.show(ui, &self.snap, center);
            if ui.ctx().input(|i| i.viewport().close_requested()) {
                close = true;
            }
        });
        if close {
            self.ui_state.monitor_open = false;
            self.save_ui_state();
        }
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn tab_button(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let r = CornerRadius { nw: theme::R_SMALL, ne: theme::R_SMALL, sw: 0, se: 0 };
    let label = if selected {
        RichText::new(text).font(FontId::new(14.0, theme::semibold())).color(theme::TEXT)
    } else {
        RichText::new(text).color(theme::MUTED)
    };
    let b = egui::Button::new(label).min_size(Vec2::new(0.0, 38.0)).corner_radius(r);
    let b = if selected {
        b.fill(theme::SURFACE).stroke(Stroke::new(1.0, theme::BORDER))
    } else {
        b.fill(Color32::TRANSPARENT).stroke(Stroke::NONE)
    };
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::new(18.0, 10.0);
        ui.add(b)
    })
    .inner
}

impl HfApp {
    /// Run one frame's work; a panic must not cross the window system's callback (that would
    /// abort the process without un-keying): catch it, stop the station, show it.
    fn guarded(&mut self, f: impl FnOnce(&mut Self)) {
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| f(self))) {
            self.ui_panicked(&panic_text(&*p));
        }
    }
}

impl eframe::App for HfApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // a panic must not cross the window system's callback (that would abort the process
        // without un-keying): catch it, stop the station, show it
        self.guarded(|s| s.pump(ctx));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.guarded(|s| s.draw(ui));
    }

    fn on_exit(&mut self) {
        // window state first: the stop below can wait on a stuck rig
        self.save_ui_state();
        self.stop_worker(); // outcome logged to desktop.log (the window is closing)
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BG.to_normalized_gamma_f32()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn startup(cfg: Result<StationConfig, String>) -> Startup {
        Startup {
            cfg_path: PathBuf::from("/cfg/config.json"),
            cfg,
            cfg_warnings: vec!["unknown config key 'x' ignored".into()],
            ui_path: PathBuf::from("/cfg/desktop_ui.json"),
            ui_state: UiState::default(),
            log: AppLog::new(None),
            spawn: None,
        }
    }

    #[test]
    fn settings_over_an_unusable_config_say_so_and_keep_its_keys() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.json");
        std::fs::write(&cfg_path, r#"{"tx_level": "loud", "segments_file": "D:/seg.json"}"#).unwrap();
        let mut s = startup(Err("config key 'tx_level': expected float, got str".into()));
        s.cfg_path = cfg_path;
        let mut app = HfApp::new(s, None);
        app.menu(top_bar::Action::Settings, &egui::Context::default());
        assert!(app.settings.unreadable().unwrap().contains("tx_level"));
        assert_eq!(app.settings.form.validate(None).unwrap().segments_file.as_deref(), Some("D:/seg.json"));

        // a usable config opens normally
        let mut app = HfApp::new(startup(Ok(StationConfig::default())), None);
        app.menu(top_bar::Action::Settings, &egui::Context::default());
        assert!(app.settings.unreadable().is_none());
    }

    #[test]
    fn the_monitor_open_state_goes_to_desktop_ui_json_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = startup(Ok(StationConfig::default()));
        s.ui_path = dir.path().join(uistate::FILE_NAME);
        let mut app = HfApp::new(s, None);
        let ctx = egui::Context::default();
        app.menu(top_bar::Action::ToggleMonitor, &ctx);
        assert!(uistate::load(&dir.path().join(uistate::FILE_NAME)).monitor_open);
        app.menu(top_bar::Action::ToggleMonitor, &ctx);
        assert!(!uistate::load(&dir.path().join(uistate::FILE_NAME)).monitor_open);
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from(uistate::FILE_NAME)], "never state.json or config.json");
    }

    #[test]
    fn saved_settings_start_a_station_only_when_none_ran_and_none_was_stopped() {
        use hfstation::ports::{AudioPort, FakeRig, MemoryAudio, WallClock};
        use std::sync::atomic::{AtomicU32, Ordering};
        let spawned = Arc::new(AtomicU32::new(0));
        let make = |n: Arc<AtomicU32>| -> Spawner {
            Box::new(move |c| {
                n.fetch_add(1, Ordering::SeqCst);
                crate::worker::spawn_worker_with(
                    c,
                    |_c: &StationConfig| -> crate::worker::Devices {
                        let audio: Box<dyn AudioPort> = Box::new(MemoryAudio::new(WallClock::new()));
                        Ok((audio, Box::new(FakeRig::new(WallClock::new(), 7_081_000.0, "USB"))))
                    },
                    crate::worker::WorkerOptions { state_path: None },
                )
            })
        };
        let good = StationConfig { callsign: "ZL1ABC".into(), ..Default::default() };

        // the file was unusable at startup: Save starts the station with the new config
        let mut s = startup(Err("bad file".into()));
        s.spawn = Some(make(spawned.clone()));
        let mut app = HfApp::new(s, None);
        assert!(app.banners().iter().any(|b| b.key == "config"));
        app.settings_saved(good.clone());
        assert_eq!(spawned.load(Ordering::SeqCst), 1);
        assert!(app.worker.is_some());
        assert_eq!(app.running_cfg.as_ref(), Some(&good));
        assert!(!app.banners().iter().any(|b| b.key == "config"));
        app.stop_worker();

        // after the session's stop (a window error) Save never starts the station again
        let mut s = startup(Err("bad file".into()));
        s.spawn = Some(make(spawned.clone()));
        let mut app = HfApp::new(s, None);
        app.stop_report = Some(None);
        app.settings_saved(good);
        assert_eq!(spawned.load(Ordering::SeqCst), 1);
        assert!(app.worker.is_none());
        assert!(app.log.last().unwrap().contains("restart"));
    }

    #[test]
    fn a_config_error_is_a_banner_and_the_station_stays_off() {
        let app = HfApp::new(startup(Err("config key 'tx_level': expected float, got str".into())), None);
        let b = &app.banners()[0];
        assert_eq!(b.kind, BannerKind::Error);
        assert!(b.text.contains("expected float") && b.text.contains("off"), "{}", b.text);
        assert!(!b.dismissable);
        assert!(app.worker.is_none());
        assert!(app.log.snapshot().1.iter().any(|l| l.contains("unknown config key")));
    }

    #[test]
    fn station_off_and_on_messages_drive_the_banner() {
        let mut app = HfApp::new(startup(Ok(StationConfig { callsign: "ZL1ABC".into(), ..Default::default() })), None);
        assert!(app.banners().is_empty());
        app.on_msg(WorkerMsg::StationOff { reason: "audio input 'USB' not found".into() });
        assert!(app.banners()[0].text.contains("'USB' not found"));
        app.on_msg(WorkerMsg::StationOn { rig: "vox".into() });
        assert!(app.banners().is_empty());
    }

    #[test]
    fn file_results_reach_the_log_and_the_gallery() {
        let mut app = HfApp::new(startup(Ok(StationConfig::default())), None);
        app.gallery.dirty = false;
        app.on_file_done(FileResult { what: "decode", ok: false, text: "error: could not decode the file (internal error: boom)".into() });
        assert!(app.gallery.dirty);
        assert!(app.banners().iter().any(|b| b.kind == BannerKind::Warn && b.text.starts_with("Decode failed")));
        assert!(app.log.last().unwrap().contains("boom"));
    }

    #[test]
    fn a_repeating_ui_panic_stops_and_unkeys_once() {
        use hfstation::ports::{FakeRig, WallClock};
        use std::sync::atomic::{AtomicU32, Ordering};
        let mut app = HfApp::new(startup(Ok(StationConfig::default())), None);
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        app.rig_factory = Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeRig::new(WallClock::new(), 7_081_000.0, "USB")) as Box<dyn hfstation::ports::Rig>)
        });
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        for _ in 0..5 {
            app.guarded(|_| panic!("boom"));
        }
        std::panic::set_hook(prev);
        app.stop_worker(); // what on_exit does
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the fresh rig must be opened once");
        let b: Vec<_> = app.banners().iter().filter(|b| b.text.contains("Internal error")).collect();
        assert_eq!(b.len(), 1);
        assert!(b[0].text.contains("new rig connection"), "{}", b[0].text);
    }

    #[test]
    fn exit_after_the_watchdog_fired_opens_no_second_rig() {
        use hfstation::ports::{AudioPort, FakeRig, MemoryAudio, WallClock};
        use std::sync::atomic::{AtomicU32, Ordering};
        let good = StationConfig { callsign: "ZL1ABC".into(), ..Default::default() };
        let h = crate::worker::spawn_worker_with(
            good.clone(),
            |_c: &StationConfig| -> crate::worker::Devices {
                let audio: Box<dyn AudioPort> = Box::new(MemoryAudio::new(WallClock::new()));
                Ok((audio, Box::new(FakeRig::new(WallClock::new(), 7_081_000.0, "USB"))))
            },
            crate::worker::WorkerOptions { state_path: None },
        );
        // the thread ends without the handle asking: to the UI it died
        h.tx.send(crate::worker::Command::Shutdown).unwrap();
        let t0 = Instant::now();
        while !h.finished() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut app = HfApp::new(startup(Ok(good)), Some(h));
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        app.rig_factory = Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeRig::new(WallClock::new(), 7_081_000.0, "USB")) as Box<dyn hfstation::ports::Rig>)
        });
        while app.worker.as_ref().is_some_and(|w| !w.died()) {
            std::thread::sleep(Duration::from_millis(5));
        }
        app.run_watchdog(); // fires, through the injected factory
        assert!(app.watchdog.fired());
        let r = app.stop_worker().expect("a report"); // what on_exit does
        assert_eq!(calls.load(Ordering::SeqCst), 1, "exit opened the rig a second time");
        assert!(r.ok, "{}", r.text);
        assert!(!r.text.contains("still running") && !r.text.contains("BY HAND"), "{}", r.text);
    }
}