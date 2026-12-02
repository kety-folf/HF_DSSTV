//! BPSK / Gray-QPSK / 8-PSK / Gray-16QAM / cross-32QAM mapping and exact LLR demapping.
//! LLR convention: positive LLR means bit 0.
use num_complex::Complex64;
use std::f64::consts::{PI, SQRT_2};
use std::sync::OnceLock;

struct Table {
    points: Vec<Complex64>, // indexed by label (MSB first)
    bpc: usize,
}

impl Table {
    fn label_bit(&self, label: usize, k: usize) -> usize {
        (label >> (self.bpc - 1 - k)) & 1
    }
}

fn build_psk8() -> Table {
    const GRAY: [usize; 8] = [0, 1, 3, 2, 6, 7, 5, 4];
    let mut points = vec![Complex64::new(0.0, 0.0); 8];
    for (k, &g) in GRAY.iter().enumerate() {
        points[g] = Complex64::from_polar(1.0, 2.0 * PI * k as f64 / 8.0);
    }
    Table { points, bpc: 3 }
}

fn build_qam16() -> Table {
    let level = |b0: usize, b1: usize| match (b0, b1) {
        (0, 0) => -3.0,
        (0, 1) => -1.0,
        (1, 1) => 1.0,
        _ => 3.0,
    };
    let s = 10f64.sqrt();
    let points = (0..16)
        .map(|i| Complex64::new(level(i >> 3 & 1, i >> 2 & 1) / s, level(i >> 1 & 1, i & 1) / s))
        .collect();
    Table { points, bpc: 4 }
}

fn build_qam32() -> Table {
    const LABEL: [((i32, i32), usize); 8] =
        [((1, 1), 0), ((1, 3), 1), ((1, 5), 2), ((3, 1), 4), ((3, 3), 5), ((3, 5), 3), ((5, 1), 6), ((5, 3), 7)];
    let mut points = vec![Complex64::new(0.0, 0.0); 32];
    for b0 in 0..2usize {
        for b1 in 0..2usize {
            for &((ai, aq), low) in LABEL.iter() {
                points[(b0 << 4) | (b1 << 3) | low] =
                    Complex64::new(((1 - 2 * b0 as i32) * ai) as f64, ((1 - 2 * b1 as i32) * aq) as f64);
            }
        }
    }
    let mean_pow = points.iter().map(|p| p.norm_sqr()).sum::<f64>() / 32.0;
    let sc = mean_pow.sqrt();
    for p in points.iter_mut() {
        *p /= sc;
    }
    Table { points, bpc: 5 }
}

fn table(bpc: usize) -> &'static Table {
    static T: OnceLock<[Table; 3]> = OnceLock::new();
    let t = T.get_or_init(|| [build_psk8(), build_qam16(), build_qam32()]);
    &t[bpc - 3]
}

fn check_bpc(bpc: usize) {
    assert!((1..=5).contains(&bpc), "bits_per_cell must be 1..=5, got {bpc}");
}

pub fn map_bits(bits: &[u8], bpc: usize) -> Vec<Complex64> {
    check_bpc(bpc);
    assert!(bits.len() % bpc == 0, "len(bits) must be a multiple of bits_per_cell");
    let s = |b: u8| 1.0 - 2.0 * b as f64;
    match bpc {
        1 => bits.iter().map(|&b| Complex64::new(s(b), 0.0)).collect(),
        2 => bits.chunks_exact(2).map(|c| Complex64::new(s(c[0]) / SQRT_2, s(c[1]) / SQRT_2)).collect(),
        _ => {
            let t = table(bpc);
            bits.chunks_exact(bpc).map(|c| t.points[c.iter().fold(0usize, |a, &b| (a << 1) | b as usize)]).collect()
        }
    }
}

fn logsumexp(it: impl Iterator<Item = f64> + Clone) -> f64 {
    let m = it.clone().fold(f64::NEG_INFINITY, f64::max);
    if !m.is_finite() {
        return m;
    }
    m + it.map(|x| (x - m).exp()).sum::<f64>().ln()
}

/// Exact LLRs for cells equalised to unit gain. `noise_var` has length 1 (scalar)
/// or one entry per cell. Cell j yields bits `bpc*j .. bpc*j+bpc`.
pub fn demap_llr(cells: &[Complex64], noise_var: &[f64], bpc: usize) -> Vec<f64> {
    check_bpc(bpc);
    assert!(noise_var.len() == 1 || noise_var.len() == cells.len(), "noise_var must be scalar or per-cell");
    let var = |j: usize| if noise_var.len() == 1 { noise_var[0] } else { noise_var[j] };
    let mut llr = Vec::with_capacity(cells.len() * bpc);
    match bpc {
        1 => llr.extend(cells.iter().enumerate().map(|(j, c)| 4.0 * c.re / var(j))),
        2 => {
            for (j, c) in cells.iter().enumerate() {
                let k = 2.0 * SQRT_2 / var(j);
                llr.push(k * c.re);
                llr.push(k * c.im);
            }
        }
        _ => {
            let t = table(bpc);
            for (j, c) in cells.iter().enumerate() {
                let v = var(j);
                let metric: Vec<f64> = t.points.iter().map(|p| -(c - p).norm_sqr() / v).collect();
                for k in 0..bpc {
                    let z = logsumexp((0..metric.len()).filter(|&l| t.label_bit(l, k) == 0).map(|l| metric[l]));
                    let o = logsumexp((0..metric.len()).filter(|&l| t.label_bit(l, k) == 1).map(|l| metric[l]));
                    llr.push(z - o);
                }
            }
        }
    }
    llr
}
