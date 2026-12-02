"""Station engine tests: ManualClock + MemoryAudio + a recording fake rig, no real I/O."""
import json
import random
from types import SimpleNamespace

import numpy as np
import pytest
from PIL import Image

from hf_dsstv.link.control import (
    Accept, Ack, Connect, Disconnect, DisconnectReason, Over, to_packet,
)
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import pack_packet
from hf_dsstv.modem.frames import build_frame
from hf_dsstv.modem.params import FS, PROFILES
from hf_dsstv.picture.compress import SizePreset, compress_webp, load_image, prepare_image
from hf_dsstv.picture.transfer import ImageHeader, data_packet, plan_broadcast
from hf_dsstv.rig.base import RigError
from hf_dsstv.session.actions import CancelTimer, Completed, Notify, SetTimer, Transmit
from hf_dsstv.session.arq_config import ArqConfig
from hf_dsstv.session.broadcast import BroadcastSender, BroadcastState
from hf_dsstv.session.common import control_frame
from hf_dsstv.station.config import StationConfig
from hf_dsstv.station import engine as E
from hf_dsstv.station.cwid import cw_id_audio
from hf_dsstv.station.engine import (
    Blocked, BusyWarning, IncomingConnect, Log, RigProblem, RxImage, RxProgress,
    SessionUpdate, Station, TxFinished, TxStarted, load_busy_floor, save_busy_floor, scale_to_peak,
)
from hf_dsstv.station.ports import ManualClock, MemoryAudio
from hf_dsstv.station.segments import Segment, SegmentTable

DT = 0.1
NOISE_SD = 1e-3
DIAL = 14_100_000.0
UNVERIFIED = SegmentTable([], "test table", verified=False)
STANDARD = PROFILES["STANDARD"]


# ---------------------------------------------------------------- fakes
class FakeRig:
    name = "fake"

    def __init__(self, clock, freq=DIAL, mode="USB"):
        self.clock = clock
        self.freq = freq
        self.mode = mode
        self.ptt_log: list[tuple[float, bool]] = []  # every ptt() call, failed ones too
        self.keyed = False
        self.fail_on = 0
        self.fail_off = 0
        self.freq_error = False
        self.mode_error = False

    def ptt(self, on):
        self.ptt_log.append((self.clock.now(), bool(on)))
        if on and self.fail_on:
            self.fail_on -= 1
            raise RigError("fake: key failed")
        if not on and self.fail_off:
            self.fail_off -= 1
            raise RigError("fake: un-key failed")
        self.keyed = bool(on)

    def get_freq(self):
        if self.freq_error:
            raise RigError("fake: no CAT readout")
        return self.freq

    def set_freq(self, hz):
        self.freq = hz

    def get_mode(self):
        if self.mode_error:
            raise RigError("fake: no mode readout")
        return self.mode

    def close(self):
        pass


class Node:
    """One station plus its fakes; ``hear`` queues audio that arrives in real time."""

    def __init__(self, tmp_path, call, clock, segments=None, seed=0, station_kw=None, **cfg):
        self.clock = clock
        self.audio = MemoryAudio(clock)
        self.rig = FakeRig(clock)
        self.cfg = StationConfig(callsign=call, rx_dir=str(tmp_path / call), **cfg)
        self.station = Station(self.cfg, self.audio, self.rig, clock,
                               segments if segments is not None else UNVERIFIED,
                               rng=random.Random(seed), **(station_kw or {}))
        self.events: list = []
        self.noise = np.random.default_rng(seed + 100)
        self.queued = np.zeros(0)
        self.extra = None  # callable(n) -> extra input samples (e.g. an occupant)
        self.pushed = 0

    def hear(self, x):
        self.queued = np.concatenate([self.queued, np.asarray(x, dtype=np.float64)])

    def input(self, n):
        x = self.noise.normal(0, NOISE_SD, n)
        k = min(n, self.queued.size)
        x[:k] += self.queued[:k]
        self.queued = self.queued[k:]
        if self.extra is not None:
            x += self.extra(n)
        return x

    def poll(self):
        self.station.poll()
        self.events += self.station.events()

    def of(self, cls):
        return [e for e in self.events if isinstance(e, cls)]

    def ptt_times(self, on):
        return [t for t, v in self.rig.ptt_log if v is on]


def step(nodes, links=(), dt=DT):
    clock = nodes[0].clock
    t0 = clock.now()
    clock.advance(dt)
    t1 = clock.now()
    n = int(round(t1 * FS)) - int(round(t0 * FS))
    ins = {id(nd): nd.input(n) for nd in nodes}
    for src, dst in links:
        ins[id(dst)] += src.audio.played_between(t0, t1)
    for nd in nodes:
        nd.audio.push(ins[id(nd)].astype(np.float32))
        nd.pushed += n
    for nd in nodes:
        nd.poll()


def run(nodes, seconds, links=(), dt=DT):
    for _ in range(int(round(seconds / dt))):
        step(nodes, links, dt)


def run_until(nodes, cond, max_s, links=(), dt=DT):
    clock = nodes[0].clock
    end = clock.now() + max_s
    while not cond():
        assert clock.now() < end, "condition not reached in time"
        step(nodes, links, dt)


def picture(tmp_path, color=(200, 30, 30)):
    p = tmp_path / f"pic_{color[0]}.png"
    Image.new("RGB", (16, 12), color).save(p)
    return p


def expected_webp(path):
    return compress_webp(prepare_image(load_image(path), SizePreset.SMALL), 60)


def frame_audio(spec, level=0.5):
    x = build_frame(*spec).astype(np.float64)
    return x * (level / np.max(np.abs(x)))


