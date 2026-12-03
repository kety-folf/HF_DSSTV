//! OFDM frame demodulator (port of `hf_dsstv/modem/ofdm_rx.py`, on-air default only:
//! dense pilots, `PHASE_TRACKING = False`, `DD_PHASE = False`, `TIME_INTERP = "linear"`,
//! `TIME_INTERP_VAR = "off"`). See the Python module docstring for the algorithm.
//!
//! `demodulate` returns `None` for everything Python returns `None` for, and also
//! for inputs the Python code would raise on (invalid `center_hz`, non-finite
//! `centre` / `p_sc`); it does not panic on receiver data.
use crate::link::frame_header::{self, FrameClass};
use crate::modem::mapping::demap_llr;
use crate::modem::ofdm_tx;
use crate::modem::params::{
    carrier_bins, profile_by_id, symbol_layout, Profile, SymKind, CARRIER_GAINS, FRAME_SYMBOLS, FS, NCARRIERS, NCP,
    NFFT, NSYM, PILOT_SEQ, REF_SEQ, SC_SEQ,
};
use crate::modem::sync::{frac_cfo_hz, mixer_bin, round_half_even};
use num_complex::Complex64;
use rustfft::FftPlanner;
use std::f64::consts::PI;

/// FFT window advance relative to the channel centroid (samples).
pub const EARLY: f64 = 16.0;
pub const MAX_PPM: f64 = 250.0;
pub const COHERENCE_MIN: f64 = 0.45;
pub const HDR_NORM_MIN: f64 = 0.5;
pub const MIN_SNR_DB: f64 = -15.0;
pub const LLR_CLIP: f64 = 1e6;

type C = Complex64;

#[derive(Clone, Debug)]
pub struct RxResult {
    pub profile_id: u8,
    pub profile: &'static Profile,
    pub class: FrameClass,
    /// Coded-bit LLRs in transmitted (interleaved, whitened) order.
    pub llr: Vec<f64>,
    pub snr_db: f64,
    pub freq_offset_hz: f64,
    /// Index (into the input array) of the block-0 start.
    pub start: f64,
    pub coherence: f64,
    pub drift_ppm: f64,
    /// Equalised data cells (unit amplitude), for the constellation view.
    pub cells: Vec<C>,
}

/// Row indices of the dense layout.
struct Rows {
    known: Vec<usize>, // REF + pilots (23)
    known_seq: Vec<[f64; NCARRIERS]>,
    hdr: Vec<usize>,
    data: Vec<usize>,
    w1: Vec<f64>,
    w2: Vec<f64>,
    noise_scale: Vec<f64>,
}

fn rows() -> Rows {
    let lay = symbol_layout();
    let mut known = vec![1usize];
    known.extend(lay.iter().enumerate().filter(|(_, k)| **k == SymKind::Pilot).map(|(i, _)| i));
    let mut known_seq = vec![REF_SEQ];
    known_seq.extend(std::iter::repeat(PILOT_SEQ).take(known.len() - 1));
    let nk = known.len();
    let w1: Vec<f64> =
        (1..nk - 1).map(|i| (known[i + 1] - known[i]) as f64 / (known[i + 1] - known[i - 1]) as f64).collect();
    let w2: Vec<f64> = w1.iter().map(|w| 1.0 - w).collect();
    let noise_scale = w1.iter().zip(&w2).map(|(a, b)| 1.0 + a * a + b * b).collect();
    Rows {
        known,
        known_seq,
        hdr: lay.iter().enumerate().filter(|(_, k)| **k == SymKind::Header).map(|(i, _)| i).collect(),
        data: lay.iter().enumerate().filter(|(_, k)| **k == SymKind::Data).map(|(i, _)| i).collect(),
        w1,
        w2,
        noise_scale,
    }
}

fn cis(a: f64) -> C {
    C::new(a.cos(), a.sin())
}

fn sum_c(it: impl Iterator<Item = C>) -> C {
    it.fold(C::new(0.0, 0.0), |a, b| a + b)
}

