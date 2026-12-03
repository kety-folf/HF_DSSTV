//! CW (Morse) identification audio at the modem rate.
//!
//! ITU timing: dot = 1.2/wpm s, dash 3, intra-char gap 1, inter-char gap 3, word gap 7 units.
//! Audio runs from the first element's start to the last element's end; 5 ms raised-cosine
//! edges sit inside each element. Port of `hf_dsstv/station/cwid.py`.

use std::f64::consts::PI;

const FS: f64 = 8000.0;
const EDGE_S: f64 = 0.005;

fn morse(c: char) -> Option<&'static str> {
    Some(match c {
        'A' => ".-",
        'B' => "-...",
        'C' => "-.-.",
        'D' => "-..",
        'E' => ".",
        'F' => "..-.",
        'G' => "--.",
        'H' => "....",
        'I' => "..",
        'J' => ".---",
        'K' => "-.-",
        'L' => ".-..",
        'M' => "--",
        'N' => "-.",
        'O' => "---",
        'P' => ".--.",
        'Q' => "--.-",
        'R' => ".-.",
        'S' => "...",
        'T' => "-",
        'U' => "..-",
        'V' => "...-",
        'W' => ".--",
        'X' => "-..-",
        'Y' => "-.--",
        'Z' => "--..",
        '0' => "-----",
        '1' => ".----",
        '2' => "..---",
        '3' => "...--",
        '4' => "....-",
        '5' => ".....",
        '6' => "-....",
        '7' => "--...",
        '8' => "---..",
        '9' => "----.",
        '/' => "-..-.",
        _ => return None,
    })
}

/// (key_down, units) runs, first element start to last element end. `text` holds only
/// sendable characters and single spaces.
fn keying(text: &str) -> Vec<(bool, u32)> {
    let mut runs = Vec::new();
    for (wi, word) in text.split(' ').enumerate() {
        if wi > 0 {
            runs.push((false, 7));
        }
        for (ci, ch) in word.chars().enumerate() {
            if ci > 0 {
                runs.push((false, 3));
            }
            for (ei, el) in morse(ch).unwrap_or("").chars().enumerate() {
                if ei > 0 {
                    runs.push((false, 1));
                }
                runs.push((true, if el == '.' { 1 } else { 3 }));
            }
        }
    }
    runs
}

/// Python `str.strip()` whitespace (differs from Rust's `trim` for U+001C..U+001F).
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python `repr()` of a str.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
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
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Normalised callsign ("strip + upper"), or Python's error text.
fn sendable(callsign: &str) -> Result<String, String> {
    let call = callsign.trim_matches(is_py_space).to_uppercase();
    if call.is_empty() || call.chars().any(|c| morse(c).is_none()) {
        return Err(format!("callsign {}: only A-Z 0-9 / can be sent in CW", py_repr(callsign)));
    }
    Ok(call)
}

/// Duration of `cw_id_audio(callsign, wpm)` in seconds (no audio built). Errors for a callsign
/// that cannot be sent in CW or wpm <= 0.
pub fn cw_id_seconds(call: &str, wpm: f64) -> Result<f64, String> {
    let call = sendable(call)?;
    if wpm <= 0.0 {
        return Err("wpm must be positive".to_string());
    }
    let units: u32 = keying(&format!("DE {call}")).iter().map(|r| r.1).sum();
    Ok(units as f64 * 1.2 / wpm)
}

/// 8 kHz Morse of `"DE " + call`; peak amplitude `level`.
pub fn cw_id_audio(call: &str, wpm: u32, tone_hz: f64, level: f64) -> Result<Vec<f32>, String> {
    let call = sendable(call)?;
    if wpm == 0 {
        return Err("wpm must be positive".to_string());
    }
    if !(0.0 < level && level <= 1.0) {
        return Err("level must be in (0, 1]".to_string());
    }
    if !(300.0..=3000.0).contains(&tone_hz) {
        return Err("tone_hz must be in 300-3000 Hz".to_string());
    }
    let unit = 1.2 / wpm as f64 * FS; // samples per unit (fractional)
    let runs = keying(&format!("DE {call}"));
    let total_units: u32 = runs.iter().map(|r| r.1).sum();
    let total = (total_units as f64 * unit).round_ties_even() as usize;
    let mut env = vec![0.0_f64; total];
    let ne = ((EDGE_S * FS).round_ties_even() as usize).max(1);
    let ramp: Vec<f64> =
        (0..ne).map(|i| 0.5 - 0.5 * (PI * (i as f64 + 0.5) / ne as f64).cos()).collect();
    let mut pos = 0u32;
    for (down, units) in runs {
        let a = (pos as f64 * unit).round_ties_even() as usize;
        pos += units;
        let b = (pos as f64 * unit).round_ties_even() as usize;
        if !down {
            continue;
        }
        let n = b - a;
        let k = ne.min(n / 2);
        let seg = &mut env[a..b];
        seg.fill(1.0);
        for i in 0..k {
            // numpy: ramp[linspace(0, ne - 1, k).astype(int)] when the element is too short.
            let src = if k == ne {
                i
            } else if k == 1 {
                0
            } else if i + 1 == k {
                ne - 1
            } else {
                (i as f64 * ((ne - 1) as f64 / (k - 1) as f64)) as usize
            };
            seg[i] = ramp[src];
        }
        for i in 0..k {
            seg[n - 1 - i] = seg[i];
        }
    }
    Ok((0..total)
        .map(|i| (level * env[i] * (2.0 * PI * tone_hz * (i as f64 / FS)).sin()) as f32)
        .collect())
}
