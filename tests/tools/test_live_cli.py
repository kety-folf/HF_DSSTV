"""Live CLI commands (devices, config, listen, send, connect) with no hardware.

``run_station`` builds its parts through the factories in
``hf_dsstv.station.live`` (``_make_audio``, ``_make_rig``, ``_make_clock``,
``_sleep``, ``_read_key``); these tests replace them with MemoryAudio, a
recording fake rig, a ManualClock and a ``_sleep`` that advances the clock and
feeds band noise, so the real loop, exit codes and un-keying are exercised.
"""
import json
from pathlib import Path

import numpy as np
import pytest
from PIL import Image

from hf_dsstv.audio.live import AudioError
from hf_dsstv.modem.params import FS
from hf_dsstv.rig.base import RigError
from hf_dsstv.station import live
from hf_dsstv.station.config import RigConfig, StationConfig, load_config, save_config
from hf_dsstv.station.engine import BusyWarning
from hf_dsstv.station.ports import ManualClock, MemoryAudio
from hf_dsstv.tools.__main__ import main

DIAL = 14_100_000.0


class FakeRig:
    name = "fake"

    def __init__(self, clock, freq=DIAL):
        self.clock = clock
        self.freq = freq
        self.keyed = False
        self.ptt_log: list[tuple[float, bool]] = []
        self.closed = False

    def ptt(self, on):
        self.ptt_log.append((self.clock.now(), bool(on)))
        self.keyed = bool(on)

    def get_freq(self):
        return self.freq

    def set_freq(self, hz):
        self.freq = hz

    def get_mode(self):
        return "USB"

    def close(self):
        self.closed = True


class Harness:
    def __init__(self, monkeypatch, tmp_path):
        self.clock = ManualClock(1000.0)
        self.audio = MemoryAudio(self.clock)
        self.rig = FakeRig(self.clock)
        self.noise = np.random.default_rng(1)
        self.keys: list = []
        self.made_audio = self.made_rig = 0
        self.on_sleep = None  # callable(harness) run before each sleep
        self.cfg_path = tmp_path / "cfg" / "config.json"
        monkeypatch.setenv("HF_DSSTV_CONFIG", str(self.cfg_path))
        monkeypatch.setattr(live, "_make_audio", self._audio)
        monkeypatch.setattr(live, "_make_rig", self._rig)
        monkeypatch.setattr(live, "_make_clock", lambda: self.clock)
        monkeypatch.setattr(live, "_sleep", self._sleep)
        monkeypatch.setattr(live, "_read_key", self._key)
        self.tmp = tmp_path

    def _audio(self, cfg):
        self.made_audio += 1
        return self.audio

    def _rig(self, cfg):
        self.made_rig += 1
        return self.rig

    def _key(self):
        return self.keys.pop(0) if self.keys else None

    def _sleep(self, s):
        if self.on_sleep is not None:
            self.on_sleep(self)
        self.clock.advance(s)
        self.audio.push(self.noise.normal(0, 1e-3, int(round(s * FS))))

    def config(self, **kw):
        kw.setdefault("rx_dir", str(self.tmp / "rx"))
        cfg = StationConfig(**kw)
        save_config(cfg, self.cfg_path)
        return cfg


@pytest.fixture
def h(monkeypatch, tmp_path):
    return Harness(monkeypatch, tmp_path)


def picture(tmp_path):
    p = tmp_path / "pic.png"
    Image.new("RGB", (16, 12), (200, 30, 30)).save(p)
    return p


# ---------------------------------------------------------------- config
def test_config_set_callsign_persists_uppercase(h, capsys):
    assert main(["config", "--set", "callsign=zl4dog"]) == 0
    assert load_config(h.cfg_path).callsign == "ZL4DOG"
    assert json.loads(h.cfg_path.read_text())["callsign"] == "ZL4DOG"
    assert str(h.cfg_path) in capsys.readouterr().out


