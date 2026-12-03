"""Generate golden fixtures for the Rust desktop app from the Python reference.

Run from the repo root:  .venv\\Scripts\\python.exe desktop/station/tests/make_golden.py config
Each task adds a section; with no argument every section is generated.
"""
from __future__ import annotations

import json
import sys
import warnings
from dataclasses import asdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))

GOLDEN = Path(__file__).resolve().parent / "golden"


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.encode("utf-8"))


# ---------------------------------------------------------------- config
CONFIG_CASES: dict[str, str] = {
    "defaults_empty_object": "{}",
    "full_valid": json.dumps({
        "callsign": "ZL4DOG", "audio_in": "USB Audio", "audio_out": "3", "tx_level": 0.7,
        "center_hz": 1600.0,
        "rig": {"backend": "flrig", "host": "10.0.0.2", "port": 12345,
                "serial_port": "COM3", "serial_line": "DTR", "serial_invert": True,
                "serial_baud": 9600},
        "ptt_lead_ms": 150, "ptt_tail_ms": 250, "default_profile": "FAST",
        "redundancy": 0.5, "auto_accept": False, "cw_id": True, "cw_wpm": 25,
        "segments_file": "x.json", "rx_dir": "C:/rx", "mmsstv_dir": "C:/m",
        "busy_warn_s": 120.0, "country": "NZ", "not_listed_ack": False}),
    "callsign_lowercase": '{"callsign": "zl4dog"}',
    "callsign_padded": '{"callsign": "  zl4dog/p "}',
    "callsign_empty": '{"callsign": ""}',
    "callsign_invalid": '{"callsign": "bad call!"}',
    "callsign_invalid_quote": '{"callsign": "it\'s"}',
    "callsign_too_long": '{"callsign": "ABCDEFGHIJK"}',
    "callsign_whitespace_only": '{"callsign": "   "}',
    "callsign_wrong_type": '{"callsign": 5}',
    "bad_tx_level_string": '{"tx_level": "loud"}',
    "bad_rig_port_string": '{"rig": {"port": "abc"}}',
    "int_for_float": '{"center_hz": 1500, "tx_level": 1, "busy_warn_s": 60, "redundancy": 0}',
    "bool_for_float": '{"tx_level": true}',
    "bool_for_int": '{"cw_wpm": true}',
    "float_for_int": '{"cw_wpm": 20.5}',
    "float_whole_for_int": '{"ptt_lead_ms": 200.0}',
    "bool_for_str": '{"default_profile": false}',
    "null_for_str": '{"callsign": null}',
    "int_for_str":'{"host": 1}',
    "rig_null_port": '{"rig": {"port": null}}',
    "rig_port_bool": '{"rig": {"port": true}}',
    "rig_port_float": '{"rig": {"port": 80.0}}',
    "rig_not_object": '{"rig": []}',
    "rig_null": '{"rig": null}',
    "rig_bad_backend": '{"rig": {"backend": "carrier-pigeon"}}',
    "rig_each_backend_pmr171": '{"rig": {"backend": "pmr171", "serial_baud": 115200}}',
    "rig_serial_line_lower": '{"rig": {"serial_line": "rts"}}',
    "rig_bad_serial_invert": '{"rig": {"serial_invert": 1}}',
    "rig_bad_baud": '{"rig": {"serial_baud": "fast"}}',
    "unknown_key": '{"bogus": 1, "cw_wpm": 25}',
    "unknown_rig_key": '{"rig": {"nope": 1}}',
    "unknown_keys_order": '{"zeta": 1, "alpha": 2, "rig": {"zz": 1, "aa": 2}}',
    "first_error_wins": '{"tx_level": "x", "cw_wpm": "y"}',
    "first_error_wins_reverse": '{"cw_wpm": "y", "tx_level": "x"}',
    "station_error_before_rig_error": '{"rig": {"port": "p"}, "cw_wpm": "y"}',
    "audio_in_null": '{"audio_in": null, "audio_out": null}',
    "audio_in_int": '{"audio_in": 3}',
    "optional_strings_set": '{"segments_file": "a", "mmsstv_dir": "b"}',
    "optional_string_wrong": '{"segments_file": 1}',
    "country_xx": '{"country": "XX"}',
    "country_null": '{"country": null}',
    "country_lowercase": '{"country": "nz"}',
    "not_listed_without_ack": '{"country": "NOT_LISTED"}',
    "not_listed_ack_false": '{"country": "NOT_LISTED", "not_listed_ack": false}',
    "not_listed_ack_true": '{"country": "NOT_LISTED", "not_listed_ack": true}',
    "ack_without_country": '{"not_listed_ack": true}',
    "bad_backend_before_country": '{"country": "XX", "rig": {"backend": "q"}}',
    "bad_country_before_callsign": '{"country": "XX", "callsign": "bad call!"}',
    "cw_id_true": '{"cw_id": true}',
    "non_object_list": "[1, 2]",
    "non_object_number": "5",
    "non_object_string": '"hello"',
    "non_object_null": "null",
}


def _config_outcome(text: str) -> dict:
    from hf_dsstv.station.config import config_from_dict

    data = json.loads(text)
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        try:
            cfg = config_from_dict(data)
        except ValueError as e:
            return {"err": str(e)}
    return {"ok": asdict(cfg), "warnings": [str(w.message) for w in caught]}


