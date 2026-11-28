import numpy as np

from hf_dsstv.modem import params as p


def test_derived_timing():
    assert p.NSYM == p.NFFT + p.NCP == 424
    assert p.NSYM / p.FS == 0.053
    assert p.FS / p.NFFT == p.CARRIER_SPACING_HZ == 25.0
    # taper confined to the guard; 4 ms ISI-free budget; FFT window after the guard
    assert p.RAMP == 72 and p.RAMP < p.NCP
    assert (p.NCP - p.RAMP) / p.FS == 0.004
    assert p.FFT_WINDOW_OFFSET == p.NCP and p.FFT_WINDOW_OFFSET + p.NFFT == p.NSYM
    # dense pilot layout (protocol default): 68 symbols, 3.613 s
    assert p.FRAME_SAMPLES == 68 * 424 + 72 == 28904
    assert p.FRAME_SECONDS == p.FRAME_SAMPLES / p.FS
    assert abs(p.FRAME_SECONDS - 3.613) < 1e-9


def test_layout():
    lay = p.symbol_layout()
    assert p.PILOT_SPACING == 3
    assert len(lay) == p.FRAME_SYMBOLS == 68
    assert lay[:4] == ["preamble_sc", "preamble_ref", "header", "header"]
    assert lay.count("data") == p.DATA_SYMBOLS == 42 and lay.count("pilot") == p.PILOT_SYMBOLS == 22
    assert lay[4] == "pilot" and lay[-1] == "pilot"
    assert lay.count("data") * p.NCARRIERS == p.DATA_CELLS == 672
    assert lay.count("header") * p.NCARRIERS == p.HEADER_CELLS == 32
    # exactly 2 data symbols between pilots
    pilots = [i for i, k in enumerate(lay) if k == "pilot"]
    assert set(np.diff(pilots)) == {3}


def test_carriers_default():
    b = p.carrier_bins()
    assert len(b) == 16 and list(b) == list(range(52, 68))
    assert (b[-1] - b[0] + 1) * p.CARRIER_SPACING_HZ <= 500
    assert list(p.carrier_bins(1000.0)) == list(range(32, 48))


def test_carrier_gains():
    g = p.CARRIER_GAINS
    assert g.shape == (16,)
    assert np.isclose(np.mean(g ** 2), 1.0)
    assert np.isclose(20 * np.log10(g[0] / g[1]), -6.0) and g[0] == g[-1]
    assert np.allclose(g[1:-1], g[1])
    assert abs(g[0] - 0.526) < 1e-3 and abs(g[1] - 1.050) < 1e-3


def test_profiles():
    s = p.PROFILES["STANDARD"]
    assert s.info_bits_per_codeword == 336 and s.info_bytes_per_codeword == 42
    assert s.info_bits_per_frame == 672
    assert p.PROFILES["FAST"].info_bits_per_frame == 1008
    assert p.PROFILES["ROBUST"].info_bits_per_frame == 336
    for prof in p.PROFILES.values():
        assert prof.bits_per_cell * p.DATA_CELLS == prof.codewords_per_frame * p.LDPC_N
    for seq, n in ((p.PILOT_SEQ, 16), (p.REF_SEQ, 16), (p.SC_SEQ, 8)):
        assert set(map(abs, seq)) == {1} and len(seq) == n
    assert p.PROFILE_BY_ID[1] is s
