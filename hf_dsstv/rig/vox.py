"""VOX backend: the radio keys itself from the audio; nothing to control."""
from __future__ import annotations


class VoxRig:
    name = "vox"

    def ptt(self, on: bool) -> None:
        pass

    def get_freq(self) -> float | None:
        return None

    def set_freq(self, hz: float) -> None:
        pass

    def get_mode(self) -> str | None:
        return None

    def close(self) -> None:
        pass
