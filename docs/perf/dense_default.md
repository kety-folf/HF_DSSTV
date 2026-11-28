# Dense pilot layout as the protocol default (2026-11-29)

Operator decision: the dense layout of `docs/perf/pilot_density.md` (a pilot on every
3rd symbol) is the protocol default for all six modes. One layout on air; receivers
search one pattern. Protocol version change (with the 5-bit mode header and the
thumbnail removal). `TIME_INTERP` stays `linear`, `TIME_INTERP_VAR` `off`,
`PHASE_TRACKING` and `DD_PHASE` off.

**Update (matched test, `docs/perf/matched_layouts.md`):** the ~1 dB loss on the
quiet (good, 0.1 Hz) channel noted below was an artefact of the two layouts getting
different fading draws. With identical fading and noise per trial (200 trials per
point, testing/matched_layouts.py), the dense layout is 0.03 to 0.24 dB better on
average in every mode on awgn, good and moderate; no mode is worse.

## Layout

| | former (spacing 5) | default now (spacing 3) |
|---|---|---|
| symbols per frame | 58 | 68 |
| samples / frame time | 24664 / 3.083 s | 28904 / 3.613 s |
| pilots / known rows (REF + pilots) | 12 / 13 | 22 / 23 |
| data symbols / cells | 42 / 672 | 42 / 672 |
| pilot spacing in time | 0.265 s | 0.159 s |
| detector comb | 10 pairs, lag 2120 samples | 21 pairs, lag 1272 samples |
| refine span | 21624 samples | 27136 samples |
| receiver lookahead | 51231 samples (6.4 s) | 60559 samples (7.6 s) |
| receiver buffer peak | ~57700 samples (7.2 s) | ~65300 samples (8.2 s) |

The former layout is still buildable for experiments: `params.with_pilot_spacing(p, 5)`
and `FrameReceiver(pilot_spacing=5)` (bit-identical to the old on-air frames and
receiver output, checked by golden hashes in `tests/modem/test_pilot_density.py` and
`tests/modem/test_time_interp.py`). The default receiver does not decode spacing-5
frames and vice versa.

## Throughput (link payload)

Info bytes per frame = codewords x info bytes per codeword (packets including their own
headers). Picture rate = the 644-byte test band / its broadcast airtime (25 %
redundancy, header frames included).

| mode | info B/frame | B/s former | B/s dense | picture B/s former | picture B/s dense | change |
|---|---|---|---|---|---|---|
| ROBUST | 42 | 13.6 | 11.6 | 6.53 | 5.57 | -14.7 % |
| STANDARD | 84 | 27.2 | 23.2 | 13.06 | 11.14 | -14.7 % |
| PSK8 | 126 | 40.9 | 34.9 | 17.41 | 14.85 | -14.7 % |
| FAST | 126 | 40.9 | 34.9 | 17.41 | 14.85 | -14.7 % |
| HYPER | 252 | 81.7 | 69.7 | 29.84 | 25.46 | -14.7 % |
| QAM32 | 315 | 102.2 | 87.2 | 34.81 | 29.71 | -14.7 % |

## Test WAVs and airtimes

`testing/sweep/grad_{mode}.wav`: 160x120 gradient, WebP quality 10, `--strips 120` (one
644-byte band), call ZL1AAA, 25 % redundancy, as the earlier CLI export. The source PNG
was not kept, so `testing/reexport_grad.py` recovered the band and header from the old
WAVs (spacing-5 receiver) and rebuilt the audio through the CLI's own export path
(`strip_header`, `plan_broadcast`, `tools._write_plans`): identical payload and frame
count, only the layout differs. Old WAVs: `testing/sweep/sparse_wavs/`. Export details:
`testing/sweep/grad_dense_export.json`.

| mode | frames | airtime former | airtime dense |
|---|---|---|---|
| ROBUST | 32 | 98.7 s | 115.6 s |
| STANDARD | 16 | 49.3 s | 57.8 s |
| PSK8 | 12 | 37.0 s | 43.4 s |
| FAST | 12 | 37.0 s | 43.4 s |
| HYPER | 7 | 21.6 s | 25.3 s |
| QAM32 | 6 | 18.5 s | 21.7 s |

## Full-picture thresholds

Lowest SNR (dB in 2500 Hz, `simulate`'s scale: measured over the whole WAV including
0.5 s silence each side) at which the CLI completes the picture for at least 4 of 5
noise/channel seeds; bisection -10..25 dB (about 0.3 dB resolution). `testing/sweep_wav.py`
-> `testing/sweep/results_dense.json`, `testing/sweep_realistic.py` ->
`testing/sweep/realistic_results_dense.json` (former: `results.json`,
`realistic_results.json`). Negative change = the dense layout decodes at lower SNR.

