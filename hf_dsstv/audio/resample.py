"""Sample-rate conversion between sound-card rates and the 8 kHz modem rate."""
from __future__ import annotations

from fractions import Fraction

import numpy as np
from scipy.signal import resample_poly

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
