//! Band-segment table and the TX segment guard.

use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use crate::rigmode::py_strip;

const NZ_SEGMENTS_JSON: &str = include_str!("../data/nz_segments.json");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub band: String,
    pub start_hz: i64,
    pub end_hz: i64,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentTable {
    pub segments: Vec<Segment>,
    pub source: String,
    pub verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardResult {
    pub ok: bool,
    pub reason: String,
}

pub const NO_READOUT: &str = "no frequency readout \u{2014} check you are in a digital segment";
pub const UNVERIFIED_PREFIX: &str = "segment table not verified: ";

/// Python truthiness of a JSON value (for `bool(data.get("verified", False))`).
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map_or(true, |f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python `str(x)` for the common JSON values; strings pass through unchanged.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

/// Python `int(x)` for a JSON value.
fn py_int(v: &Value, key: &str) -> Result<i64, String> {
    let err = || format!("segment field {key}: not an integer");
    match v {
        Value::Bool(b) => Ok(*b as i64),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => match n.as_f64() {
                Some(f) if f.is_finite() && f.abs() < 9.0e18 => Ok(f.trunc() as i64),
                _ => Err(err()),
            },
        },
        Value::String(s) => py_strip(s).replace('_', "").parse::<i64>().map_err(|_| err()),
        _ => Err(err()),
    }
}

pub fn load_segments(p: Option<&Path>) -> Result<SegmentTable, String> {
    let owned;
    let text: &str = match p {
        None => NZ_SEGMENTS_JSON,
        Some(path) => {
            owned = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read segment file {}: {e}", path.display()))?;
            &owned
        }
    };
    let data: Value =
        serde_json::from_str(text).map_err(|e| format!("invalid segment file: {e}"))?;
    let obj = data.as_object().ok_or("invalid segment file: top level is not an object")?;
    let mut segments = Vec::new();
    match obj.get("segments") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let s = item.as_object().ok_or("invalid segment file: segment is not an object")?;
                let field = |k: &str| s.get(k).ok_or_else(|| format!("segment missing field {k}"));
                segments.push(Segment {
                    band: py_str(field("band")?),
                    start_hz: py_int(field("start_hz")?, "start_hz")?,
                    end_hz: py_int(field("end_hz")?, "end_hz")?,
                    note: s.get("note").map(py_str).unwrap_or_default(),
                });
            }
        }
        Some(_) => return Err("invalid segment file: segments is not a list".into()),
    }
    Ok(SegmentTable {
        segments,
        source: obj.get("source").map(py_str).unwrap_or_default(),
        verified: obj.get("verified").map_or(false, truthy),
    })
}

/// Python's `LSB|-L(?![A-Z0-9])`, without the lookahead: "-L" counts when it is followed
/// by a character outside A-Z0-9, or by the end of the string.
fn lsb_token() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"LSB|-L(?:[^A-Z0-9]|$)").expect("static regex"))
}

/// "LSB" or "USB" for the rig's reported mode, for the segment guard.
///
/// LSB when the mode names it: "LSB" anywhere in it (LSB, LSB-D, LSB-D1, PKTLSB) or an
/// "-L" suffix token (Yaesu DATA-L, RTTY-L, CW-L). Everything else is checked as USB,
/// including modes whose sideband cannot be told from the name alone. This only places
/// the signal; whether the mode is allowed at all is the mode guard's job.
pub fn sideband_of(mode: Option<&str>) -> &'static str {
    let m = py_strip(mode.unwrap_or("")).to_uppercase();
    if lsb_token().is_match(&m) {
        "LSB"
    } else {
        "USB"
    }
}

/// Python `f"{x:.3f}"`.
fn fmt3(x: f64) -> String {
    if x.is_nan() {
        "nan".into()
    } else if x.is_infinite() {
        if x < 0.0 { "-inf".into() } else { "inf".into() }
    } else {
        format!("{x:.3}")
    }
}

pub fn check_segment(
    table: &SegmentTable,
    dial_hz: Option<f64>,
    sideband: &str,
    center_hz: f64,
    half_bw_hz: f64,
) -> GuardResult {
    let Some(dial) = dial_hz else {
        return GuardResult { ok: true, reason: NO_READOUT.into() };
    };
    let (lo, hi) = if sideband.to_uppercase() == "LSB" {
        (dial - center_hz - half_bw_hz, dial - center_hz + half_bw_hz)
    } else {
        (dial + center_hz - half_bw_hz, dial + center_hz + half_bw_hz)
    };
    let span = format!("{}-{} kHz", fmt3(lo / 1e3), fmt3(hi / 1e3));
    let seg = table.segments.iter().find(|s| s.start_hz as f64 <= lo && hi <= s.end_hz as f64);
    let (ok, mut reason) = match seg {
        Some(s) => (true, format!("{span} inside {} segment", s.band)),
        None => (false, format!("{span} is not inside any digital segment")),
    };
    if !table.verified {
        // Unverified table: still checked, but warn only, never block (R34).
        if table.segments.is_empty() {
            reason = format!(
                "{span}; no segments listed ({}) \u{2014} check you are in a digital segment",
                table.source
            );
        } else if !ok {
            reason.push_str(" \u{2014} TX allowed, check the band plan");
        }
        return GuardResult { ok: true, reason: format!("{UNVERIFIED_PREFIX}{reason}") };
    }
    GuardResult { ok, reason }
}
