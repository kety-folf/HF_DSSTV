"""Pick the transfer profile from a measured SNR (dB in 2500 Hz).

Thresholds were measured in stage 3 Task 5 on the dense layout against the
receiver's own reported SNR (see DEFAULT_THRESHOLDS); on-air data may still
retune them.

Families (stage 3, Task 6). The six profiles form two families of three, one
per fountain symbol size; a picture never leaves its family:

    A (32-byte symbols): ROBUST -> STANDARD -> PSK8
    B (48-byte symbols): FAST   -> HYPER    -> QAM32

The CONNECT's ``max_profile_id`` byte carries the offer: the sender offers the
top of the operator's family (PSK8 = A, QAM32 = B), so the family is decoded
from that byte (``offered_family``). The receiver picks the family from its
connect SNR, capped at the offered one (A < B: an offer of B still lets a weak
path fall back to A, as before stage 3), then the highest rung of that family
its SNR supports, never a profile id above the offer (``allowed_profiles``).
"""
from __future__ import annotations

import math
from collections.abc import Mapping
from types import MappingProxyType

from hf_dsstv.modem.params import PROFILE_BY_ID, PROFILES, Profile

# Stage 3 Task 5 (dense layout), receiver scale, docs/perf/thresholds.md and
# testing/thresholds.py. Rule, the same for every finite threshold:
#   T(mode) = lowest receiver-reported SNR X such that, in every 1 dB bin of the
#   reference frame's report from X up, the mode's frame decodes >= 97 % of the
#   time on awgn, good AND moderate (worst channel), with the reference frame
#   being both the rung below and a ROBUST frame (the CONNECT case), + 3 dB margin.
# Paired channels (same fading and noise for every mode), 200 trials per point.
# Because the condition is on the receiver's own report, the estimator's fading
# pessimism (reports saturate near 18 dB on moderate, 7.5 dB on poor) is built in.
DEFAULT_THRESHOLDS: Mapping[str, float] = MappingProxyType({
    "ROBUST": float("-inf"),
    "STANDARD": 2.0,   # 97 % from report -1 (good, moderate) + 3
    "PSK8": 6.0,       # 97 % from report 3 (moderate given STANDARD/ROBUST) + 3
    "FAST": 10.0,      # 97 % from report 7 (good, given ROBUST) + 3
    "HYPER": 15.0,     # 97 % from report 12 (good, given FAST/ROBUST) + 3
    "QAM32": 18.0,     # 97 % from report 15 (good, given HYPER/ROBUST) + 3
})

FAMILY_A = "A"
FAMILY_B = "B"
DEFAULT_FAMILY = FAMILY_B  # today's behaviour: offer the fast family, weak paths fall back to A
# Ladders in throughput order (one rung per ACK in rate.RateSelector).
FAMILY_LADDERS: Mapping[str, tuple[str, ...]] = MappingProxyType({
    FAMILY_A: ("ROBUST", "STANDARD", "PSK8"),
    FAMILY_B: ("FAST", "HYPER", "QAM32"),
})
_FAMILY_ORDER = (FAMILY_A, FAMILY_B)  # slow to fast; an offer caps at its family


def family_name_of(profile_name: str) -> str:
    """'A' or 'B' for a profile name."""
    for fam, ladder in FAMILY_LADDERS.items():
        if profile_name in ladder:
            return fam
    raise ValueError(f"no family for {profile_name!r}")


def offer_max_profile_id(family: str) -> int:
    """The CONNECT max_profile_id for an operator family choice: its top rung."""
    if family not in FAMILY_LADDERS:
        raise ValueError(f"family must be one of {tuple(FAMILY_LADDERS)}, got {family!r}")
    return PROFILES[FAMILY_LADDERS[family][-1]].id


def offered_family(max_profile_id: int) -> str:
    """Decode the family from a CONNECT's max_profile_id byte.

    A known id gives its own family; an id above every known profile is the
    widest offer (B); a negative or odd value is the narrowest (A).
    """
    try:
        cap = int(max_profile_id)
    except (TypeError, ValueError, OverflowError):
        return FAMILY_A
    prof = PROFILE_BY_ID.get(cap)
    if prof is not None:
        return family_name_of(prof.name)
    return FAMILY_B if cap > max(PROFILE_BY_ID) else FAMILY_A


# Modes the automatic choice never picks (connect and in-transfer speed changes).
# They stay fully available when the operator picks them by hand (broadcast mode).
# Remove a name here once an on-air recording of that mode decodes.
MANUAL_ONLY: frozenset[str] = frozenset({"PSK8", "QAM32"})


def allowed_profiles(max_profile_id: int) -> dict[str, tuple[Profile, ...]]:
    """Per family (slow to fast), the rungs an offer allows, in ladder order.

    Families above the offered one are excluded; within the allowed families a
    rung is allowed only if its id is <= max_profile_id (so a pre-stage-3 offer
    of HYPER (3) allows ROBUST, STANDARD, FAST, HYPER exactly as before).
    """
    try:
        cap = int(max_profile_id)
    except (TypeError, ValueError, OverflowError):
        cap = -1
    top = _FAMILY_ORDER.index(offered_family(cap))
    out: dict[str, tuple[Profile, ...]] = {}
    for fam in _FAMILY_ORDER[:top + 1]:
        out[fam] = tuple(PROFILES[n] for n in FAMILY_LADDERS[fam]
                         if PROFILES[n].id <= cap and n not in MANUAL_ONLY)
    return out


def choose_profile(
    snr_db: float,
    thresholds: Mapping[str, float] = DEFAULT_THRESHOLDS,
    max_profile_id: int = 2,
) -> Profile:
    """The profile a receiver accepts for an offer of ``max_profile_id``.

    The fastest allowed family that has a rung whose threshold is <= snr_db,
    then the highest such rung of that family. ROBUST is the fallback
    (non-finite or very low SNR, a cap below 0, or no threshold met). Never
    raises on odd input.
    """
    best = PROFILES["ROBUST"]
    try:
        snr = float(snr_db)
    except (TypeError, ValueError, OverflowError):
        return best
    if math.isnan(snr):
        return best
    allowed = allowed_profiles(max_profile_id)
    for fam in reversed(_FAMILY_ORDER):
        ok = [p for p in allowed.get(fam, ())
              if thresholds.get(p.name) is not None and thresholds[p.name] <= snr]
        if ok:
            return ok[-1]
    return best