def occupant(seconds=60.0, seed=5, level=0.05):
    """Band-limited noise 1300-1700 Hz: someone else in our passband."""
    n = int(seconds * FS)
    spec = np.fft.rfft(np.random.default_rng(seed).normal(0, 1, n))
    f = np.fft.rfftfreq(n, 1 / FS)
    spec[(f < 1300) | (f > 1700)] = 0
    x = np.fft.irfft(spec, n)
    x *= level / np.std(x)
    pos = [0]

    def take(k):
        out = x[pos[0]:pos[0] + k]
        pos[0] += k
        return np.pad(out, (0, k - out.size))
    return take


def warm(nodes, links=()):
    run(nodes, 10.5, links)  # BusyDetector.ready() needs 10 s of audio


# ---------------------------------------------------------------- ports
def test_manual_clock_and_memory_audio():
    clock = ManualClock(5.0)
    assert clock.now() == 5.0
    clock.advance(0.5)
    assert clock.now() == 5.5
    audio = MemoryAudio(clock)
    assert audio.read().size == 0
    audio.push(np.ones(10))
    audio.push(np.zeros(5))
    got = audio.read()
    assert got.dtype == np.float32 and got.size == 15
    assert audio.read().size == 0
    tone = np.full(FS, 0.25, dtype=np.float32)  # 1 s
    audio.play(tone)
    assert audio.is_playing()
    assert audio.played[0][0] == 5.5 and audio.played[0][1].size == FS
    clock.advance(0.5)
    assert audio.is_playing()
    seg = audio.played_between(5.0, 6.5)
    assert seg.size == int(1.5 * FS)
    assert np.all(seg[: int(0.5 * FS)] == 0) and np.all(seg[int(0.5 * FS):] == 0.25)
    clock.advance(0.5)
    assert not audio.is_playing()
    audio.play(tone)
    clock.advance(0.25)
    audio.stop()
    assert not audio.is_playing()
    assert audio.played[1][1].size == FS // 4  # truncated to what actually played


# ---------------------------------------------------------------- broadcast session
def _bc_args(tmp_path):
    webp = expected_webp(picture(tmp_path))
    header = ImageHeader("ZL4DOG", "CQ", 7, STANDARD.id, 160, 120, len(webp))
    return webp, header


def test_broadcast_sender_transmits_plan_once(tmp_path):
    webp, header = _bc_args(tmp_path)
    bs = BroadcastSender("zl4dog", 7, webp, header, 0.25, cw_id=True)
    assert bs.state == BroadcastState.READY
    acts = bs.start()
    assert len(acts) == 1 and isinstance(acts[0], Transmit)
    tx = acts[0]
    assert tx.needs_busy_check and tx.cw_id and tx.tx_id >= 1
    plan = plan_broadcast(webp, header, 0.25)
    assert [(fc, pk) for _, fc, pk in tx.frames] == plan
    assert all(p is STANDARD for p, _, _ in tx.frames)
    assert bs.state == BroadcastState.SENDING
    assert bs.start() == []
    assert bs.on_tx_done(tx.tx_id + 1) == []  # not the awaited id
    out = bs.on_tx_done(tx.tx_id)
    assert bs.state == BroadcastState.DONE
    assert any(isinstance(a, Notify) and isinstance(a.event, Completed) for a in out)
    assert bs.on_tx_done(tx.tx_id) == []
    assert bs.abort() == []


def test_broadcast_sender_abort_and_validation(tmp_path):
    webp, header = _bc_args(tmp_path)
    bs = BroadcastSender("ZL4DOG", 7, webp, header, 0.25, cw_id=False)
    tx = bs.start()[0]
    assert not tx.cw_id
    bs.abort()
    assert bs.state == BroadcastState.FAILED and bs.failure_reason == "aborted"
    assert bs.on_tx_done(tx.tx_id) == []
    with pytest.raises(ValueError):
        BroadcastSender("ZL4DOG", 300, webp, header, 0.25, cw_id=False)
    with pytest.raises(ValueError):
        BroadcastSender("ZL4DOG", 7, webp, header, 2.0, cw_id=False)


