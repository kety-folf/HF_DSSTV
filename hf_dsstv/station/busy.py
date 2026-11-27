"""Channel busy detector: in-band power vs. a nearby noise floor.

In-band power is measured over ``center_hz ± 250 Hz``. The noise floor is
the median per-Hz power over 300-2700 Hz excluding ``center_hz ± 350 Hz``
(R31), scaled to the in-band bandwidth. Busy when in-band exceeds the floor
by ``threshold_db`` over the last ``window_s`` of audio.
"""
from __future__ import annotations

import numpy as np

from hf_dsstv.modem.params import FS

NFFT = 512
INBAND_HALF_HZ = 250.0
FLOOR_LO_HZ, FLOOR_HI_HZ = 300.0, 2700.0
FLOOR_EXCLUDE_HALF_HZ = 350.0


class BusyDetector:
    def __init__(self, center_hz: float = 1500.0, window_s: float = 2.0,
                 threshold_db: float = 6.0):
        self.center_hz = float(center_hz)
        self.window_s = float(window_s)
        self.threshold_db = float(threshold_db)
        self._n = int(round(self.window_s * FS))
        self._buf = np.zeros(self._n, dtype=np.float32)
        self._filled = 0
        f = np.fft.rfftfreq(NFFT, 1 / FS)
        self._inband = np.abs(f - self.center_hz) <= INBAND_HALF_HZ
        self._floor = ((f >= FLOOR_LO_HZ) & (f <= FLOOR_HI_HZ)
                       & (np.abs(f - self.center_hz) > FLOOR_EXCLUDE_HALF_HZ))
        self._win = np.hanning(NFFT)

    def feed(self, samples_8k: np.ndarray) -> None:
        x = np.asarray(samples_8k, dtype=np.float32).ravel()
        if x.size >= self._n:
            self._buf[:] = x[-self._n:]
        elif x.size:
            self._buf = np.roll(self._buf, -x.size)
            self._buf[-x.size:] = x
        self._filled = min(self._n, self._filled + x.size)

    def ready(self) -> bool:
        """True once at least ``window_s`` of audio has been fed (R17)."""
        return self._filled >= self._n

    def level_db(self) -> float:
        """In-band power over the scaled noise floor, in dB (window so far)."""
        x = self._buf[self._n - self._filled:].astype(np.float64)
        if x.size < NFFT:
            return float("-inf")
        hop = NFFT // 2
        segs = np.lib.stride_tricks.sliding_window_view(x, NFFT)[::hop]
        psd = np.mean(np.abs(np.fft.rfft(segs * self._win, axis=1)) ** 2, axis=0)
        inband = float(np.sum(psd[self._inband]))
        floor = float(np.median(psd[self._floor])) * int(np.count_nonzero(self._inband))
        if floor <= 0.0:
            return float("inf") if inband > 0.0 else float("-inf")
        return 10.0 * np.log10(max(inband, 1e-300) / floor)

    def is_busy(self) -> bool:
        return self.ready() and self.level_db() > self.threshold_db
