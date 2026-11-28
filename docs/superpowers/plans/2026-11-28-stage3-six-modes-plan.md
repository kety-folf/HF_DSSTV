# Stage 3: six modes in two families (planning only, no builds yet)

Status: plan only for the mode tasks (1, 1b, 2–6, 4b, 7, 8, 9), which wait until the
end of stage 3. Build status of the GUI tasks, started first at the operator's request:
- 7c band-plan checkbox: built (checkbox follows the station after a rebuild and Abort).
- 7b mode selector on the Send tab: built (broadcast uses the chosen mode; disabled for connect).
- 8b estimated on-air time on the Send tab: built (same frame plan as the sender; excludes CW ID and tail).
- 7d country choice: built for NZ and "not listed" (with warning and acknowledgement). US and
  AU tables are not built: their segments are not yet transcribed and checked. Licence classes
  are not split yet.
- 4b step 5 pilot density: done, operator decision 2026-11-29: the dense layout (pilot every
  3rd symbol, 68 symbols, 3.613 s) is the protocol default for all six modes (protocol
  version change; the 58-symbol / 3.083 s frame below is superseded). Results and airtimes:
  `docs/perf/dense_default.md`.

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

### Task 4b: phase-error resilience (before the thresholds are set)

Why: 8-PSK and 32-QAM have smaller gaps between points than QPSK and 16-QAM, so the
same phase error costs more of the margin. HF paths add phase error from Doppler
spread, fading, and frequency or clock offset. The aim: each mode loses as little as
possible to phase error, and the cost is measured, not assumed.

What exists today (to build on, not replace):
- Pilot symbols every fifth symbol, with a known sequence, give a channel estimate
  per carrier. The estimate is interpolated across time between pilots.
- Equalised cells feed the LLR demapper with a per-cell noise variance.

Steps:
1. **Measure first.** Add a phase-error test to the modem sweep: frames sent through
   a random-walk phase noise and a fixed frequency offset, reporting frame success
   and the error-vector magnitude (EVM) per mode. This is the baseline before any
   change. Record the numbers in `docs/perf/`.
2. **Residual phase tracking inside a frame.** Each data symbol carries a common
   phase error across all 16 carriers. Estimate it per symbol from the pilot symbols
   (known values), and interpolate it across the four data symbols between pilots.
   Expected to help all six modes, most of all the two new ones.
3. **Decision-directed phase correction on data symbols.** After a first decision,
   re-estimate the common phase from the decided points, weighted by reliability.
   Only apply it where the first decisions are reliable, so a bad decision does not
   pull the estimate away. Measure with and without it.
4. **Decoder LLRs include the phase residual.** The per-cell noise variance grows with
   the residual phase error, so the LLRs stay calibrated. Check that the LDPC decoder
   still converges at the thresholds.
5. **Pilot density, only if the measurements ask for it.** Pilots every third symbol
   instead of every fifth costs overhead on every frame in both families, so it is
   the last resort, and only with numbers that justify it.
6. **Fallback if phase tracking is not enough.** A differential mode (differential
   8-PSK) needs no phase reference, at a loss of a few dB. Keep it as a documented
   option, not part of the six modes, unless the measurements require it.
7. **Channel stress tests.** Add a "poor" fading case (1 Hz Doppler spread), a
   phase-noise case, and frequency offsets of +/-5 Hz and +/-20 ppm to the tests
   (`tests/modem/test_performance.py`, `tests/modem/test_multipath.py`).

Acceptance (set before the work starts, adjust only with a written reason):
- Frame success at the chosen thresholds at least 90% on the moderate channel for
  every mode, with the phase tracking on.
- Phase tracking must not reduce success on the clean channel by more than 0.5 dB.
- Each step records its cost in air time and in SNR, so the trade-off is visible.

Cleanliness checks that go with this:
- The EVM figure is reported per mode in the baseline, so a later change that makes
  the constellation worse shows up even when the frame success rate looks fine.
- The phase tracking runs in the same modem code path for transmit and receive
  tests, so the loopback tests cover it.

### Task 5: thresholds and sweeps
- Sweep frame success against SNR (AWGN and the moderate channel) for 8-PSK and
  32-QAM, using the method in `docs/perf/plan1-baseline.md`.
- Set the selection threshold with the same rule used for HYPER: the gap to the
  mode below, plus a margin, on the same scale as the existing table.
- Record the sweep in the plan file, not only in the test.
- Update the performance baseline.

**Done 2026-11-29** (`testing/thresholds.py`, `docs/perf/thresholds.md`, dense layout,
paired channels, 200 trials per point on awgn / good / moderate / poor).
- Receiver report vs simulator SNR: unbiased on awgn (+0.5 dB) and good (median);
  saturates at a median 18.5 dB on moderate and 7.5 dB on poor.
- AWGN 97 % frame success (sim scale): ROBUST -3.6, STANDARD -3.7, PSK8 -1.2,
  FAST -2.0, HYPER 4.4, QAM32 7.0 dB.
- Rule (all five finite thresholds): lowest receiver report from which the mode
  decodes >= 97 % in every 1 dB report bin on the worst of awgn / good / moderate,
  report taken from the rung below and from ROBUST (CONNECT), + 3 dB margin.
