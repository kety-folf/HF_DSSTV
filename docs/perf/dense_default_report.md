# Report: dense pilot layout made the protocol default (2026-11-29)

Status: DONE_WITH_CONCERNS (see the end). Results and tables: `docs/perf/dense_default.md`.

## What changed on air

Every mode (ROBUST, STANDARD, FAST, HYPER, PSK8, QAM32) now sends the 68-symbol frame:
SC, REF, 2 header, then pilot + 2 data repeated, 22 pilots (rows 4, 7, ..., 67), 42 data
symbols = 672 cells, 28904 samples = 3.613 s (was 58 symbols, 12 pilots, 24664 samples,
3.083 s). TX, RX, detector and frame-time constants all follow `params.PILOT_SPACING = 3`.
The former layout stays available only through `with_pilot_spacing(p, 5)` /
`FrameReceiver(pilot_spacing=5)` / `demodulate(..., pilot_spacing=5)`; nothing in the
station, session, ARQ, CLI or UI passes 5 (they all use the defaults). `PHASE_TRACKING`,
`DD_PHASE`, `TIME_INTERP` ("linear") and `TIME_INTERP_VAR` ("off") are unchanged.

The receiver path for spacing 3 is bit-identical to the former experiment
(`test_time_interp.py` golden hash for spacing 3 unchanged), and spacing 5 is
bit-identical to the former on-air frames and receiver (golden hashes unchanged).

## Files changed (code)

- `hf_dsstv/modem/params.py`: `PILOT_SPACING = 3`; new `SPARSE_PILOT_SPACING = 5`;
  `DENSE_PILOT_SPACING` kept as an alias of 3 for the experiment scripts;
  `PILOT_SPACINGS = (3, 5)`. `FRAME_SYMBOLS`, `FRAME_SAMPLES`, `FRAME_SECONDS` are now
  derived from the default layout (68 / 28904 / 3.613 s) instead of hard-coded
  58 / 24664 / 3.083; new `PILOT_SYMBOLS` (22); an assert pins the values. Profile
  default `pilot_spacing` follows `PILOT_SPACING`. Docstrings rewritten (default vs
  former layout).
- `hf_dsstv/modem/sync.py`: `PAIR_ROWS`, `PILOT_LAG`, `PILOT_SPAN`, `REFINE_SPAN` were
  hard-coded for spacing 5 (10 pairs, lag 5 x 424, `10 * PILOT_LAG + NSYM`); now derived
  from `comb()` / `refine_span()` of the default layout (21 pairs, lag 1272, span 28728,
  refine 27136) with asserts. `comb()` is generic (no special case). New
  `sparse_pilot_metric` (spacing 5); `pilot_metric_for` maps 3 -> `pilot_metric`,
  5 -> `sparse_pilot_metric`, else ValueError. Docstring of the detector rewritten for
  the 21-pair comb; threshold comment adds the new noise measurement (60 s white noise:
  0.0076 peak vs 0.020 for the 10-pair comb; threshold 0.06 kept).
- `hf_dsstv/modem/frames.py`: comments/docstrings only (3-symbol aliases, 68 mod 3 = 2
  grid argument, buffer ~8.2 s, `_geometry` default = spacing 3). The module constants
  `KEEP`, `LOOKAHEAD`, `NEED_AFTER_START`, `FLUSH_PAD` were already computed from the
  sync constants, so they follow (3056 / 60559 / 28992 / 91247 samples); the
  `_geometry` self-check now asserts them for spacing 3.
- `hf_dsstv/modem/ofdm_rx.py`: module-level default rows `_R5` renamed `_R0` (default
  layout, 23 known rows, asserted); docstring row counts 58/12/13 -> 68/22/23; former
  layout described as the experiment; `_pair_cfo` note on 3-symbol pairs.
- `hf_dsstv/modem/ofdm_tx.py`: docstrings/comments only (68 symbols, 28904 samples).
- `hf_dsstv/session/arq_config.py`: `rx_latency_s` 3.0 -> 3.5 s, with the measurement in
  the docstring (see "Timing" below); timer table and hard bound updated.
- `hf_dsstv/session/arq_receiver.py`: docstring timer values.

Not changed, checked: `station/engine.py` (`estimate_broadcast_s` uses `frame_seconds`),
`picture/transfer.py` (`estimate_airtime_s` uses `params.FRAME_SECONDS`), `tools/__main__.py`
(airtime uses `FRAME_SECONDS`), `ui/*` (airtime via the station), `station/live.py`
(no frame-sized values), CW-ID (`CW_GAP_S` 1.0 s and the CW reply wait are counted from
frame end / decode, not frame length; the CW-tail regression passes with a dense
fixture), `station/loopback.py` (`BROADCAST_GRACE_S` 15 s covers the 4 s decode latency).
Receiver buffers are sized from the layout geometry (`_geometry`), so nothing in the
sync search was sized for one old frame by hand.

## Timing (task step 2)