/// Baseband bins of the 16 carriers: -8 .. 7.
fn bb(j: usize) -> i64 {
    j as i64 - (NCARRIERS as i64) / 2
}

fn bb_idx(j: usize) -> usize {
    bb(j).rem_euclid(NFFT as i64) as usize
}

/// FFT rows of the NFFT-sample windows at (fractional) r indices `starts`, flat (starts.len() x NFFT).
/// Removes the carrier offset (phase referenced to `t_ref`), the absolute mixer phase at the
/// window start (r index i is input sample r0 + i) and the fractional part of the start.
fn fft_rows(r: &[C], starts: &[f64], cfo_hz: f64, t_ref: f64, mix_bin: i64, r0: i64) -> Option<Vec<C>> {
    if starts.iter().any(|s| !s.is_finite()) || !cfo_hz.is_finite() || !t_ref.is_finite() {
        return None;
    }
    let fft = FftPlanner::<f64>::new().plan_fft_forward(NFFT);
    let mut out = Vec::with_capacity(starts.len() * NFFT);
    for &s in starts {
        let n0 = round_half_even(s);
        if n0 < 0 || (n0 as u64) + NFFT as u64 > r.len() as u64 {
            return None;
        }
        let frac = s - n0 as f64;
        let mut buf: Vec<C> = (0..NFFT)
            .map(|k| {
                let idx = n0 + k as i64;
                r[idx as usize] * cis(-2.0 * PI * cfo_hz * (idx as f64 - t_ref) / FS as f64)
            })
            .collect();
        fft.process(&mut buf);
        let lo_n = (mix_bin * (n0 + r0).rem_euclid(NFFT as i64)).rem_euclid(NFFT as i64);
        let lo = cis(2.0 * PI * lo_n as f64 / NFFT as f64) * cis(2.0 * PI * mix_bin as f64 * frac / NFFT as f64);
        for (k, v) in buf.iter_mut().enumerate() {
            // signed bin numbers: 0..NFFT/2-1, -NFFT/2..-1
            let sb = if k < NFFT / 2 { k as f64 } else { k as f64 - NFFT as f64 };
            *v = *v * lo * cis(2.0 * PI * sb * frac / NFFT as f64);
        }
        out.extend(buf);
    }
    Some(out)
}

/// Carrier cells (16) of one flat row set.
fn cells_of(y: &[C], row: usize) -> [C; NCARRIERS] {
    let mut c = [C::new(0.0, 0.0); NCARRIERS];
    for (j, v) in c.iter_mut().enumerate() {
        *v = y[row * NFFT + bb_idx(j)];
    }
    c
}

/// Best multiple m of 50 Hz (from `steps`) and the SC x REF product phasor at that shift.
fn int_cfo(y01: &[C], center_hz: f64, steps: &[i64]) -> (i64, C) {
    let bins = carrier_bins(center_hz);
    let (mut best, mut best_m, mut best_z) = (-1.0f64, 0i64, C::new(0.0, 0.0));
    for &m in steps {
        let mut z = C::new(0.0, 0.0);
        let mut k = 0;
        for j in 0..NCARRIERS {
            if bins[j] % 2 != 0 {
                continue;
            }
            let b = (bb(j) + 2 * m).rem_euclid(NFFT as i64) as usize;
            let sign = SC_SEQ[k] * REF_SEQ[j];
            k += 1;
            z += y01[b].conj() * y01[NFFT + b] * sign;
        }
        if z.norm() > best {
            best = z.norm();
            best_m = m;
            best_z = z;
        }
    }
    (best_m, best_z)
}

/// Weighted carrier offset from phasors z advancing over dt seconds.
fn pair_cfo(z: &[C], dt: &[f64]) -> f64 {
    let f0 = z[0].arg() / (2.0 * PI * dt[0]);
    let mut num = 0.0;
    let mut den = 0.0;
    for (zi, di) in z.iter().zip(dt) {
        let res = (*zi * cis(-2.0 * PI * f0 * di)).arg() / (2.0 * PI * di);
        let w = zi.norm();
        num += w * res;
        den += w;
    }
    f0 + num / den
}

