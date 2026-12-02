import pytest

import hf_dsstv.rig.pmr171 as pm
from hf_dsstv.rig import make_rig
from hf_dsstv.rig.base import RigError
from hf_dsstv.rig.pmr171 import (
    Pmr171Rig, crc16, frame, mode_name, parse_frames, parse_status,
)
from hf_dsstv.station.config import RigConfig, config_from_dict
from hf_dsstv.station.rigmode import is_sideband_mode


# ---- framing and CRC (check values from the protocol page / manual)
def test_crc_check_values():
    assert crc16(b"123456789") == 0x29B1
    assert crc16(bytes([0x05, 0x02, 0x24, 0xA4])) == 0x69A9


def test_status_request_frame_matches_manual():
    assert frame(0x0B) == bytes.fromhex("A5A5A5A5030BF937")


def test_ptt_frames():
    key = frame(0x07, b"\x00")
    assert key[:6] == bytes.fromhex("A5A5A5A50407")
    assert key[6] == 0x00
    assert parse_frames(bytearray(key)) == [(0x07, b"\x00")]


def test_parse_resyncs_after_garbage_and_bad_crc():
    good = frame(0x07, b"\x01")
    bad = bytearray(frame(0x07, b"\x00"))
    bad[-1] ^= 0xFF
    buf = bytearray(b"\x00\x11" + bytes(bad) + good + good[:5])
    assert parse_frames(buf) == [(0x07, b"\x01")]
    assert bytes(buf) == good[:5]  # partial frame kept for the next read
    buf.extend(good[5:])
    assert parse_frames(buf) == [(0x07, b"\x01")]
    assert buf == bytearray()


def _status_data(tx=0, mode_a=0, mode_b=1, fa=14_074_000, fb=7_074_000, vfo_b=0, full=True):
    d = bytes([tx, mode_a, mode_b]) + fa.to_bytes(4, "big") + fb.to_bytes(4, "big") + bytes([vfo_b])
    return d + bytes(12) if full else d


def test_parse_status_fields_and_short_reply():
    st = parse_status(_status_data(tx=1, vfo_b=1))
    assert st.transmitting and st.vfo_b
    assert st.freq_a == 14_074_000 and st.freq_b == 7_074_000
    assert st.freq == 7_074_000 and st.mode == 1  # VFO B active: its mode
    assert parse_status(_status_data(full=False)).freq == 14_074_000
    with pytest.raises(ValueError):
        parse_status(b"\x00" * 11)
    assert mode_name(0) == "USB" and mode_name(1) == "LSB" and mode_name(42) == "mode 42"
    assert mode_name(7) == "DMR"  # printed "DIGI" in the manual, but it is DMR


# ---- the rig over a fake serial port that behaves like the radio
class FakeRadio:
    instances = []

    def __init__(self):
        self.port = None
        self.baudrate = None
        self.timeout = None
        self.write_timeout = None
        self.rts = self.dtr = True
        self.lines_at_open = None
        self.is_open = False
        self.closed = False
        self.keyed = False
        self.fa, self.fb, self.vfo_b = 14_074_000, 7_074_000, 0
        self.mode_a, self.mode_b = 0, 1  # mode codes: 0 USB, 1 LSB, 4 AM, 7 DMR ...
        self.silent = False
        self.sent = []
        self._out = bytearray()
        FakeRadio.instances.append(self)

    def open(self):
        self.lines_at_open = (self.rts, self.dtr)
        self.is_open = True

    def reset_input_buffer(self):
        self._out.clear()

    def write(self, data):
        self.sent.append(bytes(data))
        buf = bytearray(data)
        for cmd, payload in parse_frames(buf):
            if self.silent:
                continue
            if cmd == 0x07:
                self.keyed = payload == b"\x00"
                self._out += frame(0x07, payload)
            elif cmd == 0x09:
                self.fa = int.from_bytes(payload[:4], "big")
                self.fb = int.from_bytes(payload[4:8], "big")
                self._out += frame(0x09, payload)
            elif cmd == 0x0B:
                self._out += frame(0x0B, _status_data(int(self.keyed), self.mode_a, self.mode_b,
                                                      self.fa, self.fb, self.vfo_b))
        return len(data)

    def get_mode(self):
        """Name of the active VFO's mode, as the radio's front panel would show it."""
        return mode_name(self.mode_b if self.vfo_b else self.mode_a)

    def flush(self):
        pass

    def read(self, n):
        out, self._out = bytes(self._out[:n]), self._out[n:]
        return out

    def close(self):
        self.closed = True


