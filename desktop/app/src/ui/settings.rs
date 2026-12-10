//! The Settings page (Python `ui/settings.py`, laid out as the mockup's Settings artboard):
//! Station, Radio, Audio and Sending defaults.
//!
//! - Every value goes through `config_from_value` (the same validation as config.json) and the
//!   CLI's range checks (`check_cfg`) before anything is written; an invalid form is shown and
//!   nothing is saved. Keys the form does not show are kept from the current config.
//! - "My country is not listed" needs the acknowledgement box ticked (Python's warning text).
//! - Sound devices are stored by name (rulings R10 / R12): a bare device number from the Python
//!   app is refused, and a name that matches more than one device is an error.
//! - Test connection opens a fresh rig from the form (never the station's), reads the dial
//!   frequency and mode, and closes it. It never keys.
//! - Save writes config.json; the window then hands the config to the station thread, which
//!   applies it when no transfer runs.
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, FontId, Margin, RichText, Stroke, Vec2};
use hfaudio::{match_device, DeviceInfo, Kind};
use hfcore::modem::params::PROFILES;
use hfrig::civ;
use hfstation::config::{
    config_from_value, config_to_value, device_spec, save_config, Backend, Country, DeviceSpec, Line, RigConfig,
    StationConfig, PTT_MS_RANGE,
};
use hfstation::ports::Rig;
use hftools::cmd_station::check_cfg;
use serde_json::Value;

use crate::theme;
use crate::ui::top_bar::format_freq;
use crate::worker::Snapshot;

/// Opens a rig for Test connection (`hfrig::make_rig`; a fake in tests).
pub type RigMaker = Arc<dyn Fn(&RigConfig) -> Result<Box<dyn Rig>, String> + Send + Sync>;
/// Lists the sound devices (`hfaudio::list_devices`; a fixed list in tests).
pub type DeviceLister = Arc<dyn Fn() -> Vec<DeviceInfo> + Send + Sync>;

/// Python `SettingsDialog._country_chosen`'s warning (its closing question is the box's label).
pub const NOT_LISTED_WARNING: &str = "This turns OFF the band-plan segment check. The software does not check that \
     your frequency is permitted, and it is not responsible if you transmit outside your permitted band. The check \
     stays off until you change this setting back, and the log records that it is off.";
pub const NOT_LISTED_ACK: &str = "Turn the check off? Yes, I understand";
pub const COUNTRIES: [(Country, &str); 2] = [
    (Country::Nz, "New Zealand (checked band plan)"),
    (Country::NotListed, "My country is not listed (no band-plan check)"),
];
pub const BACKENDS: [(Backend, &str); 6] = [
    (Backend::Pmr171, "PMR-171 (USB CAT)"),
    (Backend::Civ, "Xiegu / Icom CI-V (USB CAT)"),
    (Backend::Hamlib, "Hamlib rigctld"),
    (Backend::Flrig, "flrig"),
    (Backend::Serial, "Serial PTT (RTS/DTR)"),
    (Backend::Vox, "VOX"),
];
pub const BAUDS: [u32; 5] = [9600, 19200, 38400, 57600, 115200];
pub const DEFAULT_DEVICE: &str = "default device";
pub const DEVICE_HELP: &str = "Devices are saved by name. Two devices with the same name cannot be told apart, so \
     neither can be chosen (rename one in the system sound settings). A device number saved by the Python app is \
     not used: choose the device again.";
/// The level meter's range (rms dBFS).
pub const METER_FLOOR_DB: f64 = -60.0;

/// The values on the page. `base` is the config the page was opened with: keys the form does
/// not show (segments file, MMSSTV folder, busy warning, auto-accept) are kept from it.
#[derive(Clone, Debug, PartialEq)]
pub struct Form {
    base: StationConfig,
    pub callsign: String,
    pub country: Country,
    pub not_listed_ack: bool,
    pub rx_dir: String,
    pub cw_id: bool,
    pub cw_wpm: u32,
    pub backend: Backend,
    pub serial_port: String,
    pub serial_line: Line,
    pub serial_invert: bool,
    pub serial_baud: u32,
    /// The radio's CI-V address (backend civ).
    pub civ_addr: u8,
    pub host: String,
    /// 0 = the backend's default port
    pub port: u16,
    pub ptt_lead_ms: u32,
    pub ptt_tail_ms: u32,
    /// "" = the default device
    pub audio_in: String,
    pub audio_out: String,
    pub tx_level: f64,
    pub center_hz: f64,
    pub default_profile: String,
    pub redundancy: f64,
}

impl Form {
    pub fn from_config(c: &StationConfig) -> Self {
        Form {
            base: c.clone(),
            callsign: c.callsign.clone(),
            country: c.country,
            not_listed_ack: c.not_listed_ack,
            rx_dir: c.rx_dir.clone(),
            cw_id: c.cw_id,
            cw_wpm: c.cw_wpm,
            backend: c.rig.backend,
            serial_port: c.rig.serial_port.clone(),
            serial_line: c.rig.serial_line,
            serial_invert: c.rig.serial_invert,
            serial_baud: c.rig.serial_baud,
            civ_addr: c.rig.civ_addr,
            host: c.rig.host.clone(),
            port: c.rig.port.unwrap_or(0),
            ptt_lead_ms: c.ptt_lead_ms,
            ptt_tail_ms: c.ptt_tail_ms,
            audio_in: c.audio_in.clone().unwrap_or_default(),
            audio_out: c.audio_out.clone().unwrap_or_default(),
            tx_level: c.tx_level,
            center_hz: c.center_hz,
            default_profile: c.default_profile.clone(),
            redundancy: c.redundancy,
        }
    }

    /// Python: choosing a listed country again drops the acknowledgement.
    pub fn choose_country(&mut self, c: Country) {
        if c != self.country {
            self.not_listed_ack = false;
        }
        self.country = c;
    }

