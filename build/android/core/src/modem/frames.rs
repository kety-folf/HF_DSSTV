//! Frame layer: whitening and build_frame (the receiver follows).
use crate::link::frame_header::FrameClass;
use crate::modem::interleave::{deinterleave, interleave};
use crate::modem::ofdm_rx::{demodulate, EARLY};
use crate::modem::sync::{
    flat_top_centre, pilot_metric, q_at, round_half_even, sc_at, smooth_abs, smoothed, Baseband, ALIASES, LP_DELAY,
    PILOT_LAG, PILOT_SPAN, PILOT_THRESHOLD, REFINE_SPAN, SMOOTH,
};
use num_complex::Complex64;
use crate::modem::ldpc::LdpcCode;
use crate::modem::ofdm_tx::modulate_frame;
use crate::modem::params::{Profile, FRAME_SAMPLES, FRAME_SYMBOLS, FS, LDPC_N, NCP, NSYM};
use std::sync::OnceLock;

/// First n bits of the DVB-S PRBS 1 + x^14 + x^15, init 100101010000000.
pub fn whitening_prbs(n: usize) -> Vec<u8> {
    let mut reg: [u8; 15] = [1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0]; // r1 .. r15
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let b = reg[13] ^ reg[14];
        out.push(b);
        reg.copy_within(0..14, 1);
        reg[0] = b;
    }
    out
}

/// Longest frame: QAM32, 5 codewords.
pub const WHITENING_LEN: usize = 5 * LDPC_N;

/// The whitening sequence for the longest frame, computed once.
pub fn whitening() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| whitening_prbs(WHITENING_LEN))
}

/// Whitened, interleaved coded bits of one frame (codewords_per_frame * 672).
pub fn frame_coded_bits(profile: &Profile, payloads: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    if payloads.len() != profile.codewords_per_frame {
        return Err(format!(
            "{} needs {} payloads, got {}",
            profile.name,
            profile.codewords_per_frame,
            payloads.len()
        ));
    }
    let code = LdpcCode::get(profile.ldpc_rate());
    let nbytes = profile.info_bytes_per_codeword();
    let mut cws = Vec::with_capacity(payloads.len() * LDPC_N);
    for p in payloads {
        if p.len() != nbytes {
            return Err(format!("payload must be {nbytes} bytes, got {}", p.len()));
        }
        let bits: Vec<u8> = p.iter().flat_map(|&b| (0..8).rev().map(move |i| (b >> i) & 1)).collect();
        cws.extend(code.encode(&bits));
    }
    let mut coded = interleave(&cws);
    for (c, w) in coded.iter_mut().zip(whitening()) {
        *c ^= w;
    }
    Ok(coded)
}

/// Waveform (8 kHz, FRAME_SAMPLES long) of one frame carrying `payloads`.
pub fn build_frame(
    profile: &Profile,
    class: FrameClass,
    payloads: &[Vec<u8>],
    center_hz: f64,
) -> Result<Vec<f64>, String> {
    modulate_frame(profile, class, &frame_coded_bits(profile, payloads)?, center_hz)
}

/// Airtime in seconds of one built frame (same for every profile).
pub fn frame_seconds(_profile: &Profile) -> f64 {
    FRAME_SAMPLES as f64 / FS as f64
}

// ---------------------------------------------------------------------------
// Streaming receiver (port of `FrameReceiver` in hf_dsstv/modem/frames.py,
// default dense layout). See the Python module docstring for the algorithm.
// ---------------------------------------------------------------------------

/// One decoded frame. `payloads[i]` is `None` for a codeword that did not converge.
#[derive(Clone, Debug)]
pub struct DecodedFrame {
    pub profile: &'static Profile,
    pub class: FrameClass,
    pub payloads: Vec<Option<Vec<u8>>>,
    pub snr_db: f64,
    pub freq_offset_hz: f64,
    /// Input sample number of the block-0 start (since construction / the last flush).
    pub start_sample: i64,
    /// Equalised data cells (for display only).
    pub cells: Vec<C>,
}

type C = Complex64;

