# HF_DSSTV protocol reference (as implemented, 2026-11-28)

This describes what the code does now. The design intent is in
`2026-11-27-hf-dsstv-design.md`; this file is the wire-level reference. Where the
two disagree, the code and this file win, and the design should be updated.

Source files are given in brackets so a reader can check each claim.

## 1. Physical layer (modem)

- **Audio:** 8 kHz real, carried through a 48 kHz sound card path. Centre 1500 Hz by default.
- **OFDM:** 16 carriers, 25 Hz spacing (400 Hz occupied), FFT 320, cyclic guard 104
  samples, 53 ms symbols. Outer carriers sent 6 dB down. [`modem/params.py`]
- **Frame (dense pilot layout, protocol default for all six modes since 2026-11-29):**
  68 symbols = 28904 samples (68 x 424 + 72 tail) = 3.613 s. Two preamble symbols
  (Schmidl-Cox, then a reference), two header symbols, then a pilot on every third
  symbol: pilot, 2 data, pilot, ..., 2 data, pilot. 22 pilots (rows 4, 7, ..., 67),
  42 data symbols = 672 data cells (unchanged), 23 known rows for the channel
  estimate (REF + 22 pilots), at most 2 data symbols (0.159 s) between known rows.
  One layout on air; the header does not carry it, and receivers search one pattern.
  This replaces the 58-symbol / 3.083 s frame (pilot every fifth symbol, 12 pilots)
  and is not compatible with it (protocol version change, together with the 5-bit
  mode header and the thumbnail removal). The old layout is still buildable for
  experiments (`with_pilot_spacing(p, 5)`, `FrameReceiver(pilot_spacing=5)`); nothing
  in the station uses it. [`modem/params.py: symbol_layout, PILOT_SPACING`]
- **Frame header:** 5 information bits, all 32 rows of the order-32 Hadamard matrix
  over 32 cells, scrambled with a fixed mask. Information value
  `profile_id * 4 + frame_class`, profile id 0-5 (4 and 5 reserved for the stage-3
  profiles; the receiver drops ids it does not implement). Frame class: 0 DATA,
  1 CONTROL, 2 HEADER; class 3 is reserved. Accepted at confidence 0.56 or more.
  [`link/frame_header.py`]
- **Sync:** pilot-comb detection (21 pilot pairs at a lag of 3 symbols = 1272 samples),
  then a peak refinement over 27136 samples. The peak is chosen from raw |Q| on the
  comb grid, with the energy-normalised comb peak as a fallback candidate; candidates
  are the peak and its +/-1, +/-2 comb aliases (3-symbol steps). A spacing-5 frame
  gives no comb response (pilot rows 4 mod 5 vs 1 mod 3).
  [`modem/sync.py: comb`, `modem/frames.py: FrameReceiver._detect`]

### Frame time and throughput per mode (dense layout)

Info bytes per frame = codewords x info bytes per codeword (link payload including
packet headers). Throughput = info bytes / frame time. Former 58-symbol frame in
brackets; the dense frame carries the same data in 17.2% more time (throughput -14.7%).

| mode | info B/frame | frame time | B/s | bit/s |
|---|---|---|---|---|
| ROBUST | 42 | 3.613 s (3.083) | 11.6 (13.6) | 93 (109) |
| STANDARD | 84 | 3.613 s (3.083) | 23.3 (27.2) | 186 (218) |
| PSK8 | 126 | 3.613 s (3.083) | 34.9 (40.9) | 279 (327) |
| FAST | 126 | 3.613 s (3.083) | 34.9 (40.9) | 279 (327) |
| HYPER | 252 | 3.613 s (3.083) | 69.7 (81.7) | 558 (654) |
| QAM32 | 315 | 3.613 s (3.083) | 87.2 (102.2) | 698 (817) |

Measured full-picture thresholds and airtimes with the dense layout:
`docs/perf/dense_default.md`.

### Profiles

