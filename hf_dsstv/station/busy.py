"""Channel busy detector.

Two tests; the channel is busy if EITHER fires (a false "clear" is the worse
error, so the detector leans towards "busy"):

* Relative: in-band power over ``center_hz Â± 250 Hz`` against the median
  per-Hz power over 300-2700 Hz excluding ``center_hz Â± 350 Hz`` (R31),
  scaled to the in-band bandwidth. Fires above ``threshold_db``. This is
  ``level_db()``.
* Absolute: mean whole-band (300-2700 Hz) power over the last ``window_s``
  against a tracked idle floor. Fires above ``abs_threshold_db``. This is
  ``abs_level_db()``. It catches wideband occupants such as SSB voice, which
  lift the relative floor as much as the in-band power.

Idle floor (whole-band power per 0.25 s block):

* Unseeded, it starts as the 10th percentile of the first ``window_s`` of
  blocks. ``seed_floor(db)`` sets it instead; ``floor_db()`` reads it, so a
  station can persist its last idle floor and restore it at startup.
* After that, only blocks judged idle update it: block power not above
  floor + ``abs_threshold_db`` and the block's relative test not firing.
  An idle block below the floor lowers it at once; one above raises it by
  at most ``floor_rise_db_per_s`` (default 1 dB per 30 s). A continuous
  occupant therefore never becomes the floor, and a genuine noise rise of
  less than ``abs_threshold_db`` is re-tracked (3 dB takes about 70-90 s).
  A sudden noise rise larger than ``abs_threshold_db`` looks exactly like
  an occupant and keeps reading busy until the floor is re-seeded.
* ``ready()`` needs ``min_history_s`` (default 10 s) of audio.

Known limit: without a seed, a cold start during an ongoing wideband signal
(e.g. an SSB QSO) learns that signal as the floor, and only the relative
test (narrowband in-band signals) still works. Seed the floor to avoid this.

Feed only audio heard while not transmitting (R15).
"""
from __future__ import annotations

from collections import deque

import numpy as np

from hf_dsstv.modem.params import FS

NFFT = 512
INBAND_HALF_HZ = 250.0
FLOOR_LO_HZ, FLOOR_HI_HZ = 300.0, 2700.0
FLOOR_EXCLUDE_HALF_HZ = 350.0
BLOCK = FS // 4  # 0.25 s blocks for whole-band power
BLOCK_S = BLOCK / FS
INIT_PERCENTILE = 10.0
# Minimum floor: whole-band block power of ~-120 dBFS noise. Blocks at or
# below it (digital silence) are never learned, so the floor stays positive.
FLOOR_MIN = 1e-6


