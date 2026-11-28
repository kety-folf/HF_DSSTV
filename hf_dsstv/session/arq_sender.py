"""Sans-IO connected-mode (ARQ) sender.

State diagram (timers: "transfer" = transfer_timeout_s, set by start() and
restarted on the Accept with ArqConfig.transfer_timeout_for(...) when that is
longer, i.e. scaled to the airtime of the accepted profile;
"connect" = connect_wait_s; "ack" = ack_wait_s; see ArqConfig)::

    CONNECTING --start()--> Transmit CONNECT #1 (busy-checked)
        on_tx_done            -> set "connect"
        "connect" expiry      -> CONNECT #n+1, or after connect_attempts:
                                 FAILED "no answer from <CALL>" (silent)
        Accept (valid)        -> lock profile, SENDING (header + burst_frames)
        Accept while a CONNECT is queued/playing
                              -> held (cancel "connect"); the first burst is
                                 sent from that CONNECT's on_tx_done
        Disconnect from peer  -> FAILED (silent)
        abort / "transfer"    -> FAILED (silent; Disconnect if an Accept is held)

Every Transmit carries a strictly increasing ``tx_id``; ``on_tx_done(tx_id)``
acts only on the id the sender is waiting for (``pending_tx_id``), so a late
report for a superseded or earlier over can never start a timer early.
    SENDING
        on_tx_done            -> WAIT_ACK, set "ack"
        Disconnect from peer  -> FAILED (silent)
        abort                 -> FAILED, Disconnect(ABORT)
        "transfer"            -> FAILED "transfer timed out", Disconnect(TIMEOUT)
    WAIT_ACK
        Ack decoded           -> DONE, Disconnect(DONE)
        Ack needed == 0       -> SENDING: full header + burst_frames data frames
        Ack                   -> SENDING: deficit burst (<= max_burst_frames)
        "ack" expiry 1..M-1   -> SENDING: 2-frame poll burst
        "ack" expiry M        -> FAILED "lost contact with <CALL>", Disconnect(TIMEOUT)
        Disconnect / abort / "transfer" as in SENDING
    any burst with no fresh fountain packet left
                              -> FAILED "ran out of fresh packets", Disconnect(TIMEOUT)

Every Disconnect this sender transmits is a final over and carries cw_id=True
(Ruling R14). CONNECTs are busy-checked; nothing else is (the channel is ours).

Burst layout (Ruling R18): DATA frames of ``codewords_per_frame`` fresh DATA
packets (packet order keeps rising across bursts, redundancy 0). On 2-codeword
profiles the last data frame's second slot carries the Over packet (frame class
stays DATA); on ROBUST the Over is one extra ROBUST CONTROL frame. If the
fountain pool can only fill part of a burst, the burst is shortened and any
spare slot after the Over carries a compact header. A header burst (the first
one, or after Ack(needed=0), Ruling R20) starts with the full header frames,
laid out as plan_broadcast does (HEADER frames, spare slots = compact header).
"""
from __future__ import annotations

import logging
import math
from dataclasses import replace
from enum import Enum

from hf_dsstv.link.callsign import normalize_callsign
from hf_dsstv.link.control import (
    Accept, Ack, Connect, Disconnect, DisconnectReason, Over, to_packet,
)
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import pack_packet
from hf_dsstv.modem.params import PROFILE_BY_ID, PROFILES, Profile
from hf_dsstv.session.profile_select import (
    DEFAULT_FAMILY, FAMILY_LADDERS, allowed_profiles, offer_max_profile_id,
)
from hf_dsstv.session.rate import RateSelector, family_of
from hf_dsstv.picture.fountain import FountainEncoder, symbol_size
from hf_dsstv.picture.transfer import (
    MAX_IMAGE_BYTES, ImageHeader, compact_header_packet, data_packet, full_header_packet,
)
from hf_dsstv.session.actions import (
    Action, CancelTimer, Completed, Failed, FrameSpec, Notify, Progress, SetTimer,
    StateChanged,
)
from hf_dsstv.session.arq_config import ArqConfig
from hf_dsstv.session.common import ROBUST, TxNumbering, control_frame, peer_reason

__all__ = ["ArqSender", "SenderState", "control_frame"]  # control_frame kept for importers

log = logging.getLogger(__name__)

TIMER_TRANSFER = "transfer"
TIMER_CONNECT = "connect"
TIMER_ACK = "ack"
ALL_TIMERS = (TIMER_TRANSFER, TIMER_CONNECT, TIMER_ACK)
POLL_FRAMES = 2
# CONNECT offers the top of the operator's family (stage 3 Task 6): PSK8 for
# family A, QAM32 for family B. MAX_PROFILE_ID is the default (family B) offer.
MAX_PROFILE_ID = offer_max_profile_id(DEFAULT_FAMILY)


