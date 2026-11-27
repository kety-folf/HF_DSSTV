"""Band-segment table and the TX segment guard."""
from __future__ import annotations

import json
import re
from dataclasses import dataclass
from importlib import resources
from pathlib import Path


@dataclass
class Segment:
    band: str
    start_hz: int
    end_hz: int
    note: str = ""


@dataclass
class SegmentTable:
    segments: list[Segment]
    source: str
    verified: bool


@dataclass
class GuardResult:
    ok: bool
    reason: str


NO_READOUT = "no frequency readout — check you are in a digital segment"
UNVERIFIED_PREFIX = "segment table not verified: "


def load_segments(path: Path | None = None) -> SegmentTable:
    if path is None:
        text = resources.files("hf_dsstv.data").joinpath("nz_segments.json").read_text(
            encoding="utf-8")
    else:
        text = Path(path).read_text(encoding="utf-8")
    data = json.loads(text)
    segs = [Segment(band=s["band"], start_hz=int(s["start_hz"]), end_hz=int(s["end_hz"]),
                    note=s.get("note", "")) for s in data.get("segments", [])]
    return SegmentTable(segments=segs, source=str(data.get("source", "")),
                        verified=bool(data.get("verified", False)))


_LSB_TOKEN = re.compile(r"LSB|-L(?![A-Z0-9])")


def sideband_of(mode: str | None) -> str:
    """"LSB" or "USB" for the rig's reported mode, for the segment guard.

    LSB when the mode names it: "LSB" anywhere in it (LSB, LSB-D, LSB-D1,
    PKTLSB) or an "-L" suffix token (Yaesu DATA-L, RTTY-L, CW-L). Everything
    else is checked as USB: USB, USB-D, DATA-U, PKTUSB, and also modes whose
    sideband cannot be told from the name alone (DATA-R, FSK-R, DIG, AM, FM,
    unknown or no mode). The guard does not judge the mode itself (an AM or FM
    transmitter is the operator's choice); it only places the signal.
    """
    m = str(mode or "").strip().upper()
    return "LSB" if _LSB_TOKEN.search(m) else "USB"


def check_segment(table: SegmentTable, dial_hz: float | None, sideband: str = "USB",
                  center_hz: float = 1500.0, half_bw_hz: float = 250.0) -> GuardResult:
    if dial_hz is None:
        return GuardResult(True, NO_READOUT)
    if sideband.upper() == "LSB":
        lo, hi = dial_hz - center_hz - half_bw_hz, dial_hz - center_hz + half_bw_hz
    else:
        lo, hi = dial_hz + center_hz - half_bw_hz, dial_hz + center_hz + half_bw_hz
    span = f"{lo / 1e3:.3f}-{hi / 1e3:.3f} kHz"
    seg = next((s for s in table.segments if s.start_hz <= lo and hi <= s.end_hz), None)
    if seg is not None:
        ok, reason = True, f"{span} inside {seg.band} segment"
    else:
        ok, reason = False, f"{span} is not inside any digital segment"
    if not table.verified:
        # Unverified table: still checked, but warn only, never block (R34).
        if not table.segments:
            reason = f"{span}; no segments listed ({table.source}) — check you are in a digital segment"
        elif not ok:
            reason += " — TX allowed, check the band plan"
        return GuardResult(True, UNVERIFIED_PREFIX + reason)
    return GuardResult(ok, reason)
