# core-py: the desktop test suite on the Rust modem

A PyO3 + maturin crate (`hfcore_py`) that depends on `hfcore` (`../core`) by path, plus a
pytest plugin (`hfcore_swap.py`) that swaps the desktop's Python modem entry points for it.

Known differences (sessions, Task 6): `tests/session/test_arq_sender.py::test_bursts_decode_in_transfer_receiver`
(3 cases) reads the private `TransferReceiver._active` to inspect the transfer state, which the
Rust-backed receiver does not expose. The case collects the public `ImageComplete` events
before that read, and the read is what fails, so the final assertion is not reached. The
session suite is 232 of 235 with the swap and 235 of 235 without it.
The Android `hfcore` crate does not depend on PyO3; this crate is separate (own `[workspace]`).
Nothing in `hf_dsstv/` or `tests/` is changed.

## Build (PowerShell, repo root)

The desktop Python is MSVC-built, so build the extension with the MSVC Rust toolchain
(`rustup` default stays GNU; the override is for this command only):

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;C:\Program Files\Git\cmd;$env:PATH"
.venv\Scripts\python.exe -m pip install maturin          # once
$env:VIRTUAL_ENV = "$PWD\.venv"; $env:PATH = "$env:VIRTUAL_ENV\Scripts;$env:PATH"
$env:RUSTUP_TOOLCHAIN = "stable-x86_64-pc-windows-msvc"
cd build\android\core-py; maturin develop --release; cd ..\..\..
Remove-Item Env:RUSTUP_TOOLCHAIN
.venv\Scripts\python.exe -c "import hfcore_py"           # installs into .venv
```

## Run

```powershell
.venv\Scripts\python.exe -m pytest tests                              # baseline (Python modem)
$env:PYTHONPATH = "$PWD\build\android\core-py"                        # makes the plugin importable
.venv\Scripts\python.exe -m pytest -p hfcore_swap tests               # Rust modem swapped in
```

The plugin fails the session at start if a patched name does not resolve to its wrapper,
and prints Rust-call and fallback counts per entry point at the end of the run.

Swapped: `LdpcCode` (encode/decode), `build_frame`, `FrameReceiver`, `to_modem_rate`,
`from_modem_rate`, `StreamingDecimator.process`, `FountainEncoder`, `FountainDecoder`,
`plan_broadcast`, `estimate_airtime_s`, `TransferReceiver`, and the connected-mode sessions
`ArqSender` / `ArqReceiver` (Task 6). Inputs the Rust core does not cover (pilot spacing 5,
custom profiles, 2-D/empty audio, a non-default `ArqConfig`) go to the Python original.

Control messages stay Python in this swap: the session wrappers pack them with the Python
`to_packet` / `pack_packet` and the Rust side decodes the bytes (`control.from_packet` is
exercised by `android/core/tests/arq_parity.rs` and the control golden test instead).

### Mixed mode (one station on Rust, one on Python)

`HFCORE_RUST_CALLS=ZL2BBB` (comma list, case-insensitive) puts only those callsigns' sessions
on the Rust core; every other station keeps its Python session. Unset or empty = every
station on Rust. `HFCORE_RUST_CALLS=NONE` = Python sessions with the Rust modem only.

```powershell
$env:PYTHONPATH = "$PWD\build\android\core-py"
$env:HFCORE_RUST_CALLS = "ZL2BBB"      # Python caller ZL1AAA + Rust callee ZL2BBB
.venv\Scripts\python.exe -m pytest -p hfcore_swap tests\station\test_loopback.py
$env:HFCORE_RUST_CALLS = "ZL1AAA"      # Rust caller + Python callee
.venv\Scripts\python.exe -m pytest -p hfcore_swap tests\station\test_loopback.py
Remove-Item Env:HFCORE_RUST_CALLS
```

The reported run: all 24 loopback tests pass in all three modes (all Rust, Python caller +
Rust callee, Rust caller + Python callee), against 24 of 24 on the pure Python baseline.

## SNR sweep (channel simulator, Python vs Rust)

```powershell
$env:PYTHONPATH = "$PWD\build\android\core-py"
.venv\Scripts\python.exe build\android\core-py\sweep_swap.py --out py.json
.venv\Scripts\python.exe build\android\core-py\sweep_swap.py --rust --out rust.json
.venv\Scripts\python.exe build\android\core-py\sweep_swap.py --compare py.json rust.json
```

The defaults are the reported run: modes ROBUST,STANDARD,FAST,HYPER; channels awgn,moderate,poor; 30 trials
(about 9 minutes per side). The second report run used
`--modes PSK8,QAM32 --channels awgn,moderate --trials 30`.

Parity rule: at every grid point s with a lower neighbour, `rust(s) >= python(s - 0.5 dB)`
(python at s - 0.5 dB read off the line between its two neighbouring grid points).

## Known differences (tests that look inside the Python implementation)

See `.superpowers/sdd/2026-12-03-android-rust-kotlin/task-10b-report.md`: bit-exact
waveform hashes (Rust differs in the last float bits), tests that monkeypatch or spy on
Python internals (`ofdm_rx`/`ofdm_tx`/`frames._code`/`transfer.pool_size`), and tests that
read `TransferReceiver` private state.
