"""Tests for the sans-IO ARQ receiver (callee side), including an in-process
sender <-> receiver interop harness with chosen message drops."""
import dataclasses
import heapq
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
from hf_dsstv.picture.transfer import ImageHeader, plan_broadcast
from hf_dsstv.session import (
    ArqConfig, ArqReceiver, ArqSender, CancelTimer, Completed, Failed, Notify, Progress,
    ReceiverState, SenderState, SetTimer, StateChanged, Transmit, choose_profile,
)

ME, PEER, SID = "ZL2BBB", "ZL1AAA", 42  # ME = callee (receiver), PEER = caller
F = frame_seconds(PROFILES["ROBUST"])
T = ArqConfig().resolved()


# ---------------------------------------------------------------- helpers
def image(n=1500, seed=1):
    return random.Random(seed).randbytes(n)


def header(img):
    return ImageHeader("NOCALL", "CQ", 0, 0, 320, 240, len(img))


def connect(attempt=1, sid=SID, frm=PEER, to=ME, maxp=2):
    return Connect(frm, to, sid, attempt=attempt, max_profile_id=maxp)


def receiver(auto=True, snr=5.0, maxp=2, cfg=None, start=True):
    r = ArqReceiver(ME, connect(maxp=maxp), snr, auto_accept=auto, cfg=cfg or ArqConfig())
    acts = r.start() if start else []
    return r, acts


def of(actions, kind):
    return [a for a in actions if isinstance(a, kind)]


def events(actions, kind):
    return [a.event for a in of(actions, Notify) if isinstance(a.event, kind)]


def one_tx(actions) -> Transmit:
    tx = of(actions, Transmit)
    assert len(tx) == 1, actions
    return tx[0]


def timers_set(actions):
    return {a.name: a.delay_s for a in of(actions, SetTimer)}


def frame_msgs(spec):
    out = []
    for raw in spec[2]:
        pkt = unpack_packet(bytes(raw))
        if pkt is None or pkt.ptype in (PacketType.DATA, PacketType.IMAGE_HEADER,
                                        PacketType.COMPACT_HEADER):
            continue
        m = from_packet(pkt)
        if m is not None:
            out.append(m)
    return out


def msgs(tx: Transmit):
    return [m for spec in tx.frames for m in frame_msgs(spec)]


def the_msg(actions):
    tx = one_tx(actions)
    assert len(tx.frames) == 1
    prof, fc, pkts = tx.frames[0]
    assert prof.name == "ROBUST" and fc == FrameClass.CONTROL
    (m,) = msgs(tx)
    return m


def decoded(spec, snr=9.0):
    prof, fc, pkts = spec
    return DecodedFrame(prof, fc, list(pkts), snr, 0.0, 0)


def feed(r, spec, snr=9.0):
    """As the engine does (Ruling R18): on_data_frame first, then each control packet."""
    acts = list(r.on_data_frame(decoded(spec, snr)))
    for m in frame_msgs(spec):
        acts += r.on_control(m, snr)
    return acts


def feed_tx(r, tx, skip=(), snr=9.0):
    acts = []
    for i, spec in enumerate(tx.frames):
        if i not in skip:
            acts += feed(r, spec, snr)
    return acts


def done(obj):
    return obj.on_tx_done(obj.pending_tx_id)


def caller(img=None, cfg=None):
    img = img if img is not None else image()
    s = ArqSender(PEER, ME, SID, img, header(img), cfg or ArqConfig())
    s.start()
    done(s)
    return s, img


def connected(pid_snr=5.0, img=None, cfg=None):
    """Receiver auto-accepts; the sender gets the Accept; returns (r, s, img, first burst)."""
    r, acts = receiver(snr=pid_snr, cfg=cfg)
    acc = the_msg(acts)
    done(r)
    s, img = caller(img, cfg)
    burst = one_tx(s.on_control(acc, 10.0))
    done(s)  # the burst has played: the sender now waits for our Ack
    return r, s, img, burst


# ---------------------------------------------------------------- construction
def test_construction_validates():
    with pytest.raises(ValueError):
        ArqReceiver(ME, connect(to="ZL9ZZZ"), 10.0, auto_accept=True)
    with pytest.raises(ValueError):
        ArqReceiver("not a call!", connect(), 10.0, auto_accept=True)
    r = ArqReceiver("zl2bbb", connect(), 10.0, auto_accept=True)
    assert r.my_call == ME and r.peer == PEER and r.session_id == SID
    assert r.image is None and r.header is None
    # auto-accept is the default (spec section 9, operator's decision)
    r2 = ArqReceiver(ME, connect(), 10.0)
    assert r2.auto_accept is True


