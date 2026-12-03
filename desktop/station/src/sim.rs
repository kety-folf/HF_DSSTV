//! HF channel simulator: frequency/clock offset, phase noise, Watterson fading and AWGN.
//!
//! Port of `hf_dsstv/sim/channel.py`. The numpy random streams are not reproduced: the same
//! `seed` always gives the same output here, but not the same samples as Python. All
//! behaviour that does not depend on the exact stream (profiles, Doppler filter, tap gains,
//! SNR over 2500 Hz, order of impairments) is the same.

use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha8Rng;
use rand_distr::{Distribution, Normal};
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;

/// Sample rate of the simulator (Hz).
pub const FS: usize = 8000;
/// Rate at which fading taps are generated (Hz).
pub const TAP_RATE: usize = 100;

/// Channel names accepted by [`simulate`]: `awgn` plus the Watterson profiles.
pub const CHANNELS: [&str; 6] = ["awgn", "good", "moderate", "poor", "nvis", "lowlat_moderate"];

/// Largest |ppm| accepted (the output length is `n * (1 + ppm * 1e-6)`).
const MAX_PPM: f64 = 1e6;

/// profile -> (delay between the two paths in seconds, Doppler spread 2-sigma in Hz).
/// ITU-R F.1487 (05/2000) Annex 3: two equal paths, frequency spread = 2 sigma.
fn profile(name: &str) -> Option<(f64, f64)> {
    Some(match name {
        "good" => (0.5e-3, 0.1),
        "moderate" => (1e-3, 0.5),
        "poor" => (2e-3, 1.0),
        "nvis" => (7e-3, 1.0),
        "lowlat_moderate" => (2e-3, 1.5),
        _ => return None,
    })
}

/// Random generator for stream `stream` of `seed` (stream 0: fading and noise, 7919: phase noise).
fn rng_for(seed: u64, stream: u64) -> ChaCha8Rng {
    let mut s = [0u8; 32];
    s[..8].copy_from_slice(&seed.to_le_bytes());
    s[8..16].copy_from_slice(&stream.to_le_bytes());
    ChaCha8Rng::from_seed(s)
}

fn std_normal() -> Result<Normal<f64>, String> {
    Normal::new(0.0, 1.0).map_err(|e| e.to_string())
}

fn mean_sq(x: &[f64]) -> f64 {
    if x.is_empty() {
        0.0
    } else {
        x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64
    }
}

/// Python `repr` of a str, enough for the error texts.
fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(q);
    out
}

/// Analytic signal (scipy.signal.hilbert).
pub fn hilbert(x: &[f64]) -> Vec<Complex<f64>> {
    let n = x.len();
    if n == 0 {
        return Vec::new();
    }
    let mut planner = FftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    let mut buf: Vec<Complex<f64>> = x.iter().map(|&v| Complex::new(v, 0.0)).collect();
    fwd.process(&mut buf);
    let scale = 1.0 / n as f64;
    for (k, b) in buf.iter_mut().enumerate() {
        let h = if k == 0 || (n % 2 == 0 && k == n / 2) {
            1.0
        } else if k < n.div_ceil(2) {
            2.0
        } else {
            0.0
        };
        *b *= h * scale;
    }
    inv.process(&mut buf);
    buf
}

// ------------------------------------------------------------------ cubic spline

