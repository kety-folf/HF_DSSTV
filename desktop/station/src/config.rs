//! Station settings: reads and writes `config.json` in the Python app's format, exactly as
//! `hf_dsstv/station/config.py` does (same type rules, messages, warnings, key order). This
//! app's file is its own ([`default_config_path`]); on first run the Python app's file is
//! copied into it ([`migrate_config`]) and never written.
//!
//! The file is walked as a `serde_json::Value` (not derived) so that the order in which
//! problems are found, and their message texts, equal Python's `_coerce` / `config_from_dict`.

use std::path::{Path, PathBuf};

use serde_json::{Map, Number, Value};

const BACKENDS: &str = "('flrig', 'hamlib', 'serial', 'pmr171', 'civ', 'vox')";
const COUNTRIES: &str = "('NZ', 'NOT_LISTED')";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Flrig,
    Hamlib,
    Serial,
    Pmr171,
    /// Icom CI-V CAT (Xiegu X6100/X6200/G90/X5105/X108G, Icom). Not in the Python app.
    Civ,
    Vox,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Backend::Flrig => "flrig",
            Backend::Hamlib => "hamlib",
            Backend::Serial => "serial",
            Backend::Pmr171 => "pmr171",
            Backend::Civ => "civ",
            Backend::Vox => "vox",
        }
    }

    fn parse(s: &str) -> Option<Backend> {
        Some(match s {
            "flrig" => Backend::Flrig,
            "hamlib" => Backend::Hamlib,
            "serial" => Backend::Serial,
            "pmr171" => Backend::Pmr171,
            "civ" => Backend::Civ,
            "vox" => Backend::Vox,
            _ => return None,
        })
    }
}

/// Serial control line used for PTT (stored upper case: "RTS" / "DTR").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    Rts,
    Dtr,
}

impl Line {
    pub fn as_str(self) -> &'static str {
        match self {
            Line::Rts => "RTS",
            Line::Dtr => "DTR",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Country {
    Nz,
    NotListed,
}

impl Country {
    pub fn as_str(self) -> &'static str {
        match self {
            Country::Nz => "NZ",
            Country::NotListed => "NOT_LISTED",
        }
    }
}

/// How the audio layer interprets an `audio_in` / `audio_out` string
/// (Python `match_device`): all digits = device index, anything else = name substring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceSpec {
    Index(i64),
    Name(String),
}

