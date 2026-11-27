"""Live sound-card audio.

Most tests drive ``SoundDeviceAudio`` through a fake ``sounddevice`` module whose
streams never touch PortAudio; the test calls the stream callbacks itself. Only
the ``hardware``-marked tests at the end open real devices, and they are
deselected by default (``-m hardware`` to run them).
"""
import logging
import subprocess
import threading
import time
import sys
from types import SimpleNamespace

import numpy as np
import pytest

from hf_dsstv.audio.live import (
    AudioError, RingBuffer, SoundDeviceAudio, list_devices, match_device,
)
from hf_dsstv.audio.resample import StreamingDecimator, from_modem_rate

DEVICES = [
    {"name": "Microsoft Sound Mapper - Input", "index": 0, "max_input_channels": 2,
     "max_output_channels": 0, "default_samplerate": 44100.0},
    {"name": "Microphone (USB Audio CODEC )", "index": 1, "max_input_channels": 2,
     "max_output_channels": 0, "default_samplerate": 48000.0},
    {"name": "Speakers (USB Audio CODEC )", "index": 2, "max_input_channels": 0,
     "max_output_channels": 2, "default_samplerate": 48000.0},
    {"name": "Speakers (Realtek(R) Audio)", "index": 3, "max_input_channels": 0,
     "max_output_channels": 2, "default_samplerate": 48000.0},
]


# ---------------------------------------------------------------- fake sounddevice
class FakePortAudioError(Exception):
    pass


class FakeStream:
    def __init__(self, sd, kind, device=None, samplerate=None, channels=None, dtype=None,
                 callback=None, **kw):
        if sd.refuse.get(kind):
            raise FakePortAudioError(sd.refuse[kind])
        self.sd, self.kind, self.device = sd, kind, device
        self.samplerate, self.channels, self.dtype = samplerate, channels, dtype
        self.callback = callback
        self.latency = 0.05
        self.started = self.closed = False
        sd.streams.append(self)

    def _maybe_hang(self, what):
        if what in self.sd.hang:
            threading.Event().wait()  # blocks forever, like a stuck MME driver

    def start(self):
        self._maybe_hang("start")
        self.started = True

    def stop(self):
        self._maybe_hang("stop")
        self.started = False

    def abort(self):
        self._maybe_hang("abort")
        self.started = False

    def close(self):
        self._maybe_hang("close")
        self.closed = True


class FakeSD:
    PortAudioError = FakePortAudioError

    def __init__(self, devices=DEVICES):
        self.devices = devices
        self.streams: list[FakeStream] = []
        self.refuse: dict[str, str] = {}
        self.hang: set[str] = set()  # stream methods that never return
        self.default = SimpleNamespace(device=[1, 2])

    def query_devices(self):
        return [dict(d, hostapi=0) for d in self.devices]

    def query_hostapis(self):
        return [{"name": "MME"}]

    def InputStream(self, **kw):
        return FakeStream(self, "input", **kw)

    def OutputStream(self, **kw):
        return FakeStream(self, "output", **kw)


class FakeTime:
    def __init__(self):
        self.t = 100.0

    def __call__(self):
        return self.t


def flags(**kw):
    return SimpleNamespace(input_overflow=False, output_underflow=False, **kw)


def make_audio(sd=None, **kw):
    sd = sd or FakeSD()
    clock = FakeTime()
    a = SoundDeviceAudio("usb audio codec", "usb audio", backend=sd, clock=clock, **kw)
    ins = next(s for s in sd.streams if s.kind == "input")
    outs = next(s for s in sd.streams if s.kind == "output")
    return a, sd, clock, ins, outs


def run_output(stream, frames=480):
    out = np.zeros((frames, 1), dtype=np.float32)
    stream.callback(out, frames, None, flags())
    return out[:, 0].copy()


