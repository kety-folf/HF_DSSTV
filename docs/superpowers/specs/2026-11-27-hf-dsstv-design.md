# HF_DSSTV — Narrow-band Digital SSTV Mode — Design

Date: 2026-11-27
Status: Draft for approval

## 1. Intent

A new digital SSTV mode for swapping pictures in **casual HF contacts**, designed to fit the
**≤500 Hz narrow segments** of the NZ HF band plan. NZART permits images anywhere in the bands,
but the operator wants to respect other users, so the mode will be used only in the **digital and
any-mode segments** and must coexist politely with FT8, PSK, RTTY etc.

It has two ways to send:

- **Broadcast (CQ picture):** one station to anyone listening. No return path — strong forward error
  correction (LDPC) plus a fountain code lets any listener rebuild the picture from whatever frames
  they caught.
- **Connected (ARQ):** a picture sent to one named callsign. The receiver acknowledges, and the
  sender keeps sending until the receiver confirms a perfect copy.

The operator chose to build **our own modem** (not codec2's waveform, not a FreeDATA extension) using
**LDPC** error correction, with ARQ when connected to another station.

## 2. Goals, non-goals, anti-goals

**Goals**
- Occupied bandwidth ≤500 Hz (measured at −26 dB relative to peak), sitting in a USB passband.
- A 320×240 colour picture in roughly **2–4 minutes**; reliability preferred over speed.
- Broadcast mode decodes for listeners who join late or lose frames to fades/QRN.
- Connected mode delivers a bit-perfect picture or reports a clean failure.
- Runs on **Windows and Linux** (macOS should not be deliberately blocked, but is not tested).
- Rig control via **flrig** (XML-RPC) and **Hamlib** (`rigctld`), with serial RTS/DTR and VOX fallbacks.
  Does not require fldigi.
- Station identification: the sender's callsign is carried in the transmission.

**Non-goals**
- Compatibility with analogue SSTV, EasyPal/HamDRM, KG-STV or codec2 modes.
- Keyboard chat, voice, file transfer of arbitrary files (may come later; not in v1).
- Wide (>500 Hz) variants, multi-hop/mesh, internet gateways.
- Matching codec2's weak-signal performance on day one — we aim for "good enough to swap
  pictures on a working path" and improve by testing.

**Anti-goals (failure even if it "works")**
- Splatter or a passband wider than 500 Hz that causes QRM to neighbouring digi users.
- Transmitting on top of an occupied frequency without the operator choosing to.
- Transmitting outside the configured digi/any-mode segments without an explicit override.
- ARQ that hammers the channel indefinitely (retries must be bounded).
- Transmitting without identifying.

## 3. Constraints

- HF channel: multipath delay spread up to ~4 ms, Doppler spread up to ~1–2 Hz, fades, QRN crashes,
  tuning offsets of ±50 Hz between stations, sound-card clock error up to ±100 ppm.
- Half-duplex radios: PTT turnaround delays of a few hundred ms must be tolerated in ARQ.
- Typical sound cards at 48 kHz; internal processing at 8 kHz.
- NZ band plan segment edges must be read from the current NZART HF band plan — they are data in
  a config table, not hard-coded logic.

## 4. Approaches considered

| Approach | Trade-off | Outcome |
|---|---|---|
| Build on codec2 `DATAC0` (500 Hz OFDM + LDPC) and write the picture/ARQ layers on top | Quickest to reliable on-air results; waveform is not ours | Not chosen |
| **Our own OFDM modem with LDPC, plus our own picture/ARQ layers** | Whole mode is ours and tuned for pictures; more work and on-air tuning needed to reach codec2-class performance | **Chosen by the operator** |
| Extend FreeDATA with a picture feature | Fastest to a first contact; inherits its architecture and UI; not really a new mode | Not chosen |

## 5. System overview

```
 image ─► compress (WebP) ─► fountain encode (RaptorQ) ─► packets ─► LDPC ─► OFDM ─► audio ─► rig
 rig ─► audio ─► sync/OFDM demod ─► LDPC decode ─► packets ─► fountain decode ─► image
                                   ▲                                    │
                                   └──── ARQ session state machine ◄────┘
```

The same data path is used for both modes. Broadcast and connected differ only in the session layer:
broadcast sends a fixed amount of fountain-coded redundancy; connected keeps sending fresh repair
blocks until the receiver acknowledges a successful decode.

## 6. Modem (physical layer)

Baseline parameters. The builder may tune these by simulation, but must keep the bandwidth
limit and the frame structure concept.

| Parameter | Value |
|---|---|
| Internal sample rate | 8000 Hz |
| FFT size / useful symbol | 320 samples / 40 ms |
| Carrier spacing | 25 Hz |
| Guard (cyclic prefix) | 104 samples / 13 ms. The first 72 samples (9 ms) hold the window taper, leaving 4 ms of clean multipath guard |
| Symbol period | 424 samples / 53 ms (≈18.9 symbols/s) |
| Carriers | 16, FFT bins c−8…c+7 with c = round(centre/25); the two outer carriers are sent 6 dB down |
| Audio centre | ≈1500 Hz (default bins 52–67 → 1300–1675 Hz, centre 1487.5 Hz), user-adjustable |
| Spectral shaping | sin² taper of 72 samples inside the guard, with a cyclic postfix overlap-added onto the next guard. Measured −26 dB bandwidth 473 Hz, ISI-free to 4 ms |

*Revised 2026-11-27 after a parameter spike (Claude's call).* The first parameters (FFT 256, guard 48, 14 carriers) could only meet ≤500 Hz at −26 dB with a taper longer than the guard. That caused self-interference. The revised set meets the mask cleanly, at about 25% lower throughput. Respecting neighbouring operators was put ahead of speed, per §2.
| Modulation | BPSK or QPSK per profile, coherent, Gray-mapped |
| Channel estimation | full pilot rows (all carriers known) every 7th symbol, interpolated in time and frequency |
| Sync | 2-symbol preamble: Schmidl–Cox symbol (timing + coarse frequency, ±50 Hz) + known reference symbol |
| Tracking | fine frequency and sample-clock drift tracked from pilots |

**Frame layout** (58 symbols ≈ 3.07 s, revised):

```
[Preamble ×2][Frame header ×2][ (Pilot + 4 Data) ×10 ][Pilot + 2 Data][Pilot]
                                 = 42 data symbols × 16 carriers = 672 cells
```

- **Frame header** (2 symbols = 32 BPSK cells): the 32-chip Hadamard code of 4 info bits
  (profile id, frame class). Decoded first so the receiver knows how to demodulate the data cells.
- **LDPC:** QC-LDPC with codeword length **n = 672** — the IEEE 802.11ad family (Z = 42; rates 1/2,
  5/8, 3/4, 13/16) is the proposed source. Decoder: normalised min-sum, soft LLRs from the demapper.
- **Interleaving:** bit interleaver within a frame spreading each codeword across all carriers and
  data symbols (frequency-selective fades). No cross-frame interleaving — the fountain code
  absorbs whole-frame losses.

**Speed profiles**

| Profile | Mod | LDPC rate | Codewords/frame | Info bits/frame | Gross rate |
|---|---|---|---|---|---|
| ROBUST | BPSK | 1/2 | 1 | 336 | ≈109 bps |
| STANDARD (default) | QPSK | 1/2 | 2 | 672 | ≈219 bps |
| FAST | QPSK | 3/4 | 2 | 1008 | ≈328 bps |

Control frames (CONNECT, ACCEPT, ACK, DISCONNECT) are always sent in ROBUST.

## 7. Link layer — packets

Each LDPC codeword's payload carries one packet:

```
type(1) | transfer id(1) | index(2) | payload(...) | CRC-16(2)
```

Packet types: `IMAGE_HEADER`, `DATA`, `CONNECT`, `ACCEPT`, `ACK`, `DISCONNECT`.

- `IMAGE_HEADER` (may span several codewords): from-callsign, to-callsign or `CQ`, transfer id,
  image codec, width, height, compressed byte length, fountain parameters (K, symbol size),
  and striping fields. *(Stage 3 Task 1b: the optional ~300-byte thumbnail was removed from the
  protocol; one 27-byte header, see the protocol reference. The receiving PC makes its own
  thumbnail from the decoded picture.)*
- `DATA`: one RaptorQ encoding symbol (source or repair) sized to fill the codeword payload for the
  transfer's profile.
- Callsigns: ASCII, up to 10 characters.
- The profile is fixed for the whole transfer (block size depends on it). Adaptive change is per
  transfer, not mid-transfer.

## 8. Picture layer

- Compression: **WebP** via Pillow (available on Windows and Linux). Presets: 160×120, 320×240
  (default), 640×480. Quality slider with a live preview showing the compressed result,
  byte size and estimated airtime for the chosen profile.
- Target: a 320×240 picture ≈5 KB → ≈2.6 min of data at STANDARD, ≈3.2 min with the default 25%
  broadcast redundancy.
- Fountain code: **RaptorQ (RFC 6330)** using an existing library with Windows/Linux wheels
  (e.g. the `raptorq` Python package). Any K (+ a few) received blocks rebuild the picture.
- Received pictures are saved to a folder with metadata (callsign, time, frequency, SNR, profile).
- **MMSSTV pictures (operator's request):** the send pane opens finished BMP, JPG and PNG images,
  including MMSSTV's standard sizes (320×256, 320×240, 640×496). A **"Keep original size"** preset
  sends them at their native size and aspect, with no crop or stretch. A **"Browse MMSSTV"** button
  opens MMSSTV's `History` and `Stock` folders. The MMSSTV install folder is a setting, auto-detected
  at common locations (e.g. `C:\Ham\MMSSTV`); Windows only, hidden on Linux unless set. MMSSTV
  template files (`.mtm`) are **not** supported in v1. Users save the finished template image as a
  BMP from MMSSTV and send that. Rendering `.mtm` templates is a possible later phase.

Note: an earlier idea was to show a broadcast picture with blurred patches where data was lost.
The design instead uses a fountain code (the picture is complete once enough blocks arrive, in any
order), sent in 16-row bands that show as they arrive (the early thumbnail was dropped in
stage 3). This copes better with late joiners and fades.

## 9. Session layer

### Broadcast

1. Send the `IMAGE_HEADER` (no thumbnail since stage 3).
2. Send K × (1 + redundancy) `DATA` packets (redundancy default 25%, user-settable 0–100%).
   Repeat a **compact header** (one codeword: callsigns, transfer id, codec, size, fountain
   parameters) every 8 frames so late joiners can decode.

Airtime targets in §8 include packet overhead (36-byte payload per STANDARD codeword after the
6-byte packet header) and are approximate. Where speed and reliability conflict, reliability wins.
The connected-mode figure of ≤4 min in §13 is the firm target.
3. End with station ID (callsign in the header; optional CW ID, see §11).

Receivers show progress ("blocks n / K"), each band as it decodes, and the full picture on decode.

### Connected (ARQ)

```
A: CONNECT(to=B, from=A)                  ─►   (retry ×3, wait 8 s each)
B: ACCEPT(snr, chosen profile)            ◄─
A: IMAGE_HEADER + burst of N DATA frames  ─►   (N default 8 ≈ 19 s)
B: ACK(blocks received, decoded?, snr)    ◄─
A: next burst sized to the deficit + margin, or DISCONNECT if decoded
   ... repeat ...
A: DISCONNECT                             ─►   both stations ID
```

- Because the data is fountain-coded, the ACK only needs "how many more", not a list of missing
  blocks. The sender always sends fresh repair blocks.
- The receiver picks the profile from the measured SNR of the CONNECT frame.
- Bounds: max 3 connect attempts; give up after 3 consecutive missed ACKs or a configurable total
  transfer timeout (default 10 min). On failure, both sides show why.
- Configurable PTT lead/tail delays (default 200 ms) and a guard before replying.
- A station receives broadcasts and can accept connections at the same time it's idle; it only
  accepts a CONNECT addressed to its own callsign.
- **Auto-accept (operator's decision):** by default an incoming CONNECT addressed to this station is
  accepted and answered automatically. A setting, "Ask before accepting connections", turns this off.
  The app then raises an alert with Accept / Decline. Because the caller can't know which mode the
  other station is in, the caller always allows up to **6 connect attempts (≈48 s)**, which replaces
  the "retry ×3" in the flow above. An auto-accepting station answers the first one. The
  segment guard still applies to automatic replies; if it would block, the station stays silent and
  logs why.

## 10. Rig control and audio

- One small interface: `ptt(on/off)`, `get_freq()`, `set_freq()`, optionally `get_mode()`.
- Adapters:
  - **flrig** — XML-RPC (default port 12345).
  - **Hamlib** — `rigctld` over TCP (default port 4532).
  - **Serial** — RTS or DTR PTT via pyserial.
  - **VOX** — no control; frequency features disabled.
- Audio via `sounddevice` (PortAudio) at 48 kHz, resampled to 8 kHz with polyphase filtering.
  The user selects input/output devices and sets the TX audio level, with an ALC warning in the UI.

## 11. Good-neighbour features

- **Segment guard:** using the dial frequency from flrig/Hamlib and USB, compute the RF range the
  signal will occupy. If it falls outside the configured digi/any-mode segments, block TX with a clear
  message (the user can override per session). The default segment table ships as an editable config
  file. The builder must fill it from the **current NZART HF band plan** and note its date.
- **Busy detect:** before the **first** transmission of a broadcast or connect attempt, measure energy
  in the passband over the last ~2 s against the noise floor. If occupied, hold TX and tell the user
  (override available). Replies inside an active ARQ session (ACCEPT, ACK, bursts) are exempt, since
  the energy is the other station. *(Claude's call.)* The segment guard always applies. With
  VOX/serial PTT there's no frequency readout, so the guard shows a one-time reminder instead.
- **Identification:** the from-callsign is in every `IMAGE_HEADER` and control packet. Optional CW ID
  (configurable WPM, on the same audio frequency) at the end of each over.
- Bounded retries and timeouts (§9).

## 12. Application

- **Language/stack:** Python 3.11+, numpy/scipy for DSP, PySide6 (Qt) for the UI, Pillow, raptorq,
  sounddevice, pyserial. *(Claude's call; the operator asked for Windows + Linux and gave the how
  of the modem, not the language.)*
- **Packaging:** PyInstaller builds for Windows (.exe) and Linux (single-folder or AppImage).
- **Main window:**
  - Waterfall with the passband marked; click to set the audio centre.
  - Receive pane: current picture/thumbnail, progress, SNR, sender callsign; gallery of past pictures.
  - Send pane: choose image → crop/resize preset → quality → preview with size and airtime;
    choose **Broadcast** or **Connect to [callsign]**; Send / Abort.
  - Status/log line: rig state, PTT, segment guard, busy detect, session state.
  - Settings: callsign, audio devices and levels, rig backend and ports, PTT delays, profile default,
    broadcast redundancy, segment table, CW ID.
- **Code layout:**
  ```
  hf_dsstv/
    modem/     ofdm tx/rx, sync, channel estimation, ldpc, interleaver
    link/      packets, CRC, frame header code
    picture/   compression, thumbnails, fountain wrapper
    session/   broadcast tx/rx, ARQ state machines
    rig/       flrig, hamlib, serial, vox adapters
    audio/     device I/O, resampling
    ui/        PySide6 windows and widgets
    sim/       HF channel simulator
  tools/       CLI: image → WAV, WAV → image, loopback test
  tests/
  ```
- The modem/link/picture/session layers must run headless, so they can be tested and driven from
  the CLI without the UI or a radio.
- **Audio file export/import (operator's request):** everything that can be sent on air can instead be
  **exported to an audio file** (WAV or FLAC, 48 kHz mono 16-bit by default). Any WAV/FLAC
  recording (8–48 kHz, mono or stereo) can be **imported and decoded** as if it came off the air. This
  works in the CLI (Plan 1) and in the app via *File → Export transmission…* and
  *File → Decode audio file…* (Plan 3). It needs no radio, no rig control and no second station.
  Recordings of real off-air signals (e.g. from a WebSDR or a radio's recorder) decode the same way.
- **Connected-mode testing without a second station:** a loopback harness runs two virtual stations
  in one process, joined by the channel simulator. The full CONNECT/ACCEPT/burst/ACK exchange can
  then be tested offline, and every over can be saved as audio files (Plan 2).

## 13. Testing and success criteria

- **Channel simulator:** AWGN plus Watterson (CCIR good / moderate / poor) with frequency offset
  and sample-clock error injection.
- **Unit tests:** LDPC encode/decode, CRC, packet round-trip, fountain round-trip, sync under
  offset/drift.
- **Loopback:** image → WAV → (simulated channel) → image, for each profile.
- **Spectrum test:** measured −26 dB bandwidth ≤500 Hz from the TX output.
- **Initial performance targets** (2500 Hz noise-bandwidth SNR; to be refined once measured):
  - ROBUST: ≥90% frame decode at 0 dB on AWGN, and at +6 dB on CCIR moderate.
  - STANDARD: ≥90% frame decode at +4 dB on AWGN, and at +10 dB on CCIR moderate.
- **On-air success:** two stations on Windows and Linux complete a connected 320×240 transfer
  in ≤4 minutes on a working path, and a third station copies a broadcast picture.

## 14. Left to the builder

- Exact LDPC matrices (802.11ad n=672 proposed), frame-header code, sync algorithm details,
  pilot interpolation method.
- Tuning the baseline modem numbers within the ≤500 Hz limit.
- Default burst size, timeouts and margins, refined by simulation.
- UI layout details beyond §12.
- Packaging specifics.

## 15. Open (operator's call, not blocking the build)

- Name of the mode on air and in the app (working name: HF_DSSTV).
- Licence / whether to publish as open source.
