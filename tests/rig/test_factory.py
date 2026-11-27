import pytest

import hf_dsstv.rig.serial_ptt as sp
from hf_dsstv.rig import (
    FlrigRig,
    HamlibRig,
    RigError,
    SerialPttRig,
    VoxRig,
    make_rig,
    ptt_guard,
    release_ptt,
)
from hf_dsstv.station.config import RigConfig


class _RecRig:
    name = "rec"

    def __init__(self, fail_off=0):
        self.calls = []
        self.fail_off = fail_off

    def ptt(self, on):
        self.calls.append(on)
        if not on and self.fail_off > 0:
            self.fail_off -= 1
            raise RigError("rec: un-key failed")

    def get_freq(self):
        return None

    def set_freq(self, hz):
        pass

    def get_mode(self):
        return None

    def close(self):
        pass


def test_make_rig_defaults(monkeypatch):
    r = make_rig(RigConfig(backend="flrig"))
    assert isinstance(r, FlrigRig) and r.port == 12345 and r.host == "127.0.0.1"
    r = make_rig(RigConfig(backend="hamlib", host="10.0.0.2", port=None))
    assert isinstance(r, HamlibRig) and r.port == 4532 and r.host == "10.0.0.2"
    r = make_rig(RigConfig(backend="hamlib", port=4999))
    assert r.port == 4999
    assert isinstance(make_rig(RigConfig()), VoxRig)

    class FS:
        def __init__(self, port=None, **kw):
            self.port = port
            self.rts = self.dtr = None

        def open(self):
            pass

        def close(self):
            pass

    monkeypatch.setattr(sp.serial, "Serial", FS)
    r = make_rig(RigConfig(backend="serial", serial_port="COM3", serial_line="DTR", serial_invert=True))
    assert isinstance(r, SerialPttRig) and r.line == "DTR" and r.invert is True


def test_make_rig_unknown():
    with pytest.raises(RigError):
        make_rig(RigConfig(backend="bogus"))


def test_vox_noops():
    v = VoxRig()
    v.ptt(True)
    v.ptt(False)
    v.set_freq(1.0)
    assert v.get_freq() is None and v.get_mode() is None
    v.close()


def test_guard_releases_on_exception():
    rig = _RecRig()
    with pytest.raises(ValueError):
        with ptt_guard(rig):
            assert rig.calls == [True]
            raise ValueError("boom")
    assert rig.calls == [True, False]


def test_guard_normal_exit():
    rig = _RecRig()
    with ptt_guard(rig):
        pass
    assert rig.calls == [True, False]


def test_release_retries_once():
    rig = _RecRig(fail_off=1)
    release_ptt(rig)
    assert rig.calls == [False, False]


def test_release_reraises_after_retry():
    rig = _RecRig(fail_off=5)
    with pytest.raises(RigError):
        release_ptt(rig)
    assert rig.calls == [False, False]


def test_guard_unkey_failure_reraises():
    rig = _RecRig(fail_off=5)
    with pytest.raises(RigError):
        with ptt_guard(rig):
            pass
    assert rig.calls == [True, False, False]


def test_guard_releases_when_keying_fails():
    class KeyFail(_RecRig):
        def ptt(self, on):
            super().ptt(on)
            if on:
                raise RigError("rec: key failed")

    rig = KeyFail()
    with pytest.raises(RigError, match="key failed"):
        with ptt_guard(rig):
            pytest.fail("body must not run")
    assert rig.calls == [True, False]
