# Android app rewrite: Kotlin UI + Rust core, no Python

Date: 2026-12-03

## Intent

The Android app (`build/android`) is a proof of concept that runs the desktop modem's
Python through Chaquopy. It can only play a WAV made on the PC and only reports frame
counts when receiving. The owner wants a real phone app for one-way picture work:

- pick any picture on the phone, convert it, and send it over the air;
- receive pictures off the air and show them as they decode;
- a better-looking app;
- no Python on the phone: Kotlin for the app, Rust for the signal-processing core.

The phone must interoperate over the air with the desktop app (HF_DSSTV, Python) in both
directions: desktop -> phone and phone -> desktop.

## Goals

1. **Broadcast receive**: listen on the USB audio input (Digirig or PMR-171 sound card),
   decode frames, reassemble pictures (whole pictures and striped pictures), and show
   them in a gallery, with a live "receiving" card (sender, size, packets k/N) while a
   transfer is in progress.
2. **Broadcast send**: pick any image (Android photo picker), scale it to a size preset,
   WebP-compress it, build the transmission, and play it to the USB audio output with PTT
   keyed (Digirig RTS or PMR-171 CAT), with an on-air progress bar and an abort button.
   Either as one whole picture or **striped** (horizontal bands, each its own transfer,
   as `tools tx --strips ROWS`; default 16 rows), so bands that arrive show even if the
   rest do not.
