import io
from types import SimpleNamespace

import pytest
from PIL import Image

from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.strips import (
    STRIP_ROWS,
    StripAssembler,
    encode_strips,
    pad_to_strips,
    strip_count,
    strip_header,
    strip_tid,
)
from hf_dsstv.picture.transfer import (
    COMPACT_LEN,
    HeaderReceived,
    ImageComplete,
    ImageHeader,
    TransferReceiver,
    _compact_bytes,
    _parse_compact,
    plan_broadcast,
)


def _picture(w=64, h=48):
    img = Image.new("RGB", (w, h))
    px = img.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = (x * 4 % 256, y * 5 % 256, (x + y) % 256)
    return img


def _decode(webp):
    return Image.open(io.BytesIO(webp)).convert("RGB")


def test_strip_count_and_padding():
    assert strip_count(240) == 15
    assert strip_count(250) == 16
    assert strip_count(16) == 1
    padded = pad_to_strips(_picture(64, 250))
    assert padded.size == (64, 256)
    with pytest.raises(ValueError):
        strip_count(0)


def test_encode_strips_gives_one_band_per_16_rows():
    bands = encode_strips(_picture(320, 240), quality=60)
    assert len(bands) == 15
    for b in bands:
        assert _decode(b).size == (320, STRIP_ROWS)


def test_strip_tid_wraps_and_base_is_recoverable():
    assert strip_tid(250, 10) == 4
    base = 250
    for i in range(15):
        t = strip_tid(base, i)
        assert (t - i) & 0xFF == base


def test_compact_header_round_trips_strip_fields():
    h = ImageHeader("ZL1ABC", "CQ", 7, 0, 320, 16, 500, strip_index=3, strip_count=15)
    back = _parse_compact(_compact_bytes(h) + b"\x00" * 10, 7, 0)
    assert len(_compact_bytes(h)) == COMPACT_LEN
    assert (back.strip_index, back.strip_count, back.width, back.height, back.length) == (
        3, 15, 320, 16, 500)


def test_compact_header_rejects_index_out_of_range():
    h = ImageHeader("ZL1ABC", "CQ", 7, 0, 320, 16, 500, strip_index=15, strip_count=15)
    with pytest.raises(ValueError):
        _parse_compact(_compact_bytes(h) + b"\x00" * 10, 7, 0)


def test_assembler_completes_out_of_order_and_renders_partial():
    img = _picture(64, 48)
    bands = encode_strips(img, quality=90)
    asm = StripAssembler()
    order = [2, 0]
    pic = None
    for i in order:
        h = strip_header("ZL1ABC", 40, i, len(bands), 0, 64, bands[i])
        pic = asm.add(h, bands[i])
    assert pic is not None
    assert pic.received == [0, 2]
    assert pic.missing == [1]
    assert not pic.complete
    out = pic.render()
    assert out.size == (64, 48)
    # band 1 was never received, so its rows stay black
    assert out.crop((0, 16, 64, 32)).getextrema() == ((0, 0), (0, 0), (0, 0))
    assert out.crop((0, 0, 64, 16)).getextrema()[0][1] > 0


def test_assembler_rejects_duplicates_and_mismatches():
    bands = encode_strips(_picture(64, 32), quality=90)
    asm = StripAssembler()
    h0 = strip_header("ZL1ABC", 40, 0, 2, 0, 64, bands[0])
    assert asm.add(h0, bands[0]) is not None
    assert asm.add(h0, bands[0]) is None  # duplicate
    # a different strip count under the same base id is a different picture: it replaces
    wrong_count = strip_header("ZL1ABC", 40, 1, 3, 0, 64, bands[1])
    replaced = asm.add(wrong_count, bands[1])
    assert replaced is not None and replaced.count == 3 and replaced.received == [1]
    not_striped = ImageHeader("ZL1ABC", "CQ", 40, 0, 64, 16, 10)
    assert asm.add(not_striped, bands[1]) is None


def test_assembler_rejects_undecodable_band():
    asm = StripAssembler()
    h = strip_header("ZL1ABC", 40, 0, 1, 0, 64, b"not a webp")
    assert asm.add(h, b"not a webp") is None


def _frames(plan, profile):
    return [SimpleNamespace(payloads=pkts, profile=profile) for _, pkts in plan]


def test_end_to_end_bands_through_packets_and_receiver():
    prof = PROFILES["ROBUST"]
    img = _picture(64, 48)
    bands = encode_strips(img, quality=80)
    rx = TransferReceiver()
    asm = StripAssembler()
    completed = []
    for i, webp in enumerate(bands):
        h = strip_header("ZL1ABC", 90, i, len(bands), prof.id, 64, webp)
        plan = plan_broadcast(webp, h, 0.25)
        for fr in _frames(plan, prof):
            for ev in rx.add_frame(fr):
                if isinstance(ev, ImageComplete):
                    completed.append(ev)
    assert len(completed) == 3
    pics = [asm.add(ev.header, ev.webp) for ev in completed]
    assert pics[-1].complete
    assert pics[-1].missing == []
    out = pics[-1].render()
    assert out.size == (64, 48)


def test_end_to_end_dropped_band_leaves_rest_usable():
    prof = PROFILES["ROBUST"]
    bands = encode_strips(_picture(64, 48), quality=80)
    rx = TransferReceiver()
    asm = StripAssembler()
    last = None
    for i, webp in enumerate(bands):
        if i == 1:
            continue  # this band never arrives
        h = strip_header("ZL1ABC", 90, i, len(bands), prof.id, 64, webp)
        for fr in _frames(plan_broadcast(webp, h, 0.25), prof):
            for ev in rx.add_frame(fr):
                if isinstance(ev, ImageComplete):
                    last = asm.add(ev.header, ev.webp)
    assert last is not None
    assert last.missing == [1]
    assert not last.complete
