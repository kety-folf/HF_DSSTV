"""Frame-level types shared by the modem and the link layer."""
from __future__ import annotations

from dataclasses import dataclass

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem.params import Profile


@dataclass
class DecodedFrame:
    profile: Profile
    frame_class: FrameClass
    payloads: list[bytes | None]
    snr_db: float
    freq_offset_hz: float
    start_sample: int
