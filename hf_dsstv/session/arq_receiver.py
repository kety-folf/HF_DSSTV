"""Sans-IO connected-mode (ARQ) receiver: the callee side of an ArqSender session.

The engine creates one ``ArqReceiver`` when it decodes a CONNECT addressed to
this station while no other session is active, and calls ``start()``. Timers
(see ArqConfig.resolved()): "pending" = pending_s (50 s), "idle" = idle_s
(77.75 s, Ruling R5), "silence" = silence_s (11.75 s, R3 revisited: two
consecutive lost frames mid-burst don't fire it), "linger" = linger_s
(43.66 s, R4), "transfer" = transfer_timeout_s + linger_s (643.66 s, hard bound;
restarted once, when the image header arrives, with
ArqConfig.transfer_timeout_for(length, header) + linger_s if that is longer)::

    start()
      auto_accept ---------------------------------> ACCEPTING  Transmit[Accept], set idle
      ask mode ----------> PENDING_USER  Notify "<CALL> wants to send you a picture", set pending
    PENDING_USER
        accept()                -> ACCEPTING, Transmit[Accept]
        decline()               -> FAILED, Transmit[Disconnect(DECLINED)] cw_id
        "pending" expiry        -> FAILED (silent)
        Disconnect from peer    -> FAILED (silent)
        duplicate CONNECT, data -> ignored
    ACCEPTING / RECEIVING
        duplicate CONNECT       -> re-send the identical Accept (unless ours is still on air)
        data frame              -> RECEIVING, feed TransferReceiver, Progress, (re)arm silence
        Over / "silence"        -> RECEIVING, Transmit[Ack(received, needed, False, mean snr)]
                                   (Ack(0, 0, False) with no header yet, Ruling R20)
        picture decoded         -> COMPLETE (the Ack(decoded) goes at the end of the over)
        "idle" expiry           -> FAILED "lost contact with <CALL>" (silent)
        Disconnect from peer    -> FAILED (silent)
        abort()                 -> FAILED, Transmit[Disconnect(ABORT)] cw_id
    COMPLETE  (set linger, cancel idle)
        Over / "silence"        -> Transmit[Ack(decoded=True)], one per peer over
        data frame / any peer message -> restart linger (R4)
        Disconnect(DONE)        -> DONE, Transmit([], cw_id=True) (CW-only, R14), Completed
        other Disconnect        -> DONE (silent), Completed: we hold the picture
        "linger" / "transfer"   -> DONE (silent), Completed
        abort()                 -> DONE, Transmit[Disconnect(ABORT)] cw_id, Completed
    "transfer" expiry before COMPLETE -> FAILED "transfer timed out" (silent)

Half-duplex rules. While a Transmit of ours is queued or playing
(``pending_tx_id`` is not None) no Ack is started: an Over decoded then is a
stale decode of the over we are already answering, and data frames decoded then
feed the decoder but do not arm "silence". Exception: while a (re-sent) Accept
is on air, an Over or data frame decoded then is the sender's first burst, not
something we are answering; it is remembered, and when the Accept's
`on_tx_done` arrives we Ack at once (Over seen) or arm "silence" (data
only). The other exception is the picture
completing while a plain Ack is on air: that Ack is superseded by
Ack(decoded=True) at once (the channel is ours). Completing in the middle of
the sender's burst does not transmit; the Ack(decoded) waits for the Over (or
"silence") so we never key over the sender, which ignores Acks while sending.

Every Transmit carries a strictly increasing ``tx_id``; ``on_tx_done(tx_id)``
acts only on the id we are waiting for (see session/actions.py).

Messages from other callers, other session ids, or not addressed to us are
ignored; so is a CONNECT from a different caller mid-session (the engine runs
one session at a time and leaves other callers unanswered, Ruling R32).
"""
from __future__ import annotations

import logging
import math
from dataclasses import replace
from enum import Enum

