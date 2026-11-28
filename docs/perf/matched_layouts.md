# Matched layout comparison: pilot every 5th vs every 3rd symbol

Both layouts see the same fading realisation and the same noise sequence in every
trial (testing/matched_layouts.py). 200 trials per point, SNR grid in 0.5 dB steps.
SNR is in-frame (transmit power over the frame, noise in 2500 Hz), about 1.2 dB above
the `simulate` SNR of pilot_density.md. At equal SNR the dense frame spends 0.69 dB
more energy per info bit.
Run time 66.9 min.

## Frame-success thresholds and paired per-trial difference

50% / 90% = lowest SNR from which that share of trials decode (interpolated).
Per-trial: each trial's own threshold (lowest grid SNR from which it decodes at
every higher SNR); 'dense minus sparse' is the median and mean of the paired
difference over trials where both decode somewhere on the grid, with a bootstrap
95% interval of the mean. 'dense worse / better' counts trials whose own threshold
is higher / lower with the dense layout. Failures: frames lost (not detected or
header rejected) / bad (wrong payload) at the sparse layout's 90% SNR, summed over trials.

| mode | channel | sparse 50% / 90% | dense 50% / 90% | dense minus sparse, median / mean [95%] | dense worse / same / better | fails at sparse 90%: sparse lost/bad, dense lost/bad |
|---|---|---|---|---|---|---|
| ROBUST | awgn | -7.89 / -5.17 | -8.13 / -5.25 | +0.00 / -0.17 [-0.26, -0.07] | 38 / 82 / 80 | 18/0, 17/0 (at -5.0 dB) |
| ROBUST | good | -6.91 / 5.00 | -7.22 / 4.50 | +0.00 / -0.17 [-0.25, -0.09] | 25 / 109 / 66 | 20/0, 16/0 (at 5.0 dB) |
| ROBUST | moderate | -4.75 / 0.00 | -4.84 / 0.38 | +0.00 / -0.09 [-0.23, +0.07] | 58 / 60 / 82 | 20/0, 23/0 (at 0.0 dB) |
| STANDARD | awgn | -5.47 / -4.67 | -5.76 / -5.01 | +0.00 / -0.24 [-0.33, -0.17] | 32 / 74 / 94 | 12/1, 12/0 (at -4.5 dB) |
| STANDARD | good | -5.75 / 7.67 | -5.94 / 8.00 | +0.00 / -0.10 [-0.17, -0.03] | 48 / 75 / 77 | 17/4, 21/0 (at 7.5 dB) |
| STANDARD | moderate | -2.89 / 0.64 | -3.03 / 0.35 | +0.00 / -0.11 [-0.23, +0.02] | 61 / 49 / 90 | 19/3, 17/0 (at 0.5 dB) |
| PSK8 | awgn | -2.31 / -1.67 | -2.41 / -1.86 | +0.00 / -0.12 [-0.20, -0.05] | 49 / 68 / 83 | 0/8, 0/2 (at -1.5 dB) |
| PSK8 | good | -2.58 / 10.50 | -2.93 / 10.50 | +0.00 / -0.06 [-0.14, +0.02] | 58 / 66 / 76 | 18/2, 17/3 (at 10.5 dB) |
| PSK8 | moderate | -0.07 / 3.32 | -0.06 / 2.89 | -0.25 / -0.12 [-0.26, +0.02] | 66 / 34 / 100 | 6/10, 9/5 (at 3.5 dB) |
| FAST | awgn | -2.65 / -2.04 | -2.75 / -2.17 | +0.00 / -0.10 [-0.18, -0.04] | 49 / 79 / 72 | 0/15, 0/5 (at -2.0 dB) |
| FAST | good | -2.83 / 14.62 | -3.10 / 14.50 | +0.00 / -0.03 [-0.13, +0.07] | 65 / 60 / 75 | 13/8, 12/8 (at 14.5 dB) |
| FAST | moderate | 1.04 / 4.70 | 1.03 / 4.50 | +0.00 / -0.10 [-0.25, +0.05] | 69 / 39 / 92 | 14/8, 14/6 (at 4.5 dB) |
| HYPER | awgn | 3.52 / 3.98 | 3.42 / 3.93 | +0.00 / -0.10 [-0.16, -0.04] | 42 / 87 / 71 | 0/17, 0/10 (at 4.0 dB) |
| HYPER | good | 3.25 / 20.50 | 3.19 / 19.75 | +0.00 / -0.16 [-0.24, -0.08] | 46 / 72 / 82 | 1/19, 0/13 (at 20.5 dB) |
| HYPER | moderate | 6.90 / 10.83 | 6.79 / 9.86 | +0.00 / -0.12 [-0.26, +0.03] | 70 / 32 / 98 | 4/14, 4/6 (at 11.0 dB) |
| QAM32 | awgn | 6.45 / 6.98 | 6.33 / 6.88 | +0.00 / -0.13 [-0.20, -0.07] | 43 / 78 / 79 | 0/17, 0/6 (at 7.0 dB) |
| QAM32 | good | 6.33 / 22.83 | 6.00 / 22.92 | +0.00 / -0.10 [-0.18, -0.01] | 56 / 69 / 75 | 0/18, 0/19 (at 23.0 dB) |
| QAM32 | moderate | 9.92 / 13.50 | 9.76 / 12.83 | +0.00 / -0.21 [-0.36, -0.05] | 64 / 38 / 98 | 5/15, 4/9 (at 13.5 dB) |
