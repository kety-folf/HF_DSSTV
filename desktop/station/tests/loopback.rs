//! Two-station loopback over the channel simulator (port of the broadcast cases of
//! tests/station/test_loopback.py, same names), plus the six-profile x whole/strips matrix.
//!
//! Skipped (they need connected-mode ARQ, phase 2): test_small_connected_transfer_end_to_end,
//! test_saved_over_is_as_played_with_silence (a connected run; the broadcast WAV layout is
//! checked in test_saved_over_wav_layout instead), test_drop_hook_sees_global_index_call_and_messages,
//! test_lost_accept_retry, test_lost_first_ack, test_lost_final_ack_still_ends, test_lost_data_over,
//! test_no_callee_fails_cleanly, test_ask_mode_accept, test_cli_loopback,
//! test_cli_loopback_failure_exit_code (Python CLI), test_connected_transfer_good_channel,
//! test_moderate_channel_completes, test_lost_final_ack_5kb, test_moderate_seed9_robust_completes_with_margin,
//! test_robust_7kb_not_cut_off_by_timeout (all connected), and the CW ID cases that need a
//! connected disconnect (test_cw_id_on_both_stations_never_collides, test_frame_before_a_cw_id_decodes,
//! test_slow_caller_cw_id_never_collides). `test_saved_overs_decode_with_plan1_rx` lives in
//! tests/cross_decode.rs (it needs the Python interpreter).
use std::path::{Path, PathBuf};

use hfcore::modem::params::{profile_by_name, FS, PROFILES};
use hfstation::events::StationEvent;
use hfstation::loopback::{
    read_wav_8k, run_loopback, run_loopback_with, station_rx, LoopbackOptions, LoopbackResult,
};
use hfstation::picture::{compress_webp, encode_strips, load_image, prepare_image, SizePreset};
use image::{Rgb, RgbImage};
use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha8Rng;
use rand_distr::{Distribution, Normal};

// ---------------------------------------------------------------- helpers
fn gradient(w: u32, h: u32, sigma: f64, seed: u64) -> RgbImage {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let n = Normal::new(0.0, sigma).unwrap();
    let mut img = RgbImage::new(w, h);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let base = [
            x as f64 * 255.0 / (w - 1) as f64,
            y as f64 * 255.0 / (h - 1) as f64,
            (x + y) as f64 * 255.0 / (w + h - 2) as f64,
        ];
        *p = Rgb(base.map(|b| (b + n.sample(&mut rng)).clamp(0.0, 255.0) as u8));
    }
    img
}

/// Photo-like 320x240 noisy gradient (sigma 10).
fn test_picture(dir: &Path) -> PathBuf {
    let p = dir.join("gradient.png");
    if !p.exists() {
        gradient(320, 240, 10.0, 1).save(&p).unwrap();
    }
    p
}

/// A tiny picture for the fast protocol tests.
fn small_picture(dir: &Path) -> PathBuf {
    let p = dir.join("small.png");
    if !p.exists() {
        gradient(160, 120, 0.0, 1).save(&p).unwrap();
    }
    p
}

fn webp_of(path: &Path, preset: SizePreset) -> Vec<u8> {
    compress_webp(&prepare_image(&load_image(path).unwrap(), preset), 60)
}

fn rx_images(ev: &[(f64, StationEvent)]) -> Vec<(&hfcore::picture::transfer::ImageHeader, &Vec<u8>)> {
    ev.iter()
        .filter_map(|(_, e)| match e {
            StationEvent::RxImage { header, webp, .. } => Some((header, webp)),
            _ => None,
        })
        .collect()
}

fn small() -> LoopbackOptions {
    LoopbackOptions { preset: SizePreset::Small, ..Default::default() }
}

fn run_small(img: &Path, snr: f64, channel: &str, pid: u8, strips: Option<u16>, seed: u64) -> LoopbackResult {
    run_loopback_with(img, "ZL1AAA", "ZL2BBB", snr, channel, 0.0, 0.0, seed, pid, strips, &small())
}

fn pid(name: &str) -> u8 {
    profile_by_name(name).unwrap().id
}

