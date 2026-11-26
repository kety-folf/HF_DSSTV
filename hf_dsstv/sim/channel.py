"""HF channel simulator: AWGN, Watterson fading, frequency/clock offset."""
from __future__ import annotations

import numpy as np
from scipy.interpolate import CubicSpline
from scipy.signal import hilbert

# profile -> (delay between the two paths in seconds, Doppler spread 2-sigma in Hz)
PROFILES = {
    "good": (0.5e-3, 0.1),
    "moderate": (1e-3, 0.5),
    "poor": (2e-3, 1.0),
}

TAP_RATE = 100  # Hz, rate at which fading taps are generated


def add_awgn(x: np.ndarray, snr_db: float, rng) -> np.ndarray:
    """Add white Gaussian noise (flat over 0..fs/2 = 4000 Hz).

    SNR is signal power over noise power in a 2500 Hz bandwidth, so the total
    noise power is P_signal / 10**(snr/10) * (4000/2500). The signal power is
    measured over the whole input, including any silence.
    """
    x = np.asarray(x, dtype=np.float64)
    p_sig = np.mean(x ** 2)
    p_noise = p_sig / 10 ** (snr_db / 10) * (4000 / 2500)
    return x + rng.standard_normal(len(x)) * np.sqrt(p_noise)


def _fading_tap(n: int, spread_hz: float, fs: int, rng) -> np.ndarray:
    """Complex Gaussian tap (unit power) with Gaussian Doppler spectrum.

    The Doppler power spectrum is exp(-f^2 / (2 s^2)) with 2*s = spread_hz.
    """
    m = int(np.ceil(n * TAP_RATE / fs)) + 8
    w = rng.standard_normal(m) + 1j * rng.standard_normal(m)
    f = np.fft.fftfreq(m, 1 / TAP_RATE)
    sigma = spread_hz / 2
    h = np.fft.ifft(np.fft.fft(w) * np.exp(-(f ** 2) / (4 * sigma ** 2)))
    h /= np.sqrt(np.mean(np.abs(h) ** 2))
    tt = np.arange(m) / TAP_RATE
    t = np.arange(n) / fs
    return CubicSpline(tt, h)(t)


def watterson(x: np.ndarray, profile: str, rng, fs: int = 8000) -> np.ndarray:
    """Two-path Rayleigh fading (Watterson) on the analytic signal.

    Output power is normalised to the input power over the whole signal.
    """
    if profile not in PROFILES:
        raise ValueError(f"unknown Watterson profile {profile!r}")
    delay_s, spread = PROFILES[profile]
    x = np.asarray(x, dtype=np.float64)
    n = len(x)
    a = hilbert(x)
    d = int(round(delay_s * fs))
    a2 = np.concatenate([np.zeros(d, dtype=a.dtype), a[: n - d]]) if d else a
    y = (_fading_tap(n, spread, fs, rng) * a + _fading_tap(n, spread, fs, rng) * a2) / np.sqrt(2)
    y = y.real
    p_in, p_out = np.mean(x ** 2), np.mean(y ** 2)
    if p_out > 0:
        y *= np.sqrt(p_in / p_out)
    return y


def apply_offset(x: np.ndarray, freq_hz: float, ppm: float, fs: int = 8000) -> np.ndarray:
    """Shift frequency by freq_hz (analytic signal) and resample by 1 + ppm*1e-6.

    Output sample k is the input evaluated at time k / r with r = 1 + ppm*1e-6,
    so frequencies scale by 1/r and the length becomes about n*r.
    """
    x = np.asarray(x, dtype=np.float64)
    if freq_hz:
        t = np.arange(len(x)) / fs
        x = (hilbert(x) * np.exp(2j * np.pi * freq_hz * t)).real
    if ppm:
        r = 1 + ppm * 1e-6
        m = int(round(len(x) * r))
        x = CubicSpline(np.arange(len(x)), x)(np.minimum(np.arange(m) / r, len(x) - 1))
    return x


def simulate(x, snr_db: float, channel: str = "awgn", freq_hz: float = 0.0,
             ppm: float = 0.0, seed: int = 0) -> np.ndarray:
    """offset/drift -> fading (unless "awgn") -> AWGN. Returns float32, len(x)."""
    if channel != "awgn" and channel not in PROFILES:
        raise ValueError(f"unknown channel {channel!r}")
    rng = np.random.default_rng(seed)
    x = np.asarray(x, dtype=np.float64)
    n = len(x)
    y = apply_offset(x, freq_hz, ppm)
    if channel != "awgn":
        y = watterson(y, channel, rng)
    y = add_awgn(y, snr_db, rng)
    if len(y) >= n:
        y = y[:n]
    else:
        y = np.concatenate([y, np.zeros(n - len(y))])
    return y.astype(np.float32)
