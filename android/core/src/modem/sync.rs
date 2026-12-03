//! Receiver front end and frame synchronisation (port of `hf_dsstv/modem/sync.py`,
//! default dense-pilot comb only). See the Python module docstring for the design.
//!
//! Metric functions return `None` where Python raises `ValueError` (not enough
//! samples, negative start); indices into `r` are `i64` so that a caller-supplied
//! negative start is rejected instead of wrapping.
use crate::dsp::fir::Fir;
use crate::dsp::firwin::firwin_kaiser;
use crate::modem::params::{symbol_layout, SymKind, CARRIER_SPACING_HZ, FS, NFFT, NSYM, PILOT_SPACING};
use num_complex::Complex64;
use std::f64::consts::PI;

/// Schmidl-Cox half-symbol: 160 samples.
pub const L: usize = NFFT / 2;
pub const LP_TAPS: usize = 161;
pub const LP_DELAY: usize = (LP_TAPS - 1) / 2;
pub const LP_CUTOFF_HZ: f64 = 450.0;

/// Pilot comb of the dense layout: rows 4, 7, ..., 64 (21 pairs) at lag 3 symbols.
pub const N_PAIRS: usize = 21;
pub const FIRST_PAIR_ROW: usize = 4;
pub const PILOT_LAG: usize = PILOT_SPACING * NSYM; // 1272
/// Samples needed from d for `pilot_metric`.
pub const PILOT_SPAN: usize = 67 * NSYM + NFFT;
pub const SMOOTH: usize = 31;
pub const PILOT_THRESHOLD: f64 = 0.06;
pub const REFINE_SPAN: usize = N_PAIRS * PILOT_LAG + NSYM; // 27136
pub const TOP_FRACTION: f64 = 0.8;
pub const ALIASES: [i64; 5] = [-2, -1, 0, 1, 2];

const _: () = assert!(REFINE_SPAN == 27136 && PILOT_LAG == 1272);

/// Rows of the pilot-comb pairs (pilot rows whose row + 3 is a pilot too), from the layout.
pub fn pair_rows() -> Vec<usize> {
    let lay = symbol_layout();
    let pil: Vec<usize> = lay.iter().enumerate().filter(|(_, k)| **k == SymKind::Pilot).map(|(i, _)| i).collect();
    pil.iter().copied().filter(|k| pil.contains(&(k + PILOT_SPACING))).collect()
}

/// Python `round()` (half to even) as an integer; saturates for huge / non-finite input.
pub fn round_half_even(x: f64) -> i64 {
    let r = x.round();
    let r = if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - x.signum() } else { r };
    r as i64
}

pub fn mixer_bin(center_hz: f64) -> i64 {
    round_half_even(center_hz / CARRIER_SPACING_HZ)
}

/// Streaming real -> complex baseband converter (state carried across chunks).
pub struct Baseband {
    pub bin: i64,
    re: Fir,
    im: Fir,
    /// Input samples consumed so far.
    pub n_in: u64,
}

impl Baseband {
    pub fn new(center_hz: f64) -> Self {
        let taps = firwin_kaiser(LP_TAPS, LP_CUTOFF_HZ, 6.0, FS as f64);
        Baseband { bin: mixer_bin(center_hz), re: Fir::new(taps.clone()), im: Fir::new(taps), n_in: 0 }
    }

    /// Mix down by `bin` * 25 Hz and low-pass. The output depends only on the absolute
    /// sample number, not on how the input is chunked. Non-finite input samples are
    /// the caller's business (the Python receiver zeroes them before this call).
    pub fn process(&mut self, x: &[f64]) -> Vec<Complex64> {
        let nfft = NFFT as u64;
        let (mut xr, mut xi) = (Vec::with_capacity(x.len()), Vec::with_capacity(x.len()));
        for (i, &v) in x.iter().enumerate() {
            let n = ((self.n_in + i as u64) % nfft) as f64;
            let ph = -2.0 * PI * self.bin as f64 * n / NFFT as f64;
            xr.push(v * ph.cos());
            xi.push(v * ph.sin());
        }
        let yr = self.re.process(&xr);
        let yi = self.im.process(&xi);
        self.n_in += x.len() as u64;
        yr.into_iter().zip(yi).map(|(a, b)| Complex64::new(a, b)).collect()
    }
}

fn ratio(c: Complex64, e1: f64, e2: f64) -> f64 {
    let den = (0.5 * (e1 + e2)).powi(2);
    let m = if den > 1e-30 { c.norm_sqr() / den } else { 0.0 };
    // np.clip(m, 0, 1); NaN passes through
    if m.is_nan() {
        m
    } else {
        m.clamp(0.0, 1.0)
    }
}

