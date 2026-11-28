"""Receiver front end and frame synchronisation for HF_DSSTV.

Baseband conversion
    The real 8 kHz input is mixed down by exactly c * 25 Hz (c = the centre
    carrier bin, so the 16 carriers land on baseband bins -8 .. +7) and
    low-pass filtered by a linear-phase FIR (LP_TAPS taps, cutoff LP_CUTOFF_HZ,
    Kaiser beta 6: flat to ~+/-360 Hz, >= 60 dB down beyond ~540 Hz). The
    sample rate stays 8 kHz. Positions are kept in *input* sample numbers: the
    FIR group delay (LP_DELAY) is subtracted, so baseband sample a is the
    filtered input around input sample a. The mixer phase uses n mod NFFT, so
    the output depends only on the absolute sample number, never on how the
    input was chunked. Because the mixer phase is absolute while each symbol's
    phase is referenced to its own block, the demodulator multiplies the FFT
    of a window starting at s by exp(+j 2 pi c s / NFFT) (c * NSYM / NFFT is
    not an integer: without this consecutive symbols at 1500 Hz alternate in
    sign).

Timing metrics. Both are written for a candidate d = the FFT-window start of
block 0 (block start + 88 for the ideal window, see below) and are scaled to
0 <= metric <= 1:  |C|^2 / ((E1 + E2) / 2)^2 for a correlation C between two
stretches of energy E1, E2.

Schmidl-Cox (sc_metric)
    The preamble_sc symbol only uses even absolute bins, so its useful part
    (and the untapered part of its guard, block samples [RAMP, NSYM)) repeats
    with period L = NFFT / 2 = 160:
        P(d) = sum_{m<L} conj(r[d+m]) r[d+m+L].
    With one path the metric has a flat top for d in [RAMP, NSYM - 2L] =
    [72, 104] (block-relative); its centre 88 is the middle of the ISI-free
    FFT-window range. With a second path delayed by tau the flat top is
    [72 + tau, 104], whose centre is again the middle of the ISI-free range.

    Measured problem: the signal is only 400 Hz wide, so a 160-sample window
    has ~8 degrees of freedom and random data symbols push the SC metric to
    0.4-0.5 (even with no noise), while the preamble itself only reaches
    0.2-0.6 at 0 dB SNR. On its own the SC metric cannot find weak frames.

Pilot comb (pilot_metric) -- the detector
    Pilot rows 4, 7, ..., 67 are identical blocks (same cells, same cyclic
    extension), 3 symbols (PILOT_LAG = 1272 samples) apart. The detector sums
    the lag-PILOT_LAG correlation over the 21 pilot pairs:
        Q(d) = sum_{i<21} sum_{m<NFFT} conj(r[d + p_i + m]) r[d + p_i + PILOT_LAG + m],
        p_i = (4 + 3 i) NSYM.
    That is 21 x 320 samples of correlation (vs 160 for SC): pure noise or
    random data stays far below the threshold, and the flat top is the same
    [72 + tau, 104] range. The carrier offset only rotates Q (same for every
    pair). Because the comb is periodic the metric also peaks (lower: 20/21,
    19/21 of the pairs) at d +/- 3 and +/- 6 symbols; those aliases are
    resolved by the SC metric (only block 0 is the SC symbol) and, finally, by
    the header and LDPC checks.

    The former layout (pilot every 5th symbol, 58 symbols: pilots 4, 9, ...,
    57, 10 pairs at lag 5 symbols = 2120 samples) is still available for
    experiments through the pilot_spacing argument (comb(5)); the measurements
    quoted below (threshold, noise peaks) were made with it.

Coarse frequency offset
    angle(P) = 2 pi df L / fs, so df = angle(P) fs / (2 pi L) is only known
    modulo fs / L = 50 Hz (+/-25 Hz unambiguous; the controller's +/-80 Hz
    figure does not hold for a 160-sample repeat). The multiple of 50 Hz
    (= 2 bins, which maps even bins onto even bins) is resolved in ofdm_rx
    from the preamble_sc x preamble_ref product, then refined there with the
    SC -> REF phase advance and the pilots. Acquisition range +/-125 Hz.
"""
from __future__ import annotations

from functools import lru_cache

import numpy as np
from scipy.signal import firwin, lfilter

from hf_dsstv.modem.params import (
    CARRIER_SPACING_HZ, FS, NFFT, NSYM, PILOT_SPACING, symbol_layout,
)

L = NFFT // 2  # Schmidl-Cox half-symbol: 160 samples
LP_TAPS = 161
LP_DELAY = (LP_TAPS - 1) // 2
LP_CUTOFF_HZ = 450.0
_LP = firwin(LP_TAPS, LP_CUTOFF_HZ, window=("kaiser", 6.0), fs=FS)


