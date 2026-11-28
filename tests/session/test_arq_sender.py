import dataclasses
import logging
import math
import random

import pytest

from hf_dsstv.link.control import (
    Accept, Ack, Connect, Disconnect, DisconnectReason, Over, from_packet,
)
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.link.packets import PacketType, unpack_packet
from hf_dsstv.modem.frames import DecodedFrame, frame_seconds
from hf_dsstv.modem.params import PROFILES
from hf_dsstv.picture.fountain import symbol_size
from hf_dsstv.picture.transfer import ImageComplete, ImageHeader, TransferReceiver
from hf_dsstv.session import (
    ArqConfig, ArqSender, CancelTimer, Completed, Failed, Notify, Progress, SenderState,
    SetTimer, StateChanged, Transmit, choose_profile,
)
from hf_dsstv.session.profile_select import DEFAULT_THRESHOLDS

ME, PEER, SID = "ZL1AAA", "ZL2BBB", 42
F = frame_seconds(PROFILES["ROBUST"])


def image(n=5000, seed=1):
    return random.Random(seed).randbytes(n)


def header(img):
    return ImageHeader("NOCALL", "CQ", 0, 0, 320, 240, len(img))


def sender(n=5000, cfg=None):
    img = image(n)
    return ArqSender(ME, PEER, SID, img, header(img), cfg or ArqConfig())


def accept(pid=1, sid=SID, frm=PEER, to=ME):
    return Accept(frm, to, sid, profile_id=pid, snr_db=9)


def ack(received, needed, decoded=False, sid=SID):
    return Ack(PEER, ME, sid, received=received, needed=needed, decoded=decoded, snr_db=8)


def of(actions, kind):
    return [a for a in actions if isinstance(a, kind)]


def one_tx(actions) -> Transmit:
    tx = of(actions, Transmit)
    assert len(tx) == 1, actions
    return tx[0]


def packets(tx: Transmit):
    """[(frame_index, profile, frame_class, Packet)] for every slot."""
    out = []
    for i, (prof, fc, pkts) in enumerate(tx.frames):
        assert len(pkts) == prof.codewords_per_frame
        for raw in pkts:
            assert len(raw) == prof.info_bytes_per_codeword
            pkt = unpack_packet(raw)
            assert pkt is not None
            out.append((i, prof, fc, pkt))
    return out


def data_orders(tx):
    return [p.index for _, _, _, p in packets(tx) if p.ptype == PacketType.DATA]


def controls(tx):
    return [from_packet(p) for _, _, _, p in packets(tx)
            if p.ptype not in (PacketType.DATA, PacketType.IMAGE_HEADER, PacketType.COMPACT_HEADER)]


def done(s):
    """Report completion of the Transmit the sender is waiting on (as the engine would)."""
    return s.on_tx_done(s.pending_tx_id)


def timers_set(actions):
    return {a.name: a.delay_s for a in of(actions, SetTimer)}


def connected(pid=1, n=5000, cfg=None):
    s = sender(n, cfg)
    s.start()
    done(s)
    first = s.on_control(accept(pid), 10.0)
    return s, first


# ---------------------------------------------------------------- config
def test_arqconfig_derived_timers():
    t = ArqConfig().resolved()
    # 68-symbol dense-pilot frame (3.613 s), rx latency 3.5 s (docs/perf/dense_default.md)
    assert t.frame_s == pytest.approx(3.613, abs=1e-3)
    # connect wait covers two single-frame decodes (rx_latency_single_s 2.5 s), which
    # keeps six unanswered attempts well inside Ruling R8's 95 s
    assert t.connect_wait_s == pytest.approx(max(8.0, F + 2 * 2.5 + 1.0))
    assert t.connect_wait_s == pytest.approx(9.61, abs=0.01)
    # silence tolerates two consecutive lost frames (R3 revisited, Task 6 fix round 1)
    assert t.silence_s == pytest.approx(3 * F + 2.5)
    assert t.silence_s == pytest.approx(13.34, abs=0.01)
    assert t.ack_wait_s == pytest.approx(t.silence_s + 2 * 3.5 + 1.0)
    assert t.ack_wait_s == pytest.approx(21.34, abs=0.01)
    assert t.linger_s == pytest.approx(2 * t.ack_wait_s + 2 * F)
    assert t.linger_s == pytest.approx(49.90, abs=0.01)
    assert t.idle_s == pytest.approx(max(60.0, 3 * (t.ack_wait_s + 2 * F + 1.0)))
    assert t.idle_s == pytest.approx(88.70, abs=0.01)
    assert t.pending_s == 50.0


