//! `desktop_ui.json`: the Rust app's own window state, in the config folder beside
//! `config.json` and `state.json`. It is never written into `state.json` (the Python app's
//! file) or `config.json`, so neither app erases the other's data.
//!
//! Format: `{"window": {"x": .., "y": .., "w": .., "h": ..}, "monitor_open": false}`. Keys
//! another version wrote are kept when saving; a missing or unreadable file means defaults.
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub const FILE_NAME: &str = "desktop_ui.json";
/// Window sizes outside this range are ignored (a corrupt file must not give a 0 px window).
pub const MIN_SIZE: f32 = 320.0;
pub const MAX_SIZE: f32 = 16384.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowGeom {
    /// outer position, screen points
    pub x: f32,
    pub y: f32,
    /// inner size, points
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiState {
    pub window: Option<WindowGeom>,
    pub monitor_open: bool,
}

/// `desktop_ui.json` in the folder of `config_path`.
pub fn path_beside(config_path: &Path) -> PathBuf {
    config_path.parent().map(|p| p.join(FILE_NAME)).unwrap_or_else(|| PathBuf::from(FILE_NAME))
}

fn num(o: &Map<String, Value>, k: &str) -> Option<f32> {
    o.get(k)?.as_f64().filter(|f| f.is_finite()).map(|f| f as f32)
}

fn geom(v: &Value) -> Option<WindowGeom> {
    let o = v.as_object()?;
    let g = WindowGeom { x: num(o, "x")?, y: num(o, "y")?, w: num(o, "w")?, h: num(o, "h")? };
    let size_ok = |s: f32| (MIN_SIZE..=MAX_SIZE).contains(&s);
    let pos_ok = |p: f32| p.abs() <= MAX_SIZE;
    (size_ok(g.w) && size_ok(g.h) && pos_ok(g.x) && pos_ok(g.y)).then_some(g)
}

pub fn load(path: &Path) -> UiState {
    let Some(Value::Object(o)) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()) else {
        return UiState::default();
    };
    UiState {
        window: o.get("window").and_then(geom),
        monitor_open: o.get("monitor_open").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// Atomic write (temporary file, then rename). Other keys already in the file are kept.
pub fn save(path: &Path, s: &UiState) -> std::io::Result<()> {
    let mut obj = match std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    match s.window {
        Some(g) => {
            let mut w = Map::new();
            for (k, v) in [("x", g.x), ("y", g.y), ("w", g.w), ("h", g.h)] {
                w.insert(k.into(), Value::from(f64::from(v.round())));
            }
            obj.insert("window".into(), Value::Object(w));
        }
        None => {
            obj.remove("window");
        }
    }
    obj.insert("monitor_open".into(), Value::Bool(s.monitor_open));
    let text = serde_json::to_string_pretty(&Value::Object(obj)).map_err(std::io::Error::other)?;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{FILE_NAME}.{}.tmp", std::process::id()));
    let r = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn lives_beside_the_config_not_in_state_json() {
        let p = path_beside(Path::new("/cfg/HF_DSSTV/config.json"));
        assert_eq!(p, Path::new("/cfg/HF_DSSTV/desktop_ui.json"));
    }

    #[test]
    fn round_trip_keeps_other_keys() {
        let d = tmp();
        let p = d.path().join(FILE_NAME);
        std::fs::write(&p, r#"{"future_key": 3}"#).unwrap();
        let s = UiState { window: Some(WindowGeom { x: -1200.0, y: 40.0, w: 1280.0, h: 860.0 }), monitor_open: true };
        save(&p, &s).unwrap();
        assert_eq!(load(&p), s);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["future_key"], 3);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1, "no temporary file left");
    }

    #[test]
    fn bad_files_give_defaults() {
        let d = tmp();
        let p = d.path().join(FILE_NAME);
        assert_eq!(load(&p), UiState::default());
        for text in ["not json", "[1]", r#"{"window": {"x": 0, "y": 0, "w": 0, "h": 600}}"#, r#"{"window": {"x": 0}}"#] {
            std::fs::write(&p, text).unwrap();
            assert_eq!(load(&p).window, None, "{text}");
        }
    }
}