def test_config_set_several_types_and_show(h, capsys):
    assert main(["config", "--set", "audio_in=USB Audio", "--set", "rig.backend=flrig",
                 "--set", "rig.port=12345", "--set", "auto_accept=no",
                 "--set", "tx_level=0.4", "--set", "segments_file=none"]) == 0
    cfg = load_config(h.cfg_path)
    assert cfg.audio_in == "USB Audio" and cfg.rig.backend == "flrig"
    assert cfg.rig.port == 12345 and cfg.auto_accept is False and cfg.tx_level == 0.4
    assert cfg.segments_file is None
    capsys.readouterr()
    assert main(["config", "--show"]) == 0
    out = capsys.readouterr().out
    assert "rig.backend = flrig" in out and "audio_in = USB Audio" in out
    assert "rx_dir" in out


def test_config_set_keeps_other_values(h):
    h.config(callsign="ZL1AAA", cw_id=True)
    assert main(["config", "--set", "tx_level=0.3"]) == 0
    cfg = load_config(h.cfg_path)
    assert (cfg.callsign, cfg.cw_id, cfg.tx_level) == ("ZL1AAA", True, 0.3)


@pytest.mark.parametrize("arg", ["nosuchkey=1", "tx_level=abc", "tx_level=2",
                                 "callsign=not a call!", "rig.backend=telepathy",
                                 "auto_accept=maybe", "default_profile=TURBO", "noequals"])
def test_config_bad_set_exits_1_and_writes_nothing(h, capsys, arg):
    assert main(["config", "--set", arg]) == 1
    assert not h.cfg_path.exists()
    err = capsys.readouterr().err
    assert err.startswith("error:") and err.count("\n") == 1


def test_config_unreadable_file_shows_path_and_is_not_overwritten(h, capsys):
    h.cfg_path.parent.mkdir(parents=True)
    h.cfg_path.write_text("{ this is not json", encoding="utf-8")
    assert main(["config", "--set", "callsign=zl4dog"]) == 1
    assert h.cfg_path.read_text(encoding="utf-8") == "{ this is not json"
    err = capsys.readouterr().err
    assert str(h.cfg_path) in err and err.count("\n") == 1
    assert main(["listen", "--seconds", "1"]) == 1  # the live commands refuse it too
    assert str(h.cfg_path) in capsys.readouterr().err
    assert h.made_audio == 0 and h.made_rig == 0


def test_config_bad_value_in_file_shows_path(h, capsys):
    h.cfg_path.parent.mkdir(parents=True)
    h.cfg_path.write_text(json.dumps({"tx_level": "loud"}), encoding="utf-8")
    assert main(["config", "--show"]) == 1
    assert str(h.cfg_path) in capsys.readouterr().err


# ---------------------------------------------------------------- devices
def test_devices_lists_sound_cards(monkeypatch, capsys):
    monkeypatch.setattr(live, "list_devices", lambda: [
        {"name": "USB Audio CODEC", "index": 4, "max_input_channels": 2,
         "max_output_channels": 2, "default_samplerate": 48000.0, "hostapi": "MME",
         "default_input": True, "default_output": False}])
    assert main(["devices"]) == 0
    out = capsys.readouterr().out
    assert "USB Audio CODEC" in out and "4" in out and "MME" in out


def test_devices_without_portaudio_exits_1(monkeypatch, capsys):
    def boom():
        raise AudioError("sound card support is not available: no PortAudio")
    monkeypatch.setattr(live, "list_devices", boom)
    assert main(["devices"]) == 1
    assert "PortAudio" in capsys.readouterr().err


# ---------------------------------------------------------------- send / connect
def test_send_without_callsign_exits_1(h, capsys):
    h.config()
    assert main(["send", str(picture(h.tmp))]) == 1
    err = capsys.readouterr().err
    assert "callsign" in err and err.count("\n") == 1
    assert h.made_audio == 0 and h.made_rig == 0 and not h.rig.ptt_log


def test_send_missing_image_exits_1(h, capsys):
    h.config(callsign="ZL1AAA")
    assert main(["send", str(h.tmp / "nope.png")]) == 1
    assert "nope.png" in capsys.readouterr().err
    assert not h.rig.ptt_log


