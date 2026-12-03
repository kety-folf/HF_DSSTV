use std::path::PathBuf;

use hfstation::cwid::{cw_id_audio, cw_id_seconds};
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;
use serde_json::Value;

const FS: f64 = 8000.0;
const NFFT: usize = 1 << 17;

/// Reference ITU Morse table (independent of the implementation).
fn reference(ch: char) -> &'static str {
    match ch {
        'D' => "-..",
        'E' => ".",
        'Z' => "--..",
        'L' => ".-..",
        'O' => "---",
        'G' => "--.",
        '4' => "....-",
        _ => unreachable!(),
    }
}

/// ITU units from the first element's start to the last element's end (R30).
fn units(text: &str) -> i64 {
    let mut total = 0;
    for (wi, w) in text.split(' ').enumerate() {
        if wi > 0 {
            total += 7;
        }
        for (ci, ch) in w.chars().enumerate() {
            if ci > 0 {
                total += 3;
            }
            let code = reference(ch);
            total += code.chars().map(|e| if e == '.' { 1 } else { 3 }).sum::<i64>()
                + (code.len() as i64 - 1);
        }
    }
    total
}

/// (frequencies, power) of the zero-padded spectrum, up to Nyquist.
fn power_spectrum(x: &[f32]) -> (Vec<f64>, Vec<f64>) {
    let mut buf: Vec<Complex<f64>> = (0..NFFT)
        .map(|i| Complex::new(x.get(i).copied().unwrap_or(0.0) as f64, 0.0))
        .collect();
    FftPlanner::new().plan_fft_forward(NFFT).process(&mut buf);
    let n = NFFT / 2 + 1;
    let f = (0..n).map(|k| k as f64 * FS / NFFT as f64).collect();
    let p = buf[..n].iter().map(|c| c.norm_sqr()).collect();
    (f, p)
}

fn peak_hz(x: &[f32]) -> f64 {
    let (f, p) = power_spectrum(x);
    let mut best = 0;
    for i in 1..p.len() {
        if p[i] > p[best] {
            best = i;
        }
    }
    f[best]
}

fn max_abs(x: &[f32]) -> f64 {
    x.iter().fold(0.0_f64, |m, v| m.max(v.abs() as f64))
}

#[test]
fn length_matches_itu_timing() {
    let x = cw_id_audio("ZL4DOG", 20, 1500.0, 0.25).unwrap();
    let expected = units("DE ZL4DOG") as f64 * 0.06 * FS;
    assert!((x.len() as f64 - expected).abs() <= 0.01 * expected);
}

#[test]
fn spectral_peak_at_tone() {
    let x = cw_id_audio("ZL4DOG", 20, 1500.0, 0.25).unwrap();
    assert!((peak_hz(&x) - 1500.0).abs() <= 10.0);
}

#[test]
fn minus_26_db_bandwidth() {
    let x = cw_id_audio("ZL4DOG", 20, 1500.0, 0.25).unwrap();
    let (f, p) = power_spectrum(&x);
    let pmax = p.iter().cloned().fold(0.0, f64::max);
    let thr = pmax * 10f64.powf(-26.0 / 10.0);
    let above: Vec<f64> = f.iter().zip(&p).filter(|(_, p)| **p >= thr).map(|(f, _)| *f).collect();
    let lo = above.iter().cloned().fold(f64::INFINITY, f64::min);
    let hi = above.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    assert!(hi - lo <= 500.0, "bandwidth {}", hi - lo);
}

#[test]
fn level_and_clean_edges() {
    let x = cw_id_audio("ZL4DOG", 20, 1500.0, 0.25).unwrap();
    assert!(max_abs(&x) <= 0.25 + 1e-6);
    assert!(max_abs(&x) > 0.24);
    // starts and ends at (near) zero: shaped edges, no clicks
    assert!(x[0].abs() < 0.01 && x[x.len() - 1].abs() < 0.01);
    // no sample-to-sample jump larger than a 1500 Hz sine at this level allows
    let max_step = x.windows(2).fold(0.0_f64, |m, w| m.max((w[1] - w[0]).abs() as f64));
    assert!(max_step <= 0.25 * 2.0 * std::f64::consts::PI * 1500.0 / FS * 1.01);
}