// ---------------------------------------------------------------- test picture
#[test]
fn test_test_picture_is_about_5kb() {
    // Python pins 4000..5500 bytes for numpy's noise; this picture uses a different (seeded)
    // noise generator, so only the order of magnitude is meaningful.
    let d = tempfile::tempdir().unwrap();
    let n = webp_of(&test_picture(d.path()), SizePreset::Qvga).len();
    assert!((3000..=7500).contains(&n), "{n} bytes");
}

// ---------------------------------------------------------------- fast broadcast runs
#[test]
fn test_broadcast_small() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let overs = d.path().join("overs");
    let opts = LoopbackOptions { save_dir: Some(overs.clone()), ..small() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 10.0, "moderate", 0.0, 0.0, 0, pid("STANDARD"), Some(16), &opts);
    assert!(r.success, "{:?}", r.failure);
    assert_eq!(r.overs.len(), 1);
    assert_eq!(r.over_log[0].call, "ZL1AAA");
    let bands = encode_strips(&prepare_image(&load_image(&img).unwrap(), SizePreset::Small), 60, 16);
    let got = rx_images(&r.b_events);
    let mut idx: Vec<u8> =
        got.iter().filter(|(h, w)| **w == bands[h.strip_index as usize]).map(|(h, _)| h.strip_index).collect();
    idx.sort();
    idx.dedup();
    assert_eq!(idx, (0..bands.len() as u8).collect::<Vec<_>>());
    assert_eq!(r.collisions, 0);
    assert!(0.0 < r.airtime_s && r.airtime_s <= r.elapsed_s + 15.0);
    assert_eq!(r.profile.as_deref(), Some("STANDARD"));
    assert!(r.transfer_timeout_s.is_none());
    // the sender never decodes its own over
    assert!(rx_images(&r.a_events).is_empty());
}

#[test]
fn test_saved_over_wav_layout() {
    // the saved over is the audio as played (peak = tx_level) with 0.5 s of silence each side
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let opts = LoopbackOptions { save_dir: Some(d.path().join("overs")), ..small() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, pid("STANDARD"), Some(16), &opts);
    assert!(r.success, "{:?}", r.failure);
    assert_eq!(r.overs[0].file_name().unwrap().to_string_lossy(), "over_00_ZL1AAA.wav");
    let spec = hound::WavReader::open(&r.overs[0]).unwrap().spec();
    assert_eq!((spec.channels, spec.sample_rate, spec.bits_per_sample), (1, 8000, 16));
    let x = read_wav_8k(&r.overs[0]).unwrap();
    assert!((x.len() as f64 / FS as f64 - (r.over_log[0].duration_s + 1.0)).abs() < 0.01);
    let pad = (0.45 * FS as f64) as usize;
    assert!(x[..pad].iter().all(|v| v.abs() < 1e-3));
    assert!(x[x.len() - pad..].iter().all(|v| v.abs() < 1e-3));
    let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    assert!((0.4..0.6).contains(&peak), "{peak}");
}

#[test]
fn test_saved_overs_decode_with_a_fresh_station() {
    // the saved WAV, read back, gives every band to an independent listening station
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let opts = LoopbackOptions { save_dir: Some(d.path().join("overs")), ..small() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, pid("STANDARD"), Some(16), &opts);
    assert!(r.success, "{:?}", r.failure);
    let ev = station_rx(&read_wav_8k(&r.overs[0]).unwrap(), 5.0).unwrap();
    let bands = encode_strips(&prepare_image(&load_image(&img).unwrap(), SizePreset::Small), 60, 16);
    let mut got: Vec<(u8, Vec<u8>)> = ev
        .iter()
        .filter_map(|e| match e {
            StationEvent::RxImage { header, webp, .. } => Some((header.strip_index, webp.clone())),
            _ => None,
        })
        .collect();
    got.sort();
    assert_eq!(got, bands.into_iter().enumerate().map(|(i, b)| (i as u8, b)).collect::<Vec<_>>());
}

#[test]
fn test_loopback_is_deterministic() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let a = run_small(&img, 12.0, "moderate", pid("STANDARD"), Some(16), 3);
    let b = run_small(&img, 12.0, "moderate", pid("STANDARD"), Some(16), 3);
    assert!(a.success && b.success);
    assert_eq!(a.elapsed_s, b.elapsed_s);
    assert_eq!(a.airtime_s, b.airtime_s);
    assert_eq!(a.over_log, b.over_log);
    assert_eq!(rx_images(&a.b_events).len(), rx_images(&b.b_events).len());
    let bytes = |r: &LoopbackResult| rx_images(&r.b_events).iter().map(|(h, w)| (h.strip_index, (*w).clone())).collect::<Vec<_>>();
    assert_eq!(bytes(&a), bytes(&b));
}

