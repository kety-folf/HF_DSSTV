"""Rig control adapters and factory."""
from __future__ import annotations

from hf_dsstv.rig.base import Rig, RigError, ptt_guard, release_ptt
from hf_dsstv.rig.flrig import FlrigRig
from hf_dsstv.rig.hamlib import HamlibRig
from hf_dsstv.rig.pmr171 import Pmr171Rig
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
    if backend == "pmr171":
        if not cfg.serial_port:
            raise RigError("PMR-171: set the serial port (the radio's USB COM port)")
        return Pmr171Rig(cfg.serial_port, cfg.serial_baud)
    if backend == "vox":
        return VoxRig()
    raise RigError(f"unknown rig backend {cfg.backend!r} (flrig, hamlib, serial, pmr171 or vox)")


__all__ = [
    "Rig", "RigError", "ptt_guard", "release_ptt", "FlrigRig", "HamlibRig",
    "Pmr171Rig", "SerialPttRig", "VoxRig", "make_rig", "DEFAULT_PORTS",
]
