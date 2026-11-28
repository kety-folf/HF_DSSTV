import pytest

from hf_dsstv.session.rate import LADDER, RateSelector


def names(sel, snrs):
    return [sel.on_feedback(s).name for s in snrs]


def test_starts_at_standard_and_never_at_hyper():
    sel = RateSelector()
    assert sel.current.name == "STANDARD"


def test_climbs_one_rung_after_two_confirmations():
    sel = RateSelector(start="STANDARD")
    # STANDARD -> FAST needs snr >= 10 + 1 on two feedbacks in a row.
    assert names(sel, [20.0]) == ["STANDARD"]
    assert names(sel, [20.0]) == ["FAST"]


def test_one_rung_per_feedback_even_with_huge_snr():
    sel = RateSelector(start="ROBUST")
    got = names(sel, [40.0] * 6)
    assert got == ["ROBUST", "STANDARD", "STANDARD", "FAST", "FAST", "HYPER"]


def test_hyper_only_above_its_threshold_plus_margin():
    sel = RateSelector(start="FAST")
    # HYPER threshold 15 + 1 dB margin = 16 dB, twice.
    assert names(sel, [15.5, 15.5]) == ["FAST", "FAST"]
    assert names(sel, [16.0, 16.0]) == ["FAST", "HYPER"]


def test_drops_one_rung_when_snr_falls_below_hysteresis_band():
    sel = RateSelector(start="HYPER")
    # HYPER threshold 15 - 1 dB margin = 14: below that, drop to FAST.
    assert names(sel, [14.5]) == ["HYPER"]
    assert names(sel, [13.9]) == ["FAST"]
    # FAST threshold 10 - 1 = 9; 9.5 stays, 8.9 drops to STANDARD.
    assert names(sel, [9.5]) == ["FAST"]
    assert names(sel, [8.9]) == ["STANDARD"]


def test_rung_moves_are_one_step_down_too():
    sel = RateSelector(start="HYPER")
    assert names(sel, [-50.0, -50.0, -50.0]) == ["FAST", "STANDARD", "ROBUST"]
    assert names(sel, [-50.0]) == ["ROBUST"]  # bottom of the ladder


def test_up_count_resets_on_a_dip():
    sel = RateSelector(start="STANDARD")
    assert names(sel, [20.0, 10.0, 20.0]) == ["STANDARD", "STANDARD", "STANDARD"]
    assert names(sel, [20.0]) == ["FAST"]


def test_non_finite_or_bad_snr_keeps_current_rate():
    sel = RateSelector(start="FAST")
    for bad in (float("nan"), float("inf"), float("-inf"), None, "x"):
        assert sel.on_feedback(bad).name == "FAST"


def test_family_limited_selector_stays_in_its_family():
    from hf_dsstv.session.rate import family_of
    sel = RateSelector(start="FAST", ladder=family_of("FAST"))
    assert names(sel, [40.0] * 6) == ["FAST", "HYPER", "HYPER", "QAM32", "QAM32", "QAM32"]
    sel = RateSelector(start="HYPER", ladder=family_of("HYPER"))
    assert names(sel, [-50.0] * 3) == ["FAST", "FAST", "FAST"]  # no drop to STANDARD
    sel = RateSelector(start="ROBUST", ladder=family_of("ROBUST"))
    assert names(sel, [-50.0]) == ["ROBUST"]
    assert family_of("STANDARD") == ("ROBUST", "STANDARD", "PSK8")


def test_custom_start_must_be_on_ladder():
    with pytest.raises(ValueError):
        RateSelector(start="NOPE")
    assert LADDER == ("ROBUST", "STANDARD", "FAST", "HYPER")


def _sender_ladder(start, max_profile_id):
    """The ladder arq_sender builds: the start's family, cut to the offer and MANUAL_ONLY."""
    from hf_dsstv.modem.params import PROFILES
    from hf_dsstv.session.profile_select import allowed_profiles
    from hf_dsstv.session.rate import family_of
    allowed = {p.id for rungs in allowed_profiles(max_profile_id).values() for p in rungs}
    return tuple(n for n in family_of(start) if PROFILES[n].id in allowed)


def test_manual_only_modes_are_never_climbed_to_automatically():
    from hf_dsstv.session.profile_select import MANUAL_ONLY
    assert MANUAL_ONLY == frozenset({"PSK8", "QAM32"})
    # family A and B offers (5 and 3), and a pre-stage-3 offer of 2
    for cap in (5, 3, 2):
        for start in ("ROBUST", "FAST"):
            if start == "FAST" and cap < 2:
                continue
            ladder = _sender_ladder(start, cap)
            assert not set(ladder) & MANUAL_ONLY
            sel = RateSelector(start=start, ladder=ladder)
            got = names(sel, [40.0] * 8)
            assert not set(got) & MANUAL_ONLY, (cap, start, got)
            assert got[-1] == ladder[-1]  # it tops out at the highest automatic rung


def test_family_a_sender_ladder_tops_out_at_standard():
    ladder = _sender_ladder("ROBUST", 5)
    assert ladder == ("ROBUST", "STANDARD")
    sel = RateSelector(start="ROBUST", ladder=ladder)
    assert names(sel, [40.0] * 4) == ["ROBUST", "STANDARD", "STANDARD", "STANDARD"]


def test_family_b_sender_ladder_tops_out_at_hyper():
    ladder = _sender_ladder("FAST", 5)
    assert ladder == ("FAST", "HYPER")
    sel = RateSelector(start="FAST", ladder=ladder)
    assert names(sel, [40.0] * 4) == ["FAST", "HYPER", "HYPER", "HYPER"]
    # dropping never leaves the family either: HYPER falls to FAST, FAST stays
    sel = RateSelector(start="HYPER", ladder=ladder)
    assert names(sel, [-50.0] * 3) == ["FAST", "FAST", "FAST"]


def test_manual_only_mode_still_selectable_when_started_explicitly():
    # the broadcast picker can pick PSK8/QAM32 by hand: the selector itself
    # does not forbid them when a caller hands it the full family ladder
    from hf_dsstv.session.rate import family_of
    sel = RateSelector(start="PSK8", ladder=family_of("PSK8"))
    assert sel.current.name == "PSK8"
