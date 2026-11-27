"""Channel busy detector.

Two tests; the channel is busy if EITHER fires (a false "clear" is the worse
error, so the detector leans towards "busy"):

* Relative: in-band power over ``center_hz Ã‚Â± 250 Hz`` against the median
  per-Hz power over 300-2700 Hz excluding ``center_hz Ã‚Â± 350 Hz`` (R31),
  scaled to the in-band bandwidth. Fires above ``threshold_db``. This is
  ``level_db()``.
* Absolute: whole-band (300-2700 Hz) power over the last ``window_s`` against
  a long-term idle floor: the ``floor_percentile`` of 0.25 s block powers over
  the last ``floor_history_s``. Fires above ``abs_threshold_db``. This is
  ``abs_level_db()``. It catches wideband occupants such as SSB voice, which
  lift the relative floor as much as the in-band power. Feed only audio heard
  while not transmitting.
"""
from __future__ import annotations

from collections import deque

import numpy as np

from hf_dsstv.modem.params import FS

NFFT = 512
INBAND_HALF_HZ = 250.0
FLOOR_LO_HZ, FLOOR_HI_HZ = 300.0, 2700.0
FLOOR_EXCLUDE_HALF_HZ = 350.0
BLOCK = FS // 4  # 0.25 s blocks for the whole-band power history


class BusyDetector:
    def __init__(self, center_hz: float = 1500.0, window_s: float = 2.0,
                 threshold_db: float = 3.0, abs_threshold_db: float = 4.0,
                 floor_history_s: float = 60.0, floor_percentile: float = 10.0):
        self.center_hz = float(center_hz)
        self.window_s = float(window_s)
        self.threshold_db = float(threshold_db)
        self.abs_threshold_db = float(abs_threshold_db)
        self.floor_percentile = float(floor_percentile)
        self._n = int(round(self.window_s * FS))
        self._buf = np.zeros(self._n, dtype=np.float32)  # ring buffer
        self._w = 0  # next write index
        self._filled = 0
        f = np.fft.rfftfreq(NFFT, 1 / FS)
        self._inband = np.abs(f - self.center_hz) <= INBAND_HALF_HZ
        self._floor = ((f >= FLOOR_LO_HZ) & (f <= FLOOR_HI_HZ)
                       & (np.abs(f - self.center_hz) > FLOOR_EXCLUDE_HALF_HZ))
        self._win = np.hanning(NFFT)
        fb = np.fft.rfftfreq(BLOCK, 1 / FS)
        self._wide = (fb >= FLOOR_LO_HZ) & (fb <= FLOOR_HI_HZ)
        self._pending = np.zeros(0, dtype=np.float64)
        self._blocks_per_window = max(1, int(round(self.window_s * FS / BLOCK)))
        self._hist: deque[float] = deque(
            maxlen=max(self._blocks_per_window, int(round(floor_history_s * FS / BLOCK))))

    def feed(self, samples_8k: np.ndarray) -> None:
        x = np.asarray(samples_8k, dtype=np.float32).ravel()
        if not x.size:
            return
        tail = x[-self._n:]
        i = 0
        while i < tail.size:  # at most two slices
            k = min(tail.size - i, self._n - self._w)
            self._buf[self._w:self._w + k] = tail[i:i + k]
            self._w = (self._w + k) % self._n
            i += k
        self._filled = min(self._n, self._filled + x.size)
        p = np.concatenate([self._pending, x.astype(np.float64)])
        nb = p.size // BLOCK
        if nb:
            segs = p[:nb * BLOCK].reshape(nb, BLOCK)  # rectangular: every sample counts equally
            pw = np.sum(np.abs(np.fft.rfft(segs, axis=1))[:, self._wide] ** 2, axis=1)
            self._hist.extend(pw.tolist())
        self._pending = p[nb * BLOCK:]

    def _window(self) -> np.ndarray:
        ordered = np.concatenate([self._buf[self._w:], self._buf[:self._w]])
        return ordered[self._n - self._filled:].astype(np.float64)

    def ready(self) -> bool:
        """True once ``window_s`` of audio has been fed and the floor has that much history (R17)."""
        return self._filled >= self._n and len(self._hist) >= self._blocks_per_window

    def level_db(self) -> float:
        """Relative test: in-band power over the scaled sideband noise floor, in dB."""
        x = self._window()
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

    def abs_level_db(self) -> float:
        """Absolute test: recent whole-band power over the long-term idle floor, in dB."""
        if len(self._hist) < self._blocks_per_window:
            return float("-inf")
        h = np.fromiter(self._hist, dtype=np.float64)
        recent = float(np.mean(h[-self._blocks_per_window:]))
        floor = float(np.percentile(h, self.floor_percentile))
        if floor <= 0.0:
            return float("inf") if recent > 0.0 else float("-inf")
        return 10.0 * np.log10(max(recent, 1e-300) / floor)

    def is_busy(self) -> bool:
        return self.ready() and (self.level_db() > self.threshold_db
                                 or self.abs_level_db() > self.abs_threshold_db)
