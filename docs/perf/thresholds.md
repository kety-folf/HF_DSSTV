# Selection thresholds for the six modes (stage 3 Task 5, 2026-11-29)

> **Update (same day):** PSK8 and QAM32 are manual-only. `MANUAL_ONLY` in
> `hf_dsstv/session/profile_select.py` removes them from automatic choice (connect
> and in-transfer rate changes) until an on-air recording of each decodes. The
> threshold values below are unchanged. Wherever this file says a connect or a rate
> change lands on PSK8 or QAM32, read it as STANDARD (family A) or HYPER (family B)
> instead. The operator can still pick them by hand for a broadcast.

Dense pilot layout (68 symbols, 3.613 s), default receiver. Script:
`testing/thresholds.py` (raw data `testing/sweep/thresholds.json`, every table in
`testing/sweep/thresholds_tables.md`). 200 trials per point, 1 dB grid, -10..26 dB on
awgn and -10..40 dB on good / moderate / poor. Run time 49 min (12 processes).

Method: paired channels as in `testing/matched_layouts.py`. Trial j draws one fading
realisation and one noise sequence, used by every mode at every SNR. So for each
(channel, trial, SNR) we know, for all six modes at once, whether the frame decoded
and the SNR the receiver reported (`RxResult.snr_db`). Simulator SNR = in-frame SNR
(frame transmit power over noise in 2500 Hz), the scale of `matched_layouts.md`.

## (a) Simulator SNR to receiver-reported SNR

ROBUST frames that decode: median [10th, 90th percentile] of the reported SNR.

| sim SNR | awgn | good (0.1 Hz) | moderate (0.5 Hz) | poor (1 Hz) |
|---|---|---|---|---|
| -5 | -4.5 [-5.3, -4.0] | -2.7 [-5.9, -1.7] | -4.3 [-6.0, -3.1] | -4.8 [-5.8, -4.1] |
| 0 | 0.5 [-0.1, 0.9] | 1.9 [-3.9, 3.2] | 0.2 [-1.7, 1.8] | -0.6 [-1.5, 0.4] |
| 5 | 5.5 [5.0, 5.9] | 6.5 [-0.6, 8.2] | 5.0 [3.3, 6.7] | 3.2 [2.2, 4.2] |
| 10 | 10.5 [10.0, 10.8] | 10.9 [1.1, 13.1] | 9.6 [7.8, 11.3] | 5.7 [4.1, 6.9] |
| 15 | 15.5 [15.0, 15.8] | 15.9 [6.1, 18.1] | 13.5 [11.8, 15.2] | 6.9 [5.1, 8.4] |
| 20 | 20.4 [20.0, 20.8] | 20.9 [11.1, 23.1] | 16.3 [14.1, 18.3] | 7.3 [5.4, 9.0] |
| 25 | 25.4 [25.0, 25.8] | 25.9 [16.1, 28.1] | 17.6 [15.3, 20.1] | 7.4 [5.5, 9.2] |
| 30 | - | 30.9 [21.1, 33.1] | 18.3 [15.8, 21.0] | 7.5 [5.6, 9.3] |
| 40 | - | 40.8 [30.9, 43.0] | 18.5 [16.0, 21.5] | 7.5 [5.6, 9.3] |

- awgn: unbiased (+0.5 dB). good: unbiased in the median, wide spread (the slow fade
  moves the per-frame SNR itself). moderate: tracks to ~10 dB, then saturates at a
  median of 18.5 dB. poor: saturates at 7.5 dB (the channel change between pilots is
  counted as noise in `var_b`).
- The report hardly depends on the mode (per-mode medians within 0.5 dB once frames
  decode reliably; tables in `thresholds_tables.md`), so a report from any rung is
  on one scale.

## (b) Frame success against simulator SNR

SNR from which frame success stays >= 50 / 90 / 97 %.