/// `cs[w:] - cs[:-w]` of the running sum with a leading 0 (sequential cumsum like numpy).
fn sliding_f(x: &[f64], w: usize) -> Vec<f64> {
    let mut cs = Vec::with_capacity(x.len() + 1);
    let mut acc = 0.0;
    cs.push(acc);
    for &v in x {
        acc += v;
        cs.push(acc);
    }
    (w..cs.len()).map(|i| cs[i] - cs[i - w]).collect()
}

fn sliding_c(x: &[Complex64], w: usize) -> Vec<Complex64> {
    let mut cs = Vec::with_capacity(x.len() + 1);
    let mut acc = Complex64::new(0.0, 0.0);
    cs.push(acc);
    for &v in x {
        acc += v;
        cs.push(acc);
    }
    (w..cs.len()).map(|i| cs[i] - cs[i - w]).collect()
}

/// Schmidl-Cox metric and P(d) for d = i0 .. i0 + n - 1. Needs r[i0 .. i0 + n + 2L].
pub fn sc_metric(r: &[Complex64], i0: i64, n: usize) -> Option<(Vec<f64>, Vec<Complex64>)> {
    let need = n.checked_add(2 * L)?;
    if i0 < 0 || (i0 as u64).checked_add(need as u64)? > r.len() as u64 {
        return None;
    }
    let seg = &r[i0 as usize..i0 as usize + need];
    let prod: Vec<Complex64> = (0..n + L).map(|i| seg[i].conj() * seg[L + i]).collect();
    let p = sliding_c(&prod, L);
    let en: Vec<f64> = seg.iter().map(|z| z.norm_sqr()).collect();
    let e = sliding_f(&en, L);
    let m = (0..n).map(|i| ratio(p[i], e[i], e[L + i])).collect();
    Some((m, p[..n].to_vec()))
}

/// Pilot-comb metric and Q(d) for d = i0 .. i0 + n - 1 (needs r[i0 .. i0 + n + PILOT_SPAN]).
pub fn pilot_metric(r: &[Complex64], i0: i64, n: usize) -> Option<(Vec<f64>, Vec<Complex64>)> {
    let rows = pair_rows();
    debug_assert_eq!(rows.len(), N_PAIRS);
    let lag = PILOT_LAG;
    let span = (rows[rows.len() - 1] - rows[0]) * NSYM + n + NFFT;
    if i0 < 0 {
        return None;
    }
    let lo = (i0 as u64).checked_add((rows[0] * NSYM) as u64)?;
    let end = lo.checked_add((span + lag) as u64)?;
    if end > r.len() as u64 {
        return None;
    }
    let seg = &r[lo as usize..end as usize];
    let prod: Vec<Complex64> = (0..span).map(|i| seg[i].conj() * seg[lag + i]).collect();
    let s = sliding_c(&prod, NFFT);
    let en: Vec<f64> = seg.iter().map(|z| z.norm_sqr()).collect();
    let e = sliding_f(&en, NFFT);
    let mut q = vec![Complex64::new(0.0, 0.0); n];
    let mut e1 = vec![0.0; n];
    let mut e2 = vec![0.0; n];
    for &row in &rows {
        let o = (row - rows[0]) * NSYM;
        for i in 0..n {
            q[i] += s[o + i];
            e1[i] += e[o + i];
            e2[i] += e[o + lag + i];
        }
    }
    let m = (0..n).map(|i| ratio(q[i], e1[i], e2[i])).collect();
    Some((m, q))
}

/// Signature shared by `sc_metric` and `pilot_metric`.
pub type MetricFn = fn(&[Complex64], i64, usize) -> Option<(Vec<f64>, Vec<Complex64>)>;

/// SMOOTH-point moving average of `metric` for d = i0 .. i0 + n - 1 and the raw correlation.
/// Positions before r[0] count as 0. Needs SMOOTH / 2 extra samples on each side.
pub fn smoothed(metric: MetricFn, r: &[Complex64], i0: i64, n: usize) -> Option<(Vec<f64>, Vec<Complex64>)> {
    let h = (SMOOTH / 2) as i64;
    let lo = i0.checked_sub(h)?;
    let padl = (-lo).max(0) as usize;
    let want = (n + 2 * h as usize).checked_sub(padl)?;
    let (mut m, mut c) = metric(r, lo + padl as i64, want)?;
    if padl > 0 {
        m.splice(0..0, std::iter::repeat(0.0).take(padl));
        c.splice(0..0, std::iter::repeat(Complex64::new(0.0, 0.0)).take(padl));
    }
    let w = 1.0 / SMOOTH as f64;
    let out = (0..n).map(|k| m[k..k + SMOOTH].iter().map(|v| v * w).sum::<f64>()).collect();
    let h = h as usize;
    Some((out, c[h..h + n].to_vec()))
}