from hf_dsstv.link.callsign import normalize_callsign
from hf_dsstv.link.control import (
    Accept, Ack, Connect, ControlMessage, Disconnect, DisconnectReason, Over,
)
from hf_dsstv.link.packets import PacketType, unpack_packet
from hf_dsstv.modem.frames import DecodedFrame
from hf_dsstv.modem.params import PROFILE_BY_ID, Profile
from hf_dsstv.picture.fountain import symbol_size
from hf_dsstv.picture.transfer import (
    HeaderReceived, ImageComplete, ImageHeader, Progress as TransferProgress,
    ThumbnailReceived, TransferReceiver,
)
from hf_dsstv.session.actions import (
    Action, CancelTimer, Completed, Failed, Notify, Progress, SetTimer, StateChanged, Transmit,
)
from hf_dsstv.session.arq_config import ArqConfig
from hf_dsstv.session.common import TxNumbering, control_frame, peer_reason
from hf_dsstv.session.profile_select import choose_profile

log = logging.getLogger(__name__)

TIMER_PENDING = "pending"
TIMER_IDLE = "idle"
TIMER_SILENCE = "silence"
TIMER_LINGER = "linger"
TIMER_TRANSFER = "transfer"
ALL_TIMERS = (TIMER_PENDING, TIMER_IDLE, TIMER_SILENCE, TIMER_LINGER, TIMER_TRANSFER)

_PICTURE_PTYPES = (PacketType.DATA, PacketType.IMAGE_HEADER, PacketType.COMPACT_HEADER)
_U16 = 0xFFFF


class ReceiverState(str, Enum):
    PENDING_USER = "PENDING_USER"
    ACCEPTING = "ACCEPTING"
    RECEIVING = "RECEIVING"
    COMPLETE = "COMPLETE"
    DONE = "DONE"
    FAILED = "FAILED"


_TERMINAL = (ReceiverState.DONE, ReceiverState.FAILED)
_LIVE = (ReceiverState.ACCEPTING, ReceiverState.RECEIVING)


def _round_snr(v) -> int:
    try:
        f = float(v)
    except (TypeError, ValueError):
        return 0
    if not math.isfinite(f):
        return 0
    return max(-128, min(127, round(f)))


