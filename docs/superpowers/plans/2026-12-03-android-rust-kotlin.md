# Android Kotlin + Rust Rewrite Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the Python/Chaquopy Android proof of concept with a Kotlin (Compose) app on a Rust core that sends and receives one-way picture broadcasts, whole or striped, interoperable with the desktop HF_DSSTV.

**Architecture:** A Rust crate `hfcore` (`build/android/core`) is a port of the desktop's modem, link layer, resampler, RaptorQ fountain and broadcast transfer code, tested on the PC with `cargo test` against golden fixtures generated from the Python code. The Kotlin app calls it through a narrow JNI surface (`HfCore`) and keeps the phone-verified USB PTT/CAT and USB audio code.

**Tech Stack:** Rust stable (`rustfft`, `raptorq`, `jni`, `serde_json`, `crc32fast`, `base64`), `cargo-ndk`, Android NDK, Kotlin 1.9.24, AGP 8.5.2, Jetpack Compose (compiler 1.5.14) + Material 3, usb-serial-for-android 3.8.1.

**Spec:** `docs/superpowers/specs/2026-12-03-android-rust-kotlin-design.md`

## Global Constraints

- Python (`hf_dsstv/`, run with `.venv\Scripts\python.exe`) is the reference. The desktop code and its wire format are not changed.
- Port only the on-air default configuration: dense pilots (`PILOT_SPACING = 3`), `PHASE_TRACKING = False`, `DD_PHASE = False`, `TIME_INTERP = "linear"`, `TIME_INTERP_VAR = "off"`. Sparse pilots, cubic interpolation and the session/ARQ code are not ported.
- f64 throughout the Rust DSP.
- Broadcast `to` call is `"CQ"`. Whole picture transfer id = `crc32(webp) & 0xFF`; striped base id = `crc32(concat(bands)) & 0xFF`, band i id = `(base + i) & 0xFF`.
- Transmission audio: 0.5 s silence before and after, peak-normalised to 0.9, mono int16 at 48000 Hz.
- Rust never panics across JNI: every exported function wraps its body in `catch_unwind` and throws a Java exception with a one-line message.
- Android: `minSdk 24`, `compileSdk/targetSdk 34`, ABIs `arm64-v8a` (required) and `x86_64`.
- Keep `UsbSerialOpener`, `DigirigPtt`, `Pmr171Ptt` (+ `Pmr171FrameTest`), `Ptt`, `UsbAudio` behaviour; keep the PMR-171 USB/LSB check before listen/transmit and PTT release in `finally`.
- Screen-on only: `FLAG_KEEP_SCREEN_ON` while listening/transmitting; `onStop` aborts TX (PTT released) and stops listening.
- No git on PATH: tasks end with a checkpoint line in the ledger instead of a commit, unless git becomes available.
- Downloads (Rust, NDK, cargo-ndk, crates, Gradle deps) only after the owner approves in chat.

## Review Focus

1. **Desktop cannot decode the phone** (or the reverse) because of a tiny mismatch: header bit order, whitening, interleave stride, LLR sign, RaptorQ crate version. Pinned by golden byte/sample tests (Tasks 2-6, 9) and cross-decode tests (Task 10).
2. **PTT stuck keyed** when the transmit thread throws, the user leaves the app, or the USB device detaches mid-transmission. Pinned by `TransmitControllerTest` (Task 13).
3. **Received data crashes the app**: random/corrupt frames, a header with absurd length, a RaptorQ packet with a bad block number. Pinned by fuzz-style tests in Task 9 and `catch_unwind` tests in Task 11.
4. **Real-time receive falls behind** on the phone (DSP too slow or done on the main thread). Pinned by the speed test in Task 8 and the on-phone measurement in Task 14.
5. **Odd input pictures**: huge photos, PNG with transparency, rotated JPEGs (EXIF), tiny images, height not a multiple of the strip rows. Pinned by `ImagePrepTest` (Task 12).

---

### Task 0: Toolchain

**Files:** none in the repo.

