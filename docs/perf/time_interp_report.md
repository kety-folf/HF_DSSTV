# Time interpolation experiment: report (stage 3 Task 4b step 6)

Status: DONE. Verdict: **interpolation fails** the success rule (a, b and c all fail;
(b) by one bisection step). Details and full tables: docs/perf/time_interp.md.

## Files changed / added

- `hf_dsstv/modem/ofdm_rx.py`
  - New switches (read at call time): `TIME_INTERP = "linear"` (also `"cubic"`,
    `"wiener"`), `TIME_INTERP_VAR = "off"` (also `"add"`, `"model"`), plus
    `DOPPLER_MIN_HZ / DOPPLER_MAX_HZ = 0.05 / 2.5`, `DOPPLER_MARGIN = 1.0`, `GUARD_HZ = 330`.
  - New helpers: `_gauss_corr`, `_guard_noise` (noise from unused FFT bins next to the
    carriers), `_doppler_model` (per-frame spread from the normalised lag-one pilot
    correlation, signal and noise power per carrier), `_time_weights` (linear / cubic
    spline / per-carrier Wiener weights over `_Rows.known` -> `_Rows.sym`),
    `_interp_error` (model error variance of any weights).
  - `demodulate`: the linear code path is untouched (only wrapped in
    `if method == "linear"`); the new code runs only when a switch is not default.
    Module docstring step 4 mentions the switches.
- `tests/modem/test_time_interp.py` (new, 21 tests): defaults; bit-identical golden
  hashes of LLRs + cells for spacing 5 and 3 (captured from a reconstruction of the
  pre-change `demodulate`, and checked separately against it on 18 demodulations over
  3 modes x 3 channels x 2 spacings); every method/var combination decodes clean frames
  (ROBUST, QAM32) at spacing 5 and 3; unknown method raises; weight sanity (linear and
  cubic pass through known rows, all follow a slow rotation, Wiener error variance
  shape/size); Doppler estimate on synthetic Gaussian fading (0.25 / 1.0 / 1.5 Hz);
  Wiener channel MSE < 0.6 x linear on `poor` at 30 dB (true channel from the same seed
  at 90 dB). All switches are set with monkeypatch.
- `testing/time_interp.py` (new): reuses `testing/pilot_density.py` (`run_threshold`,
  `_passes`, `_frame`, seeds, padding, FAMILY_A/B); 7 configs at spacing 5, dense linear
  and best at spacing 3; writes `testing/sweep/time_interp_results.json` after every job
  and resumes from it; leaves two cores free.
- `testing/sweep/time_interp_results.json`, `testing/sweep/time_interp_log.txt` (results).
- `docs/perf/time_interp.md` (new): methods, tables, frame loss, verdict.
- `docs/perf/pilot_density.md`: one pointer added to the "Not tried" note.

Defaults not changed: `TIME_INTERP` stays `"linear"`, `TIME_INTERP_VAR` `"off"`, pilot
spacing 5.

## Key numbers (lowest SNR dB for 18/20, `none (k)` = k/20 at 30 dB)

Best at spacing 5 = `wiener` + `model` (lowest total score of 7 configs).

| mode / channel | linear@5 | best@5 | dense linear@3 | best@3 |
|---|---|---|---|---|
| FAST poor | 3.4 | 3.1 | 1.9 | 1.2 |
| FAST nvis | 3.8 | 3.1 | 1.6 | 1.2 |
| FAST lowlat | 5.0 | 3.8 | 3.1 | 3.1 |
| HYPER poor | 11.6 | 8.8 | 7.8 | 7.8 |
| HYPER nvis | 11.6 | 9.1 | 8.8 | 8.4 |
| HYPER lowlat | none (3) | none (16) | 10.6 | 8.4 |
| QAM32 poor | none (14) | 12.5 | 12.2 | 10.9 |
| QAM32 nvis | none (7) | 13.8 | 14.4 | 12.5 |
| QAM32 lowlat | none (0) | none (7) | none (15) | 11.6 |
| ROBUST poor | 0.6 | 0.6 | -1.9 | -1.9 |
| PSK8 lowlat | 3.1 | 2.2 | 0.6 | 0.6 |

30 dB lowlat_moderate, frames decoded: 20-frame sweep best@5 FAST 20, HYPER 16, QAM32 7,
ROBUST/STANDARD/PSK8 20 (14.2% loss overall); 50-frame check best@5 ROBUST/STANDARD/PSK8
44/50 (12%, same as linear), FAST 43, HYPER 33, QAM32 15; best@3 49/50 in every mode.

Verdict parts: (a) fails (QAM32 poor and nvis now decode, HYPER lowlat does not);
(b) fails (FAST nvis +1.56 dB; FAST poor +1.2, HYPER poor +0.9, HYPER nvis +0.3 pass);
(c) fails (HYPER, QAM32, and on 50 frames every mode, > 5%).

## Test suites

- `tests/modem tests/link tests/picture -q`: 352 passed, 1 skipped (331 + the 21 new
  tests), 5 deselected (pyproject `addopts = -m 'not perf and not hardware'`).
- `tests/station tests/sim -q`: 178 passed.

## Findings and caveats

- The receiver's pilot-residual noise `var_b` (residual of each pilot vs the linear
  interpolation of its neighbours, 10 symbols apart) is mostly channel change on fast
  fading: at 40 dB SNR it implies ~10 dB on `poor` and 3-6 dB on `lowlat_moderate`. A
  Wiener filter fed with it over-smooths, so the Wiener noise comes from the unused FFT
  bins next to the carriers instead (median / ln 2, restricted to the flat part of the
  baseband low-pass after the CFO). On air this assumes the SSB passband and no
  interferer in those bins (the median limits a narrow one). The same inflated noise is
  in the default LLRs: `linear/model` alone is worth 1.6 dB on HYPER poor and makes
  QAM32 decode on poor, so most of the gain is from the LLR noise model, not the
  interpolator. The default SNR report still uses `var_b` (unchanged).
- First Wiener versions failed and were fixed before the sweep: |R| instead of Re R,
  and normalising the lag correlation by the power of all known rows instead of the
  pair rows, both under-estimated the spread on some frames (catastrophic over-smoothing);
  R(2g)/R(g) without a noise estimate was too noisy.
- `DOPPLER_MARGIN` > 1 was probed (1.25, 1.5) and was equal or worse.
- The robust-mode 30 dB lowlat floor (6/50 frames) is at detection and the header stage
  (not the coherence check: `COHERENCE_MIN = 0` changes nothing); interpolation cannot
  move it. The dense layout's 1/50 there is a different fading realisation (frames are
  not paired between layouts), so the cause of its better header stage was not isolated.
- 20-frame points have one-bisection-step (0.31 dB) resolution; (b) fails by 0.06 dB on
  FAST nvis, inside that resolution.
- Remaining error sources at spacing 5: aliasing of the 1.5 Hz Gaussian spectrum beyond
  +/-1.89 Hz (about -19 dB) and the 3-tap frequency smoother's bias on the 7 ms nvis
  path; a 2-D Wiener filter was not tried.
- The cubic spline extrapolates only row 0 (Schmidl-Cox, unused): both layouts end on a
  pilot, so no data row lies after the last pilot.