def test_connect_blocked_by_segment_guard_exits_3(h, capsys):
    seg = h.tmp / "segments.json"
    seg.write_text(json.dumps({"source": "test", "verified": True, "segments": [
        {"band": "20m", "start_hz": 14070000, "end_hz": 14095000}]}), encoding="utf-8")
    h.config(callsign="ZL1AAA", segments_file=str(seg))
    h.rig.freq = 7_100_000.0  # outside the only segment
    assert main(["connect", "zl2bbb", str(picture(h.tmp)), "--preset", "small"]) == 3
    out = capsys.readouterr().out
    assert "not inside any digital segment" in out
    assert not h.rig.ptt_log and not h.audio.played
    assert h.rig.closed


def test_send_broadcast_keys_plays_and_unkeys(h, capsys):
    h.config(callsign="ZL1AAA")
    assert main(["send", str(picture(h.tmp)), "--preset", "small"]) == 0
    out = capsys.readouterr().out
    assert "TX broadcast" in out and "broadcast DONE" in out
    assert [v for _, v in h.rig.ptt_log] == [True, False]
    assert len(h.audio.played) == 1 and h.audio.played[0][1].size > FS
    assert not h.rig.keyed and h.rig.closed


def test_ctrl_c_mid_over_aborts_and_unkeys(h, capsys):
    h.config(callsign="ZL1AAA")

    def interrupt(hh):
        if hh.rig.keyed and hh.audio.is_playing():
            raise KeyboardInterrupt
    h.on_sleep = interrupt
    assert main(["send", str(picture(h.tmp)), "--preset", "small"]) == 130
    assert not h.rig.keyed and h.rig.ptt_log[-1][1] is False
    assert not h.audio.is_playing()
    assert "abort" in capsys.readouterr().out.lower()


def test_second_ctrl_c_still_unkeys(h):
    h.config(callsign="ZL1AAA")

    def interrupt(hh):
        if hh.rig.keyed or hh.audio.played:
            raise KeyboardInterrupt  # every sleep from the first key-up on
    h.on_sleep = interrupt
    assert main(["send", str(picture(h.tmp)), "--preset", "small"]) == 130
    assert not h.rig.keyed


def test_exception_in_live_loop_unkeys_and_exits_1(h, monkeypatch, capsys):
    h.config(callsign="ZL1AAA")

    def key():
        if h.rig.keyed:
            raise RuntimeError("keyboard exploded")
        return None
    monkeypatch.setattr(live, "_read_key", key)
    assert main(["send", str(picture(h.tmp)), "--preset", "small"]) == 1
    assert not h.rig.keyed and h.rig.ptt_log[-1][1] is False
    assert "keyboard exploded" in capsys.readouterr().err


def test_rig_error_at_start_exits_1(h, monkeypatch, capsys):
    h.config(callsign="ZL1AAA")

    def bad(cfg):
        raise RigError("flrig at 127.0.0.1:12345: connection refused")
    monkeypatch.setattr(live, "_make_rig", bad)
    assert main(["send", str(picture(h.tmp))]) == 1
    err = capsys.readouterr().err
    assert "connection refused" in err and err.count("\n") == 1
    assert h.made_audio == 0


def test_audio_error_at_start_exits_1_and_closes_rig(h, monkeypatch, capsys):
    h.config(callsign="ZL1AAA")

    def bad(cfg):
        raise AudioError("cannot open sound input 'USB' at 48000 Hz: Invalid sample rate")
    monkeypatch.setattr(live, "_make_audio", bad)
    assert main(["listen", "--seconds", "1"]) == 1
    assert "48000" in capsys.readouterr().err
    assert h.rig.closed


def test_max_s_stops_a_run(h, capsys):
    h.config(callsign="ZL1AAA")
    cfg = load_config(h.cfg_path)
    # nobody answers: the run is cut by max_s long before the ~81 s no-answer
    rc = live.run_station(cfg, "connect", callsign="ZL2BBB", image=str(picture(h.tmp)),
                          max_s=20.0)
    assert rc == 2
    assert not h.rig.keyed


