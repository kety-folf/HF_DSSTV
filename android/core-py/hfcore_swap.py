"""pytest plugin: run the desktop test suite with the Rust modem (hfcore_py) swapped in.

    pytest -p hfcore_swap tests

At ``pytest_configure`` the Python modem entry points are replaced by wrappers around
``hfcore_py`` (the PyO3 build of the Rust ``hfcore`` crate). Nothing in ``hf_dsstv/`` or
``tests/`` is edited; the swap is a monkeypatch of module attributes (the source module
and every ``from x import name`` copy already in ``sys.modules``).

Swapped (the Rust implementation does the work):
    hf_dsstv.modem.ldpc.LdpcCode            encode / decode (subclass: H, k, rate... stay Python)
    hf_dsstv.modem.frames.build_frame
    hf_dsstv.modem.frames.FrameReceiver     feed / flush / buffered_samples
    hf_dsstv.audio.resample.to_modem_rate, from_modem_rate, StreamingDecimator.process
    hf_dsstv.picture.fountain.FountainEncoder, FountainDecoder
    hf_dsstv.picture.transfer.plan_broadcast, estimate_airtime_s, TransferReceiver

Wrappers return what the Python functions return (float32 / float64 numpy arrays, the
Python ``DecodedFrame`` / ``Profile`` / ``FrameClass`` / transfer-event dataclasses). Inputs
the Rust core does not cover (the former pilot spacing 5, custom Profiles, 2-D or empty
audio, unusual rates, header values out of range) are handed to the original Python
function, and counted; the summary at the end of the run lists the Rust calls and the
fallbacks per entry point.

``_verify`` fails the session at start-up if any patched name does not resolve to its
wrapper (so a silent no-op swap cannot pass).
"""
from __future__ import annotations

import collections
import importlib
import sys

import numpy as np

import hfcore_py  # noqa: F401  (ImportError here = extension not built: see README.md)

from hf_dsstv.audio import resample as _resample_mod
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem import frames as _frames_mod
from hf_dsstv.modem import ldpc as _ldpc_mod
from hf_dsstv.modem import params as _params
from hf_dsstv.modem.ofdm_tx import _bins
from hf_dsstv.picture import fountain as _fountain_mod
from hf_dsstv.picture import transfer as _transfer_mod

RUST = collections.Counter()
FALLBACK = collections.Counter()

_PY = {  # the originals, kept for delegation and for the leftover check
    "LdpcCode": _ldpc_mod.LdpcCode,
    "build_frame": _frames_mod.build_frame,
    "FrameReceiver": _frames_mod.FrameReceiver,
    "to_modem_rate": _resample_mod.to_modem_rate,
    "from_modem_rate": _resample_mod.from_modem_rate,
    "StreamingDecimator": _resample_mod.StreamingDecimator,
    "FountainEncoder": _fountain_mod.FountainEncoder,
    "FountainDecoder": _fountain_mod.FountainDecoder,
    "plan_broadcast": _transfer_mod.plan_broadcast,
    "estimate_airtime_s": _transfer_mod.estimate_airtime_s,
    "TransferReceiver": _transfer_mod.TransferReceiver,
}
_DenseSpacing = _params.PILOT_SPACING  # the only layout the Rust receiver/transmitter has


def _standard(profile) -> bool:
    """A profile the Rust core knows: a stock one, dense layout."""
    return _params.PROFILE_BY_ID.get(getattr(profile, "id", None)) == profile and profile.pilot_spacing == 3


# ------------------------------------------------------------------------------ LDPC
class RustLdpcCode(_PY["LdpcCode"]):
    def encode(self, info):
        info = np.asarray(info, dtype=np.uint8)
        if info.shape != (self.k,):
            raise ValueError(f"info must have shape ({self.k},)")
        RUST["LdpcCode.encode"] += 1
        return hfcore_py.ldpc_encode(self.rate, np.ascontiguousarray(info))

    def decode(self, llr, max_iter: int = 50):
        L = np.array(llr, dtype=np.float64)
        if L.shape != (self.n,):
            raise ValueError(f"llr must have shape ({self.n},)")
        RUST["LdpcCode.decode"] += 1
        bits, ok = hfcore_py.ldpc_decode(self.rate, L, int(max_iter))
        return bits, bool(ok)