def test_arqconfig_frozen_explicit_and_floor():
    cfg = ArqConfig()
    with pytest.raises(dataclasses.FrozenInstanceError):
        cfg.burst_frames = 3
    assert (cfg.max_burst_frames, cfg.rx_latency_s, cfg.rx_latency_single_s,
            cfg.turnaround_s) == (48, 3.5, 2.5, 1.0)
    t = ArqConfig(connect_wait_s=5.0, ack_wait_s=4.0, silence_s=2.0, linger_s=7.0, idle_s=9.0).resolved()
    assert (t.connect_wait_s, t.ack_wait_s, t.silence_s, t.linger_s, t.idle_s) == (5.0, 4.0, 2.0, 7.0, 9.0)
    # a fast modem/receiver never pushes the derived connect wait below the spec's 8 s
    assert ArqConfig(rx_latency_single_s=0.1, turnaround_s=0.1).resolved().connect_wait_s == 8.0
    # explicit silence feeds the derived ACK wait
    assert ArqConfig(silence_s=3.0).resolved().ack_wait_s == pytest.approx(3.0 + 2 * 3.5 + 1.0)
    for bad in ({"connect_attempts": 0}, {"burst_frames": 0}, {"max_burst_frames": 0},
                {"max_missed_acks": 0}, {"margin_packets": -1}, {"transfer_timeout_s": 0},
                {"transfer_timeout_s": float("inf")}, {"transfer_timeout_s": float("nan")},
                {"pending_s": float("inf")}):
        with pytest.raises(ValueError):
            ArqConfig(**bad)


# ---------------------------------------------------------------- choose_profile
@pytest.mark.parametrize("snr, cap, want", [
    (-3, 2, "ROBUST"), (7, 2, "STANDARD"), (20, 1, "STANDARD"), (20, 2, "FAST"),
    (1.99, 2, "ROBUST"), (2.0, 2, "STANDARD"), (9.9, 2, "STANDARD"), (10.0, 2, "FAST"),
    (30, 0, "ROBUST"), (-40, 2, "ROBUST"), (float("nan"), 2, "ROBUST"),
    (float("inf"), 2, "FAST"), (20, 9, "HYPER"), (14, 9, "FAST"), (20, -1, "ROBUST"),
])
def test_choose_profile(snr, cap, want):
    assert choose_profile(snr, max_profile_id=cap) is PROFILES[want]


def test_choose_profile_up_and_down_with_snr_and_custom_thresholds():
    seq = [0, 8, 15, 9, 1]
    assert [choose_profile(s).name for s in seq] == ["ROBUST", "STANDARD", "FAST", "STANDARD", "ROBUST"]
    custom = {"ROBUST": float("-inf"), "STANDARD": 3.0, "FAST": 10.0}
    assert choose_profile(4, custom).name == "STANDARD"
    assert choose_profile(11, custom).name == "FAST"
    assert DEFAULT_THRESHOLDS == {"ROBUST": float("-inf"), "STANDARD": 2.0, "FAST": 10.0, "HYPER": 15.0,
                                  "PSK8": 6.0, "QAM32": 18.0}  # stage 3 Task 5, docs/perf/thresholds.md