pub const SEARCH_BLOCK: usize = 4 * NSYM;
pub const KEEP_MARGIN: usize = 256;
pub const KEEP: usize = 2 * PILOT_LAG + 2 * KEEP_MARGIN;
pub const LOOKAHEAD: usize = SEARCH_BLOCK + REFINE_SPAN + SMOOTH + PILOT_SPAN + 2 * PILOT_LAG + NSYM;
pub const MAX_TRIES: usize = 3;
pub const GRID_HALF: usize = NSYM / 2;
pub const WINDOW_TO_START: usize = NCP - EARLY as usize;
pub const NEED_AFTER_START: usize = (FRAME_SYMBOLS - 1) * NSYM + NSYM + 160;
pub const COMPLETE_SLACK: i64 = 8;
pub const FLUSH_PAD: usize = LOOKAHEAD + SEARCH_BLOCK + NEED_AFTER_START;
/// LDPC iterations (the Python default).
pub const LDPC_MAX_ITER: usize = 50;

type Tries = Vec<(f64, C)>;

/// np.argmax (first maximum; the first NaN wins). `None` for an empty slice.
fn argmax(m: &[f64]) -> Option<usize> {
    if m.is_empty() {
        return None;
    }
    let mut k = 0;
    for (i, &v) in m.iter().enumerate() {
        if v.is_nan() {
            return Some(i);
        }
        if v > m[k] {
            k = i;
        }
    }
    Some(k)
}

struct Detection {
    d0: i64,
    d1: i64,
    dstar: f64,
    tries: Tries,
}

pub struct FrameReceiver {
    center_hz: f64,
    bb: Baseband,
    buf: Vec<C>,
    /// Input sample number of `buf[0]`.
    buf0: i64,
    /// Next candidate start position to test.
    pos: i64,
    pending: Option<Detection>,
    last_start: i64,
}

impl FrameReceiver {
    pub fn new(center_hz: f64) -> Self {
        // An invalid centre never decodes anything (Python raises in the constructor).
        FrameReceiver {
            center_hz,
            bb: Baseband::new(center_hz),
            buf: Vec::new(),
            buf0: -(LP_DELAY as i64),
            pos: 0,
            pending: None,
            last_start: -10 * FRAME_SAMPLES as i64,
        }
    }

    fn reset(&mut self) {
        self.bb = Baseband::new(self.center_hz);
        self.buf.clear();
        self.buf0 = -(LP_DELAY as i64);
        self.pos = 0;
        self.pending = None;
        self.last_start = -10 * FRAME_SAMPLES as i64;
    }

    pub fn buffered_samples(&self) -> usize {
        self.buf.len()
    }

    pub fn feed(&mut self, x: &[f64]) -> Vec<DecodedFrame> {
        if x.is_empty() {
            return Vec::new();
        }
        let x: Vec<f64> = x.iter().map(|&v| if v.is_finite() { v } else { 0.0 }).collect();
        let y = self.bb.process(&x);
        self.buf.extend(y);
        self.run(None)
    }

    pub fn flush(&mut self) -> Vec<DecodedFrame> {
        let real_end = self.bb.n_in as i64;
        let y = self.bb.process(&vec![0.0; LP_DELAY + FLUSH_PAD]);
        self.buf.extend(y);
        let out = self.run(Some(real_end));
        self.reset();
        out
    }

    fn trim(&mut self) {
        let cut = self.pos - KEEP as i64 - self.buf0;
        if cut > 0 {
            let cut = (cut as usize).min(self.buf.len());
            self.buf.drain(..cut);
            self.buf0 += cut as i64;
        }
    }

