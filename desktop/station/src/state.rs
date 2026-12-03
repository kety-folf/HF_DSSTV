//! The persisted busy-detector floor in `state.json` (format of `save_busy_floor` /
//! `load_busy_floor` in `hf_dsstv/station/engine.py`): `{"busy_floor_db": <float>}`.
//!
//! Unlike Python, saving keeps any other keys already in the file, so a key another
//! program wrote is not lost (Python reads only `busy_floor_db`, so it reads ours).
//! The file is read as Python's `json` module reads it, including the `NaN`, `Infinity`
//! and `-Infinity` literals Python writes; those values are written back unchanged. A file
//! that exists but cannot be read or parsed as a JSON object is never overwritten.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};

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
    let v = parse_py_json(&text)?;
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

/// Python's non-standard number literals, each held in the parsed tree as a string that
/// cannot occur in real JSON text written by Python (it starts with a NUL character).
const LITERALS: [(&str, &str); 3] = [("-Infinity", "\u{0}-Infinity"), ("Infinity", "\u{0}Infinity"), ("NaN", "\u{0}NaN")];

/// Parse JSON text as Python's `json.loads` does, with `NaN` / `Infinity` / `-Infinity`
/// outside strings kept as sentinel strings (see [`LITERALS`]).
fn parse_py_json(text: &str) -> Option<Value> {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    let mut in_str = false;
    while let Some(c) = rest.chars().next() {
        if in_str {
            if c == '\\' {
                // the backslash and the character it escapes
                let end = rest.char_indices().nth(1).map_or(rest.len(), |(i, ch)| i + ch.len_utf8());
                out.push_str(&rest[..end]);
                rest = &rest[end..];
                continue;
            }
            if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if let Some((lit, sentinel)) = LITERALS.iter().find(|(l, _)| rest.starts_with(l)) {
            out.push_str(&Value::String((*sentinel).into()).to_string());
            rest = &rest[lit.len()..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    serde_json::from_str(&out).ok()
}

/// JSON text with the sentinel strings turned back into Python's literals.
fn to_py_json(v: &Value) -> String {
    let mut s = v.to_string();
    for (lit, sentinel) in LITERALS {
        s = s.replace(&Value::String(sentinel.into()).to_string(), lit);
    }
    s
}

/// Write the floor (only a finite value; `false` otherwise or on an I/O error). Atomic:
/// a temporary file beside `path`, then a rename. Other keys already in the file are kept.
/// A file that exists but cannot be read or is not a JSON object (as Python reads it) is
/// left alone and `false` returned; an empty file counts as no file.
pub fn save_busy_floor(path: &Path, floor_db: Option<f64>) -> bool {
    let Some(v) = floor_db.filter(|v| v.is_finite()) else { return false };
    let mut obj = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(_) => return false,
        Ok(t) if t.trim().is_empty() => Map::new(),
        Ok(t) => match parse_py_json(&t) {
            Some(Value::Object(m)) => m,
            _ => return false,
        },
    };
    obj.insert("busy_floor_db".into(), Value::from(v));
    write_atomic(path, &to_py_json(&Value::Object(obj))).is_ok()
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{name}.{}.{n}.tmp", std::process::id()));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_literals_round_trip() {
        let v = parse_py_json(r#"{"a": NaN, "b": [Infinity, -Infinity], "s": "NaN \"Infinity\" x"}"#).unwrap();
        assert_eq!(v["s"], "NaN \"Infinity\" x"); // literals inside strings are untouched
        assert_eq!(to_py_json(&v), r#"{"a":NaN,"b":[Infinity,-Infinity],"s":"NaN \"Infinity\" x"}"#);
    }

    #[test]
    fn temp_names_are_unique_per_call() {
        let d = std::env::temp_dir().join(format!("hfstation_state_{}", std::process::id()));
        let p = d.join("state.json");
        let before = TMP_COUNTER.load(Ordering::Relaxed);
        assert!(save_busy_floor(&p, Some(-1.0)));
        assert!(save_busy_floor(&p, Some(-2.0)));
        assert!(TMP_COUNTER.load(Ordering::Relaxed) >= before + 2);
        assert_eq!(load_busy_floor(&p), Some(-2.0));
        // no temporary file is left behind
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().filter_map(|e| e.ok()).collect();
        assert_eq!(left.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
