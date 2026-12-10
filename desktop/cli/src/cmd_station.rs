//! `config`, `devices`, `loopback`, `listen`, `send` and `connect`: the station commands (port of
//! the matching functions of `hf_dsstv/tools/__main__.py`).
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;

use hfcore::link::callsign::normalize;
use hfcore::modem::params::profile_by_name;
use hfstation::config::{
    config_from_value, config_to_value, default_config_path, effective_rx_dir, load_config, migrate_default_config,
    save_config, Migration, StationConfig, PTT_MS_RANGE,
};
use hfcore::session::profile_select::Family;
use hfstation::loopback::{run_loopback_with, LoopbackMode, LoopbackOptions};
use hfstation::picture::{load_image, SizePreset};
use hfstation::state::default_state_path;
use serde_json::{Number, Value};

use crate::live::{self, describe_event, Command, Env, Io, Opts, BROADCAST_STRIP_ROWS};
use crate::{py_repr, CliError, EXIT_FAILED};

// ---------------------------------------------------------------- config
#[derive(Clone, Copy, PartialEq)]
enum Ty {
    Str,
    OptStr,
    Float,
    Int,
    OptInt,
    Bool,
}

/// Python `field_types()`: the settable keys; rig keys are dotted.
const FIELDS: [(&str, Ty); 26] = [
    ("callsign", Ty::Str),
    ("audio_in", Ty::OptStr),
    ("audio_out", Ty::OptStr),
    ("tx_level", Ty::Float),
    ("center_hz", Ty::Float),
    ("ptt_lead_ms", Ty::Int),
    ("ptt_tail_ms", Ty::Int),
    ("default_profile", Ty::Str),
    ("redundancy", Ty::Float),
    ("auto_accept", Ty::Bool),
    ("cw_id", Ty::Bool),
    ("cw_wpm", Ty::Int),
    ("segments_file", Ty::OptStr),
    ("rx_dir", Ty::Str),
    ("mmsstv_dir", Ty::OptStr),
    ("busy_warn_s", Ty::Float),
    ("country", Ty::Str),
    ("not_listed_ack", Ty::Bool),
    ("rig.backend", Ty::Str),
    ("rig.host", Ty::Str),
    ("rig.port", Ty::OptInt),
    ("rig.serial_port", Ty::Str),
    ("rig.serial_line", Ty::Str),
    ("rig.serial_invert", Ty::Bool),
    ("rig.serial_baud", Ty::Int),
    ("rig.civ_addr", Ty::Int),
];

fn parse_value(key: &str, raw: &str, ty: Ty) -> Result<Value, String> {
    let optional = matches!(ty, Ty::OptStr | Ty::OptInt);
    if optional && matches!(raw.trim().to_lowercase().as_str(), "" | "none" | "null") {
        return Ok(Value::Null);
    }
    let not_a_number = || format!("{key}: expected a number, not {}", py_repr(raw));
    match ty {
        Ty::Bool => match raw.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(Value::Bool(true)),
            "0" | "false" | "no" | "off" => Ok(Value::Bool(false)),
            _ => Err(format!("{key}: expected true or false, not {}", py_repr(raw))),
        },
        Ty::Int | Ty::OptInt => raw.trim().replace('_', "").parse::<i64>().map(Value::from).map_err(|_| not_a_number()),
        Ty::Float => {
            let v: f64 = raw.trim().replace('_', "").parse().map_err(|_| not_a_number())?;
            Number::from_f64(v).map(Value::Number).ok_or_else(not_a_number)
        }
        Ty::Str | Ty::OptStr => Ok(Value::String(raw.to_string())),
    }
}

/// Range checks on values that would otherwise only fail on air.
pub fn check_cfg(cfg: &StationConfig) -> Result<(), String> {
    if !(cfg.tx_level > 0.0 && cfg.tx_level <= 1.0) {
        return Err("tx_level must be above 0 and at most 1".into());
    }
    if !(0.0..=1.0).contains(&cfg.redundancy) {
        return Err("redundancy must be 0-1 (0.25 = 25 %)".into());
    }
    if profile_by_name(&cfg.default_profile.to_uppercase()).is_none() {
        return Err("default_profile must be one of ROBUST, STANDARD, FAST, HYPER, PSK8, QAM32".into());
    }
    if !(5..=60).contains(&cfg.cw_wpm) {
        return Err("cw_wpm must be 5-60".into());
    }
    if !(300.0..=2700.0).contains(&cfg.center_hz) {
        return Err("center_hz must be 300-2700".into());
    }
    if !(cfg.busy_warn_s > 0.0) {
        return Err("busy_warn_s must be above 0".into());
    }
    // a huge tail would key the radio for days after every over
    for (key, v) in [("ptt_lead_ms", cfg.ptt_lead_ms), ("ptt_tail_ms", cfg.ptt_tail_ms)] {
        if !PTT_MS_RANGE.contains(&v) {
            return Err(format!("{key} must be {}-{}", PTT_MS_RANGE.start(), PTT_MS_RANGE.end()));
        }
    }
    Ok(())
}