    fn run(&mut self, real_end: Option<i64>) -> Vec<DecodedFrame> {
        let mut out = Vec::new();
        loop {
            let end = self.buf0 + self.buf.len() as i64;
            let d0 = self.pos;
            if let Some(re) = real_end {
                if d0 >= re {
                    break;
                }
            }
            if d0 + LOOKAHEAD as i64 > end {
                break;
            }
            let cand = match self.pending.take() {
                Some(c) if c.d0 == d0 => c,
                _ => match self.detect(d0) {
                    Some(c) => c,
                    None => {
                        self.pos = d0 + SEARCH_BLOCK as i64;
                        self.trim();
                        continue;
                    }
                },
            };
            if !cand.tries.is_empty() {
                let cmax = cand.tries.iter().map(|t| t.0).fold(f64::NEG_INFINITY, f64::max);
                if cmax - WINDOW_TO_START as f64 + NEED_AFTER_START as f64 > end as f64 {
                    self.pending = Some(cand);
                    break; // wait for the rest of the frame
                }
            }
            let mut frame = None;
            for &(c, p) in &cand.tries {
                let complete = match real_end {
                    None => true,
                    Some(re) => {
                        c - WINDOW_TO_START as f64 + (FRAME_SYMBOLS * NSYM) as f64 - COMPLETE_SLACK as f64 <= re as f64
                    }
                };
                if complete {
                    frame = self.decode(c, p);
                }
                if let Some(f) = &frame {
                    if f.start_sample > self.last_start + (FRAME_SAMPLES / 2) as i64 {
                        break;
                    }
                }
                frame = None;
            }
            match frame {
                Some(f) => {
                    self.last_start = f.start_sample;
                    self.pos = (cand.d1 + 1).max(f.start_sample + FRAME_SAMPLES as i64 - NSYM as i64);
                    out.push(f);
                }
                None => {
                    // skip this detection and its comb aliases
                    let skip = cand.dstar.floor() as i64 + 2 * PILOT_LAG as i64 + 200;
                    self.pos = (cand.d1 + 1).max(skip);
                }
            }
            self.trim();
        }
        out
    }

    /// Pilot-comb detection in [d0, d0 + SEARCH_BLOCK); None if nothing crosses.
    fn detect(&self, d0: i64) -> Option<Detection> {
        let b0 = self.buf0;
        let (m, _) = smoothed(pilot_metric, &self.buf, d0 - b0, SEARCH_BLOCK)?;
        let hit = m.iter().position(|&v| v >= PILOT_THRESHOLD)?;
        let d1 = d0 + hit as i64;
        let (mr, q) = smoothed(pilot_metric, &self.buf, d1 - b0, REFINE_SPAN)?;
        let sq = smooth_abs(&q);
        let k0 = argmax(&sq[..PILOT_LAG.min(sq.len())])? as i64;
        let on_grid: Vec<bool> = (0..sq.len() as i64)
            .map(|i| (i - k0 + GRID_HALF as i64).rem_euclid(PILOT_LAG as i64) < 2 * GRID_HALF as i64)
            .collect();
        let masked: Vec<f64> = sq.iter().zip(&on_grid).map(|(&v, &g)| if g { v } else { -1.0 }).collect();
        let k = argmax(&masked)?;
        let centre_of = |k: usize| -> Option<f64> {
            let lo = k.saturating_sub(NSYM);
            let hi = (k + NSYM).min(mr.len());
            Some(d1 as f64 + lo as f64 + flat_top_centre(&mr[lo..hi])?.0)
        };
        let dstar = centre_of(k)?;
        let mut tries = self.alias_tries(dstar);
        // A loud tone after the frame can win the raw-|Q| peak; add the normalised peak's candidates.
        let masked_n: Vec<f64> = mr.iter().zip(&on_grid).map(|(&v, &g)| if g { v } else { -1.0 }).collect();
        let kn = argmax(&masked_n)?;
        let dstar_n = centre_of(kn)?;
        if (dstar_n - dstar).abs() > GRID_HALF as f64 {
            let extra: Tries = self
                .alias_tries(dstar_n)
                .into_iter()
                .filter(|t| tries.iter().all(|(c, _)| (t.0 - c).abs() > GRID_HALF as f64))
                .collect();
            tries.extend(extra);
        }
        // The expected back-to-back start (if any) is tried first.
        if let Some(e) = self.expected_centre(d0, d1) {
            let first = self.alias_tries(e);
            let rest: Tries = tries
                .into_iter()
                .filter(|t| first.iter().all(|(c, _)| (t.0 - c).abs() > GRID_HALF as f64))
                .collect();
            tries = first;
            tries.extend(rest);
        }
        Some(Detection { d0, d1, dstar, tries })
    }