    /// The form as config.json would hold it (Python `SettingsDialog._data`).
    pub fn to_value(&self) -> Value {
        let mut v = config_to_value(&self.base);
        let opt = |s: &str| {
            let t = s.trim();
            if t.is_empty() || t == DEFAULT_DEVICE {
                Value::Null
            } else {
                Value::String(t.to_string())
            }
        };
        let num = |f: f64| serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number);
        if let Value::Object(m) = &mut v {
            m.insert("callsign".into(), self.callsign.trim().into());
            m.insert("country".into(), self.country.as_str().into());
            m.insert("not_listed_ack".into(), self.not_listed_ack.into());
            m.insert("rx_dir".into(), self.rx_dir.trim().into());
            m.insert("cw_id".into(), self.cw_id.into());
            m.insert("cw_wpm".into(), self.cw_wpm.into());
            m.insert("ptt_lead_ms".into(), self.ptt_lead_ms.into());
            m.insert("ptt_tail_ms".into(), self.ptt_tail_ms.into());
            m.insert("audio_in".into(), opt(&self.audio_in));
            m.insert("audio_out".into(), opt(&self.audio_out));
            m.insert("tx_level".into(), num(self.tx_level));
            m.insert("center_hz".into(), num(self.center_hz));
            m.insert("default_profile".into(), self.default_profile.clone().into());
            m.insert("redundancy".into(), num(self.redundancy));
            if let Some(Value::Object(r)) = m.get_mut("rig") {
                let host = self.host.trim();
                r.insert("backend".into(), self.backend.as_str().into());
                r.insert("host".into(), if host.is_empty() { "127.0.0.1" } else { host }.into());
                r.insert("port".into(), if self.port == 0 { Value::Null } else { self.port.into() });
                r.insert("serial_port".into(), self.serial_port.trim().into());
                r.insert("serial_line".into(), self.serial_line.as_str().into());
                r.insert("serial_invert".into(), self.serial_invert.into());
                r.insert("serial_baud".into(), self.serial_baud.into());
                // only the CI-V backend keeps an address in the file (as config_to_value does)
                if self.backend == Backend::Civ {
                    r.insert("civ_addr".into(), self.civ_addr.into());
                } else {
                    r.remove("civ_addr");
                }
            }
        }
        v
    }

    /// The config the form gives, or why it cannot be saved: `config_from_value`, the range
    /// checks, then the sound devices (`devices`: the current list, `None` while unknown).
    pub fn validate(&self, devices: Option<&[DeviceInfo]>) -> Result<StationConfig, String> {
        let (cfg, _unknown_keys) = config_from_value(&self.to_value())?;
        check_cfg(&cfg)?;
        for (value, kind) in [(&cfg.audio_in, Kind::Input), (&cfg.audio_out, Kind::Output)] {
            device_problem(value.as_deref().unwrap_or(""), devices, kind)?;
        }
        Ok(cfg)
    }

    /// The form's rig settings (Test connection opens exactly these).
    pub fn rig(&self) -> RigConfig {
        RigConfig {
            backend: self.backend,
            host: if self.host.trim().is_empty() { "127.0.0.1".into() } else { self.host.trim().into() },
            port: (self.port != 0).then_some(self.port),
            serial_port: self.serial_port.trim().into(),
            serial_line: self.serial_line,
            serial_invert: self.serial_invert,
            serial_baud: self.serial_baud,
            civ_addr: self.civ_addr,
        }
    }

    /// Choose a CI-V radio preset: its default address and baud rate.
    pub fn choose_civ_radio(&mut self, addr: u8, baud: u32) {
        self.civ_addr = addr;
        self.serial_baud = baud;
    }
}

/// What can still be used of a config file the app refused: the JSON's top-level keys are added
/// one at a time and each is kept only if `config_from_value` still accepts the whole, so a valid
/// `segments_file`, `mmsstv_dir`, `busy_warn_s`, `auto_accept` (or any other key) survives a bad
/// neighbour. Defaults for the rest. A file that is not a JSON object gives the defaults.
pub fn salvage_config(text: &str) -> StationConfig {
    let Ok(Value::Object(raw)) = serde_json::from_str::<Value>(text) else {
        return StationConfig::default();
    };
    let mut kept = serde_json::Map::new();
    for (k, v) in raw {
        kept.insert(k.clone(), v);
        if config_from_value(&Value::Object(kept.clone())).is_err() {
            kept.remove(&k);
        }
    }
    config_from_value(&Value::Object(kept)).map(|(c, _)| c).unwrap_or_default()
}

/// Can the station use this device setting? `Err`: it must not be saved (a bare device number,
/// R10; a name matching more than one device, R12). `Ok(Some(note))`: saved, but the device is
/// not connected now (sending stays off until it is). `devices` is `None` while unknown.
pub fn device_problem(value: &str, devices: Option<&[DeviceInfo]>, kind: Kind) -> Result<Option<String>, String> {
    let spec = device_spec(value);
    match (&spec, devices) {
        // R10: refused whether or not the list is known (the station refuses it too)
        (DeviceSpec::Index(_), _) => match_device(Some(&spec), &[], kind).map(|_| None).map_err(|e| e.to_string()),
        (DeviceSpec::Name(_), None) => Ok(None),
        (DeviceSpec::Name(_), Some(list)) => match match_device(Some(&spec), list, kind) {
            Ok(_) => Ok(None),
            // R12: an ambiguous name is an error, never the first match
            Err(e) if e.0.contains("more than one device") => Err(e.0),
            Err(e) => Ok(Some(format!("{e}. Not connected now: sending and receiving stay off until it is."))),
        },
    }
}

/// Validate the form and write config.json at `path` (atomically). Nothing is written when the
/// form is invalid. Returns the saved config and notes for the operator.
pub fn save(form: &Form, devices: Option<&[DeviceInfo]>, path: &Path) -> Result<(StationConfig, Vec<String>), String> {
    let cfg = form.validate(devices)?;
    // what is written must read back as the same config (never a file the app would refuse)
    match config_from_value(&config_to_value(&cfg)) {
        Ok((back, _)) if back == cfg => {}
        _ => return Err("internal error: the settings would not read back the same; nothing was saved".into()),
    }
    save_config(&cfg, Some(path)).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    let notes = [(&cfg.audio_in, Kind::Input), (&cfg.audio_out, Kind::Output)]
        .into_iter()
        .filter_map(|(v, k)| device_problem(v.as_deref().unwrap_or(""), devices, k).ok().flatten())
        .collect();
    Ok((cfg, notes))
}

/// Open a fresh rig with `rig`, read the dial frequency and mode, close it. Never keys: this
/// makes no `ptt(true)` call (the serial and PMR-171 backends send PTT off on open and close).
pub fn test_connection(rig: &RigConfig, make: &RigMaker) -> Result<String, String> {
    let mut r = make(rig).map_err(|e| format!("could not open the rig: {e}"))?;
    let freq = r.get_freq();
    let mode = if freq.is_ok() { r.get_mode() } else { Ok(None) };
    r.close();
    let name = rig.backend.as_str();
    let freq = freq.map_err(|e| format!("{name}: reading the frequency failed: {e}"))?;
    let mode = mode.map_err(|e| format!("{name}: reading the mode failed: {e}"))?;
    Ok(match (freq.filter(|f| f.is_finite()), mode) {
        (None, None) => format!("Opened {name}: this rig control gives no frequency or mode readout."),
        (f, m) => format!(
            "Connected to {name}: {} · {}",
            f.map_or("no frequency".into(), format_freq),
            m.unwrap_or_else(|| "no mode".into())
        ),
    })
}

