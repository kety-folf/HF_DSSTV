"""Stage 3 Task 6: two families of three modes, family-aware selection."""
import random

import pytest

from hf_dsstv.link.control import Accept, Ack, Connect, from_packet, to_packet
from hf_dsstv.link.packets import unpack_packet
from hf_dsstv.modem.params import PROFILE_BY_ID, PROFILES
from hf_dsstv.picture.fountain import symbol_size
from hf_dsstv.picture.transfer import ImageHeader
from hf_dsstv.session import ArqConfig, ArqReceiver, ArqSender, Transmit
from hf_dsstv.session.profile_select import (
    DEFAULT_FAMILY, DEFAULT_THRESHOLDS, choose_profile, offer_max_profile_id, offered_family,
)
from hf_dsstv.session.rate import FAMILIES, LADDER_A, LADDER_B, RateSelector, family_of

ME, PEER, SID = "ZL1AAA", "ZL2BBB", 42


def _sender(family=None):
    img = random.Random(1).randbytes(5000)
    hdr = ImageHeader("NOCALL", "CQ", 0, 0, 320, 240, len(img))
    if family is None:
        return ArqSender(ME, PEER, SID, img, hdr, ArqConfig())
    return ArqSender(ME, PEER, SID, img, hdr, ArqConfig(), family=family)


def _tx(actions):
    return [a for a in actions if isinstance(a, Transmit)]


def _connect_msg(s):
    (tx,) = _tx(s.start())
    _, _, pkts = tx.frames[0]
    return tx, from_packet(unpack_packet(pkts[0]))


def _connected(family, pid):
    s = _sender(family)
    tx, _ = _connect_msg(s)
    s.on_tx_done(tx.tx_id)
    (burst,) = _tx(s.on_control(Accept(PEER, ME, SID, profile_id=pid, snr_db=9), 9.0))
    s.on_tx_done(burst.tx_id)
    return s


def _feed(s, snrs):
    seen = []
    for snr in snrs:
        acts = s.on_control(Ack(PEER, ME, SID, received=1, needed=3, decoded=False,
                                snr_db=int(snr)), 0.0)
        for t in _tx(acts):
            s.on_tx_done(t.tx_id)
        seen.append(s.profile.name)
    return seen


# ---------------------------------------------------------------- ladders
def test_family_ladders():
    assert LADDER_A == ("ROBUST", "STANDARD", "PSK8")
    assert LADDER_B == ("FAST", "HYPER", "QAM32")
    assert FAMILIES == (LADDER_A, LADDER_B)
    for fam in FAMILIES:
        assert len({symbol_size(PROFILES[n]) for n in fam}) == 1  # one symbol size per family
        for n in fam:
            assert family_of(n) == fam
    assert symbol_size(PROFILES["ROBUST"]) == 32 and symbol_size(PROFILES["FAST"]) == 48


def test_measured_thresholds_present():
    # stage 3 Task 5 sweep (docs/perf/thresholds.md)
    assert DEFAULT_THRESHOLDS["PSK8"] == 6.0
    assert DEFAULT_THRESHOLDS["QAM32"] == 18.0


@pytest.mark.parametrize("start", ["ROBUST", "STANDARD", "PSK8", "FAST", "HYPER", "QAM32"])
def test_selector_never_leaves_its_family(start):
    fam = family_of(start)
    sel = RateSelector(start=start, ladder=fam)
    rng = random.Random(start)
    for _ in range(500):
        assert sel.on_feedback(rng.uniform(-20, 45)).name in fam


def test_family_a_climbs_to_psk8_with_rules_kept():
    sel = RateSelector(start="ROBUST", ladder=LADDER_A)
    got = [sel.on_feedback(40.0).name for _ in range(6)]
    assert got == ["ROBUST", "STANDARD", "STANDARD", "PSK8", "PSK8", "PSK8"]
    # PSK8 threshold 6 dB: down below 5, one rung at a time
    assert sel.on_feedback(5.5).name == "PSK8"
    assert [sel.on_feedback(-50.0).name for _ in range(3)] == ["STANDARD", "ROBUST", "ROBUST"]


def test_family_b_tops_out_at_qam32_threshold_plus_margin():
    sel = RateSelector(start="HYPER", ladder=LADDER_B)
    # QAM32 threshold 18 + 1 dB up margin = 19; down below 17
    assert [sel.on_feedback(18.5).name for _ in range(2)] == ["HYPER", "HYPER"]
    assert [sel.on_feedback(19.0).name for _ in range(2)] == ["HYPER", "QAM32"]
    assert sel.on_feedback(16.9).name == "HYPER"


def test_sender_family_a_never_switches_to_family_b_mid_picture():
    s = _connected("A", PROFILES["STANDARD"].id)
    seen = _feed(s, [40] * 8 + [-20] * 6 + [40] * 6)
    assert set(seen) <= set(LADDER_A)
    # PSK8 is manual-only: automatic rate changes never pick it
    assert "PSK8" not in seen and "STANDARD" in seen and "ROBUST" in seen
    assert PROFILE_BY_ID[s.header.profile_id].name in LADDER_A