#[test]
fn unknown_channel_and_missing_image_fail_cleanly() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let r = run_small(&img, 15.0, "no-such-channel", 1, Some(16), 0);
    assert!(!r.success && r.failure.unwrap().contains("unknown channel"));
    let r = run_loopback_with(
        &d.path().join("missing.png"), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 1, None, &small(),
    );
    assert!(!r.success && r.failure.is_some());
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 99, None, &small());
    assert!(!r.success && r.failure.is_some()); // unknown profile id
}

#[test]
fn a_hopeless_channel_reports_failure_not_success() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let r = run_small(&img, -15.0, "awgn", pid("FAST"), None, 0);
    assert!(!r.success);
    assert_eq!(r.failure.as_deref(), Some("the listener did not decode the picture"));
}

// ---------------------------------------------------------------- 5 KB picture runs
#[test]
fn test_broadcast_mode() {
    let d = tempfile::tempdir().unwrap();
    let r = run_loopback(&test_picture(d.path()), "ZL1AAA", "ZL2BBB", 10.0, "moderate", 0.0, 0.0, 0, pid("STANDARD"), Some(16));
    assert!(r.success, "{:?}", r.failure);
    assert_eq!(r.collisions, 0);
}

// ---------------------------------------------------------------- the six-profile matrix
/// A broadcast has no retransmission, so a strips run only completes if every band survives the
/// fading "good" channel first time. At 15 dB that holds for ROBUST, STANDARD, FAST and PSK8 but
/// not for HYPER (16QAM 3/4) and QAM32 (32QAM 3/4), which need roughly 20 dB or more on the
/// 1.5 Hz-spread path (docs/perf/dense_default.md; measured here over 4 seeds: HYPER and QAM32
/// lose 1-4 bands of 15 at 15 and 17 dB, and still lose one at 20 dB on 1 of 4 seeds). Their
/// strips cases therefore run at 25 dB; their whole-picture cases (one WebP spread over every
/// frame) pass at 15 dB. Python's receiver, fed the same condition through its own simulator,
/// loses bands too and Rust is within one band of it on every seed (HYPER 15/14/13/15 and QAM32
/// 12/14/15/12 of 15 bands, identical in both): tests/cross_decode.rs
/// `hyper_and_qam32_strips_at_15_db_python_loses_bands_too`.
fn matrix_case(name: &str, strips: Option<u16>) {
    let snr = if strips.is_some() && matches!(name, "HYPER" | "QAM32") { 25.0 } else { 15.0 };
    let d = tempfile::tempdir().unwrap();
    let img = test_picture(d.path());
    let t = std::time::Instant::now();
    // ROBUST strips need 1044 s of air
    let opts = LoopbackOptions { max_s: 1800.0, ..Default::default() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", snr, "good", 0.0, 0.0, 0, pid(name), strips, &opts);
    eprintln!(
        "{name} strips={strips:?} snr={snr}: success={} airtime={:.1}s elapsed={:.1}s wall={:.1}s",
        r.success,
        r.airtime_s,
        r.elapsed_s,
        t.elapsed().as_secs_f64()
    );
    assert!(r.success, "{name} {strips:?}: {:?}", r.failure);
    assert_eq!(r.collisions, 0);
    if strips.is_none() {
        let got = rx_images(&r.b_events);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, &webp_of(&img, SizePreset::Qvga));
    }
}

macro_rules! matrix {
    ($($test:ident: $name:literal),* $(,)?) => {$(
        mod $test {
            use super::*;
            #[test]
            fn whole() { matrix_case($name, None); }
            #[test]
            fn strips() { matrix_case($name, Some(16)); }
        }
    )*};
}

matrix! {
    robust: "ROBUST",
    standard: "STANDARD",
    fast: "FAST",
    hyper: "HYPER",
    psk8: "PSK8",
    qam32: "QAM32",
}

#[test]
fn matrix_covers_every_profile() {
    assert_eq!(PROFILES.len(), 6);
}