@lru_cache(maxsize=None)
def comb(pilot_spacing: int = PILOT_SPACING) -> tuple[tuple[int, ...], int, int]:
    """(pair rows, lag in samples, span) of the pilot comb for a layout.

    Spacing 3 (default): pilots 4, 7, ..., 67, 21 pairs (rows 4 .. 64) at lag
    3 symbols, PAIR_ROWS / PILOT_LAG / PILOT_SPAN below. Spacing 5 (former
    layout, experiments): pilots 4, 9, ..., 57, 10 pairs (rows 4 .. 49) at lag
    5 symbols. The two combs do not see each other's frames: pilot rows are
    4 mod 5 in one layout and 1 mod 3 in the other, so a lag of 5 symbols never
    pairs two dense pilots and a lag of 3 never pairs two spacing-5 ones.
    """
    rows = [i for i, k in enumerate(symbol_layout(pilot_spacing)) if k == "pilot"]
    pairs = tuple(k for k in rows if k + pilot_spacing in rows)
    assert all(b - a == pilot_spacing for a, b in zip(pairs, pairs[1:]))
    return pairs, pilot_spacing * NSYM, (pairs[-1] + pilot_spacing) * NSYM + NFFT


def refine_span(pilot_spacing: int = PILOT_SPACING) -> int:
    """REFINE_SPAN for a layout: (number of comb pairs) x lag + NSYM."""
    pairs, lag, _ = comb(pilot_spacing)
    return len(pairs) * lag + NSYM


# Default (spacing 3) comb: 21 pairs, lag 1272 samples, span 28728 samples
# needed from d for pilot_metric.
PAIR_ROWS = list(comb()[0])  # 4, 7, ..., 64
PILOT_LAG = comb()[1]
PILOT_SPAN = comb()[2]
assert (len(PAIR_ROWS), PILOT_LAG, PILOT_SPAN) == (21, 3 * NSYM, 67 * NSYM + NFFT)

SMOOTH = 31  # moving-average length applied to the metrics before thresholding / peak search
# Detection threshold on the smoothed pilot metric. Measured: 60 s of white
# noise peaks at 0.026 (p99.99 0.025); random data away from the comb aliases
# stays near 1/160; frames give ~0.6 at 0 dB, ~0.17 at -6 dB, ~0.1-0.15 at
# -8 dB SNR (2500 Hz). 0.06 (vs 0.1) raised ROBUST at -8 dB from 37% to 57%.
# (Those figures are for the former 10-pair comb. The default 21-pair comb
# averages more: 60 s of white noise peaks at 0.0076, p99.99 0.0073, vs 0.020
# for the 10-pair comb on the same noise; the threshold is kept.)
PILOT_THRESHOLD = 0.06
# After a crossing, the peak is searched over this span: the crossing can be on
# any alias down to -(pairs - 1) x PILOT_LAG (e.g. a frame preceded by silence,
# where the energy-normalised metric of the aliases is ~1 as well), so the true
# position is within (pairs - 1) x PILOT_LAG after it: 21 x 1272 + 424 = 27136
# samples for the default comb (spacing 5: 10 x 2120 + 424 = 21624).
REFINE_SPAN = refine_span()
assert REFINE_SPAN == len(PAIR_ROWS) * PILOT_LAG + NSYM == 27136
TOP_FRACTION = 0.8  # positions within this fraction of the max form the flat top
ALIASES = (-2, -1, 0, 1, 2)  # candidate offsets in units of PILOT_LAG


def mixer_bin(center_hz: float) -> int:
    return int(round(center_hz / CARRIER_SPACING_HZ))


class Baseband:
    """Streaming real -> complex baseband converter (state carried across chunks)."""

    def __init__(self, center_hz: float):
        self.bin = mixer_bin(center_hz)
        self._zi = np.zeros(LP_TAPS - 1, dtype=np.complex128)
        self.n_in = 0  # input samples consumed so far

    def process(self, x: np.ndarray) -> np.ndarray:
        x = np.asarray(x, dtype=np.float64)
        n = (self.n_in + np.arange(len(x))) % NFFT
        lo = np.exp(-2j * np.pi * self.bin * n / NFFT)
        y, self._zi = lfilter(_LP, 1.0, x * lo, zi=self._zi)
        self.n_in += len(x)
        return y


def _ratio(c: np.ndarray, e1: np.ndarray, e2: np.ndarray) -> np.ndarray:
    den = (0.5 * (e1 + e2)) ** 2
    with np.errstate(invalid="ignore", divide="ignore"):
        m = np.where(den > 1e-30, (c.real ** 2 + c.imag ** 2) / den, 0.0)
    return np.clip(m, 0.0, 1.0)


def _sliding(x: np.ndarray, w: int) -> np.ndarray:
    cs = np.concatenate([[0], np.cumsum(x)])
    return cs[w:] - cs[:-w]


def sc_metric(r: np.ndarray, i0: int, n: int) -> tuple[np.ndarray, np.ndarray]:
    """Schmidl-Cox metric and P(d) for d = i0 .. i0 + n - 1 (indices into r).

    Needs r[i0 : i0 + n + 2L]. Sums are taken relative to i0, so the result
    depends only on the samples, not on where r starts.
    """
    seg = r[i0:i0 + n + 2 * L]
    if i0 < 0 or len(seg) < n + 2 * L:
        raise ValueError("not enough samples for sc_metric")
    p = _sliding(np.conj(seg[: n + L]) * seg[L:], L)[:n]
    e = _sliding(seg.real ** 2 + seg.imag ** 2, L)
    return _ratio(p, e[:n], e[L:L + n]), p


