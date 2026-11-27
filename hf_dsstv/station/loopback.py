"""Two-station loopback: run a whole connected (ARQ) or broadcast transfer offline.

Two ``Station`` engines (VoxRig, MemoryAudio) share one ManualClock that is
advanced in ``step_s`` steps. In each step every station's input gets:

- its own continuous AWGN stream, gaps included, at
  sigma = sqrt(P_ref / 10**(snr_db/10) * 4000/2500), where P_ref is the mean
  power of a reference data frame scaled exactly as the engine scales TX
  (peak = tx_level), Ruling R25;
- the other station's played audio after the channel simulator, run per over as
  ``simulate(over, snr_db=300, channel, freq_hz, ppm, seed=seed + over_index)``
  so it adds fading/offset/drift but effectively no noise of its own.

A station never hears its own over (and the engine mutes its receiver while it
transmits anyway), so the link is half-duplex. Overs are numbered globally in
start order (0-based, both stations); ``drop(over_index, from_call, messages)``
can blank a whole over for the peer (Ruling R9). With ``save_dir`` each over is
written as ``over_<NN>_<CALL>.wav``: the audio as played (before the channel),
with 0.5 s of silence each side, at 48 kHz (Ruling R26), so the Plan 1 ``rx``
command can decode it unchanged.

Everything is seeded: the same arguments give the same run.
"""
from __future__ import annotations

import math
import random
import tempfile
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path

import numpy as np

from hf_dsstv.audio.resample import from_modem_rate
from hf_dsstv.audio.wav import write_audio
from hf_dsstv.link.control import ControlMessage
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.frames import build_frame
from hf_dsstv.modem.params import FS, PROFILES
from hf_dsstv.picture.compress import SizePreset, compress_webp, load_image, prepare_image
from hf_dsstv.picture.strips import encode_strips
from hf_dsstv.rig.vox import VoxRig
from hf_dsstv.sim.channel import simulate
from hf_dsstv.station.config import StationConfig
from hf_dsstv.station.engine import IncomingConnect, RxImage, SessionUpdate, Station, scale_to_peak
from hf_dsstv.station.ports import ManualClock, MemoryAudio
from hf_dsstv.station.segments import SegmentTable

OUT_RATE = 48000
SAVE_SILENCE_S = 0.5
CHANNEL_SNR_DB = 300.0  # simulate() only adds channel effects; the harness adds the noise
WARMUP_S = 10.5  # BusyDetector.ready() needs 10 s of audio before a busy-checked over
BROADCAST_GRACE_S = 15.0  # after the broadcast ends, time for the listener's last decodes

DropHook = Callable[[int, str, list], bool]
EventHook = Callable[[float, str, object], None]


@dataclass(frozen=True)
class HarnessNote:
    """A harness message (e.g. an over dropped by the drop hook) for ``on_event``."""
    msg: str


@dataclass
class OverRecord:
    index: int  # global, 0-based, in start order
    call: str
    start_s: float  # virtual time since the command
    duration_s: float  # as played (a cut over is shorter)
    messages: list[ControlMessage]
    dropped: bool


@dataclass
class LoopbackResult:
    success: bool
    airtime_s: float  # total on-air time, both stations
    elapsed_s: float  # command -> end of the transfer (see run_loopback)
    overs: list[Path]  # saved over files (empty without save_dir)
    a_events: list  # (virtual time since the command, event) from station A
    b_events: list
    failure: str | None
    over_log: list[OverRecord] = field(default_factory=list)
    # pairs of overs from both stations whose audio spans overlap on air (PTT lead
    # and tail are not counted: with VOX and MemoryAudio only the audio is on air)
    collisions: int = 0
    profile: str | None = None  # connected mode: the profile the transfer used
    transfer_timeout_s: float | None = None  # connected mode: the sender's effective timeout


@dataclass
class _Side:
    call: str
    station: Station
    audio: MemoryAudio
    noise: np.random.Generator
    events: list = field(default_factory=list)


