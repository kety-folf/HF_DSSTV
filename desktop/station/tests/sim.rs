use std::f64::consts::PI;
use std::process::Command;

use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames::{build_frame, FrameReceiver};
use hfcore::modem::params::profile_by_name;
use hfstation::sim::{
    add_awgn, add_phase_noise, apply_offset, fading_tap, hilbert, seeded_rng, simulate, watterson, CHANNELS, FS,
};
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

// ---------------------------------------------------------------- helpers
// (numpy's RNG stream is not reproduced: these tests check statistics, not exact samples)

fn tone(f: f64, secs: f64, amp: f64) -> Vec<f64> {
    (0..(secs * FS as f64) as usize).map(|k| amp * (2.0 * PI * f * k as f64 / FS as f64).sin()).collect()
}

fn to_f32(x: &[f64]) -> Vec<f32> {
    x.iter().map(|&v| v as f32).collect()
}

fn mean_sq(x: &[f64]) -> f64 {
    x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64
}

/// Frequency of the spectral peak (Hann window, 8x zero padding, as in the Python test).
fn peak_freq(x: &[f64]) -> f64 {
    let n = x.len();
    let m = 8 * n;
    let mut buf: Vec<Complex<f64>> = (0..m)
        .map(|k| {
            if k < n {
                let w = 0.5 - 0.5 * (2.0 * PI * k as f64 / (n - 1) as f64).cos();
                Complex::new(x[k] * w, 0.0)
            } else {
                Complex::new(0.0, 0.0)
            }
        })
        .collect();
    FftPlanner::<f64>::new().plan_fft_forward(m).process(&mut buf);
    let (mut best, mut bk) = (0.0, 0);
    for (k, c) in buf.iter().take(m / 2 + 1).enumerate() {
        if c.norm() > best {
            best = c.norm();
            bk = k;
        }
    }
    bk as f64 * FS as f64 / m as f64
}

/// Power of x restricted to 0..2500 Hz.
fn power_below_2500(x: &[f64]) -> f64 {
    let n = x.len();
    let mut buf: Vec<Complex<f64>> = x.iter().map(|&v| Complex::new(v, 0.0)).collect();
    let mut planner = FftPlanner::<f64>::new();
    planner.plan_fft_forward(n).process(&mut buf);
    for (k, b) in buf.iter_mut().enumerate() {
        let f = if k <= n / 2 { k } else { n - k } as f64 * FS as f64 / n as f64;
        if f > 2500.0 {
            *b = Complex::new(0.0, 0.0);
        }
    }
    planner.plan_fft_inverse(n).process(&mut buf);
    buf.iter().map(|c| (c.re / n as f64).powi(2)).sum::<f64>() / n as f64
}

// ---------------------------------------------------------------- AWGN / SNR

#[test]
fn awgn_snr_in_2500hz() {
    for snr in [0.0, 10.0, 20.0] {
        let x = tone(1500.0, 60.0, 0.5);
        let y = add_awgn(&x, snr, &mut seeded_rng(1)).unwrap();
        let noise: Vec<f64> = y.iter().zip(&x).map(|(a, b)| a - b).collect();
        let measured = 10.0 * (mean_sq(&x) / power_below_2500(&noise)).log10();
        assert!((measured - snr).abs() < 0.3, "snr {snr}: measured {measured}");
    }
}

#[test]
fn simulate_awgn_snr_over_60s() {
    let x = to_f32(&tone(1500.0, 60.0, 0.5));
    let xd: Vec<f64> = x.iter().map(|&v| v as f64).collect();
    for snr in [0.0, 10.0] {
        let y = simulate(&x, snr, "awgn", 0.0, 0.0, 3, 0.0).unwrap();
        let noise: Vec<f64> = y.iter().zip(&xd).map(|(&a, b)| a as f64 - b).collect();
        let measured = 10.0 * (mean_sq(&xd) / power_below_2500(&noise)).log10();
        assert!((measured - snr).abs() < 0.3, "snr {snr}: measured {measured}");
    }
}

// ---------------------------------------------------------------- fading

/// rms Doppler frequency of the tap power spectrum, averaged over a few realisations.
fn measured_sigma(spread: f64) -> (f64, f64) {
    let fs = 1000;
    let n = 400 * fs;
    let mut num = 0.0;
    let mut den = 0.0;
    let mut power = 0.0;
    for seed in 0..4 {
        let h = fading_tap(n, spread, fs, &mut seeded_rng(100 + seed)).unwrap();
        power += h.iter().map(|c| c.norm_sqr()).sum::<f64>() / n as f64;
        let mut buf = h;
        FftPlanner::<f64>::new().plan_fft_forward(n).process(&mut buf);
        for (k, c) in buf.iter().enumerate() {
            let kk = if k <= n / 2 { k as f64 } else { k as f64 - n as f64 };
            let f = kk * fs as f64 / n as f64;
            num += f * f * c.norm_sqr();
            den += c.norm_sqr();
        }
    }
    ((num / den).sqrt(), power / 4.0)
}

