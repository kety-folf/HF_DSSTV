import numpy as np
import pytest
from scipy.linalg import hadamard

from hf_dsstv.link.frame_header import FrameClass, decode_header, encode_header
from hf_dsstv.modem.params import HEADER_CELLS, PROFILE_BY_ID


def test_header_roundtrip_all():
    for pid in PROFILE_BY_ID:
        for fc in FrameClass:
            assert decode_header(encode_header(pid, fc))[:2] == (pid, fc)


def test_header_survives_noise():
    rng = np.random.default_rng(4)
    ok = 0
    for _ in range(500):
        x = encode_header(1, FrameClass.DATA) + rng.normal(0, 1.0, HEADER_CELLS)
        r = decode_header(x)
        ok += r is not None and r[:2] == (1, FrameClass.DATA)
    assert ok / 500 > 0.98


def test_header_rejects_noise():
    rng = np.random.default_rng(5)
    rejects = sum(decode_header(rng.normal(0, 1, HEADER_CELLS)) is None for _ in range(500))
    assert rejects / 500 > 0.95


def test_encode_shape_and_values():
    h = encode_header(2, FrameClass.HEADER)
    assert h.shape == (HEADER_CELLS,) == (32,)
    assert set(np.unique(h)) <= {-1.0, 1.0}
    assert np.array_equal(h, hadamard(32)[2 * 4 + 2].astype(float))  # full row, no truncation


def test_encode_rejects_bad_profile():
    with pytest.raises(ValueError):
        encode_header(4, FrameClass.DATA)
    with pytest.raises(ValueError):
        encode_header(-1, FrameClass.DATA)


def test_encode_rejects_bad_class():
    with pytest.raises(ValueError):
        encode_header(0, 3)


def test_decode_rejects_reserved_class():
    # v = pid*4 + 3 is the reserved frame class 3; must decode to None.
    row = hadamard(32)[1 * 4 + 3].astype(float)
    assert decode_header(row) is None


def test_decode_rejects_undefined_profile():
    # profile id 3 is encodable but not a defined profile.
    assert 3 not in PROFILE_BY_ID
    for fc in FrameClass:
        assert decode_header(encode_header(3, fc)) is None


def test_decode_rejects_non_finite():
    x = encode_header(1, FrameClass.DATA)
    for bad in (np.nan, np.inf, -np.inf):
        y = x.copy()
        y[5] = bad
        assert decode_header(y) is None


def test_decode_rejects_wrong_length():
    with pytest.raises(ValueError):
        decode_header(np.ones(28))