3. **Same wire format as the desktop** (`python -m hf_dsstv.tools tx` / `rx`, and the
   desktop's live broadcast), bit-for-bit for what is transmitted.
4. **No Python/Chaquopy** in the app. Rust core via JNI; Kotlin everything else.
5. **Better look**: Material 3, single-activity, clear status and big touch targets.

## Non-goals

- Connected (ARQ) mode, rate adaptation, profile negotiation. Desktop-only for now.
- Receiving or transmitting with the screen off or the app in the background (owner:
  screen-on is fine). No foreground service.
- Channel simulator, rig backends other than Digirig RTS and PMR-171 CAT, Hamlib/flrig.
- Changing the desktop app, its wire format, or its Python code.
- Bluetooth rigs.

## Anti-goals (would make it a failure even if it works)

- A phone transmission the desktop cannot decode, or vice versa.
- Keying PTT and leaving it keyed (crash, abort, app killed, USB unplugged).
- Transmitting while the PMR-171 is not in USB/LSB (the mode rule already in the app).
- The phone's own microphone or speaker ever being used for radio audio.
- A UI freeze while decoding or building audio (all DSP off the main thread).

## Constraints

- Phone: Samsung S25 Ultra (arm64-v8a, Android 16). Keep `minSdk 24`, raise
  `compileSdk/targetSdk` to what the toolchain needs (34+). Build ABIs: `arm64-v8a`
  (required), `x86_64` (emulator, optional).
- Must keep the existing, phone-verified Kotlin pieces: `UsbSerialOpener`, `DigirigPtt`,
  `Pmr171Ptt` (+ its tests), `UsbAudio` device selection, the PMR-171 mode check, and
  the transmit fix (rate and PCM handed to `AudioTrack`).
- Tooling to install on the PC (owner approves the downloads): Rust (rustup, stable),
  Android NDK (via sdkmanager), `cargo-ndk`. Android targets `aarch64-linux-android`
  (+ `x86_64-linux-android`).
- No git on PATH in this environment; work is not committed by the builder unless asked.

## Approaches considered

1. **Rust core for all DSP and protocol, Kotlin for app/UI/USB/audio/images (chosen).**
   The owner chose Rust + Kotlin and no Python. Putting the whole modem, link layer,
   transfer planning/reassembly and RaptorQ in one Rust crate keeps the hot loops native,
   lets RaptorQ be the same `raptorq` Rust crate the desktop's Python package wraps, and
   lets the core be tested on the PC with `cargo test` against golden data from Python.
2. Kotlin for everything with a Java RaptorQ library (e.g. OpenRQ). Rejected: the owner
   asked for Rust; OpenRQ is unmaintained and its packet layout would have to be matched
   to the Rust crate by hand.
3. Keep Python and cross-compile the `raptorq` wheel for Chaquopy. Rejected by the owner
   (no Python).

## Architecture

```
build/android/
  core/                  Rust crate "hfcore" (cdylib + rlib)
    src/modem/           params, mapping, interleave, ldpc(+tables), ofdm_tx, ofdm_rx,
                         sync, frames (build_frame, FrameReceiver)
    src/link/            callsign, crc, frame_header, packets
    src/picture/         fountain (raptorq crate), transfer (plan_broadcast,
                         TransferReceiver), strips (StripAssembler data side)
    src/audio/           resample (to/from modem rate, streaming decimator)
    src/jni.rs           the JNI surface (below)
    tests/               golden tests against data generated from the Python code
  app/                   Kotlin, Jetpack Compose + Material 3
```

### Rust core: what is ported

A straight port of these Python modules, keeping names and behaviour:
`modem/{params,mapping,interleave,ldpc,ldpc_tables,ofdm_tx,ofdm_rx,sync,frames}.py`,
`link/{callsign,crc,frame_header,packets}.py`, `audio/resample.py`,
`picture/{fountain,transfer}.py`, and the band bookkeeping of `picture/strips.py`
(`StripAssembler`; the pixel compositing moves to Kotlin).

Library replacements: `numpy.fft` -> `rustfft`; `scipy.signal.firwin` (Kaiser) and
`lfilter` -> ported FIR design + direct-form FIR with state; `resample_poly` -> ported
polyphase resampler with scipy's default `('kaiser', 5.0)` window and the same filter
length rule; `scipy.interpolate.CubicSpline` -> ported with the same boundary condition
the Python call uses; `scipy.sparse` -> plain index lists for the LDPC graph;
`scipy.special.logsumexp`, `scipy.linalg.hadamard` -> small hand-written functions;
`raptorq` -> the `raptorq` crate at the version wrapped by Python `raptorq 2.0.2`
(pinned; the builder confirms the exact crate version from that package's metadata).

### JNI surface (Kotlin `object HfCore`)

Kept narrow and coarse so JNI overhead is irrelevant:

- `buildBroadcast(parts: Array<ByteArray>, fromCall: String, profile: Int, width: Int,
  height: Int, stripRows: Int, redundancyPct: Int, centerHz: Double, outRate: Int):
  ShortArray` - the whole transmission as mono int16 at `outRate` (48000), including
  0.5 s of silence each side and peak normalisation to 0.9, exactly as `tools tx` does.
  `stripRows = 0`: `parts` is one WebP, transfer id `crc32(webp) & 0xFF`, `to = "CQ"`.
  `stripRows > 0`: `parts` are the band WebPs top to bottom; base id
  `crc32(concat(parts)) & 0xFF`, band i is id `(base + i) & 0xFF` with
  `strip_header` fields (height = rows, strip index/count), plans concatenated in band
  order (as `_tx_strips` / `_write_plans`).
- `estimateAirtime(partSizes: IntArray, profile, redundancyPct): Double`.
- `Receiver` handle: `rxNew(rateIn: Int, centerHz: Double): Long`,
  `rxFeed(h: Long, pcm: ShortArray, n: Int): String` (JSON array of events),
  `rxFree(h: Long)`. Events: `header` (from, to, tid, w, h, length, strip i/n,
  profile), `progress` (tid, received, k), `frame` (snr, freq offset, and `cells`:
  the frame's equalised data cells, decimated to at most 256 points, as a flat
  `[re0, im0, re1, im1, ...]` array rounded to 3 decimals), `complete`
  (tid, header fields, WebP bytes as base64), `conflict`.
  Exact JSON (the contract, = `ApiEvent` in `api.rs`; Kotlin `RxEvent.parseAll`), one object
  per event with a `"type"` field:
  - `header`: `from, to, tid, w, h, length, strip_index, strip_count (0 = whole picture), profile, profile_name`
  - `progress`: `tid, received, k`
  - `frame`: `snr_db, freq_offset_hz, profile, profile_name, ok, codewords, start, cells`
    (`cells` = flat `[re, im, ...]`, at most 512 numbers; Kotlin `Frame.cells: FloatArray`)
  - `complete`: `from, to, tid, base_tid, w, h, length, strip_index, strip_count, profile,
    profile_name, webp_b64`. For a striped picture each band is one `complete`: `strip_count > 0`,
    `h` = that band's rows (picture height = rows x `strip_count`), `base_tid` = picture id.
  - `conflict`: `tid, calls` (2-element array of callsigns)
  Handles are opaque registry ids (> 0, never reused); `rxFree` of a zero/freed handle is a
  no-op, `rxFeed`/`rxSpectrum` on one throw `IllegalArgumentException`. `rxNew` throws
  `IllegalArgumentException` unless `rateIn` is a multiple of 8000 (use 48000). Int parameters
  are range-checked (profile 0-255 then validated, width/height 1-65535, stripRows 0-255,
  redundancyPct 0-100).
- `rxSpectrum(h: Long): ByteArray` (added 2026-12-03, owner request) - the waterfall
  rows produced since the last call, concatenated; each row is 256 bins covering
  0-4000 Hz of the 8 kHz modem-rate audio, magnitude in dB mapped to 0-255 (-100..0 dB
  re full scale, clipped). 2048-sample Hann-windowed FFT, hop 1024 modem-rate samples (50 % overlap)
  (about 8 rows/s). Computed in Rust inside the receiver; returns an empty array when
  there is nothing new.
- Errors cross JNI as a thrown `IllegalArgumentException` / `IllegalStateException`
  with a one-line message. Rust panics are caught at the boundary (`catch_unwind`) and
  become exceptions; a panic never kills the app.

### Kotlin app

- **Single activity, Compose, Material 3**, dynamic colour, dark theme supported.
- **Top status bar**: radio link chip (None / Digirig / PMR-171, with PMR-171 mode
  e.g. "USB 14.074"), listening indicator, callsign.
- **Receive tab**: Listen/Stop button; live "receiving" card per active transfer
  (sender, size, progress bar k/N, mean SNR); gallery grid of decoded pictures, newest
  first; tap to view full screen with sender, time, SNR, size; share button.
- **Waterfall and constellation** (added 2026-12-03, owner request) on the Receive tab
  while listening. The waterfall is a scrolling spectrogram from `rxSpectrum` with the
  modem band (centre +/- the signal half-width) marked. The constellation is a scatter of
  the last decoded frame's cells (from the `frame` event), older frames fading. The
  "picture as it comes in" is the active transfer: striped pictures are drawn band by
  band as they decode (missing bands black); whole pictures show a progress bar (k/N)
  over a placeholder until the fountain completes, then the picture.
  Layout follows the window size class (by window width/height, not "is it a tablet"):
  - **Phone, upright** (compact width): the Receive tab shows only the pictures
    (in-progress picture and transfer card, then the gallery). The waterfall and
    constellation live on a separate **Signal** tab (waterfall on top, constellation
    below, with SNR / frequency offset of the last frame).
  - The **Signal** tab exists in every layout (so tabs don't change when the phone is
    rotated); in the sideways and large layouts the Receive tab also embeds them as
    below.
  - **Phone, sideways** (compact height): no waterfall; the constellation next to the
    in-progress picture, side by side, with the gallery below/scrollable.
  - **Large screen** (expanded width: tablet, foldable open): waterfall and
    constellation stacked on the left (about 40 %), the in-progress picture on the
    right (about 60 %), gallery below.
- **Send tab**: "Choose picture" (Android photo picker, no storage permission), preview
  of exactly what will be sent (after scaling/letterboxing), size preset
  (SMALL 160x120 / QVGA 320x240 / VGA 640x480 / ORIGINAL up to 640x496), profile
  (ROBUST / STANDARD / FAST / HYPER / PSK8 / QAM32), quality (default 60), redundancy
  (default 25 %), "Send as strips" switch with band height (default 16 rows, 1-255),
  live byte count and airtime estimate, Transmit button, on-air progress bar, Abort
  button.
- **Strip encoding in Kotlin**, matching `picture/strips.py`: pad the prepared picture at
  the bottom with black to a whole number of bands, crop each band, WebP each band at
  the chosen quality.
- **Screen-on only**: the screen is kept on (`FLAG_KEEP_SCREEN_ON`) while listening or
  transmitting. When the app leaves the foreground (`onStop`), a transmission is aborted
  with PTT released, and listening stops.
- **Settings**: callsign (required before transmit; validated like the desktop's
  `normalize_callsign`), centre frequency (default 1500 Hz), defaults for size,
  profile, quality, redundancy. Stored in DataStore/SharedPreferences.
- **Image preparation in Kotlin**, matching `picture/compress.py`: decode with EXIF
  orientation applied; transparency composited onto black; fit inside the preset box
  keeping aspect ratio (high-quality scaling) and letterbox on a black canvas of the
  exact preset size; ORIGINAL keeps size up to 640x496. WebP via
  `Bitmap.compress(WEBP_LOSSY, quality)` (Android's libwebp; bytes differ from Pillow's
  but any valid WebP decodes on the desktop).
- **Received pictures** are saved as PNG to the app's storage
  (`files/received/<CALL>_<tid>_<time>.png` + a small JSON sidecar with sender, size,
  SNR, time) and shown from there. Striped pictures are composited band by band (missing
  bands black) and updated as bands arrive.
- **Threads**: audio capture + `rxFeed` on a background thread; transmit build + playback
  on another; UI observes state flows. Receiving pauses while transmitting and resumes.
- **Transmit safety**: PMR-171 mode check before keying (existing rule); PTT released in
  `finally`, on abort, on `onDestroy`, and if the USB device detaches; existing
  "Could not release PTT - un-key by hand" message kept.
- The Python bridge, Chaquopy plugin, `sync_python.ps1`, `hf_bridge.py` and the copied
  `hf_dsstv` package are removed.

## Verification (what "done" means)

All checks the builder can run without a radio:

1. **TX golden match**: for fixed packets, Rust `build_frame` audio matches Python's within
   1e-6 per sample for every profile; full `buildBroadcast` of a fixed WebP matches
   `tools tx` output within int16 rounding (±1).
2. **Packet bytes identical**: `plan_broadcast` packets (headers, DATA, RaptorQ symbols)
   byte-equal to Python's for each profile.
3. **RX parity**: the Rust receiver decodes Python-made WAVs (clean, AWGN at several SNRs,
   the simulator's good/moderate/poor channels, frequency offset, clock ppm) with frame
   success rates within a small margin of the Python receiver (no more than 0.5 dB worse
   at the 50 % point per profile), and reassembles the same pictures byte-for-byte.
4. **Cross decode**: Python `tools rx` decodes a WAV made by Rust (whole and striped);
   Rust decodes a WAV made by Python `tools tx` (whole and `--strips`).
5. **Performance**: on the phone, real-time receive uses well under one CPU core
   (the builder measures `rxFeed` time per second of audio on the PC and on the phone).
6. Kotlin unit tests for image preparation (sizes, letterboxing) and the existing
   PMR-171 frame tests; the app builds and installs.

On-air checks with the owner afterwards: phone -> desktop and desktop -> phone.

## Decisions settled after the builder check

- **Addressing**: the phone sends with `to = "CQ"`, as `tools tx` does; there is no "to"
  field in the Send tab. The receiver accepts every transfer whatever its `to` field, as
  the desktop's `rx` does. (Answered from the code.)
- **Receiver lifetime** (builder's call, approved): one `Receiver` handle lives for the
  whole time the app is listening. Pausing for a transmission stops feeding audio but
  keeps the handle, so partial transfers survive our own transmission (they expire by
  frame count as in Python). Nothing is persisted across app restarts.
- **Event contract** (builder's call): `complete` is emitted per transfer; for a striped
  picture each band is its own transfer and its `complete` carries `strip_index`,
  `strip_count`, `rows`-derived band height and width, and the band's WebP. Kotlin keeps
  the composite per (sender, base id), as `StripAssembler` does. `conflict` carries
  `tid` and the two callsigns. The builder may refine field names.
- **Numerics**: f64 throughout the Rust DSP, like numpy. Python is the reference.
- **Storage**: file names `<CALL>_<tid>_<yyyyMMdd-HHmmss>.png` (unique by time); pictures
  can be deleted from the full-screen view; no storage cap.
- **SDK levels**: keep `targetSdk/compileSdk 34` (the phone-verified USB/audio behaviour).
- **Background**: owner chose screen-on only (no foreground service). Owner added
  sending striped pictures from the phone.

## Left to the builder

- Crate layout details, module boundaries inside the crate, and how golden data is
  generated (a Python script under `build/android/core/tests/golden/` that writes
  `.npy`/`.bin`/JSON fixtures is the expected approach).
- Exact Compose component choices, icons, colours, and screen polish.
- Whether `rxFeed` returns JSON or a small typed event class through JNI (JSON is the
  default to keep the JNI surface simple).