| mode | awgn | good | moderate | poor |
|---|---|---|---|---|
| ROBUST | -8.1 / -5.2 / -3.6 | -7.3 / 4.3 / 5.8 | -4.8 / 0.3 / 3.2 | -5.7 / -1.3 / 2.0 |
| STANDARD | -5.6 / -5.0 / -3.7 | -5.9 / 8.0 / 8.9 | -3.0 / 0.5 / 3.4 | -3.1 / -0.7 / 1.8 |
| PSK8 | -2.5 / -1.7 / -1.2 | -2.9 / 11.0 / 12.5 | -0.1 / 2.9 / 4.7 | 0.1 / 1.8 / 3.0 |
| FAST | -2.6 / -2.1 / -2.0 | -3.1 / 14.7 / 16.2 | 1.0 / 4.3 / 5.8 | 1.5 / 3.3 / 4.8 |
| HYPER | 3.5 / 3.9 / 4.4 | 3.2 / 19.7 / 21.2 | 6.8 / 9.9 / 11.7 | 7.6 / 9.4 / 10.6 |
| QAM32 | 6.4 / 6.9 / 7.0 | 6.0 / 22.9 / 23.9 | 9.7 / 12.8 / 15.0 | 11.0 / 13.0 / 14.8 |

Every mode reaches 100 % at the top of the grid on every channel (no error floor).
AWGN gaps at 97 %: STANDARD-ROBUST 0, PSK8-STANDARD 2.5, HYPER-FAST 6.4 (6 in the old
sweep), QAM32-HYPER 2.6 dB.

## (c) P(mode decodes | receiver's report on the rung below or on ROBUST)

What the receiver has when it chooses: the report of a CONNECT (ROBUST) frame, or of
the data frames of the current rung. Paired data: at every (trial, SNR) where the
reference frame decoded, its report is binned (1 dB); the entry is the share of
those points where the target mode decoded on the same channel. Excerpt (all bins in
`thresholds_tables.md`); n per cell is 150-1600.

| target given reference, report bin | awgn | good | moderate | poor |
|---|---|---|---|---|
| STANDARD given ROBUST, -2..-1 | 1.00 | 0.95 | 0.91 | 0.99 |
| STANDARD given ROBUST, -1..0 | 1.00 | 0.99 | 0.98 | 1.00 |
| PSK8 given STANDARD, 2..3 | 1.00 | 0.99 | 0.96 | 0.99 |
| PSK8 given STANDARD, 3..4 | 1.00 | 1.00 | 0.99 | 1.00 |
| FAST given ROBUST, 4..5 | 1.00 | 0.92 | 0.97 | 1.00 |
| FAST given ROBUST, 7..8 | 1.00 | 0.98 | 1.00 | 1.00 |
| HYPER given FAST, 9..10 | 1.00 | 0.92 | 0.96 | 1.00 |
| HYPER given FAST, 12..13 | 1.00 | 0.97 | 1.00 | 1.00 |
| QAM32 given HYPER, 12..13 | 1.00 | 0.94 | 0.98 | 1.00 |
| QAM32 given HYPER, 15..16 | 1.00 | 0.97 | 1.00 | 1.00 |
| QAM32 given ROBUST, 15..16 | 1.00 | 0.97 | 1.00 | 1.00 |

The good channel (slow 0.1 Hz fade, 0.5 ms delay) is the binding one: its slow
frequency-selective fades leave the total SNR report high while one part of the band
is notched, which the high-order modes do not survive. On poor the report is so
pessimistic that any mode decodes once the report is above ~7 dB.

Lowest report X from which every bin is at the target (`choose()` in the script):