@dataclass
class _Live:
    rec: OverRecord
    src: _Side
    played_idx: int
    start_sample: int
    rx: np.ndarray  # the over after the channel (full length as first played)


def reference_power(tx_level: float, center_hz: float) -> float:
    """Mean power of a STANDARD data frame scaled as the engine scales TX."""
    prof = PROFILES["STANDARD"]
    rng = np.random.default_rng(12345)
    pkts = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
            for _ in range(prof.codewords_per_frame)]
    x = scale_to_peak(build_frame(prof, FrameClass.DATA, pkts, center_hz), tx_level)
    return float(np.mean(np.asarray(x, dtype=np.float64) ** 2))


def noise_sigma(snr_db: float, tx_level: float, center_hz: float) -> float:
    """Noise sigma (flat 0..4 kHz) giving ``snr_db`` in 2500 Hz for a full-level over."""
    return math.sqrt(reference_power(tx_level, center_hz) / 10 ** (snr_db / 10) * 4000 / 2500)


def _safe_call(call: str) -> str:
    return call.replace("/", "-")


def run_loopback(image_path, *, mode: str = "connect", caller: str = "ZL1AAA",
                 callee: str = "ZL2BBB", snr_db: float = 15.0, channel: str = "good",
                 freq_hz: float = 0.0, ppm: float = 0.0, seed: int = 0,
                 preset: SizePreset = SizePreset.QVGA, quality: int = 60,
                 auto_accept: bool = True, save_dir: Path | None = None,
                 drop: DropHook | None = None, step_s: float = 0.1, max_s: float = 900.0,
                 ask_delay_s: float = 2.0, on_event: EventHook | None = None,
                 cw_id: bool = False) -> LoopbackResult:
    """Run caller -> callee over the simulated channel and report what happened.

    ``mode="connect"``: the caller connects and sends the picture; success means
    the caller ended DONE and the callee holds a byte-identical picture.
    ``elapsed_s`` is the command to the caller's session end (its final over's
    tail). ``mode="broadcast"``: the caller broadcasts; success means the callee
    (listening) decoded the picture, and ``elapsed_s`` is when it did (or the
    broadcast's end on a failure).

    Both stations first listen for ``WARMUP_S`` of noise (the busy detector must
    be ready before a busy-checked over); that is not counted in ``elapsed_s``.
    With ``auto_accept=False`` the callee's operator accepts ``ask_delay_s``
    after the incoming call is shown. ``max_s`` bounds the virtual time after
    the command; the run then fails "timed out". ``cw_id`` turns on both
    stations' CW ID (StationConfig.cw_id).
    """
    if mode not in ("connect", "broadcast"):
        raise ValueError(f"unknown mode {mode!r}")
    if not step_s > 0:
        raise ValueError("step_s must be positive")
    simulate(np.zeros(16), CHANNEL_SNR_DB, channel)  # validates the channel name early
    image_path = Path(image_path)
    sent_webp = compress_webp(prepare_image(load_image(image_path), preset), quality)
    tmp = None
    if save_dir is not None:
        save_dir = Path(save_dir)
        save_dir.mkdir(parents=True, exist_ok=True)
        rx_root = save_dir
    else:
        tmp = tempfile.TemporaryDirectory(prefix="hf_dsstv_loopback_")
        rx_root = Path(tmp.name)
    try:
        return _run(image_path, sent_webp, mode, caller, callee, snr_db, channel, freq_hz, ppm,
                    seed, preset, quality, auto_accept, save_dir, rx_root, drop, step_s, max_s,
                    ask_delay_s, on_event, cw_id)
    finally:
        if tmp is not None:
            tmp.cleanup()