def test_inputs_before_start_do_nothing():
    r, _ = receiver(start=False)
    assert r.on_control(connect(attempt=2), 9.0) == []
    assert r.on_timer("idle") == []
    assert r.accept() == [] and r.decline() == []


# ---------------------------------------------------------------- start / auto-accept
@pytest.mark.parametrize("snr,maxp,pid", [(5.0, 2, 1), (12.0, 2, 2), (20.0, 1, 1), (20.0, 5, 3), (-3.0, 2, 0),
                                          (float("nan"), 2, 0)])
def test_auto_accept_sends_accept_with_profile_from_snr(snr, maxp, pid):
    r, acts = receiver(snr=snr, maxp=maxp)
    assert pid == choose_profile(snr, max_profile_id=maxp).id
    m = the_msg(acts)
    exp_snr = 0 if math.isnan(snr) else round(snr)
    assert m == Accept(ME, PEER, SID, profile_id=pid, snr_db=exp_snr)
    tx = one_tx(acts)
    assert tx.tx_id >= 1 and not tx.cw_id and not tx.needs_busy_check
    assert r.state == ReceiverState.ACCEPTING
    assert r.profile.id == pid
    assert timers_set(acts)["idle"] == pytest.approx(T.idle_s)
    assert T.idle_s == pytest.approx(88.70, abs=0.01)  # 3.613 s frame, 3.5 s rx latency
    assert timers_set(acts)["transfer"] == pytest.approx(600.0 + T.linger_s)
    assert timers_set(acts)["transfer"] == pytest.approx(649.90, abs=0.01)
    assert r.start() == []  # only once


# ---------------------------------------------------------------- ask mode
def test_ask_mode_pending_then_accept():
    r, acts = receiver(auto=False)
    assert r.state == ReceiverState.PENDING_USER
    assert of(acts, Transmit) == []
    assert StateChanged("PENDING_USER", f"{PEER} wants to send you a picture") in events(acts, StateChanged)
    assert timers_set(acts)["pending"] == 50.0
    acts = r.accept()
    assert the_msg(acts) == Accept(ME, PEER, SID, profile_id=1, snr_db=5)
    assert CancelTimer("pending") in acts
    assert timers_set(acts)["idle"] == pytest.approx(T.idle_s)
    assert r.state == ReceiverState.ACCEPTING
    assert r.accept() == [] and r.decline() == []


def test_ask_mode_decline_sends_declined_with_cw_id():
    r, _ = receiver(auto=False)
    acts = r.decline()
    tx = one_tx(acts)
    assert tx.cw_id is True
    assert msgs(tx) == [Disconnect(ME, PEER, SID, DisconnectReason.DECLINED)]
    assert r.state == ReceiverState.FAILED
    assert events(acts, Failed)
    assert r.accept() == []


def test_ask_mode_pending_expires_silently():
    r, _ = receiver(auto=False)
    acts = r.on_timer("pending")
    assert of(acts, Transmit) == []
    assert r.state == ReceiverState.FAILED
    assert events(acts, Failed)
    assert r.accept() == [] and r.on_timer("pending") == []


def test_ask_mode_ignores_duplicate_connect_and_data():
    r, _ = receiver(auto=False)
    assert r.on_control(connect(attempt=2), 9.0) == []
    s, _ = caller()
    # a stray Over / data while waiting for the operator is ignored
    assert r.on_control(Over(PEER, ME, SID, 3), 9.0) == []
    assert r.state == ReceiverState.PENDING_USER


def test_ask_mode_peer_disconnect_clears_pending():
    r, _ = receiver(auto=False)
    acts = r.on_control(Disconnect(PEER, ME, SID, DisconnectReason.ABORT), 9.0)
    assert of(acts, Transmit) == []
    assert r.state == ReceiverState.FAILED
    assert "aborted by" in r.failure_reason


# ---------------------------------------------------------------- duplicate CONNECT
def test_duplicate_connect_resends_identical_accept():
    r, acts = receiver()
    first = one_tx(acts)
    done(r)
    acts2 = r.on_control(connect(attempt=2), 7.0)
    again = one_tx(acts2)
    assert again.frames == first.frames  # identical Accept (same profile and snr)
    assert again.tx_id > first.tx_id
    assert timers_set(acts2)["idle"] == pytest.approx(T.idle_s)  # restarted (R5)
    assert r.state == ReceiverState.ACCEPTING


def test_duplicate_connect_while_accept_still_on_air_is_not_resent():
    r, _ = receiver()
    acts = r.on_control(connect(attempt=2), 7.0)
    assert of(acts, Transmit) == []  # our Accept is still queued/playing
    assert "idle" in timers_set(acts)


