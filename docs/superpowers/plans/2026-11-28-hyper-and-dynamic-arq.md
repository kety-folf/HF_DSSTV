# Hyper profile and dynamic-rate ARQ Implementation Plan

> **For agentic workers:** Execute task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a HYPER profile that is clearly faster than FAST, and make connected (ARQ) mode pick its speed from the measured SNR on every ACK or NACK. Dynamic is the only ARQ mode.

**Architecture:** HYPER is a new PHY profile with the same frame timing as FAST but a denser constellation (16-QAM). The ARQ link walks a speed ladder ROBUST → STANDARD → FAST → HYPER. The receiver reports its SNR in a one-byte ACK/NACK; the sender moves one rung at a time, with hysteresis. Broadcast is unchanged and keeps the profile the operator picks.

**Tech Stack:** Python, numpy (existing modem), pytest, existing loopback and channel simulator.

**Spec:** None yet. This plan is the design record; the decisions below are the spec for this work.

## Global Constraints

- Band plan: the 25 Hz carrier spacing and the 16-carrier, 58-symbol frame timing do not change. HYPER must fit the same narrow segments.
- HYPER is used only when measured SNR is above its threshold with margin. The threshold is set from simulation, not guessed.
- ACK/NACK keeps its current format (`Ack`: received, needed, decoded flag, signed-byte `snr_db`). It already carries SNR, so the wire format does not change. The received and needed counts are the fountain feedback and must stay.
- Dynamic speed is the only ARQ mode. The operator no longer chooses a fixed ARQ profile. Broadcast keeps its operator-chosen profile.
- The 16-bit CRC and the LDPC code are unchanged.
- **Symbol-size families (found in Task 3, a correction to the first draft):** the fountain symbol size depends on the profile: ROBUST and STANDARD use 32-byte symbols, FAST and HYPER use 48-byte symbols. A picture's fountain encoder cannot change symbol size. So the rate may change freely within a family (ROBUST↔STANDARD, FAST↔HYPER) during a picture, but a change across families waits for the next picture.
- Rate selection is SNR-driven (`RateSelector`, thresholds shared with `profile_select`). A NACK with good SNR does not change the rate; packets lost in a burst are fixed by sending more.

## Review Focus

1. Frame header capacity: profile ID 3 (HYPER) must fit the existing header value range (`profile_id * 4 + frame_class`); a value that overflows must be rejected, not wrapped.
2. A NACK or ACK that arrives late or is lost must not move the speed more than one rung.
3. Speed changes mid-transfer must not corrupt the RaptorQ transfer (symbols are rate-agnostic; test it).
4. SNR at the edge of the 0–127 range must clamp, not wrap.
5. HYPER must not be picked on a link that has never measured SNR (start at STANDARD).

## Task 1: HYPER profile (PHY)

**Files:**
- Modify: the profile definitions (find where ROBUST/STANDARD/FAST are defined in `hf_dsstv/modem/`)
- Modify: `hf_dsstv/link/frame_header.py` (profile range check)
- Test: `tests/modem/test_hyper_profile.py`