# ------------------------------------------------------------------------------ frames
def build_frame(profile, frame_class, payloads, center_hz=_params.DEFAULT_CENTER_HZ):
    if not _standard(profile):
        FALLBACK["build_frame"] += 1
        return _PY["build_frame"](profile, frame_class, payloads, center_hz)
    RUST["build_frame"] += 1
    return hfcore_py.build_frame(profile.id, int(frame_class), [bytes(p) for p in payloads], float(center_hz))


def _decoded(t):
    pid, fc, payloads, snr, foff, start, cells = t
    return _frames_mod.DecodedFrame(_params.PROFILE_BY_ID[pid], FrameClass(fc), list(payloads),
                                    snr, foff, start, cells=cells)


class RustFrameReceiver:
    def __new__(cls, center_hz=_params.DEFAULT_CENTER_HZ, pilot_spacing=_params.PILOT_SPACING):
        if int(pilot_spacing) != _DenseSpacing:  # the former layout exists only in Python
            FALLBACK["FrameReceiver(pilot_spacing!=3)"] += 1
            return _PY["FrameReceiver"](center_hz, pilot_spacing)
        return object.__new__(cls)

    def __init__(self, center_hz=_params.DEFAULT_CENTER_HZ, pilot_spacing=_params.PILOT_SPACING):
        _bins(center_hz)  # validates the centre frequency, as the Python constructor does
        self.center_hz = float(center_hz)
        self.pilot_spacing = int(pilot_spacing)
        self._rx = hfcore_py.FrameReceiver(self.center_hz)

    def buffered_samples(self) -> int:
        return self._rx.buffered_samples()

    def feed(self, samples):
        x = np.asarray(samples, dtype=np.float64).ravel()
        if x.size == 0:
            return []
        RUST["FrameReceiver.feed"] += 1
        return [_decoded(t) for t in self._rx.feed(np.ascontiguousarray(x))]

    def flush(self):
        RUST["FrameReceiver.flush"] += 1
        return [_decoded(t) for t in self._rx.flush()]


# ------------------------------------------------------------------------------ resample
def _plain_rate(rate) -> bool:
    return isinstance(rate, (int, np.integer)) and not isinstance(rate, bool) and 0 < rate <= 2_000_000


def to_modem_rate(x, rate):
    x = np.asarray(x, dtype=np.float64)
    if x.ndim == 2:
        x = x.mean(axis=1)
    if x.ndim != 1 or x.size == 0 or not _plain_rate(rate):
        FALLBACK["to_modem_rate"] += 1
        return _PY["to_modem_rate"](x, rate)
    RUST["to_modem_rate"] += 1
    return hfcore_py.to_modem_rate(np.ascontiguousarray(x), int(rate))


def from_modem_rate(x, rate=48000):
    x = np.asarray(x, dtype=np.float64)
    if x.ndim != 1 or x.size == 0 or not _plain_rate(rate):
        FALLBACK["from_modem_rate"] += 1
        return _PY["from_modem_rate"](x, rate)
    RUST["from_modem_rate"] += 1
    return hfcore_py.from_modem_rate(np.ascontiguousarray(x), int(rate))


class RustStreamingDecimator(_PY["StreamingDecimator"]):
    def __init__(self, rate_in: int = 48000):
        super().__init__(rate_in)  # validates; sets rate_in, factor, delay_samples
        self._rs = hfcore_py.StreamingDecimator(self.rate_in)

    def process(self, x):
        x = np.asarray(x, dtype=np.float64).ravel()
        if not x.size:
            return np.zeros(0, dtype=np.float32)
        RUST["StreamingDecimator.process"] += 1
        return self._rs.process(np.ascontiguousarray(x))