class BusyDetector:
    def __init__(self, center_hz: float = 1500.0, window_s: float = 2.0,
                 threshold_db: float = 3.0, abs_threshold_db: float = 4.0,
                 min_history_s: float = 10.0, floor_rise_db_per_s: float = 1.0 / 30.0):
        self.center_hz = float(center_hz)
        self.window_s = float(window_s)
        self.threshold_db = float(threshold_db)
        self.abs_threshold_db = float(abs_threshold_db)
        self._n = int(round(self.window_s * FS))
        self._buf = np.zeros(self._n, dtype=np.float32)  # ring buffer
        self._w = 0  # next write index
        self._filled = 0
        f = np.fft.rfftfreq(NFFT, 1 / FS)
        self._inband = np.abs(f - self.center_hz) <= INBAND_HALF_HZ
        self._sides = ((f >= FLOOR_LO_HZ) & (f <= FLOOR_HI_HZ)
                       & (np.abs(f - self.center_hz) > FLOOR_EXCLUDE_HALF_HZ))
        self._win = np.hanning(NFFT)
        fb = np.fft.rfftfreq(BLOCK, 1 / FS)
        self._wide = (fb >= FLOOR_LO_HZ) & (fb <= FLOOR_HI_HZ)
        self._pending = np.zeros(0, dtype=np.float64)
        self._bpw = max(1, int(round(self.window_s / BLOCK_S)))
        self._recent: deque[float] = deque(maxlen=self._bpw)
        self._init: list[float] = []
        self._floor: float | None = None
        self._blocks = 0
        self._busy_blocks = 0
        self._min_blocks = max(self._bpw, int(round(min_history_s / BLOCK_S)))
        self._rise = 10 ** (floor_rise_db_per_s * BLOCK_S / 10)
        self._gate = 10 ** (self.abs_threshold_db / 10)

    def seed_floor(self, db: float) -> None:
        """Set the idle floor (in the units of ``floor_db()``), e.g. restored from a previous run."""
        db = float(db)
        if not np.isfinite(db):
            raise ValueError(f"floor db must be finite, got {db}")
        self._floor = max(10 ** (db / 10), FLOOR_MIN)

    def reseed(self) -> None:
        """Discard the floor and relearn it from the next ``min_history_s`` of audio.

        For the operator to confirm when ``busy_for_s()`` gets long (the band
        noise may have risen); never done automatically, since it would learn
        an ongoing QSO as the floor.
        """
        self._floor = None
        self._init = []
        self._recent.clear()
        self._blocks = 0
        self._busy_blocks = 0

    def busy_for_s(self) -> float:
        """Seconds of audio the channel has been continuously occupied (0 when clear)."""
        return self._busy_blocks * BLOCK_S

    def floor_db(self) -> float:
        """Current idle floor in dB (arbitrary but stable units); -inf before one exists."""
        return float("-inf") if self._floor is None else 10.0 * np.log10(self._floor)

    def feed(self, samples_8k: np.ndarray) -> None:
        x = np.nan_to_num(np.asarray(samples_8k, dtype=np.float32).ravel(),
                          nan=0.0, posinf=0.0, neginf=0.0)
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
            for seg, power in zip(segs, pw):
                self._block(seg, float(power))
        self._pending = p[nb * BLOCK:]

    def _block(self, seg: np.ndarray, power: float) -> None:
        self._blocks += 1
        self._recent.append(power)
        rel = self._rel_db(seg)
        if self._floor is not None:
            occupied = (rel > self.threshold_db
                        or float(np.mean(self._recent)) > self._floor * self._gate)
            self._busy_blocks = self._busy_blocks + 1 if occupied else 0
        if not np.isfinite(power) or power <= FLOOR_MIN:
            return  # digital silence: never learned
        if self._floor is None:
            self._init.append(power)
            if len(self._init) >= self._bpw:
                self._floor = float(np.percentile(self._init, INIT_PERCENTILE))
                self._init = []
            return
        if power > self._floor * self._gate or rel > self.threshold_db:
            return  # occupied block: never learned
        if power < self._floor:
            self._floor = max(power, FLOOR_MIN)
        else:
            self._floor *= min(power / self._floor, self._rise)

    def _rel_db(self, x: np.ndarray) -> float:
        if x.size < NFFT:
            return float("-inf")
        segs = np.lib.stride_tricks.sliding_window_view(x, NFFT)[::NFFT // 2]
        psd = np.mean(np.abs(np.fft.rfft(segs * self._win, axis=1)) ** 2, axis=0)
        inband = float(np.sum(psd[self._inband]))
        floor = float(np.median(psd[self._sides])) * int(np.count_nonzero(self._inband))
        if floor <= 0.0:
            return float("inf") if inband > 0.0 else float("-inf")
        return 10.0 * np.log10(max(inband, 1e-300) / floor)

    def ready(self) -> bool:
        """True once ``min_history_s`` (>= ``window_s``) of audio has been fed (R17)."""
        return self._filled >= self._n and self._blocks >= self._min_blocks

    def level_db(self) -> float:
        """Relative test: in-band power over the scaled sideband noise floor, in dB."""
        ordered = np.concatenate([self._buf[self._w:], self._buf[:self._w]])
        return self._rel_db(ordered[self._n - self._filled:].astype(np.float64))

    def abs_level_db(self) -> float:
        """Absolute test: recent whole-band power over the idle floor, in dB."""
        if self._floor is None or len(self._recent) < self._bpw:
            return float("-inf")
        recent = float(np.mean(self._recent))
        if self._floor <= 0.0:
            return float("inf") if recent > 0.0 else float("-inf")
        return 10.0 * np.log10(max(recent, 1e-300) / self._floor)

    def is_busy(self) -> bool:
        return self.ready() and (self.level_db() > self.threshold_db
                                 or self.abs_level_db() > self.abs_threshold_db)
