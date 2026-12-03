//! OFDM frame transmitter (port of `hf_dsstv/modem/ofdm_tx.py`, default dense-pilot layout).
//!
//! Each of the 68 symbols is NSYM = 424 samples (104 guard + 320 useful) plus a
//! RAMP = 72 sample WOLA tail; see the Python module docstring for the windowing.
use crate::link::frame_header::{self, FrameClass};
use crate::modem::mapping::map_bits;
use crate::modem::params::{
    carrier_bins, symbol_layout, Profile, SymKind, CARRIER_GAINS, DATA_CELLS, FRAME_SAMPLES, FS, HEADER_CELLS,
    LDPC_N, NCARRIERS, NCP, NFFT, NSYM, PILOT_SEQ, RAMP, REF_SEQ, SC_SEQ,
};
use num_complex::Complex64;
use rustfft::FftPlanner;
use std::f64::consts::PI;

/// Frame RMS 0.16 = -16 dBFS (headroom policy, see the Python module).
pub const OUT_RMS: f64 = 0.16;

/// Window over NSYM + RAMP samples: sin^2 rise, flat, mirrored fall.
pub fn window() -> Vec<f64> {
    let rise: Vec<f64> = (0..RAMP).map(|i| (PI * (i as f64 + 0.5) / (2.0 * RAMP as f64)).sin().powi(2)).collect();
    let mut w = vec![1.0; NSYM + RAMP];
    w[..RAMP].copy_from_slice(&rise);
    for i in 0..RAMP {
        w[NSYM + i] = rise[RAMP - 1 - i];
    }
    w
}

/// Absolute FFT bins of the 16 carriers; Err when they leave (0, fs/2).
pub fn bins(center_hz: f64) -> Result<Vec<usize>, String> {
    if !center_hz.is_finite() {
        return Err(format!("center_hz {center_hz} is not finite"));
    }
    // reject before carrier_bins: its f64 -> i64 cast saturates and the bin arithmetic would overflow
    if !(center_hz > 0.0 && center_hz < FS as f64 / 2.0) {
        return Err(format!("center_hz {center_hz} puts carriers outside (0, fs/2)"));
    }
    let b = carrier_bins(center_hz);
    if b.len() != NCARRIERS {
        return Err(format!("center_hz {center_hz} gives {} carrier bins", b.len()));
    }
    // a negative bin wraps to a huge usize in carrier_bins, so it fails the upper test too
    if b.iter().any(|&x| x < 1 || x >= NFFT / 2) {
        return Err(format!("center_hz {center_hz} puts carriers outside (0, fs/2)"));
    }
    Ok(b)
}

/// Logical per-symbol carrier values (68 x 16), before CARRIER_GAINS and the IFFT.
pub fn symbol_cells(
    profile: &Profile,
    class: FrameClass,
    coded_bits: &[u8],
    center_hz: f64,
) -> Result<Vec<[Complex64; NCARRIERS]>, String> {
    let want = profile.codewords_per_frame * LDPC_N;
    if coded_bits.len() != want {
        return Err(format!("expected {want} coded bits, got {}", coded_bits.len()));
    }
    let data = map_bits(coded_bits, profile.bits_per_cell);
    if data.len() != DATA_CELLS {
        return Err(format!("profile maps to {} cells, expected {DATA_CELLS}", data.len()));
    }
    let header = frame_header::encode(profile.id, class);
    debug_assert_eq!(header.len(), HEADER_CELLS);
    let b = bins(center_hz)?;
    let even: Vec<bool> = b.iter().map(|x| x % 2 == 0).collect();

    let layout = symbol_layout();
    let mut cells = Vec::with_capacity(layout.len());
    let (mut n_data, mut n_hdr) = (0usize, 0usize);
    for kind in layout {
        let mut row = [Complex64::new(0.0, 0.0); NCARRIERS];
        match kind {
            SymKind::PreambleSc => {
                let mut k = 0;
                for (c, &e) in even.iter().enumerate() {
                    if e {
                        row[c] = Complex64::new(SC_SEQ[k], 0.0);
                        k += 1;
                    }
                }
            }
            SymKind::PreambleRef => {
                for c in 0..NCARRIERS {
                    row[c] = Complex64::new(REF_SEQ[c], 0.0);
                }
            }
            SymKind::Header => {
                for c in 0..NCARRIERS {
                    row[c] = Complex64::new(header[n_hdr * NCARRIERS + c], 0.0);
                }
                n_hdr += 1;
            }
            SymKind::Pilot => {
                for c in 0..NCARRIERS {
                    row[c] = Complex64::new(PILOT_SEQ[c], 0.0);
                }
            }
            SymKind::Data => {
                row.copy_from_slice(&data[n_data * NCARRIERS..(n_data + 1) * NCARRIERS]);
                n_data += 1;
            }
        }
        cells.push(row);
    }
    Ok(cells)
}

/// symbol_cells * CARRIER_GAINS: the FFT-bin values actually sent.
pub fn transmitted_cells(
    profile: &Profile,
    class: FrameClass,
    coded_bits: &[u8],
    center_hz: f64,
) -> Result<Vec<[Complex64; NCARRIERS]>, String> {
    let mut cells = symbol_cells(profile, class, coded_bits, center_hz)?;
    for row in cells.iter_mut() {
        for (c, g) in row.iter_mut().zip(CARRIER_GAINS.iter()) {
            *c *= *g;
        }
    }
    Ok(cells)
}

/// Waveform of one frame (FRAME_SAMPLES samples at 8 kHz), RMS OUT_RMS. Rounded
/// to f32 precision (the reference returns float32) and widened.
pub fn modulate_frame(
    profile: &Profile,
    class: FrameClass,
    coded_bits: &[u8],
    center_hz: f64,
) -> Result<Vec<f64>, String> {
    let cells = transmitted_cells(profile, class, coded_bits, center_hz)?;
    let b = bins(center_hz)?;
    let ifft = FftPlanner::<f64>::new().plan_fft_inverse(NFFT);
    let win = window();
    let mut out = vec![0.0f64; FRAME_SAMPLES];
    let mut spec = vec![Complex64::new(0.0, 0.0); NFFT];
    for (k, row) in cells.iter().enumerate() {
        spec.iter_mut().for_each(|s| *s = Complex64::new(0.0, 0.0));
        for (c, &bin) in b.iter().enumerate() {
            spec[bin] = row[c];
            spec[NFFT - bin] = row[c].conj();
        }
        ifft.process(&mut spec);
        // rustfft does not scale; np.fft.ifft divides by N
        let useful: Vec<f64> = spec.iter().map(|z| z.re / NFFT as f64).collect();
        for n in 0..NSYM + RAMP {
            let idx = (n + NFFT - NCP % NFFT) % NFFT; // (n - NCP) mod NFFT
            out[k * NSYM + n] += useful[idx] * win[n];
        }
    }
    let ms = out.iter().map(|x| x * x).sum::<f64>() / out.len() as f64;
    let g = OUT_RMS / ms.sqrt();
    Ok(out.iter().map(|x| (x * g) as f32 as f64).collect())
}