"""Sample-rate conversion between sound-card rates and the 8 kHz modem rate."""
from __future__ import annotations

from fractions import Fraction

import numpy as np
from scipy.signal import firwin, lfilter, resample_poly

from hf_dsstv.modem.params import FS


def _resample(x: np.ndarray, src: int, dst: int) -> np.ndarray:
    if src == dst:
        return x
    r = Fraction(dst, src)
    return resample_poly(x, r.numerator, r.denominator)


def to_modem_rate(x: np.ndarray, rate: int) -> np.ndarray:
    """Any-rate audio, shape (n,) or (n, channels) -> mono float32 at 8 kHz."""
    x = np.asarray(x, dtype=np.float64)
    if x.ndim == 2:
        x = x.mean(axis=1)
    return _resample(x, rate, FS).astype(np.float32)


def from_modem_rate(x: np.ndarray, rate: int = 48000) -> np.ndarray:
    """Mono 8 kHz modem audio -> mono float32 at `rate`."""
    return _resample(np.asarray(x, dtype=np.float64), FS, rate).astype(np.float32)


class StreamingDecimator:
    """Block-by-block decimation of live input to the 8 kHz modem rate (R16).

    A linear-phase FIR low-pass whose filter state, and the decimation phase,
    carry over between ``process`` calls, so any split of the input into blocks
    gives the same output as one call on the whole signal. ``rate_in`` must be
    an integer multiple of 8000 (the live streams open at 48000). The output
    lags the input by ``delay_samples`` (at 8 kHz): the filter's group delay.
    """

    TAPS_PER_PHASE = 40  # 241 taps at 48 kHz: delay 120 samples = 20 at 8 kHz

    def __init__(self, rate_in: int = 48000):
        rate_in = int(rate_in)
        if rate_in <= 0 or rate_in % FS:
            raise ValueError(f"input rate must be a multiple of {FS} Hz, not {rate_in}")
        self.rate_in = rate_in
        self.factor = rate_in // FS
        if self.factor == 1:
            self._taps = np.ones(1)
        else:
            # odd length with (n-1)/2 a multiple of the factor: a whole-sample delay at 8 kHz
            n = self.factor * self.TAPS_PER_PHASE + 1
            self._taps = firwin(n, 3400.0, fs=rate_in, window=("kaiser", 8.0))
        self._zi = np.zeros(self._taps.size - 1)
        self._phase = 0  # input samples to skip before the next kept one
        self.delay_samples = (self._taps.size - 1) // 2 // self.factor

    def process(self, x: np.ndarray) -> np.ndarray:
        x = np.asarray(x, dtype=np.float64).ravel()
        if not x.size:
            return np.zeros(0, dtype=np.float32)
        if self.factor == 1:
            return x.astype(np.float32)
        y, self._zi = lfilter(self._taps, 1.0, x, zi=self._zi)
        out = y[self._phase::self.factor]
        self._phase = (self._phase - x.size) % self.factor
        return out.astype(np.float32)
