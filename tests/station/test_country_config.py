import pytest

from hf_dsstv.station.config import StationConfig, config_from_dict


def test_default_country_is_nz_without_acknowledgement():
    cfg = StationConfig()
    assert cfg.country == "NZ"
    assert cfg.not_listed_ack is False


def test_not_listed_needs_the_acknowledgement():
    with pytest.raises(ValueError, match="acknowledgement"):
        config_from_dict({"country": "NOT_LISTED", "not_listed_ack": False})


def test_not_listed_saves_with_the_acknowledgement():
    cfg = config_from_dict({"country": "NOT_LISTED", "not_listed_ack": True})
    assert cfg.country == "NOT_LISTED" and cfg.not_listed_ack is True


def test_unknown_country_is_rejected():
    with pytest.raises(ValueError, match="country"):
        config_from_dict({"country": "XX"})