// ---------------------------------------------------------------- the page
pub enum SettingsAction {
    Back,
    /// config.json was written with this config: apply it.
    Saved(Box<StationConfig>),
}

/// A background job's result (`Err`: it panicked).
type Job<T> = Receiver<Result<T, String>>;

enum DeviceList {
    Unknown,
    Loading(Job<Vec<DeviceInfo>>),
    Ready(Vec<DeviceInfo>),
}

pub struct SettingsPage {
    pub form: Form,
    devices: DeviceList,
    lister: DeviceLister,
    /// Test connection's rig (the real `hfrig::make_rig`; a fake in tests)
    pub rig_maker: RigMaker,
    test: Option<Job<Result<String, String>>>,
    test_result: Option<Result<String, String>>,
    /// why the last Save was refused
    error: Option<String>,
    /// what the last Save did
    notice: Vec<String>,
    read_text: Option<String>,
    /// The config file could not be used: the form holds what could be read of it plus
    /// defaults, and Save needs `replace_ok` (the operator agrees to replace the file).
    unreadable: Option<String>,
    replace_ok: bool,
}

/// The header note while the config file could not be used.
pub const UNREADABLE_NOTE: &str = "config.json could not be read: showing defaults, with the values that could be \
     read from the file kept. Save will replace the file.";
pub const REPLACE_ACK: &str = "Replace the unreadable config.json when I save";

impl Default for SettingsPage {
    fn default() -> Self {
        SettingsPage::new(
            Arc::new(hfaudio::list_devices),
            Arc::new(|c: &RigConfig| hfrig::make_rig(c).map_err(|e| e.to_string())),
        )
    }
}

/// Run `f` on a named thread (a panic becomes an error); `None` if it could not start.
fn spawn_named<T: Send + 'static>(name: &str, f: impl FnOnce() -> T + Send + 'static) -> Option<Job<T>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| "an internal error stopped it".to_string());
            let _ = tx.send(r);
        })
        .ok()
        .map(|_| rx)
}

impl SettingsPage {
    pub fn new(lister: DeviceLister, rig_maker: RigMaker) -> Self {
        SettingsPage {
            form: Form::from_config(&StationConfig::default()),
            devices: DeviceList::Unknown,
            lister,
            rig_maker,
            test: None,
            test_result: None,
            error: None,
            notice: Vec::new(),
            read_text: None,
            unreadable: None,
            replace_ok: false,
        }
    }

    /// Show the page for a config file the app could not use (`why`): the form starts from
    /// what can still be read of `path` (see [`salvage_config`]), and Save asks first.
    pub fn open_unreadable(&mut self, path: &Path, why: &str) {
        let cfg = std::fs::read_to_string(path).map(|t| salvage_config(&t)).unwrap_or_default();
        self.open(&cfg);
        self.unreadable = Some(why.to_string());
    }

    /// Show the page with `cfg` (edits not saved before are dropped) and list the sound devices
    /// again in the background.
    pub fn open(&mut self, cfg: &StationConfig) {
        self.unreadable = None;
        self.replace_ok = false;
        self.form = Form::from_config(cfg);
        self.error = None;
        self.notice.clear();
        self.test_result = None;
        self.read_text = None;
        let lister = self.lister.clone();
        self.devices = spawn_named("hf-devices", move || lister()).map_or(DeviceList::Unknown, DeviceList::Loading);
    }

    fn device_list(&self) -> Option<&[DeviceInfo]> {
        match &self.devices {
            DeviceList::Ready(v) => Some(v),
            _ => None,
        }
    }

    /// Collect background results (device list, Test connection).
    pub fn pump(&mut self) {
        if let DeviceList::Loading(rx) = &self.devices {
            match rx.try_recv() {
                Ok(Ok(v)) => self.devices = DeviceList::Ready(v),
                Err(TryRecvError::Empty) => {}
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => self.devices = DeviceList::Unknown,
            }
        }
        if let Some(rx) = &self.test {
            match rx.try_recv() {
                Ok(r) => {
                    self.test_result = Some(r.and_then(|r| r));
                    self.test = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.test_result = Some(Err("the test stopped unexpectedly".into()));
                    self.test = None;
                }
            }
        }
    }

    pub fn testing(&self) -> bool {
        self.test.is_some()
    }

    pub fn test_result(&self) -> Option<&Result<String, String>> {
        self.test_result.as_ref()
    }

    /// Run Test connection on its own thread with the form's rig settings.
    pub fn start_test(&mut self) {
        if self.test.is_some() {
            return;
        }
        let (rig, make) = (self.form.rig(), self.rig_maker.clone());
        self.test_result = None;
        match spawn_named("hf-rig-test", move || test_connection(&rig, &make)) {
            Some(rx) => self.test = Some(rx),
            None => self.test_result = Some(Err("could not start the test".into())),
        }
    }