def test_connect_from_other_caller_or_session_is_ignored():
    r, _ = receiver()
    done(r)
    assert r.on_control(connect(frm="ZL3CCC"), 9.0) == []
    assert r.on_control(connect(sid=SID + 1), 9.0) == []
    assert r.on_control(connect(to="ZL9ZZZ"), 9.0) == []
    assert r.state == ReceiverState.ACCEPTING and r.peer == PEER


def test_duplicate_connect_while_receiving_resends_accept():
    r, s, img, burst = connected()
    feed(r, burst.frames[0])
    assert r.state == ReceiverState.RECEIVING
    acts = r.on_control(connect(attempt=3), 9.0)
    assert msgs(one_tx(acts)) == [Accept(ME, PEER, SID, profile_id=1, snr_db=5)]


# ---------------------------------------------------------------- receiving / acks
def test_ack_on_over_reports_received_needed_and_mean_snr():
    r, s, img, burst = connected()
    acts = []
    snrs = [4.0, 8.0] * len(burst.frames)
    for spec, snr in zip(burst.frames, snrs):
        acts += feed(r, spec, snr)
    assert r.state == ReceiverState.RECEIVING
    k = math.ceil(len(img) / symbol_size(PROFILES["STANDARD"]))
    assert r.header is not None and r.header.from_call == PEER and r.header.to_call == ME
    prog = events(acts, Progress)
    assert prog and prog[-1].needed == k
    acks = [m for t in of(acts, Transmit) for m in msgs(t)]
    assert len(acks) == 1
    a = acks[0]
    assert isinstance(a, Ack) and not a.decoded
    assert (a.received, a.needed) == (prog[-1].received, k)
    assert a.received == 15  # 8 frames x 2 slots - 1 (Over)
    used = snrs[:len(burst.frames)]
    assert a.snr_db == round(sum(used) / len(used))
    assert CancelTimer("silence") in acts


def test_silence_timer_triggers_ack():
    r, s, img, burst = connected()
    acts = feed_tx(r, burst, skip={len(burst.frames) - 1})  # the frame with the Over is lost
    assert timers_set(acts)["silence"] == pytest.approx(T.silence_s)
    assert T.silence_s == pytest.approx(13.34, abs=0.01)  # 3F + 2.5, F = 3.613 s
    assert of(acts, Transmit) == []
    acts = r.on_timer("silence")
    (a,) = msgs(one_tx(acts))
    assert isinstance(a, Ack) and a.received == 14 and not a.decoded
    assert r.on_timer("silence") == []  # one-shot; stale expiry ignored


def test_no_header_yet_acks_zero_zero():
    r, s, img, burst = connected()
    data_only = {i for i, (_, fc, _) in enumerate(burst.frames) if fc == FrameClass.HEADER}
    acts = feed_tx(r, burst, skip=data_only)
    (a,) = msgs(one_tx(acts))
    assert (a.received, a.needed, a.decoded) == (0, 0, False)
    assert r.header is None


def test_over_while_accepting_acks_zero_zero():
    r, _ = receiver()
    done(r)
    acts = r.on_control(Over(PEER, ME, SID, 9), 6.0)
    (a,) = msgs(one_tx(acts))
    assert a == Ack(ME, PEER, SID, 0, 0, False, 6)
    assert r.state == ReceiverState.RECEIVING


def test_one_ack_per_over_while_ack_on_air():
    r, s, img, burst = connected()
    acts = feed_tx(r, burst)
    assert len(of(acts, Transmit)) == 1
    # a second Over (stale decode) while our Ack is still on air: no second Ack
    assert of(r.on_control(Over(PEER, ME, SID, 9), 9.0), Transmit) == []
    # frames decoded while our Ack is on air do not arm the silence timer
    assert "silence" not in timers_set(feed(r, burst.frames[2]))


def test_stale_over_during_our_ack_is_not_answered_after_tx_done():
    r, s, img, burst = connected()
    one_tx(feed_tx(r, burst))
    assert of(r.on_control(Over(PEER, ME, SID, 9), 9.0), Transmit) == []
    acts = done(r)
    assert of(acts, Transmit) == [] and "silence" not in timers_set(acts)


def test_over_while_resent_accept_on_air_is_acked_when_accept_ends():
    r, _ = receiver()
    done(r)
    first = one_tx(r.on_control(connect(attempt=2), 7.0))  # re-sent Accept, now on air
    assert of(r.on_control(Over(PEER, ME, SID, 9), 6.0), Transmit) == []
    acts = r.on_tx_done(first.tx_id)
    (a,) = msgs(one_tx(acts))
    assert a == Ack(ME, PEER, SID, 0, 0, False, 6)
    assert r.state == ReceiverState.RECEIVING


