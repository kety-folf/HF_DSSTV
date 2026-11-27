"""Test-wide safety net: outside ``hardware``-marked tests nothing may open a
real sound device or serial port, or reach a CAT server (flrig, rigctld) on its
default local port, so nothing can key a transmitter.

Guards carry a ``_hf_dsstv_guard`` marker; tests/test_safety_net.py checks
them. A test may still talk to a server it started itself: connects go through
when the port was bound in the same test.
"""
import socket

import pytest

GUARD = "_hf_dsstv_guard"
CAT_PORTS = (12345, 4532)  # flrig, rigctld defaults
_LOCAL = ("localhost", "::1", "0.0.0.0", "")


def _refuse(what):
    def boom(*args, **kwargs):
        raise AssertionError(f"a test tried to open a real {what}; mark it 'hardware'")
    setattr(boom, GUARD, True)
    return boom


class _LibGuard:
    """Stands in for ``sounddevice._lib``: opening a stream is refused, other
    PortAudio calls (version, device queries) pass through."""

    _hf_dsstv_guard = True
    _REFUSED = ("Pa_OpenStream", "Pa_OpenDefaultStream", "Pa_StartStream")

    def __init__(self, lib):
        object.__setattr__(self, "_real", lib)

    def __getattr__(self, name):
        if name in self._REFUSED:
            raise AssertionError(f"a test tried to open a real sound device ({name}); "
                                 "mark it 'hardware'")
        return getattr(self._real, name)


def _guard_sounddevice(monkeypatch):
    try:
        import sounddevice
    except (ImportError, OSError):  # no PortAudio: nothing to open anyway
        return
    for name in ("InputStream", "OutputStream", "Stream", "RawInputStream",
                 "RawOutputStream", "RawStream", "play", "rec", "playrec"):
        if hasattr(sounddevice, name):
            monkeypatch.setattr(sounddevice, name, _refuse("sound device"))
    if hasattr(sounddevice, "_StreamBase"):
        monkeypatch.setattr(sounddevice._StreamBase, "__init__", _refuse("sound device"))
    if hasattr(sounddevice, "_lib") and not isinstance(sounddevice._lib, _LibGuard):
        monkeypatch.setattr(sounddevice, "_lib", _LibGuard(sounddevice._lib))


def _guard_serial(monkeypatch):
    try:
        import serial
    except ImportError:
        return
    monkeypatch.setattr(serial.Serial, "open", _refuse("serial port"))


def _guard_cat_sockets(monkeypatch):
    bound: set[int] = set()
    real_bind, real_connect = socket.socket.bind, socket.socket.connect
    real_connect_ex = socket.socket.connect_ex

    def is_cat(address) -> bool:
        if not isinstance(address, tuple) or len(address) < 2:
            return False
        host, port = str(address[0]).lower(), address[1]
        local = host in _LOCAL or host.startswith("127.")
        return local and port in CAT_PORTS and port not in bound

    def bind(self, address):
        real_bind(self, address)
        try:
            bound.add(self.getsockname()[1])
        except OSError:
            pass

    def connect(self, address):
        if is_cat(address):
            raise AssertionError(f"a test tried to reach a real CAT server at {address}; "
                                 "mark it 'hardware' or use its own fake server")
        return real_connect(self, address)

    def connect_ex(self, address):
        if is_cat(address):
            raise AssertionError(f"a test tried to reach a real CAT server at {address}; "
                                 "mark it 'hardware' or use its own fake server")
        return real_connect_ex(self, address)

    for fn in (connect, connect_ex):
        setattr(fn, GUARD, True)
    monkeypatch.setattr(socket.socket, "bind", bind)
    monkeypatch.setattr(socket.socket, "connect", connect)
    monkeypatch.setattr(socket.socket, "connect_ex", connect_ex)


@pytest.fixture(autouse=True)
def _no_real_hardware(request, monkeypatch):
    if request.node.get_closest_marker("hardware") is None:
        _guard_sounddevice(monkeypatch)
        _guard_serial(monkeypatch)
        _guard_cat_sockets(monkeypatch)
    yield
