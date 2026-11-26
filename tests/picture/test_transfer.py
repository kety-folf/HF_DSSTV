import numpy as np
import pytest

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import PACKET_OVERHEAD, Packet, PacketType, pack_packet, unpack_packet
from hf_dsstv.modem import params
from hf_dsstv.modem.frames import DecodedFrame
from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.transfer import (
    HeaderReceived,
    ImageComplete,
    ImageHeader,
    Progress,
    ThumbnailReceived,
    TransferReceiver,
    estimate_airtime_s,
    plan_broadcast,
)


def rbytes(n, seed=0):
    return np.random.default_rng(seed).bytes(n)


def run_plan(frames_plan, prof, drop=0.0, seed=0):
    rng = np.random.default_rng(seed)
    rx = TransferReceiver()
    events = []
    for fc, pkts in frames_plan:
        if rng.random() < drop:
            continue
        events += rx.add_frame(DecodedFrame(prof, fc, pkts, 20.0, 0.0, 0))
    return events


def hdr(tid, thumb=b"t" * 200, length=5000, pid=1, frm="ZL4DOG", to="CQ"):
    return ImageHeader(frm, to, tid, pid, 320, 240, length, thumb)


def frame_dur():
    return params.FRAME_SECONDS


def test_broadcast_complete_with_losses():
    img = rbytes(5000, 1)
    plan = plan_broadcast(img, hdr(3), 0.25)
    ev = run_plan(plan, PROFILES["STANDARD"], drop=0.15, seed=1)
    done = [e for e in ev if isinstance(e, ImageComplete)]
    assert len(done) == 1 and done[0].webp == img and done[0].header.from_call == "ZL4DOG"


def test_late_joiner_uses_compact_header():
    img = rbytes(5000, 2)
    plan = plan_broadcast(img, hdr(4), 0.6)
    ev = run_plan(plan[6:], PROFILES["STANDARD"])  # missed the opening header
    assert any(isinstance(e, ImageComplete) and e.webp == img for e in ev)
    # the header came from a compact header: no thumbnail
    hr = [e for e in ev if isinstance(e, HeaderReceived)]
    assert len(hr) == 1 and hr[0].header.thumbnail == b""


def test_compact_header_cadence_and_thumbnail_repeat():
    plan = plan_broadcast(rbytes(5000, 3), hdr(5))
    classes = [fc for fc, _ in plan]
    # every run of DATA frames is at most 8 long
    run = longest = 0
    for fc in classes:
        run = run + 1 if fc == FrameClass.DATA else 0
        longest = max(longest, run)
    assert 1 <= longest <= 8
    # the full header appears exactly twice (index-0 IMAGE_HEADER packets)
    full = 0
    compact = 0
    for fc, pkts in plan:
        if fc != FrameClass.HEADER:
            continue
        for p in pkts:
            up = unpack_packet(p)
            assert up is not None
            if up.ptype == PacketType.IMAGE_HEADER and up.index == 0:
                full += 1
            if up.ptype == PacketType.COMPACT_HEADER:
                compact += 1
    assert full == 2
    assert compact >= 1
    # the plan opens with the full header and the repeat sits in the middle
    first_data = classes.index(FrameClass.DATA)
    assert all(c == FrameClass.HEADER for c in classes[:first_data])
    idx0 = [
        i for i, (fc, pk) in enumerate(plan)
        if fc == FrameClass.HEADER
        and any((u := unpack_packet(p)).ptype == PacketType.IMAGE_HEADER and u.index == 0 for p in pk)
    ]
    assert idx0[0] == 0 and 0.3 < idx0[1] / len(plan) < 0.7


def test_airtime_in_spec_range():
    h = hdr(6, thumb=b"t" * 250)
    n = len(plan_broadcast(rbytes(5000, 4), h, 0.25))
    # Controller ruling (Task 6 fix): the old 2.5-4.5 min bound was set for the
    # 2.32 s frames; the revised 58-symbol frames (params.FRAME_SECONDS, ~3.08 s)
    # put a 5000-byte picture at 25% redundancy at ~5.7 min, so the bound is 4.5-6.5 min.
    airtime = estimate_airtime_s(5000, h, 0.25)
    assert airtime == pytest.approx(n * params.FRAME_SECONDS)
    assert 4.5 * 60 < airtime < 6.5 * 60
    assert estimate_airtime_s(5000, h, 0.25) == pytest.approx(
        estimate_frames_via_plan(5000, h, 0.25) * frame_dur(), abs=frame_dur() * 1.01
    )


def estimate_frames_via_plan(n, h, red):
    return len(plan_broadcast(rbytes(n, 9), h, red))


@pytest.mark.parametrize("n", [100, 1000, 5000, 12000])
@pytest.mark.parametrize("pid", [0, 1, 2])
def test_estimate_agrees_with_plan(n, pid):
    h = hdr(7, length=n, pid=pid)
    plan = plan_broadcast(rbytes(n, n), h, 0.25)
    est = estimate_airtime_s(n, h, 0.25)
    assert abs(est - len(plan) * frame_dur()) <= frame_dur()


def test_every_frame_full_and_valid_packets():
    for pid in (0, 1, 2):
        prof = [p for p in PROFILES.values() if p.id == pid][0]
        plan = plan_broadcast(rbytes(777, pid), hdr(8, length=777, pid=pid), 0.3)
        for fc, pkts in plan:
            assert len(pkts) == prof.codewords_per_frame
            for p in pkts:
                assert len(p) == prof.info_bytes_per_codeword
                assert unpack_packet(p) is not None
        # last frame has no empty slots and is not a header frame
        assert plan[-1][0] == FrameClass.DATA