def test_data_while_resent_accept_on_air_arms_silence_when_accept_ends():
    r, s, img, burst = connected()
    resent = one_tx(r.on_control(connect(attempt=2), 7.0))
    acts = feed(r, burst.frames[0])
    assert "silence" not in timers_set(acts)
    acts = r.on_tx_done(resent.tx_id)
    assert of(acts, Transmit) == []
    assert timers_set(acts)["silence"] == pytest.approx(T.silence_s)
    (a,) = msgs(one_tx(r.on_timer("silence")))
    assert isinstance(a, Ack) and a.needed > 0


def test_full_transfer_with_real_sender_frames():
    r, s, img, burst = connected()
    rounds = 0
    while r.state != ReceiverState.COMPLETE:
        acts = feed_tx(r, burst)
        tx = one_tx(acts)
        done(r)
        (a,) = msgs(tx)
        assert isinstance(a, Ack)
        s_acts = s.on_control(a, 9.0)
        if a.decoded:
            break
        done(s)
        burst = one_tx(s_acts)
        rounds += 1
        assert rounds < 10
    assert r.state == ReceiverState.COMPLETE
    assert r.image == img
    assert a.decoded and a.needed == math.ceil(len(img) / 32)
    # the sender answers with Disconnect(DONE); a stray poll first re-acks once per over
    poll_s, _ = caller(img)
    stray = feed(r, burst.frames[0])
    assert of(stray, Transmit) == []  # no Over yet: re-ack waits for the end of the over
    assert timers_set(stray)["linger"] == pytest.approx(T.linger_s)
    assert T.linger_s == pytest.approx(49.90, abs=0.01)  # 2 ack_wait + 2F (dense frame)
    re = r.on_control(Over(PEER, ME, SID, 2), 9.0)
    (ra,) = msgs(one_tx(re))
    assert isinstance(ra, Ack) and ra.decoded
    assert of(r.on_control(Over(PEER, ME, SID, 2), 9.0), Transmit) == []  # rate limited
    done(r)
    dis = [a for a in s_acts if isinstance(a, Transmit)]
    (d,) = msgs(dis[0])
    assert d == Disconnect(PEER, ME, SID, DisconnectReason.DONE)
    acts = r.on_control(d, 9.0)
    tx = one_tx(acts)
    assert tx.frames == [] and tx.cw_id is True  # CW-only final over (R14)
    assert r.state == ReceiverState.DONE
    (c,) = events(acts, Completed)
    assert c.header.from_call == PEER
    assert r.image == img
    assert r.on_control(d, 9.0) == []


def test_completion_mid_burst_waits_for_end_of_over():
    r, s, img, burst = connected()
    acts = feed_tx(r, burst)
    a = msgs(one_tx(acts))[0]
    done(r)
    burst = one_tx(s.on_control(a, 9.0))
    done(s)
    out = []
    completed_at = None
    for i, spec in enumerate(burst.frames):
        step = feed(r, spec)
        if completed_at is None and r.state == ReceiverState.COMPLETE:
            completed_at = i
            if i < len(burst.frames) - 1:
                assert of(step, Transmit) == []  # don't key over the sender's burst
        out += step
    assert completed_at is not None
    acks = [m for t in of(out, Transmit) for m in msgs(t)]
    assert len(acks) == 1 and acks[0].decoded


def test_completion_while_plain_ack_on_air_supersedes_it():
    r, s, img, burst = connected()
    acts = feed_tx(r, burst)
    first = one_tx(acts)
    a = msgs(first)[0]
    burst2 = one_tx(s.on_control(a, 9.0))
    # frames of the next burst decoded before our Ack's tx_done (a late report): complete
    out = feed_tx(r, burst2)
    assert r.state == ReceiverState.COMPLETE
    txs = of(out, Transmit)
    assert len(txs) == 1 and msgs(txs[0])[0].decoded
    assert txs[0].tx_id > first.tx_id
    assert r.on_tx_done(first.tx_id) == []  # the superseded one is stale


def test_plan_broadcast_style_frames_complete():
    img = image(900, seed=3)
    h = ImageHeader(PEER, ME, SID, 1, 320, 240, len(img))
    plan = plan_broadcast(img, h, redundancy=0.3)
    r, _ = receiver()
    done(r)
    prof = PROFILES["STANDARD"]
    for fc, pkts in plan:
        feed(r, (prof, fc, pkts))
    assert r.state == ReceiverState.COMPLETE and r.image == img
    acts = r.on_control(Over(PEER, ME, SID, len(plan)), 9.0)
    assert msgs(one_tx(acts))[0].decoded


