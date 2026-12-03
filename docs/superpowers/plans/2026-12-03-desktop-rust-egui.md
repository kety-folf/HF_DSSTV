# HF_DSSTV Desktop in Rust (egui) Implementation Plan, phase 1 (broadcast)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Rust + egui desktop app that replaces the Python app for broadcast send/receive on air, built on `hfcore`, with connected mode designed in for phase 2.

**Architecture:** Cargo workspace `desktop/` with `hfstation` (sans-IO station engine, ports, sessions, guards, picture prep, simulator), `hfrig` (rig backends), `hftools` (CLI), `hfdesk` (egui app, cpal audio, threads). `hfcore` (`build/android/core`) is a path dependency. The Python package is the reference: every ported module gets golden fixtures or translated tests from it.

**Tech Stack:** Rust stable 2021; eframe/egui; cpal; serialport; image; webp (libwebp); serde/serde_json; rustfft; trash; rand (+ rand_distr); clap. Python 3.12 venv (`.venv`) for fixture generation and cross-decode.

**Spec:** `docs/superpowers/specs/2026-12-03-desktop-rust-egui-design.md`

## Global Constraints

- On-air protocol unchanged: Rust TX must decode in Python and Android; Python/Android TX must decode in Rust. Decoded picture bytes identical.
- `hfcore` changes limited to: `jni` behind a default-on feature `jni`; nothing else in phase 1. Android build and `cargo test --release` in `build/android/core` must stay green.
- Config: same file (`HF_DSSTV_CONFIG`, else `%APPDATA%\HF_DSSTV\config.json`, else `$XDG_CONFIG_HOME/hf_dsstv/config.json` or `~/.config/hf_dsstv/config.json`), same keys, types, defaults and validation messages as `hf_dsstv/station/config.py`. Unknown keys: warning, ignored. Rust writes no keys Python doesn't know. Atomic save (temp file + rename).
- Rust-only UI state lives in `desktop_ui.json` beside `state.json`; the busy floor stays in `state.json` in the Python format.
- Station engine behaviour = `hf_dsstv/station/engine.py` (its docstring is the spec): RX zeroed (not skipped) while keyed and for `ptt_tail_ms + 100 ms` after; busy detector not fed then; segment guard then busy wait before keying; PTT lead → play → end → tail → un-key; one over at a time, supersede; CW ID with 1.0 s gap; any error in poll stops audio and un-keys.
- PTT is never left keyed: un-key retried every poll on failure; `Drop` of the station's rig owner un-keys (also while unwinding); UI watchdog un-keys if the station thread dies.
- Never fall back to a default sound device when a configured one is missing: sending off, reason shown.
- No panics reachable from audio callbacks, rig I/O or received data; `catch_unwind` or `Result` at thread tops.
- UI thread never blocks on serial, network, file decode or DSP.
- Windows x64 and Linux x64. Release names `HF_DSSTV-windows-x64.exe`, `HF_DSSTV-linux-x64` now carry the Rust app; Python builds leave the release.
- Tests never open real sound devices, serial ports or rigs (fakes only), except tests marked `#[ignore]` named `hardware_*`.
- Never key a radio or open a real serial port during development without the owner's go-ahead.

## Review Focus

1. Sound card at 44.1 kHz or a USB codec that only offers 48 kHz stereo: capture must still decode and playback must play at the right pitch (tests in Task 12).
2. Rig that stops answering mid-over (rigctld killed, USB cable pulled): PTT un-key retried, RigProblem shown, no hang of the UI or station thread (tests in Tasks 9 and 11).
3. Config from the Python app with odd values (null ports, int where float expected, unknown keys, NOT_LISTED without ack, lowercase callsign): loaded exactly as Python would, or the same error text (tests in Task 2).
4. Picture inputs: huge photos, transparent PNGs, EXIF-rotated JPEGs, 1-pixel-high images, non-images: same outcome as Python (tests in Task 6).
5. Received pictures named with `/` in callsigns, name collisions in the folder, own callsign: same files as Python (tests in Task 6 and Task 9).

---