class _Clock:
    def __init__(self):
        self.t = 0.0

    def __call__(self):
        self.t += 0.1  # each read "takes" 0.1 s, so timeouts end quickly
        return self.t


@pytest.fixture(autouse=True)
def fake_serial(monkeypatch):
    FakeRadio.instances.clear()
    monkeypatch.setattr(pm.serial, "Serial", FakeRadio)


def _rig(**kw):
    return Pmr171Rig("COM7", clock=_Clock(), **kw)


def test_open_checks_radio_and_releases_ptt():
    rig = _rig()
    r = FakeRadio.instances[0]
    assert r.port == "COM7" and r.baudrate == 115200
    assert r.lines_at_open == (False, False)  # RTS/DTR low before open
    assert r.sent[0] == frame(0x0B)
    assert r.sent[1] == frame(0x07, b"\x01")
    assert not r.keyed
    rig.close()


def test_ptt_is_inverted_on_the_wire():
    rig = _rig()
    r = FakeRadio.instances[0]
    rig.ptt(True)
    assert r.sent[-1] == frame(0x07, b"\x00") and r.keyed
    rig.ptt(False)
    assert r.sent[-1] == frame(0x07, b"\x01") and not r.keyed


def test_freq_and_mode():
    rig = _rig()
    assert rig.get_freq() == 14_074_000.0
    assert rig.get_mode() == "USB"
    rig.set_freq(14_230_000.4)
    r = FakeRadio.instances[0]
    assert (r.fa, r.fb) == (14_230_000, 7_074_000)  # VFO B kept
    r.vfo_b = 1
    rig.set_freq(3_630_000)
    assert (r.fa, r.fb) == (14_230_000, 3_630_000)  # VFO A kept
    assert rig.get_freq() == 3_630_000.0


@pytest.mark.parametrize("vfo_b, mode_a, mode_b, expect, sideband", [
    (0, 0, 1, "USB", True),
    (1, 0, 1, "LSB", True),   # VFO B active: its mode, not VFO A's
    (0, 7, 0, "DMR", False),  # front panel "DIGI"
    (0, 4, 0, "AM", False),
    (1, 0, 6, "NFM", False),
    (0, 3, 0, "CWL", False),
])
def test_get_mode_reads_the_active_vfo(vfo_b, mode_a, mode_b, expect, sideband):
    rig = _rig()
    r = FakeRadio.instances[0]
    r.vfo_b, r.mode_a, r.mode_b = vfo_b, mode_a, mode_b
    assert r.get_mode() == expect
    assert rig.get_mode() == expect  # read back over CAT, status frame 0x0B
    assert r.sent[-1] == frame(0x0B)
    assert is_sideband_mode(rig.get_mode()) is sideband


def test_mode_change_is_seen_on_the_next_read():
    rig = _rig()
    r = FakeRadio.instances[0]
    assert rig.get_mode() == "USB"
    r.mode_a = 7
    assert rig.get_mode() == "DMR"
    r.mode_a = 1
    assert rig.get_mode() == "LSB"


def test_close_releases_and_closes():
    rig = _rig()
    rig.ptt(True)
    rig.close()
    r = FakeRadio.instances[0]
    assert not r.keyed and r.closed


def test_no_reply_is_rigerror_and_port_closed(monkeypatch):
    class Silent(FakeRadio):
        def __init__(self):
            super().__init__()
            self.silent = True

    monkeypatch.setattr(pm.serial, "Serial", Silent)
    with pytest.raises(RigError, match="no reply"):
        _rig()
    assert FakeRadio.instances[0].closed


def test_lost_echo_on_ptt_is_rigerror():
    rig = _rig()
    FakeRadio.instances[0].silent = True
    with pytest.raises(RigError, match="0x07"):
        rig.ptt(True)


def test_open_failure_is_rigerror(monkeypatch):
    class Boom(FakeRadio):
        def open(self):
            raise pm.serial.SerialException("no such port")

    monkeypatch.setattr(pm.serial, "Serial", Boom)
    with pytest.raises(RigError, match="COM7"):
        _rig()


def test_factory_and_config():
    cfg = config_from_dict({"rig": {"backend": "pmr171", "serial_port": "COM7",
                                    "serial_baud": 38400}})
    assert cfg.rig.backend == "pmr171" and cfg.rig.serial_baud == 38400
    rig = make_rig(cfg.rig)
    assert isinstance(rig, Pmr171Rig) and FakeRadio.instances[0].baudrate == 38400
    with pytest.raises(RigError, match="serial port"):
        make_rig(RigConfig(backend="pmr171"))
