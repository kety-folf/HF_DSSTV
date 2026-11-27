"""Live sound-card audio.

Most tests drive ``SoundDeviceAudio`` through a fake ``sounddevice`` module whose
streams never touch PortAudio; the test calls the stream callbacks itself. Only
the ``hardware``-marked tests at the end open real devices, and they are
deselected by default (``-m hardware`` to run them).
"""
import logging
import subprocess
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

    def start(self):
        self.started = True

    def stop(self):
        self.started = False

    def abort(self):
        self.started = False

    def close(self):
        self.closed = True


class FakeSD:
    PortAudioError = FakePortAudioError

    def __init__(self, devices=DEVICES):
        self.devices = devices
        self.streams: list[FakeStream] = []
        self.refuse: dict[str, str] = {}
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


# ---------------------------------------------------------------- real hardware
@pytest.mark.hardware
def test_list_devices_real():
    devs = list_devices()
    assert isinstance(devs, list)
    for d in devs:
        assert {"name", "index", "max_input_channels", "max_output_channels",
                "default_samplerate"} <= set(d)


@pytest.mark.hardware
def test_loopback_device_tone_real():
    """Only on a machine with a loopback device (e.g. VB-Audio CABLE): never the rig."""
    import time
    devs = list_devices()
    loop_names = ("cable", "loopback", "vb-audio")
    outs = [d for d in devs if d["max_output_channels"] > 0
            and any(k in d["name"].lower() for k in loop_names)]
    ins = [d for d in devs if d["max_input_channels"] > 0
           and any(k in d["name"].lower() for k in loop_names)]
    if not outs or not ins:
        pytest.skip("no loopback sound device")
    a = SoundDeviceAudio(ins[0]["index"], outs[0]["index"])
    try:
        a.read()
        tone = (0.3 * np.sin(2 * np.pi * 1500 * np.arange(8000) / 8000)).astype(np.float32)
        a.play(tone)
        t0 = time.monotonic()
        while a.is_playing() and time.monotonic() - t0 < 5:
            time.sleep(0.05)
        time.sleep(0.3)
        y = a.read()
    finally:
        a.close()
    assert y.size > 8000 * 0.9
    spec = np.abs(np.fft.rfft(y))
    f = np.fft.rfftfreq(y.size, 1 / 8000)
    assert abs(f[np.argmax(spec)] - 1500) < 20
