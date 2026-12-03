//! Cross-decode: the Rust station against the Python app and against off-air recordings.
//!
//! - Rust station TX audio (the sender's `MemoryAudio` output of a loopback run, written to a
//!   WAV) -> `python -m hf_dsstv.tools rx` decodes byte-identical WebP payloads.
//! - `python -m hf_dsstv.tools tx` WAV (48 kHz, as the Python app writes it) -> the Rust
//!   station's receive path gives the same WebP payloads as Python's own `rx`.
//! - The same noisy audio (Python's `tools sim`) is decoded by both; Rust loses nothing Python gets.
//! - The two tracked off-air KiwiSDR recordings decode with at least `OFFAIR_MIN` frames and
//!   pictures/strips (numbers from build/android/core/tests/golden/cross_decode.py).
//!
//! Tests that need Python read the interpreter path from `HF_DSSTV_PY` and skip (with a printed
//! reason) when it is unset. Run them with
//! `$env:HF_DSSTV_PY = "$PWD\.venv\Scripts\python.exe"` from the repo root.
use std::path::{Path, PathBuf};
use std::process::Command;

use hfcore::modem::frames::FrameReceiver;
use hfcore::modem::params::{profile_by_name, DEFAULT_CENTER_HZ};
use hfstation::events::StationEvent;
use hfstation::loopback::{read_wav_8k, run_loopback_with, station_rx, write_wav_8k, LoopbackOptions};
use hfstation::picture::SizePreset;
use image::{Rgb, RgbImage};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// The Python interpreter, or `None` (printed) when `HF_DSSTV_PY` is unset.
fn python() -> Option<PathBuf> {
    match std::env::var_os("HF_DSSTV_PY") {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            eprintln!("SKIPPED: HF_DSSTV_PY is not set (path of the Python interpreter of the reference app)");
            None
        }
    }
}

/// `python -m hf_dsstv.tools <args>` from the repo root; (exit code, stdout).
fn py_tools(py: &Path, args: &[&std::ffi::OsStr]) -> (i32, String) {
    let o = Command::new(py)
        .current_dir(repo_root())
        .args(["-m", "hf_dsstv.tools"])
        .args(args)
        .output()
        .expect("cannot start the Python interpreter");
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned())
}

fn os(s: &str) -> &std::ffi::OsStr {
    std::ffi::OsStr::new(s)
}

