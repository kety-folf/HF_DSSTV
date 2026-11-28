# Time interpolation of the channel estimate (stage 3 Task 4b step 6)

Experiment only. On air nothing changes: `ofdm_rx.TIME_INTERP = "linear"` and
`ofdm_rx.TIME_INTERP_VAR = "off"` are the defaults and give bit-identical receiver output
(tests/modem/test_time_interp.py), and every profile keeps `pilot_spacing` 5.

> Update 2026-11-29: the dense layout (spacing 3) is now the protocol default
> (docs/perf/dense_default.md); TIME_INTERP / TIME_INTERP_VAR stay at linear / off.
> "Spacing 5" below is the former layout, now `with_pilot_spacing(p, 5)`.

Question: pilot rows 5 symbols apart sample the channel at 3.76 Hz, so an ideal
interpolator could follow Doppler up to about +/-1.9 Hz, but linear interpolation is a
poor low-pass. Can a better time interpolator at spacing 5 recover the dense-pilot
(spacing 3) gain of docs/perf/pilot_density.md without its 14.7% airtime cost?

Rerun: `.\.venv\Scripts\python.exe testing\time_interp.py` (raw results in
`testing/sweep/time_interp_results.json`; delete it to start again, the script resumes
from it otherwise).

## Methods (hf_dsstv/modem/ofdm_rx.py)

The known rows (REF + pilots, `_Rows.known`) are estimated and smoothed across frequency
exactly as before (`hs`); only the step from the known rows to every symbol changes.
Everything uses `_Rows.known` / `_Rows.sym`, so it works for both layouts.

`TIME_INTERP`:

- `linear` (default): `np.interp` per carrier, real and imaginary parts. Unchanged code.
- `cubic`: not-a-knot cubic spline through the known rows (`scipy CubicSpline`). Both
  layouts end on a pilot row, so there are no data rows after the last pilot; only row 0
  (Schmidl-Cox, unused) is extrapolated.
- `wiener`: per-carrier time-domain MMSE interpolation. The channel on each carrier is
  modelled as zero-mean with a Gaussian Doppler spectrum (as `sim.channel`), so its time
  autocorrelation is r(dt) = exp(-(pi fd dt)^2 / 2) with fd the 2-sigma spread. The
  weights for symbol t solve (Rkk + gamma_j I) w = r_t over all known rows (13 at spacing
  5, 23 at spacing 3), gamma_j = noise / signal power of `hs` on carrier j. Per frame:
  - noise: from the unused FFT bins 2..10 beyond either band edge (inside the flat part
    of the baseband low-pass; median / ln 2). The receiver's existing pilot-residual
    noise `var_b` cannot be used: it is the residual of each pilot against the linear
    interpolation of its two neighbours, 2 x 5 symbols apart, so on fast fading it is
    mostly channel change (at 40 dB SNR it implies ~10 dB per-bin SNR on `poor`, 3 to
    6 dB on `lowlat_moderate`). With it the Wiener filter over-smoothed and lost to cubic.
  - spread: fd from the normalised lag-one correlation of the known rows, Re sum
    hs_l conj(hs_k) over the row pairs one pilot spacing apart (all carriers), divided by
    the noise-corrected power of the same rows. Clamped to 0.05..2.5 Hz. (First tries:
    the |.| of the correlation and normalising by the power of all known rows both
    under-estimated fd on some frames, which is the costly direction; R(2g)/R(g) without
    a noise estimate was too noisy.)

`TIME_INTERP_VAR` (any `TIME_INTERP`): with the same per-frame model, the error variance
of the chosen weights, E|h - W hs|^2 = P (1 - 2 w.r_t + w^T Rkk w) + N w^T w per cell, is
put into the LLR noise variance:

- `off` (default): var = sig2 / |H|^2 as before (sig2 from the pilot residual, see above).
- `add`: var = (sig2 + error variance) / |H|^2.
- `model`: var = (guard-bin noise + error variance) / |H|^2, i.e. the pilot residual is
  replaced by the model's two terms.

The SNR report, the header decision and the rejection checks are unchanged (the header
soft values use the new H for its rows, like the data).

`DOPPLER_MARGIN` (design the filter for k x the estimated spread) stays 1.0: a probe at
1.25 and 1.5 on the sweep frames was equal or worse (HYPER lowlat 30 dB 16 -> 15 -> 13 of
20, QAM32 lowlat 30 dB 7 -> 4 -> 3).

