"""Station configuration: dataclasses, JSON load/save, default path."""
from __future__ import annotations

import json
import os
import sys
import tempfile
import warnings
from dataclasses import asdict, dataclass, field, fields
from pathlib import Path

from hf_dsstv.link.callsign import normalize_callsign


@dataclass
class RigConfig:
    backend: str = "vox"  # flrig | hamlib | serial | pmr171 | vox
    host: str = "127.0.0.1"
    port: int | None = None  # backend default if None
    serial_port: str = ""
    serial_line: str = "RTS"
    serial_invert: bool = False
    serial_baud: int = 115200  # CAT baud for pmr171 (a USB virtual COM port ignores it)


@dataclass
class StationConfig:
    callsign: str = ""
    audio_in: str | None = None
    audio_out: str | None = None
    tx_level: float = 0.5
    center_hz: float = 1500.0
    rig: RigConfig = field(default_factory=RigConfig)
    ptt_lead_ms: int = 200
    ptt_tail_ms: int = 200
    default_profile: str = "STANDARD"
    redundancy: float = 0.25
    auto_accept: bool = True
    cw_id: bool = False
    cw_wpm: int = 20
    segments_file: str | None = None
    rx_dir: str = ""
    mmsstv_dir: str | None = None
    # warn the operator once a busy-held transmission has waited this long (Task 3 r4)
    busy_warn_s: float = 300.0
    # band-plan country: "NZ" (verified table), or "NOT_LISTED" (segment check off; needs
    # not_listed_ack, the operator's acknowledgement of the warning in Settings)
    country: str = "NZ"
    not_listed_ack: bool = False


_BACKENDS = ("flrig", "hamlib", "serial", "pmr171", "vox")
COUNTRIES = ("NZ", "NOT_LISTED")

# Allowed JSON types per field (None allowed where listed).
_RIG_TYPES = {
    "backend": (str,), "host": (str,), "port": (int, type(None)),
    "serial_port": (str,), "serial_line": (str,), "serial_invert": (bool,),
    "serial_baud": (int,),
}
_STATION_TYPES = {
    "callsign": (str,), "audio_in": (str, type(None)), "audio_out": (str, type(None)),
    "tx_level": (float,), "center_hz": (float,), "ptt_lead_ms": (int,),
    "ptt_tail_ms": (int,), "default_profile": (str,), "redundancy": (float,),
    "auto_accept": (bool,), "cw_id": (bool,), "cw_wpm": (int,),
    "segments_file": (str, type(None)), "rx_dir": (str,),
    "mmsstv_dir": (str, type(None)), "busy_warn_s": (float,),
    "country": (str,), "not_listed_ack": (bool,),
}


def default_config_path() -> Path:
    env = os.environ.get("HF_DSSTV_CONFIG")
    if env:
        return Path(env)
    if sys.platform == "win32":
        base = os.environ.get("APPDATA") or str(Path.home() / "AppData" / "Roaming")
        return Path(base) / "HF_DSSTV" / "config.json"
    xdg = os.environ.get("XDG_CONFIG_HOME")
    base = Path(xdg) if xdg else Path.home() / ".config"
    return base / "hf_dsstv" / "config.json"


def _coerce(key: str, value, allowed: tuple):
    # bool is a subclass of int: never accept it for int/float fields.
    if isinstance(value, bool) and bool not in allowed:
        raise ValueError(f"config key {key!r}: expected {_names(allowed)}, got bool")
    if float in allowed and isinstance(value, int):
        return float(value)
    if not isinstance(value, allowed):
        raise ValueError(
            f"config key {key!r}: expected {_names(allowed)}, got {type(value).__name__}")
    return value


def _names(allowed: tuple) -> str:
    return " or ".join("null" if t is type(None) else t.__name__ for t in allowed)


def _parse_section(data: dict, types: dict, prefix: str) -> dict:
    out = {}
    for key, value in data.items():
        if key not in types:
            warnings.warn(f"unknown config key {prefix}{key!r} ignored", UserWarning,
                          stacklevel=3)
            continue
        out[key] = _coerce(prefix + key, value, types[key])
    return out


def field_types() -> dict[str, tuple]:
    """Allowed JSON types per config key; rig keys are dotted (``rig.backend``)."""
    return {**_STATION_TYPES, **{f"rig.{k}": v for k, v in _RIG_TYPES.items()}}


def load_config(path: Path | None = None) -> StationConfig:
    path = Path(path) if path is not None else default_config_path()
    if not path.exists():
        return StationConfig()
    return config_from_dict(json.loads(path.read_text(encoding="utf-8")))


def config_from_dict(data: dict) -> StationConfig:
    """Validate a config mapping (as stored in config.json) into a StationConfig."""
    if not isinstance(data, dict):
        raise ValueError("config file must contain a JSON object")
    data = dict(data)
    rig_data = data.pop("rig", {})
    if not isinstance(rig_data, dict):
        raise ValueError("config key 'rig': expected object")
    kwargs = _parse_section(data, _STATION_TYPES, "")
    rig_kwargs = _parse_section(rig_data, _RIG_TYPES, "rig.")
    if "backend" in rig_kwargs and rig_kwargs["backend"] not in _BACKENDS:
        raise ValueError(f"config key 'rig.backend': must be one of {_BACKENDS}")
    if kwargs.get("country", "NZ") not in COUNTRIES:
        raise ValueError(f"config key 'country': must be one of {COUNTRIES}")
    if kwargs.get("country") == "NOT_LISTED" and not kwargs.get("not_listed_ack"):
        raise ValueError("country 'NOT_LISTED' needs the acknowledgement that the software "
                         "is not responsible for transmissions outside your permitted band")
    if kwargs.get("callsign"):
        try:
            kwargs["callsign"] = normalize_callsign(kwargs["callsign"])
        except ValueError as e:
            raise ValueError(f"config key 'callsign': {e}") from None
    return StationConfig(rig=RigConfig(**rig_kwargs), **kwargs)


def save_config(cfg: StationConfig, path: Path | None = None) -> None:
    path = Path(path) if path is not None else default_config_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(asdict(cfg), indent=2)
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=path.name, suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(text)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