# ---------------------------------------------------------------- connect
def test_start_sends_busy_checked_connect_and_transfer_timer():
    s = sender()
    a = s.start()
    tx = one_tx(a)
    assert tx.needs_busy_check and not tx.cw_id
    assert len(tx.frames) == 1
    prof, fc, _ = tx.frames[0]
    assert prof is PROFILES["ROBUST"] and fc == FrameClass.CONTROL
    assert controls(tx) == [Connect(ME, PEER, SID, attempt=1, max_profile_id=5)]  # QAM32: top of family B
    assert timers_set(a) == {"transfer": 600.0}
    assert s.state == SenderState.CONNECTING
    assert s.start() == []  # only once


def test_no_answer_six_connects_then_failed():
    s = sender()
    tx = [one_tx(s.start())]
    wait = ArqConfig().resolved().connect_wait_s
    for _ in range(5):
        assert timers_set(done(s)) == {"connect": pytest.approx(wait)}
        tx.append(one_tx(s.on_timer("connect")))
    assert timers_set(done(s)) == {"connect": pytest.approx(wait)}
    a = s.on_timer("connect")
    assert of(a, Transmit) == []
    assert s.state == SenderState.FAILED
    assert s.failure_reason == "no answer from ZL2BBB"
    assert [controls(t)[0].attempt for t in tx] == [1, 2, 3, 4, 5, 6]
    assert all(t.needs_busy_check for t in tx)
    assert Notify(Failed("no answer from ZL2BBB")) in a
    assert {c.name for c in of(a, CancelTimer)} >= {"transfer"}
    assert s.on_timer("connect") == [] and done(s) == []


def test_connect_timer_only_after_tx_done():
    s = sender()
    s.start()
    assert s.on_timer("connect") == []  # stale or early: nothing happens
    assert s.state == SenderState.CONNECTING


@pytest.mark.parametrize("msg", [
    accept(sid=SID + 1), accept(frm="ZL3CCC"), accept(to="ZL9ZZZ"), accept(pid=6),
    Connect(PEER, ME, SID, 1, 2), Over(PEER, ME, SID, 3), ack(1, 2),
    Disconnect("ZL3CCC", ME, SID, DisconnectReason.DECLINED),
    Disconnect(PEER, ME, SID + 1, DisconnectReason.DECLINED),
    None, "junk", 42,
])
def test_ignored_messages_while_connecting(msg):
    s = sender()
    s.start()
    done(s)
    assert s.on_control(msg, 5.0) == []
    assert s.state == SenderState.CONNECTING


def test_callsigns_normalised():
    img = image()
    s = ArqSender(" zl1aaa ", "zl2bbb", SID, img, header(img))
    s.start()
    done(s)
    assert one_tx(s.on_control(accept(), 9.0))


