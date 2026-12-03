use std::f64::consts::PI;
use std::path::{Path, PathBuf};

use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames::build_frame;
use hfcore::modem::params::profile_by_name;
use hfstation::busy::BusyDetector;
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;
use serde_json::Value;

const FS: usize = 8000;
const SIGNAL_BW_HZ: f64 = 470.0;
const NOISE_SD: f64 = 0.1;

// ---------------------------------------------------------------- helpers

/// Deterministic generator (splitmix64) with Box-Muller normals. The numpy streams of the
/// Python tests are not reproduced; the tests check statistical behaviour, not exact samples.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        let u1 = 1.0 - self.uniform();
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
    }
    fn normals(&mut self, sd: f64, n: usize) -> Vec<f64> {
        (0..n).map(|_| sd * self.normal()).collect()
    }
}

fn f32s(x: &[f64]) -> Vec<f32> {
    x.iter().map(|v| *v as f32).collect()
}

fn mean_sq(x: &[f64]) -> f64 {
    x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64
}

fn frame(center_hz: f64) -> Vec<f64> {
    let prof = profile_by_name("ROBUST").unwrap();
    let mut rng = Rng::new(1);
    let payloads: Vec<Vec<u8>> = (0..prof.codewords_per_frame)
        .map(|_| (0..prof.info_bytes_per_codeword()).map(|_| (rng.next_u64() >> 24) as u8).collect())
        .collect();
    build_frame(prof, FrameClass::Data, &payloads, center_hz).unwrap()
}

/// x plus white noise; SNR is signal power vs noise power in the 470 Hz passband.
fn noisy(x: &[f64], snr_db: f64, seed: u64) -> Vec<f32> {
    let n_inband = mean_sq(x) / 10f64.powf(snr_db / 10.0);
    let var = n_inband * (FS as f64 / 2.0) / SIGNAL_BW_HZ;
    let mut rng = Rng::new(seed);
    f32s(&x.iter().map(|v| v + var.sqrt() * rng.normal()).collect::<Vec<_>>())
}

/// x scaled to snr_db over the noise in bw_hz, plus NOISE_SD white noise.
fn with_noise(x: &[f64], snr_db: f64, bw_hz: f64, seed: u64) -> Vec<f32> {
    let n_bw = NOISE_SD * NOISE_SD * bw_hz / (FS as f64 / 2.0);
    let g = (n_bw * 10f64.powf(snr_db / 10.0) / mean_sq(x)).sqrt();
    let mut rng = Rng::new(seed);
    f32s(&x.iter().map(|v| v * g + NOISE_SD * rng.normal()).collect::<Vec<_>>())
}

fn gauss(seed: u64, sd: f64, n: usize) -> Vec<f32> {
    f32s(&Rng::new(seed).normals(sd, n))
}

/// Voice-like signal: white noise shaped to 300-2700 Hz with a 800 Hz one-pole tilt (FFT-domain),
/// times a 4 Hz syllabic envelope.
fn voice(seed: u64, seconds: f64) -> Vec<f64> {
    let n = (seconds * FS as f64) as usize;
    let mut r = Rng::new(seed);
    let mut spec: Vec<Complex<f64>> = (0..n).map(|_| Complex::new(r.normal(), 0.0)).collect();
    let mut planner = FftPlanner::<f64>::new();
    planner.plan_fft_forward(n).process(&mut spec);
    for (k, c) in spec.iter_mut().enumerate() {
        let f = (if k <= n / 2 { k } else { n - k }) as f64 * FS as f64 / n as f64;
        let gain = if (300.0..=2700.0).contains(&f) { 1.0 / (1.0 + (f / 800.0).powi(2)).sqrt() } else { 0.0 };
        *c *= gain;
    }
    planner.plan_fft_inverse(n).process(&mut spec);
    let phase = r.uniform() * 6.0;
    (0..n)
        .map(|i| {
            let env = 0.5 + 0.5 * (2.0 * PI * 4.0 * i as f64 / FS as f64 + phase).sin();
            spec[i].re / n as f64 * env
        })
        .collect()
}

fn idle_seed(d: &mut BusyDetector, seconds: f64, seed: u64) {
    d.feed(&gauss(seed, NOISE_SD, (seconds * FS as f64) as usize));
    assert!(d.ready() && !d.is_busy());
}

fn idle(d: &mut BusyDetector) {
    idle_seed(d, 10.0, 50);
}

// ---------------------------------------------------------------- golden

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("golden").join("busy")
}

fn close(name: &str, i: usize, field: &str, got: f64, want: &Value) {
    match want.as_f64() {
        None => assert!(!got.is_finite(), "{name}[{i}].{field}: got {got}, want non-finite"),
        Some(w) => assert!((got - w).abs() <= 0.05, "{name}[{i}].{field}: got {got}, want {w}"),
    }
}