# ---------------------------------------------------------------- listen
def test_listen_reports_level_and_saves_floor(h, capsys):
    h.config(callsign="ZL1AAA")
    assert main(["listen", "--seconds", "15"]) == 0
    out = capsys.readouterr().out
    assert "dBFS" in out
    state = h.cfg_path.parent / "state.json"
    assert np.isfinite(json.loads(state.read_text())["busy_floor_db"])
    assert not h.rig.ptt_log
    # the next run starts from the saved floor
    assert main(["listen", "--seconds", "1"]) == 0
    assert "restored" in capsys.readouterr().out


def test_listen_without_floor_does_not_write_state(h):
    h.config()
    assert main(["listen", "--seconds", "1"]) == 0  # under the 2 s window: no floor yet
    assert not (h.cfg_path.parent / "state.json").exists()


def test_listen_ctrl_c_exits_0(h):
    h.config()
    n = [0]

    def interrupt(hh):
        n[0] += 1
        if n[0] == 30:
            raise KeyboardInterrupt
    h.on_sleep = interrupt
    assert main(["listen"]) == 0


def test_reseed_key(h, capsys):
    h.config()
    h.keys = [None, None, "r"]
    assert main(["listen", "--seconds", "1"]) == 0
    assert "relearning" in capsys.readouterr().out


def test_busy_warning_offers_reseed():
    text = live.describe_event(BusyWarning(400.0))
    assert "400" in text and "R" in text


def test_default_rx_dir_is_not_the_current_directory(h, capsys):
    h.config(rx_dir="")
    d = live.default_rx_dir()
    assert d.is_absolute() and d != Path.cwd() and d.name
    assert main(["listen", "--seconds", "1"]) == 0
    assert str(d) in capsys.readouterr().out


def test_linux_serial_ptt_note(h, monkeypatch, capsys):
    h.config(rig=RigConfig(backend="serial", serial_port="/dev/ttyUSB0"))
    monkeypatch.setattr(live.sys, "platform", "linux")
    assert main(["listen", "--seconds", "1"]) == 0
    assert "DTR/RTS" in capsys.readouterr().out


def test_poll_interval_is_at_most_100_ms():
    assert 0 < live.POLL_S <= 0.1


def test_hand_edited_config_out_of_range_exits_1(h, capsys):
    h.cfg_path.parent.mkdir(parents=True)
    h.cfg_path.write_text(json.dumps({"callsign": "ZL1AAA", "center_hz": 3500.0}),
                          encoding="utf-8")
    assert main(["listen", "--seconds", "1"]) == 1
    err = capsys.readouterr().err
    assert "center_hz" in err and str(h.cfg_path) in err and err.count("\n") == 1
    assert h.made_audio == 0 and h.made_rig == 0


def test_cat_read_failure_blocks_and_exits_1(h, capsys):
    seg = h.tmp / "segments.json"
    seg.write_text(json.dumps({"source": "test", "verified": True, "segments": [
        {"band": "20m", "start_hz": 14070000, "end_hz": 14095000}]}), encoding="utf-8")
    h.config(callsign="ZL1AAA", segments_file=str(seg))

    def no_freq():
        raise RigError("flrig: get frequency failed")
    h.rig.get_freq = no_freq
    assert main(["send", str(picture(h.tmp)), "--preset", "small"]) == 1
    assert "could not read the frequency" in capsys.readouterr().out
    assert not h.rig.ptt_log


def test_unkey_failure_at_exit_is_reported(h, capsys):
    h.config(callsign="ZL1AAA")

    def ptt(on):
        h.rig.ptt_log.append((h.clock.now(), bool(on)))
        if not on:
            raise RigError("rigctld: connection lost during 'T 0'")
        h.rig.keyed = True
    h.rig.ptt = ptt
    main(["send", str(picture(h.tmp)), "--preset", "small"])
    err = capsys.readouterr().err
    assert "may still be keyed" in err