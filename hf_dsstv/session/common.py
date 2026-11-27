"""Helpers shared by the ARQ sender and receiver (no session logic of its own)."""
from __future__ import annotations

from hf_dsstv.link.control import ControlMessage, DisconnectReason, to_packet
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import pack_packet
from hf_dsstv.modem.params import PROFILES
from hf_dsstv.session.actions import FrameSpec, Transmit

ROBUST = PROFILES["ROBUST"]

# failure text when the peer sends a Disconnect; format with call=<peer>
PEER_REASON = {
    DisconnectReason.DECLINED: "declined by {call}",
    DisconnectReason.BLOCKED: "{call} could not transmit",
    DisconnectReason.ABORT: "aborted by {call}",
    DisconnectReason.TIMEOUT: "{call} timed out",
    DisconnectReason.DONE: "{call} ended the session",
}


def peer_reason(reason: DisconnectReason, call: str) -> str:
    return PEER_REASON.get(reason, "{call} ended the session").format(call=call)


def control_frame(msg: ControlMessage) -> FrameSpec:
    """One ROBUST CONTROL frame carrying a single control message."""
    return (ROBUST, FrameClass.CONTROL, [pack_packet(to_packet(msg), ROBUST.info_bytes_per_codeword)])


class TxNumbering:
    """Numbers a session's Transmits (strictly increasing ids >= 1) and tracks the
    one whose ``on_tx_done`` the session waits for (see session/actions.py)."""

    def _init_tx(self) -> None:
        self._next_id = 1
        self._pending_id: int | None = None
        self._pending_kind: str | None = None

    @property
    def pending_tx_id(self) -> int | None:
        """tx_id of the Transmit whose on_tx_done the session is waiting for."""
        return self._pending_id

    def _tx(self, frames: list[FrameSpec], kind: str, **kw) -> Transmit:
        """New Transmit with the next tx_id; it supersedes any earlier one."""
        tx = Transmit(frames, tx_id=self._next_id, **kw)
        self._next_id += 1
        self._pending_id, self._pending_kind = tx.tx_id, kind
        return tx

    def _take_done(self, tx_id) -> str | None:
        """If ``tx_id`` is the awaited one, clear it and return its kind, else None."""
        if self._pending_id is None or isinstance(tx_id, bool) or tx_id != self._pending_id:
            return None
        kind = self._pending_kind
        self._pending_id = self._pending_kind = None
        return kind

    def _clear_pending(self) -> None:
        self._pending_id = self._pending_kind = None
