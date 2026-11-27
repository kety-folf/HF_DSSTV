"""Pass-through wrapper on the station's audio port: the band view reads a copy
of what the receiver hears. Playback and everything else go straight through."""
from __future__ import annotations

import numpy as np


class AudioTap:
    def __init__(self, audio) -> None:
        self.audio = audio
        self._new: list[np.ndarray] = []

    def read(self) -> np.ndarray:
        x = self.audio.read()
        if x is not None and len(x):
            self._new.append(np.asarray(x, dtype=np.float32).ravel().copy())
        return x

    def take_new(self) -> np.ndarray:
        """Samples read since the last call (possibly empty)."""
        if not self._new:
            return np.zeros(0, dtype=np.float32)
        out = np.concatenate(self._new)
        self._new = []
        return out

    def play(self, samples_8k) -> None:
        self.audio.play(samples_8k)

    def is_playing(self) -> bool:
        return self.audio.is_playing()

    def stop(self) -> None:
        self.audio.stop()
