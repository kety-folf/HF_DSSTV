import json

from hf_dsstv.station.segments import (
    Segment,
    SegmentTable,
    check_segment,
    load_segments,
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


def test_packaged_file_loads():
    t = load_segments()
    assert t.verified is False
    assert t.segments == []
    assert t.source.startswith("TO FILL")


def test_load_custom(tmp_path):
    p = tmp_path / "s.json"
    p.write_text(json.dumps({"source": "me", "verified": True, "segments": [
        {"band": "40m", "start_hz": 7030000, "end_hz": 7040000}]}))
    t = load_segments(p)
    assert t.verified is True
    assert t.segments == [Segment("40m", 7030000, 7040000, "")]
