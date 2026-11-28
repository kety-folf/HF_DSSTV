# Phase-error baseline (stage 3 Task 4b step 1)

Cells are `frame success / frames, EVM %` (EVM = RMS error of the equalised data cells
against the transmitted cells, relative to RMS cell amplitude; averaged over the frames
that were detected, in power).

Settings: AWGN channel, SNR 30 dB (2500 Hz noise bandwidth), centre 1500 Hz, 20 random frames per cell (payload seeds 1000+i, channel seeds 5000+i), each frame preceded and followed by 4000 zero samples, one fresh FrameReceiver per frame. Phase noise = random-walk (Wiener) phase on the analytic signal, in rad per sqrt(second) (`simulate(..., phase_noise=)`); the +/-5 Hz case is `freq_hz`, the +/-20 ppm case is `ppm`.

Rerun: `.\.venv\Scripts\python.exe testing\phase_baseline.py --frames 20 --moderate 0.3 --strong 1`

| profile | pn 0 | pn 0.3 | pn 1 | +5 Hz | -5 Hz | +20 ppm | -20 ppm |
|---|---|---|---|---|---|---|---|
| ROBUST | 20/20, 1.3% | 20/20, 7.2% | 20/20, 24.5% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% |
| STANDARD | 20/20, 1.3% | 20/20, 7.2% | 20/20, 24.4% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% |
| PSK8 | 20/20, 1.3% | 20/20, 7.2% | 20/20, 24.3% | 20/20, 1.4% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% |
| FAST | 20/20, 1.3% | 20/20, 7.2% | 20/20, 24.5% | 20/20, 1.4% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% |
| HYPER | 20/20, 1.3% | 20/20, 7.3% | 18/20, 24.1% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% |
| QAM32 | 20/20, 1.3% | 20/20, 7.2% | 2/20, 21.6% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% | 20/20, 1.3% |