# ---------------------------------------------------------------- happy path
def test_happy_path_standard():
    s = sender()
    s.start()
    done(s)
    a = s.on_control(accept(pid=1), 10.0)
    assert CancelTimer("connect") in a
    assert s.state == SenderState.SENDING
    tx = one_tx(a)
    assert not tx.needs_busy_check and not tx.cw_id
    pk = packets(tx)
    std = PROFILES["STANDARD"]
    assert all(prof is std for _, prof, _, _ in pk)
    # full header first, in HEADER frames, transfer id = session id
    hdr_pk = [p for _, _, fc, p in pk if p.ptype == PacketType.IMAGE_HEADER]
    assert [p.index for p in hdr_pk] == [0]  # one full-header packet, no thumbnail parts
    n_hdr_frames = 1
    assert [fc for _, fc, _ in tx.frames[:n_hdr_frames]] == [FrameClass.HEADER] * n_hdr_frames
    assert all(p.transfer_id == SID for _, _, _, p in pk)
    # then burst_frames = 8 DATA frames; the last one's second slot is the Over
    body = tx.frames[n_hdr_frames:]
    assert len(body) == 8 and all(fc == FrameClass.DATA for _, fc, _ in body)
    assert data_orders(tx) == list(range(15))
    last = unpack_packet(body[-1][2][1])
    assert last.ptype == PacketType.OVER
    assert from_packet(last) == Over(ME, PEER, SID, frames_in_burst=len(tx.frames))
    assert s.header.transfer_id == SID and s.header.to_call == PEER
    assert s.header.from_call == ME and s.header.profile_id == 1
    assert s.profile is std

    a = done(s)
    assert s.state == SenderState.WAIT_ACK
    assert timers_set(a) == {"ack": pytest.approx(ArqConfig().resolved().ack_wait_s)}

    a = s.on_control(ack(10, 157), 8.0)
    assert CancelTimer("ack") in a
    assert Notify(Progress(10, 157)) in a
    tx2 = one_tx(a)
    # deficit (157 - 10 + 4) / 2 = 76 frames, capped at max_burst_frames = 48
    assert len(tx2.frames) == 48
    assert all(fc == FrameClass.DATA for _, fc, _ in tx2.frames)
    assert data_orders(tx2) == list(range(15, 15 + 95))
    assert controls(tx2) == [Over(ME, PEER, SID, frames_in_burst=48)]
    assert unpack_packet(tx2.frames[-1][2][1]).ptype == PacketType.OVER

    done(s)
    a = s.on_control(ack(157, 157, decoded=True), 8.0)
    tx3 = one_tx(a)
    assert tx3.cw_id
    assert controls(tx3) == [Disconnect(ME, PEER, SID, DisconnectReason.DONE)]
    assert tx3.frames[0][0] is PROFILES["ROBUST"] and tx3.frames[0][1] == FrameClass.CONTROL
    assert s.state == SenderState.DONE and s.failure_reason is None
    assert {c.name for c in of(a, CancelTimer)} >= {"transfer", "ack"}
    assert any(isinstance(n.event, Completed) for n in of(a, Notify))
    assert s.on_control(ack(157, 157, decoded=True), 8.0) == []


def test_small_deficit_burst_size():
    s, _ = connected(pid=1)
    done(s)
    tx = one_tx(s.on_control(ack(150, 157), 8.0))
    assert len(tx.frames) == math.ceil((157 - 150 + 4) / 2)  # 6
    assert len(data_orders(tx)) == 2 * 6 - 1


def test_surplus_ack_still_sends_one_frame():
    s, _ = connected(pid=1)
    done(s)
    tx = one_tx(s.on_control(ack(300, 157), 8.0))
    assert len(tx.frames) == 1
    assert len(data_orders(tx)) == 1 and len(controls(tx)) == 1


def test_robust_over_is_extra_control_frame():
    s, a = connected(pid=0)
    tx = one_tx(a)
    rob = PROFILES["ROBUST"]
    assert all(prof is rob for prof, _, _ in tx.frames)
    data_frames = [f for f in tx.frames if f[1] == FrameClass.DATA]
    assert len(data_frames) == 8 and len(data_orders(tx)) == 8
    assert tx.frames[-1][1] == FrameClass.CONTROL
    assert controls(tx) == [Over(ME, PEER, SID, frames_in_burst=len(tx.frames))]
    done(s)
    tx2 = one_tx(s.on_control(ack(10, 157), 8.0))
    assert len(tx2.frames) == 48 + 1  # 48 data frames (cap) + the Over frame
    assert data_orders(tx2) == list(range(8, 8 + 48))


def test_fast_profile_symbol_size():
    s, a = connected(pid=2)
    tx = one_tx(a)
    fast = PROFILES["FAST"]
    d = [p for _, _, _, p in packets(tx) if p.ptype == PacketType.DATA]
    assert len(d[0].payload) == fast.info_bytes_per_codeword - 6
    assert d[0].payload[:4] != b"" and symbol_size(fast) == 48
    assert s.header.profile_id == 2