    /// centre and its aliases, ranked by pilot comb + Schmidl-Cox, best MAX_TRIES.
    fn alias_tries(&self, centre: f64) -> Tries {
        let b0 = self.buf0 as f64;
        let mut cands: Vec<(f64, f64, f64, C)> = Vec::new();
        for j in ALIASES {
            let c = centre + (j * PILOT_LAG as i64) as f64;
            if c - WINDOW_TO_START as f64 <= (self.last_start + (FRAME_SAMPLES / 2) as i64) as f64
                || c - (KEEP_MARGIN as f64) < b0
            {
                continue;
            }
            let (Some((s, p)), Some(q)) = (sc_at(&self.buf, c - b0), q_at(&self.buf, c - b0)) else {
                continue;
            };
            cands.push((q, s, c, p));
        }
        if cands.is_empty() {
            return Vec::new();
        }
        let qm = cands.iter().map(|t| t.0).fold(f64::NEG_INFINITY, f64::max);
        let qmax = if qm == 0.0 || qm.is_nan() { 1.0 } else { qm };
        cands.sort_by(|a, b| (-(a.0 / qmax + a.1)).total_cmp(&-(b.0 / qmax + b.1)));
        cands.into_iter().take(MAX_TRIES).map(|(_, _, c, p)| (c, p)).collect()
    }

    /// Flat-top centre of a frame sent back to back after the last decoded one.
    fn expected_centre(&self, d0: i64, d1: i64) -> Option<f64> {
        if self.last_start <= -(FRAME_SAMPLES as i64) {
            return None; // nothing decoded since the reset
        }
        let b0 = self.buf0;
        let fs = FRAME_SAMPLES as i64;
        let base = self.last_start + WINDOW_TO_START as i64;
        let m = (-((-(d0 - NSYM as i64 - base)).div_euclid(fs))).max(1); // ceil division
        let e = base + m * fs;
        if e + 2 * NSYM as i64 > d1 + REFINE_SPAN as i64 || e - 2 * (NSYM as i64) - (SMOOTH as i64) < b0 {
            return None;
        }
        let s = e - 2 * NSYM as i64;
        let (mr, q) = smoothed(pilot_metric, &self.buf, s - b0, 4 * NSYM)?;
        let mx = mr[NSYM..3 * NSYM].iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if mx < PILOT_THRESHOLD {
            return None;
        }
        let sq = smooth_abs(&q);
        let k = NSYM + argmax(&sq[NSYM..3 * NSYM])?;
        let (lo, hi) = (k - NSYM, k + NSYM);
        Some((s + lo as i64) as f64 + flat_top_centre(&mr[lo..hi])?.0)
    }

    fn decode(&self, centre: f64, p: C) -> Option<DecodedFrame> {
        let res = demodulate(&self.buf, centre - self.buf0 as f64, p, self.center_hz, self.buf0)?;
        let prof = res.profile;
        let n = prof.codewords_per_frame * LDPC_N;
        if res.llr.len() != n {
            return None;
        }
        let w = whitening();
        let llr: Vec<f64> = res.llr.iter().zip(&w[..n]).map(|(&l, &b)| if b == 1 { -l } else { l }).collect();
        let llr = deinterleave(&llr);
        let code = LdpcCode::get(prof.ldpc_rate());
        let mut payloads = Vec::with_capacity(prof.codewords_per_frame);
        for i in 0..prof.codewords_per_frame {
            let (info, ok) = code.decode(&llr[i * LDPC_N..(i + 1) * LDPC_N], LDPC_MAX_ITER);
            payloads.push(if ok { Some(pack_bits(&info)) } else { None });
        }
        if payloads.iter().all(|p| p.is_none()) {
            return None; // no codeword converged: treat as no frame
        }
        Some(DecodedFrame {
            profile: prof,
            class: res.class,
            payloads,
            snr_db: res.snr_db,
            freq_offset_hz: res.freq_offset_hz,
            start_sample: round_half_even(self.buf0 as f64 + res.start),
            cells: res.cells,
        })
    }
}

/// np.packbits (MSB first, zero padded).
fn pack_bits(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8)
        .map(|c| c.iter().enumerate().fold(0u8, |a, (i, &b)| a | ((b & 1) << (7 - i))))
        .collect()
}
