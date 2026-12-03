//! IEEE 802.11ad LDPC codec, n = 672, rates 1/2 and 3/4.
//!
//! Port of `hf_dsstv/modem/ldpc.py`. Encoder: systematic, codeword =
//! [info | parity], parity = H_p^-1 H_s info over GF(2). Decoder: layered
//! normalised min-sum (alpha = 0.75), one layer per block row.
//!
//! LLR convention: positive LLR = bit 0; the hard decision is `llr < 0`
//! (so 0, -0.0 and NaN decide as bit 0, like numpy).

use std::sync::OnceLock;

use super::ldpc_tables::{BASE_R1_2, BASE_R3_4, Z};
use super::params::LDPC_N;

pub const ALPHA: f64 = 0.75;
const MAX_DC: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rate {
    R1_2,
    R3_4,
}

impl Rate {
    /// Parse the profile rate string ("1/2" or "3/4").
    pub fn from_str(s: &str) -> Option<Rate> {
        match s {
            "1/2" => Some(Rate::R1_2),
            "3/4" => Some(Rate::R3_4),
            _ => None,
        }
    }

    fn base(self) -> Vec<[i8; 16]> {
        match self {
            Rate::R1_2 => BASE_R1_2.to_vec(),
            Rate::R3_4 => BASE_R3_4.to_vec(),
        }
    }

    fn slot(self) -> usize {
        match self {
            Rate::R1_2 => 0,
            Rate::R3_4 => 1,
        }
    }
}

/// One block row: Z checks of `dc` variables each; `idx[r * dc + c]` is the
/// variable index of check r, edge c.
struct Layer {
    dc: usize,
    idx: Vec<usize>,
}

pub struct LdpcCode {
    k: usize,
    layers: Vec<Layer>,
    /// parity = P * info (mod 2): for every parity bit, the info indices set.
    parity_rows: Vec<Vec<usize>>,
}

fn build_layers(base: &[[i8; 16]]) -> Vec<Layer> {
    base.iter()
        .map(|row| {
            let cols: Vec<(usize, usize)> = row
                .iter()
                .enumerate()
                .filter(|(_, &s)| s >= 0)
                .map(|(j, &s)| (j, s as usize))
                .collect();
            let dc = cols.len();
            let mut idx = Vec::with_capacity(Z * dc);
            for r in 0..Z {
                for &(j, s) in &cols {
                    idx.push(j * Z + (r + s) % Z);
                }
            }
            Layer { dc, idx }
        })
        .collect()
}

/// Solve A X = B over GF(2); A square (m x m) and invertible.
fn gf2_solve(a: &[Vec<u8>], b: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let m = a.len();
    let mut aug: Vec<Vec<u8>> = a.iter().zip(b).map(|(x, y)| x.iter().chain(y).copied().collect()).collect();
    for col in 0..m {
        let p = (col..m).find(|&r| aug[r][col] != 0).expect("H_p is singular over GF(2)");
        aug.swap(col, p);
        let pivot = aug[col].clone();
        for (r, row) in aug.iter_mut().enumerate() {
            if r != col && row[col] != 0 {
                for (x, y) in row.iter_mut().zip(&pivot) {
                    *x ^= y;
                }
            }
        }
    }
    aug.into_iter().map(|row| row[m..].to_vec()).collect()
}

impl LdpcCode {
    /// Build a code (does the GF(2) solve). Prefer [`LdpcCode::get`].
    pub fn new(rate: Rate) -> LdpcCode {
        let base = rate.base();
        let layers = build_layers(&base);
        let m = base.len() * Z;
        let k = LDPC_N - m;
        let mut dense = vec![vec![0u8; LDPC_N]; m];
        for (i, l) in layers.iter().enumerate() {
            for r in 0..Z {
                for &c in &l.idx[r * l.dc..(r + 1) * l.dc] {
                    dense[i * Z + r][c] = 1;
                }
            }
        }
        let hp: Vec<Vec<u8>> = dense.iter().map(|row| row[k..].to_vec()).collect();
        let hs: Vec<Vec<u8>> = dense.iter().map(|row| row[..k].to_vec()).collect();
        let p = gf2_solve(&hp, &hs);
        let parity_rows =
            p.iter().map(|row| row.iter().enumerate().filter(|(_, &v)| v != 0).map(|(j, _)| j).collect()).collect();
        LdpcCode { k, layers, parity_rows }
    }

