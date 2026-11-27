"""Pick the transfer profile from a measured SNR (dB in 2500 Hz).

Thresholds are the plan defaults (Ruling R35): the Plan 1 baseline would allow
lower ones, but the frame SNR estimator reads 3-4 dB low on "moderate" paths,
so retuning waits for on-air data.
"""
from __future__ import annotations

import math
from collections.abc import Mapping
from types import MappingProxyType

from hf_dsstv.modem.params import PROFILES, Profile

DEFAULT_THRESHOLDS: Mapping[str, float] = MappingProxyType(
    # HYPER: FAST's 14 dB + 6 dB measured 16-QAM gap (AWGN, 97% frame success)
    # + 3 dB margin. Sweep in docs/superpowers/plans/2026-11-28-hyper-and-dynamic-arq.md.
    {"ROBUST": float("-inf"), "STANDARD": 6.0, "FAST": 14.0, "HYPER": 23.0}
)


def choose_profile(
    snr_db: float,
    thresholds: Mapping[str, float] = DEFAULT_THRESHOLDS,
    max_profile_id: int = 2,
) -> Profile:
    """Highest profile whose threshold is <= snr_db, never above max_profile_id.

    ROBUST is the fallback (non-finite or very low SNR, a cap below 0, or no
    threshold met). Never raises on odd input.
    """
    best = PROFILES["ROBUST"]
    try:
        snr = float(snr_db)
        cap = int(max_profile_id)
    except (TypeError, ValueError, OverflowError):
        return best
    if math.isnan(snr):
        return best
    for name, prof in PROFILES.items():
        t = thresholds.get(name)
        if t is None or prof.id > cap:
            continue
        if t <= snr and prof.id > best.id:
            best = prof
    return best
