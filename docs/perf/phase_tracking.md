# Phase tracking on/off (stage 3 Task 4b step 2)

`ofdm_rx.PHASE_TRACKING`: per-symbol common phase from the known rows (REF + pilots),
linear in symbol index, applied on top of the unchanged channel estimate (see
`ofdm_rx._cpe_correction`).

Rerun: `.\.venv\Scripts\python.exe testing\phase_tracking.py --frames 20 --seeds 5 --per-seed 4`

## Frame success and EVM, AWGN 30 dB

Same settings as `phase_baseline.md` (payload seeds 1000+i, channel seeds 5000+i,
4000 zero samples each side, fresh FrameReceiver per frame). Cells: `off | on`, each
`success/frames, EVM %`.

| profile | pn 0 | pn 0.3 | pn 1 | +5 Hz | -5 Hz | +20 ppm | -20 ppm |
|---|---|---|---|---|---|---|---|
| ROBUST | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 7.2% \| 20/20, 7.2% | 20/20, 24.5% \| 20/20, 24.5% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% |
| STANDARD | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 7.2% \| 20/20, 7.2% | 20/20, 24.4% \| 20/20, 24.4% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% |
| PSK8 | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 7.2% \| 20/20, 7.2% | 20/20, 24.3% \| 20/20, 24.3% | 20/20, 1.4% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% |
| FAST | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 7.2% \| 20/20, 7.2% | 20/20, 24.5% \| 20/20, 24.5% | 20/20, 1.4% \| 20/20, 1.4% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% |
| HYPER | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 7.3% \| 20/20, 7.3% | 18/20, 24.1% \| 18/20, 24.2% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% |
| QAM32 | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 7.2% \| 20/20, 7.2% | 2/20, 21.6% \| 1/20, 21.4% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% | 20/20, 1.3% \| 20/20, 1.3% |

## Lowest SNR with >= 90% frame success

5 channel seeds x 4 frames = 20 frames per point, at least 18 must decode; bisection over -10..30 dB to 0.5 dB (as `testing/sweep_wav.py`, in-process with `simulate`). SNR is `simulate`'s, i.e. measured over the frame plus 4000 zero samples each side (about 1.2 dB below the in-frame SNR); the same frames and noise for off and on.

| profile | moderate off | moderate on | moderate on-off | awgn off | awgn on | awgn on-off |
|---|---|---|---|---|---|---|
| ROBUST | -3.4 dB | -3.4 dB | +0.0 dB | -7.5 dB | -7.5 dB | +0.0 dB |
| STANDARD | -3.1 dB | -2.8 dB | +0.3 dB | -6.2 dB | -6.2 dB | +0.0 dB |
| PSK8 | 0.6 dB | 0.6 dB | +0.0 dB | -2.8 dB | -2.5 dB | +0.3 dB |
| FAST | 2.2 dB | 4.7 dB | +2.5 dB | -3.1 dB | -3.1 dB | +0.0 dB |
| HYPER | 7.8 dB | 10.6 dB | +2.8 dB | 3.1 dB | 3.1 dB | +0.0 dB |
| QAM32 | 11.2 dB | 13.1 dB | +1.9 dB | 5.9 dB | 5.9 dB | +0.0 dB |