## Phase 1 file map

```
desktop/Cargo.toml                         workspace
desktop/station/src/{lib,config,segments,rigmode,busy,cwid,picture,store,sim,ports,actions,session,broadcast,engine,events,state}.rs
desktop/station/data/nz_segments.json      copy of hf_dsstv/data/nz_segments.json (include_str!)
desktop/station/tests/golden/              fixtures written by desktop/station/tests/make_golden.py
desktop/rig/src/{lib,base,serial_ptt,pmr171,hamlib,flrig,vox,factory}.rs
desktop/cli/src/main.rs                    binary hf_dsstv_tool
desktop/app/src/{main,theme,audio,worker,ui/*}.rs   binary HF_DSSTV
.github/workflows/desktop.yml              Rust desktop CI
```

### Task 1: Workspace, hfcore feature gate, CI

**Files:** Create `desktop/Cargo.toml`, `desktop/station/{Cargo.toml,src/lib.rs}`, `desktop/rig/...`, `desktop/audio/...` (`hfaudio`), `desktop/cli/...`, `desktop/app/...` (stubs), `desktop/rust-toolchain.toml` (`channel = "stable"`), `.github/workflows/desktop.yml`. Modify `build/android/core/Cargo.toml`, `build/android/core/src/lib.rs`.

**Interfaces:** Produces crate names `hfstation`, `hfrig`, `hftools` (bin `hf_dsstv_tool`), `hfdesk` (bin `HF_DSSTV`); every crate depends on `hfcore = { path = "../../build/android/core", default-features = false }`.