def test_header_for_someone_else_with_same_id_is_ignored():
    img = image(900, seed=3)
    other = ImageHeader("ZL3CCC", "CQ", SID, 1, 100, 100, 500)
    plan = plan_broadcast(image(500, seed=9), other, redundancy=0.0)
    r, _ = receiver()
    done(r)
    prof = PROFILES["STANDARD"]
    feed(r, (prof, plan[0][0], plan[0][1]))
    assert r.header is None
    acts = r.on_control(Over(PEER, ME, SID, 1), 9.0)
    assert msgs(one_tx(acts))[0].needed == 0


def test_frames_of_other_sessions_do_nothing():
    r, s, img, burst = connected()
    other = ArqSender(PEER, ME, SID + 1, img, header(img))
    other.start()
    done(other)
    ob = one_tx(other.on_control(Accept(ME, PEER, SID + 1, 1, 9), 9.0))
    for spec in ob.frames:
        assert of(r.on_data_frame(decoded(spec)), Transmit) == []
    assert r.state == ReceiverState.ACCEPTING and r.header is None


# ---------------------------------------------------------------- timers / endings
def test_idle_restarted_by_peer_activity_and_fails_silently():
    r, s, img, burst = connected()
    acts = feed(r, burst.frames[0])
    assert timers_set(acts)["idle"] == pytest.approx(T.idle_s)
    acts = r.on_timer("idle")
    assert of(acts, Transmit) == []
    assert r.state == ReceiverState.FAILED
    assert r.failure_reason == f"lost contact with {PEER}"
    assert events(acts, Failed) == [Failed(f"lost contact with {PEER}")]


def test_idle_in_accepting_fails_silently():
    r, _ = receiver()
    done(r)
    acts = r.on_timer("idle")
    assert of(acts, Transmit) == [] and r.state == ReceiverState.FAILED


def test_linger_after_complete_ends_done():
    r, s, img, burst = connected()
    a = None
    while r.state != ReceiverState.COMPLETE:
        acts = feed_tx(r, burst)
        a = msgs(one_tx(acts))[0]
        done(r)
        burst = one_tx(s.on_control(a, 9.0))
        done(s)
    acts = r.on_timer("linger")
    assert of(acts, Transmit) == []
    assert r.state == ReceiverState.DONE and r.image == img
    assert events(acts, Completed)


def test_idle_timer_cancelled_on_complete():
    r, s, img, burst = connected(img=image(200))
    acts = feed_tx(r, burst)
    assert r.state == ReceiverState.COMPLETE
    assert CancelTimer("idle") in acts
    assert timers_set(acts)["linger"] == pytest.approx(T.linger_s)
    assert r.on_timer("idle") == []


def test_transfer_bound():
    r, _ = receiver()
    acts = r.on_timer("transfer")
    assert of(acts, Transmit) == [] and r.state == ReceiverState.FAILED


@pytest.mark.parametrize("reason,text", [
    (DisconnectReason.ABORT, "aborted by"), (DisconnectReason.TIMEOUT, "timed out"),
    (DisconnectReason.DONE, "ended the session"),
])
def test_peer_disconnect_while_receiving_fails_silently(reason, text):
    r, s, img, burst = connected()
    feed(r, burst.frames[0])
    acts = r.on_control(Disconnect(PEER, ME, SID, reason), 9.0)
    assert of(acts, Transmit) == []
    assert r.state == ReceiverState.FAILED and text in r.failure_reason
    assert all(isinstance(a, CancelTimer) for a in acts if not isinstance(a, Notify))


def test_abort_sends_disconnect_abort_with_cw_id():
    r, s, img, burst = connected()
    feed(r, burst.frames[0])
    acts = r.abort()
    tx = one_tx(acts)
    assert tx.cw_id and msgs(tx) == [Disconnect(ME, PEER, SID, DisconnectReason.ABORT)]
    assert r.state == ReceiverState.FAILED and r.failure_reason == "aborted"
    assert r.abort() == []


def test_abort_when_complete_keeps_picture():
    r, s, img, burst = connected(img=image(200))
    feed_tx(r, burst)
    assert r.state == ReceiverState.COMPLETE
    acts = r.abort()
    assert msgs(one_tx(acts)) == [Disconnect(ME, PEER, SID, DisconnectReason.ABORT)]
    assert r.state == ReceiverState.DONE and r.image == img


