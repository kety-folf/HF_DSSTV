"""Test-wide safety net: outside ``hardware``-marked tests nothing may open a
real sound device or serial port (and so nothing can key a transmitter)."""
import pytest


def _refuse(what):
    def boom(*args, **kwargs):
        raise AssertionError(f"a test tried to open a real {what}; mark it 'hardware'")
    return boom


@pytest.fixture(autouse=True)
def _no_real_hardware(request, monkeypatch):
    if request.node.get_closest_marker("hardware") is not None:
        yield
        return
    try:
        import sounddevice
    except (ImportError, OSError):  # no PortAudio: nothing to open anyway
        sounddevice = None
    if sounddevice is not None:
        for name in ("InputStream", "OutputStream", "Stream", "RawInputStream",
                     "RawOutputStream", "RawStream", "play", "rec", "playrec"):
            if hasattr(sounddevice, name):
                monkeypatch.setattr(sounddevice, name, _refuse("sound device"))
    try:
        import serial
    except ImportError:
        serial = None
    if serial is not None:
        monkeypatch.setattr(serial.Serial, "open", _refuse("serial port"))
    yield