#[test]
fn custom_tone_and_rejects_bad_chars() {
    let x = cw_id_audio("ZL4DOG/P", 25, 1000.0, 0.25).unwrap();
    assert!((peak_hz(&x) - 1000.0).abs() <= 10.0);
    assert!(cw_id_audio("ZL4-DOG", 20, 1500.0, 0.25).is_err());
}

#[test]
fn rejects_bad_level_and_tone() {
    for (tone, level) in [(1500.0, 0.0), (1500.0, 1.5), (200.0, 0.25), (3500.0, 0.25)] {
        assert!(cw_id_audio("ZL4DOG", 20, tone, level).is_err(), "tone {tone} level {level}");
    }
}

#[test]
fn cw_id_seconds_matches_the_audio() {
    for (call, wpm) in [("ZL4DOG", 20u32), ("ZL4DOG/P", 25), ("ZL2BBB", 15)] {
        let secs = cw_id_seconds(call, wpm as f64).unwrap();
        let n = cw_id_audio(call, wpm, 1500.0, 0.25).unwrap().len();
        assert!((secs - n as f64 / FS).abs() <= 1.5 / FS, "{call} {wpm}");
    }
    assert!(cw_id_seconds("ZL4-DOG", 20.0).is_err());
}

#[test]
fn error_text_matches_python() {
    let msg = |c: &str| cw_id_seconds(c, 20.0).unwrap_err();
    let want = |c: &str| format!("callsign {c}: only A-Z 0-9 / can be sent in CW");
    assert_eq!(msg("ZL4-DOG"), want("'ZL4-DOG'"));
    assert_eq!(msg(""), want("''"));
    assert_eq!(msg("   "), want("'   '"));
    assert_eq!(msg("it's"), want("\"it's\""));
    assert_eq!(msg("a\"b"), want("'a\"b'"));
    assert_eq!(msg("a'b\"c"), want("'a\\'b\"c'"));
    assert_eq!(msg("a\tb\\"), want("'a\\tb\\\\'"));
    assert_eq!(msg("a\u{1}b"), want("'a\\x01b'"));
    assert_eq!(msg("caf\u{e9}"), want("'caf\u{e9}'"));
    assert_eq!(cw_id_seconds("ZL4DOG", 0.0).unwrap_err(), "wpm must be positive");
    assert_eq!(cw_id_audio("ZL4DOG", 0, 1500.0, 0.25).unwrap_err(), "wpm must be positive");
    assert_eq!(
        cw_id_audio("ZL4DOG", 20, 1500.0, 0.0).unwrap_err(),
        "level must be in (0, 1]"
    );
    assert_eq!(
        cw_id_audio("ZL4DOG", 20, 200.0, 0.25).unwrap_err(),
        "tone_hz must be in 300-3000 Hz"
    );
    // Python strips and upper-cases before sending; the message quotes the original.
    assert!(cw_id_audio("  zl4dog ", 20, 1500.0, 0.25).is_ok());
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/cwid")
}

#[test]
fn golden_audio_matches_python() {
    let index: Value =
        serde_json::from_slice(&std::fs::read(golden_dir().join("index.json")).unwrap()).unwrap();
    let cases = index.as_array().unwrap();
    assert_eq!(cases.len(), 3);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let call = c["call"].as_str().unwrap();
        let wpm = c["wpm"].as_u64().unwrap() as u32;
        let bytes = std::fs::read(golden_dir().join(format!("{name}.f32"))).unwrap();
        let want: Vec<f32> =
            bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        assert_eq!(want.len() as u64, c["samples"].as_u64().unwrap(), "{name}");
        let got =
            cw_id_audio(call, wpm, c["tone_hz"].as_f64().unwrap(), c["level"].as_f64().unwrap())
                .unwrap();
        assert_eq!(got.len(), want.len(), "{name}: length");
        let worst = got
            .iter()
            .zip(&want)
            .fold(0.0_f64, |m, (g, w)| m.max((*g as f64 - *w as f64).abs()));
        assert!(worst <= 1e-6, "{name}: worst sample error {worst}");
        let secs = cw_id_seconds(call, wpm as f64).unwrap();
        assert_eq!(secs, c["seconds"].as_f64().unwrap(), "{name}: seconds");
    }
}