def test_duplicate_accept_ignored_after_connect():
    s, _ = connected()
    assert s.on_control(accept(), 9.0) == []
    done(s)
    assert s.on_control(accept(), 9.0) == []
    assert s.state == SenderState.WAIT_ACK


def test_ack_ignored_while_sending():
    s, _ = connected()
    assert s.on_control(ack(10, 157), 8.0) == []
    assert s.state == SenderState.SENDING


def test_header_repeated_when_receiver_has_none():
    s, _ = connected(pid=1)
    done(s)
    tx = one_tx(s.on_control(ack(0, 0), 8.0))
    hdr = [p for _, _, _, p in packets(tx) if p.ptype == PacketType.IMAGE_HEADER]
    assert [p.index for p in hdr] == [0]
    n_hdr_frames = 1
    assert [fc for _, fc, _ in tx.frames[:n_hdr_frames]] == [FrameClass.HEADER] * n_hdr_frames
    assert len(tx.frames) == n_hdr_frames + 8
    assert data_orders(tx) == list(range(15, 30))
    # a normal ACK after that carries no header frames
    done(s)
    tx2 = one_tx(s.on_control(ack(20, 157), 8.0))
    assert all(p.ptype != PacketType.IMAGE_HEADER for _, _, _, p in packets(tx2))
    assert all(p.ptype != PacketType.COMPACT_HEADER for _, _, _, p in packets(tx2))


# ---------------------------------------------------------------- missed ACKs
def test_two_polls_then_lost_contact():
    s, _ = connected(pid=1)
    wait = ArqConfig().resolved().ack_wait_s
    done(s)
    polls = []
    for i in range(2):
        a = s.on_timer("ack")
        tx = one_tx(a)
        polls.append(tx)
        assert len(tx.frames) == 2 and not tx.cw_id
        assert len(data_orders(tx)) == 3
        assert controls(tx) == [Over(ME, PEER, SID, frames_in_burst=2)]
        assert s.missed_acks == i + 1
        assert timers_set(done(s)) == {"ack": pytest.approx(wait)}
    a = s.on_timer("ack")
    tx = one_tx(a)
    assert tx.cw_id
    assert controls(tx) == [Disconnect(ME, PEER, SID, DisconnectReason.TIMEOUT)]
    assert s.state == SenderState.FAILED
    assert s.failure_reason == "lost contact with ZL2BBB"
    assert Notify(Failed("lost contact with ZL2BBB")) in a
    assert data_orders(polls[0]) == [15, 16, 17] and data_orders(polls[1]) == [18, 19, 20]


def test_robust_poll_is_two_data_frames_plus_over():
    s, _ = connected(pid=0)
    done(s)
    tx = one_tx(s.on_timer("ack"))
    assert [fc for _, fc, _ in tx.frames] == [FrameClass.DATA, FrameClass.DATA, FrameClass.CONTROL]


def test_any_ack_resets_missed_count():
    s, _ = connected(pid=1)
    done(s)
    s.on_timer("ack")
    done(s)
    s.on_timer("ack")
    done(s)
    assert s.missed_acks == 2
    s.on_control(ack(30, 157), 8.0)
    assert s.missed_acks == 0
    done(s)
    for _ in range(2):
        assert controls(one_tx(s.on_timer("ack")))[-1].__class__ is Over
        done(s)
    s.on_timer("ack")
    assert s.state == SenderState.FAILED


def test_ack_timer_ignored_outside_wait_ack():
    s, _ = connected()
    assert s.on_timer("ack") == []  # still SENDING
    assert s.state == SenderState.SENDING


# ---------------------------------------------------------------- other endings
def test_transfer_timeout_after_connect():
    s, _ = connected()
    done(s)
    a = s.on_timer("transfer")
    tx = one_tx(a)
    assert tx.cw_id
    assert controls(tx) == [Disconnect(ME, PEER, SID, DisconnectReason.TIMEOUT)]
    assert s.state == SenderState.FAILED and s.failure_reason == "transfer timed out"


