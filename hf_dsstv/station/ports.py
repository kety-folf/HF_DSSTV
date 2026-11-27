"""Ports the station engine is driven through, plus in-memory versions for tests
and the two-station loopback harness.

All audio is 8 kHz float32 (the modem rate). The engine is single-threaded and
poll()-driven: it never sleeps, it compares ``Clock.now()`` against deadlines.
"""
from __future__ import annotations

from typing import Protocol

import numpy as np

from hf_dsstv.modem.params import FS


class Clock(Protocol):
    def now(self) -> float: ...


class AudioPort(Protocol):
    def read(self) -> np.ndarray:
        """8 kHz float32 audio captured since the last read (may be empty)."""
        ...

    def play(self, samples_8k: np.ndarray) -> None:
        """Start playing ``samples_8k``; returns at once."""
        ...

    def is_playing(self) -> bool: ...

    def stop(self) -> None: ...


class ManualClock:
    """A clock that only moves when told to."""

    def __init__(self, t: float = 0.0):
        self._t = float(t)

    def now(self) -> float:
        return self._t

    def advance(self, dt: float) -> None:
        if dt < 0:
            raise ValueError("a clock cannot go backwards")
        self._t += float(dt)


class MemoryAudio:
    """In-memory AudioPort.

    Input: ``push(samples)`` appends to the capture buffer, ``read()`` drains it.
    Output: ``play`` records ``(clock.now(), samples)`` in ``played``;
    ``is_playing()`` is True until the clock passes start + len/FS. ``stop()``
    ends playback and truncates the last ``played`` entry to what actually
    played, so ``played`` is always the audio as it went on air.
    """

    def __init__(self, clock: Clock):
        self.clock = clock
        self._in: list[np.ndarray] = []
        self.played: list[tuple[float, np.ndarray]] = []
        self._end: float | None = None

    # -- input
    def push(self, samples) -> None:
        x = np.asarray(samples, dtype=np.float32).ravel()
        if x.size:
            self._in.append(x.copy())

    def read(self) -> np.ndarray:
        if not self._in:
            return np.zeros(0, dtype=np.float32)
        out = np.concatenate(self._in)
        self._in = []
        return out

    # -- output
    def play(self, samples_8k) -> None:
        x = np.asarray(samples_8k, dtype=np.float32).ravel().copy()
        start = self.clock.now()
        self.played.append((start, x))
        self._end = start + x.size / FS

    def is_playing(self) -> bool:
        return self._end is not None and self.clock.now() < self._end

    def stop(self) -> None:
        if self.is_playing() and self.played:
            start, x = self.played[-1]
            n = max(0, int(round((self.clock.now() - start) * FS)))
            self.played[-1] = (start, x[:n])
        self._end = None

    def played_between(self, t0: float, t1: float) -> np.ndarray:
        """The played audio on the absolute 8 kHz sample grid for [t0, t1)
        (silence where nothing played): sample s is at time s / FS."""
        a, b = int(round(t0 * FS)), int(round(t1 * FS))
        out = np.zeros(max(0, b - a), dtype=np.float32)
        for start, x in self.played:
            s0 = int(round(start * FS))
            lo, hi = max(a, s0), min(b, s0 + x.size)
            if lo < hi:
                out[lo - a:hi - a] += x[lo - s0:hi - s0]
        return out
