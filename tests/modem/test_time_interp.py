"""Time interpolation of the channel estimate (ofdm_rx.TIME_INTERP, stage 3 Task 4b step 6).

The default ("linear", TIME_INTERP_VAR "off") must stay bit-identical to the
receiver before the switch was added: the golden hashes below were captured
from it (and checked against a copy of the old demodulate). The other methods
must decode a clean frame on both layouts, and on a 1 Hz fading frame at high
SNR the Wiener estimate must be closer to the true channel than linear.
"""
import hashlib

import numpy as np
import pytest

import hf_dsstv.modem.frames as frames
from hf_dsstv.link.frame_header import FrameClass
from hf_dsstv.modem import ofdm_rx
from hf_dsstv.modem.frames import FrameReceiver, build_frame, frame_coded_bits
from hf_dsstv.modem.mapping import map_bits
from hf_dsstv.modem.params import NCARRIERS, PROFILES, with_pilot_spacing
from hf_dsstv.sim.channel import simulate

METHODS = [("linear", "off"), ("cubic", "off"), ("wiener", "off"), ("wiener", "add"),
           ("wiener", "model"), ("cubic", "model"), ("linear", "model")]

# sha256 of the llr + cells bytes of every non-None demodulate result (HYPER,
# payload seed 7, 'poor' 15 dB, channel seed 5), from the pre-switch receiver
_GOLDEN = {
    5: "43c5b8cac045d34fb5b6b7bec1d647fc02791d2c0547fcd8f8181839f540f86a",
    3: "8b0fc13fcb06ac5c3b1db1c81714a2f1cc4cb5765928c6d52da3f2baa09189cf",
}


def _frame(prof, seed, pad=4000):
    rng = np.random.default_rng(seed)
    pl = [bytes(rng.integers(0, 256, prof.info_bytes_per_codeword, dtype=np.uint8))
          for _ in range(prof.codewords_per_frame)]
    z = np.zeros(pad, np.float32)
    return pl, np.concatenate([z, build_frame(prof, FrameClass.DATA, pl), z])


def _spy(monkeypatch):
    """Record every non-None RxResult that demodulate returns."""
    got = []
    orig = ofdm_rx.demodulate

    def spy(*a, **k):
        r = orig(*a, **k)
        if r is not None:
            got.append(r)
        return r

    monkeypatch.setattr(frames, "demodulate", spy)
    return got


def test_switch_defaults():
    assert ofdm_rx.TIME_INTERP == "linear"
    assert ofdm_rx.TIME_INTERP_VAR == "off"


@pytest.mark.parametrize("spacing", [5, 3])
def test_default_bit_identical(monkeypatch, spacing):
    prof = with_pilot_spacing(PROFILES["HYPER"], spacing)
    pl, x = _frame(prof, 7)
    got = _spy(monkeypatch)
    rx = FrameReceiver(1500.0, pilot_spacing=spacing)
    out = rx.feed(simulate(x, 15.0, "poor", seed=5)) + rx.flush()
    assert len(out) == 1 and out[0].payloads == pl
    h = hashlib.sha256(b"".join(r.llr.tobytes() + r.cells.tobytes() for r in got)).hexdigest()
    assert h == _GOLDEN[spacing]


@pytest.mark.parametrize("spacing", [5, 3])
@pytest.mark.parametrize("method, var", METHODS)
def test_clean_awgn_decodes(monkeypatch, method, var, spacing):
    monkeypatch.setattr(ofdm_rx, "TIME_INTERP", method)
    monkeypatch.setattr(ofdm_rx, "TIME_INTERP_VAR", var)
    for name in ["ROBUST", "QAM32"]:
        prof = with_pilot_spacing(PROFILES[name], spacing)
        pl, x = _frame(prof, 11)
        rx = FrameReceiver(1500.0, pilot_spacing=spacing)
        out = rx.feed(simulate(x, 25.0, seed=3)) + rx.flush()
        assert len(out) == 1 and out[0].payloads == pl


def test_unknown_method(monkeypatch):
    monkeypatch.setattr(ofdm_rx, "TIME_INTERP", "sinc")
    prof = PROFILES["FAST"]
    _, x = _frame(prof, 1)
    rx = FrameReceiver(1500.0)
    with pytest.raises(ValueError):
        rx.feed(simulate(x, 25.0, seed=1)) + rx.flush()