def test_transfer_timeout_while_connecting_is_silent():
    s = sender()
    s.start()
    a = s.on_timer("transfer")
    assert of(a, Transmit) == []
    assert s.state == SenderState.FAILED and s.failure_reason == "transfer timed out"


def test_transfer_timeout_while_sending():
    s, _ = connected()
    a = s.on_timer("transfer")
    assert one_tx(a).cw_id
    assert s.state == SenderState.FAILED


@pytest.mark.parametrize("reason, text", [
    (DisconnectReason.DECLINED, "declined by ZL2BBB"),
    (DisconnectReason.BLOCKED, "ZL2BBB could not transmit"),
    (DisconnectReason.ABORT, "aborted by ZL2BBB"),
    (DisconnectReason.TIMEOUT, "ZL2BBB timed out"),
])
def test_peer_disconnect_while_connecting(reason, text):
    s = sender()
    s.start()
    done(s)
    a = s.on_control(Disconnect(PEER, ME, SID, reason), 5.0)
    assert of(a, Transmit) == []
    assert s.state == SenderState.FAILED and s.failure_reason == text
    assert "connect" in {c.name for c in of(a, CancelTimer)}


def test_peer_abort_mid_transfer():
    s, _ = connected()
    done(s)
    a = s.on_control(Disconnect(PEER, ME, SID, DisconnectReason.ABORT), 5.0)
    assert of(a, Transmit) == []
    assert s.state == SenderState.FAILED and "aborted" in s.failure_reason


def test_abort_before_accept_sends_nothing():
    s = sender()
    s.start()
    a = s.abort()
    assert of(a, Transmit) == []
    assert s.state == SenderState.FAILED and s.failure_reason == "aborted"
    assert s.abort() == []


def test_abort_before_start():
    s = sender()
    assert of(s.abort(), Transmit) == []
    assert s.state == SenderState.FAILED
    assert s.start() == []


def test_abort_after_accept_sends_disconnect():
    s, _ = connected()
    done(s)
    a = s.abort()
    tx = one_tx(a)
    assert tx.cw_id
    assert controls(tx) == [Disconnect(ME, PEER, SID, DisconnectReason.ABORT)]
    assert s.state == SenderState.FAILED
    assert s.on_control(ack(1, 2), 1.0) == [] and s.on_timer("ack") == []


# ---------------------------------------------------------------- packets
def test_packet_indices_strictly_increasing_across_bursts():
    s, a = connected(pid=1)
    orders = data_orders(one_tx(a))
    done(s)
    orders += data_orders(one_tx(s.on_timer("ack")))  # poll
    done(s)
    orders += data_orders(one_tx(s.on_control(ack(0, 0), 8.0)))  # header repeat
    done(s)
    orders += data_orders(one_tx(s.on_control(ack(40, 157), 8.0)))
    done(s)
    orders += data_orders(one_tx(s.on_control(ack(140, 157), 8.0)))
    assert len(orders) > 50
    assert all(b > a for a, b in zip(orders, orders[1:]))
    assert orders[0] == 0 and orders == list(range(len(orders)))


def test_pool_exhausted_fails_cleanly():
    # 100 B at STANDARD: k = 4, pool = max(16, 68) = 68 packets
    s, a = connected(pid=1, n=100)
    orders = data_orders(one_tx(a))
    for _ in range(40):
        done(s)
        a = s.on_control(ack(0, 4), 8.0)
        if s.state == SenderState.FAILED:
            break
        orders += data_orders(one_tx(a))
    assert s.state == SenderState.FAILED
    assert s.failure_reason == "ran out of fresh packets"
    tx = one_tx(a)
    assert tx.cw_id
    assert controls(tx) == [Disconnect(ME, PEER, SID, DisconnectReason.TIMEOUT)]
    assert orders == list(range(68))  # every fresh packet used once, none past the pool


