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
 2. Timing and sample-clock drift. All 68 windows are FFT'd at
    start_k = centre + k NSYM. For the REF row and each of the 22 pilot rows,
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
 4. Channel estimate: H_r = Y_r / sequence on the 23 known rows (REF +
    pilots); divided by CARRIER_GAINS and de-rotated by the mean phase slope,
    smoothed across frequency with a 3-tap mean (3-point linear fit at the two
    band edges), then linearly interpolated in time to every symbol
    (TIME_INTERP selects a cubic spline or a per-frame Wiener interpolator
    instead, and TIME_INTERP_VAR adds the interpolation error variance to the
    LLR noise; experiment only, see _doppler_model and _time_weights).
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
    With PHASE_TRACKING the equalised data cells are first de-rotated by the
    residual common phase of _cpe_correction (known-row common phase,
    interpolated linearly in symbol index, minus the common phase already in
    the interpolated channel estimate).
    With DD_PHASE each data symbol is then de-rotated by its own
    decision-directed common phase (_dd_phase: nearest-point decisions,
    reliable cells only, weighted by boundary distance / noise variance).
 7. SNR (2500 Hz) = sum over carriers of pilot power (noise removed) over
    100 bins x mean per-bin noise (bins are 25 Hz).

Frame layout: the row counts above are those of the default (on-air) layout,
a pilot every 3rd symbol (68 symbols, REF + 22 pilots, see
params.symbol_layout; the stage 3 Task 4b step 5 dense-pilot experiment,
made the protocol default, docs/perf/dense_default.md). demodulate(...,
pilot_spacing=5) runs the same steps on the former 58-symbol layout (REF +
12 pilots 5 symbols apart), for experiments and comparisons only.
"""
from __future__ import annotations

from dataclasses import dataclass
from functools import lru_cache

import numpy as np

from hf_dsstv.link.frame_header import FrameClass, decode_header
from hf_dsstv.modem.mapping import demap_llr, map_bits
from hf_dsstv.modem.params import (
    CARRIER_GAINS, FRAME_SYMBOLS, FS, NCARRIERS, NCP, NFFT, NSYM, PILOT_SEQ, PILOT_SPACING,
    PROFILE_BY_ID, REF_SEQ, SC_SEQ, Profile, carrier_bins, symbol_layout, with_pilot_spacing,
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
# Residual common-phase tracking inside a frame (stage 3 Task 4b step 2), see
# _cpe_correction. Read at call time, so tests can switch it.
PHASE_TRACKING = False
# Decision-directed common-phase correction per data symbol (stage 3 Task 4b
# step 3), see _dd_phase. Read at call time, so tests can switch it.
DD_PHASE = False
# A cell is used for the estimate only if its first decision is at least this
# fraction of half the minimum point distance away from the nearest decision
# boundary, and a symbol is corrected only if at least DD_MIN_CELLS cells pass.
DD_GATE = 0.5
DD_MIN_CELLS = 4
# Time interpolation of the known-row channel estimate (stage 3 Task 4b step 6,
# docs/perf/time_interp.md): "linear" (np.interp, on air), "cubic" (not-a-knot
# cubic spline through the known rows) or "wiener" (per-carrier MMSE with a
# Gaussian Doppler model fitted per frame, see _doppler_model). Read at call
# time, so tests can switch it.
TIME_INTERP = "linear"
# Per-cell LLR noise variance: "off" = sig2 / |H|^2 (on air); "add" = (sig2 +
# interpolation error variance) / |H|^2; "model" = (model noise + error
# variance) / |H|^2. The error variance comes from the fitted Doppler model for
# whichever TIME_INTERP is used. Read at call time.
TIME_INTERP_VAR = "off"
DOPPLER_MIN_HZ, DOPPLER_MAX_HZ = 0.05, 2.5  # clamp of the per-frame spread estimate
DOPPLER_MARGIN = 1.0  # design the Wiener filter for this times the estimated spread
GUARD_HZ = 330.0  # noise bins must lie inside the flat part of sync's baseband low-pass

@dataclass(frozen=True)
class _Rows:
    """Row indices of one frame layout (params.symbol_layout(pilot_spacing))."""
    known: np.ndarray  # REF + pilots
    known_seq: np.ndarray
    hdr: np.ndarray
    data: np.ndarray
    sym: np.ndarray
    w1: np.ndarray  # interior known-row neighbour weights for the noise estimate
    w2: np.ndarray
    noise_scale: np.ndarray


@lru_cache(maxsize=None)
def _rows(pilot_spacing: int = PILOT_SPACING) -> _Rows:
    lay = symbol_layout(pilot_spacing)
    known = np.array([1] + [i for i, k in enumerate(lay) if k == "pilot"])
    kp, kc, kn = known[:-2], known[1:-1], known[2:]
    w1 = (kn - kc) / (kn - kp)  # weight of the previous row
    w2 = 1.0 - w1
    return _Rows(
        known=known,
        known_seq=np.vstack([REF_SEQ] + [PILOT_SEQ] * (len(known) - 1)),
        hdr=np.array([i for i, k in enumerate(lay) if k == "header"]),
        data=np.array([i for i, k in enumerate(lay) if k == "data"]),
        sym=np.arange(len(lay)),
        w1=w1, w2=w2, noise_scale=1.0 + w1 ** 2 + w2 ** 2,
    )


_LAYOUT = symbol_layout()
_R0 = _rows(PILOT_SPACING)  # default (on-air) layout
_KNOWN = _R0.known  # REF + 22 pilots
_KNOWN_SEQ = _R0.known_seq
_HDR = _R0.hdr
_DATA = _R0.data
_BB = np.arange(-NCARRIERS // 2, NCARRIERS // 2)  # baseband bins of the carriers
_BB_IDX = _BB % NFFT
_SIGNED = np.fft.fftfreq(NFFT, 1.0 / NFFT)  # signed bin numbers of the FFT outputs
_G = np.asarray(CARRIER_GAINS)
_SYM = _R0.sym
assert len(_SYM) == FRAME_SYMBOLS and len(_KNOWN) == 23
_JC = np.arange(NCARRIERS)

# 3-tap frequency smoother; band edges use the 3-point least-squares line.
_S = np.zeros((NCARRIERS, NCARRIERS))
for _j in range(1, NCARRIERS - 1):
    _S[_j, _j - 1:_j + 2] = 1.0 / 3
_S[0, :3] = [5 / 6, 1 / 3, -1 / 6]
_S[-1, -3:] = [-1 / 6, 1 / 3, 5 / 6]

# interior-row neighbour weights for the noise estimate
_W1 = _R0.w1
_W2 = _R0.w2
_NOISE_SCALE = _R0.noise_scale
# received-bin noise -> noise of the frequency-smoothed estimate hs, per carrier
_GS = np.sum(_S ** 2 * (_G[:, None] / _G[None, :]) ** 2, axis=1)
_TSYM = NSYM / FS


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
    it, so the 3-symbol pairs (+/-3.1 Hz; 5-symbol pairs of the former layout:
    +/-1.9 Hz) do not wrap.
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


def _cpe_correction(cells: np.ndarray, h: np.ndarray, rows: _Rows = _R0) -> np.ndarray:
    """Per-symbol residual common phase (rad) of the cells relative to h.

    The common phase of each known row is the phase of
    sum_j conj(known_j) Y_j conj(href_j) over the 16 carriers, where href is
    the phase-aligned average channel of the known rows (removes the channel
    shape, so only the common rotation is left). It is unwrapped along the
    known rows and interpolated linearly in symbol index. h already carries a
    common phase (the complex linear interpolation of the pilot rows, whose
    phase bends and whose magnitude dips when the phase steps a lot between
    pilots); the return value is the difference, i.e. the extra rotation of
    each symbol to remove after equalising by h. ~0 on the known rows.
    """
    hk = cells[rows.known] * np.conj(rows.known_seq)  # conj(known) * received
    ref = hk[np.argmax(np.sum(np.abs(hk) ** 2, axis=1))]
    c = np.sum(hk * np.conj(ref), axis=1)
    href = np.sum(hk * (np.conj(c) / np.maximum(np.abs(c), 1e-300))[:, None], axis=0)
    th_k = np.unwrap(np.angle(hk @ np.conj(href)))
    th_lin = np.interp(rows.sym, rows.known, th_k)
    th_h = np.angle(h @ np.conj(href))
    return np.angle(np.exp(1j * (th_lin - th_h)))


def _dd_phase(eq: np.ndarray, var: np.ndarray, bits_per_cell: int) -> np.ndarray:
    """Per-row decision-directed common phase (rad) of equalised cells eq.

    eq, var: (rows, carriers) equalised cells and their noise variance. Each
    cell's first decision d is the nearest constellation point; b is its
    distance to the nearest decision boundary (the bisector with the closest
    competing point). Cells with b >= DD_GATE * dmin / 2 are reliable; the
    phase of a row is angle(sum w conj(d) z) over its reliable cells, with
    w = b / var (proportional to the LLR magnitude of the weakest bit). Rows
    with fewer than DD_MIN_CELLS reliable cells get 0. Each row is estimated
    on its own; the channel estimate is not touched.
    """
    pts = map_bits(np.array([(i >> s) & 1 for i in range(2 ** bits_per_cell)
                             for s in range(bits_per_cell - 1, -1, -1)]), bits_per_cell)
    diff = pts[:, None] - pts[None, :]
    dmin = float(np.min(np.abs(diff[~np.eye(len(pts), dtype=bool)])))
    z = eq.reshape(-1)
    v = var.reshape(-1)
    ok = np.isfinite(z) & np.isfinite(v) & (v > 0)
    z0 = np.where(ok, z, 0)
    d2 = np.abs(z0[:, None] - pts[None, :]) ** 2
    k = np.argmin(d2, axis=1)
    d = pts[k]
    sep = np.abs(pts[None, :] - d[:, None])
    with np.errstate(divide="ignore", invalid="ignore"):
        bnd = (d2 - d2[np.arange(len(z)), k][:, None]) / (2 * sep)
    bnd[np.arange(len(z)), k] = np.inf
    b = np.min(bnd, axis=1)
    rel = ok & (b >= DD_GATE * dmin / 2)
    with np.errstate(divide="ignore", invalid="ignore"):
        w = np.where(rel, b / np.where(ok, v, 1.0), 0.0)
    s = (w * np.conj(d) * z0).reshape(eq.shape).sum(axis=1)
    n = rel.reshape(eq.shape).sum(axis=1)
    return np.where(n >= DD_MIN_CELLS, np.angle(s), 0.0)


def _gauss_corr(dt: np.ndarray, fd: float) -> np.ndarray:
    """Time autocorrelation of a Gaussian Doppler spectrum of 2-sigma spread fd (Hz)."""
    return np.exp(-0.5 * (np.pi * fd * dt) ** 2)


def _guard_noise(y: np.ndarray, cfo_hz: float) -> float:
    """Received-bin noise power from the unused FFT bins next to the carriers.

    Bins 2..10 beyond either band edge whose pre-derotation frequency is inside
    the flat part of the baseband low-pass (|f| <= GUARD_HZ). With a CP the
    channel and the timing do not leak signal into them, so this is the noise
    alone. Median / ln 2 (exponential power) so a narrow interferer does not
    dominate.
    """
    b = np.concatenate([np.arange(-NCARRIERS // 2 - 10, -NCARRIERS // 2 - 1),
                        np.arange(NCARRIERS // 2 + 1, NCARRIERS // 2 + 10)])
    b = b[np.abs(b * FS / NFFT + cfo_hz) <= GUARD_HZ]
    return float(np.median(np.abs(y[:, b % NFFT]) ** 2) / np.log(2)) if len(b) else np.nan


def _doppler_model(hs: np.ndarray, n_bin: float, rows: _Rows,
                   spacing: int) -> tuple[float, np.ndarray, np.ndarray]:
    """Per-frame (spread fd in Hz, signal power P_j, noise N_j) of the known rows hs.

    Model: hs_kj = h_j(t_k) + noise, h_j zero-mean with the Gaussian
    autocorrelation of _gauss_corr (the same for every carrier: each Watterson
    path has the same Doppler spectrum), noise white in time with received-bin
    power n_bin (N_j = n_bin _GS_j in hs). R(g) = Re mean of hs_l conj(hs_k)
    over the row pairs g = pilot-spacing symbols apart (all carriers) has no
    noise term, so r(g) = R(g) / P gives the spread, clamped to
    DOPPLER_MIN_HZ..DOPPLER_MAX_HZ; P = sqrt(P_k P_l) with P_k = mean|hs_k|^2
    - mean N over the same rows (fading changes the power along the frame, so
    the mean over all known rows would bias r). The real part, not the
    magnitude: a path that rotates steadily over the frame (a Doppler shift
    left after the common offset is removed) keeps |R| ~ P but needs a wide
    filter, and Re R = P cos(2 pi f g) sees it.
    """
    k = rows.known
    i, l = np.nonzero(k[None, :] - k[:, None] == spacing)
    p0 = np.mean(np.abs(hs) ** 2, axis=0)
    n = np.clip(n_bin, 1e-6 * np.mean(p0), 0.9 * np.mean(p0)) * _GS
    p = np.maximum(p0 - n, 1e-3 * p0 + 1e-300)
    r1 = float(np.mean(hs[l] * np.conj(hs[i])).real)
    pk = [max(float(np.mean(np.abs(hs[m]) ** 2) - np.mean(n)), 1e-3 * np.mean(p0)) for m in (i, l)]
    g = spacing * _TSYM
    lo, hi = _gauss_corr(g, DOPPLER_MAX_HZ), _gauss_corr(g, DOPPLER_MIN_HZ)
    rho = float(np.clip(r1 / np.sqrt(pk[0] * pk[1]), lo, hi))
    return float(np.sqrt(-2 * np.log(rho)) / (np.pi * g)), p, n


def _time_weights(method: str, rows: _Rows, fd: float, gam: np.ndarray) -> np.ndarray:
    """Interpolation weights W (carriers, symbols, known rows): h[:, j] = W[j] @ hs[:, j].

    gam: noise-to-signal ratio per carrier (only "wiener" uses it). "linear"
    is np.interp's weights; "cubic" the not-a-knot spline through the known
    rows (extrapolated to row 0); "wiener" solves (Rkk + gam I) w = r_t for
    every symbol t with the Gaussian autocorrelation at spread fd.
    """
    k, s = rows.known.astype(float), rows.sym.astype(float)
    eye = np.eye(len(k))
    if method == "linear":
        w = np.stack([np.interp(s, k, e) for e in eye], axis=1)
    elif method == "cubic":
        from scipy.interpolate import CubicSpline
        w = CubicSpline(k, eye, axis=0)(s)
    elif method == "wiener":
        rkk = _gauss_corr((k[:, None] - k[None, :]) * _TSYM, fd)
        rsk = _gauss_corr((s[:, None] - k[None, :]) * _TSYM, fd)
        a = rkk[None] + np.clip(gam, 1e-4, 1e2)[:, None, None] * eye[None]
        return np.swapaxes(np.linalg.solve(a, np.broadcast_to(rsk.T, a.shape[:1] + rsk.T.shape)), 1, 2)
    else:
        raise ValueError(f"unknown TIME_INTERP {method!r}")
    return np.broadcast_to(w, (NCARRIERS,) + w.shape)


def _interp_error(w: np.ndarray, rows: _Rows, fd: float, p: np.ndarray,
                  n: np.ndarray) -> np.ndarray:
    """Model error variance E|h - W hs|^2 (symbols, carriers) for weights w.

    P (1 - 2 w.r_t + w^T Rkk w) + N w^T w with the Gaussian model of
    _doppler_model; for the Wiener weights this is the MMSE P (1 - w.r_t).
    """
    k, s = rows.known.astype(float), rows.sym.astype(float)
    rkk = _gauss_corr((k[:, None] - k[None, :]) * _TSYM, fd)
    rsk = _gauss_corr((s[:, None] - k[None, :]) * _TSYM, fd)
    e = (1 - 2 * np.sum(w * rsk[None], axis=2)
         + np.einsum("jsk,kl,jsl->js", w, rkk, w)) * p[:, None] + np.sum(w ** 2, axis=2) * n[:, None]
    return np.maximum(e, 0.0).T


def demodulate(r: np.ndarray, centre: float, p_sc: complex,
               center_hz: float = 1500.0, r0: int = 0,
               pilot_spacing: int = PILOT_SPACING) -> RxResult | None:
    """Demodulate the frame whose Schmidl-Cox flat-top centre is r index `centre`.

    pilot_spacing: the frame layout to demodulate (params.symbol_layout); the
    returned profile carries it (the header does not).
    """
    R = _rows(pilot_spacing)
    _KNOWN, _KNOWN_SEQ, _HDR, _DATA, _SYM = R.known, R.known_seq, R.hdr, R.data, R.sym
    _W1, _W2, _NOISE_SCALE = R.w1, R.w2, R.noise_scale
    n_sym = len(_SYM)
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
    method, var_mode = TIME_INTERP, TIME_INTERP_VAR
    if method == "linear":
        h = np.empty((n_sym, NCARRIERS), dtype=np.complex128)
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

    # other time interpolators / interpolation error in the LLR noise
    if method != "linear" or var_mode != "off":
        n_g = _guard_noise(y, cfo - dfr)
        fd, p_m, n_m = _doppler_model(hs, n_g if np.isfinite(n_g) else float(np.mean(var_b)),
                                      R, pilot_spacing)
        w = _time_weights(method, R, fd * DOPPLER_MARGIN, n_m / p_m)
        if method != "linear":
            h = np.einsum("jsk,kj->sj", w, hs)
        if var_mode != "off":
            base = sig2 if var_mode == "add" else np.maximum(n_m / _GS, floor)
            sig2 = base[None, :] + _interp_error(w, R, fd, p_m, n_m)

    with np.errstate(divide="ignore", invalid="ignore"):
        eq = cells / h
        var = (sig2[None, :] if sig2.ndim == 1 else sig2) / np.abs(h) ** 2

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
    # The header can carry profile ids 0-5; drop ids not implemented yet.
    profile = PROFILE_BY_ID.get(hdr[0])
    if profile is None:
        return None
    if profile.pilot_spacing != pilot_spacing:
        profile = with_pilot_spacing(profile, pilot_spacing)

    num = np.abs(np.sum(hraw[1:] * np.conj(hraw[:-1]), axis=1))
    den = np.sqrt(np.sum(np.abs(hraw[1:]) ** 2, axis=1) * np.sum(np.abs(hraw[:-1]) ** 2, axis=1))
    coherence = float(np.mean(num / np.maximum(den, 1e-300)))
    if not coherence >= COHERENCE_MIN or not snr_db >= MIN_SNR_DB:
        return None

    if PHASE_TRACKING:
        phi = (_cpe_correction(cells, h) if pilot_spacing == PILOT_SPACING
               else _cpe_correction(cells, h, R))
        eq = eq * np.exp(-1j * phi)[:, None]
    ed, vd = eq[_DATA], var[_DATA]
    if DD_PHASE:
        ed = ed * np.exp(-1j * _dd_phase(ed, vd, profile.bits_per_cell))[:, None]
    zd = ed.reshape(-1)
    vd = vd.reshape(-1)
    with np.errstate(divide="ignore", invalid="ignore", over="ignore"):
        llr = demap_llr(zd, vd, profile.bits_per_cell)
    llr = np.clip(np.nan_to_num(llr, nan=0.0, posinf=LLR_CLIP, neginf=-LLR_CLIP), -LLR_CLIP, LLR_CLIP)
    if not (np.isfinite(snr_db) and np.isfinite(cfo)):
        return None
    return RxResult(profile, hdr[1], llr, float(snr_db), float(cfo),
                    float(starts[0] - (NCP - EARLY)), coherence, float(drift), cells=zd)