def pilot_metric(r: np.ndarray, i0: int, n: int,
                 pilot_spacing: int = PILOT_SPACING) -> tuple[np.ndarray, np.ndarray]:
    """Pilot-comb metric and Q(d) for d = i0 .. i0 + n - 1 (needs r[i0 : i0 + n + PILOT_SPAN]).

    pilot_spacing selects the comb (see comb); the default is the on-air one (3).
    """
    pair_rows, lag, _ = comb(pilot_spacing)
    lo = i0 + pair_rows[0] * NSYM
    span = (pair_rows[-1] - pair_rows[0]) * NSYM + n + NFFT
    seg = r[lo:lo + span + lag]
    if i0 < 0 or len(seg) < span + lag:
        raise ValueError("not enough samples for pilot_metric")
    s = _sliding(np.conj(seg[:span]) * seg[lag:], NFFT)
    e = _sliding(seg.real ** 2 + seg.imag ** 2, NFFT)
    q = np.zeros(n, dtype=np.complex128)
    e1 = np.zeros(n)
    e2 = np.zeros(n)
    for row in pair_rows:
        o = (row - pair_rows[0]) * NSYM
        q += s[o:o + n]
        e1 += e[o:o + n]
        e2 += e[o + lag:o + lag + n]
    return _ratio(q, e1, e2), q


def sparse_pilot_metric(r: np.ndarray, i0: int, n: int) -> tuple[np.ndarray, np.ndarray]:
    """pilot_metric for the former spacing-5 comb (experiments), same call shape."""
    return pilot_metric(r, i0, n, 5)


def dense_pilot_metric(r: np.ndarray, i0: int, n: int) -> tuple[np.ndarray, np.ndarray]:
    """pilot_metric for the dense (spacing 3, default) comb, same call shape."""
    return pilot_metric(r, i0, n, 3)


def pilot_metric_for(pilot_spacing: int):
    """The pilot-comb metric function for a layout (spacing 3: the default pilot_metric)."""
    if pilot_spacing == PILOT_SPACING:
        return pilot_metric
    if pilot_spacing == 5:
        return sparse_pilot_metric
    raise ValueError(f"no pilot comb for spacing {pilot_spacing}")


def smoothed(metric, r: np.ndarray, i0: int, n: int) -> tuple[np.ndarray, np.ndarray]:
    """SMOOTH-point moving average of metric (sc_metric / pilot_metric) for
    d = i0 .. i0 + n - 1, and the raw correlation. Positions before r[0]
    count as 0. Needs SMOOTH // 2 extra samples on each side."""
    h = SMOOTH // 2
    lo = i0 - h
    padl = max(0, -lo)
    m, c = metric(r, lo + padl, n + 2 * h - padl)
    if padl:
        m = np.concatenate([np.zeros(padl), m])
        c = np.concatenate([np.zeros(padl, dtype=c.dtype), c])
    return np.convolve(m, np.ones(SMOOTH) / SMOOTH, mode="valid"), c[h:h + n]


def flat_top_centre(m: np.ndarray) -> tuple[float, int, int]:
    """Weighted centre of the contiguous region >= TOP_FRACTION * max around argmax."""
    k = int(np.argmax(m))
    top = m >= TOP_FRACTION * m[k]
    lo = k
    while lo > 0 and top[lo - 1]:
        lo -= 1
    hi = k
    while hi < len(m) - 1 and top[hi + 1]:
        hi += 1
    idx = np.arange(lo, hi + 1)
    w = m[idx]
    return float(np.sum(idx * w) / np.sum(w)), lo, hi


def smooth_abs(c: np.ndarray) -> np.ndarray:
    """SMOOTH-point moving average of |c| (same length)."""
    return np.convolve(np.abs(c), np.ones(SMOOTH) / SMOOTH, mode="same")


def q_at(r: np.ndarray, centre: float, pilot_spacing: int = PILOT_SPACING) -> float:
    """Mean raw pilot-comb |Q| over centre +/- SMOOTH//2 (not energy-normalised)."""
    h = SMOOTH // 2
    _, q = pilot_metric(r, int(round(centre)) - h, SMOOTH, pilot_spacing)
    return float(np.mean(np.abs(q)))


def sc_at(r: np.ndarray, centre: float) -> tuple[float, complex]:
    """Smoothed SC metric at a candidate and P summed over centre +/- 16."""
    c = int(round(centre))
    m, p = smoothed(sc_metric, r, c - 16, 33)
    return float(m[16]), complex(np.sum(p))


def frac_cfo_hz(p: complex, mix_bin: int) -> float:
    """Carrier offset modulo 50 Hz from the Schmidl-Cox correlation phase.

    The mixer advances by pi * mix_bin over L samples, so P is first rotated
    back by (-1)**mix_bin.
    """
    if mix_bin % 2:
        p = -p
    return float(np.angle(p) * FS / (2 * np.pi * L))
