"""Striped pictures: a picture is sent as horizontal bands, each a separate
transfer, so every band that arrives can be shown even if the rest never does.

Rules (see docs/superpowers/specs/2026-11-28-strips-design.md):
  * Band height is ``STRIP_ROWS``. The picture is padded at the bottom with
    black to a whole number of bands, so every band is exactly ``STRIP_ROWS``
    high and the picture height is ``strip_count * STRIP_ROWS``.
  * Band ``i`` is transfer id ``(base_tid + i) & 0xFF``, so the receiver can
    recover ``base_tid`` from any band as ``(transfer_id - strip_index) & 0xFF``.
  * Band 0 carries the picture thumbnail; the others do not.
"""
from __future__ import annotations

import io
from dataclasses import dataclass, field

from PIL import Image

from hf_dsstv.picture.compress import compress_webp
from hf_dsstv.picture.transfer import ImageHeader

STRIP_ROWS = 16


def strip_count(height: int, rows: int = STRIP_ROWS) -> int:
    if height <= 0 or rows <= 0:
        raise ValueError("height and rows must be positive")
    return -(-height // rows)


def pad_to_strips(img: Image.Image, rows: int = STRIP_ROWS) -> Image.Image:
    """Return ``img`` padded at the bottom with black to a whole number of bands."""
    h = strip_count(img.height, rows) * rows
    if h == img.height:
        return img.convert("RGB")
    canvas = Image.new("RGB", (img.width, h), (0, 0, 0))
    canvas.paste(img.convert("RGB"), (0, 0))
    return canvas


def encode_strips(img: Image.Image, quality: int, rows: int = STRIP_ROWS) -> list[bytes]:
    """WebP bytes for each band, top to bottom."""
    padded = pad_to_strips(img, rows)
    out = []
    for y in range(0, padded.height, rows):
        band = padded.crop((0, y, padded.width, y + rows))
        out.append(compress_webp(band, quality))
    return out


def strip_tid(base_tid: int, index: int) -> int:
    return (base_tid + index) & 0xFF


def strip_header(call: str, base_tid: int, index: int, count: int, profile_id: int,
                 width: int, webp: bytes, thumbnail: bytes = b"",
                 rows: int = STRIP_ROWS) -> ImageHeader:
    return ImageHeader(
        from_call=call, to_call="CQ", transfer_id=strip_tid(base_tid, index),
        profile_id=profile_id, width=width, height=rows, length=len(webp),
        thumbnail=thumbnail if index == 0 else b"",
        strip_index=index, strip_count=count,
    )


@dataclass
class StripPicture:
    """Bands received so far for one striped picture."""
    from_call: str
    base_tid: int
    width: int
    count: int
    rows: int = STRIP_ROWS
    parts: dict[int, bytes] = field(default_factory=dict)  # index -> webp
    bad: set[int] = field(default_factory=set)  # bands that did not decode

    @property
    def height(self) -> int:
        return self.count * self.rows

    @property
    def received(self) -> list[int]:
        return sorted(self.parts)

    @property
    def missing(self) -> list[int]:
        return [i for i in range(self.count) if i not in self.parts]

    @property
    def complete(self) -> bool:
        return not self.missing

    def add(self, header: ImageHeader, webp: bytes) -> bool:
        """Store one band. Returns False if it is not a band of this picture or
        does not decode; bands are checked before being kept."""
        if header.strip_count != self.count or header.width != self.width:
            return False
        if header.height != self.rows:
            return False
        idx = header.strip_index
        if not 0 <= idx < self.count or idx in self.parts:
            return False
        try:
            Image.open(io.BytesIO(webp)).convert("RGB")
        except BaseException:
            self.bad.add(idx)
            return False
        self.parts[idx] = webp
        return True

    def render(self) -> Image.Image:
        """The picture so far: missing bands are black."""
        canvas = Image.new("RGB", (self.width, self.height), (0, 0, 0))
        for idx, webp in self.parts.items():
            band = Image.open(io.BytesIO(webp)).convert("RGB")
            canvas.paste(band, (0, idx * self.rows))
        return canvas


def save_strip_picture(outdir, pic: "StripPicture", stem: str, band_index: int,
                       band_webp: bytes, *, mean_snr_db: float | None,
                       freq_offset_hz: float | None = None,
                       freq_hz: float | None = None) -> "Path":
    """Save one newly received band and rewrite the picture so far.

    Writes ``<stem>_sNN.webp`` (the band), ``<stem>.png`` (the picture so far,
    missing bands black) and ``<stem>.json`` (received/missing bands). Returns the
    PNG path. Files of earlier bands are kept; the same ``stem`` is reused for
    every band of one picture.
    """
    import datetime
    import json
    from pathlib import Path

    outdir = Path(outdir)
    outdir.mkdir(parents=True, exist_ok=True)
    (outdir / f"{stem}_s{band_index:02d}.webp").write_bytes(band_webp)
    png = outdir / f"{stem}.png"
    pic.render().save(png)
    meta = {
        "from_call": pic.from_call, "base_transfer_id": pic.base_tid,
        "width": pic.width, "height": pic.height, "strip_rows": pic.rows,
        "strips": pic.count, "received": pic.received, "missing": pic.missing,
        "complete": pic.complete,
        "mean_snr_db": None if mean_snr_db is None else float(mean_snr_db),
        "freq_offset_hz": None if freq_offset_hz is None else float(freq_offset_hz),
        "received_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
    }
    if freq_hz is not None:
        meta["freq_hz"] = float(freq_hz)
    (outdir / f"{stem}.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
    return png


class StripAssembler:
    """Groups received bands by (from_call, base transfer id)."""

    def __init__(self) -> None:
        self._pictures: dict[tuple[str, int], StripPicture] = {}

    def add(self, header: ImageHeader, webp: bytes) -> StripPicture | None:
        """Add one band. Returns the picture it belongs to (or None if rejected)."""
        if header.strip_count <= 0:
            return None
        base = (header.transfer_id - header.strip_index) & 0xFF
        key = (header.from_call, base)
        pic = self._pictures.get(key)
        if pic is None or pic.count != header.strip_count or pic.width != header.width:
            pic = StripPicture(header.from_call, base, header.width, header.strip_count,
                               rows=header.height)
            self._pictures[key] = pic
        return pic if pic.add(header, webp) else None