def test_stale_tx_done_ids_ignored():
    r, acts = receiver()
    tx = one_tx(acts)
    for bad in (tx.tx_id + 1, 0, None, "x", True):
        assert r.on_tx_done(bad) == []
    assert r.pending_tx_id == tx.tx_id
    assert timers_set(r.on_tx_done(tx.tx_id))["idle"] == pytest.approx(T.idle_s)
    assert r.on_tx_done(tx.tx_id) == []
    assert r.pending_tx_id is None


def test_tx_ids_strictly_increase():
    r, acts = receiver()
    ids = [one_tx(acts).tx_id]
    done(r)
    for _ in range(3):
        acts = r.on_control(Over(PEER, ME, SID, 1), 9.0)
        ids.append(one_tx(acts).tx_id)
        done(r)
    assert ids == sorted(set(ids)) and ids[0] >= 1


def test_input_never_raises(caplog):
    caplog.set_level(logging.ERROR)
    rng = random.Random(5)
    r, s, img, burst = connected()
    prof = PROFILES["STANDARD"]
    junk_frames = [
        DecodedFrame(prof, FrameClass.DATA, [None, None], 5.0, 0.0, 0),
        DecodedFrame(prof, FrameClass.DATA, [b"", b"\x00" * 3], float("nan"), 0.0, 0),
        DecodedFrame(prof, FrameClass.DATA, [rng.randbytes(42), rng.randbytes(42)], 5.0, 0.0, 0),
        DecodedFrame(prof, FrameClass.HEADER, [bytes(42), bytes(42)], float("inf"), 0.0, 0),
    ]
    for f in junk_frames:
        r.on_data_frame(f)
    for m in [None, "x", 3, Accept(PEER, ME, SID, 1, 3), Ack(PEER, ME, SID, 1, 2, False, 0),
              Over(PEER, ME, SID, 0), Connect(PEER, ME, SID, 0, 99),
              Disconnect("ZL3CCC", ME, SID, DisconnectReason.DONE)]:
        r.on_control(m, float("nan"))
    for name in ("nope", None, "silence", "linger", "pending"):
        r.on_timer(name)
    for spec in burst.frames:
        for _ in range(3):
            pk = [bytes(b ^ (rng.random() < 0.05) * rng.randrange(256) for b in raw)
                  for raw in spec[2]]
            feed(r, (spec[0], spec[1], pk))
    assert not [rec for rec in caplog.records if "could not handle" in rec.getMessage()]


# ---------------------------------------------------------------- interop harness
@dataclasses.dataclass
class FrameInfo:
    over: int          # global 0-based over index, both stations, in start order
    who: str           # "A" (caller / ArqSender) or "B" (callee / ArqReceiver)
    index: int         # frame index within the over
    msgs: list         # control messages carried in this frame
    start: float = 0.0  # air time of the frame's first sample
    n_frames: int = 0   # frames in this over


