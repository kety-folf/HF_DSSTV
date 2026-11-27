"""Live sound-card audio (PortAudio through ``sounddevice``) as a station AudioPort.

Input: the PortAudio callback only copies mono float32 at the stream rate into a
lock-protected ring (60 s by default; when full the oldest audio is dropped and
an overrun is logged). ``read()`` runs on the poll thread and decimates what has
arrived to 8 kHz with a stateful ``StreamingDecimator``, so block edges leave no
artefacts (Ruling R16).

Output: ``play()`` resamples the whole over to the stream rate in one go
(``from_modem_rate``) and hands it to an always-running output stream whose
callback copies it out block by block, so ``play`` never blocks ``poll()``.
``is_playing()`` stays True until the last sample has left the device buffer
(the stream's reported output latency).

``sounddevice`` is imported on first use, so this module imports on a machine
without PortAudio; the error then comes as a one-line ``AudioError``.
"""
from __future__ import annotations

import logging
import threading
import time

import numpy as np

from hf_dsstv.audio.resample import StreamingDecimator, from_modem_rate
from hf_dsstv.modem.params import FS

log = logging.getLogger(__name__)

STREAM_RATE = 48000
RING_S = 60.0


class AudioError(Exception):
    """A one-line, human-readable sound-card problem."""


def _backend(backend=None):
    if backend is not None:
        return backend
    try:
        import sounddevice
    except (ImportError, OSError) as e:  # OSError: the PortAudio library is missing
        raise AudioError(f"sound card support is not available: {e}") from None
    return sounddevice


def _one_line(e: BaseException) -> str:
    return " ".join(str(e).split()) or type(e).__name__


_PENDING = object()


def _bounded(fn, timeout_s: float):
    """Run ``fn()`` on a daemon thread and wait at most ``timeout_s``.

    Returns ``(finished, result)``; an exception from ``fn`` is re-raised here.
    PortAudio's start/abort/close can block for ever on some drivers (MME,
    virtual cables): a stuck call is left behind on its daemon thread, which
    never stops the process from exiting.
    """
    box = {"result": _PENDING}

    def run():
        try:
            box["result"] = fn()
        except BaseException as e:  # noqa: BLE001 - handed to the caller
            box["error"] = e
    t = threading.Thread(target=run, name="hf_dsstv-portaudio", daemon=True)
    t.start()
    t.join(timeout_s)
    if t.is_alive():
        return False, None
    if "error" in box:
        raise box["error"]
    return True, box["result"]


def list_devices(backend=None) -> list[dict]:
    """Every PortAudio device: name, index, max input/output channels, default
    sample rate, host API name and whether it is the default input/output."""
    sd = _backend(backend)
    try:
        devs = list(sd.query_devices())
        apis = list(sd.query_hostapis())
        default_in, default_out = (list(sd.default.device) + [None, None])[:2]
    except Exception as e:
        raise AudioError(f"cannot list sound devices: {_one_line(e)}") from None
    out = []
    for i, d in enumerate(devs):
        idx = int(d.get("index", i))
        api = d.get("hostapi")
        api_name = apis[api]["name"] if isinstance(api, int) and 0 <= api < len(apis) else ""
        out.append({
            "name": str(d["name"]),
            "index": idx,
            "max_input_channels": int(d["max_input_channels"]),
            "max_output_channels": int(d["max_output_channels"]),
            "default_samplerate": float(d["default_samplerate"]),
            "hostapi": api_name,
            "default_input": idx == default_in,
            "default_output": idx == default_out,
        })
    return out


def match_device(spec: str | int | None, devices: list[dict], kind: str) -> int | None:
    """Device index for ``spec``: None = the system default (returns None); an
    int or a string of digits = that index; any other string = the first device
    whose name contains it, ignoring case (an exact name wins). Only devices with
    channels of ``kind`` ("input" or "output") qualify."""
    key = "max_input_channels" if kind == "input" else "max_output_channels"
    if spec is None or (isinstance(spec, str) and not spec.strip()):
        return None
    if isinstance(spec, int) or (isinstance(spec, str) and spec.strip().isdigit()):
        idx = int(spec)
        d = next((d for d in devices if d["index"] == idx), None)
        if d is None:
            raise AudioError(f"no sound device with index {idx} (see: devices)")
        if d[key] <= 0:
            raise AudioError(f"sound device {idx} ({d['name']}) has no {kind}s")
        return idx
    want = str(spec).strip().lower()
    usable = [d for d in devices if d[key] > 0]
    exact = [d for d in usable if d["name"].strip().lower() == want]
    found = exact or [d for d in usable if want in d["name"].lower()]
    if not found:
        raise AudioError(f"no sound {kind} matching {str(spec)!r} (see: devices)")
    return found[0]["index"]


class RingBuffer:
    """Thread-safe float32 FIFO of fixed capacity; writing into a full ring drops
    the oldest samples and adds them to ``dropped``."""

    def __init__(self, capacity: int):
        self.capacity = max(1, int(capacity))
        self._buf = np.zeros(self.capacity, dtype=np.float32)
        self._start = 0
        self._len = 0
        self.dropped = 0
        self._lock = threading.Lock()

    def write(self, x) -> None:
        x = np.asarray(x, dtype=np.float32).ravel()
        with self._lock:
            if x.size >= self.capacity:
                self.dropped += self._len + x.size - self.capacity
                self._buf[:] = x[-self.capacity:]
                self._start, self._len = 0, self.capacity
                return
            over = self._len + x.size - self.capacity
            if over > 0:
                self.dropped += over
                self._start = (self._start + over) % self.capacity
                self._len -= over
            w = (self._start + self._len) % self.capacity
            k = min(x.size, self.capacity - w)
            self._buf[w:w + k] = x[:k]
            self._buf[:x.size - k] = x[k:]
            self._len += x.size

    def read(self) -> np.ndarray:
        with self._lock:
            n, s = self._len, self._start
            if s + n <= self.capacity:
                out = self._buf[s:s + n].copy()
            else:
                out = np.concatenate([self._buf[s:], self._buf[:s + n - self.capacity]])
            self._start, self._len = 0, 0
            return out


