//! Sample-rate conversion between sound-card rates and the 8 kHz modem rate.
use crate::dsp::fir::Fir;
use crate::dsp::firwin::firwin_kaiser;

pub const FS: u32 = 8000;

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// scipy.signal.resample_poly(x, up, down) with the default `("kaiser", 5.0)` window.
pub fn resample_poly(x: &[f64], up: u32, down: u32) -> Vec<f64> {
    assert!(up >= 1 && down >= 1);
    let g = gcd(up as u64, down as u64) as usize;
    let (up, down) = (up as usize / g, down as usize / g);
    if up == 1 && down == 1 {
        return x.to_vec();
    }
    let n_in = x.len();
    let n_out = (n_in * up).div_ceil(down);
    let max_rate = up.max(down);
    let half_len = 10 * max_rate;
    let mut h = firwin_kaiser(2 * half_len + 1, 1.0 / max_rate as f64, 5.0, 2.0);
    for v in &mut h {
        *v *= up as f64;
    }
    let n_pre_pad = down - half_len % down;
    let n_pre_remove = (half_len + n_pre_pad) / down;
    // padded filter: n_pre_pad zeros, then h (trailing padding only lengthens the
    // upfirdn output, which is cut to n_out anyway)
    let lp = n_pre_pad + h.len();
    let hp = |k: usize| if k < n_pre_pad { 0.0 } else { h[k - n_pre_pad] };
    let mut y = Vec::with_capacity(n_out);
    for m in n_pre_remove..n_pre_remove + n_out {
        // upfirdn: y[m] = sum_k hp[k] * xup[m*down - k], xup[j*up] = x[j]
        let t = (m * down) as i64;
        let (u, l) = (up as i64, lp as i64);
        let hi = (t / u).min(n_in as i64 - 1);
        let lo = ((t - (l - 1) + u - 1).div_euclid(u)).max(0);
        let mut acc = 0.0;
        let mut j = lo;
        while j <= hi {
            acc += hp((t - j * u) as usize) * x[j as usize];
            j += 1;
        }
        y.push(acc);
    }
    y
}

fn resample(x: &[f64], src: u32, dst: u32) -> Vec<f64> {
    if src == dst {
        return x.to_vec();
    }
    let g = gcd(src as u64, dst as u64) as u32;
    resample_poly(x, dst / g, src / g)
}

fn to_f32(v: Vec<f64>) -> Vec<f64> {
    v.into_iter().map(|a| a as f32 as f64).collect()
}

/// Mono audio at `rate` -> 8 kHz (values rounded to f32 precision, as the Python float32 result).
pub fn to_modem_rate(x: &[f64], rate: u32) -> Vec<f64> {
    to_f32(resample(x, rate, FS))
}

/// Mono 8 kHz modem audio -> `rate` (rounded to f32 precision).
pub fn from_modem_rate(x: &[f64], rate: u32) -> Vec<f64> {
    to_f32(resample(x, FS, rate))
}

/// Block-by-block decimation of live input to 8 kHz; any block split gives the same output.
pub struct StreamingDecimator {
    pub rate_in: u32,
    pub factor: usize,
    pub delay_samples: usize,
    fir: Option<Fir>,
    phase: usize,
}

impl StreamingDecimator {
    const TAPS_PER_PHASE: usize = 40;

    /// Panics unless `rate_in` is a positive multiple of 8000.
    pub fn new(rate_in: u32) -> Self {
        assert!(rate_in > 0 && rate_in % FS == 0, "input rate must be a multiple of {FS} Hz, not {rate_in}");
        let factor = (rate_in / FS) as usize;
        if factor == 1 {
            return StreamingDecimator { rate_in, factor, delay_samples: 0, fir: None, phase: 0 };
        }
        let n = factor * Self::TAPS_PER_PHASE + 1;
        let taps = firwin_kaiser(n, 3400.0, 8.0, rate_in as f64);
        let delay_samples = (n - 1) / 2 / factor;
        StreamingDecimator { rate_in, factor, delay_samples, fir: Some(Fir::new(taps)), phase: 0 }
    }

    pub fn process(&mut self, x: &[f64]) -> Vec<f64> {
        if x.is_empty() {
            return Vec::new();
        }
        let Some(fir) = self.fir.as_mut() else {
            return to_f32(x.to_vec());
        };
        let y = fir.process_decimated(x, self.phase, self.factor);
        self.phase = (self.phase + self.factor - x.len() % self.factor) % self.factor;
        to_f32(y)
    }
}