# Plan 3: GUI and packaging (DRAFT for review, not approved)

> Status: draft. Nothing here is built. Open decisions are in "Decisions needed".

**Goal:** a desktop app (Windows and Linux) for operating HF_DSSTV: send and receive pictures,
see the band, manage settings, export and decode audio files, and ship as a packaged build.

**Spec:** `docs/superpowers/specs/2026-11-27-hf-dsstv-design.md` §12 (Application) and §13
(success criteria). Strips (picture format for broadcast) are in
`docs/superpowers/specs/2026-11-28-strips-design.md`.

**Tech stack:** Python 3.12, PySide6 (Qt), the existing headless packages (modem, link, picture,
session, rig, audio, station). PyInstaller for packaging. The UI talks to the station engine only
through its events and commands; no DSP in the UI layer.

## What already exists (the GUI sits on top of it)

- `hf_dsstv/station/engine.py`: the station. Commands: `send_broadcast`, `connect`,
  `accept_incoming`, abort, start/stop listening. Events: `RxImage`, `RxThumbnail`, `RxProgress`,
  `SessionUpdate`, `TxStarted`, `TxFinished`, `Log`, `IncomingConnect`.
- `hf_dsstv/station/config.py`: `StationConfig` with settings and validation.
- `hf_dsstv/station/live.py`: live audio and rig wiring.
- `hf_dsstv/station/loopback.py`, `hf_dsstv/tools/__main__.py`: offline tx/rx and loopback, which
  the GUI's export and import can reuse.
- `hf_dsstv/station/segments.py`: band segment guard (the GUI shows its status).
- Strips: broadcasts are sent as 16-row bands, and the receiver rebuilds the picture as bands arrive.

## Scope split (recommended)

- **3a. Core app:** main window, send pane, receive pane, gallery, settings, status log, File
  menu (export and decode audio). Windows first.
- **3b. Band view and packaging:** waterfall with the passband marker and click-to-tune, Linux
  build and checks, PyInstaller packages for Windows (.exe) and Linux (folder or AppImage).

## Tasks (sketch, to be expanded once approved)

1. **Engine bridge:** a thread-safe event queue from the engine to the Qt main loop; command calls
   from the UI run off the UI thread. Test with a fake engine.
2. **Main window shell:** tabs or panes, status bar (rig state, PTT, segment guard, busy, session
   state), log panel. Test: window opens headless (offscreen Qt platform).
3. **Send pane:** image picker, preset and quality, preview with bytes, band count, airtime
   estimate; Broadcast or Connect to [callsign]; Send and Abort. Uses existing estimators.
4. **Receive pane:** current picture (grows band by band in broadcast), missing bands marked,
   thumbnail, progress, SNR, sender callsign. Driven by `RxImage`, `RxThumbnail`, `RxProgress`.
5. **Gallery:** list of saved pictures from the receive folder (reads the existing `.json`
   sidecars), open, reveal in folder.
6. **Settings dialog:** callsign, audio devices and levels, rig backend and ports, PTT delays,
   default profile, broadcast redundancy, segment table, CW ID. Writes through `StationConfig`
   validation; invalid values are shown, not saved.
7. **File menu:** *Export transmission…* (writes WAV via the existing tx path, no radio) and
   *Decode audio file…* (reads WAV/FLAC 8–48 kHz, mono or stereo, through the existing rx path).
   Test with the offline round trip already in the suite.
8. **Waterfall (3b):** FFT of the received audio, passband marked, click sets the audio centre.
   Test: the marker position maps to the configured centre frequency.
9. **Packaging (3b):** PyInstaller spec for Windows and Linux; a smoke test that the packaged app
   starts and loads its settings. Linux build verified on a Linux machine (see decisions).
10. **Final review:** whole-branch review as in previous plans, then merge.

## Testing

- Headless Qt tests with the offscreen platform; the engine is replaced by a fake that emits events.
- Export/import round trip through the GUI actions, using existing loopback fixtures.
- No test opens a sound device or a rig by default (existing hardware marker and guards apply).

## Decisions needed

1. **Split:** do 3a first (core app, Windows) and 3b later (waterfall and packaging), or one plan?
   *Recommendation: split.* The core app is what you'll use first; the waterfall and packaging
   are larger, separate pieces.
2. **Linux:** resolved. A WSL Debian distribution is installed on this PC (WSL 2, currently
   stopped), so the Linux build and smoke tests run there. The GUI can be shown through WSLg.
   Audio and rig access from WSL are not assumed; the Linux tests stay headless unless we decide
   otherwise.
3. **Live send from the GUI:** the Send pane drives the live station (needs the sound card and
   rig). Should the first version also let you send to a file only (no radio)? *Recommendation:
   yes, a "Send to file" option, because it lets the GUI be tested without the radio.*