/// Weighted centre of the contiguous region >= TOP_FRACTION * max around argmax: (centre, lo, hi).
/// `None` for an empty input.
pub fn flat_top_centre(m: &[f64]) -> Option<(f64, usize, usize)> {
    if m.is_empty() {
        return None;
    }
    // np.argmax: first maximum; the first NaN wins
    let mut k = 0;
    for (i, &v) in m.iter().enumerate() {
        if v.is_nan() {
            k = i;
            break;
        }
        if v > m[k] {
            k = i;
        }
    }
    let thr = TOP_FRACTION * m[k];
    let top = |i: usize| m[i] >= thr;
    let mut lo = k;
    while lo > 0 && top(lo - 1) {
        lo -= 1;
    }
    let mut hi = k;
    while hi < m.len() - 1 && top(hi + 1) {
        hi += 1;
    }
    let num: f64 = (lo..=hi).map(|i| i as f64 * m[i]).sum();
    let den: f64 = (lo..=hi).map(|i| m[i]).sum();
    Some((num / den, lo, hi))
}

/// SMOOTH-point moving average of |c| (same length, zero padded: np.convolve mode "same").
pub fn smooth_abs(c: &[Complex64]) -> Vec<f64> {
    let h = SMOOTH / 2;
    let w = 1.0 / SMOOTH as f64;
    let a: Vec<f64> = c.iter().map(|z| z.norm()).collect();
    (0..a.len())
        .map(|k| {
            let lo = k.saturating_sub(h);
            let hi = (k + h + 1).min(a.len());
            a[lo..hi].iter().map(|v| v * w).sum::<f64>()
        })
        .collect()
}

/// Mean raw pilot-comb |Q| over centre +/- SMOOTH/2 (not energy-normalised).
pub fn q_at(r: &[Complex64], centre: f64) -> Option<f64> {
    if !centre.is_finite() {
        return None;
    }
    let h = (SMOOTH / 2) as i64;
    let (_, q) = pilot_metric(r, round_half_even(centre).checked_sub(h)?, SMOOTH)?;
    Some(q.iter().map(|z| z.norm()).sum::<f64>() / q.len() as f64)
}

/// Smoothed SC metric at a candidate and P summed over centre +/- 16.
pub fn sc_at(r: &[Complex64], centre: f64) -> Option<(f64, Complex64)> {
    if !centre.is_finite() {
        return None;
    }
    let c = round_half_even(centre);
    let (m, p) = smoothed(sc_metric, r, c.checked_sub(16)?, 33)?;
    Some((m[16], p.iter().fold(Complex64::new(0.0, 0.0), |a, b| a + b)))
}

/// Carrier offset modulo 50 Hz from the Schmidl-Cox correlation phase.
pub fn frac_cfo_hz(p: Complex64, mix_bin: i64) -> f64 {
    let p = if mix_bin.rem_euclid(2) == 1 { -p } else { p };
    p.arg() * FS as f64 / (2.0 * PI * L as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_rows_dense() {
        let r = pair_rows();
        assert_eq!(r.len(), N_PAIRS);
        assert_eq!(r[0], FIRST_PAIR_ROW);
        assert_eq!(*r.last().unwrap(), 64);
    }

    #[test]
    fn rounding() {
        assert_eq!(round_half_even(0.5), 0);
        assert_eq!(round_half_even(1.5), 2);
        assert_eq!(round_half_even(2.5), 2);
        assert_eq!(round_half_even(-0.5), 0);
        assert_eq!(round_half_even(-1.5), -2);
        assert_eq!(mixer_bin(1500.0), 60);
    }

    #[test]
    fn short_input_is_none() {
        let r = vec![Complex64::new(1.0, 0.0); 400];
        assert!(sc_metric(&r, 0, 10).is_some());
        assert!(sc_metric(&r, 0, 100).is_none());
        assert!(sc_metric(&r, -1, 10).is_none());
        assert!(pilot_metric(&r, 0, 10).is_none());
        assert!(flat_top_centre(&[]).is_none());
        assert!(q_at(&r, f64::NAN).is_none());
    }
}