Channel-estimate MSE on the data cells (FAST, 10 frames, true channel from the same
channel seed at 90 dB), spacing 5: `poor` 40 dB linear -19.4 dB, cubic -24.4, Wiener
-24.9; `lowlat_moderate` 40 dB -12.9 / -15.0 / -15.1 (9 frames); `nvis` 12 dB -16.2 / -17.9 /
-17.8. At 40 dB the remaining error is not noise: on `lowlat_moderate` the Gaussian
spectrum (sigma 0.75 Hz) leaves about 1% of its power beyond the +/-1.89 Hz that pilot
rows 5 symbols apart can represent (about -19 dB of aliasing), and on `nvis` the 3-tap
frequency smoother is biased by the 7 ms path (1.1 rad per carrier), which no time
interpolator touches.

## Results

Same harness as docs/perf/pilot_density.md: 5 channel seeds x 4 frames = 20 frames per
point, pass = at least 18 decode with every codeword right, bisection over -10..30 dB to
0.5 dB (the printed values are bisection midpoints, so steps are 0.31 dB), same payload
and channel seeds and padding. SNR is `simulate`'s (about 1.2 dB below the in-frame SNR).
`none (k)` = fails at 30 dB with k of 20 frames decoded there. The linear@5 and
dense linear@3 columns reproduce docs/perf/pilot_density.md exactly. Sweep time: 6 min.

### All spacing-5 configurations (lowest SNR, dB)

| mode | channel | linear/off | cubic/off | wiener/off | wiener/add | wiener/model | cubic/model | linear/model |
|---|---|---|---|---|---|---|---|---|
| FAST | awgn | -3.1 | -2.8 | -3.8 | -3.8 | -3.8 | -2.8 | -3.1 |
| FAST | moderate | 2.2 | 2.5 | 2.2 | 2.2 | 1.9 | 2.5 | 2.2 |
| FAST | poor | 3.4 | 3.4 | 3.4 | 3.1 | 3.1 | 3.4 | 3.4 |
| FAST | nvis | 3.8 | 3.8 | 3.4 | 3.4 | 3.1 | 3.1 | 3.1 |
| FAST | lowlat_moderate | 5.0 | 3.8 | 3.4 | 3.4 | 3.8 | 3.8 | 4.7 |
| HYPER | awgn | 3.1 | 3.4 | 2.2 | 2.2 | 2.2 | 3.1 | 2.8 |
| HYPER | moderate | 7.8 | 8.1 | 7.5 | 7.5 | 7.5 | 8.1 | 7.8 |
| HYPER | poor | 11.6 | 9.1 | 8.8 | 9.1 | 8.8 | 8.1 | 10.0 |
| HYPER | nvis | 11.6 | 9.7 | 9.7 | 9.7 | 9.1 | 9.1 | 10.0 |
| HYPER | lowlat_moderate | none (3) | none (5) | none (6) | none (4) | none (16) | none (16) | none (8) |
| QAM32 | awgn | 5.9 | 6.2 | 5.3 | 5.3 | 5.0 | 6.2 | 5.9 |
| QAM32 | moderate | 11.2 | 10.3 | 11.2 | 11.2 | 10.3 | 10.3 | 11.2 |
| QAM32 | poor | none (14) | 17.5 | 17.5 | 17.5 | 12.5 | 11.9 | 18.8 |
| QAM32 | nvis | none (7) | 25.6 | 21.6 | 21.6 | 13.8 | 12.8 | none (13) |
| QAM32 | lowlat_moderate | none (0) | none (0) | none (0) | none (0) | none (7) | none (4) | none (1) |
| ROBUST | awgn | -7.5 | -7.5 | -7.5 | -7.5 | -7.5 | -7.5 | -7.5 |
| ROBUST | poor | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 |
| ROBUST | lowlat_moderate | -1.2 | -1.2 | -1.2 | -1.2 | -1.2 | -1.2 | -1.2 |
| STANDARD | awgn | -6.2 | -5.9 | -6.9 | -6.9 | -6.9 | -6.2 | -6.6 |
| STANDARD | poor | 0.3 | 0.3 | 0.3 | 0.3 | 0.3 | 0.3 | 0.3 |
| STANDARD | lowlat_moderate | -1.6 | -1.6 | -1.6 | -1.6 | -1.6 | -1.6 | -1.6 |
| PSK8 | awgn | -2.8 | -2.2 | -3.4 | -3.4 | -3.8 | -2.5 | -2.8 |
| PSK8 | poor | 1.6 | 0.9 | 1.2 | 1.2 | 0.9 | 0.9 | 1.6 |
| PSK8 | lowlat_moderate | 3.1 | 2.5 | 2.8 | 2.8 | 2.2 | 2.5 | 2.8 |

