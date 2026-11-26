"""Picture preparation: loading, size presets, WebP compression, thumbnails."""
from __future__ import annotations

import io
from enum import Enum
from pathlib import Path

from PIL import Image, ImageOps

MAX_ORIGINAL = (640, 496)
THUMB_SIZE = (40, 30)
THUMB_MAX_BYTES = 300
_LANCZOS = Image.Resampling.LANCZOS


class SizePreset(Enum):
    SMALL = (160, 120)
    QVGA = (320, 240)
    VGA = (640, 480)
    ORIGINAL = None


def _has_transparency(img: Image.Image) -> bool:
    return img.mode in ("RGBA", "LA", "PA") or (
        img.mode == "P" and "transparency" in img.info
    ) or (img.mode in ("RGB", "L") and "transparency" in img.info)


def load_image(path: str | Path) -> Image.Image:
    """Load any image as RGB, upright.

    32-bit BMPs (e.g. MMSSTV) often carry an all-zero alpha channel; that is
    ignored. Any other transparency is composited onto black.
    """
    with Image.open(path) as src:
        img = ImageOps.exif_transpose(src)
        img.load()
    if img.mode == "RGBA" and img.getchannel("A").getextrema() == (0, 0):
        return img.convert("RGB")
    if _has_transparency(img):
        rgba = img.convert("RGBA")
        bg = Image.new("RGBA", rgba.size, (0, 0, 0, 255))
        return Image.alpha_composite(bg, rgba).convert("RGB")
    return img.convert("RGB")


def _fit(img: Image.Image, box: tuple[int, int]) -> Image.Image:
    w, h = img.size
    scale = min(box[0] / w, box[1] / h)
    nw = max(1, min(box[0], round(w * scale)))
    nh = max(1, min(box[1], round(h * scale)))
    if (nw, nh) == (w, h):
        return img
    return img.resize((nw, nh), _LANCZOS)


def prepare_image(img: Image.Image, preset: SizePreset) -> Image.Image:
    img = img.convert("RGB")
    if preset is SizePreset.ORIGINAL:
        w, h = img.size
        if w <= MAX_ORIGINAL[0] and h <= MAX_ORIGINAL[1]:
            return img
        return _fit(img, MAX_ORIGINAL)
    box = preset.value
    fitted = _fit(img, box)
    canvas = Image.new("RGB", box, (0, 0, 0))
    canvas.paste(fitted, ((box[0] - fitted.width) // 2, (box[1] - fitted.height) // 2))
    return canvas


def compress_webp(img: Image.Image, quality: int) -> bytes:
    if not isinstance(quality, int) or not 1 <= quality <= 100:
        raise ValueError(f"quality must be an int in 1..100, got {quality!r}")
    buf = io.BytesIO()
    img.convert("RGB").save(buf, format="WEBP", quality=quality, method=6, lossless=False)
    return buf.getvalue()


def make_thumbnail(img: Image.Image) -> bytes:
    small = _fit(img.convert("RGB"), THUMB_SIZE)
    data = b""
    for q in range(50, 0, -5):
        data = compress_webp(small, q)
        if len(data) <= THUMB_MAX_BYTES:
            break
    return data