# ------------------------------------------------------------------------------ fountain
class RustFountainEncoder:
    def __init__(self, data: bytes, symbol_size: int):
        if not data:
            raise ValueError("data must be non-empty")
        self._symbol_size = symbol_size
        self._enc = hfcore_py.FountainEncoder(bytes(data), symbol_size)
        self._k = self._enc.k

    @property
    def k(self) -> int:
        return self._k

    @property
    def pool_size(self) -> int:
        return self._enc.pool_size

    def packet(self, esi_order_index: int) -> bytes:
        if not 0 <= esi_order_index < self.pool_size:
            raise IndexError(esi_order_index)
        RUST["FountainEncoder.packet"] += 1
        return self._enc.packet(esi_order_index)


class RustFountainDecoder:
    def __init__(self, transfer_length: int, symbol_size: int):
        self._dec = hfcore_py.FountainDecoder(transfer_length, symbol_size)

    @property
    def received(self) -> int:
        return self._dec.received

    def add(self, packet: bytes):
        RUST["FountainDecoder.add"] += 1
        return self._dec.add(bytes(packet))


# ------------------------------------------------------------------------------ transfer
_ImageHeader = _transfer_mod.ImageHeader


def _htuple(h):
    return (h.from_call, h.to_call, h.transfer_id, h.profile_id, h.width, h.height, h.length,
            h.strip_index, h.strip_count)


def _header(t):
    return _ImageHeader(t[0], t[1], t[2], t[3], t[4], t[5], t[6], strip_index=t[7], strip_count=t[8])


def plan_broadcast(image_bytes, header, redundancy=0.25):
    try:
        ht = _htuple(header)
        RUST["plan_broadcast"] += 1
        plan = hfcore_py.plan_broadcast(bytes(image_bytes), ht, float(redundancy))
    except (OverflowError, TypeError, AttributeError):  # out-of-range field: Python raises its error
        FALLBACK["plan_broadcast"] += 1
        return _PY["plan_broadcast"](image_bytes, header, redundancy)
    return [(FrameClass(fc), list(pkts)) for fc, pkts in plan]


def estimate_airtime_s(n_bytes, header, redundancy):
    try:
        ht = _htuple(header)
        v = hfcore_py.estimate_airtime_s(int(n_bytes), ht, float(redundancy))
    except (OverflowError, TypeError, AttributeError):
        FALLBACK["estimate_airtime_s"] += 1
        return _PY["estimate_airtime_s"](n_bytes, header, redundancy)
    RUST["estimate_airtime_s"] += 1
    return v


class RustTransferReceiver:
    def __init__(self, expire_frames: int = 200) -> None:
        self.expire_frames = expire_frames
        self._rx = hfcore_py.TransferReceiver(int(expire_frames))

    def reset(self) -> None:
        self._rx.reset()

    def forget(self, from_call: str, transfer_id: int) -> None:
        self._rx.forget(from_call, transfer_id)

    def add_frame(self, frame):
        RUST["TransferReceiver.add_frame"] += 1
        out = []
        # Python's receiver reads only .profile and .payloads, and tests pass stand-ins
        # (SimpleNamespace) without the other fields: default them.
        for ev in self._rx.add_frame(frame.profile.id, int(getattr(frame, "frame_class", 0)),
                                     list(frame.payloads), float(getattr(frame, "snr_db", 0.0)),
                                     float(getattr(frame, "freq_offset_hz", 0.0)),
                                     int(getattr(frame, "start_sample", 0))):
            kind = ev[0]
            if kind == "header":
                out.append(_transfer_mod.HeaderReceived(_header(ev[1])))
            elif kind == "progress":
                out.append(_transfer_mod.Progress(ev[1], ev[2], ev[3]))
            elif kind == "complete":
                out.append(_transfer_mod.ImageComplete(ev[1], _header(ev[2]), ev[3]))
            else:
                out.append(_transfer_mod.TransferConflict(ev[1], tuple(ev[2])))
        return out