Score (sum over the 24 points, failure = 35 dB; lower is better): linear/off 188.8,
cubic/off 156.6, wiener/off 146.9, wiener/add 146.9, **wiener/model 130.3**, cubic/model
135.0, linear/model 167.5. Best: `TIME_INTERP = "wiener"`, `TIME_INTERP_VAR = "model"`.

### Linear vs best (wiener/model) at both spacings (lowest SNR, dB)

| mode | channel | linear@5 | best@5 | best@5 - linear@5 | dense linear@3 | best@3 | best@5 - dense linear@3 |
|---|---|---|---|---|---|---|---|
| FAST | awgn | -3.1 | -3.8 | -0.6 | -3.4 | -4.1 | -0.3 |
| FAST | moderate | 2.2 | 1.9 | -0.3 | 2.2 | 1.9 | -0.3 |
| FAST | poor | 3.4 | 3.1 | -0.3 | 1.9 | 1.2 | +1.2 |
| FAST | nvis | 3.8 | 3.1 | -0.6 | 1.6 | 1.2 | +1.6 |
| FAST | lowlat_moderate | 5.0 | 3.8 | -1.2 | 3.1 | 3.1 | +0.6 |
| HYPER | awgn | 3.1 | 2.2 | -0.9 | 2.5 | 1.9 | -0.3 |
| HYPER | moderate | 7.8 | 7.5 | -0.3 | 7.5 | 7.2 | +0.0 |
| HYPER | poor | 11.6 | 8.8 | -2.8 | 7.8 | 7.8 | +0.9 |
| HYPER | nvis | 11.6 | 9.1 | -2.5 | 8.8 | 8.4 | +0.3 |
| HYPER | lowlat_moderate | none (3) | none (16) | n/a | 10.6 | 8.4 | n/a |
| QAM32 | awgn | 5.9 | 5.0 | -0.9 | 5.9 | 5.0 | -0.9 |
| QAM32 | moderate | 11.2 | 10.3 | -0.9 | 10.0 | 10.3 | +0.3 |
| QAM32 | poor | none (14) | 12.5 | n/a | 12.2 | 10.9 | +0.3 |
| QAM32 | nvis | none (7) | 13.8 | n/a | 14.4 | 12.5 | -0.6 |
| QAM32 | lowlat_moderate | none (0) | none (7) | n/a | none (15) | 11.6 | n/a |
| ROBUST | awgn | -7.5 | -7.5 | +0.0 | -6.9 | -6.9 | -0.6 |
| ROBUST | poor | 0.6 | 0.6 | +0.0 | -1.9 | -1.9 | +2.5 |
| ROBUST | lowlat_moderate | -1.2 | -1.2 | +0.0 | -1.9 | -1.9 | +0.6 |
| STANDARD | awgn | -6.2 | -6.9 | -0.6 | -6.2 | -6.6 | -0.6 |
| STANDARD | poor | 0.3 | 0.3 | +0.0 | -1.9 | -1.9 | +2.2 |
| STANDARD | lowlat_moderate | -1.6 | -1.6 | +0.0 | -1.9 | -1.9 | +0.3 |
| PSK8 | awgn | -2.8 | -3.8 | -0.9 | -3.1 | -3.8 | -0.6 |
| PSK8 | poor | 1.6 | 0.9 | -0.6 | -0.3 | -0.3 | +1.2 |
| PSK8 | lowlat_moderate | 3.1 | 2.2 | -0.9 | 0.6 | 0.6 | +1.6 |

The deltas are between rounded-to-grid thresholds (the grid step is 0.31 dB), so a
difference of one step is within the resolution of a 20-frame point.

### Frames decoded at 30 dB on lowlat_moderate