# ---------------------------------------------------------------- devices
def test_match_device_by_substring_index_and_kind():
    assert match_device(None, DEVICES, "input") is None
    assert match_device("usb audio", DEVICES, "input") == 1
    assert match_device("USB AUDIO", DEVICES, "output") == 2
    assert match_device("realtek", DEVICES, "output") == 3
    assert match_device(1, DEVICES, "input") == 1
    assert match_device("3", DEVICES, "output") == 3
    with pytest.raises(AudioError, match="no sound input"):
        match_device("realtek", DEVICES, "input")  # output-only device
    with pytest.raises(AudioError, match="nonesuch"):
        match_device("nonesuch", DEVICES, "output")
    with pytest.raises(AudioError):
        match_device(2, DEVICES, "input")  # index exists, but has no inputs
    with pytest.raises(AudioError):
        match_device(99, DEVICES, "input")


def test_match_device_prefers_exact_name():
    devs = [dict(DEVICES[1], name="USB Audio CODEC 2", index=0), dict(DEVICES[1], index=1,
                                                                    name="USB Audio CODEC")]
    assert match_device("usb audio codec", devs, "input") == 1


def test_list_devices_with_fake_backend():
    devs = list_devices(backend=FakeSD())
    assert [d["index"] for d in devs] == [0, 1, 2, 3]
    d = devs[1]
    assert d["name"] == "Microphone (USB Audio CODEC )"
    assert (d["max_input_channels"], d["max_output_channels"]) == (2, 0)
    assert d["default_samplerate"] == 48000.0
    assert d["hostapi"] == "MME"
    assert d["default_input"] and not d["default_output"]
    assert devs[2]["default_output"]


def test_import_does_not_load_sounddevice():
    code = "import sys, hf_dsstv.audio.live; print('sounddevice' in sys.modules)"
    r = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, check=True)
    assert r.stdout.strip() == "False"


# ---------------------------------------------------------------- ring buffer
def test_ring_buffer_drops_oldest_and_counts(caplog):
    r = RingBuffer(10)
    r.write(np.arange(6, dtype=np.float32))
    r.write(np.arange(6, 12, dtype=np.float32))
    assert r.dropped == 2
    assert r.read().tolist() == list(range(2, 12))
    assert r.read().size == 0
    r.write(np.arange(25, dtype=np.float32))  # bigger than the whole ring
    assert r.dropped == 2 + 15
    assert r.read().tolist() == list(range(15, 25))


# ---------------------------------------------------------------- SoundDeviceAudio
def test_streams_open_at_48k_mono_float32_on_matched_devices():
    a, sd, _, ins, outs = make_audio()
    assert (ins.device, ins.samplerate, ins.channels, ins.dtype) == (1, 48000, 1, "float32")
    assert (outs.device, outs.samplerate, outs.channels, outs.dtype) == (2, 48000, 1, "float32")
    assert ins.started and outs.started
    a.close()
    assert ins.closed and outs.closed
    a.close()  # idempotent


def test_default_devices_when_none():
    sd = FakeSD()
    SoundDeviceAudio(None, None, backend=sd, clock=FakeTime())
    assert [s.device for s in sd.streams] == [None, None]


def test_refused_rate_is_one_line_error_and_closes_input():
    sd = FakeSD()
    sd.refuse["output"] = "Invalid sample rate"
    with pytest.raises(AudioError) as e:
        SoundDeviceAudio(1, 2, backend=sd, clock=FakeTime())
    msg = str(e.value)
    assert "\n" not in msg and "48000" in msg and "output" in msg
    ins = next(s for s in sd.streams if s.kind == "input")
    assert ins.closed


def test_bad_rate_rejected():
    with pytest.raises(ValueError):
        SoundDeviceAudio(1, 2, rate=44100, backend=FakeSD(), clock=FakeTime())


def test_read_decimates_callback_blocks_to_8k():
    a, sd, _, ins, _ = make_audio()
    rng = np.random.default_rng(3)
    x = rng.normal(0, 0.1, 48000).astype(np.float32)
    got = []
    for i in range(0, x.size, 480):
        ins.callback(x[i:i + 480].reshape(-1, 1), 480, None, flags())
        if i % 4800 == 0:
            got.append(a.read())  # the poll thread reads at random moments
    got.append(a.read())
    y = np.concatenate(got)
    assert y.dtype == np.float32 and y.size == 8000
    assert np.max(np.abs(y - StreamingDecimator(48000).process(x))) < 1e-6


