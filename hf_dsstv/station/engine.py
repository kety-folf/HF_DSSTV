"""Station engine: runs one sans-IO session at a time over injected ports.

The engine is single-threaded and poll()-driven. It never sleeps: PTT lead and
tail, playback end and session timers are all deadlines against the injected
``Clock`` (Ruling R32), so tests and the two-station loopback harness can run
it with a ManualClock and MemoryAudio. Each ``poll()``:

1. Receive. Reads the audio captured since the last poll. While we transmit,
   and for ``ptt_tail_ms + 100 ms`` after the audio ends, the samples are
   replaced by zeros of the same length before they reach the FrameReceiver
   (never skipped: it needs contiguous sample numbers), and they are not fed to
   the BusyDetector at all (Ruling R15). Decoded frames are routed:
   - picture packets (DATA / headers) for the active ArqReceiver's session id go
     to ``on_data_frame`` first, then every control packet in the frame goes to
     ``on_control`` in slot order (R18);
   - other picture packets feed a broadcast TransferReceiver;
   - a CONNECT to my callsign with no session active starts an ArqReceiver;
     CONNECTs to other calls, and anything from my own call, are ignored.
   Received data never raises out of poll().
2. Timers. Expired session timers are delivered in deadline order.
3. Transmit. At most one over exists. A held over first passes the segment
   guard (rig frequency; a RigError is a RigProblem and the frequency is
   treated as unknown; an unverified table only warns) and, if
   ``needs_busy_check``, waits until ``BusyDetector.ready()`` and the channel
   is clear (R17). ``override_guards_once()`` skips both for every over of one
   session (spec §11). A CW-only over first waits out the peer's CW ID. Then:
   PTT on, ``ptt_lead_ms`` later ``audio.play``, playback end, ``ptt_tail_ms``
   later PTT off and ``on_tx_done(tx_id)`` for that over's Transmit.
   A new Transmit from the session supersedes the current over: a playing one
   is stopped and un-keyed, a held one dropped (session/actions.py).
4. A terminal session whose last over has finished is closed.

PTT safety: every rig call is in try/except; un-keying uses ``release_ptt``
(one retry) and, if that fails, is retried on every poll (RigProblem once).
Any exception inside poll() stops the audio and un-keys before poll() returns
(or re-raises a KeyboardInterrupt), Ruling R11.
"""
from __future__ import annotations

import json
import logging
import math
import os
import random
import tempfile
import zlib
from collections import deque
from dataclasses import dataclass, field, replace
from pathlib import Path

import numpy as np

from hf_dsstv.link.callsign import normalize_callsign
from hf_dsstv.link.control import Connect, ControlMessage, from_packet
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import PacketType, unpack_packet
from hf_dsstv.modem.frames import DecodedFrame, FrameReceiver, build_frame, frame_seconds
from hf_dsstv.modem.params import FS, PROFILE_BY_ID, PROFILES
from hf_dsstv.station.rigmode import MODE_HINT, is_sideband_mode

MODE_POLL_S = 5.0  # how often the rig mode is checked while not transmitting
from hf_dsstv.picture.compress import (
    SizePreset, compress_webp, load_image, prepare_image,
)
from hf_dsstv.picture.store import free_stem, picture_stem, save_received_picture
from hf_dsstv.picture.strips import (
    StripAssembler, encode_strips, save_strip_picture, strip_header,
)
from hf_dsstv.picture.transfer import (
    HeaderReceived, ImageComplete, ImageHeader, Progress as TransferProgress,
    TransferReceiver,
)
from hf_dsstv.rig.base import Rig, release_ptt
from hf_dsstv.session.actions import (
    CancelTimer, Completed, Failed, Notify, Progress, SetTimer, StateChanged, Transmit,
)
from hf_dsstv.session.arq_config import ArqConfig
from hf_dsstv.session.arq_receiver import ArqReceiver
from hf_dsstv.session.arq_sender import ArqSender
from hf_dsstv.session.broadcast import BroadcastSender
from hf_dsstv.session.profile_select import DEFAULT_FAMILY
from hf_dsstv.station.busy import BusyDetector
from hf_dsstv.station.config import StationConfig
from hf_dsstv.station.cwid import cw_id_audio, cw_id_seconds
from hf_dsstv.station.ports import AudioPort, Clock
from hf_dsstv.station.segments import (
    NO_READOUT, UNVERIFIED_PREFIX, GuardResult, SegmentTable, check_segment, sideband_of,
)

FREQ_READ_FAILED = "could not read the frequency from the rig"

log = logging.getLogger(__name__)

RX_DISCARD_AFTER_S = 0.1  # extra input discarded after the tail (R15)
# Silence between the last frame and the CW ID. A tone starting 0.25 s after a
# frame made that frame fail to decode ~30% of the time (14/20 at 20 dB, 13/20
# at 10 dB); with 1.0 s it decodes 20/20 at both (final review I2).
CW_GAP_S = 1.0
# A picture received under our own callsign is held this long, with a prompt
# ("is this intentional?"). D within the hold discards it; otherwise it is kept.
OWN_HOLD_S = 3.0
# A CW-only over (the callee's ID after the caller's final Disconnect, R14) waits
# until the caller's own CW ID has ended (final review I1): CW_GAP_S plus the
# peer's "DE <CALL>" at CW_PEER_WPM (the slowest speed the config allows, so any
# caller is covered), plus a margin, counted from when the peer's final over was
# decoded (after its frame ended). Then it waits until the channel reads clear,
# for at most CW_CLEAR_CAP_S, else the CW ID is skipped (re-review R2).
CW_PEER_WPM = 5
CW_REPLY_MARGIN_S = 1.0
CW_CLEAR_CAP_S = 20.0
CW_REPLY_FALLBACK_S = 12.0  # peer call not sendable in CW: assume a long ID
RECENT_S = 120.0  # how long a finished receive session's id is remembered
_PICTURE = (PacketType.DATA, PacketType.IMAGE_HEADER, PacketType.COMPACT_HEADER)
_TERMINAL = ("DONE", "FAILED")
_EPS = 1e-9


# ---------------------------------------------------------------- events
@dataclass(frozen=True)
class Log:
    msg: str