- [ ] **Step 1: Ask the owner to approve the downloads** (rustup + stable toolchain about 1 GB, Android NDK about 1.5 GB through sdkmanager, cargo-ndk). Wait for a yes.
- [ ] **Step 2: Install** rustup (stable, MSVC host), `rustup target add aarch64-linux-android x86_64-linux-android`, the NDK with `sdkmanager "ndk;26.3.11579264"`, and `cargo install cargo-ndk`.
- [ ] **Step 3: Verify:** `cargo --version`, `cargo ndk --version`, and that `%LOCALAPPDATA%\Android\Sdk\ndk\26.3.11579264` exists.

### Task 1: Golden fixtures from Python

**Files:**
- Create: `build/android/core/tests/golden/make_golden.py`
- Create (generated): `build/android/core/tests/golden/data/*` (`.json`, `.bin` as little-endian f64/i16/u8 arrays, short 8 kHz WAVs)

**Interfaces:**
- Produces: fixture files named in the later tasks, plus `README.md` in `golden/` saying how to regenerate: `.venv\Scripts\python.exe build\android\core\tests\golden\make_golden.py`.

- [ ] **Step 1: Write `make_golden.py`** that imports `hf_dsstv` and writes, with fixed seeds:
  - `params.json`: every `PROFILES` entry (name, id, bits per cell, LDPC rate, codewords per frame, info bytes per codeword), `FRAME_SAMPLES`, `symbol_layout()`, `carrier_bins(1500)`, `CARRIER_GAINS`, `PILOT_SEQ`, `REF_SEQ`, `SC_SEQ`, `HEADER_SCRAMBLE`, `WHITENING_PRBS` (first 5*672).
  - `link.json`: pack/unpack of 10 callsigns (incl. `"CQ"`, `"ZL4DOG"`, `"VK2/ZL1ABC"`); `crc16` of 5 byte strings; `pack_packet` for each `PacketType` at 3 sizes.
  - `header_<pid>_<class>.bin`: `encode_header` output for every profile id and frame class; `decode_header` results for 20 noisy soft vectors.
  - `mapping_<bpc>.bin`: `map_bits` of 600 random bits and `demap_llr` of 100 noisy cells at noise_var 0.1 for each bits-per-cell.
  - `interleave.bin`: `interleave`/`deinterleave` of a 672-bit vector.
  - `ldpc_<rate>.bin`: `LdpcCode.encode` of 5 random info words; `decode` outputs (bits + ok flag) for 5 noisy LLR vectors at two noise levels.
  - `frame_<profile>.bin`: `build_frame(profile, FrameClass.DATA, payloads, 1500.0)` for fixed random payloads, every profile.
  - `resample.bin`: `to_modem_rate` of 1 s of 48 kHz noise, `from_modem_rate(..., 48000)` of 0.5 s of 8 kHz noise, `StreamingDecimator(48000).process` over blocks of 4800, 1000 and 7 samples.
  - `plan_<profile>.bin`: `plan_broadcast` of a fixed 1242-byte WebP (from `testing/sweep/test_160x128.png`, SMALL, quality 60) with redundancy 0.25: every packet's bytes, frame classes in order; plus a 3-band striped plan (`encode_strips`, rows 16) for STANDARD.
  - `rx_<case>.wav` + `rx_<case>.json`: `tools tx` style transmissions of that picture through `sim.channel.simulate` for: clean; AWGN at 5 SNRs per profile around its 50 % point at 0.5 dB steps; `good`, `moderate`, `poor` channels at one SNR each; +20 Hz offset; +100 ppm clock. JSON holds Python's decoded frame count, per-frame SNR, and the picture bytes decoded (hex) or null.
- [ ] **Step 2: Run it** and check the data folder is under 60 MB (shorten sweeps if not).

### Task 2: Crate, params and link layer

**Files:**
- Create: `build/android/core/Cargo.toml` (`crate-type = ["cdylib", "rlib"]`), `src/lib.rs`, `src/modem/params.rs`, `src/link/{mod,callsign,crc,packets}.rs`
- Test: `core/tests/link_golden.rs`, `core/tests/params_golden.rs`