def test_weights_interpolate_known_rows():
    """Linear / cubic pass through the known rows; all three follow a slow rotation.

    The Wiener error variance is small on the known rows, larger on average in
    between.
    """
    for spacing in (5, 3):
        R = ofdm_rx._rows(spacing)
        gam = np.full(NCARRIERS, 1e-4)
        slow = np.exp(2j * np.pi * 0.3 * R.sym * ofdm_rx._TSYM)
        for m in ("linear", "cubic", "wiener"):
            w = ofdm_rx._time_weights(m, R, 1.0, gam)
            assert w.shape == (NCARRIERS, len(R.sym), len(R.known))
            if m != "wiener":
                assert np.allclose(w[:, R.known, :], np.eye(len(R.known))[None], atol=1e-9)
            tol = 0.05 if m == "linear" else 0.01
            assert np.max(np.abs(w[0, 1:] @ slow[R.known] - slow[1:])) < tol
        p, n = np.ones(NCARRIERS), gam.copy()
        e = ofdm_rx._interp_error(ofdm_rx._time_weights("wiener", R, 1.5, gam), R, 1.5, p, n)
        assert e.shape == (len(R.sym), NCARRIERS)
        assert np.all(e[R.known] < 1e-3) and np.all(e[R.data] < 0.05)
        if spacing == 5:  # at spacing 3 a 1.5 Hz channel is oversampled: ~flat
            assert e[R.data].mean() > 3 * e[R.known].mean()


def test_doppler_estimate():
    """The per-frame spread estimate follows a synthetic Gaussian-Doppler channel."""
    from hf_dsstv.sim.channel import _fading_tap
    R = ofdm_rx._rows(5)
    est = {}
    for fd in (0.25, 1.0, 1.5):
        vals = []
        for seed in range(20):
            rng = np.random.default_rng(seed)
            t = R.known * ofdm_rx.NSYM  # in samples at 8 kHz
            h = np.stack([_fading_tap(int(t[-1]) + 1, fd, 8000, rng)[t] for _ in range(NCARRIERS)], axis=1)
            vals.append(ofdm_rx._doppler_model(h, 1e-6, R, 5)[0])
        est[fd] = float(np.median(vals))
    assert est[0.25] < 0.5 and 0.7 < est[1.0] < 1.3 and 1.1 < est[1.5] < 1.9


def test_wiener_reduces_mse_1hz(monkeypatch):
    """Channel-estimate MSE on the data cells, 'poor' (1 Hz) channel at 30 dB.

    The true channel comes from the same channel seed at 90 dB (the fading taps
    are drawn before the noise, so the realisation is the same): raw cell =
    equalised cell x the h it was equalised with, divided by the sent symbol.
    One complex scale is fitted between the two runs (their timing / offset
    estimates differ by a hair).
    """
    cap = {}
    orig = ofdm_rx._doppler_model

    def dm(hs, nb, R, sp):
        out = orig(hs, nb, R, sp)
        cap.update(hs=hs.copy(), R=R, fd=out[0], gam=out[2] / out[1])
        return out

    monkeypatch.setattr(ofdm_rx, "_doppler_model", dm)
    monkeypatch.setattr(ofdm_rx, "TIME_INTERP", "wiener")
    prof = PROFILES["FAST"]  # QPSK: unit-amplitude cells
    mse = {"linear": [], "wiener": []}
    for i in range(4):
        pl, x = _frame(prof, 1000 + i)

        def run(snr):
            rx = FrameReceiver(1500.0)
            out = rx.feed(simulate(x, snr, "poor", seed=1000 + i)) + rx.flush()
            assert len(out) == 1 and out[0].payloads == pl
            return out[0]

        ref = run(90.0)
        R = cap["R"]
        hw = np.einsum("jsk,kj->sj", ofdm_rx._time_weights("wiener", R, cap["fd"], cap["gam"]), cap["hs"])
        sent = map_bits(frame_coded_bits(prof, pl), prof.bits_per_cell).reshape(len(R.data), NCARRIERS)
        htrue = ref.cells.reshape(sent.shape) * hw[R.data] / sent
        run(30.0)
        for m in mse:
            hm = np.einsum("jsk,kj->sj", ofdm_rx._time_weights(m, R, cap["fd"], cap["gam"]),
                           cap["hs"])[R.data]
            a = np.vdot(hm, htrue) / np.vdot(hm, hm)
            mse[m].append(np.mean(np.abs(a * hm - htrue) ** 2) / np.mean(np.abs(htrue) ** 2))
    assert np.mean(mse["wiener"]) < 0.6 * np.mean(mse["linear"])