def _run(image_path, sent_webp, mode, caller, callee, snr_db, channel, freq_hz, ppm, seed,
         preset, quality, auto_accept, save_dir, rx_root, drop, step_s, max_s, ask_delay_s,
         on_event, cw_id=False) -> LoopbackResult:
    clock = ManualClock()
    segments = SegmentTable([], "loopback", verified=False)
    sides: list[_Side] = []
    for k, call in enumerate((caller, callee)):
        cfg = StationConfig(callsign=call, auto_accept=auto_accept, cw_id=cw_id,
                            rx_dir=str(rx_root / f"rx_{_safe_call(call)}"))
        audio = MemoryAudio(clock)
        st = Station(cfg, audio, VoxRig(), clock, segments, rng=random.Random(seed * 2 + k))
        sides.append(_Side(st.my_call, st, audio, np.random.default_rng([seed, 1000 + k])))
    a, b = sides
    sigma = noise_sigma(snr_db, a.station.cfg.tx_level, a.station.cfg.center_hz)
    peer = {id(a): b, id(b): a}
    live: list[_Live] = []  # every over, for durations and saving
    active: list[_Live] = []  # overs still (or not yet fully) on air, for mixing
    log: list[OverRecord] = []
    played_seen = {id(a): 0, id(b): 0}
    t_cmd = [0.0]
    accept_at: list[float] = []
    profile: list[str | None] = [None]
    timeout: list[float | None] = [None]

    def rel() -> float:
        return clock.now() - t_cmd[0]

    def note(side: _Side, ev) -> None:
        side.events.append((rel(), ev))
        if on_event is not None:
            on_event(rel(), side.call, ev)

    def step() -> None:
        t0 = clock.now()
        clock.advance(step_s)
        s0, s1 = int(round(t0 * FS)), int(round(clock.now() * FS))
        n = s1 - s0
        for side in sides:
            x = side.noise.standard_normal(n) * sigma
            for lv in active:
                if lv.src is side or lv.rec.dropped:
                    continue
                cur = lv.src.audio.played[lv.played_idx][1].size  # shorter if the over was cut
                lo, hi = max(s0, lv.start_sample), min(s1, lv.start_sample + cur)
                if lo < hi:
                    x[lo - s0:hi - s0] += lv.rx[lo - lv.start_sample:hi - lv.start_sample]
            side.audio.push(x.astype(np.float32))
        # an over that has fully played is never heard again (a played entry
        # only ever gets shorter, when an over is cut)
        active[:] = [lv for lv in active
                     if lv.start_sample + lv.src.audio.played[lv.played_idx][1].size > s1]
        for side in sides:
            side.station.poll()
            for ev in side.station.events():
                note(side, ev)
                if (side is b and isinstance(ev, IncomingConnect) and not auto_accept
                        and t_cmd[0] > 0):
                    accept_at.append(clock.now() + ask_delay_s)
            new_overs(side)
        while accept_at and clock.now() >= accept_at[0] - 1e-9:
            accept_at.pop(0)
            b.station.accept_incoming()
            for ev in b.station.events():
                note(b, ev)
        if a.station.role == "sender":
            p = getattr(a.station.session, "profile", None)
            if p is not None:
                profile[0] = p.name
            timeout[0] = getattr(a.station.session, "transfer_timeout_s", timeout[0])

    def new_overs(side: _Side) -> None:
        played = side.audio.played
        while played_seen[id(side)] < len(played):
            idx = played_seen[id(side)]
            played_seen[id(side)] += 1
            start, x = played[idx]
            i = len(log)
            msgs = list(side.station.last_tx_messages)
            dropped = bool(drop(i, side.call, list(msgs))) if drop is not None else False
            rec = OverRecord(i, side.call, start - t_cmd[0], x.size / FS, msgs, dropped)
            log.append(rec)
            rx = simulate(x, CHANNEL_SNR_DB, channel, freq_hz, ppm, seed=seed + i)
            lv = _Live(rec, side, idx, int(round(start * FS)), rx)
            live.append(lv)
            active.append(lv)
            if dropped:
                note(side, HarnessNote(f"over {i:02d} from {side.call} dropped"))

    # listen first, then the command
    while clock.now() < WARMUP_S - 1e-9:
        step()
    t_cmd[0] = clock.now()
    if mode == "connect":
        a.station.connect(b.call, str(image_path), preset, quality)
    else:
        a.station.send_broadcast(str(image_path), preset, quality)
    for ev in a.station.events():
        note(a, ev)

    a_end: float | None = None
    b_image: float | None = None
    timed_out = False
    while True:
        if b_image is None and any(isinstance(e, RxImage) for _, e in b.events):
            b_image = next(t for t, e in b.events if isinstance(e, RxImage))
        if a_end is None and a.station.session is None:
            a_end = rel()
        if a_end is not None and not a.station.transmitting:
            if mode == "connect":
                if b.station.session is None and not b.station.transmitting:
                    break
            elif rel() >= a_end + BROADCAST_GRACE_S:  # bands arrive one by one: wait out the grace
                break
        if rel() >= max_s:
            timed_out = True
            break
        step()

    for lv in live:  # final durations (a cut over is shorter than first played)
        lv.rec.duration_s = lv.src.audio.played[lv.played_idx][1].size / FS
    got = [e for _, e in b.events if isinstance(e, RxImage)]
    if mode == "broadcast":
        # a broadcast is sent as strips: every band must arrive exactly as sent
        expected = encode_strips(prepare_image(load_image(image_path), preset), quality)
        ok_bands = {e.header.strip_index for e in got
                    if e.header.strip_count == len(expected)
                    and e.webp == expected[e.header.strip_index]}
        image_ok = len(ok_bands) == len(expected)
    else:
        image_ok = any(e.webp == sent_webp for e in got)
    failure = None
    if mode == "connect":
        a_state = _final_state(a.events, "sender")
        if timed_out and a_end is None:
            failure = f"timed out after {max_s:.0f} s"
        elif a_state is None or a_state[0] != "DONE":
            failure = a_state[1] if a_state else "the sender did not finish"
        elif not image_ok:
            failure = "the receiver has no matching picture"
        elapsed = a_end if a_end is not None else rel()
    else:
        if not image_ok:
            failure = ("timed out" if timed_out else "the listener did not decode the picture")
        elapsed = b_image if image_ok and b_image is not None else (a_end or rel())

    paths: list[Path] = []
    if save_dir is not None:
        pad = np.zeros(int(SAVE_SILENCE_S * FS), dtype=np.float64)
        for lv in live:
            x = lv.src.audio.played[lv.played_idx][1].astype(np.float64)
            p = save_dir / f"over_{lv.rec.index:02d}_{_safe_call(lv.rec.call)}.wav"
            write_audio(p, from_modem_rate(np.concatenate([pad, x, pad]), OUT_RATE), OUT_RATE)
            paths.append(p)

    return LoopbackResult(
        success=failure is None, airtime_s=sum(r.duration_s for r in log), elapsed_s=elapsed,
        overs=paths, a_events=a.events, b_events=b.events, failure=failure, over_log=log,
        collisions=count_collisions(log), profile=profile[0],
        transfer_timeout_s=timeout[0])


def _final_state(events: list, role: str) -> tuple[str, str] | None:
    """(state, detail) of the last terminal SessionUpdate for ``role``."""
    out = None
    for _, e in events:
        if isinstance(e, SessionUpdate) and e.role == role and e.state in ("DONE", "FAILED"):
            out = (e.state, e.detail)
    return out


def count_collisions(log: list[OverRecord]) -> int:
    """Pairs of overs from different stations whose audio spans overlap in time
    (audio only: PTT lead and tail are not part of an over's span)."""
    n = 0
    for i, r in enumerate(log):
        for q in log[i + 1:]:
            if q.call != r.call and q.start_s < r.start_s + r.duration_s \
                    and r.start_s < q.start_s + q.duration_s:
                n += 1
    return n