def test_pool_exhausted_by_poll():
    s, a = connected(pid=1, n=100)
    sent = len(data_orders(one_tx(a)))
    done(s)
    while sent < 68:
        tx = one_tx(s.on_control(ack(0, 4), 8.0))
        sent += len(data_orders(tx))
        done(s)
    a = s.on_timer("ack")
    assert s.state == SenderState.FAILED and s.failure_reason == "ran out of fresh packets"
    assert controls(one_tx(a)) == [Disconnect(ME, PEER, SID, DisconnectReason.TIMEOUT)]


def test_input_never_raises(caplog):
    s, _ = connected()
    done(s)
    with caplog.at_level(logging.DEBUG, logger="hf_dsstv.session.arq_sender"):
        for junk in (object(), b"\x00", None, Ack(PEER, ME, SID, -5, 10**9, False, 0)):
            assert isinstance(s.on_control(junk, float("nan")), list)
    # handled by the normal paths, not swallowed by the catch-all
    assert not [r for r in caplog.records if "could not handle" in r.getMessage()]
    assert s.on_timer("nonsense") == []
    assert s.on_tx_done(None) == [] and s.on_tx_done("x") == []
    assert s.state in (SenderState.WAIT_ACK, SenderState.SENDING)


# ---------------------------------------------------------------- attributable tx completion
def tx_ids(actions):
    return [t.tx_id for t in of(actions, Transmit)]


def test_accept_while_connect_pending_is_held_until_that_connect_finishes():
    s = sender()
    id1 = one_tx(s.start()).tx_id
    done(s)
    id2 = one_tx(s.on_timer("connect")).tx_id  # CONNECT #2 held by busy check or playing
    assert id2 > id1 and s.pending_tx_id == id2
    a = s.on_control(accept(pid=1), 9.0)  # Accept to CONNECT #1 decoded now
    assert of(a, Transmit) == []  # nothing supersedes the CONNECT
    assert CancelTimer("connect") in a
    assert s.state == SenderState.CONNECTING and s.profile is PROFILES["STANDARD"]
    assert s.on_control(accept(pid=1), 9.0) == []  # duplicate while held
    assert s.on_tx_done(id1) == []  # stale id: ignored
    a = s.on_tx_done(id2)  # CONNECT #2 finished -> first burst now
    assert "ack" not in timers_set(a) and "connect" not in timers_set(a)
    tx = one_tx(a)
    assert tx.tx_id > id2 and s.state == SenderState.SENDING
    assert data_orders(tx) == list(range(15))
    assert s.on_timer("connect") == []
    a = s.on_tx_done(tx.tx_id)
    assert s.state == SenderState.WAIT_ACK and "ack" in timers_set(a)


def test_accept_during_first_connect_is_held():
    s = sender()
    id1 = one_tx(s.start()).tx_id
    a = s.on_control(accept(pid=0), 9.0)
    assert of(a, Transmit) == []
    tx = one_tx(s.on_tx_done(id1))
    assert tx.frames[0][0] is PROFILES["ROBUST"] and tx.frames[0][1] == FrameClass.HEADER


def test_held_accept_then_abort_or_timeout_tells_the_peer():
    for trigger, reason in ((lambda s: s.abort(), DisconnectReason.ABORT),
                            (lambda s: s.on_timer("transfer"), DisconnectReason.TIMEOUT)):
        s = sender()
        s.start()
        s.on_control(accept(), 9.0)
        a = trigger(s)
        tx = one_tx(a)
        assert tx.cw_id and controls(tx) == [Disconnect(ME, PEER, SID, reason)]
        assert s.state == SenderState.FAILED


