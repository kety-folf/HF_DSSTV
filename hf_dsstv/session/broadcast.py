"""Sans-IO broadcast "session": one over carrying a whole ``plan_broadcast``.

    READY --start()--> SENDING  Transmit(plan frames, cw_id, needs_busy_check=True)
    SENDING --on_tx_done(tx_id)--> DONE  (StateChanged, Completed)
    abort() before DONE --> FAILED "aborted" (nothing transmitted)

Same conventions as the ARQ sessions (session/actions.py): the Transmit has a
tx_id and ``on_tx_done`` ignores any other id. A broadcast is a final over, so
the engine passes ``cw_id=True`` (Ruling R14); whether CW audio is actually
added is the station's ``cw_id`` setting.
"""
from __future__ import annotations

from dataclasses import replace
from enum import Enum

from hf_dsstv.link.callsign import normalize_callsign
from hf_dsstv.modem.params import PROFILE_BY_ID
from hf_dsstv.picture.transfer import ImageHeader, plan_broadcast
from hf_dsstv.session.actions import Action, Completed, Failed, Notify, StateChanged
from hf_dsstv.session.common import TxNumbering


class BroadcastState(str, Enum):
    READY = "READY"
    SENDING = "SENDING"
    DONE = "DONE"
    FAILED = "FAILED"


class BroadcastSender(TxNumbering):
    def __init__(self, my_call: str, transfer_id: int, image_webp: bytes, header: ImageHeader,
                 redundancy: float, cw_id: bool):
        self.my_call = normalize_callsign(my_call)
        if not 0 <= int(transfer_id) <= 255:
            raise ValueError("transfer_id must be in 0..255")
        self.transfer_id = int(transfer_id)
        img = bytes(image_webp)
        self._header = replace(header, from_call=self.my_call, transfer_id=self.transfer_id,
                               length=len(img))
        self.profile = PROFILE_BY_ID.get(self._header.profile_id)
        if self.profile is None:
            raise ValueError(f"unknown profile id {self._header.profile_id}")
        plan = plan_broadcast(img, self._header, redundancy)  # validates everything
        self._frames = [(self.profile, fc, pkts) for fc, pkts in plan]
        self.cw_id = bool(cw_id)
        self._state = BroadcastState.READY
        self.failure_reason: str | None = None
        self._init_tx()

    @property
    def state(self) -> BroadcastState:
        return self._state

    @property
    def header(self) -> ImageHeader:
        return replace(self._header)

    @property
    def peer(self) -> str:
        return self._header.to_call

    @property
    def n_frames(self) -> int:
        return len(self._frames)

    def start(self) -> list[Action]:
        if self._state != BroadcastState.READY:
            return []
        self._state = BroadcastState.SENDING
        return [self._tx(list(self._frames), "broadcast", cw_id=self.cw_id, needs_busy_check=True)]

    def on_tx_done(self, tx_id: int) -> list[Action]:
        if self._take_done(tx_id) is None or self._state != BroadcastState.SENDING:
            return []
        self._state = BroadcastState.DONE
        return [Notify(StateChanged(self._state.value, "broadcast sent")),
                Notify(Completed(self.header))]

    def abort(self) -> list[Action]:
        if self._state in (BroadcastState.DONE, BroadcastState.FAILED):
            return []
        self._state = BroadcastState.FAILED
        self.failure_reason = "aborted"
        self._clear_pending()
        return [Notify(StateChanged(self._state.value, "aborted")), Notify(Failed("aborted"))]

    # uniform session interface: a broadcast takes no input
    def on_control(self, msg, snr_db) -> list[Action]:
        return []

    def on_timer(self, name: str) -> list[Action]:
        return []