Measured frame end -> decode with 50 ms feeds (scratch script, ROBUST, awgn/moderate,
24 runs per case): former 1.37 s (frame after silence) / 3.28-3.32 s (later burst frames);
dense 1.99 s / 3.92-3.96 s. The latency grows because the search lookahead grows with the
comb span (+0.64 s). `rx_latency_s` (L) enters every wait as 2L, covering two decodes:
- CONNECT -> ACCEPT: 2 x 1.99 = 3.98 s.
- burst's last frame -> ACK: 3.96 + 1.99 = 5.95 s (the worst pair).
With L = 3.0 the worst pair would have had 0.05 s to spare (former: 1.31 s). L = 4.0
(the single worst case) gives 2.05 s but pushes the no-answer CONNECT sequence to 100.9 s,
over Ruling R8's 95 s. L = 3.5 keeps 1.05 s spare and gives 94.9 s in the loopback.
New timers: connect wait 11.61, silence 13.34, ACK wait 21.34, linger 49.90, idle
88.70, hard bound 649.90 s (were 10.08, 11.75, 18.75, 43.66, 77.75, 643.66).

## Tests changed and why

- `tests/modem/test_params.py`: frame length 58*424+72 -> 68*424+72 (= 28904, 3.613 s);
  layout 58 symbols / 12 pilots -> 68 / 22; "at most 5 between pilots" -> "exactly 3"
  (stricter).
- `tests/modem/test_ofdm_tx.py`: frame length and `symbol_cells` shape 58 -> 68.
- `tests/modem/test_frames.py`: `frame_seconds` 3.083 -> 3.613.
- `tests/modem/test_pilot_density.py` (rewritten): the old "default layout unchanged"
  tests now check the spacing-5 layout explicitly (same layout list, 58 / 24664, same
  six golden hashes, unchanged); new tests pin the default dense layout (68 / 28904, 22
  pilots at 4, 7, ..., 67, every profile spacing 3) and its six frame hashes (captured
  now; the TX code path is unchanged from the experiment), `with_pilot_spacing(p, 3)` is
  the identity, and a default receiver ignores spacing-5 frames. Round-trip and
  cross-layout tests kept for both spacings.
- `tests/modem/test_phase_tracking.py`: `test_phase_ramp_between_pilots` parametrised
  over spacing 3 and 5. With tracking off the residual must exceed 0.02 rad at spacing 5
  (as before) and 0.012 rad at spacing 3: the chord error of complex linear
  interpolation across a 1 rad pilot step is ~0.0166 rad at weight 1/5 but ~0.0136 rad
  at 1/3 (measured 0.025 vs 0.016), so dense pilots leave less to track. The "on" bound
  (< 0.01) is unchanged for both.
- `tests/modem/test_cw_tail_regression.py`: the fixture is a recorded spacing-5 over,
  which a default receiver no longer sees. Both tests now run on the old fixture with a
  spacing-5 receiver and on a new fixture
  `tests/fixtures/disconnect_over_cw_tail_dense_8k.wav`, regenerated the same way as the
  original (loopback seed 1, 20 dB, cw_id=True, caller's final Disconnect over, 8 kHz
  PCM_16), with the default receiver. Both decode with the full CW tail.
- `tests/modem/test_performance.py`: docstring only (3.61 s frame, 0.29 dB pad
  correction).
- `tests/modem/test_time_interp.py`: unchanged. Its golden hashes are keyed by spacing
  (5 and 3) and both still match; the tests that use the default profile
  (`test_unknown_method`, `test_wiener_reduces_mse_1hz`) now run at spacing 3 and pass
  (Wiener MSE still < 0.6 x linear).
- `tests/session/test_arq_sender.py`: frame 3.083 -> 3.613; rx latency 3.0 -> 3.5 in the
  derived formulas; expected timers 10.08/11.75/18.75/43.66/77.75 ->
  11.61/13.34/21.34/49.90/88.70; explicit-silence ACK wait 3 + 7 -> 3 + 2 x 3.5 + 1.
- `tests/session/test_arq_receiver.py`: idle 77.75 -> 88.70, hard bound 643.66 -> 649.90,
  silence 11.75 -> 13.34, linger 43.66 -> 49.90.
- `tests/station/test_loopback.py`:
  - `test_no_callee_fails_cleanly`: R8's `< 95 s` kept unchanged (94.9 s). The second
    check, `<= no_callee_bound_s() + 1.0`, failed by 0.14 s: the harness advances in
    0.1 s steps, and on_tx_done and the connect-wait expiry each land on the next step.
    With the 3.083 s frame that cost ~0.03 s per attempt, with 3.613 s it costs 0.17 s
    (fractional parts of F and the wait). Slack is now 0.3 s (first over start) + 6 x
    0.2 s (two steps per attempt), stated in the test.
  - `test_lost_final_ack_5kb`: `< 6 min` -> `< 6 min x FRAME_SECONDS / 3.083` (7.0 min).
    Measured 364.4 s; airtime of the run is 328.8 s, which alone grew 17 % with the frame.
    The bound now scales with the frame instead of being fixed for the old one.
- `tests/picture/test_transfer.py`: comments only (frame counts are layout-independent;
  the 5000-byte picture is now 6.38 min, inside the 4.5-6.5 min bound unchanged).

## Testing scripts and data