def test_stale_tx_done_for_superseded_transmit_is_ignored():
    s, a = connected()
    burst = one_tx(a).tx_id
    assert s.on_tx_done(burst + 100) == [] and s.on_tx_done(burst - 1) == []
    assert s.state == SenderState.SENDING  # wrong ids change nothing
    a = s.on_timer("transfer")  # Disconnect supersedes the playing burst
    disc = one_tx(a).tx_id
    assert disc > burst
    assert s.on_tx_done(burst) == [] and s.on_tx_done(disc) == []
    assert s.state == SenderState.FAILED


def test_tx_ids_strictly_increasing_and_tx_done_once():
    s = sender()
    ids = tx_ids(s.start())
    done(s)
    ids += tx_ids(s.on_control(accept(), 9.0))
    first = ids[-1]
    assert timers_set(done(s)) == {"ack": pytest.approx(ArqConfig().resolved().ack_wait_s)}
    assert s.on_tx_done(first) == []  # a second report of the same over is ignored
    ids += tx_ids(s.on_timer("ack"))
    done(s)
    ids += tx_ids(s.on_control(ack(1, 157, decoded=True), 9.0))
    assert len(ids) == 4 and all(b > a for a, b in zip(ids, ids[1:])) and ids[0] >= 1


# ---------------------------------------------------------------- end to end with TransferReceiver
@pytest.mark.parametrize("pid", [0, 1, 2])
def test_bursts_decode_in_transfer_receiver(pid):
    s, a = connected(pid=pid, n=3000)
    rx = TransferReceiver()
    rng = random.Random(pid)
    complete = None
    tx = one_tx(a)
    for _ in range(30):
        for prof, fc, pkts in tx.frames:
            if rng.random() < 0.3:
                continue  # lost frame
            for ev in rx.add_frame(DecodedFrame(prof, fc, list(pkts), 10.0, 0.0, 0)):
                if isinstance(ev, ImageComplete):
                    complete = ev
        done(s)
        t = rx._active(SID)
        if complete is not None:
            a = s.on_control(ack(t.k if t else 0, t.k if t else 0, decoded=True), 9.0)
            break
        if t is None:
            a = s.on_control(ack(0, 0), 9.0)
        else:
            a = s.on_control(ack(t.decoder.received, t.k), 9.0)
        tx = one_tx(a)
    assert complete is not None
    assert complete.webp == image(3000)
    assert complete.header.to_call == PEER and complete.header.transfer_id == SID
    assert s.state == SenderState.DONE

# ---------------------------------------------------------------- dynamic rate (HYPER plan, Task 5)
def test_dynamic_rate_follows_changing_snr_inside_fast_family():
    s, _ = connected(pid=2, n=60000)  # accepted at FAST: symbol family {FAST, HYPER}
    profs = []
    for snr in [25, 25, 25, 5, 5, 5, 25, 25]:
        done(s)  # finish the burst in flight, now waiting for the ACK
        s.on_control(Ack(PEER, ME, SID, received=10, needed=200, decoded=False, snr_db=snr), 0.0)
        profs.append(s.profile.name)
    assert set(profs) <= {"FAST", "HYPER"}  # never leaves the family mid-picture
    assert profs[:3] == ["FAST", "HYPER", "HYPER"]  # climbs after two confirmations
    assert profs[3] == "FAST"  # drops one rung when the SNR falls
    assert profs[-1] == "HYPER"


def test_dynamic_rate_never_leaves_robust_family_either():
    s, _ = connected(pid=0, n=60000)  # ROBUST: family A {ROBUST, STANDARD, PSK8}
    profs = []
    for snr in [20, 20, 20, 20, -20, -20]:
        done(s)
        s.on_control(Ack(PEER, ME, SID, received=10, needed=200, decoded=False, snr_db=snr), 0.0)
        profs.append(s.profile.name)
    assert set(profs) <= {"ROBUST", "STANDARD", "PSK8"}
    assert "STANDARD" in profs
