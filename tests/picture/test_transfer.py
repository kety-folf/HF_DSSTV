import numpy as np
import hf_dsstv.picture.transfer as tr
import pytest

from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import PACKET_OVERHEAD, Packet, PacketType, pack_packet, unpack_packet
from hf_dsstv.modem import params
from hf_dsstv.modem.frames import DecodedFrame
from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.transfer import (
    COMPACT_LEN,
    HeaderReceived,
    ImageComplete,
    ImageHeader,
    Progress,
    TransferConflict,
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


def hdr(tid, length=5000, pid=1, frm="ZL4DOG", to="CQ"):
    return ImageHeader(frm, to, tid, pid, 320, 240, length)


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
    hr = [e for e in ev if isinstance(e, HeaderReceived)]
    assert len(hr) == 1 and hr[0].header.length == 5000


def test_compact_header_cadence_and_full_header_repeat():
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
    h = hdr(6)
    n = len(plan_broadcast(rbytes(5000, 4), h, 0.25))
    # Controller ruling (Task 6 fix): the old 2.5-4.5 min bound was set for the
    # 2.32 s frames; the revised 58-symbol frames (~3.08 s) put a 5000-byte picture
    # at 25% redundancy at ~5.5 min, so the bound is 4.5-6.5 min. The dense-pilot
    # 68-symbol frames (params.FRAME_SECONDS, 3.613 s) give 106 frames = 6.38 min.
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
def test_roundtrip_each_profile(pid):
    prof = [p for p in PROFILES.values() if p.id == pid][0]
    img = rbytes(1500, 10 + pid)
    h = hdr(9, length=1500, pid=pid)
    ev = run_plan(plan_broadcast(img, h, 0.25), prof)
    assert sum(isinstance(e, HeaderReceived) for e in ev) == 1
    done = [e for e in ev if isinstance(e, ImageComplete)]
    assert len(done) == 1 and done[0].webp == img and done[0].transfer_id == 9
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
        for fc, pk in plan[:4]:  # the full header frame and the first data, repeated
            events += rx.add_frame(DecodedFrame(prof, fc, pk, 10.0, 0.0, 0))
    assert sum(isinstance(e, HeaderReceived) for e in events) == 1


def test_data_buffered_until_header_and_cap():
    prof = PROFILES["STANDARD"]
    img = rbytes(1000, 8)
    plan = plan_broadcast(img, hdr(13, length=1000), 0.5)
    data_frames = [f for f in plan if f[0] == FrameClass.DATA]
    rx = TransferReceiver()
    ev = []
    for fc, pk in data_frames:
        ev += rx.add_frame(DecodedFrame(prof, fc, pk, 10.0, 0.0, 0))
    assert not any(isinstance(e, ImageComplete) for e in ev)
    for fc, pk in plan[:1]:  # the full header frame (one IMAGE_HEADER packet)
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
    pa = plan_broadcast(img_a, hdr(20, length=600, frm="ZL4DOG"), 0.4)
    pb = plan_broadcast(img_b, hdr(20, length=700, frm="VK2ABC"), 0.4)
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


# ---------------------------------------------------------------- lifecycle
STD = PROFILES["STANDARD"]


def feed(rx, plan, prof=STD):
    ev = []
    for fc, pk in plan:
        ev += rx.add_frame(DecodedFrame(prof, fc, pk, 10.0, 0.0, 0))
    return ev


def test_resend_same_call_tid_different_content_completes_again():
    a, b = rbytes(500, 31), rbytes(700, 32)
    rx = TransferReceiver()
    ev1 = feed(rx, plan_broadcast(a, hdr(40, length=500), 0.4))
    ev2 = feed(rx, plan_broadcast(b, hdr(40, length=700), 0.4))
    d1 = [e for e in ev1 if isinstance(e, ImageComplete)]
    d2 = [e for e in ev2 if isinstance(e, ImageComplete)]
    assert [e.webp for e in d1] == [a] and [e.webp for e in d2] == [b]
    assert d2[0].header.length == 700


def test_identical_rebroadcast_of_completed_transfer_ignored():
    a = rbytes(500, 33)
    plan = plan_broadcast(a, hdr(41, length=500), 0.4)
    rx = TransferReceiver()
    feed(rx, plan)
    again = feed(rx, plan)
    assert not any(isinstance(e, (HeaderReceived, ImageComplete)) for e in again)


def test_stale_transfer_expires():
    a = rbytes(500, 34)
    plan = plan_broadcast(a, hdr(42, length=500), 0.4)
    rx = TransferReceiver(expire_frames=20)
    half = len(plan) // 2
    feed(rx, plan[:half])
    assert ("ZL4DOG", 42) in rx._transfers
    for _ in range(21):
        rx.add_frame(DecodedFrame(STD, FrameClass.DATA, [None, None], 0.0, 0.0, 0))
    assert rx._transfers == {} and rx._tid_key == {}
    # a completed transfer also expires, and then the same broadcast is accepted afresh
    rx2 = TransferReceiver(expire_frames=20)
    assert any(isinstance(e, ImageComplete) for e in feed(rx2, plan))
    for _ in range(21):
        rx2.add_frame(DecodedFrame(STD, FrameClass.DATA, [None, None], 0.0, 0.0, 0))
    assert any(isinstance(e, ImageComplete) and e.webp == a for e in feed(rx2, plan))


def test_stale_pending_data_expires():
    plan = plan_broadcast(rbytes(500, 35), hdr(43, length=500), 0.4)
    rx = TransferReceiver(expire_frames=5)
    feed(rx, [f for f in plan if f[0] == FrameClass.DATA][:3])
    assert rx._pending_data[43]
    for _ in range(6):
        rx.add_frame(DecodedFrame(STD, FrameClass.DATA, [None, None], 0.0, 0.0, 0))
    assert 43 not in rx._pending_data


def test_reset_and_forget():
    a = rbytes(500, 36)
    plan = plan_broadcast(a, hdr(44, length=500), 0.4)
    rx = TransferReceiver()
    assert any(isinstance(e, ImageComplete) for e in feed(rx, plan))
    rx.forget("zl4dog", 44)
    assert any(isinstance(e, ImageComplete) for e in feed(rx, plan))
    rx.reset()
    assert rx._transfers == {}
    assert any(isinstance(e, ImageComplete) for e in feed(rx, plan))


def test_pictures_from_different_calls_same_tid_in_turn_do_not_mix():
    a, b = rbytes(500, 39), rbytes(600, 40)
    rx = TransferReceiver()
    ev = feed(rx, plan_broadcast(a, hdr(45, length=500), 0.4))
    ev += feed(rx, plan_broadcast(b, hdr(45, length=600, frm="VK2ABC"), 0.4))
    done = {e.header.from_call: e.webp for e in ev if isinstance(e, ImageComplete)}
    assert done == {"ZL4DOG": a, "VK2ABC": b}


def test_conflict_event_emitted_once():
    pa = plan_broadcast(rbytes(500, 41), hdr(46, length=500), 0.4)
    pb = plan_broadcast(rbytes(600, 42), hdr(46, length=600, frm="VK2ABC"), 0.4)
    rx = TransferReceiver()
    inter = [f for pair in zip(pa, pb) for f in pair]
    ev = feed(rx, inter)
    conflicts = [e for e in ev if isinstance(e, TransferConflict)]
    assert len(conflicts) == 1
    assert conflicts[0].transfer_id == 46 and set(conflicts[0].calls) == {"ZL4DOG", "VK2ABC"}


def test_receiver_never_raises_on_garbage():
    rng = np.random.default_rng(99)
    rx = TransferReceiver()
    size = STD.info_bytes_per_codeword
    events = []
    for i in range(300):
        raw = rng.bytes(size)
        events += rx.add_frame(DecodedFrame(STD, FrameClass.DATA, [raw, rng.bytes(int(rng.integers(0, 80)))], 0.0, 0.0, 0))
    # valid-CRC packets with random payloads of every type and truncated sizes
    for ptype in PacketType:
        for psize in (6, 8, 10, 20, 31, 32, 42):
            for idx in (0, 1, 7):
                pl = rng.bytes(max(psize - PACKET_OVERHEAD, 0))
                p = pack_packet(Packet(ptype, int(rng.integers(0, 256)), idx, pl), psize)
                events += rx.add_frame(DecodedFrame(STD, FrameClass.HEADER, [p, p], 0.0, 0.0, 0))
    # truncated but otherwise valid headers
    h = hdr(50, length=500)
    good = tr._compact_bytes(h)
    for cut in (0, 1, 8, 16, 24, 25):
        for ptype, size in ((PacketType.COMPACT_HEADER, cut + 6), (PacketType.IMAGE_HEADER, cut + 6)):
            p = pack_packet(Packet(ptype, 50, 0, good[:cut]), max(size, 6))
            events += rx.add_frame(DecodedFrame(STD, FrameClass.HEADER, [p], 0.0, 0.0, 0))
    assert not any(isinstance(e, ImageComplete) for e in events)


def test_plan_validation_extra():
    img = rbytes(100, 50)
    h = hdr(1, length=100)
    for bad in (-0.1, 1.5):
        with pytest.raises(ValueError):
            plan_broadcast(img, h, bad)
        with pytest.raises(ValueError):
            estimate_airtime_s(100, h, bad)
    with pytest.raises(ValueError):
        estimate_airtime_s(0, h, 0.25)
    with pytest.raises(ValueError):
        estimate_airtime_s(-5, h, 0.25)
    assert plan_broadcast(img, h, 1.0) and plan_broadcast(img, h, 0.0)


def test_plan_raises_valueerror_when_pool_exceeded(monkeypatch):
    img = rbytes(100, 51)
    h = hdr(1, length=100)
    monkeypatch.setattr(tr, "pool_size", lambda k: k)
    with pytest.raises(ValueError):
        plan_broadcast(img, h, 0.25)
    with pytest.raises(ValueError):
        estimate_airtime_s(100, h, 0.25)

def test_data_packet_with_nonzero_source_block_does_not_raise():
    # C1: a CRC-valid DATA packet whose fountain SBN byte != 0 used to panic raptorq.
    img = rbytes(5000, 60)
    plan = plan_broadcast(img, hdr(61), 0.25)
    size = STD.info_bytes_per_codeword
    rx = TransferReceiver()
    ev = []
    for n, (fc, pk) in enumerate(plan):
        ev += rx.add_frame(DecodedFrame(STD, fc, pk, 10.0, 0.0, 0))
        if n == 2:
            good = next(unpack_packet(p) for f, ps in plan for p in ps
                        if unpack_packet(p).ptype == PacketType.DATA)
            bad_payload = bytes([6]) + good.payload[1:]
            bad = pack_packet(Packet(PacketType.DATA, 61, 60000, bad_payload), size)
            ev += rx.add_frame(DecodedFrame(STD, FrameClass.DATA, [bad, bad], 10.0, 0.0, 0))
    done = [e for e in ev if isinstance(e, ImageComplete)]
    assert len(done) == 1 and done[0].webp == img


def test_conflicts_pruned_when_transfers_expire():
    pa = plan_broadcast(rbytes(500, 41), hdr(47, length=500), 0.4)
    pb = plan_broadcast(rbytes(600, 42), hdr(47, length=600, frm="VK2ABC"), 0.4)
    rx = TransferReceiver(expire_frames=20)
    feed(rx, [f for pair in zip(pa, pb) for f in pair][:4])
    assert rx._conflicts
    for _ in range(21):
        rx.add_frame(DecodedFrame(STD, FrameClass.DATA, [None, None], 0.0, 0.0, 0))
    assert rx._transfers == {} and rx._conflicts == set()
    # the same conflict re-alerts after expiry
    ev = feed(rx, [f for pair in zip(pa, pb) for f in pair][:4])
    assert sum(isinstance(e, TransferConflict) for e in ev) == 1


# ---------------------------------------------------------------- public packet builders (Plan 2 Task 5)
_GOLDEN = {  # sha256 of plan_broadcast output; re-captured when the thumbnail was
    # dropped from the full header (stage 3 Task 1b, wire format change). With the
    # old 150-byte thumbnail the plans were 144 / 68 / 46 frames.
    0: (134, "6304e3e1c0a5ba7641dc2aa3d07f5c3e01f515be14022d2b7545c15628ec4ca4"),
    1: (64, "4665a9439bbd6d41750022e9ccd8bc06cf31dac65f66ba7e9f391b6560d872ab"),
    2: (44, "7c6b7563843ad03eac28129c863fe7795e2502994a3a71700b387ede2589a01e"),
}


@pytest.mark.parametrize("pid", [0, 1, 2])
def test_plan_broadcast_output_unchanged_by_builder_refactor(pid):
    import hashlib
    import random

    img = random.Random(5).randbytes(3000)
    h = ImageHeader("ZL1AAA", "CQ", 9, pid, 320, 240, len(img))
    plan = plan_broadcast(img, h, 0.25)
    m = hashlib.sha256()
    for fc, pk in plan:
        m.update(bytes([int(fc)]))
        for p in pk:
            m.update(p)
    assert (len(plan), m.hexdigest()) == _GOLDEN[pid]


def test_full_header_packet_public_builder():
    h = hdr(17, length=4000)
    size = PROFILES["STANDARD"].info_bytes_per_codeword
    raw = tr.full_header_packet(h, size)
    assert len(raw) == size
    p = unpack_packet(raw)
    assert p.ptype == PacketType.IMAGE_HEADER and p.index == 0 and p.transfer_id == 17
    # the full header is exactly the compact fields: no n_parts, thumb_len or thumbnail
    assert tr.FULL_HEADER_LEN == COMPACT_LEN and tr.FULL_HEADER_PACKETS == 1
    assert p.payload[:COMPACT_LEN] == tr._compact_bytes(h)
    assert not any(p.payload[COMPACT_LEN:])  # only zero padding after the fields


# ---------------------------------------------------------------- no thumbnail (stage 3 Task 1b)
def test_header_has_no_thumbnail_field():
    import dataclasses
    names = {f.name for f in dataclasses.fields(ImageHeader)}
    assert not any("thumb" in n for n in names)
    assert not hasattr(tr, "ThumbnailReceived") and not hasattr(tr, "header_packets")
    # a stale positional thumbnail argument is refused, not taken as strip_index
    with pytest.raises(TypeError):
        ImageHeader("ZL4DOG", "CQ", 1, 1, 320, 240, 100, b"thumb")


def test_airtime_lower_without_thumbnail():
    # Same picture, before and after: QVGA 320x240 WebP q60 of a seeded noisy
    # gradient = 16904 bytes, STANDARD, 25 % redundancy. With the old 126-byte
    # protocol thumbnail the plan was 356 frames (1097.5 s); without it, 352
    # frames (1085.2 s): the two full-header copies drop from 3 frames to 1 each.
    # (Seconds at the former 3.083 s frame; with the 3.613 s dense frame 352
    # frames are 1271.8 s. The frame counts do not depend on the layout.)
    prof = PROFILES["STANDARD"]
    h = hdr(7, length=16904, pid=prof.id)
    before_frames = 356
    est = estimate_airtime_s(16904, h, 0.25)
    assert est == pytest.approx(352 * params.FRAME_SECONDS)
    assert est < before_frames * params.FRAME_SECONDS
    assert len(plan_broadcast(rbytes(16904, 70), h, 0.25)) == 352
    # each full header occupies exactly one HEADER frame
    plan = plan_broadcast(rbytes(16904, 70), h, 0.25)
    full_frames = [i for i, (fc, pk) in enumerate(plan)
                   if any(unpack_packet(p).ptype == PacketType.IMAGE_HEADER for p in pk)]
    assert len(full_frames) == 2
    assert all(sum(unpack_packet(p).ptype == PacketType.IMAGE_HEADER for p in plan[i][1]) == 1
               for i in full_frames)


def test_old_thumbnail_parts_are_ignored():
    # IMAGE_HEADER packets with index > 0 (thumbnail parts from an older sender)
    # are dropped; the picture still completes
    img = rbytes(1000, 71)
    plan = plan_broadcast(img, hdr(72, length=1000), 0.4)
    size = STD.info_bytes_per_codeword
    junk = pack_packet(Packet(PacketType.IMAGE_HEADER, 72, 1, b"old thumb"), size)
    ev = feed(TransferReceiver(), [(FrameClass.HEADER, [junk, junk])] + plan)
    assert [e.webp for e in ev if isinstance(e, ImageComplete)] == [img]


def test_compact_and_data_packet_builders():
    h = hdr(3, length=1234)
    size = PROFILES["FAST"].info_bytes_per_codeword
    c = unpack_packet(tr.compact_header_packet(h, size))
    assert c.ptype == PacketType.COMPACT_HEADER and c.transfer_id == 3 and c.index == 0
    assert int.from_bytes(c.payload[21:25], "big") == 1234
    d = unpack_packet(tr.data_packet(3, 513, b"\x00abc", size))
    assert d.ptype == PacketType.DATA and d.transfer_id == 3 and d.index == 513
    assert d.payload[:4] == b"\x00abc"
