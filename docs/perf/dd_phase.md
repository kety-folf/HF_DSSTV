# Decision-directed phase correction on/off (stage 3 Task 4b step 3)

`ofdm_rx.DD_PHASE`: per data symbol, angle of sum w conj(d) z over the cells whose
nearest-point decision d is at least DD_GATE x dmin/2 from a decision boundary
(w = boundary distance / noise variance); the symbol is de-rotated by it before the
demap. PHASE_TRACKING off throughout. See `ofdm_rx._dd_phase`.

Rerun: `.\.venv\Scripts\python.exe testing\dd_phase.py --frames 20 --seeds 5 --per-seed 4`

## Frame success, AWGN 30 dB

Payload seeds 1000+i, channel seeds 5000+i, 4000 zero samples each side. Cells: `off | on`, success out of 20.

| profile | pn 0 | pn 0.3 | pn 1.0 |
|---|---|---|---|
| ROBUST | 20 \| 20 | 20 \| 20 | 20 \| 20 |
| STANDARD | 20 \| 20 | 20 \| 20 | 20 \| 20 |
| PSK8 | 20 \| 20 | 20 \| 20 | 20 \| 20 |
| FAST | 20 \| 20 | 20 \| 20 | 20 \| 20 |
| HYPER | 20 \| 20 | 20 \| 20 | 18 \| 19 |
| QAM32 | 20 \| 20 | 20 \| 20 | 2 \| 2 |

## Lowest SNR with >= 90% frame success

5 channel seeds x 4 frames = 20 frames per point, at least 18 must decode; bisection over -10..30 dB to 0.5 dB. SNR is `simulate`'s (frame plus 4000 zero samples each side, about 1.2 dB below the in-frame SNR); the same frames and noise for off and on.

| profile | awgn off | awgn on | awgn on-off | moderate off | moderate on | moderate on-off |
|---|---|---|---|---|---|---|
| ROBUST | -7.5 dB | -7.5 dB | +0.0 dB | -3.4 dB | -3.4 dB | +0.0 dB |
| STANDARD | -6.2 dB | -6.2 dB | +0.0 dB | -3.1 dB | -2.8 dB | +0.3 dB |
| PSK8 | -2.8 dB | -2.5 dB | +0.3 dB | 0.6 dB | 0.3 dB | -0.3 dB |
| FAST | -3.1 dB | -3.1 dB | +0.0 dB | 2.2 dB | 2.5 dB | +0.3 dB |
| HYPER | 3.1 dB | 3.1 dB | +0.0 dB | 7.8 dB | 7.8 dB | +0.0 dB |
| QAM32 | 5.9 dB | 6.2 dB | +0.3 dB | 11.2 dB | 11.2 dB | +0.0 dB |

## Notes

- Genie check (not part of the design): de-rotating each data symbol by its true common phase (from the known transmitted cells) gives 20/20 at pn 1.0 for both QAM32 and HYPER. So the per-symbol common phase is what fails these frames, and the limit is the estimator.
- Why DD does not get there: at pn 1.0 the per-symbol common phase is about 0.17 to 0.20 rad rms (peaks 0.4 to 0.5). For QAM32 the outer points cross a decision boundary at about 0.17 rad, so their first decisions are wrong or gated out. The estimate follows the true phase with a slope of only 0.05 to 0.1 (correlation 0.2 to 0.3); the residual drops from 0.17 to 0.16 rad rms.
- Injected per-symbol phase error of +/-0.1 rad (QAM32): decodes with DD off and on, at 30 dB and down to 8 dB (5/6 for both at 7 dB). DD removes the per-symbol phase (residual < 0.02 rad). At +/-0.25 rad both fail. No level was found where it decodes on and fails off.
- Acceptance: every mode reaches 90% on the moderate channel with DD on (thresholds unchanged from off, -0.3 to +0.3 dB), and the clean-channel cost is 0 to 0.3 dB. But it gives no measurable gain at pn 1.0 (QAM32 2 -> 2, HYPER 18 -> 19). **Default: OFF.**
