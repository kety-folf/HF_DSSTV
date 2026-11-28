# Stage 3 Task 5 report: selection thresholds (2026-11-29)

> **Update (same day):** the 13 failing tests were updated, and the full suite passes
> (916 passed, 1 skipped, 8 deselected). PSK8 and QAM32 are now manual-only through
> `MANUAL_ONLY` in `hf_dsstv/session/profile_select.py`, so the behaviour notes below
> about automatic PSK8 and QAM32 picks no longer apply. The threshold values are unchanged.

Status: DONE_WITH_CONCERNS. The thresholds are measured and set. 13 tests fail, all
in files I was told not to edit. They still assume the old numbers.

## What was done
- `testing/thresholds.py` (new): paired-channel sweep, all six modes, awgn/good/moderate/poor,
  dense layout, 200 trials, 1 dB grid (-10..26 awgn, -10..40 fading). Records outcome
  (ok/bad/lost) and the receiver-reported snr_db for each point, including frames that
  demodulate but fail LDPC (it wraps `frames.demodulate`). `--analyse` re-runs the tables
  from `testing/sweep/thresholds.json`. Full tables: `testing/sweep/thresholds_tables.md`.
- `hf_dsstv/session/profile_select.py`: new DEFAULT_THRESHOLDS, the rule written out in
  the comment, PLACEHOLDER note and the old "reads 3-4 dB low" docstring note removed.
- `docs/perf/thresholds.md` (new) and the Task 5 section of the stage 3 plan: the sweep,
  the rule and the values.
- Tests updated, all in files I was allowed to edit:
  - tests/session/test_family_ladder.py:
    - test_placeholder_thresholds_present is now test_measured_thresholds_present (6 / 18).
    - The PSK8 hold value moved from 13.5 to 5.5, the QAM32 up and down values from
      29.5/30/27.9 to 18.5/19/16.9, and the family A and B receiver tables were
      re-pointed to the new edges. They now include the B-offer fallback to PSK8 for
      reports of 6 to 10 dB.
    - test_default_offer_picks_as_before_below_qam32 now allows the one new behaviour:
      for reports of 6 to 10 dB, offer 5 gives PSK8 where offer 3 gives STANDARD.
  - tests/session/test_rate.py: the HYPER up edge (16), the down edges (14 and 9) and a
    comment were updated.
  - tests/modem/test_hyper_profile.py: HYPER is now 15, the FAST check uses 12 dB, and
    the comment explains why.

## Thresholds (receiver scale)
Rule: lowest receiver-reported SNR from which the mode decodes in at least 97 % of
cases in every 1 dB report bin. It is taken on the worst of awgn, good and moderate,
with the report from both the rung below and from ROBUST (CONNECT), plus a 3 dB margin.

| mode | old | new | why |
|---|---|---|---|
| ROBUST | -inf | -inf | fallback |
| STANDARD | 6 | 2 | 97 % from report -1 (good/moderate) + 3 |
| PSK8 | 14 (placeholder) | 6 | 97 % from report 3 (moderate) + 3 |
| FAST | 14 | 10 | 97 % from report 7 (good, given ROBUST) + 3 |
| HYPER | 23 | 15 | 97 % from report 12 (good) + 3; old 23 was unreachable on moderate |
| QAM32 | 29 (placeholder) | 18 | 97 % from report 15 (good) + 3 |

## Simulator SNR to receiver SNR (ROBUST frames, median)
- awgn: sim + 0.5 dB, with a 10 to 90 % spread of about +-0.5 dB.
- good: the median is about sim + 0.9 dB. The spread is wide (about -10 to +2 dB),
  because the slow fade changes the real SNR of each frame.
- moderate: it tracks up to about 10 dB (9.6 at a sim of 10). It then saturates: 13.5 at
  15, 16.3 at 20, and 18.5 (16.0 to 21.5) at 40.
- poor: 3.2 at 5, 5.7 at 10, and then it saturates at 7.5 (5.6 to 9.3).
- The report depends very little on the mode.

## Tests
`pytest tests -q`: 13 failed, 901 passed, 1 skipped, 8 deselected (140 s).

All 13 failures are in files on the do-not-edit list, and all assert the old values:
- tests/session/test_arq_sender.py (4 failures):
  - The test_choose_profile edges 5.99/6/13.9/14 should become 1.99/2/9.9/10.
  - The (20, cap 9) case now gives QAM32.
  - In test_choose_profile_up_and_down, the last value of the sequence 2 should become 1.
  - The asserted DEFAULT_THRESHOLDS dict should be {STANDARD 2, PSK8 6, FAST 10,
    HYPER 15, QAM32 18}.
- tests/session/test_arq_receiver.py (7 failures):
  - These tests use 10 dB to mean STANDARD (profile_id=1), and 10 dB is now FAST.
  - They are test_auto_accept[10.0-2-1], test_ask_mode_pending_then_accept,
    test_duplicate_connect..., test_ack_on_over..., test_full_transfer_with_real_sender_frames,
    and test_interop_clean_transfer[10.0-STANDARD] and [20.0-FAST]. At 20 dB the
    receiver now picks QAM32.
  - Fix: use about 5 dB for STANDARD and about 12 dB for FAST, or move the expected profiles.
- tests/station/test_loopback.py (2 failures):
  - In both tests the transfer still succeeds; only the expected profile differs.
  - test_moderate_seed9_robust_completes_with_margin now reaches PSK8 at 12 dB on moderate.
  - test_robust_7kb_not_cut_off_by_timeout now starts at STANDARD: its ROBUST_7KB_SNR on
    awgn is above the new STANDARD threshold of 2 dB. It needs a report below 2, for
    example a sim SNR of 1 dB or less.

During the run I briefly edited test_arq_sender.py by mistake and reverted it straight
away; the file is back to its original content.

## Concerns
- 13 tests (above) are red until whoever owns those files updates them.
- On poor the estimator saturates at 7.5 dB, so poor links stay in family A at PSK8
  (FAST 10 is out of reach), although FAST and HYPER decode there. This is safe but slow.
  The real fix is the var_b estimator.
- On moderate at high SNR the report sits at 16 to 21 dB, around the QAM32 edges (up 19,
  down 17), so the rate selector will move between HYPER and QAM32. Both decode at
  100 % there.
- Behaviour change: a family-B offer with a connect report of 6 to 10 dB now lands on
  PSK8 (family A) instead of STANDARD. The picture then stays in A even if the path
  improves. Before, PSK8 had the same threshold as FAST and was never picked from a B
  offer.
- This is single-frame success on simulated Watterson channels. CONNECT frames were
  modelled as ROBUST data frames, and nothing here is measured on air.
- The good channel sets the limit. A 1 dB bin at 0.97 with n of about 200 has a
  sampling uncertainty of about +-2.5 %, which the 3 dB margin is meant to absorb.