#[test]
fn fading_tap_doppler_spread_matches_profile() {
    // Doppler spread = 2 sigma of the Gaussian spectrum
    for spread in [0.5, 1.0, 1.5] {
        let (sigma, power) = measured_sigma(spread);
        assert!((2.0 * sigma - spread).abs() < 0.2 * spread, "spread {spread}: measured {}", 2.0 * sigma);
        // unit power at the 100 Hz knots; the spline interpolation changes it by well under 1 %
        assert!((power - 1.0).abs() < 0.01, "tap power {power}");
    }
}

#[test]
fn watterson_power_and_fading() {
    // white noise (rms 0.1) plus a 1500 Hz tone (amp 0.2), 60 s
    let unit = add_awgn(&tone(1500.0, 60.0, 1.0), 0.0, &mut seeded_rng(4)).unwrap();
    let noise: Vec<f64> = unit.iter().zip(&tone(1500.0, 60.0, 1.0)).map(|(a, b)| a - b).collect();
    let k = 0.1 / mean_sq(&noise).sqrt();
    let x: Vec<f64> = noise.iter().zip(tone(1500.0, 60.0, 0.2)).map(|(n, t)| n * k + t).collect();
    let y = watterson(&x, "moderate", &mut seeded_rng(2)).unwrap();
    assert_eq!(y.len(), x.len());
    let ratio = 10.0 * (mean_sq(&y) / mean_sq(&x)).log10();
    assert!(ratio.abs() < 1.0, "power ratio {ratio} dB");
    let rms: Vec<f64> = y.chunks(FS).map(|c| mean_sq(c).sqrt()).collect();
    let (lo, hi) = rms.iter().fold((f64::MAX, 0.0f64), |(l, h), &v| (l.min(v), h.max(v)));
    assert!(lo / hi < 0.3, "fading depth {}", lo / hi);
}

#[test]
fn watterson_unknown_profile() {
    let e = watterson(&[0.0; 100], "bogus", &mut seeded_rng(0)).unwrap_err();
    assert_eq!(e, "unknown Watterson profile 'bogus'");
}

// ---------------------------------------------------------------- offset / phase noise

#[test]
fn apply_offset_shifts_tone() {
    let y = apply_offset(&tone(1500.0, 4.0, 0.5), 50.0, 0.0).unwrap();
    assert!((peak_freq(&y) - 1550.0).abs() < 1.0, "{}", peak_freq(&y));
}

#[test]
fn apply_offset_ppm_scales_frequency() {
    let y = apply_offset(&tone(1500.0, 8.0, 0.5), 0.0, 100.0).unwrap();
    assert!((peak_freq(&y) - 1500.0 / (1.0 + 100e-6)).abs() < 0.5, "{}", peak_freq(&y));
    assert!((y.len() as f64 - 64000.0 * (1.0 + 100e-6)).abs() <= 1.0);
}

#[test]
fn phase_noise_is_a_random_walk() {
    let sigma = 2.0; // rad per sqrt(second)
    let x = tone(1500.0, 20.0, 0.5);
    let y = add_phase_noise(&x, sigma, &mut seeded_rng(9)).unwrap();
    // phase of y relative to the clean analytic tone
    let (ay, ax) = (hilbert(&y), hilbert(&x));
    let rel: Vec<Complex<f64>> = ay.iter().zip(&ax).map(|(a, b)| a * b.conj()).collect();
    // unwrapped: the walk reaches several radians over 20 s
    let mut acc = 0.0;
    let phi: Vec<f64> = std::iter::once(0.0)
        .chain(rel.windows(2).map(|w| {
            acc += (w[1] * w[0].conj()).arg();
            acc
        }))
        .collect();
    // Wiener process: phase change over a lag of L samples has std sigma * sqrt(L / fs).
    // (A lag of one sample is not measurable: the real part of the wideband result is not
    // exactly analytic.) Skip the Hilbert edge samples.
    let lag = 400;
    let mid = &phi[2000..phi.len() - 2000];
    let steps: Vec<f64> = (0..mid.len() - lag).step_by(lag).map(|k| mid[k + lag] - mid[k]).collect();
    let sd = (steps.iter().map(|v| v * v).sum::<f64>() / steps.len() as f64).sqrt();
    let want = sigma * (lag as f64 / FS as f64).sqrt();
    assert!((sd / want - 1.0).abs() < 0.15, "lag-{lag} phase sd {sd}, want {want}");
    // power preserved, phase noise 0 is the identity
    assert!((mean_sq(&y) / mean_sq(&x) - 1.0).abs() < 0.02);
    assert_eq!(add_phase_noise(&x, 0.0, &mut seeded_rng(9)).unwrap(), x);
}

