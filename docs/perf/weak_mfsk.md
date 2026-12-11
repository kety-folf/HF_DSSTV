# Weak-signal mode prototype (M-FSK + LDPC)

How low can an HF_DSSTV mode go, and at what rate? A simulator-only spike, 2026-12-12.
Script: `testing/weak_mfsk.py` (testing/ is not in git). Raw results:
`testing/weak_mfsk.json`, `testing/weak_mfsk_x2.json`.

## Design (FT8-style)

- Noncoherent M-FSK, continuous phase, 6.25 baud, tones 6.25 Hz apart (orthogonal).
- One codeword per frame: the modem's existing rate-1/2 LDPC code (n = 672, k = 336).
  Coded bits randomly interleaved over the frame and Gray-mapped to tones.
- Three 7-symbol Costas sync blocks (start, middle, end; FT8's array, spread to every
  other tone for 16-FSK).
- Receiver: blind search of +-2 s and +-40 Hz on a 1/4-symbol, 1.5625 Hz spectrogram,
  best 8 sync candidates, first one whose LDPC syndrome checks. Soft metric: exact
  noncoherent ln I0(2 sqrt(Es E_k) / N), Es and N estimated per frame.
- Optional repetition: the same frame sent r times back to back, joint sync over all
  copies, LLRs added before decoding.

| Variant | Frame | Bandwidth | Info rate |
|---|---|---|---|
| 8-FSK | 245 symbols, 39.2 s | 50 Hz | 8.57 bps |
| 16-FSK | 189 symbols, 30.2 s | 100 Hz | 11.1 bps |
| 8-FSK x2 | 2 x 39.2 s | 50 Hz | 4.29 bps |

For comparison, ROBUST (OFDM BPSK, rate 1/2) carries about 93 bps.

## Results

SNR is in-frame transmit power over noise in 2500 Hz (the simulator scale of
matched_layouts.md). Thresholds are 50 % / 90 % frame success. Each trial has a random
time offset (+-1.5 s), frequency offset (+-30 Hz), and its own noise and fading. 30 trials
per point, 1 dB steps.

| Channel (ITU-R F.1487) | 8-FSK | 16-FSK | 8-FSK x2 |
|---|---|---|---|
| AWGN | **-19.5 / -19** | -18.5 / -17 | **-21.5 / -20** |
| good (0.5 ms, 0.1 Hz) | -17 / -15 | -16 / -14 | |
| moderate (1 ms, 0.5 Hz) | -16.5 / -16 | -16 / -14 | -20 / -19 |
| poor (2 ms, 1 Hz) | -17 / -15 | -16 / -15 | -20 / -19 |
| NVIS (7 ms, 1 Hz) | -16.5 / -15 | -15.5 / -14 | |
| low-lat moderate (2 ms, 1.5 Hz) | -16.5 / -15 | -15.5 / -15 | |

ROBUST needs about -6 dB on AWGN, so 8-FSK reaches about 13 dB lower at 1/11 of the rate.
That is about 2.5 dB more efficient per bit than ROBUST. Delay spread does not matter at
these symbol lengths, and Doppler up to 1.5 Hz costs only about 3 dB.

## What it means

- **About -19 dB on a clean channel and about -16.5 dB on fading channels**, at 8.6 bps,
  with no tuning.
- **Sending twice reaches about -21.5 dB (AWGN) and -20 dB (fading)** at 4.3 bps. It helps
  fading channels more (+3.5 dB), because the two copies fade differently. -22 dB would
  need about 4 copies, at about 2 bps.
- 16-FSK is about 1 dB worse for 30 % more rate: about the same energy per bit.
  8-FSK is the better choice when the aim is the lowest SNR.
- **Picture times at 8.6 bps** (42 bytes per 39 s frame, before fountain overhead):
  - 500-byte thumbnail: about 8 min
  - 3 KB picture: about 47 min
  - at x2: double these
- **Compared with FT8** (-21 dB at 6.1 bps): scaled to the same rate, this prototype is
  about 1 dB behind. FT8 gets that dB from its decoder (a-priori and multi-symbol metrics).

## Not done / open

- Only the decoder's syndrome check marks a frame good. A real mode needs a CRC.
- No drift. The simulator offset is fixed: 6.25 Hz tones tolerate maybe 1 Hz of drift
  over a 39 s frame. Real radios need testing.
- No picture or session layer. The frames would carry the existing fountain-coded
  picture bands, and connected mode would need a weak-signal CONNECT/ACK. The ARQ
  connect limit (95 s) is shorter than two frames.
- Possible gains:
  - a lower-rate code (1/3 or 1/4) instead of repetition
  - better Es estimation under fading
  - multi-candidate frequency refinement
  - a longer or better-placed sync