/// Slopes of the not-a-knot cubic spline (scipy `CubicSpline` default) through `y` at integer knots.
fn spline_slopes(y: &[f64]) -> Vec<f64> {
    let n = y.len();
    match n {
        0 => return Vec::new(),
        1 => return vec![0.0],
        2 => {
            let d = y[1] - y[0];
            return vec![d, d];
        }
        3 => {
            // scipy fits one parabola through three points
            return vec![
                (-3.0 * y[0] + 4.0 * y[1] - y[2]) / 2.0,
                (y[2] - y[0]) / 2.0,
                (y[0] - 4.0 * y[1] + 3.0 * y[2]) / 2.0,
            ];
        }
        _ => {}
    }
    let dy: Vec<f64> = y.windows(2).map(|w| w[1] - w[0]).collect();
    // Tridiagonal system a[i] s[i-1] + b[i] s[i] + c[i] s[i+1] = d[i].
    let mut a = vec![1.0; n];
    let mut b = vec![4.0; n];
    let mut c = vec![1.0; n];
    let mut d = vec![0.0; n];
    b[0] = 1.0;
    c[0] = 2.0;
    d[0] = (5.0 * dy[0] + dy[1]) / 2.0;
    for i in 1..n - 1 {
        d[i] = 3.0 * (dy[i - 1] + dy[i]);
    }
    a[n - 1] = 2.0;
    b[n - 1] = 1.0;
    d[n - 1] = (dy[n - 3] + 5.0 * dy[n - 2]) / 2.0;
    for i in 1..n {
        let w = a[i] / b[i - 1];
        b[i] -= w * c[i - 1];
        d[i] -= w * d[i - 1];
    }
    let mut s = vec![0.0; n];
    s[n - 1] = d[n - 1] / b[n - 1];
    for i in (0..n - 1).rev() {
        s[i] = (d[i] - c[i] * s[i + 1]) / b[i];
    }
    s
}

/// Evaluate the spline (values `y`, slopes `s`) at knot coordinate `u`.
fn spline_eval(y: &[f64], s: &[f64], u: f64) -> f64 {
    let n = y.len();
    if n == 1 {
        return y[0];
    }
    let i = (u.floor().max(0.0) as usize).min(n - 2);
    let t = u - i as f64;
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * y[i]
        + (t3 - 2.0 * t2 + t) * s[i]
        + (-2.0 * t3 + 3.0 * t2) * y[i + 1]
        + (t3 - t2) * s[i + 1]
}

// ------------------------------------------------------------------ impairments

/// Add white Gaussian noise (flat over 0..fs/2 = 4000 Hz).
///
/// SNR is signal power over noise power in a 2500 Hz bandwidth, so the total noise power is
/// `P_signal / 10^(snr/10) * (4000/2500)`. The signal power is measured over the whole input,
/// including any silence.
pub fn add_awgn(x: &[f64], snr_db: f64, rng: &mut ChaCha8Rng) -> Result<Vec<f64>, String> {
    let normal = std_normal()?;
    let p_noise = mean_sq(x) / 10f64.powf(snr_db / 10.0) * (4000.0 / 2500.0);
    let sd = p_noise.sqrt();
    Ok(x.iter().map(|&v| v + normal.sample(rng) * sd).collect())
}

/// Complex Gaussian tap (unit power) with Gaussian Doppler spectrum `exp(-f^2 / (2 s^2))`,
/// `2 s = spread_hz`, generated at [`TAP_RATE`] and cubic-spline interpolated to `fs`.
pub fn fading_tap(n: usize, spread_hz: f64, fs: usize, rng: &mut ChaCha8Rng) -> Result<Vec<Complex<f64>>, String> {
    if n == 0 {
        return Ok(Vec::new());
    }
    if fs == 0 || !(spread_hz.is_finite() && spread_hz > 0.0) {
        return Err("bad fading tap arguments".into());
    }
    let normal = std_normal()?;
    let m = (n * TAP_RATE).div_ceil(fs) + 8;
    // numpy draws all real parts, then all imaginary parts
    let re: Vec<f64> = (0..m).map(|_| normal.sample(rng)).collect();
    let mut buf: Vec<Complex<f64>> = re.into_iter().map(|r| Complex::new(r, normal.sample(rng))).collect();
    let mut planner = FftPlanner::<f64>::new();
    planner.plan_fft_forward(m).process(&mut buf);
    let sigma = spread_hz / 2.0;
    for (k, b) in buf.iter_mut().enumerate() {
        let kk = if k < m.div_ceil(2) { k as f64 } else { k as f64 - m as f64 };
        let f = kk * TAP_RATE as f64 / m as f64;
        *b *= (-(f * f) / (4.0 * sigma * sigma)).exp() / m as f64;
    }
    planner.plan_fft_inverse(m).process(&mut buf);
    let p = buf.iter().map(|c| c.norm_sqr()).sum::<f64>() / m as f64;
    let g = if p > 0.0 { 1.0 / p.sqrt() } else { 1.0 };
    let hre: Vec<f64> = buf.iter().map(|c| c.re * g).collect();
    let him: Vec<f64> = buf.iter().map(|c| c.im * g).collect();
    let (sre, sim) = (spline_slopes(&hre), spline_slopes(&him));
    Ok((0..n)
        .map(|k| {
            let u = k as f64 * TAP_RATE as f64 / fs as f64;
            Complex::new(spline_eval(&hre, &sre, u), spline_eval(&him, &sim, u))
        })
        .collect())
}

