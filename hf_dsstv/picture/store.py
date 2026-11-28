"""Saving received pictures: file names and JSON sidecar shared by the CLI ``rx``
command and the station engine (Ruling R12).

For a picture from ``from_call`` with transfer id ``tid`` the stem is
``<from_call with / replaced by ->_<tid>`` (``_2``, ``_3``, ... appended when
that name is already taken: nothing is overwritten), and the files are ``<stem>.webp``
(the raw received bytes, always written), ``<stem>.png`` (when the bytes decode)
and ``<stem>.json`` (the sidecar). No thumbnail file is written: thumbnails
are not sent on air, and the gallery scales the saved PNG down in memory.
"""
from __future__ import annotations

import datetime
import io
import json
from pathlib import Path

from PIL import Image

from hf_dsstv.modem.params import PROFILE_BY_ID
from hf_dsstv.picture.transfer import ImageHeader


def picture_stem(from_call: str, transfer_id: int) -> str:
    return f"{from_call.replace('/', '-')}_{transfer_id}"


_SUFFIXES = (".webp", ".png", ".json")


def free_stem(outdir: Path, stem: str) -> str:
    """``stem`` if none of its picture files exist in ``outdir``, else the first
    free ``stem_2``, ``stem_3``, ... Ids are 8-bit, so a station's pictures
    reuse them: an earlier picture is never overwritten (final review I5)."""
    outdir = Path(outdir)
    cand, n = stem, 1
    while any((outdir / f"{cand}{s}").exists() for s in _SUFFIXES):
        n += 1
        cand = f"{stem}_{n}"
    return cand


def save_png(webp: bytes, path: Path) -> bool:
    """Decode received image bytes to PNG. Received data may be anything, so a
    decode failure returns False instead of raising (file-system errors on the
    output directory still raise)."""
    try:
        img = Image.open(io.BytesIO(webp)).convert("RGB")
    except (KeyboardInterrupt, SystemExit):
        raise
    except BaseException:
        return False
    img.save(path)
    return True


def save_received_picture(outdir: Path, header: ImageHeader, webp: bytes, *,
                          mean_snr_db: float | None, freq_offset_hz: float | None,
                          freq_hz: float | None = None) -> tuple[Path, bool]:
    """Write ``<stem>.webp``, ``<stem>.png`` (if it decodes) and ``<stem>.json``.

    Returns (png path, decoded ok). ``freq_hz`` (the rig's dial frequency) is
    added to the sidecar only when it is not None.
    """
    outdir = Path(outdir)
    outdir.mkdir(parents=True, exist_ok=True)
    stem = free_stem(outdir, picture_stem(header.from_call, header.transfer_id))
    prof = PROFILE_BY_ID.get(header.profile_id)
    meta = {
        "from_call": header.from_call,
        "to_call": header.to_call,
        "transfer_id": header.transfer_id,
        "profile": prof.name if prof is not None else None,
        "width": header.width,
        "height": header.height,
        "bytes": len(webp),
        "mean_snr_db": None if mean_snr_db is None else float(mean_snr_db),
        "freq_offset_hz": None if freq_offset_hz is None else float(freq_offset_hz),
        "received_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
    }
    if freq_hz is not None:
        meta["freq_hz"] = float(freq_hz)
    (outdir / f"{stem}.webp").write_bytes(webp)
    png = outdir / f"{stem}.png"
    ok = save_png(webp, png)
    meta["png"] = png.name if ok else None
    (outdir / f"{stem}.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
    return png, ok
