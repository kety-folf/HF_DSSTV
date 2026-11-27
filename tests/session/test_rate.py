import pytest

from hf_dsstv.session.rate import LADDER, RateSelector


def names(sel, snrs):
    return [sel.on_feedback(s).name for s in snrs]


def test_starts_at_standard_and_never_at_hyper():
    sel = RateSelector()
    assert sel.current.name == "STANDARD"


def test_climbs_one_rung_after_two_confirmations():
    sel = RateSelector(start="STANDARD")
    # STANDARD -> FAST needs snr >= 14 + 1 on two feedbacks in a row.
    assert names(sel, [20.0]) == ["STANDARD"]
    assert names(sel, [20.0]) == ["FAST"]


def test_one_rung_per_feedback_even_with_huge_snr():
    sel = RateSelector(start="ROBUST")
    got = names(sel, [40.0] * 6)
    assert got == ["ROBUST", "STANDARD", "STANDARD", "FAST", "FAST", "HYPER"]


def test_hyper_only_above_its_threshold_plus_margin():
    sel = RateSelector(start="FAST")
    # HYPER threshold 23 + 1 dB margin = 24 dB, twice.
    assert names(sel, [23.5, 23.5]) == ["FAST", "FAST"]
    assert names(sel, [24.0, 24.0]) == ["FAST", "HYPER"]


def test_drops_one_rung_when_snr_falls_below_hysteresis_band():
    sel = RateSelector(start="HYPER")
    # HYPER threshold 23 - 1 dB margin = 22: below that, drop to FAST.
    assert names(sel, [22.5]) == ["HYPER"]
    assert names(sel, [21.9]) == ["FAST"]
    # FAST threshold 14 - 1 = 13; 13.5 stays, 12.9 drops to STANDARD.
    assert names(sel, [13.5]) == ["FAST"]
    assert names(sel, [12.9]) == ["STANDARD"]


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
    assert names(sel, [40.0] * 4) == ["FAST", "HYPER", "HYPER", "HYPER"]  # no STANDARD/ROBUST above
    sel = RateSelector(start="HYPER", ladder=family_of("HYPER"))
    assert names(sel, [-50.0] * 3) == ["FAST", "FAST", "FAST"]  # no drop to STANDARD
    sel = RateSelector(start="ROBUST", ladder=family_of("ROBUST"))
    assert names(sel, [-50.0]) == ["ROBUST"]
    assert family_of("STANDARD") == ("ROBUST", "STANDARD")


def test_custom_start_must_be_on_ladder():
    with pytest.raises(ValueError):
        RateSelector(start="NOPE")
    assert LADDER == ("ROBUST", "STANDARD", "FAST", "HYPER")
