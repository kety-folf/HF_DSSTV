# Next steps (plan for when you're home)

## State now

- `main` contains Plan 1, Plan 2, the picture strips (`4e20a81`), live broadcast strips (`5bf8248`),
  the Plan 3a GUI (`cb7191d`, committed before its live test: see step 3 below), and the HYPER work:
  - `22f0505` HYPER 16-QAM profile (23 dB selection threshold, measured sweep)
  - `1a9433f` / `a5f2808` dynamic rate selector, kept inside its symbol-size family
  - `a9f0acb` ARQ sender follows the dynamic rate within its family
  - `46c2e71` changing-SNR sender tests; HYPER airtime 2.05× FAST
- Full default suite: 687 passed, 1 xfailed, 8 deselected (hardware tests are opt-in).
- **Open defect:** a station's CW ID after its final over can stop the callee decoding that over
  (see `test_cw_id_on_both_stations_never_collides`, xfail). Reproduce from a saved over, not a synthetic tone.
- Family limit (accepted): a picture's rate stays inside {ROBUST, STANDARD} or {FAST, HYPER}.
  The family is chosen at connect from the measured SNR.
- Live sound card does not open from this session (Windows microphone permission for Python 3.12
  is set to Deny). Nothing live has been run through the GUI yet.

## 1. Fix the microphone permission (at the PC)

Settings > Privacy & security > Microphone:
- Microphone access: On.
- Let desktop apps access your microphone: On.
- Python 3.12 (or the Python listed under the venv) : On.

Then check from a normal PowerShell window in the project folder:

```powershell
.\.venv\Scripts\python.exe -c "import sounddevice as sd; print(sd.query_devices())"
```

## 2. Sound test through the Virtual Audio Cable

You approved Virtual Audio Cable use. The cable's input and output are both named
`Line 1 (Virtual Audio Cable)` (MME). Set the audio devices in Settings to that name for
both input and output, then:

```powershell
$env:HF_DSSTV_TEST_LOOPBACK_DEVICE = "Line 1 (Virtual Audio Cable)"
.\.venv\Scripts\python.exe -m pytest -m hardware tests/audio/test_live.py -v
```

Expected: the hardware tests pass. If the input still fails with MME error 1, try the
WASAPI entry for the cable instead, and report which error text you see.

## 3. Live GUI test on the cable

1. Start the app: `.\.venv\Scripts\python.exe -m hf_dsstv.ui`
2. Settings: callsign `ZL1AAA`, audio in and out `Line 1 (Virtual Audio Cable)`, rig backend `vox`.
   Restart the app after saving.
3. Send tab: choose the test picture, size SMALL, broadcast, Send. Watch the log and the Receive
   tab. Pass if every band appears and the picture completes.
4. Repeat with the cable input and output swapped to a second instance, if you want a
   two-station test. Not required for the first pass.

## 4. Then

- Commit the Plan 3a app to `main` if step 3 passes (or with a note if it does not).
- Write the Plan 3b plan: waterfall with click-to-tune, then PyInstaller builds for Windows and
  for Linux (WSL Debian).

## Known gaps to keep in mind

- Settings changes take effect only after a restart.
- The Send tab shows no airtime estimate.
- VOX is the only rig backend tested offline; flrig and hamlib need the real radio or a dummy
  load.
