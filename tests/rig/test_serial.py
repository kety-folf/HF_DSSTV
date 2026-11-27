import pytest

import hf_dsstv.rig.serial_ptt as sp
from hf_dsstv.rig.base import RigError
from hf_dsstv.rig.serial_ptt import SerialPttRig


class _FakeSerial:
    instances = []

    fail_set_after_open = False

    def __init__(self, port=None, **kw):
        # Models pyserial: lines default asserted; passing port opens at once.
        self.port = None
        self.history = []
        self._rts = True
        self._dtr = True
        self.closed = False
        self.is_open = False
        self.states_at_open = None
        _FakeSerial.instances.append(self)
        if port is not None:
            self.port = port
            self.open()

    def open(self):
        self.is_open = True
        self.states_at_open = {"rts": self._rts, "dtr": self._dtr}
        self.history.append(("open", None))

    def _check(self):
        if self.is_open and _FakeSerial.fail_set_after_open:
            raise sp.serial.SerialException("set failed")

    @property
    def rts(self):
        return self._rts

    @rts.setter
    def rts(self, v):
        self._check()
        self._rts = v
        self.history.append(("rts", v))

    @property
    def dtr(self):
        return self._dtr

    @dtr.setter
    def dtr(self, v):
        self._check()
        self._dtr = v
        self.history.append(("dtr", v))

    def close(self):
        self.closed = True


@pytest.fixture(autouse=True)
def fake_serial(monkeypatch):
    _FakeSerial.instances.clear()
    _FakeSerial.fail_set_after_open = False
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
    class Boom(_FakeSerial):
        def open(self):
            raise sp.serial.SerialException("no such port")

    monkeypatch.setattr(sp.serial, "Serial", Boom)
    with pytest.raises(RigError, match="COM9"):
        SerialPttRig("COM9")


@pytest.mark.parametrize("line", ["RTS", "DTR"])
@pytest.mark.parametrize("invert", [False, True])
def test_never_keyed_at_or_before_open(line, invert):
    SerialPttRig("COM9", line=line, invert=invert)
    s = _FakeSerial.instances[0]
    assert s.states_at_open is not None, "port must be opened explicitly"
    ptt_attr = line.lower()
    other = "dtr" if ptt_attr == "rts" else "rts"
    # PTT line inactive at the moment of open, and every earlier write inactive
    assert s.states_at_open[ptt_attr] is invert
    assert s.states_at_open[other] is False
    open_idx = s.history.index(("open", None))
    for name, v in s.history[:open_idx]:
        if name == ptt_attr:
            assert v is invert
        else:
            assert v is False
    assert ptt_attr in [n for n, _ in s.history[:open_idx]]


def test_setup_failure_after_open_closes_port():
    _FakeSerial.fail_set_after_open = True
    with pytest.raises(RigError):
        SerialPttRig("COM9")
    assert _FakeSerial.instances[0].closed