# ---------------------------------------------------------------- broadcast end to end
def test_broadcast_reaches_second_station_but_not_itself(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    b = Node(tmp_path, "ZL2BBB", clock, seed=1)
    links = [(a, b), (a, a)]  # A also hears its own transmission
    own_decodes = []
    frx_feed = a.station._frx.feed
    a.station._frx.feed = lambda x: (lambda out: (own_decodes.extend(out), out)[1])(frx_feed(x))
    warm([a, b], links)
    img = picture(tmp_path)
    a.station.send_broadcast(str(img), SizePreset.SMALL, 60)
    run_until([a, b], lambda: b.of(RxImage) and a.of(TxFinished), 120, links)
    run([a, b], 8, links)  # let any late decode at A surface

    # a broadcast is sent as strips: one RxImage per band, each band exactly as sent
    from hf_dsstv.picture.compress import load_image, prepare_image
    from hf_dsstv.picture.strips import encode_strips
    bands = encode_strips(prepare_image(load_image(img), SizePreset.SMALL), 60)
    ev = b.of(RxImage)
    assert len(ev) == len(bands)
    assert sorted(e.header.strip_index for e in ev) == list(range(len(bands)))
    for e in ev:
        assert e.from_call == "ZL4DOG"
        assert e.webp == bands[e.header.strip_index]
        assert e.header.to_call == "CQ" and e.header.profile_id == STANDARD.id
        assert e.path.exists() and e.path.suffix == ".png"
        assert e.path.parent == tmp_path / "ZL2BBB"
    ev = ev[-1]
    side = json.loads(ev.path.with_suffix(".json").read_text())
    assert side["complete"] is True and side["missing"] == []
    assert side["freq_hz"] == DIAL
    assert side["from_call"] == "ZL4DOG"
    assert side["mean_snr_db"] > 10
    assert ev.path.with_name(ev.path.stem + f"_s{ev.header.strip_index:02d}.webp").read_bytes() == ev.webp
    assert not hasattr(E, "RxThumbnail")  # no thumbnail on air (stage 3 Task 1b)
    assert b.of(RxProgress)

    # the sender never decodes its own over: its receiver was fed zeros meanwhile
    assert own_decodes == []
    assert not a.of(RxImage) and not a.of(RxProgress)
    assert [e.kind for e in a.of(TxStarted)] == ["broadcast"]
    assert a.station.session is None
    assert any(e.role == "broadcast" and e.state == "DONE" for e in a.of(SessionUpdate))
    assert not b.rig.ptt_log  # the listener never keyed


def test_half_duplex_feeds_zeros_and_skips_busy_detector(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    fed, busy_fed = [], []
    frx_feed, busy_feed = a.station._frx.feed, a.station.busy_detector.feed
    a.station._frx.feed = lambda x: (fed.append((clock.now(), np.asarray(x).copy())), frx_feed(x))[1]
    a.station.busy_detector.feed = lambda x: (busy_fed.append(len(x)), busy_feed(x))[1]
    warm([a], [(a, a)])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run_until([a], lambda: a.of(TxFinished), 10, [(a, a)])
    run([a], 1.0, [(a, a)])
    # every pushed sample reached the FrameReceiver: none skipped
    assert sum(x.size for _, x in fed) == a.pushed
    t_on = a.ptt_times(True)[0]
    t_off = a.ptt_times(False)[-1]
    during = [x for t, x in fed if t_on + DT / 2 < t <= t_off + 1e-9]
    assert during and all(np.all(x == 0) for x in during)
    after = [x for t, x in fed if t > t_off + a.cfg.ptt_tail_ms / 1000 + 0.1 + DT]
    assert after and all(np.any(x != 0) for x in after)
    # the busy detector was not fed while we transmitted
    assert sum(busy_fed) < a.pushed - int((t_off - t_on - 2 * DT) * FS)


def test_broadcast_held_until_busy_detector_ready(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    a.station.send_broadcast(str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 5.0)
    assert not a.rig.ptt_log
    assert any("listening" in e.detail for e in a.of(SessionUpdate))
    run_until([a], lambda: a.rig.ptt_log, 7.0)
    assert a.ptt_times(True)[0] >= 10.0 - 1e-9


# ---------------------------------------------------------------- segment guard
def _verified(lo=14_070_000, hi=14_095_000):
    return SegmentTable([Segment("20m", lo, hi, "digital")], "test", verified=True)


def test_segment_guard_blocks_outside_segment(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 3.0)
    assert not a.rig.ptt_log
    blocked = a.of(Blocked)
    assert blocked and "not inside any digital segment" in blocked[0].reason
    assert any(e.role == "sender" and e.state == "FAILED" for e in a.of(SessionUpdate))
    assert a.station.session is None
    assert not a.audio.played
    # a user retune into the segment lets the next attempt go
    a.rig.freq = 14_080_000.0
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.ptt_times(True)


def test_override_guards_once_passes_segment_guard_once(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    warm([a])
    a.station.override_guards_once()
    a.station.send_broadcast(str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.ptt_times(True)
    a.station.abort()
    run([a], 1.0)
    a.station.send_broadcast(str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert len(a.ptt_times(True)) == 1  # override was used up
    assert a.of(Blocked)


def test_segment_rechecked_after_busy_hold(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    a.rig.freq = 14_080_000.0  # inside the segment
    warm([a])
    a.extra = occupant(seconds=4.0)
    run([a], 1.0)
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.of(Blocked) and "busy" in a.of(Blocked)[0].reason
    a.rig.freq = DIAL  # the operator QSYs out of the segment during the hold
    run([a], 10.0)  # the channel clears
    assert not a.rig.ptt_log
    assert any("not inside any digital segment" in e.reason for e in a.of(Blocked))
    assert a.station.session is None


def test_unverified_table_warns_only(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)  # empty, unverified
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.ptt_times(True)
    assert not a.of(Blocked)
    assert any("not verified" in e.msg for e in a.of(Log))


def test_rig_frequency_error_blocks_on_a_verified_table(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    a.rig.freq_error = True
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert any("no CAT readout" in e.message for e in a.of(RigProblem))
    assert not a.rig.ptt_log  # the guard cannot be applied: never transmit
    assert any("could not read the frequency" in e.reason for e in a.of(Blocked))
    assert a.station.session is None


def test_wrong_mode_blocks_even_with_band_plan_ignored(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    a.rig.mode = "DMR"
    a.station.set_ignore_bandplan(True)
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert not a.rig.ptt_log
    assert any("DMR mode" in b.reason and "USB or LSB" in b.reason for b in a.of(Blocked))


def test_mode_read_error_blocks(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.rig.mode_error = True
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert not a.rig.ptt_log
    assert any("could not read the radio's mode" in b.reason for b in a.of(Blocked))


def test_no_mode_readout_is_not_checked(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    a.rig.mode = None  # VOX / serial PTT
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.ptt_times(True)


def test_wrong_mode_warned_once_while_receiving(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    a.rig.mode = "FM"
    run([a], 12.0)  # several idle mode checks
    warns = [e for e in a.of(RigProblem) if "FM mode" in e.message]
    assert len(warns) == 1 and "receive or transmit" in warns[0].message
    a.rig.mode = "USB-D"
    run([a], 6.0)
    assert any("radio mode is now USB-D: OK" in e.msg for e in a.of(Log))
    a.rig.mode = "FM"
    run([a], 6.0)
    assert len([e for e in a.of(RigProblem) if "FM mode" in e.message]) == 2


def test_rig_frequency_error_warns_on_an_unverified_table(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)  # empty, unverified
    a.rig.freq_error = True
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert any("no CAT readout" in e.message for e in a.of(RigProblem))
    assert a.ptt_times(True)
    assert any("no frequency readout" in e.msg for e in a.of(Log))


def test_no_frequency_readout_still_warns_only(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    a.rig.freq = None  # VOX / serial PTT: no readout, not a failure
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.ptt_times(True)
    assert any("no frequency readout" in e.msg for e in a.of(Log))


@pytest.mark.parametrize("mode,dial,ok", [
    # segment 14070-14095 kHz; USB puts the signal at dial+1250..+1750, LSB at dial-1750..-1250
    ("DATA-L", 14_071_000.0, False),  # LSB: 14069.25-14069.75, outside (USB would pass)
    ("DATA-L", 14_080_000.0, True),
    ("LSB-D", 14_071_000.0, False),   # LSB: 14069.25-14069.75, outside (USB would pass)
    ("PKTLSB", 14_071_000.0, False),
    ("DATA-U", 14_071_000.0, True),
    ("USB-D", 14_080_000.0, True),
    ("DATA-R", 14_080_000.0, False),  # sideband not known from the name: mode guard refuses
    ("AM", 14_080_000.0, False),      # not a sideband mode: mode guard refuses
    ("FM", 14_080_000.0, False),
    ("DMR", 14_080_000.0, False),     # PMR-171 "DIGI"
])
def test_segment_guard_uses_the_rig_mode_sideband(tmp_path, mode, dial, ok):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    a.rig.mode, a.rig.freq = mode, dial
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert bool(a.ptt_times(True)) is ok, (mode, dial, [b.reason for b in a.of(Blocked)])


# ---------------------------------------------------------------- guard override (per session, spec §11)
def test_override_covers_every_over_of_its_session(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())  # dial 14100: outside
    warm([a])
    a.station.override_guards_once()  # armed before the operator starts the session
    stub = StubSession(clock, start=[Transmit(_ack_frames(1), tx_id=1), SetTimer("x", 5.0)])
    stub.on_timer_actions["x"] = [Transmit(_ack_frames(1), tx_id=2)]  # e.g. the first burst
    a.station.start_session(stub, "sender")
    run([a], 10.0)
    assert len(a.ptt_times(True)) == 2  # both overs of the overridden session went out
    assert not a.of(Blocked)
    a.station.abort()
    run([a], 1.0)
    assert a.station.session is None
    # a new, automatic session (an incoming call's Accept) is checked again
    a.hear(np.zeros(FS // 2))
    a.hear(frame_audio(control_frame(Connect("ZL2BBB", "ZL4DOG", 33, 1, 2))))
    run_until([a], lambda: a.of(Blocked), 10.0)
    assert len(a.ptt_times(True)) == 2
    assert "not inside any digital segment" in a.of(Blocked)[0].reason


def test_override_armed_with_no_session_is_not_used_by_an_incoming_call(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    warm([a])
    a.station.override_guards_once()
    a.hear(np.zeros(FS // 2))
    a.hear(frame_audio(control_frame(Connect("ZL2BBB", "ZL4DOG", 33, 1, 2))))
    run_until([a], lambda: a.of(Blocked), 10.0)
    assert not a.rig.ptt_log  # the automatic Accept is still guarded


def test_override_is_cleared_when_its_session_ends(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())
    warm([a])
    stub = StubSession(clock, start=[SetTimer("x", 1.0)])
    stub.on_timer_actions["x"] = [Transmit(_ack_frames(1), tx_id=1)]
    a.station.start_session(stub, "sender")
    a.station.override_guards_once()  # for the active session
    a.station.abort()
    run([a], 2.0)
    stub2 = StubSession(clock, start=[Transmit(_ack_frames(1), tx_id=1)])
    a.station.start_session(stub2, "sender")
    run([a], 1.0)
    assert not a.rig.ptt_log and a.of(Blocked)


# ---------------------------------------------------------------- busy channel
def test_busy_channel_holds_connect_until_overridden(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.extra = occupant()
    run([a], 3.0)
    assert a.station.busy_detector.is_busy()
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 6.0)
    assert not a.rig.ptt_log
    assert a.of(Blocked) and "busy" in a.of(Blocked)[0].reason
    assert len(a.of(Blocked)) == 1  # reported once, not every poll
    assert any("waiting for a clear channel" in e.detail for e in a.of(SessionUpdate))
    assert a.station.session.attempt == 1  # a held CONNECT is not another attempt
    a.station.override_guards_once()
    run([a], 0.5)
    assert a.ptt_times(True)
    msgs = a.station.last_tx_messages
    assert len(msgs) == 1 and isinstance(msgs[0], Connect)
    assert msgs[0].to_call == "ZL2BBB" and msgs[0].max_profile_id == 5  # family B (default): QAM32 offered


def test_busy_channel_clears_then_transmits(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.extra = occupant(seconds=4.0)  # leaves after 4 s
    run([a], 2.0)
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert not a.rig.ptt_log
    run_until([a], lambda: a.rig.ptt_log, 10.0)
    assert a.ptt_times(True)[0] > 4.0 + 10.5


def test_held_connect_dropped_when_session_times_out(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, station_kw={"arq": ArqConfig(transfer_timeout_s=3.0)})
    warm([a])
    a.extra = occupant(seconds=5.0)
    run([a], 1.0)
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 12.0)  # times out while held; the channel clears afterwards
    assert a.station.session is None
    assert any("transfer timed out" in e.detail for e in a.of(SessionUpdate))
    assert not a.rig.ptt_log  # the dead session's CONNECT never went out


def test_busy_warning_after_configured_time(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, busy_warn_s=3.0)
    warm([a])
    a.extra = occupant()
    a.station.send_broadcast(str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 2.0)
    assert not a.of(BusyWarning)
    run([a], 3.0)
    warn = a.of(BusyWarning)
    assert len(warn) == 1 and warn[0].busy_for_s > 3.0
    assert any("reseed" in e.msg for e in a.of(Log))
    a.station.reseed_busy()
    assert not a.station.busy_detector.ready()


def test_busy_floor_persisted_only_when_finite(tmp_path):
    p = tmp_path / "state" / "busy.json"
    assert save_busy_floor(p, float("-inf")) is False
    assert not p.exists()
    assert save_busy_floor(p, None) is False
    assert save_busy_floor(p, -42.5) is True
    assert load_busy_floor(p) == -42.5
    assert load_busy_floor(tmp_path / "missing.json") is None
    (tmp_path / "junk.json").write_text("{not json")
    assert load_busy_floor(tmp_path / "junk.json") is None
    (tmp_path / "inf.json").write_text(json.dumps({"busy_floor_db": "inf"}))
    assert load_busy_floor(tmp_path / "inf.json") is None

    clock = ManualClock()
    fresh = Node(tmp_path, "ZL4DOG", clock)
    assert fresh.station.busy_floor_db() is None
    seeded = Node(tmp_path, "ZL4DOG", clock, station_kw={"busy_floor_db": -42.5})
    assert seeded.station.busy_floor_db() == pytest.approx(-42.5)
    bad = Node(tmp_path, "ZL4DOG", clock, station_kw={"busy_floor_db": float("nan")})
    assert bad.station.busy_floor_db() is None


# ---------------------------------------------------------------- PTT timing
def test_ptt_lead_play_tail_order(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, ptt_lead_ms=200, ptt_tail_ms=300, tx_level=0.4)
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run_until([a], lambda: a.ptt_times(False), 6.0, dt=0.01)
    t_on = a.ptt_times(True)[0]
    t_play, played = a.audio.played[0]
    t_off = a.ptt_times(False)[0]
    assert t_play - t_on == pytest.approx(0.2, abs=0.011)
    assert t_off - (t_play + played.size / FS) == pytest.approx(0.3, abs=0.021)
    assert len(a.rig.ptt_log) == 2
    assert float(np.max(np.abs(played))) == pytest.approx(0.4, rel=1e-6)
    assert [type(e) for e in a.events if isinstance(e, (TxStarted, TxFinished))] == [
        TxStarted, TxFinished]
    assert a.of(TxStarted)[0].kind == "connect"
    # on_tx_done reached the sender: its connect-wait timer is running
    assert "connect" in a.station.timers
    assert not a.station.transmitting


def test_scale_to_peak():
    x = np.array([0.0, -2.0, 1.0])
    y = scale_to_peak(x, 0.5)
    assert y.dtype == np.float32
    assert np.allclose(y, [0.0, -0.5, 0.25])
    assert np.all(scale_to_peak(np.zeros(4), 0.5) == 0)


# ---------------------------------------------------------------- abort
def _connected_pair(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    b = Node(tmp_path, "ZL2BBB", clock, seed=1)
    links = [(a, b), (b, a)]
    warm([a, b], links)
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    return a, b, links


def test_abort_mid_burst_unkeys_at_once_and_sends_disconnect(tmp_path):
    a, b, links = _connected_pair(tmp_path)
    run_until([a, b], lambda: any(e.kind == "data" for e in a.of(TxStarted)), 40, links)
    run([a, b], 1.0, links)
    assert a.rig.keyed and a.audio.is_playing()
    a.station.abort()
    assert not a.rig.keyed
    assert a.rig.ptt_log[-1][1] is False
    assert not a.audio.is_playing()
    burst = a.audio.played[-1][1]
    assert burst.size < 3 * FS  # cut short, not played out
    run_until([a, b], lambda: a.of(TxStarted)[-1].kind == "disconnect", 3, links)
    msgs = a.station.last_tx_messages
    assert len(msgs) == 1 and isinstance(msgs[0], Disconnect)
    assert msgs[0].reason == DisconnectReason.ABORT
    run_until([a, b], lambda: a.station.session is None, 8, links)
    assert not a.rig.keyed


def test_abort_while_calling_is_silent(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.rig.keyed
    a.station.abort()
    assert not a.rig.keyed and not a.audio.is_playing()
    run([a], 3.0)
    assert len(a.ptt_times(True)) == 1  # no Disconnect: nobody had answered
    assert a.station.session is None
    assert any(e.state == "FAILED" for e in a.of(SessionUpdate))


# ---------------------------------------------------------------- rig failures
def test_rig_failing_to_unkey_is_retried_and_reported(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.rig.fail_off = 2  # release_ptt's own retry also fails once
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run_until([a], lambda: a.of(RigProblem), 6.0)  # no exception escapes poll()
    assert "un-key failed" in a.of(RigProblem)[0].message
    run([a], 0.5)
    assert not a.rig.keyed
    assert len(a.ptt_times(False)) == 3
    assert len(a.of(RigProblem)) == 1


def test_rig_failing_to_key_blocks_and_unkeys(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.rig.fail_on = 1
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.of(RigProblem)
    assert not a.rig.keyed and a.ptt_times(False)  # released after the failed key-up
    assert not a.audio.played
    assert a.station.session is None


def test_exception_inside_poll_releases_ptt(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)
    assert a.rig.keyed

    def boom():
        raise OSError("audio device vanished")
    a.audio.is_playing = boom
    step([a])  # must not raise
    assert not a.rig.keyed
    assert any("audio device vanished" in e.msg for e in a.of(Log))


@pytest.mark.parametrize("kind", ["broadcast", "connect"])
def test_play_failure_ends_session_and_frees_station(tmp_path, kind):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    img = str(picture(tmp_path))
    if kind == "broadcast":
        a.station.send_broadcast(img, SizePreset.SMALL, 60)
    else:
        a.station.connect("ZL2BBB", img, SizePreset.SMALL, 60)

    def fail(x):
        raise OSError("PortAudio error")
    a.audio.play = fail
    run([a], 1.0, dt=0.01)
    assert not a.rig.keyed
    assert a.station.session is None  # ended locally, not wedged
    assert any("PortAudio error" in e.reason for e in a.of(Blocked))
    assert any(e.state == "FAILED" for e in a.of(SessionUpdate))
    assert len(a.ptt_times(True)) == 1  # no Disconnect attempted from the fault path
    del a.audio.play  # the device works again
    a.station.send_broadcast(img, SizePreset.SMALL, 60)
    run([a], 1.0)
    assert len(a.ptt_times(True)) == 2 and a.audio.played


def test_failing_session_start_leaves_station_idle(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    stub = StubSession(clock)
    stub.start = lambda: (_ for _ in ()).throw(ValueError("bad start"))
    with pytest.raises(ValueError):
        a.station.start_session(stub, "receiver")
    assert a.station.session is None and a.station.role is None
    a.station.send_broadcast(str(picture(tmp_path)), SizePreset.SMALL, 60)  # not "already active"


def test_session_abort_raising_is_logged_and_frees_station(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    stub = StubSession(clock, start=[Transmit(_ack_frames(3), tx_id=1)])
    stub.abort = lambda: (_ for _ in ()).throw(RuntimeError("abort bug"))
    a.station.start_session(stub, "receiver")
    run([a], 1.0)
    assert a.rig.keyed
    a.station.abort()  # does not raise
    a.poll()
    assert not a.rig.keyed
    assert any("abort bug" in e.msg for e in a.of(Log))
    assert a.station.session is None


def test_keyboard_interrupt_inside_poll_still_unkeys(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 1.0)

    def interrupt():
        raise KeyboardInterrupt
    a.audio.is_playing = interrupt
    with pytest.raises(KeyboardInterrupt):
        a.station.poll()
    assert not a.rig.keyed


def test_received_garbage_never_raises(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    bad = np.array([np.nan, np.inf, -np.inf, 1e30, -1e30] * 400, dtype=np.float32)
    for _ in range(20):
        clock.advance(0.25)
        a.audio.push(bad)
        a.poll()
    a.audio.push(np.zeros(0, dtype=np.float32))
    a.poll()
    a.audio.read = lambda: (_ for _ in ()).throw(OSError("input overflow"))
    a.poll()
    assert any("input overflow" in e.msg for e in a.of(Log))
    assert not a.rig.ptt_log


# ---------------------------------------------------------------- addressing and routing
def _connect_frame(to_call, frm="ZL2BBB", sid=7):
    return frame_audio(control_frame(Connect(frm, to_call, sid, 1, 2)))


def test_connect_to_another_call_is_ignored(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.hear(_connect_frame("ZL9ZZZ"))
    run([a], 9.0)
    assert not a.of(IncomingConnect)
    assert not a.rig.ptt_log and a.station.session is None


def test_connect_to_me_is_accepted(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.hear(_connect_frame("ZL4DOG"))
    run_until([a], lambda: a.of(TxStarted), 9.0)
    assert [e.from_call for e in a.of(IncomingConnect)] == ["ZL2BBB"]
    assert a.of(TxStarted)[0].kind == "accept"
    msgs = a.station.last_tx_messages
    assert isinstance(msgs[0], Accept) and msgs[0].to_call == "ZL2BBB" and msgs[0].session_id == 7
    assert a.station.role == "receiver"


def test_own_callsign_messages_are_ignored(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    warm([a])
    a.hear(_connect_frame("ZL4DOG", frm="ZL4DOG"))
    run([a], 9.0)
    assert not a.of(IncomingConnect)


def test_ask_mode_accept_and_decline(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, auto_accept=False)
    warm([a])
    a.hear(_connect_frame("ZL4DOG"))
    run_until([a], lambda: a.of(IncomingConnect), 9.0)
    run([a], 2.0)
    assert not a.rig.ptt_log
    assert any(e.state == "PENDING_USER" for e in a.of(SessionUpdate))
    a.station.accept_incoming()
    run_until([a], lambda: a.of(TxStarted), 2.0)
    assert isinstance(a.station.last_tx_messages[0], Accept)

    clock2 = ManualClock()
    c = Node(tmp_path, "ZL4DOG", clock2, auto_accept=False)
    warm([c])
    c.hear(_connect_frame("ZL4DOG", sid=9))
    run_until([c], lambda: c.of(IncomingConnect), 9.0)
    c.station.decline_incoming()
    run_until([c], lambda: c.of(TxStarted), 2.0)
    msg = c.station.last_tx_messages[0]
    assert isinstance(msg, Disconnect) and msg.reason == DisconnectReason.DECLINED


def test_one_session_at_a_time(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    img = str(picture(tmp_path))
    a.station.connect("ZL2BBB", img, SizePreset.SMALL, 60)
    with pytest.raises(RuntimeError, match="a session is already active"):
        a.station.connect("ZL3CCC", img, SizePreset.SMALL, 60)
    with pytest.raises(RuntimeError, match="a session is already active"):
        a.station.send_broadcast(img, SizePreset.SMALL, 60)
    with pytest.raises(ValueError):
        Node(tmp_path, "", clock).station.connect("ZL2BBB", img, SizePreset.SMALL, 60)
    with pytest.raises(ValueError):
        Node(tmp_path, "ZL4DOG", clock).station.connect("ZL4DOG", img, SizePreset.SMALL, 60)


def test_incoming_connect_ignored_while_broadcasting(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    a.station.send_broadcast(str(picture(tmp_path)), SizePreset.SMALL, 60)  # held: not ready
    a.hear(_connect_frame("ZL4DOG"))
    run([a], 8.0)
    assert not a.of(IncomingConnect)
    assert a.station.role == "broadcast"


def test_connected_transfer_between_two_stations(tmp_path):
    a, b, links = _connected_pair(tmp_path)
    run_until([a, b], lambda: a.station.session is None and b.station.session is None, 150, links)
    img = b.of(RxImage)
    assert len(img) == 1
    assert img[0].from_call == "ZL4DOG" and img[0].header.to_call == "ZL2BBB"
    assert img[0].webp == expected_webp(picture(tmp_path))
    assert json.loads(img[0].path.with_suffix(".json").read_text())["freq_hz"] == DIAL
    assert any(e.role == "sender" and e.state == "DONE" for e in a.of(SessionUpdate))
    assert any(e.role == "receiver" and e.state == "DONE" for e in b.of(SessionUpdate))
    assert [e.from_call for e in b.of(IncomingConnect)] == ["ZL4DOG"]
    assert not a.of(RxImage)  # the delivered picture is not "received" by its sender
    assert not a.rig.keyed and not b.rig.keyed


def test_save_failure_is_reported_and_retried(tmp_path, monkeypatch):
    import hf_dsstv.station.engine as eng
    real = eng.save_received_picture
    calls = []

    def flaky(*a, **k):
        calls.append(1)
        if len(calls) == 1:
            raise ValueError("disk said no")
        return real(*a, **k)
    monkeypatch.setattr(eng, "save_received_picture", flaky)
    a, b, links = _connected_pair(tmp_path)
    run_until([a, b], lambda: a.station.session is None and b.station.session is None, 150, links)
    assert any("disk said no" in e.msg for e in b.of(Log))
    img = b.of(RxImage)
    assert len(img) == 1 and img[0].path is not None and img[0].path.exists()
    assert len(calls) == 2


# ---------------------------------------------------------------- engine contract with a stub session
class StubSession:
    def __init__(self, clock, start=(), peer="ZL2BBB", session_id=9):
        self.clock = clock
        self.state = SimpleNamespace(value="RUNNING")
        self.peer = peer
        self.session_id = session_id
        self.calls: list = []
        self._start = list(start)
        self.on_timer_actions: dict[str, list] = {}

    def start(self):
        return self._start

    def on_control(self, msg, snr):
        self.calls.append(("control", type(msg).__name__))
        return []

    def on_data_frame(self, frame):
        self.calls.append(("data", frame.frame_class))
        return []

    def on_tx_done(self, tx_id):
        self.calls.append(("done", tx_id, self.clock.now()))
        return []

    def on_timer(self, name):
        self.calls.append(("timer", name, self.clock.now()))
        return self.on_timer_actions.pop(name, [])

    def abort(self):
        self.state = SimpleNamespace(value="FAILED")
        return []


def _ack_frames(n=3):
    msg = Ack("ZL4DOG", "ZL2BBB", 9, 1, 2, False, 10)
    return [control_frame(msg)] * n


def test_superseding_transmit_cuts_current_over(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    stub = StubSession(clock, start=[Transmit(_ack_frames(3), tx_id=1), SetTimer("x", 1.0)])
    stub.on_timer_actions["x"] = [Transmit(_ack_frames(1), tx_id=2)]
    a.station.start_session(stub, "receiver")
    run_until([a], lambda: any(c[0] == "done" for c in stub.calls), 8.0)
    assert len(a.audio.played) == 2
    first = a.audio.played[0][1]
    assert first.size < 1.0 * FS  # cut at the timer, well before its 9 s end
    on_off = [v for _, v in a.rig.ptt_log]
    assert on_off == [True, False, True, False]
    assert [c for c in stub.calls if c[0] == "done"][0][1] == 2  # only the finished id


def test_empty_transmit_without_cw_is_skipped_and_reported(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    stub = StubSession(clock, start=[Transmit([], cw_id=True, tx_id=4)])
    a.station.start_session(stub, "receiver")
    assert ("done", 4, 0.0) in stub.calls
    run([a], 1.0)
    assert not a.rig.ptt_log and not a.audio.played


def test_cw_only_over_when_cw_id_enabled(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, cw_id=True, cw_wpm=25, tx_level=0.3)
    stub = StubSession(clock, start=[Transmit([], cw_id=True, tx_id=4)])
    a.station.start_session(stub, "receiver")
    run_until([a], lambda: any(c[0] == "done" for c in stub.calls), 45.0)
    played = a.audio.played[0][1]
    assert played.size == cw_id_audio("ZL4DOG", 25).size
    assert float(np.max(np.abs(played))) == pytest.approx(0.3, rel=1e-6)
    assert a.of(TxStarted)[0].kind == "cw"


def test_cw_only_over_waits_out_the_peers_cw_id(tmp_path):
    # final review I1: the callee's CW-only ID follows the caller's Disconnect,
    # whose own CW ID is still on air when the Disconnect is decoded
    from hf_dsstv.station import engine as eng
    from hf_dsstv.station.cwid import cw_id_seconds
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, cw_id=True, cw_wpm=25)
    stub = StubSession(clock, start=[Transmit([], cw_id=True, tx_id=4)], peer="ZL2BBB")
    a.station.start_session(stub, "receiver")
    run_until([a], lambda: a.rig.ptt_log, 45.0)
    window = eng.CW_GAP_S + cw_id_seconds("ZL2BBB", min(25, eng.CW_PEER_WPM))
    assert a.ptt_times(True)[0] >= window  # keyed only after the peer's ID could end


def test_cw_appended_to_final_over_only_when_enabled(tmp_path):
    clock = ManualClock()
    msg = Disconnect("ZL4DOG", "ZL2BBB", 9, DisconnectReason.DONE)
    sizes = {}
    for cw in (False, True):
        a = Node(tmp_path, "ZL4DOG", clock, cw_id=cw)
        stub = StubSession(clock, start=[Transmit([control_frame(msg)], cw_id=True, tx_id=1)])
        a.station.start_session(stub, "sender")
        run_until([a], lambda: a.audio.played, 2.0)
        sizes[cw] = a.audio.played[0][1].size
    frame_len = build_frame(*control_frame(msg)).size
    assert sizes[False] == frame_len
    assert sizes[True] > frame_len + cw_id_audio("ZL4DOG", 20).size - 1


def test_timers_follow_the_clock(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    stub = StubSession(clock, start=[SetTimer("a", 2.0), SetTimer("b", 1.0), CancelTimer("b"),
                                     SetTimer("c", 0.5), SetTimer("c", 3.0)])
    a.station.start_session(stub, "receiver")
    run([a], 4.0)
    fired = [(c[1], c[2]) for c in stub.calls if c[0] == "timer"]
    assert [n for n, _ in fired] == ["a", "c"]
    assert fired[0][1] == pytest.approx(2.0, abs=DT + 1e-9)
    assert fired[1][1] == pytest.approx(3.0, abs=DT + 1e-9)


def test_mixed_data_and_over_frame_routes_data_first(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock)
    stub = StubSession(clock)
    a.station.start_session(stub, "receiver")
    size = STANDARD.info_bytes_per_codeword
    over = Over("ZL2BBB", "ZL4DOG", 9, 1)
    pk = [data_packet(9, 0, bytes(32), size), pack_packet(to_packet(over), size)]
    a.hear(np.zeros(FS // 2))  # a frame at sample 0 is fragile (R26)
    a.hear(frame_audio((STANDARD, FrameClass.DATA, pk)))
    run_until([a], lambda: stub.calls, 10.0)
    assert stub.calls == [("data", FrameClass.DATA), ("control", "Over")]


def test_cw_only_over_waits_for_a_clear_channel_then_gives_up(tmp_path):
    from hf_dsstv.station import engine as eng
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, cw_id=True)
    warm([a])
    a.extra = occupant(seconds=120.0)  # the channel never clears
    stub = StubSession(clock, start=[Transmit([], cw_id=True, tx_id=4)])
    a.station.start_session(stub, "receiver")
    window = a.station._peer_cw_window(stub)
    run_until([a], lambda: any(c[0] == "done" for c in stub.calls),
              window + eng.CW_CLEAR_CAP_S + 2.0)
    assert not a.rig.ptt_log and not a.audio.played  # never keyed over the occupant
    assert any("CW ID skipped" in e.msg for e in a.of(Log))
    t_done = [c[2] for c in stub.calls if c[0] == "done"][0]
    assert t_done >= 10.5 + window + eng.CW_CLEAR_CAP_S - DT


def test_cw_only_over_sent_once_the_channel_clears(tmp_path):
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, cw_id=True)
    warm([a])
    stub = StubSession(clock, start=[Transmit([], cw_id=True, tx_id=4)])
    window = a.station._peer_cw_window(stub)
    a.extra = occupant(seconds=window + 5.0)  # still busy when the wait ends
    a.station.start_session(stub, "receiver")
    run_until([a], lambda: a.rig.ptt_log, window + 20.0)
    assert a.ptt_times(True)[0] > 10.5 + window + 5.0  # held until the occupant left


def test_busy_override_covers_one_over_and_retries_are_held(tmp_path):
    # re-review R1: the segment override lasts the session, the busy override one over
    clock = ManualClock()
    a = Node(tmp_path, "ZL4DOG", clock, segments=_verified())  # dial 14100: outside
    warm([a])
    a.station.override_guards_once()
    a.station.connect("ZL2BBB", str(picture(tmp_path)), SizePreset.SMALL, 60)
    run([a], 5.0)
    assert len(a.ptt_times(True)) == 1  # CONNECT #1 went (segment overridden)
    a.extra = occupant(seconds=25.0)  # the channel turns busy before the retry
    run([a], 15.0)  # connect wait (10.08 s) expires: CONNECT #2 is due
    assert len(a.ptt_times(True)) == 1  # the retry is held by the busy check
    assert any(e.reason == "channel busy" for e in a.of(Blocked))
    run_until([a], lambda: len(a.ptt_times(True)) == 2, 30.0)  # sent once clear
    assert not any("digital segment" in e.reason for e in a.of(Blocked))