**Interfaces:**
- Consumes: existing profile table and frame header encode/decode.
- Produces: profile `HYPER` with `profile_id = 3`, 16-QAM, rate 3/4 (about 1.5× the information bits per symbol of FAST's QPSK 3/4).

- [ ] **Step 1: Confirm header capacity.** Write a test that encodes profile 3, class 0–3 and decodes it back; it must fail before the change if the field is too small.
- [ ] **Step 2: Add the 16-QAM constellation and HYPER profile**, reusing the existing LDPC and interleaver. Keep one codeword per frame if the bit count allows; otherwise match FAST's structure.
- [ ] **Step 3: Loopback round trip** on a clean channel for HYPER: exact bytes back.
- [ ] **Step 4: Threshold sweep.** Simulate HYPER, FAST and STANDARD over AWGN at a range of SNRs; record the SNR where each reaches a 1% packet error rate. Put HYPER's threshold at that point plus a 3 dB margin. Record the numbers in the test file.
- [ ] **Step 5: Commit** `feat(modem): add HYPER 16-QAM profile`.

## Task 2: ACK SNR (already in place, no change)

Checked in `hf_dsstv/link/control.py` and `session/arq_receiver.py`: every `Ack` (ok or NACK) already carries the receiver's mean frame SNR (`snr_db`, signed byte, clamped to −128..127). `arq_sender.py` stores it as `last_snr_db`. Nothing to build here. The one-byte ACK in the first draft of this plan was wrong: it would have dropped `received` and `needed`, which the fountain feedback needs. Task 3 uses the SNR that is already there.

- [x] **Step 1: Confirm** the sender receives `snr_db` on every ACK/NACK (test: an `Ack` reaches `on_control` with the SNR it was sent with).
- [ ] **Step 2: Add that test** to `tests/session/test_arq_sender.py` if not already covered.

## Task 3: Speed ladder and selector

**Files:**
- Create: `hf_dsstv/session/rate.py`
- Test: `tests/session/test_rate.py`

**Interfaces:**
- Produces: `class RateSelector` with `current` (profile), `on_feedback(ok: bool, snr_db: int) -> profile`. Ladder order ROBUST, STANDARD, FAST, HYPER.

- [ ] **Step 1: Failing tests:** starts at STANDARD; moves up one rung only after N consecutive ACKs with SNR above that rung's threshold plus margin; drops one rung on NACK; never moves more than one rung per feedback; never picks HYPER without a measured SNR.
- [ ] **Step 2: Implement** with thresholds from Task 1 Step 4 and hysteresis (up needs margin, down does not).
- [ ] **Step 3: Pass tests.** Commit `feat(session): dynamic rate selector`.

## Task 4: ARQ uses dynamic rate only

**Files:**
- Modify: `hf_dsstv/station/engine.py` (connect path), `hf_dsstv/station/config.py` (remove or ignore the fixed ARQ profile setting), `hf_dsstv/ui/settings.py` and `hf_dsstv/ui/window.py` (remove the ARQ profile control).
- Test: `tests/station/test_engine.py`

- [ ] **Step 1: Failing test:** a connected session switches profile after feedback without a config change.
- [ ] **Step 2: Wire `RateSelector`** into the connected transfer loop. The profile is chosen per transfer, and a change mid-transfer keeps the RaptorQ symbols.
- [ ] **Step 3: Remove** the fixed ARQ profile from config and the UI. Config files that still set it must load without error (ignore the key, log one note).
- [ ] **Step 4: Full suite** (`.\.venv\Scripts\python.exe -m pytest`). Commit `feat(station): ARQ uses dynamic rate only`.

## Task 5: Channel simulation of changing conditions

**Files:**
- Test: `tests/station/test_dynamic_loopback.py`

- [ ] **Step 1: Test:** a connected transfer over a channel whose SNR steps from 25 dB down to 5 dB and back. Pass if the picture completes, and the profile went up and down in order with no jump of more than one rung.
- [ ] **Step 2: Test:** a lost ACK or NACK does not change the profile more than one rung.
- [ ] **Step 3: Commit** `test(station): dynamic rate under changing SNR`.

## Task 6: Speed check against FAST

- [ ] **Step 1:** Measure net bytes per second for FAST and HYPER on a clean simulated channel with the same picture. Pass if HYPER is at least 1.4× FAST. Record the numbers in the plan.
- [ ] **Step 2:** Note the result in the commit message. Do not commit if it is below 1.4×; tell the user.

### Measured (Task 6)

Same 320×240 picture (35658 bytes), `tx --profile` airtime:

| Profile | Frames | Airtime |
|---|---|---|
| ROBUST | 1584 | 4883.5 s |
| STANDARD | 746 | 2299.9 s |
| FAST | 498 | 1535.3 s |
| HYPER | 243 | 749.2 s |

HYPER is 2.05× FAST on airtime (target 1.4×). Clean-channel decode of HYPER is covered by `test_clean_hyper_frame_loopback`. Threshold sensitivity is covered in Task 1.

## Not in this plan

- Per-frame speed switching (needs real recordings to tune).
- Broadcast speed selection (stays operator-chosen).
- Any on-air test. Needs the sound card, which is blocked until the microphone permission is fixed.