class ArqReceiver(TxNumbering):
    def __init__(self, my_call: str, connect: Connect, connect_snr_db: float,
                 auto_accept: bool = True, cfg: ArqConfig = ArqConfig()):
        self.my_call = normalize_callsign(my_call)
        if not isinstance(connect, Connect):
            raise ValueError("connect must be a Connect message")
        if normalize_callsign(connect.to_call) != self.my_call:
            raise ValueError("CONNECT is not addressed to this station")
        if not 0 <= int(connect.session_id) <= 255:
            raise ValueError("session_id must be in 0..255")
        self._peer = normalize_callsign(connect.from_call)
        self.session_id = int(connect.session_id)
        self.auto_accept = bool(auto_accept)
        self.cfg = cfg
        self.timings = cfg.resolved()
        self.connect_snr_db = connect_snr_db
        self._profile: Profile = choose_profile(connect_snr_db, max_profile_id=connect.max_profile_id)
        self._accept = Accept(self.my_call, self._peer, self.session_id,
                              profile_id=self._profile.id, snr_db=_round_snr(connect_snr_db))
        self._state = ReceiverState.PENDING_USER
        self._started = False
        self._init_tx()  # pending kinds: "accept" | "ack" | "ack_decoded" | "final"
        self._over_during_accept = False  # an Over decoded while our Accept was on air
        self._data_during_accept = False  # data decoded while our Accept was on air
        self._rx = TransferReceiver()
        self._header: ImageHeader | None = None
        self._received = 0
        self._image: bytes | None = None
        self._snr_sum = 0.0
        self._snr_n = 0
        self._last_ctrl_snr: float | None = None
        self.failure_reason: str | None = None
        self._bound_s = float(cfg.transfer_timeout_s) + self.timings.linger_s
        self._bound_scaled = False

    # ------------------------------------------------------------ properties
    @property
    def state(self) -> ReceiverState:
        return self._state

    @property
    def peer(self) -> str:
        return self._peer

    @property
    def profile(self) -> Profile:
        """Profile chosen for the Accept (from the CONNECT's SNR)."""
        return self._profile

    @property
    def image(self) -> bytes | None:
        """The received picture (WebP bytes) once COMPLETE, else None."""
        return self._image

    @property
    def header(self) -> ImageHeader | None:
        """A copy of the session's image header once received (thumbnail filled when complete)."""
        return replace(self._header) if self._header is not None else None

    @property
    def transfer_bound_s(self) -> float:
        """The hard session bound: transfer timeout + linger, with the timeout
        scaled to the airtime once the image header (size, profile) is known."""
        return self._bound_s

    @property
    def received(self) -> int:
        return self._received

    @property
    def needed(self) -> int:
        """Fountain k for the picture, or 0 with no header yet."""
        if self._header is None:
            return 0
        prof = PROFILE_BY_ID.get(self._header.profile_id, self._profile)
        return math.ceil(self._header.length / symbol_size(prof))

    # ------------------------------------------------------------ inputs
    def start(self) -> list[Action]:
        if self._started or self._state in _TERMINAL:
            return []
        self._started = True
        out: list[Action] = [SetTimer(TIMER_TRANSFER, self._bound_s)]
        if self.auto_accept:
            return out + self._go_accepting()
        return out + [
            SetTimer(TIMER_PENDING, self.timings.pending_s),
            Notify(StateChanged(ReceiverState.PENDING_USER.value,
                                f"{self._peer} wants to send you a picture")),
        ]

    def accept(self) -> list[Action]:
        if not self._started or self._state != ReceiverState.PENDING_USER:
            return []
        return [CancelTimer(TIMER_PENDING)] + self._go_accepting()

    def decline(self) -> list[Action]:
        if not self._started or self._state != ReceiverState.PENDING_USER:
            return []
        return self._fail("declined", DisconnectReason.DECLINED)

    def abort(self) -> list[Action]:
        if not self._started or self._state in _TERMINAL:
            return []
        if self._state == ReceiverState.COMPLETE:
            return self._done(self._disconnect_tx(DisconnectReason.ABORT))
        return self._fail("aborted", DisconnectReason.ABORT)

    def on_tx_done(self, tx_id: int) -> list[Action]:
        kind = self._take_done(tx_id)
        if kind is None:
            return []  # stale (superseded or already reported) or unknown id
        over, data = self._over_during_accept, self._data_during_accept
        self._over_during_accept = self._data_during_accept = False
        out: list[Action] = []
        if self._state in _LIVE:
            out.append(SetTimer(TIMER_IDLE, self.timings.idle_s))
        if kind == "accept" and self._state in (ReceiverState.RECEIVING, ReceiverState.COMPLETE):
            # the sender's burst arrived while our (re-sent) Accept was on air
            if over:
                out += self._end_of_over()
            elif data:
                out.append(SetTimer(TIMER_SILENCE, self.timings.silence_s))
        return out

    def on_timer(self, name: str) -> list[Action]:
        try:
            return self._on_timer(name)
        except Exception:  # never raise into the engine
            log.exception("ArqReceiver could not handle timer %r", name)
            return []

    def on_control(self, msg: ControlMessage, snr_db: float) -> list[Action]:
        try:
            return self._on_control(msg, snr_db)
        except Exception:  # received input must never raise
            log.exception("ArqReceiver ignored a control message it could not handle: %r", msg)
            return []

    def on_data_frame(self, frame: DecodedFrame) -> list[Action]:
        try:
            return self._on_data_frame(frame)
        except Exception:  # received input must never raise
            log.exception("ArqReceiver ignored a frame it could not handle")
            return []

    # ------------------------------------------------------------ internals
    def _go_accepting(self) -> list[Action]:
        self._state = ReceiverState.ACCEPTING
        detail = f"accepting {self._peer}, {self._profile.name}"
        return [
            Notify(StateChanged(self._state.value, detail)),
            self._tx([control_frame(self._accept)], "accept"),
            SetTimer(TIMER_IDLE, self.timings.idle_s),
        ]

    def _on_timer(self, name: str) -> list[Action]:
        if not self._started or self._state in _TERMINAL:
            return []
        st = self._state
        if name == TIMER_PENDING:
            if st != ReceiverState.PENDING_USER:
                return []
            return self._fail(f"call from {self._peer} not answered", None)
        if name == TIMER_IDLE:
            if st not in _LIVE:
                return []
            return self._fail(f"lost contact with {self._peer}", None)
        if name == TIMER_SILENCE:
            if st not in (ReceiverState.RECEIVING, ReceiverState.COMPLETE):
                return []
            return self._end_of_over()
        if name == TIMER_LINGER:
            if st != ReceiverState.COMPLETE:
                return []
            return self._done(None)
        if name == TIMER_TRANSFER:
            if st == ReceiverState.COMPLETE:
                return self._done(None)
            return self._fail("transfer timed out", None)
        return []

    def _for_us(self, msg) -> bool:
        return (
            isinstance(msg, (Connect, Accept, Ack, Disconnect, Over))
            and msg.session_id == self.session_id
            and msg.from_call == self._peer
            and msg.to_call == self.my_call
        )

    def _peer_activity(self) -> list[Action]:
        """Restart the lost-contact (idle) or linger timer on anything from the peer."""
        if self._state in _LIVE:
            return [SetTimer(TIMER_IDLE, self.timings.idle_s)]
        if self._state == ReceiverState.COMPLETE:
            return [SetTimer(TIMER_LINGER, self.timings.linger_s)]
        return []

    def _on_control(self, msg, snr_db) -> list[Action]:
        if not self._started or self._state in _TERMINAL or not self._for_us(msg):
            return []
        st = self._state
        if isinstance(msg, Disconnect):
            return self._on_disconnect(msg)
        if st == ReceiverState.PENDING_USER:
            return []  # duplicate CONNECTs etc. wait for the operator
        if isinstance(msg, Connect):
            out = self._peer_activity()
            if st in _LIVE and self._pending_id is None:
                out.append(self._tx([control_frame(self._accept)], "accept"))
            return out
        if isinstance(msg, Over):
            self._last_ctrl_snr = snr_db
            out = self._peer_activity()
            if st == ReceiverState.ACCEPTING:
                self._state = ReceiverState.RECEIVING
                out.append(Notify(StateChanged(self._state.value, f"receiving from {self._peer}")))
            return out + self._end_of_over()
        return self._peer_activity()  # Accept / Ack from the peer: not part of this role

    def _on_disconnect(self, msg: Disconnect) -> list[Action]:
        if self._state == ReceiverState.COMPLETE:
            if msg.reason == DisconnectReason.DONE:
                # both stations ID at the end: a CW-only final over (Ruling R14)
                return self._done(self._tx([], "final", cw_id=True))
            return self._done(None)
        return self._fail(peer_reason(msg.reason, self._peer), None)

    def _on_data_frame(self, frame: DecodedFrame) -> list[Action]:
        if not self._started or self._state not in (*_LIVE, ReceiverState.COMPLETE):
            return []
        payloads = list(frame.payloads)
        ours: list[bytes | None] = []
        relevant = False
        for raw in payloads:
            pkt = unpack_packet(bytes(raw)) if raw else None
            if pkt is not None and pkt.ptype in _PICTURE_PTYPES and pkt.transfer_id == self.session_id:
                ours.append(raw)
                relevant = True
            else:
                ours.append(None)
        if not relevant:
            return []  # control-only frame or another transfer: nothing for the decoder

        out = self._peer_activity()
        snr = frame.snr_db
        if isinstance(snr, (int, float)) and math.isfinite(snr):
            self._snr_sum += float(snr)
            self._snr_n += 1
        if self._state == ReceiverState.ACCEPTING:
            self._state = ReceiverState.RECEIVING
            out.append(Notify(StateChanged(self._state.value, f"receiving from {self._peer}")))
        if self._pending_id is None:
            out.append(SetTimer(TIMER_SILENCE, self.timings.silence_s))
        elif self._pending_kind == "accept":
            self._data_during_accept = True
        if self._state == ReceiverState.COMPLETE:
            return out

        events = self._rx.add_frame(replace(frame, payloads=ours))
        progressed = False
        for ev in events:
            if isinstance(ev, HeaderReceived):
                h = ev.header
                if h.from_call == self._peer and h.to_call == self.my_call:
                    self._header = replace(h)
                    out += self._scale_bound(h)
                else:  # a header from someone else that reuses our id: not ours
                    self._rx.forget(h.from_call, h.transfer_id)
            elif isinstance(ev, ThumbnailReceived):
                if self._header is not None:
                    self._header.thumbnail = bytes(ev.webp)
            elif isinstance(ev, TransferProgress):
                if self._header is not None:
                    self._received = min(_U16, int(ev.received))
                    progressed = True
            elif isinstance(ev, ImageComplete):
                h = ev.header
                if h.from_call == self._peer and h.to_call == self.my_call:
                    return out + self._complete(ev)
        if progressed:
            out.append(Notify(Progress(self._received, self.needed)))
        return out

    def _scale_bound(self, h: ImageHeader) -> list[Action]:
        """First header of the session: restart the hard bound with the
        airtime-scaled transfer timeout (+ linger) if that is longer. Counted
        from now, so the deadline only ever moves later."""
        if self._bound_scaled:
            return []
        self._bound_scaled = True
        bound = self.cfg.transfer_timeout_for(h.length, h) + self.timings.linger_s
        if bound <= self._bound_s:
            return []
        self._bound_s = bound
        return [SetTimer(TIMER_TRANSFER, bound)]

    def _complete(self, ev: ImageComplete) -> list[Action]:
        self._image = bytes(ev.webp)
        thumb = self._header.thumbnail if self._header is not None else b""
        self._header = replace(ev.header, thumbnail=bytes(ev.header.thumbnail or thumb))
        self._received = self.needed
        self._state = ReceiverState.COMPLETE
        out: list[Action] = [
            CancelTimer(TIMER_IDLE),
            SetTimer(TIMER_LINGER, self.timings.linger_s),
            Notify(Progress(self._received, self.needed)),
            Notify(StateChanged(self._state.value, f"picture received from {self._peer}")),
        ]
        if self._pending_kind == "ack":
            # our plain Ack is still on air: replace it with the good news now
            out += [CancelTimer(TIMER_SILENCE), self._ack_tx()]
        return out

    def _end_of_over(self) -> list[Action]:
        """The peer's over ended (Over or silence): answer with one Ack."""
        if self._pending_id is not None:
            if self._pending_kind == "accept":
                self._over_during_accept = True  # answer it when the Accept ends
            return []  # already answering this over (or a stale decode)
        return [CancelTimer(TIMER_SILENCE), self._ack_tx()]

    def _ack_tx(self) -> Transmit:
        if self._snr_n:
            snr = self._snr_sum / self._snr_n
        elif self._last_ctrl_snr is not None:
            snr = self._last_ctrl_snr
        else:
            snr = self.connect_snr_db
        self._snr_sum, self._snr_n = 0.0, 0
        self._last_ctrl_snr = None
        if self._state == ReceiverState.COMPLETE:
            k = min(_U16, self.needed)
            msg = Ack(self.my_call, self._peer, self.session_id, k, k, True, _round_snr(snr))
            return self._tx([control_frame(msg)], "ack_decoded")
        if self._header is None:  # no header yet: ask for it again (Ruling R20)
            received, needed = 0, 0
        else:
            received, needed = min(_U16, self._received), min(_U16, self.needed)
        msg = Ack(self.my_call, self._peer, self.session_id, received, needed, False, _round_snr(snr))
        return self._tx([control_frame(msg)], "ack")

    def _disconnect_tx(self, reason: DisconnectReason) -> Transmit:
        msg = Disconnect(self.my_call, self._peer, self.session_id, reason)
        return self._tx([control_frame(msg)], "final", cw_id=True)

    def _done(self, tx: Transmit | None) -> list[Action]:
        self._state = ReceiverState.DONE
        out: list[Action] = [CancelTimer(t) for t in ALL_TIMERS]
        if tx is not None:
            out.append(tx)
        else:
            self._clear_pending()
        out += [
            Notify(StateChanged(ReceiverState.DONE.value, f"picture received from {self._peer}")),
            Notify(Completed(replace(self._header))),
        ]
        return out

    def _fail(self, reason: str, disconnect: DisconnectReason | None) -> list[Action]:
        self._state = ReceiverState.FAILED
        self.failure_reason = reason
        out: list[Action] = [CancelTimer(t) for t in ALL_TIMERS]
        if disconnect is not None:
            out.append(self._disconnect_tx(disconnect))
        else:
            self._clear_pending()
        out += [Notify(StateChanged(ReceiverState.FAILED.value, reason)), Notify(Failed(reason))]
        return out