| mode | awgn | good | moderate | poor | nvis | lowlat_moderate |
|---|---|---|---|---|---|---|
| ROBUST | -6.2 -> -6.4 (-0.2) | 0.7 -> -1.8 (-2.5) | -1.5 -> -1.8 (-0.3) | -2.3 -> -3.7 (-1.4) | -2.3 -> -4.0 (-1.7) | 0.9 -> -3.2 (-4.1) |
| STANDARD | -5.4 -> -5.4 (0.0) | 0.9 -> 0.4 (-0.5) | 0.1 -> -0.2 (-0.3) | -1.2 -> -1.0 (+0.2) | -1.2 -> -1.0 (+0.2) | 0.9 -> -1.2 (-2.1) |
| PSK8 | -2.3 -> -2.3 (0.0) | 3.7 -> 3.7 (0.0) | 2.0 -> 1.5 (-0.5) | 0.9 -> 0.9 (0.0) | 2.6 -> 0.9 (-1.7) | 4.2 -> 1.5 (-2.7) |
| FAST | -2.6 -> -2.6 (0.0) | 3.9 -> 4.8 (+0.9) | 4.2 -> 2.9 (-1.3) | 3.4 -> 2.6 (-0.8) | 4.2 -> 2.6 (-1.6) | 5.9 -> 3.1 (-2.8) |
| HYPER | 3.1 -> 3.1 (0.0) | 7.5 -> 6.4 (-1.1) | 9.4 -> 9.4 (0.0) | 9.1 -> 8.3 (-0.8) | 10.2 -> 9.1 (-1.1) | fails -> 9.4 |
| QAM32 | 6.1 -> 6.1 (0.0) | 8.6 -> 11.3 (+2.7) | 11.6 -> 10.8 (-0.8) | fails -> 10.8 | fails -> 12.4 | fails -> 17.6 |

Frequency offsets (moderate, 20 dB, 0 / +-15 / +-30 Hz): 5/5 for every mode and offset,
as before.

## Observations

- AWGN: unchanged within the bisection step for every mode (ROBUST -0.2 dB), although
  the pilots now take 22 of 68 symbols. At equal SNR (power) the data cells have the
  same SNR in both layouts; the dense layout costs airtime, not SNR.
- Doppler-limited channels gain most, as the frame-level experiment predicted:
  lowlat_moderate (1.5 Hz) -2.1 to -4.1 dB for ROBUST/STANDARD/PSK8/FAST, and HYPER and
  QAM32 now complete there (9.4 and 17.6 dB). NVIS (1 Hz) -1.1 to -1.7 dB except
  STANDARD (+0.2); QAM32 now completes on poor (10.8 dB) and NVIS (12.4 dB). Every mode
  now completes a picture on every channel tested.
- Moderate (0.5 Hz) and poor (1 Hz): 0 to -1.4 dB, except STANDARD poor +0.2 dB (inside
  the step).
- Surprising: the `good` channel (0.5 ms, 0.1 Hz) is mixed, -2.5 dB (ROBUST) to +2.7 dB
  (QAM32), +0.9 dB for FAST. With 0.1 Hz fading a 22-116 s file sees only a few slow
  fades, and the realisations are not paired between layouts (the Watterson taps are
  drawn for the signal length, which differs), so 5 seeds give a noisy picture-level
  figure. A frame-level check on `good` with the `testing/pilot_density.py` harness
  (10 seeds x 5 frames, >= 45/50 frames, in-frame SNR equal for both layouts) gave
  former -> dense: ROBUST -6.6 -> -5.6, FAST 3.1 -> 4.4, HYPER 7.8 -> 9.1, QAM32
  11.9 -> 11.9 dB, i.e. about 1 dB worse for three modes on this near-static channel,
  where AWGN shows no loss. Not explained yet; one candidate is that the 17 % longer
  frame spans more of the slow fade (`simulate` normalises power over the whole input).
  Worth a paired (same tap realisation) comparison before the thresholds are set.
- Per throughput, the gain on fast-fading paths outweighs the 14.7 % airtime cost where
  it lets a faster mode work: on lowlat_moderate the fastest mode that completes moves
  from FAST (5.9 dB, 40.9 B/s former) to HYPER (9.4 dB, 69.7 B/s); on poor and NVIS
  QAM32 (87.2 B/s) now works. On AWGN and slow fading the dense layout is a straight
  14.7 % throughput loss.
- Detector: the 21-pair comb averages more noise; 60 s of white noise peaks at 0.0076
  in the smoothed metric (10-pair comb: 0.020), threshold 0.06 unchanged; no frames
  decoded from 60 s of noise with either layout.

## Receiver latency and ARQ timers

Frame end -> frame returned by `FrameReceiver` (50 ms feeds, ROBUST, awgn and moderate):

| case | former | dense |
|---|---|---|
| frame after silence (single-frame over) | 1.37 s | 1.99 s |
| later frames of a burst, last one included | 3.28-3.32 s | 3.92-3.96 s |
| frames 1.3 s apart | 1.98-2.00 s | 2.62-2.66 s |

`ArqConfig.rx_latency_s` 3.0 -> 3.5 s (see `session/arq_config.py`): the worst pair in
one wait (a burst's last frame + a single-frame reply) is 5.95 s, covered by 2L = 7.0 s
with 1.05 s to spare (former: 4.69 s vs 6.0 s, 1.31 s). Timers now: connect wait 11.61 s
(10.08), silence 13.34 s (11.75), ACK wait 21.34 s (18.75), linger 49.90 s (43.66), idle
88.70 s (77.75), receiver hard bound 649.90 s (643.66). The no-answer CONNECT sequence
takes 94.9 s in the loopback, just inside Ruling R8's 95 s (L = 4.0 s would give 100.9 s).

## Frame-level perf sweep

`pytest -m perf` (100 frames per point, in-frame SNR) with the dense layout:
`docs/perf/plan1-baseline-dense.md`. All four targets met.