/// Per-row delay (samples the window is early w.r.t. the channel centroid) and row power.
fn delays(hn: &[[C; NCARRIERS]]) -> (Vec<f64>, Vec<f64>) {
    let pow: Vec<f64> = hn.iter().map(|row| row.iter().map(|z| z.norm_sqr()).sum()).collect();
    let mut kmax = 0;
    for (i, &p) in pow.iter().enumerate() {
        if p > pow[kmax] {
            kmax = i;
        }
    }
    let c: Vec<C> = hn.iter().map(|row| sum_c((0..NCARRIERS).map(|j| row[j] * hn[kmax][j].conj()))).collect();
    let mut hbar = [C::new(0.0, 0.0); NCARRIERS];
    for (row, ci) in hn.iter().zip(&c) {
        let f = ci.conj() / ci.norm().max(1e-300);
        for j in 0..NCARRIERS {
            hbar[j] += row[j] * f;
        }
    }
    let mean_delay = -sum_c((1..NCARRIERS).map(|j| hbar[j] * hbar[j - 1].conj())).arg() * NFFT as f64 / (2.0 * PI);
    let mut out = Vec::with_capacity(hn.len());
    for row in hn {
        let mut d = [C::new(0.0, 0.0); NCARRIERS];
        for j in 0..NCARRIERS {
            d[j] = row[j] * hbar[j].conj();
        }
        let rot = cis(-sum_c(d.iter().copied()).arg());
        let mut sw = 0.0;
        let mut sj = 0.0;
        let (mut w, mut phi) = ([0.0; NCARRIERS], [0.0; NCARRIERS]);
        for j in 0..NCARRIERS {
            let dj = d[j] * rot;
            phi[j] = dj.arg();
            w[j] = dj.norm() + 1e-300;
            sw += w[j];
            sj += w[j] * j as f64;
        }
        let jm = sj / sw;
        let (mut nb, mut db) = (0.0, 0.0);
        for j in 0..NCARRIERS {
            let dj = j as f64 - jm;
            nb += w[j] * dj * phi[j];
            db += w[j] * dj * dj;
        }
        let beta = nb / db;
        out.push(mean_delay - beta * NFFT as f64 / (2.0 * PI));
    }
    (out, pow)
}

/// Weighted least-squares line `d ~ a + b x` (weights `w`); returns (b, a) like `np.polyfit(.., 1, w=sqrt(w))`.
fn wls_line(x: &[f64], d: &[f64], w: &[f64]) -> (f64, f64) {
    let sw: f64 = w.iter().sum();
    let xm = x.iter().zip(w).map(|(x, w)| x * w).sum::<f64>() / sw;
    let dm = d.iter().zip(w).map(|(d, w)| d * w).sum::<f64>() / sw;
    let (mut sxy, mut sxx) = (0.0, 0.0);
    for i in 0..x.len() {
        sxy += w[i] * (x[i] - xm) * (d[i] - dm);
        sxx += w[i] * (x[i] - xm) * (x[i] - xm);
    }
    let b = sxy / sxx;
    (b, dm - b * xm)
}

/// np.interp for increasing `xp`: edge values outside, exact `fp` on knots.
fn interp(x: f64, xp: &[f64], fp: &[f64]) -> f64 {
    let n = xp.len();
    if x < xp[0] {
        return fp[0];
    }
    if x > xp[n - 1] {
        return fp[n - 1];
    }
    // last j with xp[j] <= x
    let mut j = 0;
    while j + 1 < n && xp[j + 1] <= x {
        j += 1;
    }
    if x == xp[j] || j + 1 == n {
        return fp[j];
    }
    let slope = (fp[j + 1] - fp[j]) / (xp[j + 1] - xp[j]);
    slope * (x - xp[j]) + fp[j]
}