| mode (reference) | target 90 % awgn / good / moderate | 95 % | 97 % |
|---|---|---|---|
| STANDARD (ROBUST) | -5 / -2 / -2 | -4 / -1 / -1 | -4 / -1 / -1 |
| PSK8 (STANDARD) | -1 / 1 / 2 | -1 / 2 / 2 | -1 / 2 / 3 |
| PSK8 (ROBUST) | -1 / 1 / 1 | -1 / 2 / 2 | -1 / 2 / 3 |
| FAST (ROBUST) | -2 / 4 / 4 | -1 / 6 / 4 | -1 / 7 / 4 |
| HYPER (FAST) | 4 / 9 / 9 | 5 / 11 / 9 | 5 / 12 / 10 |
| HYPER (ROBUST) | 4 / 9 / 9 | 5 / 11 / 9 | 5 / 12 / 10 |
| QAM32 (HYPER) | 7 / 11 / 11 | 8 / 13 / 12 | 8 / 15 / 12 |
| QAM32 (ROBUST) | 7 / 12 / 11 | 8 / 14 / 12 | 8 / 15 / 12 |

## Rule and chosen thresholds (receiver scale)

T(mode) = the lowest receiver-reported SNR from which the mode's frame decodes in at
least 97 % of cases in every 1 dB report bin, on the worst of awgn, good and moderate,
with the report taken both from the rung below and from a ROBUST frame (CONNECT),
**plus 3 dB margin**. ROBUST stays -inf.

This keeps the existing rule's pieces (97 % frame success, a gap measured against
the mode below, 3 dB margin) but measures on the receiver's scale directly and
conditions on what the receiver can see, so the estimator's bias and saturation on
fading are built in rather than corrected by hand. The margin covers drift between
the measurement and the transfer, real-radio estimator differences, and sampling
error (n ~200 per bin: a 97 % cell has a binomial 95 % interval of about +-2.5 %).

| mode | old | 97 % report (worst channel) | new | change |
|---|---|---|---|---|
| ROBUST | -inf | - | -inf | - |
| STANDARD | 6 | -1 (good, moderate) | **2** | -4 |
| PSK8 | 14 (placeholder) | 3 (moderate) | **6** | -8 |
| FAST | 14 | 7 (good) | **10** | -4 |
| HYPER | 23 | 12 (good) | **15** | -8 |
| QAM32 | 29 (placeholder) | 15 (good) | **18** | -11 |

Why the old values were too high: STANDARD/FAST/HYPER were set on the 58-symbol
layout with gaps measured on the simulator scale and then a further allowance for
the report reading low on moderate. Conditioning on the report removes the need for
that allowance. Old HYPER 23 and QAM32 29 were above the moderate channel's
saturated report (median 18.5, 90th percentile 21.5), so a moderate path could never
reach them even at 40 dB, although HYPER decodes 100 % there from a report of 11.

Checks against fading:
- In the report bin at each new threshold every mode decodes at 1.00 on awgn,
  moderate and poor, and at 0.99-1.00 on good (FAST 10..11: 0.99).
- moderate: HYPER (15) is reached at sim SNR ~15 and above; QAM32 (18, up at 19)
  only on the upper half of the saturated reports, so a moderate link oscillates
  between HYPER and QAM32 at high SNR; both decode there (100 %).
- poor: reports saturate at 7.5 dB, so a poor path stays at PSK8 in family A (FAST 10
  is out of reach) even though FAST/HYPER decode there. Safe, but slow; fixing the
  estimator (var_b counting channel change) would unlock it.

## Behaviour changes

- Connect with the default family-B offer: report >= 10 gives family B (FAST / HYPER
  at 15 / QAM32 at 18), below 10 falls back to family A, now at PSK8 for 6..10, STANDARD
  for 2..6, ROBUST below 2. Previously PSK8 = FAST = 14, so PSK8 was never chosen at
  connect from a B offer; now a 6-10 dB path gets PSK8 instead of STANDARD (old
  offer 3 cannot offer PSK8, so it still gives STANDARD there).
- `rate.RateSelector`: up when two reports in a row are >= next threshold + 1 dB, down
  when one is < current threshold - 1 dB; unchanged logic, new numbers.