class Link:
    """A minimal half-duplex in-process 'engine' joining an ArqSender (A) and the
    callee (B). B's ArqReceiver is created on the first CONNECT it decodes.

    Each over starts LEAD s after the Transmit is returned; frames are F long
    and are delivered LAT s (seeded 0.6..2.6) after they end. A frame that
    overlaps the receiving station's own transmission is lost (counted as a
    collision). A new Transmit supersedes the station's current one: frames not
    yet fully aired and the pending on_tx_done are dropped.
    """
    LEAD, TAIL, CW_S = 0.2, 0.2, 5.0

    def __init__(self, img, snr=10.0, drop=None, seed=0, cfg=None, auto_accept=True,
                 operator_delay_s=None, max_t=3000.0):
        self.cfg = cfg or ArqConfig()
        self.img = img
        self.snr = snr
        self.drop = drop or (lambda info: False)
        self.rng = random.Random(seed)
        self.auto = auto_accept
        self.operator_delay_s = operator_delay_s
        self.max_t = max_t
        self.t = 0.0
        self.q = []
        self.seq = 0
        self.cancelled = set()
        self.over_no = 0
        self.collisions = 0
        self.snd = ArqSender(PEER, ME, SID, img, header(img), self.cfg)
        self.rcv = None
        self.st = {w: {"timers": {}, "pending": [], "iv": []} for w in "AB"}
        self.notes = {"A": [], "B": []}
        self.aired = []  # FrameInfo of every frame put on air

    def obj(self, who):
        return self.snd if who == "A" else self.rcv

    def at(self, t, fn):
        self.seq += 1
        heapq.heappush(self.q, (t, self.seq, fn))
        return self.seq

    def run(self):
        self.apply("A", self.snd.start())
        while self.q:
            t, seq, fn = heapq.heappop(self.q)
            if seq in self.cancelled:
                continue
            assert t < self.max_t, "simulation did not settle"
            self.t = t
            fn()
        return self

    def apply(self, who, actions):
        for a in actions:
            if isinstance(a, Transmit):
                self.transmit(who, a)
            elif isinstance(a, SetTimer):
                self.set_timer(who, a.name, a.delay_s)
            elif isinstance(a, CancelTimer):
                old = self.st[who]["timers"].pop(a.name, None)
                if old is not None:
                    self.cancelled.add(old)
            elif isinstance(a, Notify):
                self.notes[who].append(a.event)

    def set_timer(self, who, name, delay):
        timers = self.st[who]["timers"]
        if name in timers:
            self.cancelled.add(timers[name])  # restart
        box = {}

        def fire():
            if timers.get(name) == box.get("seq"):
                del timers[name]
                self.apply(who, self.obj(who).on_timer(name))
        box["seq"] = self.at(self.t + delay, fire)
        timers[name] = box["seq"]

    def transmit(self, who, tx):
        s = self.st[who]
        for tok, fe in s["pending"]:
            if fe is None or fe > self.t:
                self.cancelled.add(tok)
        s["pending"] = []
        if s["iv"] and s["iv"][-1][1] > self.t:
            s["iv"][-1] = (s["iv"][-1][0], max(s["iv"][-1][0], self.t))
        obj = self.obj(who)
        if not tx.frames and not tx.cw_id:
            self.apply(who, obj.on_tx_done(tx.tx_id))
            return
        start = self.t + self.LEAD
        dur = len(tx.frames) * F + (self.CW_S if tx.cw_id else 0.0)
        s["iv"].append((start, start + dur))
        over = self.over_no
        self.over_no += 1
        other = "B" if who == "A" else "A"
        for i, spec in enumerate(tx.frames):
            fs, fe = start + i * F, start + (i + 1) * F
            info = FrameInfo(over, who, i, frame_msgs(spec), fs, len(tx.frames))
            self.aired.append(info)
            if self.drop(info):
                continue
            lat = self.rng.uniform(0.6, 2.6)
            tok = self.at(fe + lat, lambda spec=spec, fs=fs, fe=fe: self.deliver(other, spec, fs, fe))
            s["pending"].append((tok, fe))
        tok = self.at(start + dur + self.TAIL, lambda: self.apply(who, obj.on_tx_done(tx.tx_id)))
        s["pending"].append((tok, None))

    def deliver(self, to, spec, fs, fe):
        if any(a < fe and fs < b for a, b in self.st[to]["iv"]):
            self.collisions += 1
            return
        ms = frame_msgs(spec)
        if to == "A":
            for m in ms:
                self.apply("A", self.snd.on_control(m, self.snr))
            return
        if self.rcv is None:
            for m in ms:
                if isinstance(m, Connect) and m.to_call == ME:
                    self.rcv = ArqReceiver(ME, m, self.snr, auto_accept=self.auto, cfg=self.cfg)
                    self.apply("B", self.rcv.start())
                    if self.operator_delay_s is not None:
                        self.at(self.t + self.operator_delay_s, lambda: self.apply("B", self.rcv.accept()))
            return
        self.apply("B", self.rcv.on_data_frame(decoded(spec, self.snr)))
        for m in ms:
            self.apply("B", self.rcv.on_control(m, self.snr))


def first_matching(pred):
    """Drop only the first aired frame for which pred(info) is true."""
    hit = {"done": False}

    def drop(info):
        if not hit["done"] and pred(info):
            hit["done"] = True
            return True
        return False
    return drop


def is_ack(info, decoded=None):
    return info.who == "B" and any(
        isinstance(m, Ack) and (decoded is None or m.decoded == decoded) for m in info.msgs)


def assert_delivered(link):
    assert link.snd.state == SenderState.DONE, (link.snd.failure_reason, link.notes)
    assert link.rcv is not None and link.rcv.state == ReceiverState.DONE, link.rcv.failure_reason
    assert link.rcv.image == link.img
    assert any(isinstance(e, Completed) for e in link.notes["A"])
    assert any(isinstance(e, Completed) for e in link.notes["B"])
    # the callee ended with its CW-only over or via linger; nothing left running
    assert link.st["A"]["timers"] == {} and link.st["B"]["timers"] == {}


@pytest.mark.parametrize("snr,pname", [(0.0, "ROBUST"), (5.0, "STANDARD"), (12.0, "FAST")])
def test_interop_clean_transfer(snr, pname):
    link = Link(image(1500), snr=snr, seed=1).run()
    assert_delivered(link)
    assert link.rcv.profile.name == pname
    assert link.collisions == 0
    assert link.t < 400