| id | name | bits/cell | LDPC rate | codewords/frame | info bytes/frame | fountain symbol | selection threshold (dB, receiver scale) |
|---|---|---|---|---|---|---|---|
| 0 | ROBUST | 1 (BPSK) | 1/2 | 1 | 42 | 32 B | any (floor) |
| 1 | STANDARD | 2 (QPSK) | 1/2 | 2 | 84 | 32 B | 6 |
| 2 | FAST | 2 (QPSK) | 3/4 | 2 | 126 | 48 B | 14 |
| 3 | HYPER | 4 (16-QAM) | 3/4 | 4 | 252 | 48 B | 23 |

- LDPC is the 802.11ad construction, n = 672, Z = 42, normalised min-sum, max 50 iterations.
- Coded bits are whitened with a DVB-S PRBS (1 + x^14 + x^15) and interleaved per frame.
- HYPER uses Gray-labelled 16-QAM with exact per-bit LLRs. [`modem/mapping.py`]
- Thresholds: [`session/profile_select.py`]. The SNR estimator reads a few dB low on
  fading paths, so the thresholds are deliberately conservative.

### Measured performance

See `docs/perf/plan1-baseline.md`. Frame success 90% at about: ROBUST −4 dB clean /
−2 dB moderate fading; STANDARD −4 / 0 dB; FAST 0 / +4 dB; HYPER +4 / +10 dB (SNR in
2500 Hz). Echo tolerance: decodes a half-amplitude echo to 4 ms; equal-amplitude echoes
decode to 16 ms (ROBUST, FAST, HYPER), FAST fails at 32 ms.

## 2. Link layer (packets)

Packets are carried in the payload of a frame. Every packet is the profile's info
bytes long (42, or 63 for FAST and HYPER, padded), and holds:

    type (1) | transfer_id (1) | index (2) | payload | CRC-16

[`link/packets.py`]

| type | name | purpose |
|---|---|---|
| 1 | IMAGE_HEADER | Full header (index 0 only; no thumbnail) |
| 2 | DATA | Fountain-coded picture symbol |
| 3 | CONNECT | Connected mode: request |
| 4 | ACCEPT | Connected mode: accept, with the chosen profile |
| 5 | ACK | Connected mode: progress or completion |
| 6 | DISCONNECT | Ends a session, with a reason |
| 7 | COMPACT_HEADER | Compact header repeated for late joiners |
| 8 | OVER | Burst length, so the receiver knows when the over ends |

Callsigns are packed into 8 bytes each (`pack_callsign`); a control message is
`from(8) | to(8) | fields`.

### Control messages [`link/control.py`]

- **CONNECT:** attempt (1), max_profile_id (1). The sender offers up to HYPER.
- **ACCEPT:** profile_id (1), snr_db (signed 1). The receiver picks the profile from
  its measured connect SNR, capped at the offered maximum.
- **ACK:** received (2), needed (2), decoded flag (1), snr_db (signed 1). The SNR is the
  receiver's mean frame SNR over the burst. `received` and `needed` drive how many
  fresh packets the sender sends next.
- **DISCONNECT:** reason (1): DONE, ABORT, TIMEOUT, DECLINED, BLOCKED.
- **OVER:** frames_in_burst (1).

### Picture header

**Compact header (27 bytes)** [`picture/transfer.py`]:
from call (8) | to call (8) | codec (1, 1 = WebP) | width (2) | height (2) |
length (4) | strip_index (1) | strip_count (1, 0 = whole picture).

**Full header:** one IMAGE_HEADER packet (index 0) carrying the same 27 compact-header
fields. It fills one slot of a HEADER frame; the other slots carry the compact header.
A broadcast sends one full-header frame at the start and one after half of the data
frames. IMAGE_HEADER packets with any other index are ignored.

**No thumbnail on air** (stage 3 Task 1b, operator decision): the n_parts and
thumb_len fields and the thumbnail parts were removed. The receiving PC makes a
thumbnail from the decoded picture file (the GUI gallery scales the saved PNG down in
memory). This saves header air time on every transfer and leaves header space free.