    /// Save to `path`: `Some(config)` when written; otherwise the reason is shown on the page.
    pub fn try_save(&mut self, path: &Path) -> Option<StationConfig> {
        if self.unreadable.is_some() && !self.replace_ok {
            self.error = Some(format!("{} is not readable; tick \"{REPLACE_ACK}\" to replace it", path.display()));
            self.notice.clear();
            return None;
        }
        let devices = self.device_list().map(<[DeviceInfo]>::to_vec);
        match save(&self.form, devices.as_deref(), path) {
            Ok((cfg, notes)) => {
                self.error = None;
                self.notice = std::iter::once(format!("Saved to {}.", path.display())).chain(notes).collect();
                self.form = Form::from_config(&cfg);
                self.unreadable = None; // the file now holds a valid config
                self.replace_ok = false;
                Some(cfg)
            }
            Err(e) => {
                self.error = Some(e);
                self.notice.clear();
                None
            }
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Why the config file is unusable, while the page shows defaults for it.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    /// The operator agrees to replace the unreadable file (the page's box).
    pub fn set_replace_ok(&mut self, on: bool) {
        self.replace_ok = on;
    }

    // ------------------------------------------------------------ drawing
    pub fn show(&mut self, ui: &mut egui::Ui, snap: &Snapshot, cfg_path: &Path) -> Vec<SettingsAction> {
        let mut out = Vec::new();
        egui::Frame::new().fill(theme::BAR).inner_margin(Margin::symmetric(20, 12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if ui.add(egui::Button::new("‹ Back").min_size(Vec2::new(0.0, 36.0))).on_hover_text("Leave without saving").clicked() {
                    out.push(SettingsAction::Back);
                }
                ui.label(RichText::new("Settings").font(FontId::new(17.0, theme::bold())));
                // Save first (right-aligned), so a long path is cut rather than hiding it
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let save = egui::Button::new(RichText::new("Save").color(theme::ON_ACCENT).font(FontId::new(14.0, theme::bold())))
                        .fill(theme::ACCENT)
                        .corner_radius(CornerRadius::same(theme::R_MEDIUM))
                        .min_size(Vec2::new(90.0, 40.0));
                    if ui.add(save).on_hover_text("Write config.json; the station applies it when no transfer runs").clicked() {
                        if let Some(cfg) = self.try_save(cfg_path) {
                            out.push(SettingsAction::Saved(Box::new(cfg)));
                        }
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let path = cfg_path.display().to_string();
                        let text = match &self.unreadable {
                            None => RichText::new(format!("read from your existing desktop settings file: {path}")).color(theme::MUTED),
                            Some(_) => RichText::new(UNREADABLE_NOTE).color(theme::WARN),
                        };
                        ui.add(egui::Label::new(text.size(12.0)).truncate()).on_hover_text(path);
                    });
                });
            });
        });
        egui::Frame::new().fill(theme::SURFACE).inner_margin(Margin::same(20)).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                if let Some(why) = &self.unreadable {
                    egui::Frame::new()
                        .fill(theme::WARN_BG)
                        .stroke(Stroke::new(1.0, theme::WARN.gamma_multiply(0.5)))
                        .corner_radius(CornerRadius::same(theme::R_MEDIUM))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let text = format!("{UNREADABLE_NOTE} ({}: {why})", cfg_path.display());
                            ui.add(egui::Label::new(RichText::new(text).color(theme::WARN)).wrap());
                            ui.checkbox(&mut self.replace_ok, REPLACE_ACK);
                        });
                    ui.add_space(10.0);
                }
                if let Some(e) = &self.error {
                    note(ui, &format!("Not saved: {e}"), theme::TX, theme::TX_BG);
                    ui.add_space(10.0);
                }
                for n in &self.notice {
                    note(ui, n, theme::ACCENT, theme::CONTROL);
                    ui.add_space(6.0);
                }
                // two columns (the mockup's grid), one when narrow
                if ui.available_width() >= 2.0 * 340.0 + 16.0 {
                    ui.columns(2, |c| {
                        let (left, right) = c.split_at_mut(1);
                        let (left, right) = (&mut left[0], &mut right[0]);
                        section(left, "Station", |ui| self.station(ui));
                        left.add_space(16.0);
                        section(left, "Audio", |ui| self.audio(ui, snap));
                        section(right, "Radio", |ui| self.radio(ui, snap));
                        right.add_space(16.0);
                        section(right, "Sending defaults", |ui| self.sending(ui));
                    });
                } else {
                    section(ui, "Station", |ui| self.station(ui));
                    ui.add_space(16.0);
                    section(ui, "Radio", |ui| self.radio(ui, snap));
                    ui.add_space(16.0);
                    section(ui, "Audio", |ui| self.audio(ui, snap));
                    ui.add_space(16.0);
                    section(ui, "Sending defaults", |ui| self.sending(ui));
                }
            });
        });
        out
    }

    fn station(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        field(ui, "Callsign", |ui| {
            ui.add(egui::TextEdit::singleline(&mut self.form.callsign).desired_width(w));
        });
        field(ui, "Band-plan country", |ui| {
            let now = COUNTRIES.iter().find(|(c, _)| *c == self.form.country).map_or("?", |(_, l)| l);
            let mut chosen = self.form.country;
            egui::ComboBox::from_id_salt("set-country").width(w).selected_text(now).show_ui(ui, |ui| {
                for (c, label) in COUNTRIES {
                    ui.selectable_value(&mut chosen, c, label);
                }
            });
            self.form.choose_country(chosen);
        });
        if self.form.country == Country::NotListed {
            egui::Frame::new()
                .fill(theme::WARN_BG)
                .stroke(Stroke::new(1.0, theme::WARN.gamma_multiply(0.5)))
                .corner_radius(CornerRadius::same(theme::R_MEDIUM))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(NOT_LISTED_WARNING).color(theme::WARN)).wrap());
                    ui.checkbox(&mut self.form.not_listed_ack, NOT_LISTED_ACK);
                });
        }
        field(ui, "Received pictures folder", |ui| {
            ui.add(egui::TextEdit::singleline(&mut self.form.rx_dir).hint_text("default: ~/HF_DSSTV/received").desired_width(w));
        });
        ui.checkbox(&mut self.form.cw_id, "Send CW identification at the end of each over");
        ui.horizontal(|ui| {
            ui.label(RichText::new("CW speed").color(theme::MUTED));
            ui.add(egui::DragValue::new(&mut self.form.cw_wpm).range(5..=60));
            ui.label(RichText::new("WPM").color(theme::MUTED));
        });
    }

    fn radio(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let w = ui.available_width();
        field(ui, "Rig control", |ui| {
            let now = BACKENDS.iter().find(|(b, _)| *b == self.form.backend).map_or("?", |(_, l)| l);
            egui::ComboBox::from_id_salt("set-backend").width(w).selected_text(now).show_ui(ui, |ui| {
                for (b, label) in BACKENDS {
                    ui.selectable_value(&mut self.form.backend, b, label);
                }
            });
        });
        let b = self.form.backend;
        let serial = matches!(b, Backend::Serial | Backend::Pmr171 | Backend::Civ);
        let cat = matches!(b, Backend::Pmr171 | Backend::Civ);
        let net = matches!(b, Backend::Hamlib | Backend::Flrig);
        let col = ((w - 12.0) / 2.0).max(120.0);
        // the widgets' own frame margins come on top of their width
        let half = col - 16.0;
        egui::Grid::new("set-radio").num_columns(2).spacing(Vec2::new(12.0, 10.0)).min_col_width(col).max_col_width(col).show(ui, |ui| {
            ui.add_enabled_ui(serial, |ui| {
                field(ui, "Serial port", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.form.serial_port).hint_text("e.g. COM5").desired_width(half))
                        .on_hover_text(
                            "serial: the PTT port (e.g. the Digirig's COM port). pmr171 / CI-V: the radio's own USB COM                              port (the X6100 makes two: use the first) or the CI-V cable's port.",
                        );
                });
            });
            ui.add_enabled_ui(cat, |ui| {
                field(ui, "CAT baud", |ui| {
                    egui::ComboBox::from_id_salt("set-baud")
                        .width(half)
                        .selected_text(self.form.serial_baud.to_string())
                        .show_ui(ui, |ui| {
                            let mut list = BAUDS.to_vec();
                            if !list.contains(&self.form.serial_baud) {
                                list.push(self.form.serial_baud); // keep a custom config value
                            }
                            for baud in list {
                                ui.selectable_value(&mut self.form.serial_baud, baud, baud.to_string());
                            }
                        })
                        .response
                        .on_hover_text("CAT baud rate (pmr171 and CI-V). Must match the radio's CI-V baud setting; Xiegu: 19200.");
                });
            });
            ui.end_row();
            ui.add_enabled_ui(b == Backend::Civ, |ui| {
                field(ui, "CI-V radio", |ui| {
                    let now = civ::radio_label(self.form.civ_addr).unwrap_or("Other (set the address)");
                    egui::ComboBox::from_id_salt("set-civ-radio").width(half).selected_text(now).show_ui(ui, |ui| {
                        for (label, addr, baud) in civ::RADIOS {
                            if ui.selectable_label(self.form.civ_addr == addr, label).clicked() {
                                self.form.choose_civ_radio(addr, baud);
                            }
                        }
                    });
                });
            });
            ui.add_enabled_ui(b == Backend::Civ, |ui| {
                field(ui, "CI-V address", |ui| {
                    ui.add(egui::DragValue::new(&mut self.form.civ_addr).range(0x01..=0xDF).hexadecimal(2, false, true).suffix("h"))
                        .on_hover_text("The radio's CI-V address, in hex (its CI-V menu). Xiegu X6100/X6200: A4, G90: 88, X5105/X108G: 70.");
                });
            });
            ui.end_row();
            ui.add_enabled_ui(b == Backend::Serial, |ui| {
                field(ui, "PTT line", |ui| {
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut self.form.serial_line, Line::Rts, "RTS");
                        ui.radio_value(&mut self.form.serial_line, Line::Dtr, "DTR");
                        ui.checkbox(&mut self.form.serial_invert, "Invert");
                    });
                });
            });
            ui.label("");
            ui.end_row();
            ui.add_enabled_ui(net, |ui| {
                field(ui, "Rig host (rigctld / flrig)", |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.form.host).desired_width(half));
                });
            });
            ui.add_enabled_ui(net, |ui| {
                field(ui, "Rig port", |ui| {
                    ui.add(
                        egui::DragValue::new(&mut self.form.port)
                            .range(0..=65535)
                            .custom_formatter(|v, _| if v == 0.0 { "default".into() } else { format!("{v:.0}") }),
                    );
                });
            });
            ui.end_row();
            field(ui, "PTT lead (ms)", |ui| {
                ui.add(egui::DragValue::new(&mut self.form.ptt_lead_ms).range(PTT_MS_RANGE).speed(5.0));
            });
            field(ui, "PTT tail (ms)", |ui| {
                ui.add(egui::DragValue::new(&mut self.form.ptt_tail_ms).range(PTT_MS_RANGE).speed(5.0));
            });
            ui.end_row();
        });
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let busy = snap.keyed || snap.transmitting || snap.session_active || snap.ptt_stuck;
            let label = if self.testing() { "Testing…" } else { "Test connection" };
            let r = ui
                .add_enabled(!self.testing() && !busy, egui::Button::new(label).min_size(Vec2::new(0.0, 40.0)))
                .on_hover_text("Opens the rig with the settings above, reads the frequency and mode, and closes it. Never keys.")
                .on_disabled_hover_text("Not while a transfer runs.");
            if r.clicked() {
                self.start_test();
            }
            if ui
                .add(egui::Button::new("Read mode / frequency").min_size(Vec2::new(0.0, 40.0)))
                .on_hover_text("What the running station last read from its rig (every 5 s while idle)")
                .clicked()
            {
                self.read_text = Some(station_readout(snap));
            }
        });
        match &self.test_result {
            Some(Ok(t)) => {
                ui.label(RichText::new(t).color(theme::RX_TEXT));
            }
            Some(Err(e)) => {
                let hint = if snap.station_on && serial {
                    " If the station has this port open, it cannot be opened a second time: Read mode / frequency shows what the station reads."
                } else {
                    ""
                };
                ui.add(egui::Label::new(RichText::new(format!("Test failed: {e}.{hint}")).color(theme::TX)).wrap());
            }
            None => {}
        }
        if let Some(t) = &self.read_text {
            ui.label(RichText::new(t).color(theme::TEXT));
        }
        ui.label(RichText::new("Test connection never keys the radio.").size(12.0).color(theme::MUTED));
    }

    fn audio(&mut self, ui: &mut egui::Ui, snap: &Snapshot) {
        let devices = self.device_list().map(<[DeviceInfo]>::to_vec);
        let loading = matches!(self.devices, DeviceList::Loading(_));
        device_field(ui, "Audio in", "set-in", &mut self.form.audio_in, devices.as_deref(), loading, Kind::Input);
        level_meter(ui, snap);
        device_field(ui, "Audio out", "set-out", &mut self.form.audio_out, devices.as_deref(), loading, Kind::Output);
        ui.add(egui::Label::new(RichText::new(DEVICE_HELP).size(12.0).color(theme::MUTED)).wrap());
        let w = ui.available_width();
        field(ui, &format!("TX level {:.0} %", self.form.tx_level * 100.0), |ui| {
            ui.spacing_mut().slider_width = w - 10.0;
            ui.add(egui::Slider::new(&mut self.form.tx_level, 0.01..=1.0).step_by(0.01).show_value(false));
        });
        field(ui, "Audio centre (Hz)", |ui| {
            ui.add(egui::DragValue::new(&mut self.form.center_hz).range(300.0..=2700.0).speed(1.0).max_decimals(0));
        });
    }

    fn sending(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width();
        field(ui, "Default profile", |ui| {
            egui::ComboBox::from_id_salt("set-profile").width(w).selected_text(self.form.default_profile.clone()).show_ui(ui, |ui| {
                for p in PROFILES.iter() {
                    ui.selectable_value(&mut self.form.default_profile, p.name.to_string(), p.name);
                }
            });
        });
        field(ui, &format!("Broadcast redundancy {:.0} %", self.form.redundancy * 100.0), |ui| {
            ui.spacing_mut().slider_width = w - 10.0;
            ui.add(egui::Slider::new(&mut self.form.redundancy, 0.0..=1.0).step_by(0.01).show_value(false));
        });
        ui.checkbox(&mut self.form.base.auto_accept, "Accept incoming calls automatically (connected mode)")
            .on_hover_text("Off: an incoming call waits for you to press Accept or Decline on the Receive tab.");
    }
}