/// Two-path Rayleigh fading (Watterson) on the analytic signal. Output power is normalised to
/// the input power over the whole signal.
pub fn watterson(x: &[f64], profile_name: &str, rng: &mut ChaCha8Rng) -> Result<Vec<f64>, String> {
    let (delay_s, spread) = profile(profile_name)
        .ok_or_else(|| format!("unknown Watterson profile {}", py_repr(profile_name)))?;
    let n = x.len();
    let a = hilbert(x);
    let d = (delay_s * FS as f64).round() as usize;
    let t1 = fading_tap(n, spread, FS, rng)?;
    let t2 = fading_tap(n, spread, FS, rng)?;
    let r = std::f64::consts::FRAC_1_SQRT_2;
    let mut y: Vec<f64> = (0..n)
        .map(|k| {
            let a2 = if k >= d { a[k - d] } else { Complex::new(0.0, 0.0) };
            ((t1[k] * a[k] + t2[k] * a2) * r).re
        })
        .collect();
    let (p_in, p_out) = (mean_sq(x), mean_sq(&y));
    if p_out > 0.0 {
        let g = (p_in / p_out).sqrt();
        y.iter_mut().for_each(|v| *v *= g);
    }
    Ok(y)
}

/// Shift frequency by `freq_hz` (analytic signal) and resample by `1 + ppm * 1e-6`.
///
/// Output sample k is the input evaluated at time `k / r` with `r = 1 + ppm * 1e-6`, so
/// frequencies scale by `1/r` and the length becomes about `n * r`.
pub fn apply_offset(x: &[f64], freq_hz: f64, ppm: f64) -> Result<Vec<f64>, String> {
    if !freq_hz.is_finite() {
        return Err("freq_hz must be finite".into());
    }
    if !(ppm.is_finite() && ppm > -MAX_PPM && ppm <= MAX_PPM) {
        return Err(format!("ppm must be finite and within +-{MAX_PPM}"));
    }
    let mut x = x.to_vec();
    if freq_hz != 0.0 {
        let a = hilbert(&x);
        x = a
            .iter()
            .enumerate()
            .map(|(k, z)| {
                let ph = 2.0 * std::f64::consts::PI * freq_hz * (k as f64 / FS as f64);
                (z * Complex::new(ph.cos(), ph.sin())).re
            })
            .collect();
    }
    if ppm != 0.0 {
        if x.len() < 2 {
            return Err("input too short to resample".into());
        }
        let r = 1.0 + ppm * 1e-6;
        let m = (x.len() as f64 * r).round() as usize;
        if m == 0 {
            return Err("ppm leaves no samples".into());
        }
        let s = spline_slopes(&x);
        let last = (x.len() - 1) as f64;
        x = (0..m).map(|k| spline_eval(&x, &s, (k as f64 / r).min(last))).collect();
    }
    Ok(x)
}