def make_config() -> None:
    out = GOLDEN / "config"
    expected = {}
    for name, text in CONFIG_CASES.items():
        _write(out / f"{name}.json", text)
        expected[name] = _config_outcome(text)
    _write(out / "expected.json", json.dumps(expected, indent=2) + "\n")
    print(f"config: {len(CONFIG_CASES)} cases -> {out}")


# ---------------------------------------------------------------- busy
BUSY_FS = 8000
BUSY_CHUNK = BUSY_FS // 4  # 0.25 s


def _tones(rng, f_lo, f_hi, seconds, amp):
    """Sum of tones spaced 25 Hz over [f_lo, f_hi] with random phases (a band-limited signal)."""
    import numpy as np

    t = np.arange(int(seconds * BUSY_FS)) / BUSY_FS
    out = np.zeros(t.size)
    for f in np.arange(f_lo, f_hi + 1e-9, 25.0):
        out += amp * np.sin(2 * np.pi * f * t + rng.uniform(0, 2 * np.pi))
    return out


def _busy_traces() -> dict:
    import numpy as np

    sd = 0.1
    traces = {}
    rng = np.random.default_rng(101)
    traces["noise_only"] = rng.normal(0, sd, 14 * BUSY_FS)
    rng = np.random.default_rng(102)
    noise = rng.normal(0, sd, 20 * BUSY_FS)
    sig = np.zeros(noise.size)
    sig[12 * BUSY_FS:16 * BUSY_FS] = _tones(rng, 1325.0, 1675.0, 4.0, 0.05)
    traces["inband_signal"] = noise + sig
    rng = np.random.default_rng(103)
    noise = rng.normal(0, sd, 20 * BUSY_FS)
    sig = np.zeros(noise.size)
    sig[12 * BUSY_FS:16 * BUSY_FS] = _tones(rng, 2300.0, 2650.0, 4.0, 0.05)
    traces["outofband_signal"] = noise + sig
    rng = np.random.default_rng(104)
    # idle, then noise rises 2 dB (< abs threshold): floor re-tracks upward, never busy
    traces["floor_rise"] = np.concatenate([
        rng.normal(0, sd, 12 * BUSY_FS),
        rng.normal(0, sd * 10 ** (2 / 20), 50 * BUSY_FS)])
    return {k: v.astype(np.float32) for k, v in traces.items()}


def _num(v: float):
    """JSON-safe float: non-finite values become null."""
    return float(v) if v == v and abs(v) != float("inf") else None


def make_busy() -> None:
    from hf_dsstv.station.busy import BusyDetector

    out = GOLDEN / "busy"
    out.mkdir(parents=True, exist_ok=True)
    expected = {}
    for name, x in _busy_traces().items():
        (out / f"{name}.f32").write_bytes(x.astype("<f4").tobytes())
        d = BusyDetector()
        rows = []
        for i in range(0, x.size, BUSY_CHUNK):
            d.feed(x[i:i + BUSY_CHUNK])
            rows.append({"ready": bool(d.ready()), "is_busy": bool(d.is_busy()),
                         "level_db": _num(d.level_db()), "abs_level_db": _num(d.abs_level_db()),
                         "floor_db": _num(d.floor_db()), "busy_for_s": float(d.busy_for_s())})
        expected[name] = rows
    _write(out / "expected.json", json.dumps(expected) + "\n")
    print(f"busy: {len(expected)} traces -> {out}")


# ---------------------------------------------------------------- cwid
CWID_CASES = [
    {"name": "ZL4DOG_20", "call": "ZL4DOG", "wpm": 20, "tone_hz": 1500.0, "level": 0.25},
    {"name": "ZL1ABC_P_12", "call": "ZL1ABC/P", "wpm": 12, "tone_hz": 1000.0, "level": 0.25},
    {"name": "VK3XYZ_30", "call": "VK3XYZ", "wpm": 30, "tone_hz": 1500.0, "level": 0.5},
]


def make_cwid() -> None:
    from hf_dsstv.station.cwid import cw_id_audio, cw_id_seconds

    out = GOLDEN / "cwid"
    out.mkdir(parents=True, exist_ok=True)
    index = []
    for c in CWID_CASES:
        x = cw_id_audio(c["call"], c["wpm"], tone_hz=c["tone_hz"], level=c["level"])
        (out / f"{c['name']}.f32").write_bytes(x.astype("<f4").tobytes())
        index.append({**c, "samples": int(x.size),
                      "seconds": float(cw_id_seconds(c["call"], c["wpm"]))})
    _write(out / "index.json", json.dumps(index, indent=2) + "\n")
    print(f"cwid: {len(index)} fixtures -> {out}")


SECTIONS = {"config": make_config, "busy": make_busy, "cwid": make_cwid}


def main(argv: list[str]) -> int:
    names = argv or list(SECTIONS)
    for n in names:
        if n not in SECTIONS:
            print(f"unknown section {n!r}; known: {', '.join(SECTIONS)}", file=sys.stderr)
            return 2
        SECTIONS[n]()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

