"""The conftest safety net: outside hardware tests nothing reaches a sound
device, a serial port or a CAT server on its default port.

Each test first checks that the guard is installed (a marker attribute), and
only then calls it, so a missing guard fails the test without opening anything.
"""
import socket

import pytest

GUARD = "_hf_dsstv_guard"


def _guarded(obj):
    return getattr(obj, GUARD, False)


def test_sounddevice_public_streams_refused():
    sd = pytest.importorskip("sounddevice")
    for name in ("InputStream", "OutputStream", "Stream"):
        assert _guarded(getattr(sd, name)), name
    with pytest.raises(AssertionError, match="hardware"):
        sd.InputStream(samplerate=48000, channels=1)


def test_sounddevice_private_entry_points_refused():
    sd = pytest.importorskip("sounddevice")
    assert _guarded(sd._StreamBase.__init__)
    with pytest.raises(AssertionError, match="hardware"):
        sd._StreamBase("input", samplerate=48000, channels=1)
    assert _guarded(sd._lib)
    with pytest.raises(AssertionError, match="hardware"):
        sd._lib.Pa_OpenStream
    sd._lib.Pa_GetVersion  # harmless queries still reach PortAudio


def test_serial_open_refused():
    serial = pytest.importorskip("serial")
    assert _guarded(serial.Serial.open)
    with pytest.raises(AssertionError, match="hardware"):
        serial.Serial("COM250")


@pytest.mark.parametrize("host", ["127.0.0.1", "localhost"])
@pytest.mark.parametrize("port", [12345, 4532])
def test_cat_default_ports_refused(host, port):
    assert _guarded(socket.socket.connect) and _guarded(socket.socket.connect_ex)
    s = socket.socket()
    try:
        with pytest.raises(AssertionError, match="hardware"):
            s.connect((host, port))
        with pytest.raises(AssertionError, match="hardware"):
            s.connect_ex((host, port))
    finally:
        s.close()
    with pytest.raises(AssertionError, match="hardware"):
        socket.create_connection((host, port), timeout=0.5)


def test_own_fake_server_still_reachable():
    srv = socket.socket()
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    c = socket.create_connection(srv.getsockname(), timeout=2)
    c.close()
    srv.close()


def test_port_the_test_bound_itself_is_allowed():
    srv = socket.socket()
    try:
        srv.bind(("127.0.0.1", 4532))
    except OSError:
        srv.close()
        pytest.skip("port 4532 in use on this machine")
    srv.listen(1)
    try:
        c = socket.create_connection(("127.0.0.1", 4532), timeout=2)
        c.close()
    finally:
        srv.close()
