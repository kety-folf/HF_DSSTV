"""HF channel simulator: AWGN, Watterson fading, frequency/clock offset."""
from __future__ import annotations

import numpy as np
from scipy.interpolate import CubicSpline
from scipy.signal import hilbert

# profile -> (delay between the two paths in seconds, Doppler spread 2-sigma in Hz)
PROFILES = {
    # ITU-R F.1487 (05/2000) Annex 3: two equal paths, frequency spread = 2 sigma.
    "good": (0.5e-3, 0.1),  # mid-latitude quiet (= former F.520 good)
    "moderate": (1e-3, 0.5),  # mid-latitude moderate (= former F.520 moderate)
    "poor": (2e-3, 1.0),  # mid-latitude disturbed
    "nvis": (7e-3, 1.0),  # mid-latitude disturbed near vertical incidence
    "lowlat_moderate": (2e-3, 1.5),  # low-latitude moderate (= former F.520 poor)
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


def add_phase_noise(x: np.ndarray, sigma_rad_per_s: float, rng, fs: int = 8000) -> np.ndarray:
    """Random-walk phase noise on the analytic signal.

    The phase is a Wiener process: after t seconds its standard deviation is
    sigma_rad_per_s * sqrt(t), i.e. each sample step has std sigma*sqrt(1/fs).
    sigma_rad_per_s is therefore in rad per sqrt(second).
    """
    x = np.asarray(x, dtype=np.float64)
    if not sigma_rad_per_s:
        return x
    step = rng.standard_normal(len(x)) * sigma_rad_per_s * np.sqrt(1.0 / fs)
    phi = np.cumsum(step)
    return (hilbert(x) * np.exp(1j * phi)).real


def simulate(x, snr_db: float, channel: str = "awgn", freq_hz: float = 0.0,
             ppm: float = 0.0, seed: int = 0, *, phase_noise: float = 0.0) -> np.ndarray:
    """offset/drift -> phase noise -> fading (unless "awgn") -> AWGN. float32, len(x).

    phase_noise: random-walk phase noise, rad per sqrt(second); 0 = off (the
    random stream is then untouched, so results are identical to before).
    """
    if channel != "awgn" and channel not in PROFILES:
        raise ValueError(f"unknown channel {channel!r}")
    rng = np.random.default_rng(seed)
    x = np.asarray(x, dtype=np.float64)
    n = len(x)
    y = apply_offset(x, freq_hz, ppm)
    if phase_noise:
        y = add_phase_noise(y, phase_noise, np.random.default_rng([seed, 7919]))
    if channel != "awgn":
        y = watterson(y, channel, rng)
    y = add_awgn(y, snr_db, rng)
    if len(y) >= n:
        y = y[:n]
    else:
        y = np.concatenate([y, np.zeros(n - len(y))])
    return y.astype(np.float32)
