import pytest

import hf_dsstv.rig.serial_ptt as sp
from hf_dsstv.rig.base import RigError
from hf_dsstv.rig.serial_ptt import SerialPttRig


class _FakeSerial:
    instances = []

    def __init__(self, port=None, **kw):
        self.port = port
        self.history = []
        self._rts = None
        self._dtr = None
        self.closed = False
        _FakeSerial.instances.append(self)

    @property
    def rts(self):
        return self._rts

    @rts.setter
    def rts(self, v):
        self._rts = v
        self.history.append(("rts", v))

    @property
    def dtr(self):
        return self._dtr

    @dtr.setter
    def dtr(self, v):
        self._dtr = v
        self.history.append(("dtr", v))

    def close(self):
        self.closed = True


@pytest.fixture(autouse=True)
def fake_serial(monkeypatch):
    _FakeSerial.instances.clear()
    monkeypatch.setattr(sp.serial, "Serial", _FakeSerial)


def test_rts():
    rig = SerialPttRig("COM9")
    s = _FakeSerial.instances[0]
    assert s.port == "COM9"
    assert s.rts is False  # forced inactive on open
    rig.ptt(True)
    assert s.rts is True
    rig.ptt(False)
    assert s.rts is False
    assert rig.get_freq() is None and rig.get_mode() is None
    rig.close()
    assert s.closed and s.rts is False


def test_dtr_does_not_touch_rts_on_ptt():
    rig = SerialPttRig("COM9", line="DTR")
    s = _FakeSerial.instances[0]
    assert s.dtr is False
    n = len([h for h in s.history if h[0] == "rts"])
    rig.ptt(True)
    assert s.dtr is True
    assert len([h for h in s.history if h[0] == "rts"]) == n
    rig.ptt(False)
    assert s.dtr is False


def test_invert():
    rig = SerialPttRig("COM9", invert=True)
    s = _FakeSerial.instances[0]
    assert s.rts is True  # inactive level when inverted
    rig.ptt(True)
    assert s.rts is False
    rig.ptt(False)
    assert s.rts is True


def test_bad_line():
    with pytest.raises(RigError):
        SerialPttRig("COM9", line="CTS")


def test_open_failure_is_rigerror(monkeypatch):
    def boom(*a, **k):
        raise sp.serial.SerialException("no such port")

    monkeypatch.setattr(sp.serial, "Serial", boom)
    with pytest.raises(RigError, match="COM9"):
        SerialPttRig("COM9")
