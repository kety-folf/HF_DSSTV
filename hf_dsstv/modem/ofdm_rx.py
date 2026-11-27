"""OFDM frame demodulator for HF_DSSTV.

Input: complex baseband (see sync.Baseband), a detected block-0 FFT-window
start (the centre of the pilot-comb flat top, see sync) and the Schmidl-Cox
correlation P summed around it. Output: header, per-bit LLRs (in transmitted
order, i.e. still interleaved and whitened), SNR and carrier offset.

Every window FFT is multiplied by exp(+j 2 pi c s / NFFT) for its start s
(absolute mixer phase, see sync) and by the per-bin ramp of its fractional
start.

Steps
 1. Carrier offset. df_frac = angle(P) fs / (2 pi 160) (modulo 50 Hz). The
    multiple of 50 Hz (2 bins) is chosen from m in -2..2 by maximising
    |sum_j conj(Y_sc[j + 2m]) Y_ref[j + 2m] SC_j REF_j| over the 8 even
    carriers: the channel cancels in the product of the two adjacent symbols,
    so only the right shift adds coherently. Acquisition range +/-125 Hz.
    With the shift removed, the phase of that product (SC -> REF advance over
    one symbol, +/-9.4 Hz unambiguous) refines df_frac, whose own error can
    reach several Hz at 0 dB.
 2. Timing and sample-clock drift. All 58 windows are FFT'd at
    start_k = centre + k NSYM. For the REF row and each of the 12 pilot rows,
    the phase slope across carriers gives the delay of the channel centroid
    relative to the window (mean slope of the phase-aligned row average plus
    a per-row least-squares line, see _delays); a power-weighted straight-line
    fit delta(k) = a + b k
    gives the timing offset (a) and the clock drift (b = eps NSYM, clamped to
    +/-MAX_PPM). The windows are moved to start_k + delta(k) - EARLY (EARLY =
    16 samples ahead of the channel centroid = the middle of the ISI-free
    range for a single path; for two paths tau apart it is again the middle,
    [72 + tau, 104]) and re-FFT'd; the fractional part of each start is
    applied as a per-bin phase ramp. Two passes. This is the brief's
    "resampling the frame according to the phase slope across pilots" done per
    symbol (a +/-100 ppm clock moves the last symbol by +/-2.5 samples).
 3. Residual carrier offset / common phase: the phase advance between
    consecutive known rows (REF -> pilot 4 first, +/-3.1 Hz, then all pairs
    relative to it) gives a weighted residual offset, which is removed per
    symbol and added to the reported offset.
 4. Channel estimate: H_r = Y_r / sequence on the 13 known rows (REF +
    pilots); divided by CARRIER_GAINS and de-rotated by the mean phase slope,
    smoothed across frequency with a 3-tap mean (3-point linear fit at the two
    band edges), then linearly interpolated in time to every symbol.
 5. Noise: per carrier, from the residual of each interior known row against
    the linear interpolation of its two neighbours (variance scaled by
    1 + w1^2 + w2^2), shrunk halfway to the all-carrier mean. It is the noise
    in the received-bin domain, so the per-cell variance after equalisation is
    sigma_b^2 / |H|^2 -- outer carriers (6 dB down) and faded cells get
    proportionally smaller LLRs.
 6. Header (rows 2, 3): maximum-ratio combined Re(Y conj(H)) / mean|H|^2
    (unit signal amplitude on average; equal to Re(Y / H) for a flat channel,
    but cells in a fade are down-weighted instead of having their noise
    blown up) passed to decode_header (frame dropped on None). Candidates that pass by chance are then rejected
    by three checks: amplitude-normalised header correlation >= HDR_NORM_MIN,
    mean pilot-row coherence >= COHERENCE_MIN, SNR >= MIN_SNR_DB. Then data
    cells -> demap_llr with per-cell noise variance (non-finite LLRs -> 0,
    magnitudes clipped to LLR_CLIP).
 7. SNR (2500 Hz) = sum over carriers of pilot power (noise removed) over
    100 bins x mean per-bin noise (bins are 25 Hz).
"""
from __future__ import annotations

from dataclasses import dataclass

import numpy as np

from hf_dsstv.link.frame_header import FrameClass, decode_header
from hf_dsstv.modem.mapping import demap_llr
from hf_dsstv.modem.params import (
    CARRIER_GAINS, FRAME_SYMBOLS, FS, NCARRIERS, NCP, NFFT, NSYM, PILOT_SEQ,
    PROFILE_BY_ID, REF_SEQ, SC_SEQ, Profile, carrier_bins, symbol_layout,
)
from hf_dsstv.modem.sync import frac_cfo_hz, mixer_bin

