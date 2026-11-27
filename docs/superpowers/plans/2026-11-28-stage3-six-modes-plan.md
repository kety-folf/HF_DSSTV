# Stage 3: six modes in two families (planning only, no builds yet)

Status: plan only. Nothing here is built. Each task is a step to take after the
on-air tests of the current modes are in.

## Goal

Six modes, in two symbol-size families of three, so a connected transfer picks a
family up front and then moves within it:

| Family | Modes (slow to fast) | Symbol size | Status |
|---|---|---|---|
| A | ROBUST (BPSK 1/2, 1 cw), STANDARD (QPSK 1/2, 2 cw), 8-PSK 1/2 (3 cw, new) | 32 B | ROBUST and STANDARD exist |
| B | FAST (QPSK 3/4, 2 cw), HYPER (16-QAM 3/4, 4 cw), 32-QAM 3/4 (5 cw, new) | 48 B | FAST and HYPER exist |

"cw" = LDPC codewords per frame (672 coded bits each). Information per frame:

| Mode | Bits/cell | Rate | cw/frame | Info bytes/frame |
|---|---|---|---|---|
| ROBUST | 1 | 1/2 | 1 | 42 |
| STANDARD | 2 | 1/2 | 2 | 84 |
| 8-PSK (new) | 3 | 1/2 | 3 | 126 |
| FAST | 2 | 3/4 | 2 | 126 |
| HYPER | 4 | 3/4 | 4 | 252 |
| 32-QAM (new) | 5 | 3/4 | 5 | 315 |

Both new modes keep the existing frame timing (58 symbols, 3.083 s) and the same
672 data cells per frame, so the band plan and the 25 Hz carrier spacing do not
change. Both new modes fit their family's symbol size, so the fountain code and
packet layout need no change.

## Assumptions to confirm

1. **Third family-A mode = 8-PSK, rate 1/2.** It gives 1.5x STANDARD and 3x ROBUST.
   Alternatives: QPSK 2/3 (about 1.33x STANDARD, 2 cw per frame) or 8-PSK 2/3 (about
   2x STANDARD). 8-PSK 2/3 needs a different code rate, so it is a bigger change.
2. **Two families of three modes each.** The operator picks the family to suit the
   band conditions (the slower family for weak or noisy paths, the faster one for
   open bands). Within the chosen family, dynamic speed moves between its three
   modes. Confirmed by the operator.
3. **Broadcast** keeps the operator's chosen mode, as now (any of the six).

## Problem to solve first: the frame header

The frame header carries `profile_id * 4 + frame_class` in a 16-row Hadamard code
(4 information bits, `link/frame_header.py`). Six profiles with three frame classes
needs values up to 5*4+2 = 22, which does not fit 4 bits. The header must grow.

- Option H1: 5 information bits (32 Hadamard rows, 64 chips). Cost: a longer
  header, and the detection threshold and correlation numbers must be re-measured.
- Option H2: keep the 32-cell header and send the family and mode in two steps,
  for example a family bit in the header and the mode in the first packet.
  Cost: a receiver needs a packet before it knows the mode.

Recommendation: H1, because each frame then stands alone and the receiver never
waits for a packet. The operator agreed the header can grow. Decide H1 or H2 before
the header task starts.

## Tasks

### Task 1: header for six modes
- Choose H1 or H2 (see above).
- Re-measure header false-alarm and missed-detection rates over noise, the same way
  the 0.56 threshold was set. Keep the claim on the number of rows, not on
  the threshold, unless the measurement needs a change.
- Tests: encode and decode all six profiles and all frame classes; a reserved value
  is rejected.

### Task 1b: drop the thumbnail from the picture header (operator decision)
- Drop the thumbnail from the protocol: the IMAGE_HEADER thumbnail parts, the
  n_parts and thumb_len fields, and the `ThumbnailReceived` / `RxThumbnail` events.
  The PC makes the thumbnail from the decoded file, so nothing is lost on the
  receiving side.
- Saves air time on every transfer, and the header space is then free for the
  larger six-mode header.
- Impact to check: the sender's `header_packets` and the thumbnail-size check,
  `ImageHeader.thumbnail` and its users in `picture/`, the station events, and the
  GUI's thumbnail display (remove, or show the PC-made thumbnail instead).
- Tests: a picture still completes; the transfer airtime drops by the thumbnail's
  packets (measure with `tx`).

### Task 2: 8-PSK mapping (family A, new mode)
- Gray-labelled 8-PSK in `modem/mapping.py`, exact per-bit LLRs (same approach as
  16-QAM).
- Tests: unit power; labels map to distinct points; clean-channel LLR signs recover
  the bits.

### Task 3: 32-QAM mapping (family B, new mode)
- Cross 32-QAM (5 bits per cell, Gray-labelled), exact per-bit LLRs over 32 points.
- Tests as for 16-QAM; unit mean power.

### Task 4: profiles and frame layout
- Add the two profiles to `modem/params.py`: 8-PSK rate 1/2 with 3 cw, 32-QAM rate
  3/4 with 5 cw. Check the whitening sequence is long enough (5 cw = 3360 bits, so
  the PRBS length must cover it).
- Tests: loopback round trip for each new mode on a clean channel.

### Task 5: thresholds and sweeps
- Sweep frame success against SNR (AWGN and the moderate channel) for 8-PSK and
  32-QAM, using the method in `docs/perf/plan1-baseline.md`.
- Set the selection threshold with the same rule used for HYPER: the gap to the
  mode below, plus a margin, on the same scale as the existing table.
- Record the sweep in the plan file, not only in the test.
- Update the performance baseline.

### Task 6: family-aware selection
- Ladder within family A: ROBUST → STANDARD → 8-PSK.
- Ladder within family B: FAST → HYPER → 32-QAM.
- Connect: the receiver picks the family from its connect SNR (as now), capped
  at the offered family. The sender offers the family the operator chose.
- The connect message must carry the family choice. Check that its byte has room
  for six profile ids.
- Tests: the ladder never leaves its family mid-picture (existing family rule);
  the operator's family choice is respected.

### Task 7: operator controls
- Send tab: a family selector (A or B), and a "dynamic speed" switch. Broadcast
  uses one of the six modes.
- Settings: default family.
- Tests: the chosen family reaches the station.

### Task 8: multipath and noise tests
- Extend `tests/modem/test_multipath.py` to the two new modes, with the same
  echo delays.
- Decide the SNR for the noisy tests from Task 5, not from HYPER's.

### Task 9: on-air check
- Only after the mode passes the offline tests. Each new mode: one short
  transmission on an open band, recorded on a public KiwiSDR with the test script
  and decoded offline.
- Pass: the picture decodes in full.

## Risks

- **Header change breaks old builds.** Anything that decodes the current 4-bit
  header will not read the new frames. Plan a version bump with the release.
- **32-QAM needs about 3 dB more SNR than HYPER**, so it will only be used on very
  good paths. Expect it to matter rarely.
- **8-PSK is sensitive to phase error**, so the channel phase tracking (already
  used by QPSK) must be checked under the moderate fading channel before the
  threshold is set.
- **Decode time** rises with 32 points per cell, so the decoder may need a
  background thread sooner (see the next-steps list).

## Out of scope for stage 3

- Per-frame switching between families.
- A family change mid-picture (kept as "not applied", as now).
- Any new packet type.

## Open questions

1. Confirm the third family-A mode (8-PSK 1/2 proposed).
2. Choose the header option (H1 proposed; the header may grow).
3. Confirm dropping the thumbnail (Task 1b).
