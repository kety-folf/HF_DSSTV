//! Channel busy detector (port of `hf_dsstv/station/busy.py`).
//!
//! Two tests; the channel is busy if EITHER fires (a false "clear" is the worse error):
//!
//! * Relative: in-band power over `center_hz +- 250 Hz` against the median per-Hz power over
//!   300-2700 Hz excluding `center_hz +- 350 Hz`, scaled to the in-band bandwidth. Fires above
//!   `threshold_db`. This is `level_db()`.
//! * Absolute: mean whole-band (300-2700 Hz) power over the last `window_s` against a tracked
//!   idle floor. Fires above `abs_threshold_db`. This is `abs_level_db()`.
//!
//! The idle floor starts as the 10th percentile of the first `window_s` of 0.25 s blocks (or is
//! seeded); afterwards only blocks judged idle move it: down at once, up by at most
//! `floor_rise_db_per_s`. `ready()` needs `min_history_s` of audio.
//!
//! Feed only audio heard while not transmitting.

use std::collections::VecDeque;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

const FS: usize = 8000;
const NFFT: usize = 512;
const INBAND_HALF_HZ: f64 = 250.0;
const FLOOR_LO_HZ: f64 = 300.0;
const FLOOR_HI_HZ: f64 = 2700.0;
const FLOOR_EXCLUDE_HALF_HZ: f64 = 350.0;
const BLOCK: usize = FS / 4; // 0.25 s blocks for whole-band power
const BLOCK_S: f64 = BLOCK as f64 / FS as f64;
const INIT_PERCENTILE: f64 = 10.0;
/// Minimum floor: whole-band block power of about -120 dBFS noise. Blocks at or below it
/// (digital silence) are never learned, so the floor stays positive.
const FLOOR_MIN: f64 = 1e-6;

pub struct BusyDetector {
    threshold_db: f64,
    abs_threshold_db: f64,
    n: usize,
    buf: Vec<f32>, // ring buffer of the last `window_s`
    w: usize,
    filled: usize,
    inband: Vec<bool>,
    inband_count: usize,
    sides: Vec<bool>,
    win: Vec<f64>,
    wide: Vec<bool>,
    fft_psd: Arc<dyn Fft<f64>>,
    fft_block: Arc<dyn Fft<f64>>,
    pending: Vec<f64>,
    bpw: usize,
    recent: VecDeque<f64>,
    init: Vec<f64>,
    floor: Option<f64>,
    blocks: usize,
    busy_blocks: usize,
    min_blocks: usize,
    rise: f64,
    gate: f64,
}

impl Default for BusyDetector {
    fn default() -> Self {
        Self::new(1500.0, 2.0, 3.0, 4.0, 10.0, 1.0 / 30.0)
    }
}

/// numpy `percentile` (linear interpolation) of an unsorted, non-empty slice.
fn percentile(values: &[f64], q: f64) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let pos = q / 100.0 * (v.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = (lo + 1).min(v.len() - 1);
    let t = pos - lo as f64;
    v[lo] + (v[hi] - v[lo]) * t
}

/// numpy `median`.
fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let m = v.len() / 2;
    if v.len() % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2.0
    }
}