#[test]
fn busy_matches_python_traces() {
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(golden_dir().join("expected.json")).unwrap()).unwrap();
    let traces = expected.as_object().unwrap();
    assert_eq!(traces.len(), 4, "fixtures missing: run make_golden.py busy");
    for (name, rows) in traces {
        let bytes = std::fs::read(golden_dir().join(format!("{name}.f32"))).unwrap();
        let x: Vec<f32> =
            bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        let rows = rows.as_array().unwrap();
        let mut d = BusyDetector::default();
        for (i, (chunk, want)) in x.chunks(FS / 4).zip(rows).enumerate() {
            d.feed(chunk);
            assert_eq!(d.ready(), want["ready"].as_bool().unwrap(), "{name}[{i}].ready");
            assert_eq!(d.is_busy(), want["is_busy"].as_bool().unwrap(), "{name}[{i}].is_busy");
            close(name, i, "level_db", d.level_db(), &want["level_db"]);
            close(name, i, "abs_level_db", d.abs_level_db(), &want["abs_level_db"]);
            match d.floor_db() {
                Some(f) => close(name, i, "floor_db", f, &want["floor_db"]),
                None => assert!(want["floor_db"].is_null(), "{name}[{i}].floor_db"),
            }
            let b = want["busy_for_s"].as_f64().unwrap();
            assert!((d.busy_for_s() - b).abs() < 1e-9, "{name}[{i}].busy_for_s");
        }
        assert_eq!(x.chunks(FS / 4).count(), rows.len(), "{name}: row count");
    }
}

// ---------------------------------------------------------------- translated test_busy.py

#[test]
fn white_noise_not_busy() {
    let mut d = BusyDetector::default();
    d.feed(&gauss(0, 0.1, 12 * FS));
    assert!(d.ready());
    assert!(!d.is_busy());
    assert!(d.level_db() < 3.0);
}

#[test]
fn frame_in_passband_busy() {
    let mut d = BusyDetector::default();
    idle(&mut d);
    d.feed(&with_noise(&frame(1500.0), 6.0, SIGNAL_BW_HZ, 2));
    assert!(d.is_busy());
    assert!(d.level_db() > 6.0);
}

#[test]
fn frame_outside_passband_not_busy() {
    let mut d = BusyDetector::default();
    idle(&mut d);
    d.feed(&with_noise(&frame(2500.0), 6.0, SIGNAL_BW_HZ, 2));
    assert!(!d.is_busy());
}

#[test]
fn under_window_not_busy_and_not_ready() {
    let mut d = BusyDetector::default();
    let x = noisy(&frame(1500.0), 6.0, 2);
    d.feed(&x[..(1.9 * FS as f64) as usize]);
    assert!(!d.ready());
    assert!(!d.is_busy());
}

#[test]
fn ready_needs_min_history() {
    let mut d = BusyDetector::default();
    let noise = gauss(3, NOISE_SD, 10 * FS);
    let cut = (9.5 * FS as f64) as usize;
    d.feed(&noise[..cut]);
    assert!(!d.ready());
    d.feed(&noise[cut..]);
    assert!(d.ready());
    let mut d2 = BusyDetector::new(1500.0, 2.0, 3.0, 4.0, 2.0, 1.0 / 30.0);
    d2.feed(&noise[..2 * FS]);
    assert!(d2.ready());
}

#[test]
fn floor_bands_follow_centre() {
    // A frame at 1000 Hz is in-band for a detector centred at 1000 Hz.
    let mut d = BusyDetector::new(1000.0, 2.0, 3.0, 4.0, 10.0, 1.0 / 30.0);
    idle(&mut d);
    d.feed(&with_noise(&frame(1000.0), 6.0, SIGNAL_BW_HZ, 2));
    assert!(d.is_busy());
}

#[test]
fn chunked_feed_keeps_last_window() {
    let mut d = BusyDetector::default();
    idle(&mut d);
    let x = with_noise(&frame(1500.0), 6.0, SIGNAL_BW_HZ, 2);
    for c in x.chunks(160) {
        d.feed(c);
    }
    assert!(d.is_busy());
    // Then 2 s of noise only: the frame has left the window.
    d.feed(&gauss(5, NOISE_SD, 2 * FS));
    assert!(!d.is_busy());
}

#[test]
fn continuous_voice_stays_busy_180s() {
    let mut d = BusyDetector::default();
    idle(&mut d);
    for i in 0..90u64 {
        // 180 s of 10 dB voice, decided every 2 s
        d.feed(&with_noise(&voice(3000 + i, 2.0), 10.0, 2400.0, 4000 + i));
        assert!(d.is_busy(), "{i}");
    }
}

#[test]
fn floor_retracks_3db_noise_step() {
    // Upward tracking is 1 dB per 30 s, so a 3 dB step re-tracks to within 1 dB in about
    // 75 s; checked at 90 s.
    let mut d = BusyDetector::default();
    idle(&mut d);
    let f0 = d.floor_db().unwrap();
    let mut rng = Rng::new(77);
    let sd = NOISE_SD * 10f64.powf(3.0 / 20.0);
    for i in 0..45 {
        d.feed(&f32s(&rng.normals(sd, 2 * FS)));
        assert!(!d.is_busy(), "{i}");
    }
    assert!(d.floor_db().unwrap() > f0 + 2.0);
    assert!(d.abs_level_db() < 1.0);
}