/// Random-walk phase noise on the analytic signal.
///
/// The phase is a Wiener process: after t seconds its standard deviation is
/// `sigma_rad_per_s * sqrt(t)`, so each sample step has std `sigma * sqrt(1/fs)`.
/// `sigma_rad_per_s` is in rad per sqrt(second).
pub fn add_phase_noise(x: &[f64], sigma_rad_per_s: f64, rng: &mut ChaCha8Rng) -> Result<Vec<f64>, String> {
    if !sigma_rad_per_s.is_finite() {
        return Err("phase_noise must be finite".into());
    }
    if sigma_rad_per_s == 0.0 {
        return Ok(x.to_vec());
    }
    let normal = std_normal()?;
    let step = sigma_rad_per_s * (1.0 / FS as f64).sqrt();
    let mut phi = 0.0;
    Ok(hilbert(x)
        .iter()
        .map(|z| {
            phi += normal.sample(rng) * step;
            (z * Complex::new(phi.cos(), phi.sin())).re
        })
        .collect())
}

/// offset/drift -> phase noise -> fading (unless "awgn") -> AWGN. Output has `x.len()` samples.
///
/// `snr_db` is signal over noise in 2500 Hz (`+inf` = no noise); `phase_noise` is a random walk
/// in rad per sqrt(second), 0 = off. Bad arguments (unknown channel, NaN/non-finite values,
/// empty input) give `Err`, never a panic.
pub fn simulate(
    x: &[f32],
    snr_db: f64,
    channel: &str,
    freq_hz: f64,
    ppm: f64,
    seed: u64,
    phase_noise: f64,
) -> Result<Vec<f32>, String> {
    if channel != "awgn" && profile(channel).is_none() {
        return Err(format!("unknown channel {}", py_repr(channel)));
    }
    if snr_db.is_nan() || snr_db == f64::NEG_INFINITY {
        return Err("snr_db must be a number (not NaN or -inf)".into());
    }
    if x.is_empty() {
        return Err("input is empty".into());
    }
    if x.iter().any(|v| !v.is_finite()) {
        return Err("input contains NaN or infinite samples".into());
    }
    let n = x.len();
    let mut rng = rng_for(seed, 0);
    let x: Vec<f64> = x.iter().map(|&v| v as f64).collect();
    let mut y = apply_offset(&x, freq_hz, ppm)?;
    if phase_noise != 0.0 {
        y = add_phase_noise(&y, phase_noise, &mut rng_for(seed, 7919))?;
    }
    if channel != "awgn" {
        y = watterson(&y, channel, &mut rng)?;
    }
    y = add_awgn(&y, snr_db, &mut rng)?;
    y.resize(n, 0.0);
    Ok(y.into_iter().map(|v| v as f32).collect())
}

/// Seeded generator for callers (tests) that use the building blocks directly.
pub fn seeded_rng(seed: u64) -> ChaCha8Rng {
    rng_for(seed, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spline_reproduces_cubics() {
        let f = |x: f64| 0.3 * x * x * x - 1.2 * x * x + 0.7 * x - 2.0;
        for n in [4usize, 5, 17, 100] {
            let y: Vec<f64> = (0..n).map(|i| f(i as f64 * 0.37)).collect();
            // knots are integers: sample f at 0.37*i, so evaluate in the same scaled coordinate
            let s = spline_slopes(&y);
            for k in 0..(n - 1) * 4 {
                let u = k as f64 / 4.0;
                let want = f(u * 0.37);
                assert!((spline_eval(&y, &s, u) - want).abs() < 1e-8, "n={n} u={u}");
            }
        }
    }

    #[test]
    fn hilbert_of_cosine_is_analytic() {
        let n = 256;
        let x: Vec<f64> = (0..n).map(|k| (2.0 * std::f64::consts::PI * 16.0 * k as f64 / n as f64).cos()).collect();
        for (k, z) in hilbert(&x).iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * 16.0 * k as f64 / n as f64;
            assert!((z.re - ph.cos()).abs() < 1e-9 && (z.im - ph.sin()).abs() < 1e-9);
        }
    }
}
