import struct

import numpy as np
import pytest
from PIL import Image

from hf_dsstv.picture.compress import (
    MAX_ORIGINAL,
    SizePreset,
    compress_webp,
    load_image,
    make_thumbnail,
    prepare_image,
)


def _write_v4_bmp(path, rgba: np.ndarray) -> None:
    """Write a top-down 32-bit BITMAPV4HEADER BMP with an explicit alpha mask."""
    h, w, _ = rgba.shape
    # BGRA byte order in file.
    pix = rgba[..., [2, 1, 0, 3]].tobytes()
    header = struct.pack(
        "<IiiHHIIiiII IIII I 36s III",
        108, w, -h, 1, 32, 3, len(pix), 2835, 2835, 0, 0,
        0x00FF0000, 0x0000FF00, 0x000000FF, 0xFF000000,
        0x73524742,  # 'sRGB'
        bytes(36), 0, 0, 0,
    )
    assert len(header) == 108
    off = 14 + len(header)
    with open(path, "wb") as f:
        f.write(b"BM" + struct.pack("<IHHI", off + len(pix), 0, 0, off))
        f.write(header)
        f.write(pix)


def test_mmsstv_32bit_bmp_with_zero_alpha(tmp_path):
    arr = np.zeros((256, 320, 4), np.uint8)
    arr[..., 0] = 200
    arr[..., 3] = 0
    p = tmp_path / "stock.bmp"
    Image.fromarray(arr, "RGBA").save(p)
    # Confirm the fixture really is a 32-bit BMP.
    assert int.from_bytes(p.read_bytes()[28:30], "little") == 32
    img = load_image(p)
    assert img.mode == "RGB" and img.size == (320, 256) and img.getpixel((10, 10))[0] == 200


def test_bmp_v4_alpha_mask_zero_alpha_ignored(tmp_path):
    arr = np.zeros((256, 320, 4), np.uint8)
    arr[..., 0] = 200
    arr[..., 3] = 0
    p = tmp_path / "v4.bmp"
    _write_v4_bmp(p, arr)
    assert Image.open(p).mode == "RGBA"  # fixture genuinely exercises the RGBA path
    img = load_image(p)
    assert img.mode == "RGB" and img.getpixel((10, 10)) == (200, 0, 0)


def test_rgba_with_real_alpha_composited_on_black(tmp_path):
    arr = np.zeros((8, 8, 4), np.uint8)
    arr[..., :3] = 200
    arr[:, :4, 3] = 255
    p = tmp_path / "a.png"
    Image.fromarray(arr, "RGBA").save(p)
    img = load_image(p)
    assert img.mode == "RGB"
    assert img.getpixel((1, 1)) == (200, 200, 200)
    assert img.getpixel((6, 1)) == (0, 0, 0)


def test_palette_transparency_composited_on_black(tmp_path):
    im = Image.new("P", (4, 4), 0)
    im.putpalette([255, 0, 0] + [0] * 765)
    p = tmp_path / "p.png"
    im.save(p, transparency=0)
    img = load_image(p)
    assert img.mode == "RGB" and img.getpixel((1, 1)) == (0, 0, 0)


def test_original_keeps_mmsstv_size():
    img = Image.new("RGB", (320, 256), "blue")
    assert prepare_image(img, SizePreset.ORIGINAL).size == (320, 256)


def test_large_rotated_photo_original(tmp_path):
    img = Image.new("RGB", (4000, 3000), "green")
    exif = img.getexif()
    exif[0x0112] = 6
    p = tmp_path / "phone.jpg"
    img.save(p, exif=exif)
    out = prepare_image(load_image(p), SizePreset.ORIGINAL)
    assert out.size[0] <= 640 and out.size[1] <= 496 and out.size[1] > out.size[0]


def test_preset_pads_not_crops():
    out = prepare_image(Image.new("RGB", (320, 256), "red"), SizePreset.QVGA)
    assert out.size == (320, 240) and out.getpixel((0, 120)) == (0, 0, 0)
    assert out.getpixel((160, 120)) == (255, 0, 0)


@pytest.mark.parametrize("preset", [SizePreset.SMALL, SizePreset.QVGA, SizePreset.VGA])
def test_presets_exact_size(preset):
    out = prepare_image(Image.new("RGB", (100, 300), "red"), preset)
    assert out.size == preset.value


def test_max_original_constant():
    assert MAX_ORIGINAL == (640, 496)


def test_thumbnail_size_cap():
    noisy = Image.fromarray(np.random.default_rng(0).integers(0, 256, (240, 320, 3), dtype=np.uint8))
    assert len(make_thumbnail(noisy)) <= 300


def test_thumbnail_is_small_webp():
    data = make_thumbnail(Image.new("RGB", (320, 240), "red"))
    assert data[:4] == b"RIFF" and data[8:12] == b"WEBP"


def _gradient_image():
    y, x = np.mgrid[0:240, 0:320]
    base = np.stack([x * 255 / 319, y * 255 / 239, (x + y) * 255 / 558], axis=-1)
    noise = np.random.default_rng(1).normal(0, 12, base.shape)
    return Image.fromarray(np.clip(base + noise, 0, 255).astype(np.uint8))


def test_qvga_webp_budget():
    img = _gradient_image()
    n = len(compress_webp(img, 60))
    print("qvga q60 bytes:", n)
    assert 2_000 < n < 12_000


def test_compress_webp_deterministic_and_validates():
    img = _gradient_image()
    assert compress_webp(img, 60) == compress_webp(img, 60)
    assert compress_webp(img, 30) != compress_webp(img, 90)
    for bad in (0, 101, -5):
        with pytest.raises(ValueError):
            compress_webp(img, bad)