def test_sender_family_b_never_drops_into_family_a_mid_picture():
    s = _connected("B", PROFILES["FAST"].id)
    seen = _feed(s, [40] * 6 + [-20] * 6)
    assert set(seen) <= set(LADDER_B)
    assert "QAM32" not in seen and "HYPER" in seen and seen[-1] == "FAST"  # QAM32 manual-only


def test_sender_b_offer_with_family_a_accept_stays_in_a():
    # family B offered, weak path: receiver falls back to family A, as before
    s = _connected("B", PROFILES["ROBUST"].id)
    seen = _feed(s, [40] * 8)
    assert set(seen) <= set(LADDER_A) and seen[-1] == "STANDARD"  # PSK8 manual-only


# ---------------------------------------------------------------- operator family choice
def test_offer_follows_operator_family():
    _, m = _connect_msg(_sender("A"))
    assert m.max_profile_id == PROFILES["PSK8"].id == 4
    _, m = _connect_msg(_sender("B"))
    assert m.max_profile_id == PROFILES["QAM32"].id == 5
    with pytest.raises(ValueError):
        _sender("C")


def test_family_a_sender_ignores_accept_outside_its_offer():
    s = _sender("A")
    tx, _ = _connect_msg(s)
    s.on_tx_done(tx.tx_id)
    for name in ("FAST", "HYPER", "QAM32"):
        assert s.on_control(Accept(PEER, ME, SID, profile_id=PROFILES[name].id, snr_db=30),
                            30.0) == []
    assert s.profile is None


@pytest.mark.parametrize("snr, want", [(40.0, "STANDARD"), (20.0, "STANDARD"), (6.0, "STANDARD"),
                                       (5.9, "STANDARD"), (1.9, "ROBUST"), (-5.0, "ROBUST")])
def test_receiver_respects_family_a_offer(snr, want):
    c = Connect(PEER, ME, SID, attempt=1, max_profile_id=offer_max_profile_id("A"))
    assert ArqReceiver(ME, c, snr).profile.name == want


@pytest.mark.parametrize("snr, want", [(40.0, "HYPER"), (18.0, "HYPER"), (17.9, "HYPER"),
                                       (15.0, "HYPER"), (12.0, "FAST"), (10.0, "FAST"),
                                       # weak path in family B falls back to family A
                                       (9.9, "STANDARD"), (4.0, "STANDARD"), (-5.0, "ROBUST")])
def test_receiver_family_b_offer(snr, want):
    c = Connect(PEER, ME, SID, attempt=1, max_profile_id=offer_max_profile_id("B"))
    assert ArqReceiver(ME, c, snr).profile.name == want


def test_receiver_never_above_offer():
    for cap in range(-1, 8):
        for snr in range(-10, 50, 3):
            p = choose_profile(float(snr), max_profile_id=cap)
            assert p.id <= max(cap, 0)
            if cap in PROFILE_BY_ID and offered_family(cap) == "A":
                assert p.name in LADDER_A


# ---------------------------------------------------------------- connect message
@pytest.mark.parametrize("family", ["A", "B"])
def test_connect_round_trips_family(family):
    m = Connect(ME, PEER, SID, attempt=3, max_profile_id=offer_max_profile_id(family))
    pkt = to_packet(m)
    assert pkt.payload[17] == offer_max_profile_id(family)  # byte after attempt
    back = from_packet(pkt)
    assert back == m and offered_family(back.max_profile_id) == family


def test_connect_byte_has_room_for_six_ids():
    for pid in PROFILE_BY_ID:
        m = Connect(ME, PEER, SID, attempt=1, max_profile_id=pid)
        assert from_packet(to_packet(m)).max_profile_id == pid
    assert sorted(PROFILE_BY_ID) == [0, 1, 2, 3, 4, 5]


# ---------------------------------------------------------------- default unchanged
def test_default_family_is_b():
    assert DEFAULT_FAMILY == "B"
    s = _sender()
    assert s.family == "B"
    _, m = _connect_msg(s)
    assert m.max_profile_id == 5


def test_default_offer_picks_as_before():
    # pre-stage-3 offer was HYPER (3); the default offer (5) adds PSK8 and QAM32, which are
    # manual-only, so automatic choice is identical to the old offer at every SNR
    for tenth in range(-200, 450):
        snr = tenth / 10
        assert choose_profile(snr, max_profile_id=5) is choose_profile(snr, max_profile_id=3), snr


def test_legacy_offers_unchanged():
    assert choose_profile(25.0, max_profile_id=3).name == "HYPER"
    assert choose_profile(30.0, max_profile_id=2).name == "FAST"
    assert choose_profile(30.0, max_profile_id=1).name == "STANDARD"
    assert offered_family(3) == "B" and offered_family(1) == "A"