def test_interop_first_ack_lost():
    link = Link(image(1500), drop=first_matching(is_ack), seed=2).run()
    assert_delivered(link)
    assert link.collisions == 0
    assert any("polling" in getattr(e, "detail", "") for e in link.notes["A"])


def test_interop_final_ack_lost():
    link = Link(image(1500), drop=first_matching(lambda i: is_ack(i, decoded=True)), seed=3).run()
    assert_delivered(link)
    assert link.collisions == 0
    n_decoded_acks = sum(1 for i in link.aired if is_ack(i, decoded=True))
    assert n_decoded_acks == 2  # the lost one plus the answer to the sender's poll


def test_interop_first_accept_lost():
    drop = first_matching(lambda i: i.who == "B" and any(isinstance(m, Accept) for m in i.msgs))
    link = Link(image(1500), drop=drop, seed=4).run()
    assert_delivered(link)
    assert link.snd.attempt == 2
    assert link.collisions == 0


def test_interop_every_over_marker_lost_uses_silence():
    drop = lambda i: i.who == "A" and any(isinstance(m, Over) for m in i.msgs)  # noqa: E731
    link = Link(image(1500), snr=0.0, drop=drop, seed=5).run()  # ROBUST: Over is its own frame
    assert_delivered(link)
    assert link.collisions == 0


@pytest.mark.parametrize("seed", range(8))
@pytest.mark.parametrize("snr", [0.0, 10.0, 20.0])
def test_two_consecutive_lost_frames_mid_burst_do_not_key_over_sender(snr, seed):
    # in every data burst (>= 5 frames) frames 3 and 4 are lost: the receiver's
    # silence timer must hold until the burst (and its Over) has ended
    drop = lambda i: i.who == "A" and i.n_frames >= 5 and i.index in (3, 4)  # noqa: E731
    link = Link(image(1500, seed=seed), snr=snr, drop=drop, seed=seed).run()
    assert_delivered(link)
    assert link.collisions == 0
    bursts = {}
    for i in link.aired:
        if i.who == "A" and i.n_frames >= 5:
            bursts[i.over] = max(bursts.get(i.over, 0.0), i.start + F)
    assert bursts
    for over, end in bursts.items():
        b_after = [i.start for i in link.aired if i.who == "B" and i.over > over]
        b_before = [i.start for i in link.aired if i.who == "B" and i.over < over]
        # nothing from B starts between the burst's first frame and its end
        first = min(i.start for i in link.aired if i.over == over)
        assert not [t for t in b_after + b_before if first <= t < end]


def test_interop_final_disconnect_lost_receiver_lingers_to_done():
    drop = lambda i: i.who == "A" and any(isinstance(m, Disconnect) for m in i.msgs)  # noqa: E731
    link = Link(image(1500), drop=drop, seed=6).run()
    assert_delivered(link)


def test_interop_ask_mode_operator_accepts_late():
    link = Link(image(1500), auto_accept=False, operator_delay_s=25.0, seed=7).run()
    assert_delivered(link)
    assert link.snd.attempt >= 2
    # the operator's click is not timed to the caller's retries, so the Accept may
    # collide with a CONNECT; the duplicate-CONNECT re-Accept repairs that


def test_interop_ask_mode_operator_never_answers():
    link = Link(image(1500), auto_accept=False, seed=8).run()
    assert link.snd.state == SenderState.FAILED and "no answer" in link.snd.failure_reason
    assert link.rcv.state == ReceiverState.FAILED
    assert not any(i.who == "B" for i in link.aired)  # the callee never transmitted


@pytest.mark.parametrize("seed", range(12))
def test_interop_random_loss_invariants(seed):
    rng = random.Random(1000 + seed)
    loss = 0.15 + 0.1 * (seed % 3)
    link = Link(image(1200, seed=seed), snr=(0.0, 10.0, 20.0)[seed % 3],
                drop=lambda i: rng.random() < loss, seed=seed).run()
    s, r = link.snd, link.rcv
    assert s.state in (SenderState.DONE, SenderState.FAILED)
    assert r is None or r.state in (ReceiverState.DONE, ReceiverState.FAILED)
    if s.state == SenderState.DONE:
        assert r.image == link.img and r.state == ReceiverState.DONE
    if r is not None and r.state == ReceiverState.DONE:
        assert r.image == link.img
    assert link.st["A"]["timers"] == {} and link.st["B"]["timers"] == {}


def test_interop_random_loss_mostly_delivers():
    ok = 0
    for seed in range(10):
        rng = random.Random(seed)
        link = Link(image(1200, seed=seed), drop=lambda i: rng.random() < 0.15, seed=seed).run()
        ok += link.snd.state == SenderState.DONE
    assert ok >= 8