# ------------------------------------------------------------------------------ install
# (module, name, wrapper); the wrapper is installed in the module and in every
# hf_dsstv module that copied the original with `from ... import name`.
_SWAPS = [
    ("hf_dsstv.modem.ldpc", "LdpcCode", RustLdpcCode, "LdpcCode"),
    ("hf_dsstv.modem.frames", "LdpcCode", RustLdpcCode, "LdpcCode"),
    ("hf_dsstv.modem.frames", "build_frame", build_frame, "build_frame"),
    ("hf_dsstv.modem.frames", "FrameReceiver", RustFrameReceiver, "FrameReceiver"),
    ("hf_dsstv.audio.resample", "to_modem_rate", to_modem_rate, "to_modem_rate"),
    ("hf_dsstv.audio.resample", "from_modem_rate", from_modem_rate, "from_modem_rate"),
    ("hf_dsstv.audio.resample", "StreamingDecimator", RustStreamingDecimator, "StreamingDecimator"),
    ("hf_dsstv.picture.fountain", "FountainEncoder", RustFountainEncoder, "FountainEncoder"),
    ("hf_dsstv.picture.fountain", "FountainDecoder", RustFountainDecoder, "FountainDecoder"),
    ("hf_dsstv.picture.transfer", "FountainEncoder", RustFountainEncoder, "FountainEncoder"),
    ("hf_dsstv.picture.transfer", "FountainDecoder", RustFountainDecoder, "FountainDecoder"),
    ("hf_dsstv.picture.transfer", "plan_broadcast", plan_broadcast, "plan_broadcast"),
    ("hf_dsstv.picture.transfer", "estimate_airtime_s", estimate_airtime_s, "estimate_airtime_s"),
    ("hf_dsstv.picture.transfer", "TransferReceiver", RustTransferReceiver, "TransferReceiver"),
]
_ORIG_TO_NEW = {}
_installed = False


def _install():
    global _installed
    if _installed:
        return
    for modname, name, wrapper, key in _SWAPS:
        _ORIG_TO_NEW[id(_PY[key])] = wrapper
        setattr(importlib.import_module(modname), name, wrapper)
    for mname, mod in list(sys.modules.items()):  # copies made by `from x import name`
        if mod is None or not mname.startswith("hf_dsstv"):
            continue
        for attr, val in list(vars(mod).items()):
            new = _ORIG_TO_NEW.get(id(val))
            if new is not None and val is not new:
                setattr(mod, attr, new)
    _frames_mod._code.cache_clear()  # frames._code caches LdpcCode instances
    _installed = True


def _verify():
    """Fail loudly if the swap did not take (every name -> its wrapper, no stale copies)."""
    for modname, name, wrapper, _ in _SWAPS:
        got = getattr(importlib.import_module(modname), name)
        assert got is wrapper, f"{modname}.{name} is {got!r}, not the Rust wrapper"
    originals = {id(v) for v in _PY.values()}
    for mname, mod in list(sys.modules.items()):
        if mod is None or not mname.startswith("hf_dsstv"):
            continue
        for attr, val in vars(mod).items():
            assert id(val) not in originals, f"{mname}.{attr} still refers to the Python original"
    # the Rust path really runs: a probe through each swapped layer must move its counter
    before = sum(RUST.values())
    code = _frames_mod._code("1/2")
    assert isinstance(code, RustLdpcCode)
    bits = code.encode(np.zeros(code.k, dtype=np.uint8))
    code.decode(np.where(bits == 1, -4.0, 4.0))
    _frames_mod.build_frame(_params.PROFILES["ROBUST"], FrameClass.DATA,
                            [bytes(_params.PROFILES["ROBUST"].info_bytes_per_codeword)])
    assert sum(RUST.values()) >= before + 3, "swapped functions did not reach hfcore_py"
    RUST.clear()


def pytest_configure(config):
    _install()
    _verify()


def pytest_report_header(config):
    return "hfcore_swap: desktop modem entry points run on the Rust hfcore (hfcore_py)"


def pytest_terminal_summary(terminalreporter):
    tr = terminalreporter
    tr.section("hfcore_swap")
    for k, v in sorted(RUST.items()):
        tr.write_line(f"rust     {k}: {v}")
    for k, v in sorted(FALLBACK.items()):
        tr.write_line(f"fallback {k}: {v}")