/// This app's config file, after the first-run copy of the Python app's settings
/// (`migrate_default_config`: only while the file does not exist; the old file is kept).
/// A failed copy is an error: nothing is opened or saved.
pub fn config_path() -> Result<PathBuf, CliError> {
    if let Migration::Copied { from, to, dropped } = migrate_default_config().map_err(CliError)? {
        eprintln!("copied the settings from {} to {} (the old file is kept)", from.display(), to.display());
        for d in dropped {
            eprintln!("warning: settings copy: {d} (not carried over)");
        }
    }
    Ok(default_config_path())
}

/// `load_config` with the file named in every error and warning. On an error nothing is ever
/// saved (the caller stops), so the user's file is untouched.
pub fn load_cfg(path: &Path) -> Result<StationConfig, CliError> {
    let (cfg, warnings) = load_config(Some(path))
        .map_err(|e| CliError(format!("cannot use the config file {}: {e}", path.display())))?;
    for w in warnings {
        eprintln!("warning: config file {}: {w} (removed if the file is saved)", path.display());
    }
    Ok(cfg)
}

fn show_text(v: &Value) -> String {
    match v {
        Value::Null => "none".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn cmd_config(sets: &[String], show: bool) -> Result<i32, CliError> {
    let path = config_path()?;
    let mut cfg = load_cfg(&path)?;
    if !sets.is_empty() {
        let mut data = config_to_value(&cfg);
        for item in sets {
            let (key, raw) = item.split_once('=').ok_or_else(|| CliError(format!("--set needs KEY=VALUE, not {}", py_repr(item))))?;
            let key = key.trim();
            let Some((_, ty)) = FIELDS.iter().find(|(k, _)| *k == key) else {
                let known: Vec<&str> = FIELDS.iter().map(|(k, _)| *k).collect();
                return Err(CliError(format!("unknown config key {} (known: {})", py_repr(key), known.join(", "))));
            };
            let value = parse_value(key, raw.trim(), *ty)?;
            match key.strip_prefix("rig.") {
                Some(k) => data["rig"][k] = value,
                None => data[key] = value,
            }
        }
        let (new, _) = config_from_value(&data)?;
        check_cfg(&new)?;
        let mut new = new;
        new.default_profile = new.default_profile.to_uppercase();
        save_config(&new, Some(&path)).map_err(|e| CliError(format!("cannot save {}: {e}", path.display())))?;
        println!("saved {}", path.display());
        cfg = new;
        if !show {
            return Ok(0);
        }
    }
    println!(
        "config file: {}{}",
        path.display(),
        if path.exists() { "" } else { " (not created yet: defaults)" }
    );
    let Value::Object(mut data) = config_to_value(&cfg) else { return Ok(0) };
    let rig = data.shift_remove("rig"); // keeps the order of the other keys (remove() would swap)
    let mut rows: Vec<(String, Value)> = data.into_iter().collect();
    if let Some(Value::Object(r)) = rig {
        rows.extend(r.into_iter().map(|(k, v)| (format!("rig.{k}"), v)));
    }
    for (k, v) in rows {
        let text = if k == "rx_dir" && v.as_str() == Some("") {
            format!("(default: {})", effective_rx_dir(&cfg).display())
        } else {
            show_text(&v)
        };
        println!("{k} = {text}");
    }
    Ok(0)
}

// ---------------------------------------------------------------- devices
pub fn cmd_devices() -> Result<i32, CliError> {
    let devs = hfaudio::list_devices();
    if devs.is_empty() {
        println!("no sound devices found");
        return Ok(0);
    }
    println!("index  in  out  rate   name");
    for d in devs {
        println!("{:5} {:3} {:4}  {:5}  {}", d.index, d.inputs, d.outputs, d.default_rate, d.name);
    }
    println!("set with: config --set audio_in=<part of the name> --set audio_out=<part of the name>");
    Ok(0)
}

// ---------------------------------------------------------------- loopback
pub struct LoopbackArgs {
    pub image: String,
    pub mode: String,
    pub snr: f64,
    pub channel: String,
    pub offset: f64,
    pub ppm: f64,
    pub seed: u64,
    pub preset: SizePreset,
    pub quality: u8,
    pub caller: String,
    pub callee: String,
    pub save_dir: Option<String>,
    pub max_s: f64,
    /// connected mode: the callee's operator accepts (after a delay) instead of auto-accepting
    pub ask: bool,
    /// connected mode: the callee hears nothing
    pub deaf_callee: bool,
}

pub fn cmd_loopback(a: &LoopbackArgs) -> Result<i32, CliError> {
    let connect = a.mode == "connect";
    let callee = normalize(&a.callee).map_err(|_| CliError(format!("invalid callsign: {}", py_repr(&a.callee))))?;
    let caller = normalize(&a.caller).map_err(|_| CliError(format!("invalid callsign: {}", py_repr(&a.caller))))?;
    load_image(Path::new(&a.image))?; // a bad picture is an input error (exit 1), not a failed run
    let opts = LoopbackOptions {
        mode: if connect { LoopbackMode::Connect } else { LoopbackMode::Broadcast },
        preset: a.preset,
        quality: a.quality,
        save_dir: a.save_dir.as_deref().map(PathBuf::from),
        max_s: a.max_s,
        ask: a.ask,
        deaf_callee: a.deaf_callee,
        ..LoopbackOptions::default()
    };
    // broadcast: standard profile in bands; connected: the handshake picks the profile
    let std_id = profile_by_name("STANDARD").map(|p| p.id).unwrap_or(1);
    let strips = if connect { None } else { Some(BROADCAST_STRIP_ROWS) };
    let r = run_loopback_with(
        Path::new(&a.image),
        &caller,
        &callee,
        a.snr,
        &a.channel,
        a.offset,
        a.ppm,
        a.seed,
        std_id,
        strips,
        &opts,
    );
    // both stations' events in time order (the sender first on a tie)
    let mut lines: Vec<(f64, &str, String)> = Vec::new();
    for (t, ev) in &r.a_events {
        if let Some(text) = loopback_text(ev) {
            lines.push((*t, &caller, text));
        }
    }
    for (t, ev) in &r.b_events {
        if let Some(text) = loopback_text(ev) {
            lines.push((*t, &callee, text));
        }
    }
    lines.sort_by(|x, y| x.0.total_cmp(&y.0));
    for (t, call, text) in lines {
        println!("{t:7.1} s  {call:<8} {text}");
    }
    let mut extra = r.profile.as_ref().map(|p| format!(", profile {p}")).unwrap_or_default();
    if r.collisions > 0 {
        extra.push_str(&format!(", collisions {}", r.collisions));
    }
    if let Some(f) = &r.failure {
        extra.push_str(&format!(", failure: {f}"));
    }
    println!(
        "success {}, airtime {:.1} s, elapsed {:.1} s, overs saved {}{}",
        if r.success { "True" } else { "False" },
        r.airtime_s,
        r.elapsed_s,
        r.overs.len(),
        extra
    );
    Ok(if r.success { 0 } else { EXIT_FAILED })
}

/// Chatty (progress) events are not shown offline.
fn loopback_text(ev: &hfstation::events::StationEvent) -> Option<String> {
    use hfstation::events::StationEvent as E;
    if matches!(ev, E::RxProgress { .. } | E::BusyWarning { .. }) {
        return None;
    }
    describe_event(ev)
}

// ---------------------------------------------------------------- live
pub struct LiveArgs {
    pub command: Command,
    pub image: Option<String>,
    pub preset: SizePreset,
    pub quality: u8,
    pub seconds: Option<f64>,
    /// `connect`: the callee's callsign.
    pub callsign: Option<String>,
    /// `connect`: the family offered in the CONNECT.
    pub family: Family,
}

/// `listen` / `send`: the config file is read and range-checked first; on any error nothing is opened.
pub fn cmd_live(a: &LiveArgs, env: &dyn Env, io: &dyn Io, stop: &AtomicUsize) -> Result<i32, CliError> {
    let path = config_path()?;
    let cfg = load_cfg(&path)?;
    check_cfg(&cfg).map_err(|e| CliError(format!("config file {}: {e}", path.display())))?;
    let opts = Opts {
        image: a.image.clone(),
        preset: a.preset,
        quality: a.quality,
        seconds: a.seconds,
        max_s: None,
        callsign: a.callsign.clone(),
        family: a.family,
    };
    Ok(live::run_station(cfg, a.command, &opts, env, io, stop, &default_state_path()))
}