/// "Read mode / frequency": the running station's last rig readout.
pub fn station_readout(snap: &Snapshot) -> String {
    if !snap.station_on {
        return "The station is off: no readout.".into();
    }
    match (snap.freq_hz, snap.mode.as_deref()) {
        (Some(f), Some(m)) => format!("Station reads {} · {m}", format_freq(f)),
        (Some(f), None) => format!("Station reads {} · no mode readout", format_freq(f)),
        (None, Some(m)) => format!("Station reads no frequency · {m}"),
        (None, None) if !snap.rig_ok => "The station's rig gives no readout (check the rig connection).".into(),
        (None, None) => "This rig control gives no frequency or mode readout.".into(),
    }
}

/// 0..1 position of a level on the meter (`METER_FLOOR_DB` .. 0 dBFS).
pub fn meter_fraction(db: Option<f64>) -> f32 {
    db.filter(|d| d.is_finite()).map_or(0.0, |d| ((d - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0) as f32)
}

fn level_meter(ui: &mut egui::Ui, snap: &Snapshot) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 10.0), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(theme::R_PILL), theme::BORDER);
    let f = meter_fraction(snap.input_level_db);
    if f > 0.0 {
        let mut bar = rect;
        bar.set_width(rect.width() * f);
        let colour = if f > 0.85 { theme::WARN } else { theme::RX };
        p.rect_filled(bar, CornerRadius::same(theme::R_PILL), colour);
    }
    let text = match (snap.station_on, snap.input_level_db) {
        (false, _) => "Input level: the station is off".to_string(),
        (true, Some(d)) if d.is_finite() && d > -200.0 => format!("Input level {d:.0} dBFS"),
        (true, _) => "Input level: silence".to_string(),
    };
    ui.label(RichText::new(text).size(12.0).color(theme::MUTED));
}