- Result (old -> new): STANDARD 6 -> 2, PSK8 14 -> 6, FAST 14 -> 10, HYPER 23 -> 15,
  QAM32 29 -> 18; ROBUST -inf. Binding channel: good (slow selective fades) for FAST,
  HYPER, QAM32; moderate for PSK8; good/moderate for STANDARD.
- Follow-on decision (operator, 2026-11-29): PSK8 and QAM32 are manual-only
  (`MANUAL_ONLY` in `profile_select.py`) until an on-air recording of each decodes.
  Automatic connect and rate changes never pick them; the broadcast picker still can.
  Remove a name from `MANUAL_ONLY` once it is verified on air.
- Old HYPER/QAM32 were above moderate's saturated report, unreachable on moderate.
- Tests in tests/session/test_arq_sender.py, test_arq_receiver.py and
  tests/station/test_loopback.py still assume the old numbers (left for their owner).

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

### Task 7b: mode selector on the Send page (next build)

- Move the mode choice from Settings onto the Send tab, next to Size and Quality.
  Settings keeps the default mode only as the starting value for the Send tab.
- The mode applies to broadcast. In connected mode the control is disabled with a
  note that the speed is chosen at connect (so no mode is sent for connect).
- The station's broadcast call takes the chosen mode as an optional argument; with
  none given it uses the configured default, so existing callers keep working.
- Tests: the chosen mode reaches the station for a broadcast; the control is
  disabled when connect is selected; Settings no longer shows a second mode choice.

### Task 7c: band-plan checkbox out of sync after Abort (bug fix, next build)

- Symptom: after Abort, the "Ignore band plan" checkbox still shows as ticked, but
  the station has cleared the override, so transmissions are checked against the
  band plan again.
- Cause to confirm: Abort resets the station's override state (the flag set by
  `set_ignore_bandplan`), but the window does not read that state back into the
  checkbox.
- Fix to plan: pick one source of truth. Either the checkbox reflects the station's
  state after every reset (including Abort and a settings rebuild), or the override
  survives Abort until the operator unticks it. Recommended: the checkbox always
  matches the station, and a warning is shown in the log when Abort clears it.
- Test: after Abort the checkbox is unticked whenever the station's override is
  off; the next broadcast is checked against the band plan.

### Task 7d: country and licence class in Settings (next build)

- Settings gets a country choice (NZ, AU, US, and others added later), and the
  licence class for that country (for example NZ amateur, AU and US classes), since
  the permitted segments depend on both.
- Band-plan data is per country and per class. The current table
  (`data/nz_segments.json`) is NZ only and becomes one entry of the new table.
  Each new country's segments need a cited source, as the NZ table has, before they
  are used. A country with no verified table cannot be selected as a normal choice.
- Sources to transcribe from (values are not copied into the code until checked):
  - **USA:** 47 CFR 97.301 (authorised frequency bands), current text at
    [eCFR, section 97.301](https://www.ecfr.gov/current/title-47/chapter-I/subchapter-D/part-97/subpart-D/section-97.301),
    cross-checked against the 2025 print edition on
    [GovInfo](https://www.govinfo.gov/content/pkg/CFR-2025-title47-vol5/pdf/CFR-2025-title47-vol5-sec97-301.pdf).
    The sharing rules in § 97.303 also apply. Segments differ by licence class, so
    each class gets its own table.
  - **Australia:** WIA band plans, [WIA band plan page](https://www.wia.org.au/members/bandplans/data/).
    Use the 2026 edition PDF linked there for the current HF digital segments. Older
    edition figures should not be used.
  - Record the edition and date of each source in the table file, so a later change
    to the source is easy to spot.
- An option for "my country is not listed" (or "no band-plan check"). Selecting it
  shows a warning before it is saved, stating that the software is not responsible
  if the operator transmits outside their permitted band. The wording of the
  warning needs review before it ships; this plan does not fix the legal text.
- When the option is selected, the segment check is off until the operator changes
  it back, and the log records that it is off. This sits alongside the existing
  "ignore band plan" control on the Send page (Task 7c), and both must show the same
  state.
- Tests: each verified country shows its classes; the "not listed" option cannot be
  saved without the acknowledgement; the segment check is skipped only for that
  option.

### Task 8: multipath and noise tests
- Extend `tests/modem/test_multipath.py` to the two new modes, with the same
  echo delays.
- Decide the SNR for the noisy tests from Task 5, not from HYPER's.
- Status: done. test_multipath.py now covers all six modes (clean 1/2/4 ms; noisy 2/4 ms at PSK8 4 dB, QAM32 11 dB, from the dense-layout results); all pass.

### Task 8b: estimated transmit time in the GUI (next build)

- Show the estimated transmit time on the Send tab, updated as the operator changes
  the picture size, quality, mode or family, and the broadcast or connect choice.
- Reuse the existing airtime estimate (`picture/transfer.py` estimates frames from
  the packet plan; `session/arq_config.py` has `estimate_airtime_s`), so the number
  matches what the sender actually transmits. Do not write a second estimate.
- For connected mode, show the estimate for the chosen family's starting mode, and a
  note that dynamic speed can make it shorter or longer.
- Tests: the displayed time equals the estimate for a known picture and mode; the
  number updates when the mode changes.
- Check on air: the displayed time is within about 5% of the measured time on a
  test transmission.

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
- **8-PSK and 32-QAM are sensitive to phase error.** Task 4b measures this and adds
  phase tracking before any threshold is set.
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