#[test]
fn seeded_cold_start_into_voice_busy() {
    let mut d0 = BusyDetector::default();
    idle(&mut d0);
    let saved = d0.floor_db().unwrap();
    for seed in 0..5u64 {
        let mut d = BusyDetector::default();
        d.seed_floor(saved).unwrap();
        for i in 0..6u64 {
            // 12 s cold start straight into voice
            d.feed(&with_noise(&voice(5000 + 10 * seed + i, 2.0), 10.0, 2400.0, 6000 + 10 * seed + i));
        }
        assert!(d.ready());
        assert!(d.is_busy(), "{seed}");
    }
}

#[test]
fn wideband_voice_10db_busy_after_idle() {
    for seed in 0..10u64 {
        let mut d = BusyDetector::default();
        idle_seed(&mut d, 10.0, seed + 200);
        d.feed(&with_noise(&voice(seed, 2.0), 10.0, 2400.0, seed + 300));
        assert!(d.is_busy(), "{seed}");
        assert!(d.abs_level_db() > 6.0, "{seed}");
    }
}

#[test]
fn full_inband_frame_3db_busy() {
    let f = frame(1500.0);
    for seed in 0..10u64 {
        let mut d = BusyDetector::default();
        idle_seed(&mut d, 10.0, seed + 400);
        d.feed(&with_noise(&f, 3.0, SIGNAL_BW_HZ, seed + 500));
        assert!(d.is_busy(), "{seed}");
    }
}

#[test]
fn half_overlapping_frame_10db_busy() {
    let f = frame(1900.0);
    for seed in 0..10u64 {
        let mut d = BusyDetector::default();
        idle_seed(&mut d, 10.0, seed + 600);
        d.feed(&with_noise(&f, 10.0, SIGNAL_BW_HZ, seed + 700));
        assert!(d.is_busy(), "{seed}");
    }
}

#[test]
fn noise_alone_never_busy_over_300_windows() {
    let mut d = BusyDetector::default();
    let mut rng = Rng::new(800);
    let mut false_busy = 0;
    for _ in 0..310 {
        // 10 to settle, then 300 decision windows
        d.feed(&f32s(&rng.normals(NOISE_SD, 2 * FS)));
        if d.ready() && d.is_busy() {
            false_busy += 1;
        }
    }
    assert_eq!(false_busy, 0);
    assert!(d.level_db() < 3.0 && d.abs_level_db() < 6.0);
}

#[test]
fn not_ready_until_floor_history() {
    let mut d = BusyDetector::default();
    d.feed(&vec![0.0f32; (1.5 * FS as f64) as usize]);
    assert!(!d.ready());
}

#[test]
fn frame_at_2000hz_10db_busy() {
    let f = frame(2000.0);
    for seed in 0..10u64 {
        let mut d = BusyDetector::default();
        idle_seed(&mut d, 10.0, seed + 900);
        d.feed(&with_noise(&f, 10.0, SIGNAL_BW_HZ, seed + 1000));
        assert!(d.is_busy(), "{seed}");
    }
}

#[test]
fn zeros_then_noise_does_not_raise() {
    let mut d = BusyDetector::default();
    d.feed(&vec![0.0f32; 5 * FS]);
    d.is_busy();
    d.feed(&gauss(11, NOISE_SD, 12 * FS));
    assert!(d.ready());
    assert!(!d.is_busy());
    assert!(d.floor_db().is_some_and(f64::is_finite));
}

#[test]
fn non_finite_samples_do_not_raise() {
    let mut d = BusyDetector::default();
    let mut x = gauss(12, NOISE_SD, 12 * FS);
    x[100] = f32::NAN;
    x[5000] = f32::INFINITY;
    x[9000] = f32::NEG_INFINITY;
    d.feed(&x);
    assert!(d.ready());
    assert!(!d.is_busy());
    assert!(d.floor_db().is_some_and(f64::is_finite));
}

#[test]
fn seed_floor_rejects_non_finite() {
    let mut d = BusyDetector::default();
    for bad in [f64::NEG_INFINITY, f64::INFINITY, f64::NAN] {
        assert!(d.seed_floor(bad).is_err());
    }
    assert!(d.floor_db().is_none());
}

#[test]
fn reseed_relearns_after_noise_step_and_busy_for_s() {
    let mut d = BusyDetector::default();
    idle(&mut d);
    assert_eq!(d.busy_for_s(), 0.0);
    let mut rng = Rng::new(13);
    let loud = NOISE_SD * 10f64.powf(10.0 / 20.0);
    d.feed(&f32s(&rng.normals(loud, 2 * FS)));
    assert!(d.is_busy());
    let b1 = d.busy_for_s();
    d.feed(&f32s(&rng.normals(loud, 4 * FS)));
    assert!(d.is_busy());
    assert!(d.busy_for_s() >= b1 + 3.9 && b1 > 0.0);
    d.reseed();
    assert!(!d.ready());
    d.feed(&f32s(&rng.normals(loud, 10 * FS)));
    assert!(d.ready());
    assert!(!d.is_busy());
    assert_eq!(d.busy_for_s(), 0.0);
}