impl BusyDetector {
    pub fn new(
        center_hz: f64,
        window_s: f64,
        threshold_db: f64,
        abs_threshold_db: f64,
        min_history_s: f64,
        floor_rise_db_per_s: f64,
    ) -> Self {
        let n = ((window_s * FS as f64).round_ties_even().max(1.0)) as usize;
        let freq = |k: usize| k as f64 * FS as f64 / NFFT as f64;
        let nbin = NFFT / 2 + 1;
        let inband: Vec<bool> =
            (0..nbin).map(|k| (freq(k) - center_hz).abs() <= INBAND_HALF_HZ).collect();
        let sides: Vec<bool> = (0..nbin)
            .map(|k| {
                let f = freq(k);
                (FLOOR_LO_HZ..=FLOOR_HI_HZ).contains(&f)
                    && (f - center_hz).abs() > FLOOR_EXCLUDE_HALF_HZ
            })
            .collect();
        // numpy.hanning: symmetric.
        let win: Vec<f64> = (0..NFFT)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (NFFT - 1) as f64).cos())
            .collect();
        let wide: Vec<bool> = (0..=BLOCK / 2)
            .map(|k| {
                let f = k as f64 * FS as f64 / BLOCK as f64;
                (FLOOR_LO_HZ..=FLOOR_HI_HZ).contains(&f)
            })
            .collect();
        let mut planner = FftPlanner::<f64>::new();
        let bpw = ((window_s / BLOCK_S).round_ties_even().max(1.0)) as usize;
        let min_blocks = bpw.max((min_history_s / BLOCK_S).round_ties_even().max(0.0) as usize);
        BusyDetector {
            threshold_db,
            abs_threshold_db,
            n,
            buf: vec![0.0; n],
            w: 0,
            filled: 0,
            inband_count: inband.iter().filter(|b| **b).count(),
            inband,
            sides,
            win,
            wide,
            fft_psd: planner.plan_fft_forward(NFFT),
            fft_block: planner.plan_fft_forward(BLOCK),
            pending: Vec::new(),
            bpw,
            recent: VecDeque::with_capacity(bpw),
            init: Vec::new(),
            floor: None,
            blocks: 0,
            busy_blocks: 0,
            min_blocks,
            rise: 10f64.powf(floor_rise_db_per_s * BLOCK_S / 10.0),
            gate: 10f64.powf(abs_threshold_db / 10.0),
        }
    }

    /// Set the idle floor (in the units of `floor_db()`), e.g. restored from a previous run.
    pub fn seed_floor(&mut self, db: f64) -> Result<(), String> {
        if !db.is_finite() {
            return Err(format!("floor db must be finite, got {db}"));
        }
        self.floor = Some(10f64.powf(db / 10.0).max(FLOOR_MIN));
        Ok(())
    }

    /// Discard the floor and relearn it from the next `min_history_s` of audio.
    pub fn reseed(&mut self) {
        self.floor = None;
        self.init.clear();
        self.recent.clear();
        self.blocks = 0;
        self.busy_blocks = 0;
    }

    /// Seconds of audio the channel has been continuously occupied (0 when clear).
    pub fn busy_for_s(&self) -> f64 {
        self.busy_blocks as f64 * BLOCK_S
    }

    /// Current idle floor in dB (arbitrary but stable units); `None` before one exists.
    pub fn floor_db(&self) -> Option<f64> {
        self.floor.map(|f| 10.0 * f.log10())
    }

    /// Feed 8 kHz mono samples; non-finite values count as 0.
    pub fn feed(&mut self, samples_8k: &[f32]) {
        if samples_8k.is_empty() {
            return;
        }
        let x: Vec<f32> = samples_8k.iter().map(|v| if v.is_finite() { *v } else { 0.0 }).collect();
        let tail = &x[x.len().saturating_sub(self.n)..];
        let mut i = 0;
        while i < tail.len() {
            let k = (tail.len() - i).min(self.n - self.w);
            self.buf[self.w..self.w + k].copy_from_slice(&tail[i..i + k]);
            self.w = (self.w + k) % self.n;
            i += k;
        }
        self.filled = self.n.min(self.filled + x.len());
        self.pending.extend(x.iter().map(|v| *v as f64));
        let nb = self.pending.len() / BLOCK;
        for b in 0..nb {
            let seg: Vec<f64> = self.pending[b * BLOCK..(b + 1) * BLOCK].to_vec();
            let mut spec: Vec<Complex<f64>> = seg.iter().map(|v| Complex::new(*v, 0.0)).collect();
            self.fft_block.process(&mut spec);
            let power: f64 =
                spec[..=BLOCK / 2].iter().zip(&self.wide).filter(|(_, w)| **w).map(|(c, _)| c.norm_sqr()).sum();
            self.block(&seg, power);
        }
        self.pending.drain(..nb * BLOCK);
    }

    fn mean_recent(&self) -> f64 {
        self.recent.iter().sum::<f64>() / self.recent.len() as f64
    }

    fn block(&mut self, seg: &[f64], power: f64) {
        self.blocks += 1;
        if self.recent.len() == self.bpw {
            self.recent.pop_front();
        }
        self.recent.push_back(power);
        let rel = self.rel_db(seg);
        if let Some(floor) = self.floor {
            let occupied = rel > self.threshold_db || self.mean_recent() > floor * self.gate;
            self.busy_blocks = if occupied { self.busy_blocks + 1 } else { 0 };
        }
        if !power.is_finite() || power <= FLOOR_MIN {
            return; // digital silence: never learned
        }
        let floor = match self.floor {
            None => {
                self.init.push(power);
                if self.init.len() >= self.bpw {
                    self.floor = Some(percentile(&self.init, INIT_PERCENTILE));
                    self.init.clear();
                }
                return;
            }
            Some(f) => f,
        };
        if power > floor * self.gate || rel > self.threshold_db {
            return; // occupied block: never learned
        }
        self.floor = Some(if power < floor {
            power.max(FLOOR_MIN)
        } else {
            floor * (power / floor).min(self.rise)
        });
    }

    fn rel_db(&self, x: &[f64]) -> f64 {
        if x.len() < NFFT {
            return f64::NEG_INFINITY;
        }
        let nbin = NFFT / 2 + 1;
        let mut psd = vec![0.0f64; nbin];
        let mut count = 0usize;
        let mut start = 0;
        while start + NFFT <= x.len() {
            let mut spec: Vec<Complex<f64>> =
                (0..NFFT).map(|i| Complex::new(x[start + i] * self.win[i], 0.0)).collect();
            self.fft_psd.process(&mut spec);
            for (p, c) in psd.iter_mut().zip(&spec[..nbin]) {
                *p += c.norm_sqr();
            }
            count += 1;
            start += NFFT / 2;
        }
        for p in psd.iter_mut() {
            *p /= count as f64;
        }
        let inband: f64 = psd.iter().zip(&self.inband).filter(|(_, m)| **m).map(|(p, _)| *p).sum();
        let side: Vec<f64> = psd.iter().zip(&self.sides).filter(|(_, m)| **m).map(|(p, _)| *p).collect();
        let floor = median(&side) * self.inband_count as f64;
        if floor <= 0.0 {
            return if inband > 0.0 { f64::INFINITY } else { f64::NEG_INFINITY };
        }
        10.0 * (inband.max(1e-300) / floor).log10()
    }

    /// True once `min_history_s` (>= `window_s`) of audio has been fed.
    pub fn ready(&self) -> bool {
        self.filled >= self.n && self.blocks >= self.min_blocks
    }

    /// Relative test: in-band power over the scaled sideband noise floor, in dB.
    pub fn level_db(&self) -> f64 {
        let mut ordered: Vec<f64> = Vec::with_capacity(self.n);
        ordered.extend(self.buf[self.w..].iter().map(|v| *v as f64));
        ordered.extend(self.buf[..self.w].iter().map(|v| *v as f64));
        self.rel_db(&ordered[self.n - self.filled..])
    }

    /// Absolute test: recent whole-band power over the idle floor, in dB.
    pub fn abs_level_db(&self) -> f64 {
        let floor = match self.floor {
            Some(f) if self.recent.len() >= self.bpw => f,
            _ => return f64::NEG_INFINITY,
        };
        let recent = self.mean_recent();
        if floor <= 0.0 {
            return if recent > 0.0 { f64::INFINITY } else { f64::NEG_INFINITY };
        }
        10.0 * (recent.max(1e-300) / floor).log10()
    }

    pub fn is_busy(&self) -> bool {
        self.ready() && (self.level_db() > self.threshold_db || self.abs_level_db() > self.abs_threshold_db)
    }
}