class SoundDeviceAudio:
    """AudioPort on real sound cards: 8 kHz float32 in and out, streams at 48 kHz.

    ``input_device`` / ``output_device``: None for the system default, an index,
    or a case-insensitive part of the device name (see ``list_devices``).
    Opening a device that refuses the rate (or is missing) raises AudioError.
    ``backend`` and ``clock`` exist for tests (a fake sounddevice module).

    Stream start, stop/abort and close each run under a ``TEARDOWN_S`` bound
    (a daemon thread): a start that hangs is an AudioError, a teardown that
    hangs logs a one-line warning and ``close()`` returns anyway.
    """

    TEARDOWN_S = 2.0

    def __init__(self, input_device: str | int | None, output_device: str | int | None,
                 rate: int = STREAM_RATE, *, backend=None, clock=time.monotonic,
                 ring_s: float = RING_S):
        rate = int(rate)
        if rate <= 0 or rate % FS:
            raise ValueError(f"stream rate must be a multiple of {FS} Hz, not {rate}")
        self.rate = rate
        self._sd = sd = _backend(backend)
        self._clock = clock
        self._ring = RingBuffer(int(ring_s * rate))
        self._dec = StreamingDecimator(rate)
        self._seen_dropped = 0
        self.input_overruns = 0
        self._lock = threading.Lock()
        self._buf: np.ndarray | None = None
        self._pos = 0
        self._done_at: float | None = None
        self._in = self._out = None
        devices = list_devices(sd)
        in_idx = match_device(input_device, devices, "input")
        out_idx = match_device(output_device, devices, "output")
        try:
            self._in = self._open(sd.InputStream, "input", input_device, in_idx, self._in_cb)
            self._out = self._open(sd.OutputStream, "output", output_device, out_idx,
                                   self._out_cb)
            self._latency = float(getattr(self._out, "latency", 0.0) or 0.0)
        except BaseException:
            self.close()
            raise

    def _open(self, factory, kind, spec, idx, cb):
        name = "default" if spec is None else str(spec)
        what = f"sound {kind} {name!r} at {self.rate} Hz mono"
        try:
            s = factory(device=idx, samplerate=self.rate, channels=1, dtype="float32",
                        callback=cb)
        except Exception as e:
            raise AudioError(f"cannot open {what}: {_one_line(e)}") from None
        try:
            started, _ = _bounded(s.start, self.TEARDOWN_S)
        except Exception as e:
            self._teardown(s, kind)
            raise AudioError(f"cannot start {what}: {_one_line(e)}") from None
        if not started:
            self._teardown(s, kind)
            raise AudioError(f"{what} did not start within {self.TEARDOWN_S:g} s "
                             "(driver not responding)")
        return s

    def _teardown(self, s, kind: str) -> None:
        """abort + close one stream, each bounded; never raises or blocks for long."""
        for step in ("abort", "close"):
            fn = getattr(s, step, None)
            if fn is None:
                continue
            try:
                done, _ = _bounded(fn, self.TEARDOWN_S)
            except Exception as e:
                log.warning("sound %s %s failed: %s", kind, step, _one_line(e))
                continue
            if not done:
                log.warning("sound %s %s did not finish within %g s (driver not "
                            "responding); continuing without it", kind, step, self.TEARDOWN_S)
                return  # the stream is stuck: a further call would only hang too

    # -- PortAudio callbacks (audio thread): copy only
    def _in_cb(self, indata, frames, time_info, status) -> None:
        self._ring.write(indata[:, 0])

    def _out_cb(self, outdata, frames, time_info, status) -> None:
        with self._lock:
            buf = self._buf
            if buf is None:
                outdata.fill(0)
                return
            n = min(frames, buf.size - self._pos)
            outdata[:n, 0] = buf[self._pos:self._pos + n]
            outdata[n:] = 0
            self._pos += n
            if self._pos >= buf.size:
                self._buf = None
                self._done_at = self._clock() + self._latency + n / self.rate

    # -- AudioPort (poll thread)
    def read(self) -> np.ndarray:
        x = self._ring.read()
        dropped = self._ring.dropped
        if dropped > self._seen_dropped:
            self.input_overruns += 1
            log.warning("audio input overrun: dropped %.1f s of the oldest audio",
                        (dropped - self._seen_dropped) / self.rate)
            self._seen_dropped = dropped
        return self._dec.process(x)

    def play(self, samples_8k) -> None:
        y = from_modem_rate(np.asarray(samples_8k, dtype=np.float32).ravel(), self.rate)
        y = np.clip(y, -1.0, 1.0).astype(np.float32)
        with self._lock:
            self._buf, self._pos, self._done_at = (y if y.size else None), 0, None

    def is_playing(self) -> bool:
        with self._lock:
            if self._buf is not None:
                return True
            return self._done_at is not None and self._clock() < self._done_at

    def stop(self) -> None:
        with self._lock:
            self._buf, self._pos, self._done_at = None, 0, None

    def close(self) -> None:
        self.stop()  # our own buffers only: never blocks
        for attr, kind in (("_out", "output"), ("_in", "input")):
            s = getattr(self, attr, None)
            setattr(self, attr, None)
            if s is not None:
                self._teardown(s, kind)