    /// Shared, lazily built instance (built once per rate).
    pub fn get(rate: Rate) -> &'static LdpcCode {
        static CODES: [OnceLock<LdpcCode>; 2] = [OnceLock::new(), OnceLock::new()];
        CODES[rate.slot()].get_or_init(|| LdpcCode::new(rate))
    }

    pub fn k(&self) -> usize {
        self.k
    }

    pub fn n(&self) -> usize {
        LDPC_N
    }

    pub fn encode(&self, info: &[u8]) -> Vec<u8> {
        assert_eq!(info.len(), self.k, "info must have length {}", self.k);
        let mut cw = Vec::with_capacity(LDPC_N);
        cw.extend_from_slice(info);
        for row in &self.parity_rows {
            let mut s = 0u8;
            for &j in row {
                s ^= info[j] & 1;
            }
            cw.push(s);
        }
        cw
    }

    fn syndrome_ok(&self, hard: &[bool]) -> bool {
        self.layers.iter().all(|l| {
            l.idx.chunks_exact(l.dc).all(|chk| chk.iter().fold(false, |a, &v| a ^ hard[v]) == false)
        })
    }

    /// Layered normalised min-sum. Returns (info bits, converged).
    pub fn decode(&self, llr: &[f64], max_iter: usize) -> (Vec<u8>, bool) {
        assert_eq!(llr.len(), LDPC_N, "llr must have length {LDPC_N}");
        let mut l: Vec<f64> = llr.to_vec();
        let mut hard: Vec<bool> = l.iter().map(|&v| v < 0.0).collect();
        let finish = |hard: &[bool], ok: bool| (hard[..self.k].iter().map(|&b| b as u8).collect(), ok);
        if self.syndrome_ok(&hard) {
            return finish(&hard, true);
        }
        let mut r: Vec<Vec<f64>> = self.layers.iter().map(|ly| vec![0.0; ly.idx.len()]).collect();
        let mut q = [0.0f64; MAX_DC];
        let mut ok = false;
        for _ in 0..max_iter {
            for (ly, rl) in self.layers.iter().zip(r.iter_mut()) {
                let dc = ly.dc;
                for (chk, rr) in ly.idx.chunks_exact(dc).zip(rl.chunks_exact_mut(dc)) {
                    // q = L - R; first-minimum and second-minimum magnitude.
                    let mut min1 = f64::INFINITY;
                    let mut min2 = f64::INFINITY;
                    let mut am = 0usize;
                    let mut parity = false;
                    for c in 0..dc {
                        let qc = l[chk[c]] - rr[c];
                        q[c] = qc;
                        parity ^= qc < 0.0;
                        let m = qc.abs();
                        if m < min1 {
                            min2 = min1;
                            min1 = m;
                            am = c;
                        } else if m < min2 {
                            min2 = m;
                        }
                    }
                    for c in 0..dc {
                        let mag = if c == am { min2 } else { min1 } * ALPHA;
                        let neg = parity ^ (q[c] < 0.0);
                        let rn = if neg { -mag } else { mag };
                        l[chk[c]] = q[c] + rn;
                        rr[c] = rn;
                    }
                }
            }
            for (h, &v) in hard.iter_mut().zip(&l) {
                *h = v < 0.0;
            }
            if self.syndrome_ok(&hard) {
                ok = true;
                break;
            }
        }
        finish(&hard, ok)
    }
}