- [ ] Step 1: In hfcore add `[features] default = ["jni"]`, `jni = ["dep:jni"]`, `jni` optional; `#[cfg(feature = "jni")] pub mod jni;`. Run `cargo test --release` in `build/android/core` (all pass) and `cargo build --release --no-default-features` (builds).
- [ ] Step 2: Workspace with the four crates (empty `lib.rs` / `main.rs` printing nothing). `cargo build` in `desktop/` passes.
- [ ] Step 3: `desktop.yml`: on push/PR touching `desktop/**` or `build/android/core/**`; matrix windows-2022 + ubuntu-22.04 (apt `libasound2-dev libudev-dev pkg-config` plus egui's `libxkbcommon-dev libgl1-mesa-dev libwayland-dev`); `cargo test --workspace --release`; Python 3.12 + `pip install -e .[dev]` for golden/cross-decode tests (they skip with a message if `HF_DSSTV_PY` is unset; CI sets it to `python`).
- [ ] Step 4: Commit `build: desktop Rust workspace and CI; hfcore jni feature`.

### Task 2: Config

**Files:** `desktop/station/src/config.rs`, `desktop/station/tests/config.rs`, fixtures `tests/golden/config/*.json` + `expected.json`.

**Interfaces:** Produces
`pub struct RigConfig { backend: Backend, host: String, port: Option<u16>, serial_port: String, serial_line: Line, serial_invert: bool, serial_baud: u32 }`,
`pub enum Backend { Flrig, Hamlib, Serial, Pmr171, Vox }` (serde lowercase), `pub enum Line { Rts, Dtr }`,
`pub struct StationConfig { callsign, audio_in: Option<DeviceSpec>, audio_out: Option<DeviceSpec>, tx_level: f64, center_hz: f64, rig, ptt_lead_ms: u32, ptt_tail_ms: u32, default_profile: String, redundancy: f64, auto_accept, cw_id, cw_wpm: u32, segments_file: Option<String>, rx_dir: String, mmsstv_dir: Option<String>, busy_warn_s: f64, country: Country, not_listed_ack: bool }` with Python's defaults,
`pub enum DeviceSpec { Index(i64), Name(String) }`,
`pub fn default_config_path() -> PathBuf`, `pub fn config_from_value(v: &serde_json::Value) -> Result<(StationConfig, Vec<String>), String>` (warnings), `pub fn load_config(p: Option<&Path>) -> Result<(StationConfig, Vec<String>), String>`, `pub fn save_config(c: &StationConfig, p: Option<&Path>) -> std::io::Result<()>`, `pub fn effective_rx_dir(c: &StationConfig) -> PathBuf` (Python `live.effective_rx_dir`).

- [ ] Step 1: `make_golden.py` section `config`: for each case in `tests/station/test_config.py` + `test_country_config.py` (+ cases: int for float, bool for int, null port, unknown key, lowercase callsign, NOT_LISTED without ack, non-object file), write the input and Python's outcome (`asdict` or the exact `ValueError` text) to `expected.json`.
- [ ] Step 2: Test `config_matches_python_cases` iterates the fixtures: Ok values equal field by field; errors equal Python's message text. Test `save_then_python_loads` writes with `save_config`, runs `$HF_DSSTV_PY -c "from hf_dsstv.station.config import load_config; ..."` and compares. Test `default_path_env_override`.
- [ ] Step 3: Implement with `serde_json::Value` walking (not derive) so type rules and messages match Python's `_coerce`; callsign through `hfcore::link::callsign::normalize`.
- [ ] Step 4: Tests pass; commit.

### Task 3: Segments, rig mode

**Files:** `desktop/station/src/{segments,rigmode}.rs`, `desktop/station/data/nz_segments.json`, tests `tests/segments.rs`.

**Interfaces:** `pub struct Segment { band, start_hz: i64, end_hz: i64, note }`, `pub struct SegmentTable { segments, source, verified }`, `pub struct GuardResult { ok: bool, reason: String }`, consts `NO_READOUT`, `UNVERIFIED_PREFIX`, `pub fn load_segments(p: Option<&Path>) -> Result<SegmentTable, String>` (None = embedded NZ), `pub fn sideband_of(mode: Option<&str>) -> &'static str`, `pub fn check_segment(t: &SegmentTable, dial_hz: Option<f64>, sideband: &str, center_hz: f64, half_bw_hz: f64) -> GuardResult`; `pub const MODE_HINT`, `pub fn normalize_mode(&str) -> String`, `pub fn is_sideband_mode(Option<&str>) -> Option<bool>`.

- [ ] Step 1: Translate `tests/station/test_segments.py` and `test_rigmode.py` to Rust (same names, same expected reason strings).
- [ ] Step 2: Implement (regexes as in Python via `regex` crate); pass; commit.

### Task 4: Busy detector

**Files:** `desktop/station/src/busy.rs`, `tests/busy.rs`, fixtures `tests/golden/busy/*.json`.

**Interfaces:** `pub struct BusyDetector` with `new(center_hz, window_s, threshold_db, abs_threshold_db, min_history_s, floor_rise_db_per_s)` and `Default` = Python defaults; `seed_floor(db)`, `reseed()`, `busy_for_s() -> f64`, `floor_db() -> Option<f64>`, `feed(&[f32])` (8 kHz), `ready()`, `level_db()`, `abs_level_db()`, `is_busy()`.

- [ ] Step 1: Golden: Python feeds 4 traces (noise only; noise then in-band signal; out-of-band signal; floor rise) in 0.25 s chunks and records `ready/is_busy/level_db/abs_level_db/floor_db/busy_for_s` after each chunk.
- [ ] Step 2: Test `busy_matches_python_traces` (booleans exact, dB within 0.05) + translated `tests/station/test_busy.py`.
- [ ] Step 3: Implement (rustfft, NFFT 512, same windows/percentiles); pass; commit.

### Task 5: CW ID

**Files:** `desktop/station/src/cwid.rs`, `tests/cwid.rs`, fixture `tests/golden/cwid_ZL4DOG_20.f32`.

**Interfaces:** `pub fn cw_id_seconds(call: &str, wpm: f64) -> Result<f64, String>`, `pub fn cw_id_audio(call: &str, wpm: u32, tone_hz: f64, level: f64) -> Result<Vec<f32>, String>` (8 kHz, `"DE " + call`).

- [ ] Step 1: Golden audio for 3 calls/speeds; test sample-wise within 1e-6, errors for unsendable chars match Python text; translate `test_cwid.py`.
- [ ] Step 2: Implement; pass; commit.

### Task 6: Picture prepare, compress, strips, store

**Files:** `desktop/station/src/{picture,store}.rs`, `tests/picture.rs`, fixtures `tests/golden/picture/`.

**Interfaces:** `pub enum SizePreset { Small, Qvga, Vga, Original }` (`(160,120)`, `(320,240)`, `(640,480)`, none; `MAX_ORIGINAL = (640,496)`); `pub fn load_image(p: &Path) -> Result<RgbImage, String>` (EXIF orientation, alpha flattened as Python); `pub fn prepare_image(img: &RgbImage, p: SizePreset) -> RgbImage`; `pub fn compress_webp(img: &RgbImage, quality: u8) -> Vec<u8>`; `pub fn pad_to_strips(img, rows) -> RgbImage`; `pub fn encode_strips(img, quality, rows) -> Vec<Vec<u8>>`; store: `pub fn picture_stem(from: &str, tid: u8) -> String`, `pub fn free_stem(dir: &Path, stem: &str) -> String`, `pub fn save_received_picture(dir, header: &ImageHeader, webp: &[u8], mean_snr_db: Option<f64>, freq_offset_hz: Option<f64>, freq_hz: Option<f64>) -> io::Result<(PathBuf, bool)>`, `pub fn save_strip_picture(...)` (same files and JSON sidecar keys as Python), `pub fn render_strips(status: &hfcore::picture::strips::StripStatus, ...) -> RgbImage`.

- [ ] Step 1: Golden: Python prepares 8 inputs (photo JPEG with EXIF rotate 6, RGBA PNG, palette PNG with transparency, 1×1, 4000×3000, 17-row image, grayscale, BMP) for each preset; records output size, mean RGB and WebP byte length at q 30/60/90; sidecar JSON for a sample header.
- [ ] Step 2: Tests: dimensions exact; mean RGB within 2 per channel; WebP length within ±15 %; every Rust WebP decodes in Python (`$HF_DSSTV_PY`); sidecar keys/values equal; `free_stem` collision cases from `tests/picture/test_store.py`; strips cases from `tests/picture/test_strips.py` (encode side; assembly is hfcore's).
- [ ] Step 3: Implement (`image` resize `Lanczos3`, `webp` crate encoder with method 6); pass; commit.

### Task 7: Channel simulator

**Files:** `desktop/station/src/sim.rs`, `tests/sim.rs`.

**Interfaces:** `pub const CHANNELS: [&str; 6]` (`awgn`, `good`, `moderate`, `poor`, `nvis`, `lowlat_moderate` with Python's (delay, spread)); `pub fn simulate(x: &[f32], snr_db: f64, channel: &str, freq_hz: f64, ppm: f64, seed: u64, phase_noise: f64) -> Result<Vec<f32>, String>` (offset/drift → phase noise → Watterson fading → AWGN; SNR in 2500 Hz).

- [ ] Step 1: Tests (statistical; numpy's RNG stream is not reproduced): measured SNR within 0.3 dB of target over 60 s; fading tap Doppler spread within 20 % of profile; same seed → same output; translate `tests/sim/test_channel.py` assertions that are not RNG-exact.
- [ ] Step 2: Test `rust_sim_decode_rates_match_python`: for STANDARD at the sweep points used by `build/android/core/tests` (awgn/good/moderate), Rust-sim + hfcore decode rate within ±10 percentage points of Python-sim + Python decode (20 frames each).
- [ ] Step 3: Implement (`rand_chacha` seeded, `rand_distr::Normal`); pass; commit.

### Task 8: Ports, actions, sessions, broadcast sender

**Files:** `desktop/station/src/{ports,actions,session,broadcast}.rs`, `tests/broadcast.rs`.

**Interfaces:**
`pub trait Clock { fn now(&self) -> f64; }`, `ManualClock { advance(dt) }`, `WallClock`;
`pub trait AudioPort { fn read(&mut self) -> Vec<f32>; fn play(&mut self, s: Vec<f32>); fn is_playing(&self) -> bool; fn stop(&mut self); }` (8 kHz mono), `MemoryAudio { push, played_between(t0,t1) }`;
`pub trait Rig: Send { fn name(&self) -> &str; fn ptt(&mut self, on: bool) -> Result<(), RigError>; fn get_freq(&mut self) -> Result<Option<f64>, RigError>; fn set_freq(&mut self, hz: f64) -> Result<(), RigError>; fn get_mode(&mut self) -> Result<Option<String>, RigError>; fn close(&mut self); }`, `pub struct RigError(pub String)`, `pub fn release_ptt(r: &mut dyn Rig) -> Result<(), RigError>` (one retry), `FakeRig` (scripted failures, records calls);
`pub type FrameSpec = (u8 /*profile id*/, FrameClass, Vec<Vec<u8>>)`; `pub enum SessionEvent { StateChanged{state,detail}, Progress{received,needed}, Completed{header}, Failed{reason} }`; `pub enum Action { Transmit(Transmit), SetTimer{name,delay_s}, CancelTimer{name}, Notify(SessionEvent) }`; `pub struct Transmit { frames, cw_id, needs_busy_check, tx_id: u32 }`;
`pub trait Session { fn start(&mut self) -> Vec<Action>; fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action>; fn abort(&mut self) -> Vec<Action>; fn on_control(&mut self, msg: &[u8], snr_db: f64) -> Vec<Action>; fn on_timer(&mut self, name: &str) -> Vec<Action>; fn state(&self) -> &str; fn peer(&self) -> &str; fn is_terminal(&self) -> bool; }` (`on_control` takes raw control packet bytes until phase 2 adds `hfcore::link::control`);
`pub struct BroadcastSender` with `new(my_call, transfer_id, webp, header, redundancy, cw_id)` and `striped(my_call, bands, headers, redundancy, cw_id)`, `n_frames()`, `header()`;
`pub trait SessionFactory { fn on_connect(&mut self, from: &str, to: &str, pkt: &[u8]) -> Option<Box<dyn Session>>; }` with `IgnoreConnects` (phase 1).

- [ ] Step 1: Translate the broadcast tests (from `tests/session` and `tests/station/test_engine.py` broadcast cases): frame plans equal Python's (golden: Python `BroadcastSender.start()` frames for 3 pictures/profiles, compared packet bytes exactly), tx_id strictly increasing, abort emits Failed, terminal after last tx done.
- [ ] Step 2: Implement using `hfcore::picture::transfer::plan_broadcast`; pass; commit.

### Task 9: Station engine (broadcast)

**Files:** `desktop/station/src/{engine,events,state}.rs`, `tests/engine.rs`.

**Interfaces:** `pub enum StationEvent { Log(String), Blocked{reason}, TxStarted{kind}, TxFinished{kind}, RxProgress{from,tid,received,needed,..}, FrameSeen{profile,snr_db,offset_hz,cells}, RxImage{from,path,decoded,..}, IncomingConnect{from}, SessionUpdate{role,state,detail}, RigProblem{message}, TxProgress{..}, BusyWarning{busy_for_s}, TxAudioProgress{done_s,total_s}, OwnPictureHeld{path,until_s} }` (fields as engine.py's dataclasses);
`pub struct Station` with `new(cfg: StationConfig, audio: Box<dyn AudioPort>, rig: Box<dyn Rig>, clock: Box<dyn Clock>, segments: SegmentTable, factory: Box<dyn SessionFactory>, busy_floor_db: Option<f64>) -> Result<Station, String>`, `poll()`, `take_events() -> Vec<StationEvent>`, `estimate_broadcast_s(img: &RgbImage, preset, quality, profile_id, redundancy, strips: Option<u16>) -> Result<f64, String>`, `send_broadcast(img, preset, quality, profile_id, redundancy, strips) -> Result<(), String>`, `abort()`, `send_busy_anyway_once()`, `set_ignore_bandplan(bool)`, `ignore_bandplan()`, `override_guards_once()`, `reseed_busy()`, `busy_floor_db()`, `keyed()`, `ptt_stuck()`, `transmitting()`, `discard_own_picture()`, `spectrum_rows() -> Vec<Vec<u8>>` (hfcore spectrum), `close()`;
`impl Drop for Station` un-keys; `state.rs`: `load_busy_floor(path) -> Option<f64>`, `save_busy_floor(path, Option<f64>) -> bool` (Python `state.json` format).

- [ ] Step 1: Translate every broadcast-relevant test of `tests/station/test_engine.py` and `test_operator_overrides.py` (same names, ManualClock/MemoryAudio/FakeRig): RX zeroing while keyed + tail, segment guard (in / out / unknown / unverified / override), busy wait and `send_busy_anyway_once`, PTT lead/tail timing, CW ID gap, supersede, rig error → RigProblem and un-key retries every poll, panic inside poll un-keys (test with a rig that panics on `get_freq`), own-callsign hold, received picture files, events.
- [ ] Step 2: Test `rig_stops_answering_mid_over` (Review Focus 2): FakeRig fails all calls after keying; within one poll audio stops, RigProblem once, `ptt(false)` retried each poll, `poll()` returns in < 50 ms of wall time.
- [ ] Step 3: Implement as a port of engine.py; receive path via `hfcore::modem::frames::FrameReceiver` + `TransferReceiver` + `StripAssembler`; `catch_unwind` around the body of `poll` with un-key in the handler. Pass; commit.

### Task 10: Loopback and cross-decode

**Files:** `desktop/station/src/loopback.rs`, `tests/loopback.rs`, `tests/cross_decode.rs`.

**Interfaces:** `pub fn run_loopback(img_path: &Path, caller: &str, callee: &str, snr_db: f64, channel: &str, freq_hz: f64, ppm: f64, seed: u64, profile_id: u8, strips: Option<u16>) -> LoopbackResult` (broadcast only in phase 1; `mode` arg added in phase 2).

- [ ] Step 1: Tests: two Stations over the simulator deliver the picture at 15 dB good for all six profiles, whole and strips; translated broadcast cases of `tests/station/test_loopback.py`.
- [ ] Step 2: `cross_decode`: Rust station TX audio (via `MemoryAudio`) written to WAV → `python -m hf_dsstv.tools rx` decodes identical WebP; Python `tools tx` WAV → Rust station RX gives identical WebP; off-air WAVs decode with at least `OFFAIR_MIN` frames/strips from `build/android/core/tests/golden/cross_decode.py`.
- [ ] Step 3: Pass; commit.

### Task 11: Rig backends

**Files:** `desktop/rig/src/{serial_ptt,pmr171,hamlib,flrig,vox,factory}.rs`, `desktop/rig/tests/*.rs`.

**Interfaces:** `SerialPttRig::open(port, line, invert)`, `Pmr171Rig::open(port, baud)` + pure `frame(cmd,&[u8])`, `parse_frames(&mut Vec<u8>)`, `parse_status(&[u8]) -> Status`, `mode_name(u8)`; `HamlibRig::new(host, port)` (rigctld TCP, lazy connect, 2 s timeout, reconnect once, `T 1/0`, `f`, `F`, `m`); `FlrigRig::new(host, port)` (XML-RPC via `ureq`, 2 s timeout: `rig.set_ptt`, `rig.get_vfo`, `rig.set_vfo`, `rig.get_mode`); `VoxRig`; `pub fn make_rig(c: &RigConfig) -> Result<Box<dyn Rig>, RigError>` with `DEFAULT_PORTS` flrig 12345, hamlib 4532. Serial access behind a `SerialLine` trait so tests use a fake.

- [ ] Step 1: Translate `tests/rig/test_{factory,flrig,hamlib,pmr171,serial}.py`: PMR-171 frames byte-exact (CRC, header), hamlib against an in-test `TcpListener` mock rigctld (including dropped connection mid-command), flrig against a mock HTTP XML-RPC server, serial RTS/DTR/invert on the fake line, factory errors as Python.
- [ ] Step 2: Implement; pass; commit.

### Task 12: Audio (cpal)

**Files:** new library crate `desktop/audio` (`hfaudio`): `desktop/audio/src/lib.rs`, `desktop/audio/tests/audio.rs`; app and cli depend on it (ledger ruling R1).

**Interfaces:** `pub struct CpalAudio` implementing `hfstation::ports::AudioPort`: `open(input: Option<&DeviceSpec>, output: Option<&DeviceSpec>) -> Result<CpalAudio, AudioError>`; `pub fn list_devices() -> Vec<DeviceInfo { index, name, inputs, outputs, default_rate }>`; `pub fn match_device(spec: Option<&DeviceSpec>, devs: &[DeviceInfo], kind: Kind) -> Result<Option<usize>, AudioError>` (None spec = system default; spec not found = Err, never default); `pub struct RateConverter` (any device rate ↔ 8 kHz: `StreamingDecimator` when rate % 8000 == 0, else polyphase rational resampler); input mixes channels to mono; 60 s ring buffers; `tx_level` peak scaling as Python `scale_to_peak`.

- [ ] Step 1: Tests (no device): `match_device` cases from `tests/ui/test_settings_devices.py` and `tests/audio/test_live.py`; `RateConverter` at 44100/48000/96000: 1 kHz tone in → 1 kHz out (±1 Hz), length ratio exact over 10 s, no panic on 1-sample blocks; a frame built by hfcore at 8 kHz, up to 44.1 kHz and back, decodes.
- [ ] Step 2: Implement (cpal callbacks only copy into lock-free `ringbuf`); test `hardware_loopback_vac` (`#[ignore]`, Virtual Audio Cable) plays a frame and decodes it. Commit.

### Task 13: CLI (hftools)

**Files:** `desktop/cli/src/main.rs`, `desktop/cli/tests/cli.rs`.

**Interfaces:** binary `hf_dsstv_tool` with clap subcommands and the same flags/defaults as `hf_dsstv/tools/__main__.py`: `tx IMAGE OUT --call --profile --preset --quality --strips --redundancy --center`, `rx INPUT OUTDIR --center`, `sim INPUT OUT --snr --channel --offset --ppm --seed`, `loopback IMAGE --snr --channel --offset --ppm --seed`, `devices`, `config [show|set KEY VALUE|path]`, `listen`, `send IMAGE ...`. Exit codes and output lines as Python.

- [ ] Step 1: Translate `tests/tools/test_cli_e2e.py` (tx→sim→rx round trip; Rust tx decodes in Python rx and vice versa) and the non-hardware parts of `test_live_cli.py` (argument errors, config set/show).
- [ ] Step 2: Implement; pass; commit.

### Task 14: App shell, theme, station worker, PTT safety

**Files:** `desktop/app/src/{main,theme,worker}.rs`, `desktop/app/src/ui/{top_bar,waterfall}.rs`, `desktop/app/tests/worker.rs`.

**Interfaces:** `pub enum Command { Send{..}, SendToFile{..}, Abort, SendBusyAnyway, SetIgnoreBandplan(bool), ReseedBusy, DiscardOwn, ApplySettings(StationConfig), Shutdown }`; `pub struct Snapshot { keyed, transmitting, busy, busy_for_s, freq_hz, mode, rig_ok, bandplan: GuardResult, spectrum_rows, last_frame: Option<FrameSeen>, tx_progress }`; `pub fn spawn_worker(cfg, factory: impl FnOnce(&StationConfig) -> Result<(Box<dyn AudioPort>, Box<dyn Rig>), String>) -> WorkerHandle { tx: Sender<Command>, rx: Receiver<WorkerMsg>, join }`; worker polls every 20 ms, polls rig freq/mode every 5 s while idle (`MODE_POLL_S`), applies settings when no transfer runs; panic hook + `WorkerHandle::drop` → shutdown; watchdog: if the thread ends unexpectedly the UI calls `make_rig(cfg).ptt(false)` once.
Theme: dark palette from the mockup (`#121419` bg, `#1a1d23` bars, `#1f2229` surface, `#171a20` cards, `#2c3039` borders, `#e6e8ee` text, `#9aa1ad` muted, `#8ab4ff` accent, `#5fd07e`/`#8fdca8` RX, TX red `#ff6b5e`), Inter + JetBrains Mono embedded, rounded 8–12 px. Waterfall colour map = Android's (`Waterfall.kt`), 0–4 kHz, band and centre markers.

- [ ] Step 1: Worker tests with fake audio/rig: commands reach the station; `Shutdown` un-keys; a panic injected in the factory-made rig during TX → worker thread ends, watchdog un-keys via a second FakeRig; settings applied mid-transfer wait until the end.
- [ ] Step 2: Implement shell: top bar (with the "⋯" menu: Export transmission…, Decode audio file… (runs the `rx` path on a background thread, results into the gallery), Open received folder, Quit) + waterfall strip + empty tabs + status bar; window title `HF DSSTV`; window size/position and Monitor open state saved to `desktop_ui.json` (never `state.json`); busy floor loaded/saved via `state.rs`; loads config (errors shown in a banner, station off). Run it once locally (no radio: VOX + default devices disabled) and screenshot for the owner.
- [ ] Step 3: Commit.

### Task 15: Send, Receive, Gallery tabs, log

**Files:** `desktop/app/src/ui/{send,receive,gallery,log,status}.rs`.

- [ ] Step 1: Build per the design's Screens list and the mockup artboards Main/Receive (canvas `https://claude.ai/artifact/6teLsF2ABspSyHY8UhnRmH`): picture loading and estimate on a background thread; Send / Send to file (WAV via `hound`, same output as Python "Export transmission") / Abort / Send anyway (only while held busy) / Ignore band plan (resets on restart); Receive tile updates from events; own-picture Discard for 3 s; Gallery grid with open, open folder, Delete → `trash::delete` after confirm; collapsible log with Python's message texts.
- [ ] Step 2: UI logic tests on the view-model structs (no rendering): send disabled without callsign/picture/working station; Send anyway visible only while `Blocked{busy}`; delete moves both PNG and sidecar.
- [ ] Step 3: Commit.

### Task 16: Monitor window and Settings

**Files:** `desktop/app/src/ui/{monitor,settings}.rs`.

- [ ] Step 1: Monitor as an egui viewport (`ViewportBuilder`, own title "HF DSSTV monitor"): large waterfall with frame markers, constellation (last frame's cells), SNR/offset/profile/codewords, speed and contrast.
- [ ] Step 2: Settings panel per the Screens list: all fields validated through `config_from_value`; NOT_LISTED requires ticking the acknowledgement with Python's warning text; Test connection (opens rig, reads freq/mode, never keys); audio level meter from the worker; Save writes `config.json` and applies (after the current transfer).
- [ ] Step 3: Tests: settings round trip through `config_from_value` equals the form; Test connection never calls `ptt(true)` (FakeRig). Commit.

### Task 17: Release switch and README

**Files:** `.github/workflows/release.yml`, `.github/workflows/desktop.yml`, `README.md`, `scripts/build_desktop.ps1`, `scripts/build_desktop.sh`.

- [ ] Step 1: release.yml: replace the PyInstaller build steps with `cargo build --release -p hfdesk` on windows-2022/ubuntu-22.04, copying `HF_DSSTV.exe` / `HF_DSSTV` to the existing asset names; keep the pytest job (reference suite) and the Android job; release body updated (Rust app; Linux needs `libasound2`).
- [ ] Step 2: README: download section and "Desktop: run from source" now Rust (`cargo run --release -p hfdesk` in `desktop/`); Python section moved under "Reference implementation (tests only)".
- [ ] Step 3: Push branch (owner asked for pushes earlier only per request: ask first), check CI green. Commit.

### Task 18: On air (owner)

- [ ] Step 1: Ask the owner before anything keys a radio. With the owner: Settings import from the Python config; Test connection on their rig; receive a broadcast from the phone; send whole and striped to the phone; check band-plan guard and busy hold behave as in Python; CW ID heard.
- [ ] Step 2: Record results in the ledger; fix anything found under the normal review loop.