def test_input_overrun_drops_oldest_and_logs(caplog):
    a, sd, _, ins, _ = make_audio(ring_s=0.1)  # 4800 samples at 48 kHz
    for _ in range(20):
        ins.callback(np.zeros((480, 1), np.float32), 480, None, flags())
    with caplog.at_level(logging.WARNING, logger="hf_dsstv.audio.live"):
        y = a.read()
    assert y.size == 800
    assert any("overrun" in r.getMessage() for r in caplog.records)
    assert a.input_overruns == 1


def test_play_resamples_and_does_not_block():
    a, sd, clock, _, outs = make_audio()
    x = np.sin(2 * np.pi * 1500 * np.arange(800) / 8000).astype(np.float32) * 0.5
    assert not a.is_playing()
    a.play(x)  # returns at once: nothing is written until the stream asks
    assert a.is_playing()
    expected = from_modem_rate(x, 48000)
    got = np.concatenate([run_output(outs) for _ in range(expected.size // 480 + 2)])
    assert np.allclose(got[:expected.size], expected, atol=1e-6)
    assert not np.any(got[expected.size:])
    # the last block is still in the device buffer for the stream latency
    assert a.is_playing()
    clock.t += 0.06
    assert not a.is_playing()
    assert not np.any(run_output(outs))  # silence when idle


def test_stop_ends_playback_at_once():
    a, sd, clock, _, outs = make_audio()
    a.play(np.ones(8000, np.float32) * 0.1)
    run_output(outs)
    a.stop()
    assert not a.is_playing()
    assert not np.any(run_output(outs))


def test_play_clips_to_full_scale():
    a, sd, clock, _, outs = make_audio()
    a.play(np.full(80, 3.0, np.float32))
    assert np.max(np.abs(run_output(outs))) <= 1.0


def test_close_stops_playback():
    a, sd, clock, ins, outs = make_audio()
    a.play(np.ones(8000, np.float32) * 0.1)
    a.close()
    assert not a.is_playing() and outs.closed and ins.closed



# ---------------------------------------------------------------- bounded teardown
@pytest.fixture
def short_bound(monkeypatch):
    monkeypatch.setattr(SoundDeviceAudio, "TEARDOWN_S", 0.3)


@pytest.mark.parametrize("stuck", [("abort",), ("close",), ("abort", "close")])
def test_close_returns_within_bound_when_portaudio_hangs(short_bound, caplog, stuck):
    a, sd, _, ins, outs = make_audio()
    sd.hang.update(stuck)
    t0 = time.monotonic()
    with caplog.at_level(logging.WARNING, logger="hf_dsstv.audio.live"):
        a.close()
    assert time.monotonic() - t0 < 2 * 0.3 + 0.5
    assert any("did not" in r.getMessage() for r in caplog.records)
    assert all("\n" not in r.getMessage() for r in caplog.records)
    assert not a.is_playing()
    a.close()  # a second close returns at once too
    assert time.monotonic() - t0 < 2 * 0.3 + 0.6


def test_stream_start_that_hangs_is_an_audio_error_within_bound(short_bound):
    sd = FakeSD()
    sd.hang.add("start")
    t0 = time.monotonic()
    with pytest.raises(AudioError, match="did not start"):
        SoundDeviceAudio(1, 2, backend=sd, clock=FakeTime())
    assert time.monotonic() - t0 < 3 * 0.3 + 0.5


def test_default_teardown_bound_is_about_two_seconds():
    assert 1.0 <= SoundDeviceAudio.TEARDOWN_S <= 3.0


# ---------------------------------------------------------------- real hardware
# Opt-in only: set HF_DSSTV_TEST_LOOPBACK_DEVICE to the EXACT name (or index) of a
# loopback device that feeds nothing (e.g. a virtual audio cable), and run
# ``pytest -m hardware``. The tests never pick a device by substring or use the
# system default, and every real-device step runs under an overall timeout.
LOOPBACK_ENV = "HF_DSSTV_TEST_LOOPBACK_DEVICE"
HW_TIMEOUT_S = 30.0


def _within(timeout_s, fn):
    """Run ``fn`` on a daemon thread; fail the test if it takes longer."""
    box = {}

    def run():
        try:
            box["value"] = fn()
        except BaseException as e:  # noqa: BLE001 - re-raised on the test thread
            box["error"] = e
    t = threading.Thread(target=run, daemon=True)
    t.start()
    t.join(timeout_s)
    if t.is_alive():
        pytest.fail(f"real-device step did not finish within {timeout_s:g} s")
    if "error" in box:
        raise box["error"]
    return box.get("value")


def _named_loopback(devs):
    """(input index, output index) of the device named exactly in the env var."""
    import os
    want = os.environ.get(LOOPBACK_ENV, "").strip()
    if not want:
        pytest.skip(f"set {LOOPBACK_ENV} to the exact name or index of a loopback device")

    def pick(kind):
        key = f"max_{kind}_channels"
        if want.isdigit():
            hits = [d for d in devs if d["index"] == int(want) and d[key] > 0]
        else:
            hits = [d for d in devs if d["name"].strip().lower() == want.lower() and d[key] > 0]
        if not hits:
            pytest.fail(f"{LOOPBACK_ENV}={want!r}: no {kind} device with exactly that name")
        return hits[0]["index"]
    return pick("input"), pick("output")


def _play_and_record(x8k, extra_s=0.5):
    devs = _within(HW_TIMEOUT_S, list_devices)
    i, o = _named_loopback(devs)

    def body():
        a = SoundDeviceAudio(i, o)
        try:
            a.read()
            a.play(x8k)
            t0 = time.monotonic()
            while a.is_playing() and time.monotonic() - t0 < x8k.size / 8000 + 5:
                time.sleep(0.05)
            time.sleep(extra_s)
            return a.read()
        finally:
            a.close()  # bounded (TEARDOWN_S)
    return _within(HW_TIMEOUT_S + x8k.size / 8000, body)


@pytest.mark.hardware
def test_list_devices_real():
    devs = _within(HW_TIMEOUT_S, list_devices)
    assert isinstance(devs, list)
    for d in devs:
        assert {"name", "index", "max_input_channels", "max_output_channels",
                "default_samplerate"} <= set(d)


@pytest.mark.hardware
def test_loopback_device_tone_real():
    tone = (0.3 * np.sin(2 * np.pi * 1500 * np.arange(8000) / 8000)).astype(np.float32)
    y = _play_and_record(tone)
    assert y.size > 8000 * 0.9
    spec = np.abs(np.fft.rfft(y))
    f = np.fft.rfftfreq(y.size, 1 / 8000)
    assert abs(f[np.argmax(spec)] - 1500) < 20


@pytest.mark.hardware
def test_loopback_device_frame_decodes_real():
    from hf_dsstv.link.control import Over
    from hf_dsstv.modem.frames import FrameReceiver, build_frame
    from hf_dsstv.session.common import control_frame
    prof, fc, pkts = control_frame(Over("ZL1AAA", "ZL2BBB", 7, 1))
    pkt = pkts[0]
    x = build_frame(prof, fc, pkts, 1500.0).astype(np.float64)
    x = (0.5 * x / np.max(np.abs(x))).astype(np.float32)
    x = np.concatenate([np.zeros(4000, np.float32), x, np.zeros(4000, np.float32)])
    y = _play_and_record(x, extra_s=1.0)
    frx = FrameReceiver(1500.0)
    frames = frx.feed(y) + frx.flush()
    assert len(frames) == 1
    from hf_dsstv.link.control import from_packet
    from hf_dsstv.link.packets import unpack_packet
    assert from_packet(unpack_packet(bytes(frames[0].payloads[0]))) == from_packet(
        unpack_packet(bytes(pkt)))
