# Desktop on the Rust core: a "come back to later" note

Written 2026-12-03. Nothing here is started. This is a map for when you return to it.

## 1. Goal

Today there are two modems: the Python one on the PC (`hf_dsstv/modem`, about 1,640 lines) and the Rust port being built for the phone (crate `hfcore`, planned at `build/android/core`; it may not exist yet). It ports the modem, the link layer, resampling, and the RaptorQ fountain and broadcast transfer.

Two copies means every protocol fix is made twice, and the two can drift apart. The goal is **one modem for phone and PC**. A later, optional goal is a **desktop app with no Python at all**.

## 2. Step A: the PC keeps its Python app but uses the Rust core (cheap, do first)

**What:** build `hfcore` as a Python extension module with PyO3 and maturin. This is the same way the `raptorq` package already works. Then swap these behind the existing Python API, so the UI, station engine and sessions don't change:

- `FrameReceiver`
- LDPC encode and decode
- `build_frame`
- the fountain and transfer code (`picture/fountain.py`, `transfer.py`)
- resampling, optionally

The Python modem stays in the repo as the **test reference** for a while. Each piece can be switched back to Python with a flag until you trust the Rust one.

**Size:** small. It is a thin binding layer plus a Python shim of a few hundred lines. The swapped Python is about 1,640 (modem) + 322 (link) + 54 (resample) + roughly 450 (fountain and transfer) lines.

**Packaging:** `scripts/build_exe.ps1` already makes a one-file windowed exe with PyInstaller (PySide6 UI). The compiled `.pyd` is bundled the same way as `raptorq`. Expect to add a hidden-import line, and re-test the exe, because PyInstaller can miss extension modules.

**Thing to check first: the Rust toolchain.** The PC's Rust is the GNU host (`x86_64-pc-windows-gnu`) because there are no MSVC build tools. Python for Windows is built with MSVC. A GNU-built `.pyd` often works, because PyO3 mostly needs the Python import library. But it is a known rough edge. Possible outcomes:

- It just works with mingw (needs a working `gcc`/`dlltool`, or the toolchain's bundled one).
- It needs the MSVC target, so you would install the Visual Studio Build Tools (free, a large download) and add `x86_64-pc-windows-msvc`.
- You build the wheel on another machine or in CI and only copy the `.pyd`.

Do a 30-minute spike (a "hello" PyO3 module, import it from `.venv`, bundle it with PyInstaller) before committing to anything.

## 3. Step B: dropping Python entirely (big, later, optional)

Rough sizes of the Python that would need rewriting (non-blank lines, counted from the tree):

| Part | Python today | Notes |
|---|---|---|
| UI (`ui/`, PySide6) | ~1,080 | Many widgets, waterfall and picture views, settings dialog |
| Station engine (`station/`) | ~2,400 | `engine.py` alone is ~1,150: band plan, mode and PTT guards, busy detect, CW ID, live loop. Safety-relevant, so it needs careful porting |
| Sessions / ARQ connected mode (`session/`) | ~1,360 | ARQ sender and receiver ~800, plus rate and profile selection |
| Rig control (`rig/`) | ~460 | Hamlib, flrig, serial PTT, PMR-171 CAT, VOX. Mostly protocol glue |
| Sound-card I/O (`audio/`) | ~360 | Live capture and playback, WAV |
| Settings and config | ~330 | `station/config.py`, `ui/settings.py` |
| Simulator and tools | ~530 | `sim/channel.py`, `tools/__main__.py`. The channel simulator is what the tests lean on, so port it |
| Picture handling | ~720 | Compression, strips, store; partly in the core already |

Total: roughly 7,000 lines beyond the modem itself, and a lot of it is the careful, hard-won behaviour (guards, ARQ timing). Plan for months of part-time work, not weeks.

**Route 1: Rust desktop app** (egui, iced or Tauri)
- Pros: one language for everything on the PC; a single small exe; no Python, no PyInstaller; sound and serial crates (`cpal`, `serialport`) exist.
- Cons: the UI is rewritten from scratch and not shared with the phone. egui and iced have fewer ready-made widgets for things like a waterfall. Hamlib has no good Rust binding, so you would talk to `rigctld` over TCP. Tauri brings a web front end, which is a third UI technology.

**Route 2: Kotlin/Compose Multiplatform for Desktop**, sharing the Android app's UI on the same Rust core via JNI
- Pros: the phone UI and its logic are reused, so the app looks and behaves the same on both. The JNI surface already designed for Android works unchanged on a desktop JVM. One UI codebase to maintain.
- Cons: needs a JVM at runtime (bundled by the packager, ~50-100 MB). Sound, serial and rig control have no shared code and must be written for desktop in Kotlin/Java (javax.sound, a serial library, rigctld over TCP). The station engine and ARQ logic must live somewhere shared. Compose Desktop is less proven than Android Compose.

**Recommendation: Route 2, but only if the Android app ends up holding the station logic.** The deciding reason is that the largest cost is the UI plus the station and ARQ logic. Route 2 reuses the Android UI, and if the engine and ARQ move into the Rust core (not just the modem), then both platforms share nearly everything and the desktop layer is only audio, serial and rig glue. Route 1 is the better pick only if you want a single native exe and don't mind a second UI. Decide after the phone app shows how much logic ended up in Kotlin versus Rust. A sensible bridge: when porting the station engine and ARQ, do it **into the Rust core**, so either route benefits.

**Owner's requirement for a new desktop UI (2026-12-03):** the desktop screens should get a new look (not a copy of the current PySide window), but keep the **two screens the current desktop app has**: the main window (tabs Send, Receive, Band, Gallery) and the separate Monitor window (`hf_dsstv/ui/monitor.py`). Confirm with the owner that these are the two screens meant before designing. Whichever route is chosen, the desktop gets its own layout suited to a large screen rather than the phone's layout stretched.

Also consider **not doing Step B**. Step A already removes the duplicate modem. Step B is mostly about packaging and taste.

## 4. Order and how to prove parity

1. Finish the phone app and test it on air. That settles the core's API and any protocol bugs.
2. Step A (after the toolchain spike).
3. Decide on Step B using what you learned.

**Parity checks** (reuse the Android plan's approach):
- **Golden fixtures:** Python scripts write fixed packets, audio and expected outputs under `build/android/core/tests/golden/`. Rust tests must match them (TX audio within tolerance, RX decode identical, LDPC and fountain bit-exact).
- **Cross-decode:** Python TX audio decoded by the Rust receiver, and Rust TX audio decoded by the Python receiver, across all modes and through the channel simulator, including the ITU-R F.1487 channel results.
- **Desktop suite:** run the existing desktop test suite twice, once with the Python modem and once with the Rust one behind the flag. Both must pass.
- **Dense pilots:** the dense-pilot default (every 3rd symbol) must be matched, not just the old layout.
- **On-air:** a few real transfers PC to phone and phone to PC. The test PC has no radio, so use phone-to-PC with a virtual audio cable or a second radio station for the final check.

## 5. Open questions for you

- Is a no-Python desktop actually wanted, or is a single exe from PyInstaller good enough?
- Is it acceptable to install MSVC Build Tools if the GNU route fails (size, hassle)?
- Should the station engine and ARQ move into the Rust core so both apps share them, or stay per-platform?
- Which desktop OSes matter: Windows only, or Linux and macOS too (this favours Route 2 or Tauri)?
- Is a JVM bundled with the app acceptable for Route 2?
- How long should the Python modem stay as a reference before it is deleted?
- Is Hamlib required, or is flrig/`rigctld` over TCP enough in a new app?
