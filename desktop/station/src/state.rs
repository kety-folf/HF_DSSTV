//! The persisted busy-detector floor in `state.json` (format of `save_busy_floor` /
//! `load_busy_floor` in `hf_dsstv/station/engine.py`): `{"busy_floor_db": <float>}`.
//!
//! Unlike Python, saving keeps any other keys already in the file, so a key another
//! program wrote is not lost (Python reads only `busy_floor_db`, so it reads ours).
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::default_config_path;

/// `state.json` beside the config file (Python `live.default_state_path`).
pub fn default_state_path() -> PathBuf {
    let cfg = default_config_path();
    cfg.parent().map(|p| p.join("state.json")).unwrap_or_else(|| PathBuf::from("state.json"))
}

/// The persisted floor, or `None` if the file is missing, unreadable or the value is not
/// a finite number. A numeric string counts, as Python's `float("...")` would take it.
pub fn load_busy_floor(path: &Path) -> Option<f64> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let f = match v.get("busy_floor_db")? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => py_float(s)?,
        Value::Bool(b) => f64::from(u8::from(*b)),
        _ => return None,
    };
    f.is_finite().then_some(f)
}

/// Python `float(str)` for the strings a JSON file may hold ("inf" and "nan" parse but are
/// then rejected as not finite).
fn py_float(s: &str) -> Option<f64> {
    let t = s.trim().replace('_', "");
    match t.to_ascii_lowercase().trim_start_matches(['+', '-']) {
        "inf" | "infinity" | "nan" => return Some(f64::NAN),
        _ => {}
    }
    t.parse::<f64>().ok()
}

/// Write the floor (only a finite value; `false` otherwise or on an I/O error). Atomic:
/// a temporary file beside `path`, then a rename. Other keys already in the file are kept.
pub fn save_busy_floor(path: &Path, floor_db: Option<f64>) -> bool {
    let Some(v) = floor_db.filter(|v| v.is_finite()) else { return false };
    let mut obj = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    obj.insert("busy_floor_db".into(), Value::from(v));
    write_atomic(path, &Value::Object(obj).to_string()).is_ok()
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let res = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}