/// Interpret a stored device string. Leading/trailing whitespace is ignored as in
/// Python; a blank string means "system default" and comes back as `Name("")`, which
/// the caller must treat as no preference.
pub fn device_spec(s: &str) -> DeviceSpec {
    let t = s.trim();
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(i) = t.parse::<i64>() {
            return DeviceSpec::Index(i);
        }
    }
    DeviceSpec::Name(t.to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub struct RigConfig {
    pub backend: Backend,
    pub host: String,
    /// Backend default when `None`.
    pub port: Option<u16>,
    pub serial_port: String,
    pub serial_line: Line,
    pub serial_invert: bool,
    pub serial_baud: u32,
    /// The radio's CI-V address (backend `civ` only; written to the file only for it, so the
    /// other backends' files stay as the Python app writes them).
    pub civ_addr: u8,
}

impl Default for RigConfig {
    fn default() -> Self {
        RigConfig {
            backend: Backend::Vox,
            host: "127.0.0.1".into(),
            port: None,
            serial_port: String::new(),
            serial_line: Line::Rts,
            serial_invert: false,
            serial_baud: 115200,
            civ_addr: 0xA4,
        }
    }
}

/// Allowed `ptt_lead_ms` / `ptt_tail_ms`, in ms: the CLI's `check_cfg` (startup and
/// `config --set`) and the Settings form both use this one range.
pub const PTT_MS_MAX: u32 = 5000;
pub const PTT_MS_RANGE: std::ops::RangeInclusive<u32> = 0..=PTT_MS_MAX;

#[derive(Debug, Clone, PartialEq)]
pub struct StationConfig {
    pub callsign: String,
    /// Device name substring or digit string; see [`device_spec`].
    pub audio_in: Option<String>,
    pub audio_out: Option<String>,
    pub tx_level: f64,
    pub center_hz: f64,
    pub rig: RigConfig,
    pub ptt_lead_ms: u32,
    pub ptt_tail_ms: u32,
    pub default_profile: String,
    pub redundancy: f64,
    pub auto_accept: bool,
    pub cw_id: bool,
    pub cw_wpm: u32,
    pub segments_file: Option<String>,
    pub rx_dir: String,
    pub mmsstv_dir: Option<String>,
    pub busy_warn_s: f64,
    pub country: Country,
    pub not_listed_ack: bool,
}

impl Default for StationConfig {
    fn default() -> Self {
        StationConfig {
            callsign: String::new(),
            audio_in: None,
            audio_out: None,
            tx_level: 0.5,
            center_hz: 1500.0,
            rig: RigConfig::default(),
            ptt_lead_ms: 200,
            ptt_tail_ms: 200,
            default_profile: "STANDARD".into(),
            redundancy: 0.25,
            auto_accept: true,
            cw_id: false,
            cw_wpm: 20,
            segments_file: None,
            rx_dir: String::new(),
            mmsstv_dir: None,
            busy_warn_s: 300.0,
            country: Country::Nz,
            not_listed_ack: false,
        }
    }
}

// ------------------------------------------------------------------ paths

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

fn home_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env_nonempty(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

/// The Python app's settings folder: `%APPDATA%\HF_DSSTV` (Windows) or
/// `$XDG_CONFIG_HOME|~/.config` + `hf_dsstv`.
fn python_config_dir() -> PathBuf {
    if cfg!(windows) {
        let base = env_nonempty("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
        return base.join("HF_DSSTV");
    }
    let base = env_nonempty("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("hf_dsstv")
}

/// The Python app's `config.json` (Python `default_config_path()` without `$HF_DSSTV_CONFIG`).
/// This app only ever reads it, once, to copy its values ([`migrate_default_config`]).
pub fn legacy_config_path() -> PathBuf {
    python_config_dir().join("config.json")
}

/// This app's settings file: `$HF_DSSTV_CONFIG`, else `%APPDATA%\HF_DSSTV\desktop\config.json`
/// (Windows) or `$XDG_CONFIG_HOME|~/.config` + `hf_dsstv/desktop/config.json`. Per user, in
/// AppData, and never the Python app's own file. `state.json`, `desktop_ui.json` and
/// `desktop.log` live beside it.
pub fn default_config_path() -> PathBuf {
    if let Some(p) = env_nonempty("HF_DSSTV_CONFIG") {
        return PathBuf::from(p);
    }
    python_config_dir().join("desktop").join("config.json")
}

/// What [`migrate_config`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum Migration {
    /// The new file already exists (or is the old file): nothing read or written.
    NotNeeded,
    /// There is no old file: the app starts from defaults.
    NoOldFile,
    /// The old file's values were written to the new file; `dropped`: the old file's keys
    /// this app does not know (not carried over), as `config_from_value` warns about them.
    Copied { from: PathBuf, to: PathBuf, dropped: Vec<String> },
}

/// First run: copy the settings of the Python app's file `old` into this app's file `new`.
///
/// - Runs only when `new` does not exist; an existing `new` is never touched.
/// - `old` is only read, never written, moved or deleted.
/// - Every value `old` has that this app uses is carried over (read with the same
///   `config_from_value` the app loads with, written with `save_config`, and read back and
///   compared); keys this app does not know are not kept (listed in `dropped`).
/// - Any failure is an error naming both files, and `new` is not left behind, so the copy is
///   tried again on the next start. It never fails silently.
pub fn migrate_config(old: &Path, new: &Path) -> Result<Migration, String> {
    let fail = |e: &dyn std::fmt::Display| {
        format!("could not copy the settings from {} to {}: {e}", old.display(), new.display())
    };
    if old == new || new.try_exists().map_err(|e| fail(&e))? {
        return Ok(Migration::NotNeeded);
    }
    if !old.try_exists().map_err(|e| fail(&e))? {
        return Ok(Migration::NoOldFile);
    }
    let text = std::fs::read_to_string(old).map_err(|e| fail(&e))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| fail(&e))?;
    let (cfg, dropped) = config_from_value(&v).map_err(|e| fail(&e))?;
    save_config(&cfg, Some(new)).map_err(|e| fail(&e))?;
    let back = load_config(Some(new)).map(|(c, _)| c);
    if back.as_ref() != Ok(&cfg) {
        let _ = std::fs::remove_file(new);
        let why = match back {
            Err(e) => e,
            Ok(_) => "the new file does not read back the same values".into(),
        };
        return Err(fail(&why));
    }
    Ok(Migration::Copied { from: old.to_path_buf(), to: new.to_path_buf(), dropped })
}

/// [`migrate_config`] from [`legacy_config_path`] to [`default_config_path`]. Call it once at
/// startup, before the config is loaded. Not run when `$HF_DSSTV_CONFIG` names the file.
pub fn migrate_default_config() -> Result<Migration, String> {
    if env_nonempty("HF_DSSTV_CONFIG").is_some() {
        return Ok(Migration::NotNeeded);
    }
    migrate_config(&legacy_config_path(), &default_config_path())
}

/// Python `live.effective_rx_dir`: `rx_dir` with `~` expanded, else `~/HF_DSSTV/received`.
pub fn effective_rx_dir(c: &StationConfig) -> PathBuf {
    if c.rx_dir.is_empty() {
        return home_dir().join("HF_DSSTV").join("received");
    }
    let s = c.rx_dir.as_str();
    if let Some(rest) = s.strip_prefix('~') {
        if rest.is_empty() {
            return home_dir();
        }
        if rest.starts_with('/') || rest.starts_with('\\') {
            return home_dir().join(rest.trim_start_matches(['/', '\\']));
        }
    }
    PathBuf::from(s)
}

// ------------------------------------------------------------------ parsing

/// Python `repr()` of a str, for message parity.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let n = c as u32;
                if n < 0x100 {
                    out.push_str(&format!("\\x{n:02x}"));
                } else {
                    out.push_str(&format!("\\u{n:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Ty {
    Str,
    Int,
    Float,
    Bool,
    Null,
}

impl Ty {
    fn name(self) -> &'static str {
        match self {
            Ty::Str => "str",
            Ty::Int => "int",
            Ty::Float => "float",
            Ty::Bool => "bool",
            Ty::Null => "null",
        }
    }
}

fn is_int(n: &Number) -> bool {
    n.is_i64() || n.is_u64()
}

/// Python type name of a JSON value.
fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if is_int(n) => "int",
        Value::Number(_) => "float",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn names(allowed: &[Ty]) -> String {
    allowed.iter().map(|t| t.name()).collect::<Vec<_>>().join(" or ")
}

/// Python `_coerce` (the conversion int -> float is done by the typed readers below).
fn check(key: &str, v: &Value, allowed: &[Ty]) -> Result<(), String> {
    let bad = |got: &str| {
        Err(format!("config key {}: expected {}, got {}", py_repr(key), names(allowed), got))
    };
    match v {
        Value::Bool(_) if !allowed.contains(&Ty::Bool) => bad("bool"),
        Value::Bool(_) => Ok(()),
        Value::Null if allowed.contains(&Ty::Null) => Ok(()),
        Value::String(_) if allowed.contains(&Ty::Str) => Ok(()),
        Value::Number(n) if is_int(n) && (allowed.contains(&Ty::Int) || allowed.contains(&Ty::Float)) => Ok(()),
        Value::Number(n) if !is_int(n) && allowed.contains(&Ty::Float) => Ok(()),
        _ => bad(py_type(v)),
    }
}

fn out_of_range(key: &str) -> String {
    format!("config key {}: value out of range", py_repr(key))
}

fn read_str(key: &str, v: &Value) -> Result<String, String> {
    check(key, v, &[Ty::Str])?;
    Ok(v.as_str().unwrap_or_default().to_string())
}

fn read_opt_str(key: &str, v: &Value) -> Result<Option<String>, String> {
    check(key, v, &[Ty::Str, Ty::Null])?;
    Ok(v.as_str().map(str::to_string))
}

fn read_bool(key: &str, v: &Value) -> Result<bool, String> {
    check(key, v, &[Ty::Bool])?;
    Ok(v.as_bool().unwrap_or_default())
}

fn read_float(key: &str, v: &Value) -> Result<f64, String> {
    check(key, v, &[Ty::Float])?;
    Ok(v.as_f64().unwrap_or_default())
}

fn read_u32(key: &str, v: &Value) -> Result<u32, String> {
    check(key, v, &[Ty::Int])?;
    v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| out_of_range(key))
}

fn read_opt_u16(key: &str, v: &Value) -> Result<Option<u16>, String> {
    check(key, v, &[Ty::Int, Ty::Null])?;
    if v.is_null() {
        return Ok(None);
    }
    v.as_u64().and_then(|n| u16::try_from(n).ok()).map(Some).ok_or_else(|| out_of_range(key))
}

fn parse_rig(data: &Map<String, Value>, warnings: &mut Vec<String>) -> Result<(RigConfig, Option<String>), String> {
    let mut rig = RigConfig::default();
    let mut backend = None;
    for (key, v) in data {
        let full = format!("rig.{key}");
        match key.as_str() {
            "backend" => {
                backend = Some(read_str(&full, v)?);
            }
            "host" => rig.host = read_str(&full, v)?,
            "port" => rig.port = read_opt_u16(&full, v)?,
            "serial_port" => rig.serial_port = read_str(&full, v)?,
            "serial_line" => {
                let s = read_str(&full, v)?;
                rig.serial_line = match s.to_uppercase().as_str() {
                    "RTS" => Line::Rts,
                    "DTR" => Line::Dtr,
                    _ => return Err(format!("config key {}: must be RTS or DTR", py_repr(&full))),
                };
            }
            "serial_invert" => rig.serial_invert = read_bool(&full, v)?,
            "serial_baud" => rig.serial_baud = read_u32(&full, v)?,
            "civ_addr" => {
                rig.civ_addr = u8::try_from(read_u32(&full, v)?)
                    .map_err(|_| format!("config key {}: must be 0 to 255", py_repr(&full)))?;
            }
            _ => warnings.push(format!("unknown config key rig.{} ignored", py_repr(key))),
        }
    }
    Ok((rig, backend))
}

/// Python `config_from_dict`, returning the unknown-key warnings alongside the config.
pub fn config_from_value(v: &Value) -> Result<(StationConfig, Vec<String>), String> {
    let Value::Object(map) = v else {
        return Err("config file must contain a JSON object".into());
    };
    let mut warnings = Vec::new();
    let mut cfg = StationConfig::default();
    let mut country: Option<String> = None;
    let mut callsign: Option<String> = None;

    let empty = Map::new();
    let rig_data = match map.get("rig") {
        None => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err("config key 'rig': expected object".into()),
    };

    for (key, v) in map {
        match key.as_str() {
            "rig" => {}
            "callsign" => callsign = Some(read_str(key, v)?),
            "audio_in" => cfg.audio_in = read_opt_str(key, v)?,
            "audio_out" => cfg.audio_out = read_opt_str(key, v)?,
            "tx_level" => cfg.tx_level = read_float(key, v)?,
            "center_hz" => cfg.center_hz = read_float(key, v)?,
            "ptt_lead_ms" => cfg.ptt_lead_ms = read_u32(key, v)?,
            "ptt_tail_ms" => cfg.ptt_tail_ms = read_u32(key, v)?,
            "default_profile" => cfg.default_profile = read_str(key, v)?,
            "redundancy" => cfg.redundancy = read_float(key, v)?,
            "auto_accept" => cfg.auto_accept = read_bool(key, v)?,
            "cw_id" => cfg.cw_id = read_bool(key, v)?,
            "cw_wpm" => cfg.cw_wpm = read_u32(key, v)?,
            "segments_file" => cfg.segments_file = read_opt_str(key, v)?,
            "rx_dir" => cfg.rx_dir = read_str(key, v)?,
            "mmsstv_dir" => cfg.mmsstv_dir = read_opt_str(key, v)?,
            "busy_warn_s" => cfg.busy_warn_s = read_float(key, v)?,
            "country" => country = Some(read_str(key, v)?),
            "not_listed_ack" => cfg.not_listed_ack = read_bool(key, v)?,
            _ => warnings.push(format!("unknown config key {} ignored", py_repr(key))),
        }
    }
    let (rig, backend) = parse_rig(rig_data, &mut warnings)?;
    cfg.rig = rig;

    if let Some(b) = backend {
        cfg.rig.backend = Backend::parse(&b)
            .ok_or_else(|| format!("config key 'rig.backend': must be one of {BACKENDS}"))?;
    }
    if let Some(c) = country {
        cfg.country = match c.as_str() {
            "NZ" => Country::Nz,
            "NOT_LISTED" => Country::NotListed,
            _ => return Err(format!("config key 'country': must be one of {COUNTRIES}")),
        };
    }
    if cfg.country == Country::NotListed && !cfg.not_listed_ack {
        return Err("country 'NOT_LISTED' needs the acknowledgement that the software is not \
                    responsible for transmissions outside your permitted band"
            .into());
    }
    if let Some(cs) = callsign {
        if !cs.is_empty() {
            // hfcore's error quotes with Rust's `{:?}`; Python quotes with repr().
            cfg.callsign = hfcore::link::callsign::normalize(&cs).map_err(|_| {
                format!("config key 'callsign': invalid callsign: {}", py_repr(&cs))
            })?;
        }
    }
    Ok((cfg, warnings))
}

/// Missing file = defaults (no warnings); otherwise parse and validate.
pub fn load_config(p: Option<&Path>) -> Result<(StationConfig, Vec<String>), String> {
    let path = p.map(Path::to_path_buf).unwrap_or_else(default_config_path);
    if !path.exists() {
        return Ok((StationConfig::default(), Vec::new()));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    config_from_value(&v)
}

// ------------------------------------------------------------------ saving

fn num(f: f64) -> Value {
    Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)
}

fn opt_s(s: &Option<String>) -> Value {
    s.as_ref().map_or(Value::Null, |s| Value::String(s.clone()))
}

/// The config as Python's `asdict` would order it.
pub fn config_to_value(c: &StationConfig) -> Value {
    let mut rig = Map::new();
    rig.insert("backend".into(), c.rig.backend.as_str().into());
    rig.insert("host".into(), c.rig.host.clone().into());
    rig.insert("port".into(), c.rig.port.map_or(Value::Null, |p| Value::from(p)));
    rig.insert("serial_port".into(), c.rig.serial_port.clone().into());
    rig.insert("serial_line".into(), c.rig.serial_line.as_str().into());
    rig.insert("serial_invert".into(), c.rig.serial_invert.into());
    rig.insert("serial_baud".into(), c.rig.serial_baud.into());
    if c.rig.backend == Backend::Civ {
        rig.insert("civ_addr".into(), c.rig.civ_addr.into());
    }

    let mut m = Map::new();
    m.insert("callsign".into(), c.callsign.clone().into());
    m.insert("audio_in".into(), opt_s(&c.audio_in));
    m.insert("audio_out".into(), opt_s(&c.audio_out));
    m.insert("tx_level".into(), num(c.tx_level));
    m.insert("center_hz".into(), num(c.center_hz));
    m.insert("rig".into(), Value::Object(rig));
    m.insert("ptt_lead_ms".into(), c.ptt_lead_ms.into());
    m.insert("ptt_tail_ms".into(), c.ptt_tail_ms.into());
    m.insert("default_profile".into(), c.default_profile.clone().into());
    m.insert("redundancy".into(), num(c.redundancy));
    m.insert("auto_accept".into(), c.auto_accept.into());
    m.insert("cw_id".into(), c.cw_id.into());
    m.insert("cw_wpm".into(), c.cw_wpm.into());
    m.insert("segments_file".into(), opt_s(&c.segments_file));
    m.insert("rx_dir".into(), c.rx_dir.clone().into());
    m.insert("mmsstv_dir".into(), opt_s(&c.mmsstv_dir));
    m.insert("busy_warn_s".into(), num(c.busy_warn_s));
    m.insert("country".into(), c.country.as_str().into());
    m.insert("not_listed_ack".into(), c.not_listed_ack.into());
    Value::Object(m)
}

/// Write the config (2-space indent, Python key order) atomically: temp file in the
/// same directory, then rename over the target.
pub fn save_config(c: &StationConfig, p: Option<&Path>) -> std::io::Result<()> {
    let path = p.map(Path::to_path_buf).unwrap_or_else(default_config_path);
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&dir)?;
    let text = serde_json::to_string_pretty(&config_to_value(c)).map_err(std::io::Error::other)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let result = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_matches_python() {
        assert_eq!(py_repr("bad call!"), "'bad call!'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a\\b"), "'a\\\\b'");
        assert_eq!(py_repr("a\nb"), "'a\\nb'");
    }

    #[test]
    fn device_spec_reads_digits_as_index() {
        assert_eq!(device_spec("3"), DeviceSpec::Index(3));
        assert_eq!(device_spec(" 12 "), DeviceSpec::Index(12));
        assert_eq!(device_spec("USB Audio"), DeviceSpec::Name("USB Audio".into()));
        assert_eq!(device_spec("3rd"), DeviceSpec::Name("3rd".into()));
    }
}