class SenderState(str, Enum):
    CONNECTING = "CONNECTING"
    SENDING = "SENDING"
    WAIT_ACK = "WAIT_ACK"
    DONE = "DONE"
    FAILED = "FAILED"


_TERMINAL = (SenderState.DONE, SenderState.FAILED)

class ArqSender(TxNumbering):
    def __init__(self, my_call: str, their_call: str, session_id: int, image_webp: bytes,
                 header: ImageHeader, cfg: ArqConfig = ArqConfig(),
                 family: str = DEFAULT_FAMILY):
        if family not in FAMILY_LADDERS:
            raise ValueError(f"family must be one of {tuple(FAMILY_LADDERS)}, got {family!r}")
        self.family = family
        self.max_profile_id = offer_max_profile_id(family)
        self._allowed = {p.id: p for rungs in allowed_profiles(self.max_profile_id).values()
                         for p in rungs}
        self.my_call = normalize_callsign(my_call)
        self.their_call = normalize_callsign(their_call)
        if not 0 <= int(session_id) <= 255:
            raise ValueError("session_id must be in 0..255")
        self.session_id = int(session_id)
        img = bytes(image_webp)
        if not 0 < len(img) <= MAX_IMAGE_BYTES:
            raise ValueError(f"image must be 1..{MAX_IMAGE_BYTES} bytes")
        self._image = img
        # transfer_id = session id, to_call = peer (Ruling R20); profile set on Accept
        self._header = replace(
            header, from_call=self.my_call, to_call=self.their_call,
            transfer_id=self.session_id, length=len(img),
        )
        self.cfg = cfg
        self.timings = cfg.resolved()
        self._state = SenderState.CONNECTING
        self._started = False
        self._attempt = 0
        self._init_tx()  # pending kinds: "connect" | "burst" | "final"
        self._held_accept: Accept | None = None  # Accept decoded while a CONNECT is pending
        self._profile: Profile | None = None
        self._rate: RateSelector | None = None  # set when the transfer starts
        self._enc: FountainEncoder | None = None
        self._order = 0
        self._missed = 0
        self.failure_reason: str | None = None
        self.last_snr_db: float | None = None
        self._timeout_s = float(cfg.transfer_timeout_s)
        self._timeout_profile: Profile | None = None

    # ------------------------------------------------------------ properties
    @property
    def state(self) -> SenderState:
        return self._state

    @property
    def profile(self) -> Profile | None:
        return self._profile

    @property
    def header(self) -> ImageHeader:
        return replace(self._header)

    @property
    def transfer_timeout_s(self) -> float:
        """The effective transfer timeout (scaled to the airtime once the profile
        is known; ArqConfig.transfer_timeout_for)."""
        return self._timeout_s

    @property
    def attempt(self) -> int:
        return self._attempt

    @property
    def missed_acks(self) -> int:
        return self._missed

    @property
    def packets_sent(self) -> int:
        return self._order

    # ------------------------------------------------------------ inputs
    def start(self) -> list[Action]:
        if self._started or self._state in _TERMINAL:
            return []
        self._started = True
        return [SetTimer(TIMER_TRANSFER, float(self.cfg.transfer_timeout_s))] + self._send_connect()

    def on_tx_done(self, tx_id: int) -> list[Action]:
        kind = self._take_done(tx_id)
        if kind is None:
            return []  # stale (superseded or already reported) or unknown id
        if kind == "connect" and self._state == SenderState.CONNECTING:
            if self._held_accept is not None:
                return self._start_transfer(self._held_accept)
            return [SetTimer(TIMER_CONNECT, self.timings.connect_wait_s)]
        if kind == "burst" and self._state == SenderState.SENDING:
            self._state = SenderState.WAIT_ACK
            return [
                SetTimer(TIMER_ACK, self.timings.ack_wait_s),
                Notify(StateChanged(self._state.value, f"waiting for {self.their_call} to report")),
            ]
        return []

    def on_timer(self, name: str) -> list[Action]:
        if not self._started or self._state in _TERMINAL:
            return []
        if name == TIMER_TRANSFER:
            send = self._peer_accepted()
            return self._fail("transfer timed out", DisconnectReason.TIMEOUT if send else None)
        if name == TIMER_CONNECT:
            if (self._state != SenderState.CONNECTING or self._pending_kind is not None
                    or self._held_accept is not None):
                return []
            if self._attempt >= self.cfg.connect_attempts:
                return self._fail(f"no answer from {self.their_call}", None)
            return self._send_connect()
        if name == TIMER_ACK:
            if self._state != SenderState.WAIT_ACK:
                return []
            self._missed += 1
            if self._missed >= self.cfg.max_missed_acks:
                return self._fail(f"lost contact with {self.their_call}", DisconnectReason.TIMEOUT)
            return [Notify(StateChanged(
                SenderState.SENDING.value,
                f"no report from {self.their_call} ({self._missed}/{self.cfg.max_missed_acks}), polling",
            ))] + self._burst(POLL_FRAMES, with_header=False)
        return []

    def on_control(self, msg: ControlMessage, snr_db: float) -> list[Action]:
        try:
            return self._on_control(msg, snr_db)
        except Exception:  # received input must never raise
            log.exception("ArqSender ignored a control message it could not handle: %r", msg)
            return []

    def abort(self) -> list[Action]:
        if self._state in _TERMINAL:
            return []
        if not self._peer_accepted():
            return self._fail("aborted", None)
        return self._fail("aborted", DisconnectReason.ABORT)

    # ------------------------------------------------------------ internals
    def _peer_accepted(self) -> bool:
        """True once an Accept was received (even if its burst is still held)."""
        return self._state != SenderState.CONNECTING or self._held_accept is not None

    def _for_us(self, msg) -> bool:
        return (
            isinstance(msg, (Accept, Ack, Disconnect))
            and msg.session_id == self.session_id
            and msg.from_call == self.their_call
            and msg.to_call == self.my_call
        )

    def _on_control(self, msg, snr_db) -> list[Action]:
        if not self._started or self._state in _TERMINAL or not self._for_us(msg):
            return []
        self.last_snr_db = snr_db
        if isinstance(msg, Disconnect):
            return self._fail(peer_reason(msg.reason, self.their_call), None)
        if isinstance(msg, Accept):
            return self._on_accept(msg)
        return self._on_ack(msg)

    def _on_accept(self, msg: Accept) -> list[Action]:
        if self._state != SenderState.CONNECTING or self._held_accept is not None:
            return []  # duplicate Accept (answer to a repeated CONNECT)
        prof = PROFILE_BY_ID.get(int(msg.profile_id))
        if prof is None or prof.id not in self._allowed:
            log.warning("ignoring Accept with profile id %r outside our offer", msg.profile_id)
            return []
        if self._pending_kind == "connect":
            # A CONNECT is still queued (busy check) or playing: a new Transmit
            # now would supersede it mid-air. Hold the Accept; the first burst
            # goes out from that CONNECT's on_tx_done.
            self._held_accept = msg
            self._profile = prof
            return [
                CancelTimer(TIMER_CONNECT),
                Notify(StateChanged(SenderState.CONNECTING.value,
                                    f"accepted by {self.their_call}, finishing the current call")),
            ] + self._scale_timeout(prof)
        return self._start_transfer(msg)

    def _scale_timeout(self, prof: Profile) -> list[Action]:
        """Profile known (or changed): restart the "transfer" timer with the
        airtime-scaled timeout if that is longer than the current one. It is
        counted from now, so the deadline only ever moves later."""
        if prof is self._timeout_profile:
            return []
        self._timeout_profile = prof
        eff = self.cfg.transfer_timeout_for(len(self._image),
                                            replace(self._header, profile_id=prof.id))
        if eff <= self._timeout_s:
            return []
        self._timeout_s = eff
        log.debug("transfer timeout %.1f s for %d bytes on %s", eff, len(self._image), prof.name)
        return [SetTimer(TIMER_TRANSFER, eff)]

    def _start_transfer(self, msg: Accept) -> list[Action]:
        prof = PROFILE_BY_ID[int(msg.profile_id)]
        self._held_accept = None
        self._profile = prof
        self._header = replace(self._header, profile_id=prof.id)
        # the accepted profile's family, never above our offer: the ladder cannot
        # leave the family mid-picture (one fountain symbol size per picture)
        ladder = tuple(n for n in family_of(prof.name) if PROFILES[n].id in self._allowed)
        self._rate = RateSelector(start=prof.name, ladder=ladder)
        self._enc = FountainEncoder(self._image, symbol_size(prof))
        detail = (f"connected to {self.their_call}, {prof.name} "
                  f"(they hear us at {msg.snr_db} dB)")
        return [
            CancelTimer(TIMER_CONNECT),
            Notify(StateChanged(SenderState.SENDING.value, detail)),
        ] + self._scale_timeout(prof) + self._burst(self.cfg.burst_frames, with_header=True)

    def _maybe_switch(self, want: Profile) -> None:
        """Apply the selector's choice within the current symbol-size family.

        A change across symbol sizes (32 vs 48 bytes) would need a new fountain
        encoder mid-picture, so it is skipped here and retried on the next ACK.
        """
        if want.id == self._profile.id or symbol_size(want) != symbol_size(self._profile):
            return
        log.info("rate %s -> %s (their SNR %s dB)", self._profile.name, want.name, self.last_snr_db)
        self._profile = want
        self._header = replace(self._header, profile_id=want.id)

    def _on_ack(self, msg: Ack) -> list[Action]:
        if self._state != SenderState.WAIT_ACK:
            return []
        self._missed = 0
        out: list[Action] = [CancelTimer(TIMER_ACK)]
        if self._rate is not None:
            self._maybe_switch(self._rate.on_feedback(msg.snr_db))
        if msg.decoded:
            return out + self._done()
        received = max(0, int(msg.received))
        needed = max(0, int(msg.needed))
        if needed == 0:  # receiver has no header yet: repeat it (Ruling R20)
            return out + self._burst(self.cfg.burst_frames, with_header=True)
        out.append(Notify(Progress(received, needed)))
        cw = self._profile.codewords_per_frame
        n = math.ceil((needed - received + self.cfg.margin_packets) / cw)
        n = max(1, min(self.cfg.max_burst_frames, n))  # deficit-sized (Ruling R7)
        return out + self._burst(n, with_header=False)

    def _send_connect(self) -> list[Action]:
        self._attempt += 1
        msg = Connect(self.my_call, self.their_call, self.session_id,
                      attempt=min(self._attempt, 255), max_profile_id=self.max_profile_id)
        detail = f"calling {self.their_call} (attempt {self._attempt}/{self.cfg.connect_attempts})"
        return [
            Notify(StateChanged(SenderState.CONNECTING.value, detail)),
            self._tx([control_frame(msg)], "connect", needs_busy_check=True),
        ]

    def _burst(self, n_frames: int, with_header: bool) -> list[Action]:
        prof, enc = self._profile, self._enc
        avail = enc.pool_size - self._order
        if avail <= 0:
            return self._fail("ran out of fresh packets", DisconnectReason.TIMEOUT)
        cw = prof.codewords_per_frame
        size = prof.info_bytes_per_codeword
        tid = self.session_id
        compact = compact_header_packet(self._header, size)

        frames: list[FrameSpec] = []
        if with_header:
            full = full_header_packet(self._header, size)  # one packet: no thumbnail parts
            frames.append((prof, FrameClass.HEADER, [full] + [compact] * (cw - 1)))

        if cw == 1:
            n_data = min(n_frames, avail)
            n_body = n_data + 1  # + the ROBUST CONTROL Over frame
        else:
            n_data = min(n_frames * cw - 1, avail)
            n_body = math.ceil((n_data + 1) / cw)
        over = Over(self.my_call, self.their_call, tid,
                    frames_in_burst=min(255, len(frames) + n_body))

        data = [data_packet(tid, self._order + i, enc.packet(self._order + i), size)
                for i in range(n_data)]
        self._order += n_data
        if cw == 1:
            frames += [(prof, FrameClass.DATA, [d]) for d in data]
            frames.append(control_frame(over))
        else:
            slots = data + [pack_packet(to_packet(over), size)]
            slots += [compact] * (-len(slots) % cw)
            frames += [(prof, FrameClass.DATA, slots[i:i + cw]) for i in range(0, len(slots), cw)]

        self._state = SenderState.SENDING
        return [self._tx(frames, "burst")]

    def _done(self) -> list[Action]:
        self._state = SenderState.DONE
        msg = Disconnect(self.my_call, self.their_call, self.session_id, DisconnectReason.DONE)
        return [CancelTimer(t) for t in ALL_TIMERS] + [
            self._tx([control_frame(msg)], "final", cw_id=True),
            Notify(StateChanged(SenderState.DONE.value, f"picture delivered to {self.their_call}")),
            Notify(Completed(self.header)),
        ]

    def _fail(self, reason: str, disconnect: DisconnectReason | None) -> list[Action]:
        self._state = SenderState.FAILED
        self.failure_reason = reason
        out: list[Action] = [CancelTimer(t) for t in ALL_TIMERS]
        self._held_accept = None
        if disconnect is not None:
            msg = Disconnect(self.my_call, self.their_call, self.session_id, disconnect)
            out.append(self._tx([control_frame(msg)], "final", cw_id=True))
        else:
            self._clear_pending()
        out += [Notify(StateChanged(SenderState.FAILED.value, reason)), Notify(Failed(reason))]
        return out
