import json

import pytest

from hf_dsstv.station.segments import (
    Segment,
    SegmentTable,
    check_segment,
    load_segments,
    sideband_of,
)

TABLE = SegmentTable(segments=[Segment("20m", 14070000, 14089000, "digital")],
                     source="test", verified=True)


def test_usb_inside_ok():
    r = check_segment(TABLE, 14070000, center_hz=1500)
    assert r.ok is True


def test_usb_top_edge_out():
    r = check_segment(TABLE, 14087500)
    assert r.ok is False
    assert r.reason


def test_usb_bottom_edge():
    # dial + 1500 - 250 = start exactly -> ok; one Hz lower -> not ok
    assert check_segment(TABLE, 14068750).ok is True
    assert check_segment(TABLE, 14068749).ok is False


def test_lsb_maths():
    # LSB occupies dial-1750 .. dial-1250
    assert check_segment(TABLE, 14071750, sideband="LSB").ok is True
    assert check_segment(TABLE, 14071749, sideband="LSB").ok is False
    assert check_segment(TABLE, 14090250, sideband="LSB").ok is True
    assert check_segment(TABLE, 14090251, sideband="LSB").ok is False


def test_no_readout():
    r = check_segment(TABLE, None)
    assert r.ok is True
    assert r.reason == "no frequency readout — check you are in a digital segment"


def test_unverified_prefix():
    t = SegmentTable(segments=TABLE.segments, source="x", verified=False)
    assert check_segment(t, 14070000).reason.startswith("segment table not verified: ")
    r = check_segment(t, 14087500)
    assert r.ok is True  # warn-only until verified (R34)
    assert r.reason.startswith("segment table not verified: ")
    assert "not inside" in r.reason


def test_empty_unverified_table_warns_but_ok():
    t = SegmentTable(segments=[], source="x", verified=False)
    r = check_segment(t, 7000000)
    assert r.ok is True
    assert r.reason.startswith("segment table not verified: ")


# RSM General User Radio Licence for Amateur Radio Operators (NZ Gazette 2025-go3272): HF band edges.
RSM_HF_BANDS = [
    (1_800_000, 1_950_000), (3_500_000, 3_900_000), (5_351_500, 5_366_500),
    (7_000_000, 7_300_000), (10_100_000, 10_150_000), (14_000_000, 14_350_000),
    (18_068_000, 18_168_000), (21_000_000, 21_450_000), (24_890_000, 24_990_000),
    (28_000_000, 29_700_000),
]
# Beacons that must never fall inside a segment (NCDXF network).
BEACONS_HZ = [14_100_000, 18_110_000, 21_150_000, 24_930_000, 28_200_000]


def test_packaged_file_loads():
    t = load_segments()
    assert t.verified is True
    assert len(t.segments) == 14
    assert "RSM" in t.source and "NZART" in t.source


def test_packaged_segments_inside_licensed_bands_and_avoid_beacons():
    t = load_segments()
    for s in t.segments:
        assert s.start_hz < s.end_hz
        assert any(lo <= s.start_hz and s.end_hz <= hi for lo, hi in RSM_HF_BANDS), s
        for b in BEACONS_HZ:
            assert not (s.start_hz <= b <= s.end_hz), (s, b)


@pytest.mark.parametrize("dial_hz,ok", [
    (14_074_000, True),    # 20 m digimodes, signal 14075.25-14075.75 kHz
    (7_040_000, True),     # 40 m digimodes
    (5_351_500, True),     # 60 m, 500 Hz digimode slot: 5352.75-5353.25 kHz
    (14_200_000, False),   # 20 m SSB
    (14_099_000, False),   # would straddle the 14100 kHz NCDXF beacon
    (7_100_000, False),    # 40 m SSB
])
def test_packaged_table_blocks_outside_digimode_segments(dial_hz, ok):
    r = check_segment(load_segments(), dial_hz)
    assert r.ok is ok, r.reason


def test_load_custom(tmp_path):
    p = tmp_path / "s.json"
    p.write_text(json.dumps({"source": "me", "verified": True, "segments": [
        {"band": "40m", "start_hz": 7030000, "end_hz": 7040000}]}))
    t = load_segments(p)
    assert t.verified is True
    assert t.segments == [Segment("40m", 7030000, 7040000, "")]


@pytest.mark.parametrize("mode,side", [
    ("LSB", "LSB"), ("lsb", "LSB"), ("LSB-D", "LSB"), ("LSB-D1", "LSB"), ("PKTLSB", "LSB"),
    ("DATA-L", "LSB"), ("RTTY-L", "LSB"), ("CW-L", "LSB"),
    ("USB", "USB"), ("USB-D", "USB"), ("DATA-U", "USB"), ("PKTUSB", "USB"),
    ("DATA-R", "USB"), ("FSK-R", "USB"), ("DIG", "USB"), ("AM", "USB"), ("FM", "USB"),
    ("FM-N", "USB"), ("", "USB"), (None, "USB"),
])
def test_sideband_of_mode(mode, side):
    assert sideband_of(mode) == side


def test_am_fm_modes_are_placed_as_usb_and_not_blocked_in_segment():
    for mode in ("AM", "FM"):
        assert check_segment(TABLE, 14_075_000, sideband_of(mode)).ok is True