// ---------------------------------------------------------------- simulate

#[test]
fn simulate_shape_and_determinism() {
    let x = to_f32(&tone(1500.0, 3.0, 0.5));
    let a = simulate(&x, 15.0, "moderate", 10.0, 20.0, 5, 0.0).unwrap();
    let b = simulate(&x, 15.0, "moderate", 10.0, 20.0, 5, 0.0).unwrap();
    let c = simulate(&x, 15.0, "awgn", 0.0, 0.0, 5, 0.0).unwrap();
    let d = simulate(&x, 15.0, "moderate", 10.0, 20.0, 6, 0.0).unwrap();
    assert_eq!(a.len(), x.len());
    assert_eq!(a, b);
    assert_ne!(a, d);
    assert_eq!(c.len(), x.len());
    // phase noise is deterministic too, and changes the output
    let p1 = simulate(&x, 15.0, "good", 0.0, 0.0, 5, 1.0).unwrap();
    let p2 = simulate(&x, 15.0, "good", 0.0, 0.0, 5, 1.0).unwrap();
    let p0 = simulate(&x, 15.0, "good", 0.0, 0.0, 5, 0.0).unwrap();
    assert_eq!(p1, p2);
    assert_ne!(p1, p0);
    // negative ppm shortens the stream: output is zero-padded back to len(x)
    let s = simulate(&x, 40.0, "awgn", 0.0, -5000.0, 1, 0.0).unwrap();
    assert_eq!(s.len(), x.len());
}

#[test]
fn simulate_every_channel_runs() {
    let x = to_f32(&tone(1500.0, 2.0, 0.5));
    for ch in CHANNELS {
        let y = simulate(&x, 10.0, ch, 0.0, 0.0, 1, 0.0).unwrap();
        assert_eq!(y.len(), x.len());
        assert!(y.iter().all(|v| v.is_finite()), "{ch}");
    }
}

#[test]
fn simulate_bad_arguments_are_errors() {
    let x = to_f32(&tone(1500.0, 1.0, 0.5));
    assert_eq!(simulate(&x, 10.0, "nope", 0.0, 0.0, 0, 0.0).unwrap_err(), "unknown channel 'nope'");
    assert!(simulate(&x, f64::NAN, "awgn", 0.0, 0.0, 0, 0.0).is_err());
    assert!(simulate(&x, f64::NEG_INFINITY, "awgn", 0.0, 0.0, 0, 0.0).is_err());
    assert!(simulate(&[], 10.0, "awgn", 0.0, 0.0, 0, 0.0).is_err());
    assert!(simulate(&x, 10.0, "awgn", f64::NAN, 0.0, 0, 0.0).is_err());
    assert!(simulate(&x, 10.0, "awgn", 0.0, f64::NAN, 0, 0.0).is_err());
    assert!(simulate(&x, 10.0, "awgn", 0.0, -1e6, 0, 0.0).is_err());
    assert!(simulate(&x, 10.0, "awgn", 0.0, 1e9, 0, 0.0).is_err());
    assert!(simulate(&x, 10.0, "awgn", 0.0, 0.0, 0, f64::NAN).is_err());
    assert!(simulate(&[0.1, f32::NAN], 10.0, "awgn", 0.0, 0.0, 0, 0.0).is_err());
    // tiny inputs must not panic
    for n in 1..6 {
        for ch in CHANNELS {
            let _ = simulate(&vec![0.1; n], 10.0, ch, 5.0, 10.0, 0, 0.5);
        }
    }
    // silent input is fine (zero power: no noise, no fading gain)
    let z = simulate(&vec![0.0; 1000], 10.0, "moderate", 0.0, 0.0, 0, 0.0).unwrap();
    assert!(z.iter().all(|&v| v == 0.0));
    // +inf SNR is noiseless
    let c = simulate(&x, f64::INFINITY, "awgn", 0.0, 0.0, 0, 0.0).unwrap();
    assert!(c.iter().zip(&x).all(|(a, b)| (a - b).abs() < 1e-6));
}

