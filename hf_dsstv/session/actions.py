"""Sans-IO session primitives: the actions a session returns and the events it reports.

A session object (ArqSender, ArqReceiver, ...) never touches a clock, a thread,
a socket or audio. The station engine feeds it events (received control
messages, decoded frames, ``on_tx_done``, timer expiries) and executes the
actions it returns, in list order:

- ``Transmit``: key up and send ``frames`` back to back as one over, then call
  the session's ``on_tx_done(tx_id)`` with THIS Transmit's ``tx_id`` once its
  last sample has played. A session numbers its Transmits with strictly
  increasing ids (>= 1) and ignores ``on_tx_done`` for any id other than the
  one it is waiting on, so completions are always attributable.
  A new Transmit from a session SUPERSEDES any Transmit of that session still
  queued (e.g. held by the busy check) or playing: the engine drops the queued
  one, or stops the playing one, and sends the new one. A superseded Transmit may be reported with ``on_tx_done`` (it is
  ignored) or not at all. An empty ``frames`` list with ``cw_id`` is a CW-only
  over; empty without ``cw_id`` is skipped (and still answered with
  ``on_tx_done(tx_id)``).
- ``SetTimer``: (re)start the named one-shot timer; when it expires call
  ``on_timer(name)``. Setting a running timer restarts it.
- ``CancelTimer``: stop the named timer; cancelling a timer that is not running
  is a no-op.
- ``Notify``: hand ``event`` to the UI / log.
"""
from __future__ import annotations

from dataclasses import dataclass, field

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.params import Profile
from hf_dsstv.picture.transfer import ImageHeader

FrameSpec = tuple[Profile, FrameClass, list[bytes]]  # as build_frame takes it


# ---------------------------------------------------------------- events
@dataclass(frozen=True)
class StateChanged:
    state: str
    detail: str


@dataclass(frozen=True)
class Progress:
    received: int
    needed: int


@dataclass(frozen=True)
class Completed:
    header: ImageHeader


@dataclass(frozen=True)
class Failed:
    reason: str


SessionEvent = StateChanged | Progress | Completed | Failed


# ---------------------------------------------------------------- actions
@dataclass(frozen=True)
class Transmit:
    frames: list[FrameSpec] = field(default_factory=list)
    cw_id: bool = False
    needs_busy_check: bool = False
    tx_id: int = 0  # set by the session (>= 1, strictly increasing); echoed in on_tx_done


@dataclass(frozen=True)
class SetTimer:
    name: str
    delay_s: float


@dataclass(frozen=True)
class CancelTimer:
    name: str


@dataclass(frozen=True)
class Notify:
    event: SessionEvent


Action = Transmit | SetTimer | CancelTimer | Notify
