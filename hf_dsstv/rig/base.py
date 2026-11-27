"""Rig control protocol, error type and PTT safety helpers."""
from __future__ import annotations

from contextlib import contextmanager
from typing import Iterator, Protocol

NET_TIMEOUT_S = 2.0


class RigError(Exception):
    """Human-readable rig failure naming the backend and what failed."""


class Rig(Protocol):
    name: str

    def ptt(self, on: bool) -> None: ...
    def get_freq(self) -> float | None: ...
    def set_freq(self, hz: float) -> None: ...
    def get_mode(self) -> str | None: ...
    def close(self) -> None: ...


def release_ptt(rig: Rig) -> None:
    """Un-key: ptt(False), retry once on RigError, then re-raise."""
    try:
        rig.ptt(False)
    except RigError:
        rig.ptt(False)


@contextmanager
def ptt_guard(rig: Rig) -> Iterator[Rig]:
    """Key on entry; always un-key on exit (also if keying itself failed)."""
    try:
        rig.ptt(True)
        yield rig
    finally:
        release_ptt(rig)
