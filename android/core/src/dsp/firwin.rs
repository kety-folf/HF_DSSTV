//! scipy.signal.firwin (low-pass, Kaiser window, `pass_zero=True`, `scale=True`).
use std::f64::consts::PI;

/// Modified Bessel function of the first kind, order 0 (power series).
fn bessel_i0(x: f64) -> f64 {
    let q = x * x / 4.0;
    let (mut term, mut sum) = (1.0f64, 1.0f64);
    let mut k = 1.0f64;
    while term > sum * 1e-17 {
        term *= q / (k * k);
        sum += term;
        k += 1.0;
    }
    sum
}

/// scipy.signal.windows.kaiser(m, beta, sym=True).
pub fn kaiser(m: usize, beta: f64) -> Vec<f64> {
    if m == 1 {
        return vec![1.0];
    }
    let alpha = (m as f64 - 1.0) / 2.0;
    let d = bessel_i0(beta);
    (0..m)
        .map(|n| {
            let r = (n as f64 - alpha) / alpha;
            bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / d
        })
        .collect()
}

/// numpy.sinc.
fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        let y = PI * x;
        y.sin() / y
    }
}

/// `firwin(numtaps, cutoff_hz, window=("kaiser", beta), fs=fs)`: low-pass, unity gain at DC.
pub fn firwin_kaiser(numtaps: usize, cutoff_hz: f64, beta: f64, fs: f64) -> Vec<f64> {
    let c = cutoff_hz / (fs / 2.0);
    assert!(numtaps > 0 && c > 0.0 && c < 1.0, "invalid firwin arguments");
    let alpha = 0.5 * (numtaps as f64 - 1.0);
    let win = kaiser(numtaps, beta);
    let mut h: Vec<f64> = (0..numtaps).map(|i| c * sinc(c * (i as f64 - alpha)) * win[i]).collect();
    let s: f64 = h.iter().sum(); // cos(pi*m*0) == 1
    for v in &mut h {
        *v /= s;
    }
    h
}