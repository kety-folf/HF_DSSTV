from hf_dsstv.modem import params as p


def test_derived_timing():
    assert p.NSYM == p.NFFT + p.NCP == 304
    assert p.NSYM / p.FS == 0.038
    assert p.FS / p.NFFT == p.CARRIER_SPACING_HZ


def test_layout():
    lay = p.symbol_layout()
    assert len(lay) == p.FRAME_SYMBOLS == 61
    assert lay[:4] == ["preamble_sc", "preamble_ref", "header", "header"]
    assert lay.count("data") == 48 and lay.count("pilot") == 9
    assert lay[4] == "pilot" and lay[-1] == "pilot"
    assert lay.count("data") * p.NCARRIERS == p.DATA_CELLS


def test_carriers_default():
    b = p.carrier_bins()
    assert len(b) == 14 and list(b) == list(range(41, 55))
    assert (b[-1] - b[0] + 1) * p.CARRIER_SPACING_HZ <= 500


def test_profiles():
    s = p.PROFILES["STANDARD"]
    assert s.info_bits_per_codeword == 336 and s.info_bytes_per_codeword == 42
    assert s.info_bits_per_frame == 672
    assert p.PROFILES["FAST"].info_bits_per_frame == 1008
    assert p.PROFILES["ROBUST"].info_bits_per_frame == 336
    for prof in p.PROFILES.values():
        assert prof.bits_per_cell * p.DATA_CELLS == prof.codewords_per_frame * p.LDPC_N
    assert set(map(abs, p.PILOT_SEQ)) == {1} and len(p.PILOT_SEQ) == 14
    assert p.PROFILE_BY_ID[1] is s