@dataclass(frozen=True)
class Blocked:
    reason: str


@dataclass(frozen=True)
class TxStarted:
    kind: str  # broadcast | connect | accept | ack | disconnect | data | cw


@dataclass(frozen=True)
class TxFinished:
    pass


@dataclass(frozen=True)
class RxProgress:
    from_call: str
    received: int
    needed: int


@dataclass(frozen=True)
class FrameSeen:
    """Every decoded frame, for the monitor view (SNR meter, constellation)."""
    snr_db: float
    cells: object  # np.ndarray of equalised data cells, or None
    profile: str = ""  # the frame's profile name (ROBUST, STANDARD, FAST, HYPER)


@dataclass(frozen=True)
class RxImage:
    from_call: str
    header: ImageHeader
    webp: bytes
    path: Path | None  # the PNG, or the raw .webp if it would not decode, None if not saved


@dataclass(frozen=True)
class IncomingConnect:
    from_call: str


@dataclass(frozen=True)
class SessionUpdate:
    role: str  # sender | receiver | broadcast
    state: str
    detail: str


@dataclass(frozen=True)
class RigProblem:
    message: str


@dataclass(frozen=True)
class TxProgress:
    """The peer's report during a connected send (from its Ack)."""
    to_call: str
    received: int
    needed: int


@dataclass(frozen=True)
class BusyWarning:
    """A busy-held over has waited longer than ``StationConfig.busy_warn_s``.
    If the band noise has risen, ``Station.reseed_busy()`` relearns the floor."""
    busy_for_s: float


@dataclass(frozen=True)
class TxAudioProgress:
    """How far the current over's audio has played (sent while it is on the air)."""
    elapsed_s: float
    total_s: float


StationEvent = (Log | Blocked | TxStarted | TxFinished | RxProgress | RxImage
                | IncomingConnect | SessionUpdate | RigProblem | TxProgress | BusyWarning
                | TxAudioProgress)


# ---------------------------------------------------------------- helpers
def scale_to_peak(x: np.ndarray, level: float) -> np.ndarray:
    """float32 copy of ``x`` scaled so its peak magnitude is ``level`` (zeros stay zeros)."""
    y = np.asarray(x, dtype=np.float64)
    peak = float(np.max(np.abs(y))) if y.size else 0.0
    if peak > 0:
        y = y * (level / peak)
    return y.astype(np.float32)


def save_busy_floor(path: Path | str, floor_db: float | None) -> bool:
    """Persist the busy detector's idle floor; only a finite value is written."""
    try:
        v = float(floor_db)
    except (TypeError, ValueError):
        return False
    if not math.isfinite(v):
        return False
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=path.name, suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump({"busy_floor_db": v}, f)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
    return True


def load_busy_floor(path: Path | str) -> float | None:
    """The persisted floor, or None if missing, unreadable or not finite."""
    try:
        v = float(json.loads(Path(path).read_text(encoding="utf-8"))["busy_floor_db"])
    except (OSError, ValueError, KeyError, TypeError, IndexError):
        return None
    return v if math.isfinite(v) else None


def _state_of(session) -> str:
    st = getattr(session, "state", "")
    return str(getattr(st, "value", st))


def _peer_of(session) -> str:
    return str(getattr(session, "peer", None) or getattr(session, "their_call", "") or "")


@dataclass
class _Over:
    session: object
    tx: Transmit
    kind: str
    messages: list
    state: str = "held"  # held | lead | playing | tail
    audio: np.ndarray | None = None
    deadline: float = 0.0
    segment_checked: bool = False
    held: bool = False  # waited at least one poll at the busy guard
    said: set = field(default_factory=set)
    not_before: float = 0.0  # clock time before which the over is not keyed
    play_t0: float = 0.0  # clock time the audio started playing
    play_len: float = 0.0  # seconds of audio in this over