// ---------------------------------------------------------------- vs Python

/// Frames per point: 20 by default; HF_DSSTV_SIM_FRAMES overrides it (diagnostics).
fn frames() -> usize {
    std::env::var("HF_DSSTV_SIM_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(20)
}
const PAD: usize = 4000;
/// STANDARD sweep points (channel, SNR dB over the padded signal) around the 50 % region of
/// the awgn/good/moderate channels of the hfcore parity sweeps.
const POINTS: [(&str, f64); 9] = [
    ("awgn", -7.0),
    ("awgn", -6.0),
    ("awgn", -5.0),
    ("good", -6.0),
    ("good", -5.0),
    ("good", -4.0),
    ("moderate", -5.0),
    ("moderate", -4.0),
    ("moderate", -2.0),
];

fn rust_rate(channel: &str, snr: f64) -> f64 {
    let prof = profile_by_name("STANDARD").unwrap();
    let mut ok = 0;
    let frames = frames();
    for j in 0..frames {
        let payloads: Vec<Vec<u8>> = (0..prof.codewords_per_frame)
            .map(|k| (0..prof.info_bytes_per_codeword()).map(|i| ((i * 31 + k * 7 + j) & 255) as u8).collect())
            .collect();
        let f = build_frame(prof, FrameClass::Data, &payloads, 1500.0).unwrap();
        let mut x = vec![0.0f32; PAD];
        x.extend(f.iter().map(|&v| v as f32));
        x.extend(vec![0.0f32; PAD]);
        let y = simulate(&x, snr, channel, 0.0, 0.0, j as u64, 0.0).unwrap();
        let yd: Vec<f64> = y.iter().map(|&v| v as f64).collect();
        let mut rx = FrameReceiver::new(1500.0);
        let mut fr = rx.feed(&yd);
        fr.extend(rx.flush());
        if fr.len() == 1 && fr[0].payloads.iter().zip(&payloads).all(|(g, w)| g.as_deref() == Some(w.as_slice())) {
            ok += 1;
        }
    }
    ok as f64 / frames as f64
}

/// Rust-sim + hfcore decode rate vs Python-sim + Python decode rate (20 frames per point).
/// Needs env HF_DSSTV_PY (the Python interpreter); skipped with a message otherwise.
/// About 20 s in --release. `HF_DSSTV_SIM_FRAMES=100` gives the strict per-point +-10 check (~100 s).
#[test]
fn rust_sim_decode_rates_match_python() {
    let Some(py) = std::env::var_os("HF_DSSTV_PY") else {
        eprintln!("SKIPPED rust_sim_decode_rates_match_python: HF_DSSTV_PY is not set");
        return;
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut cmd = Command::new(py);
    cmd.current_dir(&root).arg("desktop/station/tests/sim_decode_rate.py").arg(frames().to_string());
    for (ch, snr) in POINTS {
        cmd.arg(format!("{ch}:{snr}"));
    }
    let out = cmd.output().expect("run python");
    assert!(out.status.success(), "python failed: {}", String::from_utf8_lossy(&out.stderr));
    let py_rates: serde_json::Value = serde_json::from_slice(&out.stdout).expect("python json");
    // Two independent 20-frame estimates of a rate near 50 % differ by about 14 points (1 sigma)
    // from sampling alone, so +-10 points per point is only meaningful with ~100+ frames:
    // with HF_DSSTV_SIM_FRAMES >= 100 every point must agree within 10 points; with the default
    // 20 frames the rate pooled over all points must (+-10) and each point within 25.
    let strict = frames() >= 100;
    let (mut sum_r, mut sum_p, mut bad) = (0.0, 0.0, Vec::new());
    for (ch, snr) in POINTS {
        let p = py_rates[format!("{ch}:{snr}")].as_f64().expect("python rate");
        let r = rust_rate(ch, snr);
        eprintln!("{ch:9} {snr:+5.1} dB: rust {r:.2}  python {p:.2}");
        sum_r += r;
        sum_p += p;
        let tol = if strict { 0.10 } else { 0.25 };
        if (r - p).abs() > tol + 1e-9 {
            bad.push(format!("{ch} {snr}: rust {r:.2} vs python {p:.2}"));
        }
    }
    let (mr, mp) = (sum_r / POINTS.len() as f64, sum_p / POINTS.len() as f64);
    eprintln!("pooled: rust {mr:.3}  python {mp:.3}");
    assert!((mr - mp).abs() <= 0.10, "pooled rate: rust {mr:.3} vs python {mp:.3}");
    assert!(bad.is_empty(), "{bad:#?}");
}