Sweep (20 frames, the threshold runs' 30 dB point):

| config | spacing | FAST | HYPER | QAM32 | ROBUST | STANDARD | PSK8 | loss |
|---|---|---|---|---|---|---|---|---|
| linear/off | 5 | 20 | 3 | 0 | 20 | 20 | 20 | 30.8% |
| cubic/off | 5 | 20 | 5 | 0 | 20 | 20 | 20 | 29.2% |
| wiener/off | 5 | 20 | 6 | 0 | 20 | 20 | 20 | 28.3% |
| wiener/add | 5 | 20 | 4 | 0 | 20 | 20 | 20 | 30.0% |
| wiener/model | 5 | 20 | 16 | 7 | 20 | 20 | 20 | 14.2% |
| cubic/model | 5 | 20 | 16 | 4 | 20 | 20 | 20 | 16.7% |
| linear/model | 5 | 20 | 8 | 1 | 20 | 20 | 20 | 25.8% |
| linear/off | 3 | 20 | 20 | 15 | 20 | 20 | 20 | 4.2% |
| wiener/model | 3 | 20 | 20 | 20 | 20 | 20 | 20 | 0.0% |

20 frames cannot resolve the ~12% floor of the robust modes (the 20-frame seeds happen
to pass), so the same check was repeated on the 50 frames of the pilot_density
confirmation run (10 seeds x 5 frames; the 20 sweep frames are a subset). Decoded of 50
(loss), with the cause of each lost frame:

| mode | linear/off @5 | wiener/model @5 | wiener/model @3 |
|---|---|---|---|
| ROBUST | 44 (12%) | 44 (12%) | 49 (2%) |
| STANDARD | 44 (12%) | 44 (12%) | 49 (2%) |
| PSK8 | 44 (12%) | 44 (12%) | 49 (2%) |
| FAST | 42 (16%) | 43 (14%) | 49 (2%) |
| HYPER | 8 (84%) | 33 (34%) | 49 (2%) |
| QAM32 | 0 (100%) | 15 (70%) | 49 (2%) |

At spacing 5 the six lost ROBUST / STANDARD / PSK8 frames are the same with both
interpolators: one is never detected and five are rejected inside `demodulate` before
any data is decoded (on ROBUST: two with no candidate passing `decode_header`, three where
a header decoded but the frame was still rejected; setting `COHERENCE_MIN = 0` changes
nothing, so it is not the coherence check). That is the header and detection stage, which
uses the REF row and the first pilot exactly as before; no time interpolator can fix it.
For FAST, HYPER and QAM32 the rest of the loss is codeword failures, which Wiener + model
noise cuts sharply but not to zero.

## Verdict

Success rule: at spacing 5, the best method (a) makes HYPER decode on lowlat_moderate
and QAM32 decode on poor and nvis, (b) gets within 1.5 dB of dense-linear on poor and
nvis for FAST and HYPER, and (c) cuts the 30 dB lowlat frame loss to 5% or less in every
mode.

**Interpolation fails.** Best method: `wiener` + `model`.

- (a) **fails** in part. QAM32 now decodes on poor (12.5 dB, dense linear 12.2) and nvis
  (13.8 dB, dense linear 14.4), but HYPER on lowlat_moderate still does not reach 18/20
  at 30 dB (16/20, up from 3/20; dense linear decodes from 10.6 dB).
- (b) **fails** narrowly: HYPER poor +0.9 dB and nvis +0.3 dB, FAST poor +1.2 dB pass;
  FAST nvis is +1.56 dB (3.1 vs 1.6), one bisection step over the limit.
- (c) **fails**: at 30 dB lowlat the loss is 14.2% over the 20 sweep frames (HYPER 4 of 20,
  QAM32 13 of 20 lost; the other modes 0) and 12 to 70% per mode over 50 frames. The
  robust-mode floor (12%) is at the header and detection stage and does not move at all.

What it does buy at spacing 5: HYPER -2.5 to -2.8 dB on poor and nvis (most of the dense
gain), QAM32 usable on poor and nvis (it failed before), 0.9 to 1.2 dB on lowlat for FAST
and PSK8, and 0.6 to 0.9 dB on AWGN for FAST, HYPER, QAM32, STANDARD and PSK8 (the Wiener
filter averages over all 13 pilot rows when the channel is still). The robust modes
(ROBUST, STANDARD) gain nothing on fading: their limit is not the channel estimate.

Most of the gain comes from the LLR noise model (`model`), not from the interpolator
alone: with the pilot-residual noise (`off`), Wiener and cubic give QAM32 17.5 dB on poor
and 21.6 / 25.6 dB on nvis; with `model` 12.5 / 13.8 dB. `linear/model` alone already
makes QAM32 decode on poor. `add` (pilot residual plus error variance) is no better than
`off`, because the pilot residual already holds a too-large share of channel change.

With spacing 3, Wiener + model is better again than dense linear (HYPER lowlat 8.4 vs
10.6 dB, QAM32 poor 10.9 vs 12.2, nvis 12.5 vs 14.4, and QAM32 now decodes on lowlat at
11.6 dB with 20/20 at 30 dB), so the dense layout keeps its lead on fast fading.

Not tried: a 2-D (time and frequency) Wiener filter in place of the 3-tap frequency
mean, which is the other remaining error source on nvis; and using the guard-bin noise
for the default LLRs or the SNR report (`linear/model` shows it alone is worth 1.6 dB on
HYPER poor).
