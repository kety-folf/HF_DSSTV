import numpy as np
import pytest

from hf_dsstv.link.frame_header import FrameClass, decode_header, encode_header


def test_header_roundtrip_all():
    for pid in range(4):
        for fc in FrameClass:
            assert decode_header(encode_header(pid, fc))[:2] == (pid, fc)


def test_header_survives_noise():
    rng = np.random.default_rng(4)
    ok = 0
    for _ in range(500):
        x = encode_header(1, FrameClass.DATA) + rng.normal(0, 1.0, 28)
        r = decode_header(x)
        ok += r is not None and r[:2] == (1, FrameClass.DATA)
    assert ok / 500 > 0.98


def test_header_rejects_noise():
    rng = np.random.default_rng(5)
    rejects = sum(decode_header(rng.normal(0, 1, 28)) is None for _ in range(500))
    assert rejects / 500 > 0.9


def test_encode_shape_and_values():
    h = encode_header(2, FrameClass.HEADER)
    assert h.shape == (28,)
    assert set(np.unique(h)) <= {-1.0, 1.0}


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
    from scipy.linalg import hadamard

    row = hadamard(32)[1 * 4 + 3, :28].astype(float)
    assert decode_header(row) is None
