import json
from pathlib import Path

import pytest

from hf_dsstv.station.config import (
    RigConfig,
    StationConfig,
    default_config_path,
    load_config,
    save_config,
)


def test_round_trip(tmp_path):
    p = tmp_path / "sub" / "config.json"
    cfg = StationConfig(callsign="ZL4DOG", tx_level=0.7, center_hz=1600.0,
                        rig=RigConfig(backend="flrig", port=12345),
                        segments_file="x.json", mmsstv_dir="C:/m")
    save_config(cfg, p)
    assert load_config(p) == cfg
    assert json.loads(p.read_text())["rig"]["backend"] == "flrig"
    assert not list(p.parent.glob("*.tmp"))


def test_missing_file_gives_defaults(tmp_path):
    cfg = load_config(tmp_path / "nope.json")
    assert cfg == StationConfig()
    assert cfg.rig == RigConfig()
    assert cfg.rig.backend == "vox"
    assert cfg.default_profile == "STANDARD"


def test_rig_default_not_shared():
    a, b = StationConfig(), StationConfig()
    assert a.rig is not b.rig


def test_bad_type_raises(tmp_path):
    p = tmp_path / "c.json"
    p.write_text(json.dumps({"tx_level": "loud"}))
    with pytest.raises(ValueError, match="tx_level"):
        load_config(p)


def test_bad_rig_type_raises(tmp_path):
    p = tmp_path / "c.json"
    p.write_text(json.dumps({"rig": {"port": "abc"}}))
    with pytest.raises(ValueError, match="port"):
        load_config(p)


def test_callsign_normalised(tmp_path):
    p = tmp_path / "c.json"
    p.write_text(json.dumps({"callsign": "zl4dog"}))
    assert load_config(p).callsign == "ZL4DOG"


def test_empty_callsign_ok_and_invalid_raises(tmp_path):
    p = tmp_path / "c.json"
    p.write_text(json.dumps({"callsign": ""}))
    assert load_config(p).callsign == ""
    p.write_text(json.dumps({"callsign": "bad call!"}))
    with pytest.raises(ValueError, match="callsign"):
        load_config(p)


def test_unknown_key_warns(tmp_path):
    p = tmp_path / "c.json"
    p.write_text(json.dumps({"bogus": 1, "cw_wpm": 25}))
    with pytest.warns(UserWarning, match="bogus"):
        cfg = load_config(p)
    assert cfg.cw_wpm == 25


def test_int_accepted_for_float(tmp_path):
    p = tmp_path / "c.json"
    p.write_text(json.dumps({"center_hz": 1500}))
    assert load_config(p).center_hz == 1500.0


def test_default_config_path_env(monkeypatch, tmp_path):
    monkeypatch.setenv("HF_DSSTV_CONFIG", str(tmp_path / "x.json"))
    assert default_config_path() == tmp_path / "x.json"


def test_default_config_path_platform(monkeypatch):
    monkeypatch.delenv("HF_DSSTV_CONFIG", raising=False)
    p = default_config_path()
    assert p.name == "config.json"
    assert p.parent.name.lower() == "hf_dsstv"


def test_load_uses_env_path(monkeypatch, tmp_path):
    p = tmp_path / "e.json"
    p.write_text(json.dumps({"cw_id": True}))
    monkeypatch.setenv("HF_DSSTV_CONFIG", str(p))
    assert load_config().cw_id is True