@pytest.mark.parametrize("pid", [0, 1, 2])
def test_roundtrip_each_profile_with_thumbnail(pid):
    prof = [p for p in PROFILES.values() if p.id == pid][0]
    img = rbytes(1500, 10 + pid)
    thumb = rbytes(250, 20 + pid)
    h = hdr(9, thumb=thumb, length=1500, pid=pid)
    ev = run_plan(plan_broadcast(img, h, 0.25), prof)
    assert sum(isinstance(e, HeaderReceived) for e in ev) == 1
    th = [e for e in ev if isinstance(e, ThumbnailReceived)]
    assert len(th) == 1 and th[0].webp == thumb and th[0].transfer_id == 9
    done = [e for e in ev if isinstance(e, ImageComplete)]
    assert len(done) == 1 and done[0].webp == img
    assert done[0].header.thumbnail == thumb
    assert (done[0].header.width, done[0].header.height, done[0].header.length) == (320, 240, 1500)
    assert done[0].header.to_call == "CQ" and done[0].header.profile_id == pid


def test_progress_at_most_once_per_frame_and_monotonic():
    prof = PROFILES["STANDARD"]
    img = rbytes(2000, 5)
    plan = plan_broadcast(img, hdr(10, length=2000), 0.25)
    rx = TransferReceiver()
    last = 0
    for fc, pk in plan:
        ev = rx.add_frame(DecodedFrame(prof, fc, pk, 10.0, 0.0, 0))
        prog = [e for e in ev if isinstance(e, Progress)]
        assert len(prog) <= 1
        for p in prog:
            assert p.received >= last and p.k == 63
            last = p.received
    assert last > 0


def test_none_and_corrupt_payloads_ignored():
    prof = PROFILES["STANDARD"]
    img = rbytes(1000, 6)
    plan = plan_broadcast(img, hdr(11, length=1000), 0.5)
    rx = TransferReceiver()
    events = []
    for fc, pk in plan:
        bad = bytearray(pk[0])
        bad[10] ^= 0xFF  # CRC failure
        events += rx.add_frame(DecodedFrame(prof, fc, [bytes(bad), None], 5.0, 0.0, 0))
        events += rx.add_frame(DecodedFrame(prof, fc, [None, pk[1]], 5.0, 0.0, 0))
    # half the packets were corrupted or lost; still decodable with 50% overhead? may not be
    # complete, but must not raise and must never emit a wrong image
    for e in events:
        if isinstance(e, ImageComplete):
            assert e.webp == img
    assert rx.add_frame(DecodedFrame(prof, FrameClass.DATA, [None, None], 0.0, 0.0, 0)) == []


def test_duplicate_headers_emit_single_events():
    prof = PROFILES["STANDARD"]
    plan = plan_broadcast(rbytes(500, 7), hdr(12, length=500), 0.25)
    rx = TransferReceiver()
    events = []
    for _ in range(3):
        for fc, pk in plan[:4]:  # full header frames, repeated
            events += rx.add_frame(DecodedFrame(prof, fc, pk, 10.0, 0.0, 0))
    assert sum(isinstance(e, HeaderReceived) for e in events) == 1
    assert sum(isinstance(e, ThumbnailReceived) for e in events) == 1


def test_data_buffered_until_header_and_cap():
    prof = PROFILES["STANDARD"]
    img = rbytes(1000, 8)
    plan = plan_broadcast(img, hdr(13, length=1000, thumb=b""), 0.5)
    data_frames = [f for f in plan if f[0] == FrameClass.DATA]
    rx = TransferReceiver()
    ev = []
    for fc, pk in data_frames:
        ev += rx.add_frame(DecodedFrame(prof, fc, pk, 10.0, 0.0, 0))
    assert not any(isinstance(e, ImageComplete) for e in ev)
    for fc, pk in plan[:1]:  # the full header (no thumbnail: one packet)
        ev += rx.add_frame(DecodedFrame(prof, fc, pk, 10.0, 0.0, 0))
    assert any(isinstance(e, ImageComplete) and e.webp == img for e in ev)

    # cap: flood of garbage-but-valid DATA packets stays bounded
    rx2 = TransferReceiver()
    size = prof.info_bytes_per_codeword
    for i in range(1000):
        p = pack_packet(Packet(PacketType.DATA, 77, i, bytes(size - PACKET_OVERHEAD)), size)
        rx2.add_frame(DecodedFrame(prof, FrameClass.DATA, [p, p], 10.0, 0.0, 0))
    assert len(rx2._pending_data[77]) == 2000


def test_transfers_kept_apart_by_callsign():
    prof = PROFILES["STANDARD"]
    img_a, img_b = rbytes(600, 11), rbytes(700, 12)
    pa = plan_broadcast(img_a, hdr(20, length=600, frm="ZL4DOG", thumb=b""), 0.4)
    pb = plan_broadcast(img_b, hdr(20, length=700, frm="VK2ABC", thumb=b""), 0.4)
    ev = run_plan(pa + pb, prof)
    done = {e.header.from_call: e.webp for e in ev if isinstance(e, ImageComplete)}
    assert done == {"ZL4DOG": img_a, "VK2ABC": img_b}


def test_header_validation():
    with pytest.raises(ValueError):
        plan_broadcast(rbytes(10), hdr(1, pid=9, length=10), 0.25)
    with pytest.raises(ValueError):
        plan_broadcast(b"", hdr(1, length=0), 0.25)
    with pytest.raises(ValueError):
        plan_broadcast(rbytes(10), hdr(1, length=11), 0.25)