- `testing/reexport_grad.py` (new): re-exports `testing/sweep/grad_{mode}.wav` (see
  dense_default.md for why it recovers the band from the old WAVs). Old WAVs moved to
  `testing/sweep/sparse_wavs/`. Export record `testing/sweep/grad_dense_export.json`.
- `testing/sweep_wav.py`, `testing/sweep_realistic.py`: optional results-file argument
  (defaults unchanged). Outputs `results_dense.json`, `realistic_results_dense.json`,
  logs `sweep_dense_log.txt`, `realistic_dense_log.txt`. Old results untouched.
- `testing/pilot_density.py`: names spacing 5 explicitly (it compared `PILOT_SPACING`
  with `DENSE_PILOT_SPACING`, which would now both be 3); report text updated.
- `testing/dd_phase.py`, `phase_tracking.py`, `phase_baseline.py`, `time_interp.py` not
  changed: the first three use the default profiles, so a rerun now measures the dense
  layout; `time_interp.py` names its spacings explicitly.

## Docs

- `docs/superpowers/specs/2026-11-28-protocol-reference.md`: frame layout, symbol counts,
  frame time, sync comb, new throughput-per-mode table, timers.
- `docs/superpowers/plans/2026-11-28-stage3-six-modes-plan.md`: status line.
- `docs/perf/pilot_density.md`, `docs/perf/time_interp.md`: note that dense is the default.
- `docs/perf/dense_default.md` (new): old vs new tables.
- `docs/perf/plan1-baseline-dense.md` (new): `pytest -m perf` rewrites
  `docs/perf/plan1-baseline.md`; I restored that file to its 2026-11-28 content and kept
  the dense run here.

## Test totals

- Full default suite `pytest tests -q`: 897 passed, 1 skipped, 8 deselected (5 perf,
  3 hardware).
- Per folder: modem/link/picture 363 passed, 1 skipped (was 352 + 1: +11 tests from the
  parametrisations and new dense tests); station/sim 178 passed (was 178); session 211;
  ui/audio/rig/tools 136 passed (3 hardware deselected).
- `pytest tests/modem -m perf`: 5 passed (all four targets met).

## Results (brief; full tables in dense_default.md)

Lowest SNR, full picture, 4/5 seeds, former -> dense (dB):

| mode | awgn | good | moderate | poor | nvis | lowlat |
|---|---|---|---|---|---|---|
| ROBUST | -6.2 -> -6.4 | 0.7 -> -1.8 | -1.5 -> -1.8 | -2.3 -> -3.7 | -2.3 -> -4.0 | 0.9 -> -3.2 |
| STANDARD | -5.4 -> -5.4 | 0.9 -> 0.4 | 0.1 -> -0.2 | -1.2 -> -1.0 | -1.2 -> -1.0 | 0.9 -> -1.2 |
| PSK8 | -2.3 -> -2.3 | 3.7 -> 3.7 | 2.0 -> 1.5 | 0.9 -> 0.9 | 2.6 -> 0.9 | 4.2 -> 1.5 |
| FAST | -2.6 -> -2.6 | 3.9 -> 4.8 | 4.2 -> 2.9 | 3.4 -> 2.6 | 4.2 -> 2.6 | 5.9 -> 3.1 |
| HYPER | 3.1 -> 3.1 | 7.5 -> 6.4 | 9.4 -> 9.4 | 9.1 -> 8.3 | 10.2 -> 9.1 | fails -> 9.4 |
| QAM32 | 6.1 -> 6.1 | 8.6 -> 11.3 | 11.6 -> 10.8 | fails -> 10.8 | fails -> 12.4 | fails -> 17.6 |

Offsets 0 / +-15 / +-30 Hz at 20 dB moderate: 5/5 everywhere (unchanged).
Airtimes (s), former -> dense: ROBUST 98.7 -> 115.6, STANDARD 49.3 -> 57.8, PSK8/FAST
37.0 -> 43.4, HYPER 21.6 -> 25.3, QAM32 18.5 -> 21.7. Throughput -14.7 % for every mode
(e.g. HYPER 81.7 -> 69.7 B/s).

## Concerns

1. `good` channel (0.1 Hz): QAM32 +2.7 dB and FAST +0.9 dB worse at picture level (ROBUST
   2.5 dB better in the same sweep, so noisy), and a 50-frame frame-level check showed
   ROBUST/FAST/HYPER ~1 dB worse with dense, QAM32 equal. AWGN shows no loss, so this is
   not explained; realisations are not paired between layouts. Worth a paired check
   before thresholds are set.
2. `rx_latency_s` 3.0 -> 3.5 s is a judgement call: the true single worst case is 3.96 s,
   but 4.0 s breaks Ruling R8 (no-answer within 95 s). With 3.5 s R8 holds with 0.1 s to
   spare in the loopback (94.9 s); any further frame or latency growth breaks R8.
3. Two test bounds were rescaled for the longer frame (`test_lost_final_ack_5kb` 6 min ->
   7.0 min; the no-callee step-quantisation slack). The R8 95 s bound itself is unchanged.
4. Old recordings, the old CW-tail fixture and any WAV made before today do not decode
   with the default receiver (by design: one layout on air).
