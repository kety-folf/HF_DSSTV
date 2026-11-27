"""Rig control adapters and factory."""
from __future__ import annotations

from hf_dsstv.rig.base import Rig, RigError, ptt_guard, release_ptt
from hf_dsstv.rig.flrig import FlrigRig
from hf_dsstv.rig.hamlib import HamlibRig
from hf_dsstv.rig.serial_ptt import SerialPttRig
from hf_dsstv.rig.vox import VoxRig
from hf_dsstv.station.config import RigConfig

DEFAULT_PORTS = {"flrig": 12345, "hamlib": 4532}


def make_rig(cfg: RigConfig) -> Rig:
    backend = cfg.backend.lower()
    if backend == "flrig":
        return FlrigRig(cfg.host, cfg.port or DEFAULT_PORTS["flrig"])
    if backend == "hamlib":
        return HamlibRig(cfg.host, cfg.port or DEFAULT_PORTS["hamlib"])
    if backend == "serial":
        return SerialPttRig(cfg.serial_port, cfg.serial_line, cfg.serial_invert)
    if backend == "vox":
        return VoxRig()
    raise RigError(f"unknown rig backend {cfg.backend!r} (flrig, hamlib, serial or vox)")


__all__ = [
    "Rig", "RigError", "ptt_guard", "release_ptt", "FlrigRig", "HamlibRig",
    "SerialPttRig", "VoxRig", "make_rig", "DEFAULT_PORTS",
]
