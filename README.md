# HF_DSSTV

Digital SSTV for amateur HF: send and receive pictures over a 500 Hz-wide OFDM signal with LDPC
error correction and fountain-coded packets, so a picture still arrives through fading, QRM and
dropped frames. Two apps share one modem:

- **Desktop** (Windows / Linux, Python + Qt) in `hf_dsstv/`.
- **Android** (Kotlin + a Rust port of the modem) in `build/android/`. See
  [build/android/README.md](build/android/README.md).

Both apps send and receive the same signal, so a phone can take pictures from the desktop app and the
other way round.

## Download

Beta builds are on the [Releases](../../releases) page:

- `HF_DSSTV-windows-x64.exe`: one file, no install needed.
- `HF_DSSTV-linux-x64`: `chmod +x HF_DSSTV-linux-x64 && ./HF_DSSTV-linux-x64`. Needs `libportaudio2`
  and the Qt/xcb libraries (`sudo apt install libportaudio2 libxcb-cursor0 libxkbcommon-x11-0`).
  Add your user to the `dialout` group for serial PTT/CAT.
- `HF_DSSTV-android-debug.apk`: Android 7.0 or newer (arm64 phones and tablets).

## The signal

| | |
|---|---|
| Bandwidth | 16 OFDM carriers, under 500 Hz, centred on 1500 Hz by default |
| Frame | 68 symbols, 3.6 s, pilot every 3rd symbol, 4 ms multipath guard |
| Coding | LDPC (rate 1/2 or 3/4) inside each frame; RaptorQ fountain packets across frames |
| Pictures | WebP, sent whole or in horizontal strips (bands) that show as they arrive |

Profiles, slowest and toughest first:

| Profile | Modulation | Code rate |
|---|---|---|
| ROBUST | BPSK | 1/2 |
| STANDARD | QPSK | 1/2 |
| PSK8 | 8-PSK | 1/2 |
| FAST | QPSK | 3/4 |
| HYPER | 16-QAM | 3/4 |
| QAM32 | 32-QAM | 3/4 |

Use upper sideband in the radio's data mode with speech processing off, and keep the audio drive low
enough that ALC doesn't act.

## Radios

- Any radio with a sound card interface and serial (RTS/DTR) PTT, e.g. a Digirig.
- Hamlib (`rigctld`) and flrig for CAT PTT on the desktop.
- Guohe PMR-171 over its USB CAT port (PTT and a USB/LSB/data mode check), desktop and Android.
- VOX as a last resort.

Turn on your radio's TX time-out timer. Both apps release PTT on every exit path they can see, but a
killed process or a hung USB port can't release anything.

## Desktop: run from source

Python 3.11 or newer:

```powershell
python -m venv .venv
.venv\Scripts\pip install -e ".[dev]"
.venv\Scripts\python -m hf_dsstv.ui.app
```

On Linux use `.venv/bin/...` instead.

The command-line tools encode, decode and simulate without a radio:

```powershell
python -m hf_dsstv.tools tx picture.jpg out.wav --call ZL1ABC --profile STANDARD
python -m hf_dsstv.tools sim out.wav noisy.wav --snr 3 --channel moderate
python -m hf_dsstv.tools rx noisy.wav received/
```

Tests: `python -m pytest -q`. Build the one-file apps with `scripts/build_exe.ps1` (Windows) or
`scripts/build_linux.sh` (Linux).

## Repository layout

| Path | What |
|---|---|
| `hf_dsstv/modem`, `link`, `picture` | Modem, frame headers and packets, picture coding (the reference implementation) |
| `hf_dsstv/session`, `station`, `rig`, `audio` | Broadcast and ARQ sessions, station engine, radio control, sound devices |
| `hf_dsstv/ui` | Desktop GUI (PySide6) |
| `hf_dsstv/tools`, `sim` | Command-line tools and the HF channel simulator |
| `build/android/core` | Rust port of the modem (`hfcore`), checked against golden fixtures from the Python code |
| `build/android/app` | Android app |
| `docs/` | Design specs, plans and performance notes |

## CI

- **Android build** (`.github/workflows/android.yml`): every push and pull request that touches
  `build/android/` runs the Rust tests, the app's unit tests and builds the debug APK (downloadable
  from the run's artifacts).
- **Beta release** (`.github/workflows/release.yml`): pushing a `beta-*` tag tests and builds the
  Windows exe, the Linux binary and the Android APK, and publishes them as a pre-release.
