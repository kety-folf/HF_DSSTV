import numpy as np
import pytest
from scipy.linalg import hadamard

from hf_dsstv.link.frame_header import (
    HEADER_PROFILE_IDS, HEADER_ROWS, HEADER_SCRAMBLE, FrameClass, decode_header, encode_header,
)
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
    # full Hadamard row (no truncation), chip-wise scrambled
    assert np.array_equal(h, hadamard(32)[2 * 4 + 2] * HEADER_SCRAMBLE)


def test_scramble_mask():
    assert HEADER_SCRAMBLE.shape == (32,) and set(np.unique(HEADER_SCRAMBLE)) == {-1.0, 1.0}
    # it actually changes the transmitted chips (row 0 is no longer all ones)
    assert not np.all(encode_header(0, FrameClass.DATA) == 1.0)
    # an unscrambled codeword is not a valid header any more
    assert decode_header(hadamard(32)[0].astype(float)) is None


def test_encode_rejects_bad_profile():
    for pid in (6, 7, -1):  # the header carries ids 0-5 only; -1 is negative
        with pytest.raises(ValueError):
            encode_header(pid, FrameClass.DATA)


def test_header_has_32_rows_5_bits():
    assert HEADER_ROWS == 32 and list(HEADER_PROFILE_IDS) == [0, 1, 2, 3, 4, 5]
    # all 32 candidate rows are mutually orthogonal over the 32 cells
    h = hadamard(32).astype(float)
    assert np.array_equal(h @ h.T, 32 * np.eye(32))


@pytest.mark.parametrize("pid", range(6))
@pytest.mark.parametrize("fc", list(FrameClass))
def test_roundtrip_profile_ids_0_to_5(pid, fc):
    h = encode_header(pid, fc)
    assert np.array_equal(h, hadamard(32)[pid * 4 + int(fc)] * HEADER_SCRAMBLE)
    got = decode_header(h)
    assert got is not None and got[:2] == (pid, fc) and got[2] == pytest.approx(1.0)


def test_all_18_headers_are_distinct():
    rows = {encode_header(pid, fc).tobytes() for pid in range(6) for fc in FrameClass}
    assert len(rows) == 18


@pytest.mark.parametrize("v", [3, 7, 11, 15, 19, 23] + list(range(24, 32)))
def test_decode_rejects_reserved_and_out_of_table_rows(v):
    # class 3 in any profile 0-5 (v = 4p + 3), and every row 24-31 (profile 6-7)
    assert decode_header(hadamard(32)[v] * HEADER_SCRAMBLE) is None


def test_current_profiles_roundtrip_clean():
    for pid in (0, 1, 2, 3):
        assert pid in PROFILE_BY_ID
        for fc in FrameClass:
            assert decode_header(encode_header(pid, fc))[:2] == (pid, fc)


def test_header_noise_rates_32_rows():
    # Missed detection at sigma = 1 (all 18 valid headers) and false alarm on
    # pure noise. Measured over 400k trials: 0.68% missed, 1.38% noise accepted.
    rng = np.random.default_rng(7)
    valid = [(p, fc) for p in range(6) for fc in FrameClass]
    n = 3000
    miss = 0
    for i in range(n):
        p, fc = valid[i % len(valid)]
        r = decode_header(encode_header(p, fc) + rng.normal(0, 1.0, HEADER_CELLS))
        miss += r is None or r[:2] != (p, fc)
    fa = sum(decode_header(rng.normal(0, 1.0, HEADER_CELLS)) is not None for _ in range(n))
    assert miss / n < 0.015
    assert fa / n < 0.025


def test_encode_rejects_bad_class():
    with pytest.raises(ValueError):
        encode_header(0, 3)


def test_decode_rejects_reserved_class():
    # v = pid*4 + 3 is the reserved frame class 3; must decode to None.
    row = hadamard(32)[1 * 4 + 3] * HEADER_SCRAMBLE
    assert decode_header(row) is None


def test_decode_profile_3_is_hyper_and_reserved_class_rejected():
    # profile id 3 (HYPER) is defined; the reserved class 3 in any profile is not.
    assert 3 in PROFILE_BY_ID
    for fc in (FrameClass.DATA, FrameClass.CONTROL, FrameClass.HEADER):
        got = decode_header(hadamard(32)[3 * 4 + int(fc)] * HEADER_SCRAMBLE)
        assert got is not None and got[0] == 3 and got[1] == fc
    assert decode_header(hadamard(32)[3 * 4 + 3] * HEADER_SCRAMBLE) is None


def test_decode_rejects_non_finite():
    x = encode_header(1, FrameClass.DATA)
    for bad in (np.nan, np.inf, -np.inf):
        y = x.copy()
        y[5] = bad
        assert decode_header(y) is None


def test_decode_rejects_wrong_length():
    with pytest.raises(ValueError):
        decode_header(np.ones(28))