## 3. Picture layer

- **Encoding:** WebP, quality set by the sender. Size presets from SMALL (160x120)
  up to QVGA (320x240).
- **Fountain code:** RaptorQ. Symbol size is fixed per profile family (32 B or 48 B,
  table above). Packets per picture: at least max(4k, k + 64).
- **Strips:** pictures can be sent as 16-row bands. Each band is its own transfer with
  transfer id `(base + index) & 0xFF`. A receiver that loses some bands still shows the
  rest; missing bands render black. No band carries a thumbnail. [`picture/strips.py`]

## 4. Session layer

### Broadcast (no acknowledgement)

The sender transmits the header and fountain packets in a fixed number of overs
(redundancy setting, default 25%), then sends a final over with a CW ID. The receiver
decodes what it hears and saves each band as it completes. [`session/broadcast.py`]

### Connected (ARQ)

1. Sender CONNECTs (busy-checked). Receiver ACCEPTs with a profile chosen from its
   connect SNR, or DISCONNECTs (DECLINED / BLOCKED).
2. Sender sends the header and a burst of fresh fountain packets. The receiver ACKs
   after each burst with its progress and SNR, or with decoded = true when the picture
   is complete.
3. **Dynamic rate:** after each ACK, the sender's `RateSelector` picks the profile for
   the next burst from the reported SNR. Climb one rung after two confirmations above
   the next threshold plus 1 dB; drop one rung when below the current threshold minus
   1 dB. [`session/rate.py`]
4. **Family limit:** a picture's rate stays in its symbol-size family, either
   {ROBUST, STANDARD} or {FAST, HYPER}. The family is set at connect. Changes across
   families are not applied mid-picture (fountain symbol size is fixed per picture).
5. The receiver answers a DONE DISCONNECT with a CW-only over, so both stations ID.

Timers (defaults, derived from frame time F = 3.613 s and receive latency L = 3.5 s)
[`session/arq_config.py`]: connect wait 11.61 s, silence 13.34 s, ACK wait 21.34 s,
linger 49.90 s, idle 88.70 s, pending 50 s. The transfer timeout scales with the
estimated airtime. (With the former 3.083 s frame and L = 3.0 s: 10.08, 11.75, 18.75,
43.66, 77.75 s.) A no-answer CONNECT sequence (6 attempts) ends after about 94 s.

## 5. Station and rig

- **Busy check:** a relative 3 dB rise plus an absolute 4 dB floor on the energy
  detector. Connect and CW IDs wait for a clear channel, with a cap. [`station/busy.py`]
- **CW ID:** at 5 wpm (peer speed assumed), 1 s gap; a CW-only over waits out the peer's
  CW. [`station/engine.py`, `station/cwid.py`]
- **Band segments:** transmissions are checked against `data/nz_segments.json` (14
  segments; DATA-R treated as USB). [`station/segments.py`]
- **Rig control:** flrig (XML-RPC, port 12345), rigctld (TCP 4532), serial RTS/DTR, or
  VOX. Only VOX is tested offline.

## 6. Testing status

- Full default suite: 705 passed (hardware tests opt-in).
- Modem performance sweep: `docs/perf/plan1-baseline.md`.
- Multipath echo tests: `tests/modem/test_multipath.py`.
- Connected and broadcast loopback: `tests/station/test_loopback.py`, 2-station,
  including the CW-ID case.
- Not yet tested live on air or on the Virtual Audio Cable (blocked by the microphone
  permission, see `2026-11-28-next-steps.md`).

## 7. Known limits

- A picture can't change its symbol family mid-transfer; a link that drops below 14 dB
  on FAST cannot fall back to STANDARD until the next picture.
- The receiver's SNR estimate reads a few dB low on fading paths.
- Only the moderate Watterson channel has been swept for fading.
- HYPER is untested on any channel beyond AWGN and moderate fading.