/// 3-tap frequency smoother applied to one row (band edges use the 3-point line).
fn smooth_freq(t: &[C; NCARRIERS]) -> [C; NCARRIERS] {
    let mut u = [C::new(0.0, 0.0); NCARRIERS];
    u[0] = t[0] * (5.0 / 6.0) + t[1] * (1.0 / 3.0) + t[2] * (-1.0 / 6.0);
    for j in 1..NCARRIERS - 1 {
        u[j] = t[j - 1] * (1.0 / 3.0) + t[j] * (1.0 / 3.0) + t[j + 1] * (1.0 / 3.0);
    }
    let l = NCARRIERS - 1;
    u[l] = t[l - 2] * (-1.0 / 6.0) + t[l - 1] * (1.0 / 3.0) + t[l] * (5.0 / 6.0);
    u
}

/// Demodulate the frame whose Schmidl-Cox flat-top centre is r index `centre`.
///
/// `p_sc`: the Schmidl-Cox correlation summed around it (`sync::sc_at`); `r0`: input sample
/// number of `r[0]` (-LP_DELAY for a `Baseband` output).
pub fn demodulate(r: &[C], centre: f64, p_sc: C, center_hz: f64, r0: i64) -> Option<RxResult> {
    if !centre.is_finite() || !p_sc.re.is_finite() || !p_sc.im.is_finite() {
        return None;
    }
    ofdm_tx::bins(center_hz).ok()?; // valid carrier placement (Python raises otherwise)
    let rw = rows();
    let known = &rw.known;
    let nk = known.len();
    let n_sym = FRAME_SYMBOLS;
    let c = mixer_bin(center_hz);
    let mut cfo = frac_cfo_hz(p_sc, c);
    let nsym_f = NSYM as f64;
    let fs = FS as f64;

    let y = fft_rows(r, &[centre, centre + nsym_f], cfo, centre, c, r0)?;
    let (m, _) = int_cfo(&y, center_hz, &[-2, -1, 0, 1, 2]);
    cfo += 50.0 * m as f64;
    // SC -> REF phase advance over one symbol (+/-9.4 Hz) refines the SC estimate
    let y = fft_rows(r, &[centre, centre + nsym_f], cfo, centre, c, r0)?;
    let (_, z01) = int_cfo(&y, center_hz, &[0]);
    cfo += z01.arg() * fs / (2.0 * PI * nsym_f);

    let mut starts: Vec<f64> = (0..n_sym).map(|k| centre + k as f64 * nsym_f).collect();
    let mut drift = 0.0;
    let known_f: Vec<f64> = known.iter().map(|&k| k as f64).collect();
    for _ in 0..2 {
        let y = fft_rows(r, &starts, cfo, centre, c, r0)?;
        let hn: Vec<[C; NCARRIERS]> = (0..nk)
            .map(|i| {
                let cells = cells_of(&y, known[i]);
                let mut row = [C::new(0.0, 0.0); NCARRIERS];
                for j in 0..NCARRIERS {
                    row[j] = cells[j] / (rw.known_seq[i][j] * CARRIER_GAINS[j]);
                }
                row
            })
            .collect();
        let (d, w) = delays(&hn);
        let wsum: f64 = w.iter().sum();
        if d.iter().any(|v| !v.is_finite()) || !(wsum > 0.0) {
            return None;
        }
        let wl: Vec<f64> = w.iter().map(|v| v + 1e-300).collect(); // sqrt(w + 1e-300)^2
        let (mut b, mut a) = wls_line(&known_f, &d, &wl);
        let lim = MAX_PPM * 1e-6 * nsym_f;
        if b.abs() > lim {
            b = b.clamp(-lim, lim);
            let num: f64 = (0..nk).map(|i| w[i] * (d[i] - b * known_f[i])).sum();
            a = num / wsum;
        }
        for (k, s) in starts.iter_mut().enumerate() {
            *s += a + b * k as f64 - EARLY;
        }
        drift += b / nsym_f * 1e6;
    }
    let y = fft_rows(r, &starts, cfo, centre, c, r0)?;
    let mut cells: Vec<[C; NCARRIERS]> = (0..n_sym).map(|k| cells_of(&y, k)).collect();

    // residual carrier offset from the phase advance between known rows
    let hn: Vec<[C; NCARRIERS]> = (0..nk)
        .map(|i| {
            let mut row = [C::new(0.0, 0.0); NCARRIERS];
            for j in 0..NCARRIERS {
                row[j] = cells[known[i]][j] / (rw.known_seq[i][j] * CARRIER_GAINS[j]);
            }
            row
        })
        .collect();
    let z: Vec<C> = (1..nk).map(|i| sum_c((0..NCARRIERS).map(|j| hn[i][j] * hn[i - 1][j].conj()))).collect();
    let dt: Vec<f64> = (1..nk).map(|i| (known[i] - known[i - 1]) as f64 * nsym_f / fs).collect();
    if z.iter().map(|v| v.norm()).sum::<f64>() <= 0.0 {
        return None;
    }
    let dfr = pair_cfo(&z, &dt);
    for (k, row) in cells.iter_mut().enumerate() {
        let rot = cis(-2.0 * PI * dfr * k as f64 * nsym_f / fs);
        for v in row.iter_mut() {
            *v *= rot;
        }
    }
    cfo += dfr;

    // channel estimate
    let hraw: Vec<[C; NCARRIERS]> = (0..nk)
        .map(|i| {
            let mut row = [C::new(0.0, 0.0); NCARRIERS];
            for j in 0..NCARRIERS {
                row[j] = cells[known[i]][j] / rw.known_seq[i][j];
            }
            row
        })
        .collect();
    let hn: Vec<[C; NCARRIERS]> = hraw
        .iter()
        .map(|row| {
            let mut o = *row;
            for j in 0..NCARRIERS {
                o[j] = row[j] / CARRIER_GAINS[j];
            }
            o
        })
        .collect();
    let slope = sum_c(hn.iter().flat_map(|row| (1..NCARRIERS).map(move |j| row[j] * row[j - 1].conj()))).arg();
    let ramp: Vec<C> = (0..NCARRIERS).map(|j| cis(-slope * j as f64)).collect();
    let hs: Vec<[C; NCARRIERS]> = hn
        .iter()
        .map(|row| {
            let mut t = *row;
            for j in 0..NCARRIERS {
                t[j] = row[j] * ramp[j];
            }
            let u = smooth_freq(&t);
            let mut o = u;
            for j in 0..NCARRIERS {
                o[j] = u[j] / ramp[j] * CARRIER_GAINS[j];
            }
            o
        })
        .collect();
    // linear interpolation in time to every symbol
    let mut h = vec![[C::new(0.0, 0.0); NCARRIERS]; n_sym];
    for j in 0..NCARRIERS {
        let re: Vec<f64> = hs.iter().map(|row| row[j].re).collect();
        let im: Vec<f64> = hs.iter().map(|row| row[j].im).collect();
        for (s, hrow) in h.iter_mut().enumerate() {
            let x = s as f64;
            hrow[j] = C::new(interp(x, &known_f, &re), interp(x, &known_f, &im));
        }
    }

    // per-carrier noise (received-bin domain)
    let mut var_b = [0.0f64; NCARRIERS];
    let mut p_b = [0.0f64; NCARRIERS];
    for j in 0..NCARRIERS {
        let mut sv = 0.0;
        for i in 0..nk - 2 {
            let resid = hraw[i + 1][j] - (hraw[i][j] * rw.w1[i] + hraw[i + 2][j] * rw.w2[i]);
            sv += resid.norm_sqr() / rw.noise_scale[i];
        }
        var_b[j] = sv / (nk - 2) as f64;
        p_b[j] = hraw.iter().map(|row| row[j].norm_sqr()).sum::<f64>() / nk as f64;
    }
    let mean_var = var_b.iter().sum::<f64>() / NCARRIERS as f64;
    let mean_pb = p_b.iter().sum::<f64>() / NCARRIERS as f64;
    if !mean_var.is_finite() || !mean_pb.is_finite() {
        return None; // Python ends in None here too (non-finite SNR / header)
    }
    let floor = 1e-12 * mean_pb + 1e-300;
    let sig2: Vec<f64> = var_b.iter().map(|v| (0.5 * v + 0.5 * mean_var).max(floor)).collect();
    let s_tot: f64 = (0..NCARRIERS).map(|j| (p_b[j] - var_b[j]).max(0.0)).sum();
    let n_2500 = 100.0 * mean_var.max(floor);
    let snr_db = 10.0 * (s_tot.max(1e-30) / n_2500).log10();

    // header soft values: maximum-ratio combined Re(Y conj(H)) / mean|H|^2
    let hh: Vec<C> = rw.hdr.iter().flat_map(|&k| h[k].iter().copied()).collect();
    let ph = hh.iter().map(|z| z.norm_sqr()).sum::<f64>() / hh.len() as f64;
    if !(ph.is_finite() && ph > 0.0) {
        return None;
    }
    let hc: Vec<C> = rw.hdr.iter().flat_map(|&k| cells[k].iter().copied()).collect();
    let soft: Vec<f64> = hc.iter().zip(&hh).map(|(c, h)| (c * h.conj()).re / ph).collect();
    if soft.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let hdr = frame_header::decode(&soft)?;
    let norm = soft.iter().map(|v| v * v).sum::<f64>().sqrt();
    if !(norm > 0.0 && hdr.2 * (soft.len() as f64).sqrt() / norm >= HDR_NORM_MIN) {
        return None;
    }
    let profile = profile_by_id(hdr.0)?;

    let mut coh = 0.0;
    for i in 1..nk {
        let num = sum_c((0..NCARRIERS).map(|j| hraw[i][j] * hraw[i - 1][j].conj())).norm();
        let a: f64 = hraw[i].iter().map(|z| z.norm_sqr()).sum();
        let b: f64 = hraw[i - 1].iter().map(|z| z.norm_sqr()).sum();
        coh += num / (a * b).sqrt().max(1e-300);
    }
    let coherence = coh / (nk - 1) as f64;
    if !(coherence >= COHERENCE_MIN) || !(snr_db >= MIN_SNR_DB) {
        return None;
    }

    // equalise the data cells; per-cell noise variance sig2 / |H|^2
    let mut zd = Vec::with_capacity(rw.data.len() * NCARRIERS);
    let mut vd = Vec::with_capacity(zd.capacity());
    for &k in &rw.data {
        for j in 0..NCARRIERS {
            zd.push(cells[k][j] / h[k][j]);
            vd.push(sig2[j] / h[k][j].norm_sqr());
        }
    }
    // cells Python turns into NaN LLRs (-> 0) are zeroed here so the demapper never sees them
    let bad: Vec<bool> = zd.iter().zip(&vd).map(|(z, v)| !(z.re.is_finite() && z.im.is_finite()) || v.is_nan()).collect();
    let zs: Vec<C> = zd.iter().zip(&bad).map(|(z, &b)| if b { C::new(0.0, 0.0) } else { *z }).collect();
    let vs: Vec<f64> = vd.iter().zip(&bad).map(|(v, &b)| if b { 1.0 } else { *v }).collect();
    let bpc = profile.bits_per_cell;
    let mut llr = demap_llr(&zs, &vs, bpc);
    for (i, l) in llr.iter_mut().enumerate() {
        *l = if bad[i / bpc] || l.is_nan() { 0.0 } else { l.clamp(-LLR_CLIP, LLR_CLIP) };
    }
    if !(snr_db.is_finite() && cfo.is_finite()) {
        return None;
    }
    Some(RxResult {
        profile_id: profile.id,
        profile,
        class: hdr.1,
        llr,
        snr_db,
        freq_offset_hz: cfo,
        start: starts[0] - (NCP as f64 - EARLY),
        coherence,
        drift_ppm: drift,
        cells: zd,
    })
}