**Interfaces:**
- Produces: `params::{FS, NFFT, NCP, NSYM, RAMP, NCARRIERS, FRAME_SAMPLES, FRAME_SECONDS, DEFAULT_CENTER_HZ, Profile { id, name, bits_per_cell, rate, codewords_per_frame }, PROFILES, profile_by_id(u8) -> Option<&Profile>, Profile::info_bytes_per_codeword(&self) -> usize, symbol_layout() -> Vec<SymKind>, carrier_bins(center_hz: f64) -> Vec<usize>}`; `callsign::{normalize(&str) -> Result<String, String>, pack(&str) -> [u8; 8], unpack(&[u8]) -> String}`; `crc::crc16(&[u8]) -> u16`; `packets::{PacketType, Packet { ptype, transfer_id: u8, index: u16|u32 as Python, payload: Vec<u8> }, pack(&Packet, size) -> Vec<u8>, unpack(&[u8]) -> Option<Packet>, PACKET_OVERHEAD}`.

- [ ] **Step 1: Write the failing tests** comparing every value in `params.json` and `link.json` exactly.
- [ ] **Step 2: Run** `cargo test --test params_golden --test link_golden` → fails (missing modules).
- [ ] **Step 3: Implement** by porting `params.py`, `callsign.py`, `crc.py`, `packets.py`.
- [ ] **Step 4: Run** the tests → pass.
- [ ] **Step 5: Checkpoint** in the ledger.

### Task 3: Frame header, mapping, interleave, whitening

**Files:**
- Create: `src/link/frame_header.rs`, `src/modem/{mapping,interleave}.rs`, whitening in `src/modem/frames.rs`
- Test: `core/tests/coding_golden.rs`