/// The picture's bytes as Python's `rx` saved them: the `.webp` files in `dir` as
/// (strip index or 0, bytes), in band order. Whole pictures are `<stem>.webp`, bands
/// `<stem>_sNN.webp`.
fn python_rx_webps(dir: &Path) -> Vec<(u8, Vec<u8>)> {
    let mut v: Vec<(u8, Vec<u8>)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "webp"))
                .map(|p| {
                    let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
                    let idx = stem.rsplit_once("_s").and_then(|(_, n)| n.parse::<u8>().ok()).unwrap_or(0);
                    (idx, std::fs::read(&p).unwrap())
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn station_webps(ev: &[StationEvent]) -> Vec<(u8, Vec<u8>)> {
    let mut v: Vec<(u8, Vec<u8>)> = ev
        .iter()
        .filter_map(|e| match e {
            StationEvent::RxImage { header, webp, .. } => Some((header.strip_index, webp.clone())),
            _ => None,
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// A 160x120 picture with structure (gradient, blocks, noise) so the WebP is a few KB.
fn synth_png(path: &Path) {
    let mut s = 5u32;
    let mut noise = move || {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        ((s >> 16) % 13) as i32 - 6
    };
    let mut img = RgbImage::new(160, 120);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let mut c = [x as i32 * 255 / 159, y as i32 * 255 / 119, (x + y) as i32 * 255 / 278];
        if (30..70).contains(&y) && (40..100).contains(&x) {
            c = [230, 40, 40];
        }
        if (80..110).contains(&y) && (10..60).contains(&x) {
            c = [if ((x / 6 + y / 6) % 2) == 0 { 255 } else { 0 }; 3];
        }
        *p = Rgb(c.map(|v| (v + noise()).clamp(0, 255) as u8));
    }
    img.save(path).unwrap();
}

fn small_opts(dir: &Path) -> LoopbackOptions {
    LoopbackOptions { preset: SizePreset::Small, save_dir: Some(dir.to_path_buf()), ..Default::default() }
}

/// Run the loopback for the sender's over WAV; returns (WAV path, the listener's own decode).
fn rust_tx(dir: &Path, img: &Path, profile: &str, strips: Option<u16>) -> (PathBuf, Vec<(u8, Vec<u8>)>) {
    let pid = profile_by_name(profile).unwrap().id;
    let r = run_loopback_with(img, "ZL1ABC", "ZL2BBB", 40.0, "awgn", 0.0, 0.0, 0, pid, strips, &small_opts(dir));
    assert!(r.success, "{profile} {strips:?}: {:?}", r.failure);
    (r.overs[0].clone(), station_webps(&r.b_events.iter().map(|(_, e)| e.clone()).collect::<Vec<_>>()))
}

// ---------------------------------------------------------------- Rust TX -> Python RX
#[test]
fn test_saved_overs_decode_with_plan1_rx() {
    let Some(py) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let img = d.path().join("synth.png");
    synth_png(&img);
    // every profile, whole and striped: Python's rx must hand back the very bytes the Rust
    // listener received (and so the bytes the Rust sender encoded)
    for profile in ["ROBUST", "STANDARD", "FAST", "HYPER", "PSK8", "QAM32"] {
        for strips in [None, Some(16u16)] {
            let dir = d.path().join(format!("{profile}_{}", strips.is_some()));
            let (wav, rust_got) = rust_tx(&dir, &img, profile, strips);
            assert!(!rust_got.is_empty());
            let out = dir.join("py_rx");
            let (code, stdout) = py_tools(&py, &[os("rx"), wav.as_os_str(), out.as_os_str()]);
            assert_eq!(code, 0, "{profile} {strips:?}: python rx failed: {stdout}");
            let py_got = python_rx_webps(&out);
            assert_eq!(py_got, rust_got, "{profile} {strips:?}: WebP payloads differ");
            if strips.is_some() {
                assert_eq!(py_got.len(), 8, "{profile}: 120 rows / 16 = 8 bands");
            } else {
                assert_eq!(py_got.len(), 1);
            }
        }
    }
}

// ---------------------------------------------------------------- Python TX -> Rust RX
#[test]
fn python_tx_decodes_in_the_rust_station_with_identical_webp() {
    let Some(py) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let img = d.path().join("synth.png");
    synth_png(&img);
    for (label, extra, n_expect) in [("whole", vec![], 1usize), ("strips16", vec![os("--strips"), os("16")], 8)] {
        let wav = d.path().join(format!("py_{label}.wav"));
        let mut args = vec![os("tx"), img.as_os_str(), wav.as_os_str(), os("--call"), os("ZL1ABC"), os("--preset"), os("SMALL")];
        args.extend(extra);
        let (code, out) = py_tools(&py, &args);
        assert_eq!(code, 0, "python tx failed: {out}");
        // the file is 48 kHz (what the Python app writes): the reader resamples to 8 kHz
        let spec = hound::WavReader::open(&wav).unwrap().spec();
        assert_eq!(spec.sample_rate, 48000);
        let rust_got = station_webps(&station_rx(&read_wav_8k(&wav).unwrap(), 10.0).unwrap());
        let pyrx = d.path().join(format!("pyrx_{label}"));
        let (pcode, pout) = py_tools(&py, &[os("rx"), wav.as_os_str(), pyrx.as_os_str()]);
        assert_eq!(pcode, 0, "python rx failed: {pout}");
        let py_got = python_rx_webps(&pyrx);
        assert_eq!(rust_got.len(), n_expect, "{label}: rust pictures");
        assert_eq!(rust_got, py_got, "{label}: WebP payloads differ");
    }
}

// ---------------------------------------------------------------- noisy audio, both decoders
/// 320x240 noisy gradient (sigma 10, seed 1): the picture of the loopback matrix.
fn matrix_picture(path: &Path) {
    use rand_chacha::rand_core::SeedableRng;
    use rand_distr::{Distribution, Normal};
    let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(1);
    let n = Normal::new(0.0, 10.0).unwrap();
    let (w, h) = (320u32, 240u32);
    let mut img = RgbImage::new(w, h);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let base = [
            x as f64 * 255.0 / (w - 1) as f64,
            y as f64 * 255.0 / (h - 1) as f64,
            (x + y) as f64 * 255.0 / (w + h - 2) as f64,
        ];
        *p = Rgb(base.map(|b| (b + n.sample(&mut rng)).clamp(0.0, 255.0) as u8));
    }
    img.save(path).unwrap();
}

/// `python rx` exits 0 (a picture complete) or 2 (decoded something, no complete picture, which is
/// what a lost band gives); anything else is a crash.
fn assert_py_rx_ran(code: i32, out: &str, what: &str) {
    assert!(code == 0 || code == 2, "{what}: python rx exit {code}: {out}");
}

/// The Rust station's over (clean, `profile`, 16-row strips) goes through Python's `sim`
/// (`snr_db`, "good", each seed); both receivers decode that very file. Returns per seed
/// (python bands, rust bands, bands sent) after asserting what holds for any input.
fn noisy_parity(py: &Path, d: &Path, img: &Path, preset: SizePreset, profile: &str, snr_db: f64, seeds: &[u64])
    -> Vec<(usize, usize, usize)>
{
    let pid = profile_by_name(profile).unwrap().id;
    let dir = d.join(profile);
    let opts = LoopbackOptions { preset, save_dir: Some(dir.clone()), max_s: 1800.0, ..Default::default() };
    let r = run_loopback_with(img, "ZL1ABC", "ZL2BBB", 40.0, "awgn", 0.0, 0.0, 0, pid, Some(16), &opts);
    assert!(r.success, "{profile}: {:?}", r.failure);
    let clean = r.overs[0].clone();
    let sent = station_webps(&r.b_events.iter().map(|(_, e)| e.clone()).collect::<Vec<_>>());
    let mut rows = Vec::new();
    for &seed in seeds {
        let noisy = dir.join(format!("noisy{seed}.wav"));
        let (code, out) = py_tools(
            py,
            &[os("sim"), clean.as_os_str(), noisy.as_os_str(), os("--snr"), os(&snr_db.to_string()),
              os("--channel"), os("good"), os("--seed"), os(&seed.to_string())],
        );
        assert_eq!(code, 0, "python sim failed: {out}");
        let pyrx = dir.join(format!("pyrx{seed}"));
        let (pcode, pout) = py_tools(py, &[os("rx"), noisy.as_os_str(), pyrx.as_os_str()]);
        assert_py_rx_ran(pcode, &pout, &format!("{profile} seed {seed}"));
        let py_got = python_rx_webps(&pyrx);
        assert!(!py_got.is_empty(), "{profile} seed {seed}: python decoded nothing");
        let rust_got = station_webps(&station_rx(&read_wav_8k(&noisy).unwrap(), 10.0).unwrap());
        eprintln!(
            "{profile} {snr_db} dB seed {seed}: python {} bands, rust {} bands, sent {}",
            py_got.len(), rust_got.len(), sent.len()
        );
        assert!(rust_got.iter().all(|b| sent.contains(b)), "a decoded band is not one that was sent");
        rows.push((py_got.len(), rust_got.len(), sent.len()));
    }
    rows
}

/// Rust gets at least as many bands as Python from the same noisy file (11 dB, small picture).
#[test]
fn rust_decodes_at_least_what_python_decodes_on_noisy_audio() {
    let Some(py) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let img = d.path().join("synth.png");
    synth_png(&img);
    for profile in ["HYPER", "QAM32"] {
        for (i, (p, r, _)) in noisy_parity(&py, d.path(), &img, SizePreset::Small, profile, 11.0, &[0, 1, 2]).iter().enumerate() {
            assert!(r >= p, "{profile} seed {i}: rust {r} < python {p}");
        }
    }
}

/// Ruling R9 evidence: HYPER and QAM32 16-row strips fail at 15 dB "good" in the loopback matrix
/// (QVGA gradient picture, seeds 0-3). The same condition, run through Python's simulator and
/// decoded by both receivers, must show Python losing bands too, and Rust within one band of it.
#[test]
fn hyper_and_qam32_strips_at_15_db_python_loses_bands_too() {
    let Some(py) = python() else { return };
    let d = tempfile::tempdir().unwrap();
    let img = d.path().join("gradient.png");
    matrix_picture(&img);
    for profile in ["HYPER", "QAM32"] {
        let rows = noisy_parity(&py, d.path(), &img, SizePreset::Qvga, profile, 15.0, &[0, 1, 2, 3]);
        assert!(rows.iter().any(|(p, _, sent)| p < sent), "{profile}: python lost no band on any seed: {rows:?}");
        for (seed, (p, r, _)) in rows.iter().enumerate() {
            assert!(p.abs_diff(*r) <= 1, "{profile} seed {seed}: python {p} vs rust {r}: {rows:?}");
        }
    }
}


// ---------------------------------------------------------------- off-air recordings
/// (file, frames with at least one codeword decoded, completed pictures/strips): the minimums of
/// `OFFAIR_MIN` in build/android/core/tests/golden/cross_decode.py (Python and hfcore agreed exactly).
const OFFAIR_MIN: [(&str, usize, usize); 2] = [
    ("offair_PSK8_7081kHz_20261128.wav", 49, 6),
    ("offair_ROBUST_zl2bkw_kiwisdr.wav", 146, 8),
];

#[test]
fn offair_recordings_decode_with_at_least_offair_min() {
    let dir = repo_root().join("build/android/core/tests/golden/offair");
    for (name, min_frames, min_pics) in OFFAIR_MIN {
        let path = dir.join(name);
        assert!(path.exists(), "tracked recording missing: {}", path.display());
        let audio = read_wav_8k(&path).unwrap();
        // frames with a codeword ok: the modem receiver, as cross_decode.py counts them
        let mut frx = FrameReceiver::new(DEFAULT_CENTER_HZ);
        let x: Vec<f64> = audio.iter().map(|&v| v as f64).collect();
        let mut frames = Vec::new();
        for c in x.chunks(8000) {
            frames.extend(frx.feed(c));
        }
        frames.extend(frx.flush());
        let ok_frames = frames.iter().filter(|f| f.payloads.iter().any(|p| p.is_some())).count();
        // pictures/strips: the station's receive path
        let ev = station_rx(&audio, 15.0).unwrap();
        let pics = ev.iter().filter(|e| matches!(e, StationEvent::RxImage { .. })).count();
        eprintln!("{name}: frames with a codeword {ok_frames} (min {min_frames}), pictures/strips {pics} (min {min_pics})");
        assert!(ok_frames >= min_frames, "{name}: {ok_frames} frames < {min_frames}");
        assert!(pics >= min_pics, "{name}: {pics} pictures/strips < {min_pics}");
    }
}

#[test]
fn wav_round_trip_is_16_bit_8k() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.wav");
    let x: Vec<f32> = (0..800).map(|i| (i as f32 / 800.0 * 6.28).sin() * 0.5).collect();
    write_wav_8k(&p, &x).unwrap();
    let spec = hound::WavReader::open(&p).unwrap().spec();
    assert_eq!((spec.channels, spec.sample_rate, spec.bits_per_sample), (1, 8000, 16));
    let y = read_wav_8k(&p).unwrap();
    assert_eq!(y.len(), x.len());
    assert!(x.iter().zip(&y).all(|(a, b)| (a - b).abs() < 1e-4));
}