/// Unique device names of `kind`, with how many devices share each name.
pub fn device_names(devices: &[DeviceInfo], kind: Kind) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for d in devices {
        let ch = match kind {
            Kind::Input => d.inputs,
            Kind::Output => d.outputs,
        };
        if ch == 0 {
            continue;
        }
        match out.iter_mut().find(|(n, _)| n.trim().eq_ignore_ascii_case(d.name.trim())) {
            Some((_, k)) => *k += 1,
            None => out.push((d.name.clone(), 1)),
        }
    }
    out
}

fn device_field(
    ui: &mut egui::Ui,
    label: &str,
    id: &str,
    value: &mut String,
    devices: Option<&[DeviceInfo]>,
    loading: bool,
    kind: Kind,
) {
    field(ui, label, |ui| {
        // the chooser first (right-aligned), then the text field takes what is left (one row high)
        let row = Vec2::new(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            egui::ComboBox::from_id_salt(id).width(24.0).selected_text("").show_ui(ui, |ui| {
                if ui.selectable_label(value.trim().is_empty(), DEFAULT_DEVICE).clicked() {
                    value.clear();
                }
                match devices {
                    Some(list) => {
                        for (name, n) in device_names(list, kind) {
                            if n > 1 {
                                ui.add_enabled(false, egui::Button::selectable(false, format!("{name} ({n} devices share this name: cannot be chosen)")));
                            } else if ui.selectable_label(value.trim() == name.trim(), &name).clicked() {
                                *value = name;
                            }
                        }
                    }
                    None => {
                        ui.label(RichText::new(if loading { "listing devices…" } else { "devices unknown" }).color(theme::MUTED));
                    }
                }
            });
            ui.add(egui::TextEdit::singleline(value).hint_text(DEFAULT_DEVICE).desired_width(f32::INFINITY));
        });
    });
    let (text, colour) = match device_problem(value, devices, kind) {
        Err(e) => (e, theme::TX),
        Ok(Some(n)) => (n, theme::WARN),
        Ok(None) => return,
    };
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(colour)).wrap());
}

fn note(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, fg.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(theme::R_MEDIUM))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).color(fg)).wrap());
        });
}

fn section(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(CornerRadius::same(theme::R_LARGE))
        .inner_margin(Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 12.0;
            ui.label(RichText::new(title).font(FontId::new(15.0, theme::semibold())));
            add(ui);
        });
}