**Interfaces:**
- Produces: `frame_header::{FrameClass, encode(profile_id: u8, class) -> Vec<f64>, decode(soft: &[f64]) -> Option<(u8, FrameClass, f64)>}`; `mapping::{map_bits(&[u8], bpc) -> Vec<Complex64>, demap_llr(&[Complex64], noise_var: &[f64] or f64, bpc) -> Vec<f64>}` (match Python's broadcasting of `noise_var`); `interleave::{interleave, deinterleave}`; `frames::whitening_prbs(n) -> Vec<u8>`.

- [ ] **Step 1: Failing tests:** header/mapping/interleave fixtures; values within 1e-9, decisions exact.
- [ ] **Step 2: Run** → fail.
- [ ] **Step 3: Implement** (`logsumexp` and the 32x32 Hadamard by hand).
- [ ] **Step 4: Run** → pass.
- [ ] **Step 5: Checkpoint.**

### Task 4: LDPC

**Files:**
- Create: `src/modem/{ldpc,ldpc_tables}.rs`
- Test: `core/tests/ldpc_golden.rs`

**Interfaces:**
- Produces: `LdpcCode::new(rate: Rate) -> LdpcCode`, `encode(&self, info: &[u8]) -> Vec<u8>`, `decode(&self, llr: &[f64], max_iter: usize) -> (Vec<u8>, bool)`; codes built once (`OnceLock`).

- [ ] **Step 1: Failing tests:** encode equals fixtures exactly; decode returns the same bits and ok flag as Python for every fixture vector.
- [ ] **Step 2: Run** → fail.
- [ ] **Step 3: Implement**: port `_layers`, `_gf2_solve`, `_build` and the layered min-sum with `ALPHA = 0.75`, using index lists instead of `scipy.sparse`.
- [ ] **Step 4: Run** → pass.
- [ ] **Step 5: Checkpoint.**

### Task 5: OFDM transmit and build_frame

**Files:**
- Create: `src/modem/ofdm_tx.rs`, `build_frame` and `frame_coded_bits` in `src/modem/frames.rs`
- Test: `core/tests/tx_golden.rs`

**Interfaces:**
- Produces: `frames::build_frame(profile: &Profile, class: FrameClass, payloads: &[Vec<u8>], center_hz: f64) -> Vec<f64>` (8 kHz samples, `FRAME_SAMPLES` long).

- [ ] **Step 1: Failing test:** for every profile, `build_frame` equals `frame_<profile>.bin` within 1e-9 per sample.
- [ ] **Step 2: Run** → fail.
- [ ] **Step 3: Implement** with `rustfft` inverse FFT (scale to match `np.fft.ifft`), `OUT_RMS`, ramp window.
- [ ] **Step 4: Run** → pass.
- [ ] **Step 5: Checkpoint.**

### Task 6: Resampling

**Files:**
- Create: `src/audio/resample.rs`, `src/dsp/{firwin,fir}.rs`
- Test: `core/tests/resample_golden.rs`

**Interfaces:**
- Produces: `firwin_kaiser(numtaps, cutoff_hz, beta, fs) -> Vec<f64>` (scipy `firwin`, `window=("kaiser", beta)`, scaled like scipy's default `scale=True`); `Fir { taps, state }` with `process(&mut self, x: &[f64]) -> Vec<f64>` (= `lfilter` with `zi`); `resample_poly(x, up, down) -> Vec<f64>` (scipy default window `("kaiser", 5.0)`, same filter length rule and padding); `to_modem_rate(x, rate) -> Vec<f64>`; `from_modem_rate(x, rate) -> Vec<f64>`; `StreamingDecimator::new(rate_in)`, `process(&mut self, x: &[f64]) -> Vec<f64>`.

- [ ] **Step 1: Failing tests:** each output within 1e-9 of `resample.bin`; decimator output identical whatever the block size.
- [ ] **Step 2: Run** → fail.
- [ ] **Step 3: Implement** (Bessel I0 for the Kaiser window).
- [ ] **Step 4: Run** → pass.
- [ ] **Step 5: Checkpoint.**

### Task 7: Sync and OFDM demodulator

**Files:**
- Create: `src/modem/{sync,ofdm_rx}.rs`
- Test: `core/tests/rx_units_golden.rs`, extend `make_golden.py` with `sync_*.bin` and `demod_*.bin`

**Interfaces:**
- Produces: `sync::{Baseband::new(center_hz), process(&mut self, x) -> Vec<Complex64>, sc_metric, pilot_metric (dense), smoothed, flat_top_centre, q_at, sc_at, frac_cfo_hz, mixer_bin}`; `ofdm_rx::demodulate(r: &[Complex64], centre: f64, p_sc: Complex64, ...same params as Python...) -> Option<RxResult>` with `RxResult { profile_id, class, llr: Vec<f64>, snr_db, freq_offset_hz, ... }` as Python.

- [ ] **Step 1: Extend `make_golden.py`:** baseband output, metric arrays and `flat_top_centre` for a clean and a noisy frame; `demodulate` results (header, LLRs, SNR, offset) for the clean, AWGN and `moderate` cases.
- [ ] **Step 2: Failing tests:** metrics within 1e-9; LLRs within 1e-6 relative; header and decisions exact.
- [ ] **Step 3: Run** → fail.
- [ ] **Step 4: Implement** by porting the default paths only (Global Constraints).
- [ ] **Step 5: Run** → pass.
- [ ] **Step 6: Checkpoint.**

### Task 8: Streaming FrameReceiver and RX parity

**Files:**
- Create: `FrameReceiver` and `DecodedFrame` in `src/modem/frames.rs`
- Test: `core/tests/rx_parity.rs`, `core/tests/rx_speed.rs`

**Interfaces:**
- Produces: `FrameReceiver::new(center_hz)`, `feed(&mut self, x: &[f64]) -> Vec<DecodedFrame>`, `flush(&mut self) -> Vec<DecodedFrame>`; `DecodedFrame { profile: &'static Profile, class: FrameClass, payloads: Vec<Option<Vec<u8>>>, snr_db: f64, freq_offset_hz: f64 }`.

- [ ] **Step 1: Failing tests (`rx_parity.rs`):** for each `rx_<case>.wav`, decode at 8 kHz in 1 s blocks then `flush`.
  - clean / offset / ppm / channel cases: Rust frame count ≥ Python's count, and every payload Python decoded is decoded identically.
  - AWGN sweeps: for each profile and SNR s, `rust_count(s) >= python_count(s - 0.5 dB)` (the next lower step); at the top SNR both decode every frame.
- [ ] **Step 2: Failing test (`rx_speed.rs`, `#[ignore]` in debug, run with `--release`):** decoding 60 s of STANDARD audio takes under 6 s on the PC.
- [ ] **Step 3: Run** → fail.
- [ ] **Step 4: Implement** by porting `FrameReceiver` (buffering, trimming, `_detect`, `_alias_tries`, `_expected_centre`, `_decode`).
- [ ] **Step 5: Run** both → pass.
- [ ] **Step 6: Checkpoint.**

### Task 9: Fountain, transfer and strips

**Files:**
- Create: `src/picture/{fountain,transfer,strips}.rs`
- Test: `core/tests/transfer_golden.rs`, `core/tests/transfer_robust.rs`

**Interfaces:**
- Produces: `fountain::{symbol_size(&Profile) -> usize, pool_size(k) -> usize, FountainEncoder, FountainDecoder}` (raptorq crate pinned to the version matching Python `raptorq 2.0.2`, confirmed by the byte test); `transfer::{ImageHeader, plan_broadcast(bytes, &ImageHeader, redundancy: f64) -> Result<Vec<(FrameClass, Vec<Vec<u8>>)>, String>, estimate_airtime_s, TransferReceiver::new(expire_frames), add_frame(&mut self, &DecodedFrame) -> Vec<TransferEvent>}`; `TransferEvent::{HeaderReceived, Progress, ImageComplete, TransferConflict}`; `strips::{strip_tid, strip_header, StripAssembler::add(&ImageHeader, &[u8]) -> Option<StripStatus>}` (bookkeeping only: base id, index, count, rows, received/missing; no pixel decoding).

- [ ] **Step 1: Failing tests (`transfer_golden.rs`):** `plan_broadcast` packets byte-equal to `plan_<profile>.bin` for every profile and for the striped plan; feeding those packets (as `DecodedFrame`s) to `TransferReceiver` yields `HeaderReceived`, `Progress` and an `ImageComplete` with the original bytes, also with 20 % of DATA packets dropped.
- [ ] **Step 2: Failing tests (`transfer_robust.rs`):** 10 000 random payloads, truncated packets, header with length 0 and 10 MB, DATA with block number ≠ 0: no panic, no event except as Python would.
- [ ] **Step 3: Run** → fail.
- [ ] **Step 4: Implement** by porting `fountain.py`, `transfer.py` and the `StripAssembler` bookkeeping.
- [ ] **Step 5: Run** → pass.
- [ ] **Step 6: Checkpoint.**

### Task 10: Core API and cross-decode

**Files:**
- Create: `src/api.rs`
- Create: `core/src/bin/hfcore_tool.rs` (dev tool: `tx <webp...> --call --profile --rows --out x.wav`, `rx <wav>`)
- Test: `core/tests/api.rs`, `core/tests/golden/cross_decode.py`

**Interfaces:**
- Produces: `api::build_broadcast(parts: &[Vec<u8>], from_call: &str, profile_id: u8, width: u16, height: u16, strip_rows: u8, redundancy_pct: u8, center_hz: f64, out_rate: u32) -> Result<Vec<i16>, String>`; `api::estimate_airtime(part_sizes: &[usize], profile_id, redundancy_pct) -> Result<f64, String>`; `api::Receiver::new(rate_in, center_hz)`, `feed(&mut self, pcm: &[i16]) -> Vec<ApiEvent>` where `ApiEvent` serialises to the JSON event contract in the spec (`header`, `progress`, `frame` incl. decimated `cells`, `complete` with base64 WebP and strip fields, `conflict`); `Receiver::take_spectrum(&mut self) -> Vec<u8>` (waterfall rows since last call, spec "rxSpectrum": 256 bins 0-4000 Hz, -100..0 dB → 0..255, 2048-sample Hann, 50 % overlap). (Waterfall/constellation added 2026-12-03, owner request.)

- [ ] **Step 1: Failing tests (`api.rs`):** `build_broadcast` of the fixture WebP equals `tools tx` output (`rx_clean.wav` source before the channel, regenerated at 48 kHz in `make_golden.py` as `tx_whole_48k.wav` and `tx_strips_48k.wav`) within ±1 LSB; `Receiver` fed that audio in 4800-sample blocks emits `complete` with the original WebP; whole and striped. Every `frame` event has `cells` with an even length ≤ 512; for the clean case the cells cluster on the profile's constellation points. `take_spectrum`: a 1000 Hz tone at -20 dBFS fed for 2 s gives rows of 256 bytes whose peak bin is 64 (1000/4000·256) at about (−20+100)/100·255 ± 10; a second call with no new audio returns empty; silence and NaN input never panic.
- [ ] **Step 2: Write `cross_decode.py`:** runs `hfcore_tool tx` for whole and `--rows 16`, then Python `tools rx` on the result, and asserts the picture(s) decode; and runs `hfcore_tool rx` on Python `tools tx` output. Also runs `hfcore_tool rx` and Python `tools rx` on the existing recordings (`testing/rec_audio/*.wav` real off-air captures, `testing/sweep/tiny_*.wav`, `testing/sweep/smoke.wav`, and the phone sample WAV if present) and asserts the Rust decodes at least every frame Python decodes (owner request 2026-12-03).
- [ ] **Step 3: Run** → fail.
- [ ] **Step 4: Implement** `api.rs` and the tool.
- [ ] **Step 5: Run** `cargo test` and `cross_decode.py` → pass.
- [ ] **Step 6: Checkpoint.**

### Task 10b: Desktop test suite on the Rust modem (headless check, owner request 2026-12-03)

Purpose: run the desktop's existing pytest suite and channel simulator with the Rust modem swapped in for the Python one, before any Android work. Uses the MSVC Rust toolchain (`cargo +stable-x86_64-pc-windows-msvc`), because the desktop's Python is MSVC-built; the GNU default stays for everything else.

**Files:**
- Create: `build/android/core-py/` — a separate PyO3 + maturin crate (`Cargo.toml`, `pyproject.toml`, `src/lib.rs`) depending on `hfcore` by path, so the Android `hfcore` cdylib never links PyO3. Python module name `hfcore_py`.
- Create: `build/android/core-py/hfcore_swap.py` — a pytest plugin that monkeypatches the Python modem entry points with `hfcore_py` wrappers at session start.
- Create: `build/android/core-py/README.md` — build and run commands.

**Interfaces:**
- Consumes: Task 5 `build_frame`, Task 4 LDPC encode/decode, Task 8 `FrameReceiver`, Task 9 fountain/transfer, Task 6 resampling.
- Produces: `hfcore_py` exposing those with the same argument and return types as the Python functions they replace (numpy arrays in/out, f64; float32 where Python returns float32).
- Desktop code is not changed (Global Constraints): the swap lives only in the pytest plugin.

- [ ] **Step 1:** Build `hfcore_py` into `.venv` with `maturin develop --release` using the MSVC toolchain; `python -c "import hfcore_py"` works.
- [ ] **Step 2:** Write `hfcore_swap.py`; a check in it asserts each patched name really resolves to the Rust wrapper (so a silent no-op swap fails loudly).
- [ ] **Step 3: Run** the desktop suite twice: `.venv\Scripts\python.exe -m pytest tests` (baseline) and `.venv\Scripts\python.exe -m pytest -p hfcore_swap tests` (Rust). Expected: the same pass/fail set. Any test that differs is either a Rust bug (fix in the owning module, re-run that task's golden tests) or a test that inspects Python internals (list it in the report; do not edit desktop tests).
- [ ] **Step 4:** Run the channel-simulator SNR sweep through the swapped modem; apply the Task 8 parity rule (rust(s) ≥ python(s − 0.5 dB) at points with a lower neighbour).
- [ ] **Step 5: Checkpoint.**

### Task 11: JNI and Gradle wiring; remove Python

**Files:**
- Create: `core/src/jni.rs`; `app/src/main/java/com/hfdsstv/app/HfCore.kt`
- Modify: `build/android/build.gradle.kts`, `settings.gradle.kts`, `app/build.gradle.kts` (drop Chaquopy plugin/repo; add a `cargoNdkBuild` task running `cargo ndk -t arm64-v8a -t x86_64 -o app/src/main/jniLibs build --release` before `preBuild`)
- Delete: `app/src/main/python/`, `sync_python.ps1`
- Test: `core/tests/jni_panic.rs` (panic guard helper), `app/src/test/.../HfCoreJsonTest.kt` (event JSON parsing)

**Interfaces:**
- Produces (Kotlin): `object HfCore { fun buildBroadcast(parts: Array<ByteArray>, fromCall: String, profile: Int, width: Int, height: Int, stripRows: Int, redundancyPct: Int, centerHz: Double, outRate: Int): ShortArray; fun estimateAirtime(partSizes: IntArray, profile: Int, redundancyPct: Int): Double; fun rxNew(rateIn: Int, centerHz: Double): Long; fun rxFeed(h: Long, pcm: ShortArray, n: Int): String; fun rxSpectrum(h: Long): ByteArray; fun rxFree(h: Long) }` and `sealed class RxEvent` (the `Frame` event carries `cells: FloatArray`) + `RxEvent.parseAll(json: String): List<RxEvent>`.
- Package moves from `com.hfdsstv.poc` to `com.hfdsstv.app` (applicationId too). Note: this installs as a new app beside the old POC; Task 14 uninstalls the POC.

- [ ] **Step 1: Failing tests:** the panic guard turns a panic into `Err("internal error: ...")`; `RxEvent.parseAll` parses one JSON sample of each event type.
- [ ] **Step 2: Run** → fail.
- [ ] **Step 3: Implement** JNI with the `jni` crate; `rxFree` on a freed or zero handle is a no-op.
- [ ] **Step 4: Run** `cargo test`, then `.\gradlew.bat testDebugUnitTest assembleDebug` → pass; APK contains `lib/arm64-v8a/libhfcore.so` and no Python.
- [ ] **Step 5: Checkpoint.**

### Task 12: Picture preparation and strip encoding (Kotlin)

**Files:**
- Create: `app/src/main/java/com/hfdsstv/app/picture/{SizePreset,ImagePrep,StripEncoder}.kt`
- Test: `app/src/test/java/com/hfdsstv/app/picture/ImagePrepTest.kt` (Robolectric for `Bitmap`)

**Interfaces:**
- Produces: `enum class SizePreset(val box: Pair<Int,Int>?) { SMALL(160x120), QVGA(320x240), VGA(640x480), ORIGINAL(null) }`; `ImagePrep.load(context, uri): Bitmap` (EXIF orientation applied, alpha composited on black, decoded with inSampleSize so huge photos fit in memory); `ImagePrep.prepare(src: Bitmap, preset): Bitmap` (= `prepare_image`: fit, letterbox centred on black; ORIGINAL ≤ 640x496); `ImagePrep.webp(bmp, quality): ByteArray`; `StripEncoder.encode(bmp, quality, rows): List<ByteArray>` (pad bottom with black to a multiple of `rows`, one WebP per band).

- [ ] **Step 1: Failing tests:** 4000x3000 → SMALL gives 160x120 with the picture 160x120; 300x600 → QVGA gives 320x240 with 120x240 centred and black bars; RGBA transparent pixel becomes black; ORIGINAL 1000x500 → 640x320, 200x100 unchanged; strips of a 160x120 at 16 rows → 8 bands (last padded), each decodes to 160x16.
- [ ] **Step 2: Run** `.\gradlew.bat testDebugUnitTest` → fail.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** → pass.
- [ ] **Step 5: Checkpoint.**

### Task 13: Compose app, controllers and storage

**Files:**
- Create: `app/src/main/java/com/hfdsstv/app/{MainActivity,AppState}.kt`, `ui/{Theme,StatusBar,ReceiveScreen,SignalScreen,SendScreen,SettingsScreen,PictureViewer,Waterfall,Constellation,ReceiveLayout}.kt`, `radio/{RadioLink,ReceiveController,TransmitController}.kt`, `store/{PictureStore,Settings}.kt`
- Move: `UsbSerialOpener`, `DigirigPtt`, `Pmr171Ptt`, `Ptt`, `UsbAudio` and `Pmr171FrameTest` to package `com.hfdsstv.app.radio` unchanged except the package line
- Delete: old `MainActivity.kt`, `res/layout/activity_main.xml`
- Test: `app/src/test/.../TransmitControllerTest.kt`, `PictureStoreTest.kt`, `SettingsTest.kt`

**Interfaces:**
- Consumes: `HfCore`, `RxEvent`, `ImagePrep`, `StripEncoder`, `Ptt`, `UsbAudio`.
- Produces: `RadioLink` (current `Ptt?`, connect Digirig/PMR-171, PMR-171 `modeProblem(): String?`, detach listener); `ReceiveController` (`start()`, `stop()`, `pause()`, `resume()`, `StateFlow<List<ActiveTransfer>>`, writes completed pictures via `PictureStore`; one `rxNew` handle per listening session, kept across `pause`); `TransmitController(ptt, audioOut: (rate) -> AudioTrackLike, clock)` with `transmit(pcm: ShortArray, rate: Int)`, `abort()`, `StateFlow<TxState>` (idle / keying / on-air progress 0..1 / done / error); `PictureStore` (save whole PNG; per-(call, base id) strip composite updated band by band; JSON sidecar; list newest first; delete); `Settings` (callsign validated like `normalize_callsign`, centre Hz, defaults).

- [ ] **Step 1: Failing tests:**
  - `TransmitControllerTest` with a fake `Ptt` and fake audio track: PTT keyed then released on success; released when the audio write throws; released on `abort()`; released when the mode check fails is never keyed at all; `setKeyed(false)` failure surfaces "Could not release PTT".
  - `PictureStoreTest`: a whole picture saves a PNG and sidecar named `<CALL>_<tid>_<yyyyMMdd-HHmmss>.png`; three bands of an 8-band picture produce one composite with 5 black bands, updated in place; delete removes PNG and sidecar.
  - `SettingsTest`: `"zl4dog "` normalises to `ZL4DOG`; `"bad call!"` rejected; transmit is refused with no callsign.
  - `WaterfallBufferTest` (added 2026-12-03): a ring buffer of H rows × 256 written with N > H rows returns the last H rows newest-first; a partial final chunk (length not a multiple of 256) is ignored without throwing.
  - `ReceiveLayoutTest` (Robolectric/Compose, added 2026-12-03): `ReceiveLayout.choose(widthDp, heightDp)` returns `UPRIGHT` for 411×891, `SIDEWAYS` for 891×411 (compact height: constellation beside picture, no waterfall), `LARGE` for 1280×800 and 800×1280 (expanded width ≥ 840 dp, or ≥ 600 dp wide with height ≥ 480 dp); the `UPRIGHT` Receive composition contains the picture/gallery and neither waterfall nor constellation node; the `SIDEWAYS` composition contains the constellation and picture nodes and no waterfall node; the `LARGE` one contains all three; the `SignalScreen` (a tab present in every layout) contains waterfall and constellation.
  - `ReceiveController` exposes `StateFlow<FloatArray?>` latest constellation cells and a waterfall ring buffer filled from `HfCore.rxSpectrum` on the receive thread (UI only draws).
- [ ] **Step 2: Run** → fail.
- [ ] **Step 3: Implement** the controllers and store, then the Compose UI per the spec (status bar with link chip + PMR-171 mode/frequency, Receive tab with live transfer cards and gallery grid, waterfall (`Canvas` drawing a ring-buffer `Bitmap`, no per-frame allocation, modem band marked) and constellation (`Canvas` scatter, older frames fading) arranged by `ReceiveLayout` (upright: pictures only; sideways; large — per spec), a Signal tab (waterfall + constellation + last-frame SNR/offset) in every layout, in-progress picture (striped: band by band; whole: progress over placeholder), full-screen viewer with share and delete, Send tab with picker, preview, size/profile/quality/redundancy/strips controls, byte count and airtime from `HfCore.estimateAirtime`, Transmit/Abort and progress, Settings). Keep screen on while listening/transmitting; `onStop` aborts TX and stops listening; detach of the USB device aborts TX.
- [ ] **Step 4: Run** `.\gradlew.bat testDebugUnitTest assembleDebug` → pass.
- [ ] **Step 5: Checkpoint.**

### Task 14: On the phone

**Files:** `build/android/README.md` (rewrite for the new app)

- [ ] **Step 1: Install** over wireless ADB (`adb mdns services`, `adb connect`), uninstall `com.hfdsstv.poc` after the owner agrees.
- [ ] **Step 2: Check** (with logcat): app starts; Settings saves the callsign; Connect Digirig works; picking a photo shows a preview and airtime; Receive decodes a desktop transmission played from the PC (owner plays `tools tx` audio) and the picture appears; the log line `rx: X ms per s of audio` (added in `ReceiveController`, debug builds) is under 300 ms.
- [ ] **Step 3: Rewrite the README** (build: cargo-ndk + Gradle; what each screen does; PMR-171 notes kept).
- [ ] **Step 4: Ask the owner** to run the on-air tests: phone → desktop (whole and striped) and desktop → phone.