# ---------------------------------------------------------------- station
class Station:
    def __init__(self, cfg: StationConfig, audio: AudioPort, rig: Rig, clock: Clock,
                 segments: SegmentTable, *, arq: ArqConfig | None = None,
                 rng: random.Random | None = None, busy: BusyDetector | None = None,
                 busy_floor_db: float | None = None):
        self.cfg = cfg
        self.audio = audio
        self.rig = rig
        self.clock = clock
        self.segments = segments
        self.my_call = normalize_callsign(cfg.callsign) if cfg.callsign else ""
        self.arq_cfg = arq if arq is not None else ArqConfig(
            turnaround_s=(cfg.ptt_lead_ms + cfg.ptt_tail_ms) / 1000 + 0.6)
        self._rng = rng if rng is not None else random.Random()
        self._frx = FrameReceiver(cfg.center_hz)
        self.busy_detector = busy if busy is not None else BusyDetector(center_hz=cfg.center_hz)
        if busy_floor_db is not None:
            try:
                f = float(busy_floor_db)
            except (TypeError, ValueError):
                f = math.nan
            if math.isfinite(f):
                self.busy_detector.seed_floor(f)
        self._bcast_rx = TransferReceiver()
        self._bcast_calls: dict[int, str] = {}
        self._bcast_stats: dict[int, tuple[list, list]] = {}
        self._strips = StripAssembler()
        self._strip_stems: dict[tuple[str, int], str] = {}
        self._bcast_progress: dict[int, int] = {}
        self._events: list = []
        self._session = None
        self._role: str | None = None
        self._timers: dict[str, float] = {}
        self._over: _Over | None = None
        self._keyed = False
        self._ptt_stuck = False
        self._mode_next_check = 0.0  # clock time of the next idle rig-mode check
        self._mode_warned: str | None = None  # wrong mode already reported (once per mode)
        self._audio_end = 0.0
        self._mute: list[list] = []  # [start, end or None while keyed]
        self._override_session = None  # session whose overs skip the guards (spec §11)
        self._override_next = False  # armed for the next session the operator starts
        self._busy_override = False  # one busy-checked over of that session skips the busy hold
        self._busy_skip_once = False  # operator: send the next busy-checked over anyway
        # operator: transmit without the segment check. A "not listed" country starts
        # with the check off (the operator acknowledged that in Settings).
        self._ignore_bandplan = cfg.country == "NOT_LISTED"
        self.last_tx_messages: list[ControlMessage] = []
        self._rx_stats: tuple[list, list] = ([], [])
        self._rx_saved = False
        self._recent: dict[tuple[str, int], float] = {}
        self._recent_tids: dict[int, float] = {}
        self._own_hold: list[tuple[float, ImageComplete, int]] = []  # (deliver at, event, tid)
        self._own_prompt_key: tuple | None = None  # the picture last prompted about
        self._own_discarded: set[tuple] = set()  # own-callsign pictures the operator discarded

    # ------------------------------------------------------------ state
    @property
    def session(self):
        """The active session object (ArqSender, ArqReceiver, BroadcastSender) or None."""
        return self._session

    @property
    def role(self) -> str | None:
        return self._role

    @property
    def timers(self) -> dict[str, float]:
        """Running session timers: name -> deadline (clock time)."""
        return dict(self._timers)

    @property
    def keyed(self) -> bool:
        return self._keyed

    @property
    def ptt_stuck(self) -> bool:
        """True while an un-key has failed (the transmitter may still be keyed)."""
        return self._ptt_stuck

    @property
    def transmitting(self) -> bool:
        return self._keyed or (self._over is not None and self._over.state != "held")

    def events(self) -> list:
        out, self._events = self._events, []
        return out

    def busy_floor_db(self) -> float | None:
        """The busy detector's idle floor if it has one (finite), for persisting."""
        f = self.busy_detector.floor_db()
        return f if math.isfinite(f) else None

    def reseed_busy(self) -> None:
        self.busy_detector.reseed()
        self._emit(Log("busy detector: relearning the noise floor from the next 10 s"))

    # ------------------------------------------------------------ commands
    def send_busy_anyway_once(self) -> None:
        """Operator: transmit the next busy-checked over even if the channel reads busy.
        Only that one over; the segment check still applies."""
        self._busy_skip_once = True
        self._emit(Log("the next over is sent even if the channel reads busy"))

    def set_ignore_bandplan(self, on: bool) -> None:
        """Operator: skip the band-plan (segment) check until switched off again."""
        self._ignore_bandplan = bool(on)
        self._emit(Log("band plan check OFF: transmitting without the segment check"
                       if self._ignore_bandplan else "band plan check on"))

    @property
    def ignore_bandplan(self) -> bool:
        """True while the operator's band-plan override is on (the UI reads this so its
        checkbox always matches the station)."""
        return self._ignore_bandplan

    def override_guards_once(self) -> None:
        """Override the guards for one session: the active session if there is
        one, else the next session the operator starts (connect / send_broadcast).

        The segment guard is skipped for every over of that session (spec §11:
        "the user can override per session"). The busy hold is skipped for ONE
        over only (the first busy-checked over it releases): later CONNECT
        retries are still held while the channel is busy. Cleared when the
        session ends; never applies to an incoming call or a later session."""
        self._busy_override = True
        if self._session is not None:
            self._override_session = self._session
            self._override_next = False
            self._emit(Log("segment guard overridden for this session; busy check for the next over"))
        else:
            self._override_next = True
            self._emit(Log("the next session you start skips the segment guard "
                           "(and the busy check for its first over)"))

    def estimate_broadcast_s(self, image_path: str, preset: SizePreset, quality: int,
                             profile: str | None = None) -> float:
        """On-air seconds of the broadcast send_broadcast would start: the same strips,
        headers and frame plan, without transmitting or starting a session. Excludes
        the CW identification and the tail."""
        name = profile or self.cfg.default_profile
        prof = PROFILES.get(str(name).upper())
        if prof is None:
            raise ValueError(f"unknown mode {name!r}")
        call = self.cfg.callsign or "N0CALL"  # the call only shapes the header
        img = prepare_image(load_image(image_path), preset)
        bands = encode_strips(img, quality)
        count = len(bands)
        base = zlib.crc32(b"".join(bands)) & 0xFF
        headers = [strip_header(call, base, i, count, prof.id, img.width, b)
                   for i, b in enumerate(bands)]
        s = BroadcastSender.striped(call, bands, headers, self.cfg.redundancy, cw_id=False)
        return s.n_frames * frame_seconds(prof)

    def send_broadcast(self, image_path: str, preset: SizePreset, quality: int,
                       profile: str | None = None) -> None:
        """Broadcast at ``profile`` (the Send tab's mode), or the configured default."""
        self._require_idle()
        call = self._require_call()
        name = profile or self.cfg.default_profile
        prof = PROFILES.get(str(name).upper())
        if prof is None:
            raise ValueError(f"unknown mode {name!r}")
        img = prepare_image(load_image(image_path), preset)
        # broadcast is sent as horizontal strips so receivers can keep partial pictures
        bands = encode_strips(img, quality)
        count = len(bands)
        base = zlib.crc32(b"".join(bands)) & 0xFF
        headers = [strip_header(call, base, i, count, prof.id, img.width, b)
                   for i, b in enumerate(bands)]
        s = BroadcastSender.striped(call, bands, headers, self.cfg.redundancy, cw_id=True)
        self._emit(SessionUpdate("broadcast", "READY",
                                 f"broadcast {img.width}x{count * 16}, {count} strips, "
                                 f"{sum(len(b) for b in bands)} bytes, "
                                 f"{prof.name}, {s.n_frames} frames"))
        self.start_session(s, "broadcast")

    def connect(self, callsign: str, image_path: str, preset: SizePreset, quality: int,
                family: str = DEFAULT_FAMILY) -> None:
        self._require_idle()
        call = self._require_call()
        their = normalize_callsign(callsign)
        if their == call:
            raise ValueError("cannot connect to your own callsign")
        img = prepare_image(load_image(image_path), preset)
        webp = compress_webp(img, quality)
        sid = self._rng.randrange(256)
        header = ImageHeader(call, their, sid, 0, img.width, img.height, len(webp))
        # ArqSender offers max_profile_id = the top of the operator's family
        # (PSK8 for A, QAM32 for B; default B); the receiver picks the rung
        # from its connect SNR, never above the offer (stage 3 Task 6)
        self.start_session(ArqSender(call, their, sid, webp, header, self.arq_cfg,
                                     family=family), "sender")

    def accept_incoming(self) -> None:
        s = self._session
        if self._role == "receiver" and hasattr(s, "accept"):
            self._run(s, s.accept())
        else:
            self._emit(Log("no incoming call to accept"))

    def decline_incoming(self) -> None:
        if self._own_hold:  # D during the own-callsign prompt discards that picture
            n = len(self._own_hold)
            for _, ev, tid in self._own_hold:
                h = ev.header
                self._own_discarded.add((h.from_call, h.width, h.height, h.strip_count,
                                         (tid - h.strip_index) & 0xFF))
            self._own_hold = []
            self._emit(Log(f"discarded the own-callsign picture ({n} held band(s); its other bands "
                           f"will be dropped too)"))
            return
        s = self._session
        if self._role == "receiver" and hasattr(s, "decline"):
            self._run(s, s.decline())
            self._maybe_end()
        else:
            self._emit(Log("no incoming call to decline"))

    def abort(self) -> None:
        """Stop audio and un-key at once, then hand the session's abort actions on
        (a Disconnect, if the session sends one, goes out from the next poll)."""
        try:
            self.audio.stop()
        except Exception as e:
            self._emit(Log(f"audio stop failed: {e}"))
        self._cut()
        if self._keyed:
            self._unkey()
        s = self._session
        if s is not None:
            try:
                actions = s.abort()
            except Exception as e:
                log.exception("session abort failed")
                self._emit(Log(f"session abort failed ({type(e).__name__}: {e}); "
                               "session dropped"))
                self._drop_session()
                return
            self._run(s, actions)
            self._maybe_end()

    def start_session(self, session, role: str) -> None:
        """Run an already-built sans-IO session (``role``: sender, receiver or
        broadcast). connect(), send_broadcast() and incoming CONNECTs use this.
        If ``session.start()`` raises, the station stays idle."""
        self._require_idle()
        actions = session.start()
        self._session, self._role = session, role
        self._override_session = None
        if self._override_next and role in ("sender", "broadcast"):
            self._override_next = False  # armed by the operator for this session
            self._override_session = session
        else:
            self._busy_override = self._override_next  # kept only while still armed
        self._timers = {}
        self._rx_stats = ([], [])
        self._rx_saved = False
        self._run(session, actions)
        self._maybe_end()

    def close(self) -> None:
        """Stop audio and make sure the transmitter is un-keyed (e.g. at exit)."""
        self._fail_safe()

    def poll(self) -> None:
        try:
            self._poll()
        except Exception as e:
            log.exception("station poll failed")
            self._emit(Log(f"internal error: {type(e).__name__}: {e}"))
            self._fail_safe(f"{type(e).__name__}: {e}")
        except BaseException:
            self._fail_safe()
            raise

    # ------------------------------------------------------------ internals
    def _emit(self, ev) -> None:
        self._events.append(ev)

    def _require_idle(self) -> None:
        if self._session is not None:
            raise RuntimeError("a session is already active")

    def _require_call(self) -> str:
        if not self.my_call:
            raise ValueError("set your callsign first")
        return self.my_call

    def _poll(self) -> None:
        if self._ptt_stuck:
            self._unkey()
        self._receive()
        self._watch_mode()
        self._flush_own_hold()
        self._run_timers()
        self._service_tx()
        self._maybe_end()
        self._prune()

    def _fail_safe(self, error: str | None = None) -> None:
        """Stop the audio and un-key. With ``error`` (an exception inside poll()),
        an over that was dropped also ends its session locally, as a block does:
        the session would otherwise wait for an on_tx_done that never comes."""
        ov, self._over = self._over, None
        try:
            self.audio.stop()
        except BaseException:
            pass
        if self._keyed or self._ptt_stuck:
            self._unkey()
        if error is not None and ov is not None and ov.session is self._session:
            try:
                self._end_locally(ov.session, f"transmit failed: {error}")
            except Exception as e:  # never let the fault path raise
                log.exception("could not end the session after a fault")
                self._emit(Log(f"could not end the session after a fault: {e}"))
                self._drop_session()

    def _end_locally(self, s, reason: str) -> None:
        """End session ``s`` without transmitting: Blocked(reason), its abort()
        actions with every Transmit discarded, and a SessionUpdate. If abort()
        raises or leaves it running, the session is dropped anyway."""
        self._emit(Blocked(reason))
        if s is not self._session:
            return
        try:
            actions = s.abort()
        except Exception as e:
            log.exception("session abort failed")
            self._emit(Log(f"session abort failed ({type(e).__name__}: {e}); session dropped"))
            actions = None
        if actions is not None:
            self._run(s, actions, allow_tx=False)
        self._emit(SessionUpdate(self._role or "?", _state_of(s) if actions is not None
                                 else "FAILED", f"blocked: {reason}"))
        if self._over is not None and self._over.session is s:
            self._over = None
        if _state_of(s) in _TERMINAL:
            self._maybe_end()
        else:
            self._drop_session()

    def _drop_session(self) -> None:
        """Forget the active session at once (it could not be ended normally)."""
        s = self._session
        if s is None:
            return
        if self._over is not None and self._over.session is s:
            self._cut()
        if self._role == "receiver":
            self._finish_receiver(s)
        self._session, self._role = None, None
        self._override_session = None
        self._busy_override = self._override_next
        self._timers = {}

    # -- PTT
    def _unkey(self) -> bool:
        try:
            release_ptt(self.rig)
        except Exception as e:
            if not self._ptt_stuck:
                self._emit(RigProblem(f"could not un-key the transmitter: {e}"))
            self._ptt_stuck = True
            return False
        if self._ptt_stuck:
            self._emit(Log("transmitter un-keyed"))
        self._ptt_stuck = False
        self._keyed = False
        now = self.clock.now()
        tail = self.cfg.ptt_tail_ms / 1000
        end = max(now + RX_DISCARD_AFTER_S, self._audio_end + tail + RX_DISCARD_AFTER_S)
        for m in self._mute:
            if m[1] is None:
                m[1] = end
        return True

    def _cut(self) -> None:
        """Stop the current over at once (superseded or aborted)."""
        ov, self._over = self._over, None
        if ov is None or ov.state == "held":
            return
        if ov.state == "playing":
            try:
                self.audio.stop()
            except Exception as e:
                self._emit(Log(f"audio stop failed: {e}"))
        if ov.state != "tail":
            self._audio_end = self.clock.now()
        self._unkey()

    # -- receive
    def _muted(self, n: int) -> np.ndarray:
        now = self.clock.now()
        t = now - np.arange(n - 1, -1, -1) / FS  # the last sample was captured "now"
        mask = np.zeros(n, dtype=bool)
        for start, end in self._mute:
            m = t >= start - _EPS
            if end is not None:
                m &= t < end
            mask |= m
        return mask

    def _receive(self) -> None:
        try:
            x = np.asarray(self.audio.read(), dtype=np.float32).ravel()
        except Exception as e:
            self._emit(Log(f"audio input error: {e}"))
            return
        if not x.size:
            return
        try:
            mask = self._muted(x.size)
            if mask.any():
                free = x[~mask]
                x = np.where(mask, np.float32(0), x).astype(np.float32)
            else:
                free = x
            if free.size:
                self.busy_detector.feed(free)
            frames = self._frx.feed(x)
        except Exception as e:
            log.exception("receive path failed")
            self._emit(Log(f"receive error: {type(e).__name__}: {e}"))
            return
        for fr in frames:
            self._emit(FrameSeen(float(fr.snr_db), fr.cells, fr.profile.name))
            try:
                self._route(fr)
            except Exception as e:
                log.exception("could not handle a received frame")
                self._emit(Log(f"could not handle a received frame: {type(e).__name__}: {e}"))

    def _route(self, fr: DecodedFrame) -> None:
        if getattr(getattr(fr, "profile", None), "id", None) not in PROFILE_BY_ID:
            return
        tids: set[int] = set()
        controls: list[ControlMessage] = []
        for raw in fr.payloads:
            pkt = unpack_packet(bytes(raw)) if raw else None
            if pkt is None:
                continue
            if pkt.ptype in _PICTURE:
                tids.add(pkt.transfer_id)
            else:
                msg = from_packet(pkt)
                if msg is not None and msg.from_call != self.my_call:
                    controls.append(msg)
        s = self._session
        if tids:
            if self._role == "receiver" and getattr(s, "session_id", None) in tids:
                self._track(self._rx_stats, fr)
                self._run(s, s.on_data_frame(fr))
                self._check_rx_outputs()
            else:
                self._broadcast_frame(fr, tids)
        for msg in controls:
            self._route_control(msg, fr.snr_db)

    def _route_control(self, msg: ControlMessage, snr_db: float) -> None:
        s = self._session
        if s is None:
            if (isinstance(msg, Connect) and self.my_call and msg.to_call == self.my_call
                    and (msg.from_call, msg.session_id) not in self._recent):
                self._incoming(msg, snr_db)
            return
        if self._role in ("sender", "receiver"):
            self._run(s, s.on_control(msg, snr_db))
            if self._role == "receiver":
                self._check_rx_outputs()

    def _incoming(self, msg: Connect, snr_db: float) -> None:
        try:
            r = ArqReceiver(self.my_call, msg, snr_db, auto_accept=self.cfg.auto_accept,
                            cfg=self.arq_cfg)
        except ValueError as e:
            self._emit(Log(f"ignored a CONNECT: {e}"))
            return
        self._emit(IncomingConnect(r.peer))
        self.start_session(r, "receiver")

    @staticmethod
    def _track(stats: tuple[list, list], fr: DecodedFrame) -> None:
        for lst, v in zip(stats, (fr.snr_db, fr.freq_offset_hz)):
            if isinstance(v, (int, float)) and math.isfinite(v):
                lst.append(float(v))

    def _broadcast_frame(self, fr: DecodedFrame, tids: set[int]) -> None:
        tids = {t for t in tids if t not in self._recent_tids}  # late frames of a finished session
        if not tids:
            return
        for t in tids:
            self._track(self._bcast_stats.setdefault(t, ([], [])), fr)
        for ev in self._bcast_rx.add_frame(fr):
            if isinstance(ev, HeaderReceived):
                self._bcast_calls[ev.header.transfer_id] = ev.header.from_call
                continue
            tid = ev.transfer_id
            call = self._bcast_calls.get(tid, "")
            if isinstance(ev, ImageComplete):
                call = ev.header.from_call
            if not call:
                continue
            if call == self.my_call:
                # our own callsign: hold a finished picture so the operator can
                # discard it (D) before it is saved; progress is not shown
                if isinstance(ev, ImageComplete):
                    self._hold_own(ev, tid)
                continue
            if isinstance(ev, TransferProgress):
                if self._bcast_progress.get(tid) != ev.received:
                    self._bcast_progress[tid] = ev.received
                    self._emit(RxProgress(call, ev.received, ev.k))
            elif isinstance(ev, ImageComplete):
                self._complete_broadcast(ev, tid)

    def _complete_broadcast(self, ev: ImageComplete, tid: int) -> None:
        self._bcast_progress.pop(tid, None)
        stats = self._bcast_stats.pop(tid, ([], []))
        if ev.header.strip_count:
            self._save_strip(ev, stats)
        else:
            self._save(replace(ev.header, transfer_id=tid), bytes(ev.webp), stats)

    def _hold_own(self, ev: ImageComplete, tid: int) -> None:
        h = ev.header
        key = (h.from_call, h.width, h.height, h.strip_count, (tid - h.strip_index) & 0xFF)
        if key in self._own_discarded:  # the operator discarded this picture: drop its bands
            self._bcast_stats.pop(tid, None)
            self._bcast_progress.pop(tid, None)
            return
        if key != self._own_prompt_key:  # one prompt per picture, not per band
            self._own_prompt_key = key
            self._emit(Log(f"picture from our own callsign {self.my_call} received: is this "
                           f"intentional? press D within {OWN_HOLD_S:g} s to discard it; "
                           f"otherwise it is kept"))
        self._own_hold.append((self.clock.now() + OWN_HOLD_S, ev, tid))

    def _flush_own_hold(self) -> None:
        """Keep the held pictures whose time is up (the operator did not discard them)."""
        if not self._own_hold:
            return
        now = self.clock.now()
        due = [h for h in self._own_hold if h[0] <= now + _EPS]
        if not due:
            return
        self._own_hold = [h for h in self._own_hold if h[0] > now + _EPS]
        self._emit(Log(f"own-callsign picture kept ({len(due)} band(s), no answer)"))
        for _, ev, tid in due:
            self._complete_broadcast(ev, tid)

    def _save_strip(self, ev: ImageComplete, stats: tuple[list, list]) -> None:
        """Keep one band and emit the picture so far (missing bands are black)."""
        h = ev.header
        pic = self._strips.add(h, bytes(ev.webp))
        if pic is None:
            self._emit(Log(f"band {h.strip_index + 1}/{h.strip_count} from {h.from_call} rejected"))
            return
        key = (pic.from_call, pic.base_tid)
        if key not in self._strip_stems:
            self._strip_stems[key] = free_stem(Path(self.cfg.rx_dir),
                                               picture_stem(pic.from_call, pic.base_tid))
        snrs, offs = stats
        try:
            path = save_strip_picture(
                Path(self.cfg.rx_dir), pic, self._strip_stems[key], h.strip_index,
                bytes(ev.webp),
                mean_snr_db=float(np.mean(snrs)) if snrs else None,
                freq_offset_hz=float(np.mean(offs)) if offs else None,
                freq_hz=self._read_freq())
        except Exception as e:
            log.exception("could not save a received band")
            self._emit(Log(f"could not save band from {pic.from_call}: {type(e).__name__}: {e}"))
            return
        self._emit(RxImage(pic.from_call, replace(h, transfer_id=pic.base_tid),
                           bytes(ev.webp), path))
        if pic.complete:
            self._emit(Log(f"all {pic.count} bands received from {pic.from_call}"))

    def _check_rx_outputs(self) -> None:
        s = self._session
        if self._role != "receiver" or not isinstance(s, ArqReceiver):
            return
        h = s.header
        if s.image is not None and not self._rx_saved and h is not None:
            # retried on the next frame/message if saving fails; the last
            # chance is when the session ends (_finish_receiver)
            self._rx_saved = self._save(h, s.image, self._rx_stats, report_failure=False)

    def _finish_receiver(self, s) -> None:
        """A receive session is ending: remember its ids, and report a picture
        that could not be saved so far (RxImage with path None if it fails again)."""
        sid = getattr(s, "session_id", None)
        until = self.clock.now() + RECENT_S
        self._recent[(_peer_of(s), sid)] = until
        self._recent_tids[sid] = until
        if isinstance(s, ArqReceiver) and s.image is not None and not self._rx_saved:
            h = s.header
            if h is not None:
                self._rx_saved = True
                self._save(h, s.image, self._rx_stats, report_failure=True)

    def _save(self, header: ImageHeader, webp: bytes, stats: tuple[list, list],
              report_failure: bool = True) -> bool:
        """Save and emit RxImage; True if saved. On a failure an error is logged
        and, with ``report_failure``, RxImage is still emitted with path None."""
        snrs, offs = stats
        try:
            png, ok = save_received_picture(
                Path(self.cfg.rx_dir), header, webp,
                mean_snr_db=float(np.mean(snrs)) if snrs else None,
                freq_offset_hz=float(np.mean(offs)) if offs else None,
                freq_hz=self._read_freq())
        except Exception as e:
            log.exception("could not save a received picture")
            self._emit(Log(f"could not save the picture from {header.from_call}: "
                           f"{type(e).__name__}: {e}"))
            if report_failure:
                self._emit(RxImage(header.from_call, header, webp, None))
            return False
        path = png if ok else png.with_suffix(".webp")
        if not ok:
            self._emit(Log(f"picture from {header.from_call} would not decode; "
                           f"raw data kept in {path.name}"))
        self._emit(RxImage(header.from_call, header, webp, path))
        return True

    # -- rig queries
    def _read_freq(self) -> float | None:
        try:
            f = self.rig.get_freq()
        except Exception as e:
            self._emit(RigProblem(f"could not read the frequency: {e}"))
            return None
        try:
            f = float(f) if f is not None else None
        except (TypeError, ValueError):
            return None
        return f if f is not None and math.isfinite(f) else None

    def _segment_check(self) -> GuardResult:
        """The segment guard for the next over. A rig with no frequency readout
        (VOX, serial PTT: get_freq() returns None) only warns. A readout that
        FAILS (a CAT error or a value that is not a frequency) blocks when the
        table is verified, since the guard cannot be applied (final review)."""
        try:
            raw = self.rig.get_freq()
        except Exception as e:
            self._emit(RigProblem(f"could not read the frequency: {e}"))
            return self._freq_unreadable(str(e))
        freq = None
        if raw is not None:
            try:
                freq = float(raw)
            except (TypeError, ValueError):
                freq = math.nan
            if not math.isfinite(freq):
                return self._freq_unreadable(f"bad frequency {raw!r}")
        sideband = "USB"
        if freq is not None:
            try:
                mode = self.rig.get_mode()
            except Exception as e:
                self._emit(RigProblem(f"could not read the mode: {e}"))
                mode = None
            sideband = sideband_of(mode)
        return check_segment(self.segments, freq, sideband, self.cfg.center_hz)

    def _mode_block_reason(self) -> str | None:
        """Why the rig's mode stops the next over (None: USB/LSB, a data-sideband mode,
        or a rig with no mode readout). Applies even with the band-plan override: the
        radio cannot send the signal in CW, AM, FM or DMR."""
        try:
            mode = self.rig.get_mode()
        except Exception as e:
            self._emit(RigProblem(f"could not read the mode: {e}"))
            return f"could not read the radio's mode ({e}); not transmitting"
        if is_sideband_mode(mode) is False:
            return f"the radio is in {mode} mode: {MODE_HINT}; not transmitting"
        return None

    def _watch_mode(self) -> None:
        """While not transmitting, check the rig mode every MODE_POLL_S and warn once
        per wrong mode, so a radio left in CW, FM or DMR is noticed while receiving."""
        if self.transmitting:
            return
        now = self.clock.now()
        if now < self._mode_next_check:
            return
        self._mode_next_check = now + MODE_POLL_S
        try:
            mode = self.rig.get_mode()
        except Exception:
            return  # a CAT hiccup: the TX guard reports read failures when it matters
        if is_sideband_mode(mode) is False:
            if mode != self._mode_warned:
                self._mode_warned = mode
                self._emit(RigProblem(f"the radio is in {mode} mode: {MODE_HINT}. "
                                      "HF_DSSTV cannot receive or transmit in this mode."))
        elif self._mode_warned is not None:
            self._mode_warned = None
            self._emit(Log(f"radio mode is now {mode}: OK"))

    def _freq_unreadable(self, why: str) -> GuardResult:
        if self.segments.verified:
            return GuardResult(False, f"{FREQ_READ_FAILED} ({why}); not transmitting")
        return check_segment(self.segments, None, "USB", self.cfg.center_hz)

    # -- sessions
    def _run(self, session, actions, allow_tx: bool = True) -> None:
        q = deque(actions or [])
        n = 0
        while q:
            n += 1
            if n > 10000:
                self._emit(Log("too many session actions in one step; dropped the rest"))
                return
            a = q.popleft()
            if isinstance(a, Transmit):
                if allow_tx:
                    self._queue_tx(session, a, q)
            elif isinstance(a, SetTimer):
                if session is self._session:
                    self._timers[a.name] = self.clock.now() + float(a.delay_s)
            elif isinstance(a, CancelTimer):
                if session is self._session:
                    self._timers.pop(a.name, None)
            elif isinstance(a, Notify):
                self._notify(session, a.event)

    def _notify(self, session, ev) -> None:
        role = self._role if session is self._session else "?"
        peer = _peer_of(session)
        if isinstance(ev, StateChanged):
            self._emit(SessionUpdate(role, ev.state, ev.detail))
        elif isinstance(ev, Progress):
            if role == "receiver":
                self._emit(RxProgress(peer, ev.received, ev.needed))
            else:
                self._emit(TxProgress(peer, ev.received, ev.needed))
        elif isinstance(ev, Completed):
            if role == "receiver":
                self._check_rx_outputs()
            elif role == "sender":
                self._emit(Log(f"picture delivered to {peer}"))
            else:
                self._emit(Log("broadcast sent"))
        elif isinstance(ev, Failed):
            self._emit(Log(f"{role} session ended: {ev.reason}"))

    def _run_timers(self) -> None:
        for _ in range(1000):
            s = self._session
            if s is None or not self._timers:
                return
            name, due = min(self._timers.items(), key=lambda kv: kv[1])
            if due > self.clock.now() + _EPS:
                return
            del self._timers[name]
            self._run(s, s.on_timer(name))

    def _maybe_end(self) -> None:
        s = self._session
        if s is None or _state_of(s) not in _TERMINAL:
            return
        if self._over is not None and self._over.session is s:
            return  # its final over is still to go out
        if self._role == "receiver":
            self._finish_receiver(s)
        self._session, self._role = None, None
        self._override_session = None
        self._busy_override = self._override_next
        self._timers = {}

    def _prune(self) -> None:
        now = self.clock.now()
        self._mute = [m for m in self._mute if m[1] is None or m[1] > now - 60.0]
        self._recent = {k: v for k, v in self._recent.items() if v > now}
        self._recent_tids = {k: v for k, v in self._recent_tids.items() if v > now}

    # -- transmit
    def _queue_tx(self, session, tx: Transmit, q: deque) -> None:
        if self._over is not None:
            self._cut()  # a new Transmit supersedes the current over
        if not tx.frames and not (tx.cw_id and self.cfg.cw_id):
            q.extend(session.on_tx_done(tx.tx_id) or [])  # nothing to send
            return
        self._over = _Over(session, tx, self._kind(tx), self._messages(tx))
        if not tx.frames:
            # CW-only over: never key over the peer's own CW ID (final review I1)
            self._over.not_before = self.clock.now() + self._peer_cw_window(session)

    def _peer_cw_window(self, session) -> float:
        """Seconds from now until the peer's CW ID (if it sends one) has ended."""
        wpm = min(float(self.cfg.cw_wpm), CW_PEER_WPM)
        try:
            cw = cw_id_seconds(_peer_of(session), wpm)
        except ValueError:
            cw = CW_REPLY_FALLBACK_S
        return CW_GAP_S + cw + CW_REPLY_MARGIN_S

    def _messages(self, tx: Transmit) -> list[ControlMessage]:
        out = []
        for _, _, pkts in tx.frames:
            for raw in pkts:
                pkt = unpack_packet(bytes(raw))
                if pkt is not None and pkt.ptype not in _PICTURE:
                    msg = from_packet(pkt)
                    if msg is not None:
                        out.append(msg)
        return out

    def _kind(self, tx: Transmit) -> str:
        if self._role == "broadcast":
            return "broadcast"
        if any(fc != FrameClass.CONTROL for _, fc, _ in tx.frames):
            return "data"
        for msg in self._messages(tx):
            return type(msg).__name__.lower()
        return "cw"

    def _service_tx(self) -> None:
        for _ in range(16):
            ov = self._over
            if ov is None or self._ptt_stuck:
                return
            now = self.clock.now()
            if ov.state == "held":
                if getattr(ov.session, "pending_tx_id", ov.tx.tx_id) != ov.tx.tx_id:
                    # the session gave up on it while it was held (e.g. its transfer
                    # timer ran out during a busy hold): never send it
                    self._over = None
                    self._emit(Log(f"dropped a held {ov.kind} over the session no longer needs"))
                    return
                if now < ov.not_before - _EPS:
                    return
                if not ov.tx.frames and not self._cw_clear(ov, now):
                    return
                if not self._guards(ov) or not self._key(ov):
                    return
            elif ov.state == "lead":
                if now < ov.deadline - _EPS:
                    return
                self.audio.play(ov.audio)
                ov.state = "playing"
                ov.play_t0 = now
                ov.play_len = ov.audio.size / FS
                self.last_tx_messages = list(ov.messages)
                self._emit(TxStarted(ov.kind))
            elif ov.state == "playing":
                if self.audio.is_playing():
                    self._emit(TxAudioProgress(min(now - ov.play_t0, ov.play_len), ov.play_len))
                    return
                self._audio_end = now
                ov.state = "tail"
                ov.deadline = now + self.cfg.ptt_tail_ms / 1000
            else:  # tail
                if now < ov.deadline - _EPS:
                    return
                self._over = None
                self._unkey()
                self._emit(TxFinished())
                self._run(ov.session, ov.session.on_tx_done(ov.tx.tx_id))

    def _cw_clear(self, ov: _Over, now: float) -> bool:
        """A CW-only over, past its wait: True once the channel reads clear. Held
        for at most CW_CLEAR_CAP_S; then the CW ID is skipped (logged) and the
        session gets its on_tx_done, so a terminal session never hangs."""
        d = self.busy_detector
        if d.ready() and not d.is_busy():
            return True
        if now >= ov.not_before + CW_CLEAR_CAP_S - _EPS:
            self._over = None
            self._emit(Log(f"CW ID skipped: the channel did not clear within "
                           f"{CW_CLEAR_CAP_S:g} s"))
            self._run(ov.session, ov.session.on_tx_done(ov.tx.tx_id))
        return False

    def _guards(self, ov: _Over) -> bool:
        # segment override: every over of the overridden session (spec §11);
        # busy override: only the first busy-checked over it releases
        seg_override = self._override_session is not None and ov.session is self._override_session
        busy_override = (seg_override and self._busy_override) or self._busy_skip_once
        if not ov.segment_checked:
            ov.segment_checked = True
            reason = self._mode_block_reason()
            if reason:
                self._block(ov, reason)
                return False
            if not seg_override and not self._ignore_bandplan:
                res = self._segment_check()
                if not res.ok:
                    self._block(ov, res.reason)
                    return False
                if res.reason.startswith(UNVERIFIED_PREFIX) or res.reason == NO_READOUT:
                    self._emit(Log(f"warning: {res.reason}"))
        if ov.tx.needs_busy_check and busy_override:
            self._busy_override = False  # used up by this over
            self._busy_skip_once = False
            self._emit(Log(f"busy check skipped for this {ov.kind} over (operator override)"))
        elif ov.tx.needs_busy_check:
            d = self.busy_detector
            if not d.ready():
                if "listening" not in ov.said:
                    ov.said.add("listening")
                    self._update(ov, "listening to the channel before transmitting")
                ov.held = True
                return False
            if d.is_busy():
                if "busy" not in ov.said:
                    ov.said.add("busy")
                    self._emit(Blocked("channel busy"))
                    self._update(ov, "waiting for a clear channel")
                if d.busy_for_s() > self.cfg.busy_warn_s and "warned" not in ov.said:
                    ov.said.add("warned")
                    self._emit(BusyWarning(d.busy_for_s()))
                    self._emit(Log(f"channel busy for {d.busy_for_s():.0f} s; if the band noise "
                                   "has risen, reseed the busy detector (reseed_busy)"))
                ov.held = True
                return False
        if ov.held:
            # the operator may have changed the mode while it was held
            reason = self._mode_block_reason()
            if reason:
                self._block(ov, reason)
                return False
        if ov.held and not seg_override and not self._ignore_bandplan:
            # held for at least one poll (busy or not ready): the operator may
            # have retuned meanwhile, so check the segment again right before keying
            res = self._segment_check()
            if not res.ok:
                self._block(ov, res.reason)
                return False
        if seg_override:
            self._emit(Log(f"segment guard overridden for this {ov.kind} over"))
        return True

    def _update(self, ov: _Over, detail: str) -> None:
        peer = _peer_of(ov.session)
        if self._role == "sender" and peer:
            detail += f" (calling {peer})"
        self._emit(SessionUpdate(self._role or "?", _state_of(ov.session), detail))

    def _block(self, ov: _Over, reason: str) -> None:
        """A guard (or the rig) stopped this over: nothing is sent and the
        session ends locally without transmitting."""
        if self._over is ov:
            self._over = None
        if self._role == "receiver":
            self._emit(Log(f"automatic reply not sent: {reason}"))
        self._end_locally(ov.session, reason)

    def _build_audio(self, tx: Transmit) -> np.ndarray:
        level = min(1.0, max(1e-6, float(self.cfg.tx_level)))
        parts: list[np.ndarray] = []
        if tx.frames:
            x = np.concatenate([build_frame(p, fc, list(pk), self.cfg.center_hz)
                                for p, fc, pk in tx.frames])
            parts.append(scale_to_peak(x, level))
        if tx.cw_id and self.cfg.cw_id:
            try:
                cw = cw_id_audio(self.my_call, self.cfg.cw_wpm, tone_hz=self.cfg.center_hz,
                                 level=level)
            except ValueError as e:
                self._emit(Log(f"CW ID skipped: {e}"))
            else:
                if parts:
                    parts.append(np.zeros(int(CW_GAP_S * FS), dtype=np.float32))
                parts.append(scale_to_peak(cw, level))
        if not parts:
            return np.zeros(0, dtype=np.float32)
        return np.concatenate(parts).astype(np.float32)

    def _key(self, ov: _Over) -> bool:
        try:
            ov.audio = self._build_audio(ov.tx)
        except Exception as e:
            log.exception("could not build an over")
            self._block(ov, f"could not build the audio: {type(e).__name__}: {e}")
            return False
        if not ov.audio.size:
            self._over = None
            self._run(ov.session, ov.session.on_tx_done(ov.tx.tx_id))
            return False
        now = self.clock.now()
        self._keyed = True  # set first: any failure from here on un-keys
        self._audio_end = now
        self._mute.append([now, None])
        try:
            self.rig.ptt(True)
        except Exception as e:
            self._emit(RigProblem(f"could not key the transmitter: {e}"))
            self._unkey()
            self._block(ov, f"could not key the transmitter: {e}")
            return False
        ov.state = "lead"
        ov.deadline = now + self.cfg.ptt_lead_ms / 1000
        return True