EARLY = 16  # FFT window advance relative to the channel centroid (samples)
MAX_PPM = 250.0
INT_CFO_STEPS = range(-2, 3)  # multiples of 50 Hz
COHERENCE_MIN = 0.45
# Normalised header correlation: a true header with per-cell noise sigma gives
# ~1/sqrt(1 + sigma^2) (0.78 at sigma = 0.8, i.e. about -6 dB in 2500 Hz);
# the best of 16 rows on random cells exceeds 0.5 with probability ~4%.
HDR_NORM_MIN = 0.5
# Below this the pilots say there is no usable signal (decoding needs > -10 dB
# even for ROBUST); it rejects e.g. pilot leakage from a strong signal on
# another centre frequency, which is coherent but has no in-band power.
MIN_SNR_DB = -15.0
LLR_CLIP = 1e6

_LAYOUT = symbol_layout()
_KNOWN = np.array([1] + [i for i, k in enumerate(_LAYOUT) if k == "pilot"])  # REF + 12 pilots
_KNOWN_SEQ = np.vstack([REF_SEQ] + [PILOT_SEQ] * (len(_KNOWN) - 1))
_HDR = np.array([i for i, k in enumerate(_LAYOUT) if k == "header"])
_DATA = np.array([i for i, k in enumerate(_LAYOUT) if k == "data"])
_BB = np.arange(-NCARRIERS // 2, NCARRIERS // 2)  # baseband bins of the carriers
_BB_IDX = _BB % NFFT
_SIGNED = np.fft.fftfreq(NFFT, 1.0 / NFFT)  # signed bin numbers of the FFT outputs
_G = np.asarray(CARRIER_GAINS)
_SYM = np.arange(FRAME_SYMBOLS)
_JC = np.arange(NCARRIERS)

# 3-tap frequency smoother; band edges use the 3-point least-squares line.
_S = np.zeros((NCARRIERS, NCARRIERS))
for _j in range(1, NCARRIERS - 1):
    _S[_j, _j - 1:_j + 2] = 1.0 / 3
_S[0, :3] = [5 / 6, 1 / 3, -1 / 6]
_S[-1, -3:] = [-1 / 6, 1 / 3, 5 / 6]

# interior-row neighbour weights for the noise estimate
_kp, _kc, _kn = _KNOWN[:-2], _KNOWN[1:-1], _KNOWN[2:]
_W1 = (_kn - _kc) / (_kn - _kp)  # weight of the previous row
_W2 = 1.0 - _W1
_NOISE_SCALE = 1.0 + _W1 ** 2 + _W2 ** 2


@dataclass
class RxResult:
    profile: Profile
    frame_class: FrameClass
    llr: np.ndarray  # coded-bit LLRs in transmitted (interleaved, whitened) order
    snr_db: float
    freq_offset_hz: float
    start: float  # index (into the input array) of the block-0 start
    coherence: float
    drift_ppm: float
    cells: np.ndarray | None = None  # equalised data cells (unit amplitude), for the constellation view


def _fft_rows(r: np.ndarray, starts: np.ndarray, cfo_hz: float, t_ref: float,
              mix_bin: int, r0: int = 0) -> np.ndarray | None:
    """FFT of the NFFT-sample windows starting at (fractional) r indices `starts`.

    Removes the carrier offset (phase referenced to t_ref), the absolute mixer
    phase exp(-j 2 pi c n / NFFT) at the window start (r index i is input
    sample r0 + i) and the fractional part of the start (per-bin phase ramp).
    """
    n0 = np.round(starts).astype(np.int64)
    if n0.min() < 0 or n0.max() + NFFT > len(r):
        return None
    frac = starts - n0
    idx = n0[:, None] + np.arange(NFFT)
    rot = np.exp(-2j * np.pi * cfo_hz * (idx - t_ref) / FS)
    y = np.fft.fft(r[idx] * rot, axis=1)
    lo = np.exp(2j * np.pi * ((mix_bin * ((n0 + r0) % NFFT)) % NFFT) / NFFT)
    y *= (lo * np.exp(2j * np.pi * mix_bin * frac / NFFT))[:, None]
    y *= np.exp(2j * np.pi * _SIGNED[None, :] * frac[:, None] / NFFT)
    return y


def _int_cfo(y01: np.ndarray, center_hz: float, steps=INT_CFO_STEPS) -> tuple[int, complex]:
    """Best multiple m of 50 Hz and the SC x REF product phasor at that shift."""
    even = carrier_bins(center_hz) % 2 == 0
    sign = SC_SEQ * REF_SEQ[even]
    best, best_m, best_z = -1.0, 0, 0j
    for m in steps:
        b = (_BB[even] + 2 * m) % NFFT
        z = complex(np.sum(np.conj(y01[0, b]) * y01[1, b] * sign))
        if abs(z) > best:
            best, best_m, best_z = abs(z), m, z
    return best_m, best_z


def _pair_cfo(z: np.ndarray, dt: np.ndarray) -> float:
    """Weighted carrier offset from phasors z advancing over dt seconds.

    The first pair (REF -> first pilot, 3 symbols, +/-3.1 Hz unambiguous)
    gives a coarse value; the remaining phases are then measured relative to
    it, so the 5-symbol pairs (+/-1.9 Hz) do not wrap.
    """
    f0 = np.angle(z[0]) / (2 * np.pi * dt[0])
    res = np.angle(z * np.exp(-2j * np.pi * f0 * dt)) / (2 * np.pi * dt)
    w = np.abs(z)
    return float(f0 + np.sum(w * res) / np.sum(w))


def _delays(hn: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Per-row delay (samples the window is early w.r.t. the channel centroid).

    The mean delay comes from the phase slope of the phase-aligned average of
    all rows (high SNR). Each row's deviation from it is a weighted
    least-squares line through the phases of row x conj(average) -- these are
    small, so they do not wrap, and the fit is ~7x less noisy than an
    adjacent-carrier phase difference on a single row.
    """
    c = np.sum(hn * np.conj(hn[np.argmax(np.sum(np.abs(hn) ** 2, axis=1))]), axis=1)
    hbar = np.sum(hn * (np.conj(c) / np.maximum(np.abs(c), 1e-300))[:, None], axis=0)
    mean_delay = -np.angle(np.sum(hbar[1:] * np.conj(hbar[:-1]))) * NFFT / (2 * np.pi)
    d = hn * np.conj(hbar)[None, :]
    d = d * np.exp(-1j * np.angle(np.sum(d, axis=1)))[:, None]
    phi = np.angle(d)
    w = np.abs(d) + 1e-300
    jm = np.sum(w * _JC, axis=1, keepdims=True) / np.sum(w, axis=1, keepdims=True)
    beta = np.sum(w * (_JC - jm) * phi, axis=1) / np.sum(w * (_JC - jm) ** 2, axis=1)
    return mean_delay - beta * NFFT / (2 * np.pi), np.sum(np.abs(hn) ** 2, axis=1)


def demodulate(r: np.ndarray, centre: float, p_sc: complex,
               center_hz: float = 1500.0, r0: int = 0) -> RxResult | None:
    """Demodulate the frame whose Schmidl-Cox flat-top centre is r index `centre`."""
    c = mixer_bin(center_hz)
    cfo = frac_cfo_hz(p_sc, c)
    y = _fft_rows(r, np.array([centre, centre + NSYM]), cfo, centre, c, r0)
    if y is None:
        return None
    m, _ = _int_cfo(y, center_hz)
    cfo += 50.0 * m
    # SC -> REF phase advance over one symbol (+/-9.4 Hz) refines the SC estimate
    y = _fft_rows(r, np.array([centre, centre + NSYM]), cfo, centre, c, r0)
    _, z01 = _int_cfo(y, center_hz, steps=(0,))
    cfo += np.angle(z01) * FS / (2 * np.pi * NSYM)

    starts = centre + _SYM * float(NSYM)
    drift = 0.0
    for _ in range(2):
        y = _fft_rows(r, starts, cfo, centre, c, r0)
        if y is None:
            return None
        hn = y[:, _BB_IDX][_KNOWN] / (_KNOWN_SEQ * _G)
        d, w = _delays(hn)
        if not np.all(np.isfinite(d)) or np.sum(w) <= 0:
            return None
        sw = np.sqrt(w + 1e-300)
        b, a = np.polyfit(_KNOWN.astype(float), d, 1, w=sw)
        lim = MAX_PPM * 1e-6 * NSYM
        if abs(b) > lim:  # implausible drift: keep the clamp, refit the offset
            b = float(np.clip(b, -lim, lim))
            a = float(np.sum(w * (d - b * _KNOWN)) / np.sum(w))
        starts = starts + a + b * _SYM - EARLY
        drift += b / NSYM * 1e6
    y = _fft_rows(r, starts, cfo, centre, c, r0)
    if y is None:
        return None
    cells = y[:, _BB_IDX]

    # residual carrier offset from the phase advance between known rows
    hn = cells[_KNOWN] / (_KNOWN_SEQ * _G)
    z = np.sum(hn[1:] * np.conj(hn[:-1]), axis=1)
    dt = np.diff(_KNOWN) * NSYM / FS
    if np.sum(np.abs(z)) <= 0:
        return None
    dfr = _pair_cfo(z, dt)
    cells = cells * np.exp(-2j * np.pi * dfr * _SYM * NSYM / FS)[:, None]
    cfo += dfr

    # channel estimate
    hraw = cells[_KNOWN] / _KNOWN_SEQ  # includes CARRIER_GAINS
    hn = hraw / _G
    slope = np.angle(np.sum(hn[:, 1:] * np.conj(hn[:, :-1])))
    ramp = np.exp(-1j * slope * _JC)
    hs = ((hn * ramp) @ _S.T) / ramp * _G
    h = np.empty((FRAME_SYMBOLS, NCARRIERS), dtype=np.complex128)
    for j in range(NCARRIERS):
        h[:, j] = (np.interp(_SYM, _KNOWN, hs[:, j].real)
                   + 1j * np.interp(_SYM, _KNOWN, hs[:, j].imag))

    # per-carrier noise (received-bin domain)
    resid = hraw[1:-1] - (_W1[:, None] * hraw[:-2] + _W2[:, None] * hraw[2:])
    var_b = np.mean(np.abs(resid) ** 2 / _NOISE_SCALE[:, None], axis=0)
    p_b = np.mean(np.abs(hraw) ** 2, axis=0)
    floor = 1e-12 * float(np.mean(p_b)) + 1e-300
    sig2 = np.maximum(0.5 * var_b + 0.5 * np.mean(var_b), floor)
    s_tot = float(np.sum(np.maximum(p_b - var_b, 0.0)))
    n_2500 = 100.0 * max(float(np.mean(var_b)), floor)
    snr_db = 10 * np.log10(max(s_tot, 1e-30) / n_2500)

    with np.errstate(divide="ignore", invalid="ignore"):
        eq = cells / h
        var = sig2[None, :] / np.abs(h) ** 2

    # Header soft values: maximum-ratio combined Re(Y conj(H)) scaled by the
    # mean |H|^2 of the header cells, i.e. unit signal amplitude on average
    # (exactly Re(Y / H) when |H| is flat). Plain Y / H would blow up the noise
    # of cells in a fade and let them dominate the correlation.
    hh = h[_HDR].reshape(-1)
    ph = float(np.mean(np.abs(hh) ** 2))
    if not (np.isfinite(ph) and ph > 0):
        return None
    soft = (cells[_HDR].reshape(-1) * np.conj(hh)).real / ph
    if not np.all(np.isfinite(soft)):
        return None
    hdr = decode_header(soft)
    if hdr is None:
        return None
    # decode_header assumes unit amplitude; garbage (mis-timed) cells are often
    # large and pass its unnormalised threshold, so also require the
    # amplitude-normalised correlation corr / (sqrt(32) ||soft||) to be high.
    norm = float(np.linalg.norm(soft))
    if not (norm > 0 and hdr[2] * np.sqrt(len(soft)) / norm >= HDR_NORM_MIN):
        return None
    profile = PROFILE_BY_ID[hdr[0]]

    num = np.abs(np.sum(hraw[1:] * np.conj(hraw[:-1]), axis=1))
    den = np.sqrt(np.sum(np.abs(hraw[1:]) ** 2, axis=1) * np.sum(np.abs(hraw[:-1]) ** 2, axis=1))
    coherence = float(np.mean(num / np.maximum(den, 1e-300)))
    if not coherence >= COHERENCE_MIN or not snr_db >= MIN_SNR_DB:
        return None

    zd = eq[_DATA].reshape(-1)
    vd = var[_DATA].reshape(-1)
    with np.errstate(divide="ignore", invalid="ignore", over="ignore"):
        llr = demap_llr(zd, vd, profile.bits_per_cell)
    llr = np.clip(np.nan_to_num(llr, nan=0.0, posinf=LLR_CLIP, neginf=-LLR_CLIP), -LLR_CLIP, LLR_CLIP)
    if not (np.isfinite(snr_db) and np.isfinite(cfo)):
        return None
    return RxResult(profile, hdr[1], llr, float(snr_db), float(cfo),
                    float(starts[0] - (NCP - EARLY)), coherence, float(drift), cells=zd)