fn field(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(RichText::new(label).size(12.0).color(theme::MUTED));
        add(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use hfstation::ports::{FakeRig, RigCall, WallClock};
    use std::time::{Duration, Instant};

    fn dev(index: usize, name: &str, inputs: u16, outputs: u16) -> DeviceInfo {
        DeviceInfo { index, name: name.into(), inputs, outputs, default_rate: 48000 }
    }

    fn base() -> StationConfig {
        let (c, _) = config_from_value(&serde_json::json!({
            "callsign": "ZL1ABC",
            "audio_in": "Line 1 (Virtual Audio Cable)",
            "audio_out": "Line 1 (Virtual Audio Cable)",
            "busy_warn_s": 120.0,
            "segments_file": "seg.json",
            "rig": {"backend": "vox"}
        }))
        .unwrap();
        c
    }

    #[test]
    fn a_civ_radio_round_trips_and_its_address_is_only_saved_for_civ() {
        let mut f = Form::from_config(&base());
        f.backend = Backend::Civ;
        f.serial_port = "COM9".into();
        f.choose_civ_radio(0x88, 19200); // G90
        let v = f.to_value();
        assert_eq!(v["rig"]["civ_addr"], 0x88);
        let cfg = f.validate(None).unwrap();
        assert_eq!((cfg.rig.backend, cfg.rig.civ_addr, cfg.rig.serial_baud), (Backend::Civ, 0x88, 19200));
        assert_eq!(f.rig(), cfg.rig);
        assert_eq!(Form::from_config(&cfg), Form { base: cfg.clone(), ..f.clone() });

        // another backend: the key goes, as in a file the Python app wrote
        f.backend = Backend::Pmr171;
        assert!(f.to_value()["rig"].get("civ_addr").is_none());
    }

    #[test]
    fn the_form_round_trips_through_config_from_value() {
        // unchanged: the same config back (keys the form does not show are kept)
        let c = base();
        assert_eq!(Form::from_config(&c).validate(None).unwrap(), c);

        // every field edited: config_from_value gives exactly the form's values
        let mut f = Form::from_config(&c);
        f.callsign = " zl2xyz ".into();
        f.choose_country(Country::NotListed);
        f.not_listed_ack = true;
        f.rx_dir = " D:/pics ".into();
        f.cw_id = true;
        f.cw_wpm = 25;
        f.backend = Backend::Pmr171;
        f.serial_port = "COM7".into();
        f.serial_line = Line::Dtr;
        f.serial_invert = true;
        f.serial_baud = 38400;
        f.host = "".into();
        f.port = 4533;
        f.ptt_lead_ms = 150;
        f.ptt_tail_ms = 100;
        f.audio_in = "Microphone".into();
        f.audio_out = "".into();
        f.tx_level = 0.33;
        f.center_hz = 1750.0;
        f.default_profile = "HYPER".into();
        f.redundancy = 0.4;
        let (back, warnings) = config_from_value(&f.to_value()).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(f.validate(None).unwrap(), back);
        assert_eq!(back.callsign, "ZL2XYZ");
        assert_eq!((back.country, back.not_listed_ack), (Country::NotListed, true));
        assert_eq!(back.rx_dir, "D:/pics");
        assert_eq!((back.cw_id, back.cw_wpm), (true, 25));
        let rig = RigConfig {
            backend: Backend::Pmr171,
            host: "127.0.0.1".into(),
            port: Some(4533),
            serial_port: "COM7".into(),
            serial_line: Line::Dtr,
            serial_invert: true,
            serial_baud: 38400,
            civ_addr: 0xA4,
        };
        assert_eq!(back.rig, rig);
        assert_eq!(f.rig(), rig);
        assert_eq!((back.ptt_lead_ms, back.ptt_tail_ms), (150, 100));
        assert_eq!((back.audio_in.as_deref(), back.audio_out.as_deref()), (Some("Microphone"), None));
        assert_eq!((back.tx_level, back.center_hz, back.redundancy), (0.33, 1750.0, 0.4));
        assert_eq!(back.default_profile, "HYPER");
        // not on the form: kept
        assert_eq!((back.busy_warn_s, back.segments_file.as_deref(), back.auto_accept), (120.0, Some("seg.json"), true));
        // the form made from the saved config shows the same values
        let again = Form::from_config(&back);
        assert_eq!((again.callsign.as_str(), again.port, again.tx_level), ("ZL2XYZ", 4533, 0.33));
    }

    /// The form and `config --set` share `PTT_MS_RANGE` through `check_cfg`: the ends are
    /// accepted, one past the top is refused (a file loaded with it cannot be re-saved either).
    #[test]
    fn ptt_lead_and_tail_are_limited_to_the_shared_range() {
        assert_eq!(PTT_MS_RANGE, 0..=5000);
        for v in [0, 5000] {
            let mut f = Form::from_config(&base());
            (f.ptt_lead_ms, f.ptt_tail_ms) = (v, v);
            let c = f.validate(None).unwrap();
            assert_eq!((c.ptt_lead_ms, c.ptt_tail_ms), (v, v));
        }
        for v in [5001, 4_000_000_000] {
            let mut f = Form::from_config(&base());
            f.ptt_lead_ms = v;
            assert_eq!(f.validate(None).unwrap_err(), "ptt_lead_ms must be 0-5000");
            let mut f = Form::from_config(&base());
            f.ptt_tail_ms = v;
            assert_eq!(f.validate(None).unwrap_err(), "ptt_tail_ms must be 0-5000");
        }
    }

    #[test]
    fn not_listed_without_the_acknowledgement_is_refused() {
        let mut f = Form::from_config(&base());
        f.choose_country(Country::NotListed);
        assert!(!f.not_listed_ack);
        let e = f.validate(None).unwrap_err();
        assert!(e.contains("NOT_LISTED") && e.contains("acknowledgement"), "{e}");
        f.not_listed_ack = true;
        assert_eq!(f.validate(None).unwrap().country, Country::NotListed);
        // back to New Zealand drops the acknowledgement (as Python)
        f.choose_country(Country::Nz);
        assert!(!f.not_listed_ack);
        assert!(NOT_LISTED_WARNING.starts_with("This turns OFF the band-plan segment check."));
    }

    #[test]
    fn invalid_values_are_refused_with_the_config_messages() {
        let mut f = Form::from_config(&base());
        f.callsign = "bad call!".into();
        assert_eq!(f.validate(None).unwrap_err(), "config key 'callsign': invalid callsign: 'bad call!'");
        let mut f = Form::from_config(&base());
        f.default_profile = "TURBO".into();
        assert!(f.validate(None).unwrap_err().starts_with("default_profile must be one of"));
        let mut f = Form::from_config(&base());
        f.tx_level = 0.0;
        assert!(f.validate(None).unwrap_err().starts_with("tx_level"));
    }

    #[test]
    fn a_device_number_or_an_ambiguous_name_is_refused() {
        let devs = vec![
            dev(0, "Speakers (USB Audio CODEC)", 0, 2),
            dev(1, "Line 1 (Virtual Audio Cable)", 2, 2),
            dev(2, "USB Audio", 1, 0),
            dev(3, "USB Audio", 1, 0),
            dev(4, "Microphone (USB Audio CODEC)", 1, 0),
        ];
        // R10: a bare number is refused even before the list is known
        let e = device_problem("3", None, Kind::Input).unwrap_err();
        assert!(e.contains("device index 3"), "{e}");
        // R12: two devices with the name (or a part matching two) is an error
        let e = device_problem("USB Audio", Some(&devs), Kind::Input).unwrap_err();
        assert!(e.contains("more than one"), "{e}");
        assert!(device_problem("CODEC", Some(&devs), Kind::Input).is_ok()); // inputs: only the microphone
        assert_eq!(device_problem("Line 1", Some(&devs), Kind::Output), Ok(None));
        assert_eq!(device_problem("", Some(&devs), Kind::Output), Ok(None)); // default device
        assert_eq!(device_problem("Line 1", None, Kind::Output), Ok(None)); // list not known yet
        // not connected now: saved with a note
        let n = device_problem("Focusrite", Some(&devs), Kind::Input).unwrap().unwrap();
        assert!(n.contains("no sound input matching 'Focusrite'") && n.contains("Not connected now"), "{n}");
        // the form: refused, with the reason
        let mut f = Form::from_config(&base());
        f.audio_in = "USB Audio".into();
        assert!(f.validate(Some(&devs)).unwrap_err().contains("more than one"));
        f.audio_in = "2".into();
        assert!(f.validate(Some(&devs)).unwrap_err().contains("device index 2"));
        // the duplicated name is listed once, flagged
        assert_eq!(
            device_names(&devs, Kind::Input),
            vec![
                ("Line 1 (Virtual Audio Cable)".to_string(), 1),
                ("USB Audio".to_string(), 2),
                ("Microphone (USB Audio CODEC)".to_string(), 1)
            ]
        );
    }

    #[test]
    fn save_writes_config_json_and_refuses_an_invalid_form() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let before = "{\n  \"callsign\": \"ZL1ABC\",\n  \"future_key\": 1\n}";
        std::fs::write(&path, before).unwrap();

        let mut f = Form::from_config(&base());
        f.choose_country(Country::NotListed); // no acknowledgement
        assert!(save(&f, None, &path).is_err());
        f = Form::from_config(&base());
        f.audio_out = "0".into(); // R10
        assert!(save(&f, None, &path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before, "a refused Save must not touch config.json");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary file left");

        let mut page = SettingsPage::new(Arc::new(Vec::new), Arc::new(|_: &RigConfig| Err("unused".to_string())));
        page.form = Form::from_config(&base());
        page.form.cw_wpm = 30;
        page.form.choose_country(Country::NotListed);
        assert!(page.try_save(&path).is_none());
        assert!(page.error().unwrap().contains("acknowledgement"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        page.form.not_listed_ack = true;
        let saved = page.try_save(&path).unwrap();
        let (on_disk, _) = hfstation::config::load_config(Some(&path)).unwrap();
        assert_eq!(on_disk, saved);
        assert_eq!((on_disk.cw_wpm, on_disk.country), (30, Country::NotListed));
        assert!(page.error().is_none());
    }

    #[test]
    fn an_unreadable_file_keeps_its_readable_keys_and_save_asks_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        // tx_level has the wrong type: the app refuses the file at startup
        let before = r#"{"callsign": "ZL1ABC", "tx_level": "loud", "segments_file": "D:/my_segments.json",
            "mmsstv_dir": "D:/mmsstv", "busy_warn_s": 90.0, "auto_accept": false, "rig": {"backend": "vox"}}"#;
        std::fs::write(&path, before).unwrap();
        assert!(hfstation::config::load_config(Some(&path)).is_err());

        let mut page = SettingsPage::new(Arc::new(Vec::new), Arc::new(|_: &RigConfig| Err("unused".to_string())));
        page.open_unreadable(&path, "config key 'tx_level': expected float, got str");
        assert!(page.unreadable().is_some());
        // without the box ticked nothing is written
        assert!(page.try_save(&path).is_none());
        assert!(page.error().unwrap().contains("not readable"), "{:?}", page.error());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        page.set_replace_ok(true);
        let saved = page.try_save(&path).expect("saved");
        let (on_disk, _) = hfstation::config::load_config(Some(&path)).unwrap();
        assert_eq!(on_disk, saved);
        // the keys the form does not edit came from the file, not the defaults
        assert_eq!(on_disk.segments_file.as_deref(), Some("D:/my_segments.json"));
        assert_eq!(on_disk.mmsstv_dir.as_deref(), Some("D:/mmsstv"));
        assert_eq!((on_disk.busy_warn_s, on_disk.auto_accept), (90.0, false));
        // so did the valid shown keys; the bad one is the default
        assert_eq!((on_disk.callsign.as_str(), on_disk.tx_level), ("ZL1ABC", 0.5));
        assert!(page.unreadable().is_none());

        // not JSON at all: the defaults, and still only with the box ticked
        std::fs::write(&path, "{ not json").unwrap();
        page.open_unreadable(&path, "expected ident");
        assert_eq!(page.form, Form::from_config(&StationConfig::default()));
        assert!(page.try_save(&path).is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
        // a usable file opens normally again
        page.open(&StationConfig::default());
        assert!(page.unreadable().is_none());
    }

    fn wait_test(page: &mut SettingsPage) -> Result<String, String> {
        let end = Instant::now() + Duration::from_secs(10);
        while page.testing() {
            assert!(Instant::now() < end, "timed out");
            page.pump();
            std::thread::sleep(Duration::from_millis(5));
        }
        page.test_result().cloned().expect("a result")
    }

    #[test]
    fn test_connection_reads_frequency_and_mode_and_never_keys() {
        let radio = FakeRig::new(WallClock::new(), 7_081_000.0, "USB");
        let opened: Arc<std::sync::Mutex<Vec<RigConfig>>> = Arc::default();
        let (r, o) = (radio.clone(), opened.clone());
        let maker: RigMaker = Arc::new(move |c: &RigConfig| {
            o.lock().unwrap().push(c.clone());
            Ok(Box::new(r.clone()) as Box<dyn Rig>)
        });
        let mut page = SettingsPage::new(Arc::new(Vec::new), maker);
        page.open(&base());
        page.form.backend = Backend::Hamlib;
        page.form.host = "10.0.0.9".into();
        page.start_test();
        let text = wait_test(&mut page).unwrap();
        assert!(text.contains("7.081.000") && text.contains("USB"), "{text}");
        // a fresh rig from the form's settings, read, closed; no PTT call at all
        assert_eq!(opened.lock().unwrap().as_slice(), &[page.form.rig()]);
        assert_eq!(radio.calls(), vec![RigCall::GetFreq, RigCall::GetMode, RigCall::Close]);
        assert!(radio.ptt_log().iter().all(|(_, on)| !on));
        assert!(radio.closed());

        // a rig that gives no readout: the error, and the rig is still closed, never keyed
        radio.set_freq_error(true);
        page.start_test();
        let e = wait_test(&mut page).unwrap_err();
        assert!(e.contains("frequency"), "{e}");
        assert!(radio.ptt_log().is_empty());
        assert_eq!(radio.calls().iter().filter(|c| **c == RigCall::Close).count(), 2);

        // a rig that cannot be opened
        let mut page = SettingsPage::new(Arc::new(Vec::new), Arc::new(|_: &RigConfig| Err("COM9 in use".to_string())));
        page.start_test();
        assert!(wait_test(&mut page).unwrap_err().contains("COM9 in use"));
    }

    #[test]
    fn readout_and_meter_texts() {
        let mut s = Snapshot::default();
        assert_eq!(station_readout(&s), "The station is off: no readout.");
        s.station_on = true;
        s.rig_ok = true;
        s.freq_hz = Some(7_081_000.0);
        s.mode = Some("USB".into());
        assert_eq!(station_readout(&s), "Station reads 7.081.000 · USB");
        assert_eq!(meter_fraction(None), 0.0);
        assert_eq!(meter_fraction(Some(-30.0)), 0.5);
        assert_eq!(meter_fraction(Some(3.0)), 1.0);
        assert_eq!(meter_fraction(Some(f64::NEG_INFINITY)), 0.0);
    }
}
