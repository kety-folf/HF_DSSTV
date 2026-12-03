//! Frame header code: 5 information bits in 32 cells (port of `link/frame_header.py`).
//! v = profile_id * 4 + frame_class; codeword = Sylvester Hadamard row v of order 32,
//! multiplied chip-wise by `HEADER_SCRAMBLE`. ML decode over all 32 rows.
use crate::modem::params::HEADER_CELLS;

pub const THRESHOLD: f64 = 0.56;
pub const HEADER_ROWS: usize = 32;
pub const HEADER_PROFILE_IDS: u8 = 6; // ids 0..6

pub const HEADER_SCRAMBLE: [f64; 32] = [
    -1., -1., 1., -1., 1., 1., 1., -1., 1., 1., -1., 1., 1., 1., 1., -1., 1., 1., -1., 1., -1., -1., -1., 1., 1.,
    -1., -1., -1., -1., 1., -1., -1.,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameClass {
    Data = 0,
    Control = 1,
    Header = 2,
}

impl FrameClass {
    pub fn from_u8(v: u8) -> Option<FrameClass> {
        match v {
            0 => Some(FrameClass::Data),
            1 => Some(FrameClass::Control),
            2 => Some(FrameClass::Header),
            _ => None,
        }
    }
}

/// Sylvester Hadamard entry (scipy.linalg.hadamard order).
fn had(row: usize, col: usize) -> f64 {
    if (row & col).count_ones() % 2 == 0 {
        1.0
    } else {
        -1.0
    }
}

/// 32-cell +/-1.0 scrambled header. Panics if `profile_id` > 5.
pub fn encode(profile_id: u8, class: FrameClass) -> Vec<f64> {
    assert!(profile_id < HEADER_PROFILE_IDS, "profile_id must be 0-5, got {profile_id}");
    let v = profile_id as usize * 4 + class as usize;
    (0..HEADER_CELLS).map(|i| had(v, i) * HEADER_SCRAMBLE[i]).collect()
}

/// Decode 32 unit-amplitude soft values; `None` below threshold, non-finite input,
/// reserved class or profile id beyond 5. Panics if `soft.len() != 32`.
pub fn decode(soft: &[f64]) -> Option<(u8, FrameClass, f64)> {
    assert_eq!(soft.len(), HEADER_CELLS, "expected {HEADER_CELLS} soft values");
    if soft.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let d: Vec<f64> = soft.iter().zip(HEADER_SCRAMBLE.iter()).map(|(s, m)| s * m).collect();
    let mut best = 0usize;
    let mut best_corr = f64::NEG_INFINITY;
    for k in 0..HEADER_ROWS {
        let corr: f64 = (0..HEADER_CELLS).map(|i| d[i] * had(k, i)).sum();
        if corr > best_corr {
            best_corr = corr;
            best = k;
        }
    }
    let confidence = best_corr / HEADER_CELLS as f64;
    if confidence < THRESHOLD {
        return None;
    }
    let (pid, fc) = (best / 4, best % 4);
    if pid >= HEADER_PROFILE_IDS as usize {
        return None;
    }
    FrameClass::from_u8(fc as u8).map(|c| (pid as u8, c, confidence))
}
