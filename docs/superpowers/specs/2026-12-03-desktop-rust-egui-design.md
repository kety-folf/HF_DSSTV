# HF_DSSTV desktop in Rust (egui): design

Date: 2026-12-03. Branch: `PC-Rust-Rewrite` (from `main` 30a3490). Status: draft for owner approval.
Screens: [mockup canvas](https://claude.ai/artifact/6teLsF2ABspSyHY8UhnRmH) (owner: "Looks good").

## 1. Intent

Replace the Python desktop app (`hf_dsstv/`, PySide6, ~9,000 lines) with a native Rust app built on
the same Rust modem the Android app uses (`hfcore`, `build/android/core`). Why (owner's words, earlier
in the project): Rust is faster than Python and far more memory safe, and one modem for phone and PC
means every protocol fix is made once.

Success looks like: the owner runs a single Rust exe on Windows (and Linux), with the PC's existing
antenna and radio, and broadcasts and receives pictures on air exactly as the Python app does today,
interoperating with the Python app, the Android app and the off-air recordings.

## 2. Goals, non-goals, anti-goals

**Goals (this design, phase 1 = broadcast):**
- Broadcast TX and RX of whole and striped pictures, all six profiles, on air with a real radio.
- Every safety behaviour the Python station engine has for broadcast: band-plan segment guard,
  sideband/mode check, busy-channel detection, PTT lead/tail, CW ID, PTT released on every path.
- All five rig backends: Hamlib (`rigctld` over TCP), flrig (XML-RPC over HTTP), serial PTT
  (RTS/DTR, optional invert), PMR-171 (USB CAT), VOX.
- Sound card in and out (`cpal`), with device choice and TX level.
- The screens in the mockup: main window (Send, Receive, Gallery tabs, waterfall always visible,
  status bar), separate Monitor window, Settings.
- Reads and writes the Python app's existing `config.json` (same path, same keys), so settings carry
  over and either app can be run while the Rust one matures.
- Single-file exe for Windows x64 and Linux x64, built in CI. **Owner: the Rust app replaces the Python
  app as the end-user program.** Beta releases publish the Rust builds under the existing names
  (`HF_DSSTV-windows-x64.exe`, `HF_DSSTV-linux-x64`) plus the Android APK; the PyInstaller builds
  are dropped from releases. The Python package stays in the repo as the test reference only (its
  pytest suite keeps running in CI, and the parity checks use it).
- Send to file (WAV) and the command-line tools (`tx`, `rx`, `sim`) as a Rust CLI, for testing
  without a radio.

**Goals (designed in now, built later, phase 2 = connected mode):**
- Connected mode (ARQ): CONNECT / accept / decline, ARQ sender and receiver, rate and profile
  selection, auto-accept, incoming-call UI. Phase 1 must not need rework for it: the session layer,
  engine routing of control packets, the timers and the UI slots exist from the start (see §5).
- Wire-compatible with the Python ARQ, so a Rust station and a Python station can hold a session.

**Non-goals:**
- No change to the on-air protocol. Rust must stay bit-compatible with the Python reference.
- No macOS build (can be added later; nothing in the design blocks it).
- No reuse of the Android Kotlin UI (Compose Multiplatform route was not chosen).
- MMSSTV directory watching (`mmsstv_dir`) is not ported unless the owner asks (key kept in config).

**Anti-goals (failure even if it "works"):**
- PTT left keyed on any path: panic, error, rig failure, window close, audio device lost.
- Transmitting outside the permitted segment without the explicit override.
- A protocol drift: pictures the Python or Android app can't decode, or vice versa.
- Losing the owner's existing settings.
- The UI thread blocking on serial, network or DSP (the waterfall must keep moving).

## 3. Constraints

- Rust stable, edition 2021. Windows toolchain: MSVC target installed (`stable-x86_64-pc-windows-msvc`)
  alongside the GNU default; the desktop builds with whichever links `cpal` and WebP cleanly (MSVC
  expected; see §9).
- Reuse `hfcore` unchanged where possible; anything the desktop needs that is protocol (control
  messages, ARQ) goes INTO `hfcore` so Android can use it later.
- The Python app remains the reference and stays in the repo, working, until the Rust app reaches
  broadcast parity and the owner says to retire it.
- Parity is proven the same way as for Android: golden fixtures, cross-decode, ported test suites,
  then on air.

## 4. Approaches considered

| Approach | Trade-off | Outcome |
|---|---|---|
| Keep Python app, swap the modem for `hfcore` via PyO3 (Step A) | Cheap; keeps PyInstaller, Python and Qt | Not chosen: owner wants the app itself in Rust |
| Kotlin Compose Desktop sharing the Android UI | Reuses UI; needs a JVM; serial/rig/audio rewritten in Kotlin | Not chosen: owner asked for Rust |
| **Rust + egui (eframe)** | Live displays easy; multi-window (Monitor); single small exe; default look plainer, restyled | **Chosen by owner** |
| Rust + iced / Slint / Tauri | Prettier or freer look; more code, younger, or a web/markup layer | Not chosen |

Scope: owner chose **broadcast first** (the PC already has an antenna set up), with **all features
kept compatible, including connected mode**.

## 5. Architecture

A Cargo workspace at `desktop/`:

```
desktop/
  Cargo.toml            workspace: members below + path dep on ../build/android/core (hfcore)
  station/              crate hfstation: platform-neutral, sans-IO, no UI, no device crates
  rig/                  crate hfrig: rig backends (serialport, TCP, XML-RPC)
  app/                  crate hfdesk: egui app (binary HF_DSSTV), cpal audio, wiring
  cli/                  crate hftools: binary hf_dsstv_tool (tx / rx / sim / loopback)
```

**hfcore** (existing, `build/android/core`) gains only protocol pieces:
- phase 1: nothing required; optional feature-gate of the `jni` dependency (`features = ["jni"]`,
  default on for Android) so the desktop doesn't compile it.
- phase 2: `link/control.rs` (CONNECT and the other control messages, port of
  `hf_dsstv/link/control.py`), golden-tested like the rest.

**hfstation** (new, port of `hf_dsstv/station`, `session`, `picture/compress|store|strips`, `sim`):
- `Station` engine, single-threaded, `poll()`-driven, no sleeps: same rules as `engine.py`
  (docstring there is the behavioural spec: RX zeroing during TX + tail, frame routing, timers,
  held over → segment guard → busy wait → PTT on → lead → play → end → tail → PTT off,
  supersede, one over at a time, terminal session close, R11 "any error stops audio and un-keys").
- Ports as traits: `Clock`, `AudioPort` (read 8 kHz blocks / play / is_playing / stop),
  `Rig` (ptt on/off, frequency, mode; all fallible). Test doubles `ManualClock`, `MemoryAudio`,
  `FakeRig` ship in the crate for tests.
- Sessions as action-emitting state machines (`Transmit`, `SetTimer`, `CancelTimer`, `Progress`,
  `StateChanged`, `Completed`, `Failed`, `Notify`), trait `Session`. Phase 1 implements
  `BroadcastSender`; the broadcast receive path uses `hfcore::picture::transfer`. The engine routes
  control packets and CONNECTs through a `SessionFactory` hook that phase 1 leaves as "ignore", so
  phase 2 adds `ArqSender` / `ArqReceiver` without changing the engine.
- `BusyDetector`, `cwid`, `segments` (NZ table from `hf_dsstv/data/nz_segments.json`, embedded),
  `rigmode`, `config` (serde, same JSON, same validation and errors as `config.py`), picture
  prepare/compress (WebP, size presets, quality), strips encode, received-picture store (same file
  naming as `picture/store.py`), events (same set as `engine.py` events).
- Channel simulator (`sim/channel.py`: AWGN, ITU-R F.1487 profiles, offset, ppm) for tests and the
  CLI.

**hfrig**: `Rig` implementations: `Hamlib` (rigctld TCP protocol: `T 1/0`, `f`, `m`), `Flrig`
(XML-RPC `rig.set_ptt`, `rig.get_vfo`, `rig.get_mode`), `SerialPtt` (RTS/DTR, invert),
`Pmr171` (port of `rig/pmr171.py`), `Vox` (no-op PTT). `release_ptt` with one retry, as in
`rig/base.py`.

**hfdesk** (egui/eframe):
- Threads: UI thread (egui) only renders and sends commands; one **station thread** owns `Station`,
  the rig and the audio port and calls `poll()` every ~20 ms; cpal callbacks move samples through
  lock-free ring buffers (capture at device rate → `StreamingDecimator` to 8 kHz; playback 8 kHz →
  device rate). Station → UI: events and a spectrum/constellation snapshot over channels; UI → station:
  commands (send, abort, override once, settings changed). Nothing that can block runs on the UI
  thread.
- PTT safety at the app level: on window close, panic (panic hook), or station-thread error the
  station is aborted and `release_ptt` called; the hook mirrors Android's `PttCrashGuard`.
- Screens per the mockup. Gallery: grid of received pictures with open/delete/open-folder.
- Persists busy floor and window layout like the Python app's state file.

**Screens (from the approved mockup; items marked * are Claude's additions, correct if wrong):**
- *Top bar (all main-window screens):* app name, callsign, rig frequency and mode (polled), band-plan
  status of that frequency (in segment / outside / unknown / check off), rig connection, RX/TX light,
  Monitor button, Settings button, *a "⋯" menu holding Export transmission (WAV)…, Decode audio
  file…, Open received folder, Quit (the Python File menu).
- *Waterfall strip:* always visible under the top bar, 0–4 kHz, signal band and centre marked, label
  of the last decoded sender and offset. Replaces the Python "Band" tab.
- *Send tab:* choose picture, size preset, profile, quality, redundancy, send as strips + band height,
  Send to: Broadcast (phase 1) / Connected call to <callsign> (shown disabled, "coming later", until
  phase 2), Ignore band plan (sticky checkbox, as in Python), Send, Send to file…, Abort, *Send
  anyway (ignore busy) appears only while an over is held for a busy channel (one over, as in Python);
  preview with airtime, frames and band-plan result.
- *Receive tab:* picture building band by band with sender, size, profile, band/packet progress and
  SNR; signal tiles (SNR, offset, profile, frames OK); incoming-call box with Accept / Decline (shown
  disabled until phase 2); recently received with "Open gallery"; *own-callsign hold: a picture
  received under the operator's own callsign shows a 3 s "Discard" button (Python CLI's D key).
- *Gallery tab:* grid of received pictures (newest first) with sender, time, bands; open full size,
  open folder, *Delete = move the PNG and its sidecar to the OS recycle bin after a confirm.
- *Log:* a collapsible log panel under the tabs (the Python window's log view), same messages.
- *Status bar:* busy detect state (clear / busy N s / not ready), PTT state, CW ID on/off, last
  received, decode load.
- *Monitor window:* large waterfall with a marker per decoded frame, constellation of the last frame,
  SNR, offset, profile, codewords OK; speed and contrast controls.
- *Settings:* every key in `config.py` that phase 1 uses, grouped Station (callsign, band-plan country
  with the NOT_LISTED acknowledgement, received folder, CW ID, CW WPM), Radio (backend, serial port,
  line RTS/DTR, invert, CAT baud, host, port, PTT lead/tail, Test connection (never keys), Read
  mode/frequency), Audio (in, out, level meter, TX level, centre Hz), Sending defaults (profile,
  redundancy, auto-accept shown disabled until phase 2). Saving while a transfer runs applies when it
  ends, as in Python; the band-plan override resets on restart, as in Python.

**hftools** CLI: every subcommand of `python -m hf_dsstv.tools` with the same arguments: `tx`, `rx`,
`sim`, `loopback`, `devices`, `config`, `listen`, `send` in phase 1, `connect` in phase 2, so existing
scripts and test recipes work against Rust.

## 6. Parity and testing

1. **Golden**: existing `hfcore` fixtures stay green. New Python-generated fixtures for what hfstation
   ports: WebP prepare/compress output sizes, strips headers, CW ID audio, busy detector traces,
   segment-guard cases, config round-trips (including invalid files and their error messages).
2. **Ported unit tests**: `tests/station`, `tests/session` (broadcast parts), `tests/picture`,
   `tests/rig`, `tests/sim` translated to Rust tests over the fake ports, keeping test names.
3. **Cross-decode**: Rust CLI `tx` → Python `rx`, Python `tx` → Rust `rx`, all profiles, whole and
   strips, through the channel simulator; off-air WAVs in `build/android/core/tests/golden/offair`.
4. **Loopback**: two Rust `Station`s over the simulator (broadcast), and Rust ↔ Python over WAV.
5. **On air** (owner): PC (7300) ↔ phone (Android app), and PC ↔ Python app if wanted; ask before
   anything keys a radio.

## 7. Phase plan

- **Phase 1 (this branch):** workspace + hfstation engine/broadcast + hfrig + cpal audio + egui
  screens + CLI + CI/release. Done = on-air broadcast parity confirmed by the owner.
- **Phase 2:** `hfcore::link::control`, `ArqSender`/`ArqReceiver`/rate/profile selection ported
  with their tests, incoming-call UI enabled, Rust↔Python ARQ loopback, then on air.
- **Phase 3:** the Python app is already out of releases (owner); later, decide when the Python code
  itself is no longer needed as a test reference.

## 8. Decided by the owner

- Rust, not Python or Kotlin, for the desktop; egui for the UI.
- Broadcast first; all features, including connected mode, kept compatible.
- The Rust app replaces the Python app for end users; Python is kept for testing only.
- Screens and look as in the mockup: main window (waterfall strip on top, Send/Receive/Gallery
  tabs, status bar), separate Monitor window, Settings; dark theme matching the phone.

## 9. Left to the builder (Claude's calls, correct if wrong)

- Workspace at `desktop/` with path dep on `build/android/core` rather than moving `hfcore` (moving it
  would break the Android Gradle paths).
- WebP: `webp` crate (libwebp-sys) for lossy encode at a given quality; `image` crate for loading
  JPEG/PNG/BMP and EXIF orientation. If libwebp won't link on the GNU toolchain, build with MSVC.
- Windows: Hamlib through `rigctld` only (no linked Hamlib); this matches how the Python app talks
  to it.
- Linux build in CI on ubuntu-22.04 (ALSA dev headers for cpal).
- The Python app's `--` CLI flags are matched in `hftools` where they exist.
- `jni` behind a default-on cargo feature in hfcore.
- Sound devices: the config's `audio_in`/`audio_out` (PortAudio index or name substring) are matched to
  cpal devices by name substring; an index is matched by name via the order the Python app listed.
  If a saved device can't be found, the station does NOT fall back to the default output (the wrong
  output can key a radio through VOX or a Digirig): sending is off and Settings says why.
- Device rates: capture at any rate the device offers. Multiples of 8 kHz use `StreamingDecimator`;
  others (44.1 kHz) go through a general rational resampler first. Nothing in the audio path may
  panic the station thread; a rate it can't handle is an error shown in Settings.
- Picture preparation parity: decoded pictures must match exactly (protocol); prepared/compressed
  sizes only within a tolerance of the Python output (Pillow LANCZOS + WebP method 6 can't be
  matched byte for byte). Fixtures record the tolerance.
- State files: the busy floor stays in the Python app's `state.json` (same format); the Rust window
  layout goes in its own file next to it (`desktop_ui.json`), so neither app erases the other's.
- Running both apps at once is not supported: whichever opens the sound device or serial port second
  shows a clear "in use" error and stays receive-off.
- PTT after a panic: the rig is owned by the station thread, so release is a drop guard on that
  thread (`Drop` un-keys, also during unwinding) plus a UI-side watchdog: if the station thread dies,
  the UI opens the rig port itself just to un-key (as Android's `PttCrashGuard`). The radio's TX
  time-out timer stays the hardware backstop.
