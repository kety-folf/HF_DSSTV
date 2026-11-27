# HF_DSSTV Plan 2 — Sessions, ARQ, Rig Control, Live Audio Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn the Plan 1 pipeline into a working station. It can send broadcasts, run connected (ARQ) picture transfers to a named callsign, key the radio through flrig, Hamlib, serial or VOX, check band segments and channel occupancy before transmitting, and identify itself. All of this runs headless, from a CLI and from an offline two-station loopback that saves every over as an audio file.

**Architecture:** Session logic is **sans-IO**. `ArqSender`, `ArqReceiver` and `BroadcastSender` take events (decoded frames, timer expiries, "transmission finished"), return lists of actions (`Transmit`, `SetTimer`, `CancelTimer`, `Notify`), and never touch audio, clocks or radios. A `Station` engine wires them to an `AudioPort`, a `Rig`, a `Clock`, the Plan 1 `FrameReceiver`, and the guards. The same engine runs live (sounddevice + real rig + wall clock) or virtually (in-memory audio + simulated channel + fast virtual clock). Plan 3's Qt app drives the `Station` API.

**Tech Stack:** Python 3.12, Plan 1 packages, `sounddevice` (PortAudio), `pyserial`, stdlib `xmlrpc.client`, `socket`, `json`, `threading`.

**Spec:** `docs/superpowers/specs/2026-11-27-hf-dsstv-design.md` (§9 Session layer, §10 Rig/audio, §11 Good-neighbour, §12 audio export/import and loopback). **Builds on:** Plan 1 (`docs/superpowers/plans/2026-11-27-plan1-modem-picture-pipeline.md`); read its Interfaces blocks for `build_frame`, `FrameReceiver`, `DecodedFrame`, `Packet`/`pack_packet`/`unpack_packet`, `ImageHeader`, `plan_broadcast`, `TransferReceiver`, `simulate`, `read_audio`/`write_audio`.

## Global Constraints

- Everything from Plan 1's Global Constraints still applies.
- Control frames (CONNECT, ACCEPT, ACK, DISCONNECT, OVER-only frames) are always ROBUST, `FrameClass.CONTROL`.
- Connected flow: CONNECT → ACCEPT(snr, chosen profile) → IMAGE_HEADER + burst of N DATA frames (N default 8) → ACK(received, decoded?, snr) → further bursts sized to the deficit + margin → DISCONNECT; both stations ID.
- The caller always allows up to **6 connect attempts, 8 s wait each (≈48 s)**.
- **Auto-accept** is on by default; setting "Ask before accepting connections" turns it off (alert with Accept/Decline). An auto-accepting station answers the first CONNECT addressed to its own callsign.
- Bounds: give up after **3 consecutive missed ACKs** or a **10 min** total transfer timeout. On failure both sides report why.
- PTT lead/tail delays configurable, default **200 ms** each.
- The receiver picks the profile from the measured SNR of the CONNECT frame.
- **Busy detect:** before the first transmission of a broadcast or connect attempt, check passband energy over the last ~2 s against the noise floor. If occupied, hold TX and tell the user (override available). Replies inside an active ARQ session are exempt.
- **Segment guard:** always applies, including to automatic replies. With dial frequency from flrig/Hamlib and USB, the occupied RF range must lie inside a configured digi/any-mode segment, or TX is blocked with a clear message (per-session override). If an automatic reply would be blocked, the station stays silent and logs why. With VOX/serial PTT there's no frequency readout, so show a one-time reminder instead.
- Station ID: from-callsign in every header and control packet. Optional CW ID (configurable WPM, on the same audio frequency) at the end of each over.
- flrig default port **12345** (XML-RPC). Hamlib `rigctld` default port **4532** (TCP).
- Audio via sounddevice at 48 kHz, resampled to 8 kHz.
- No test may need a radio, a sound card or a network service. Hardware-touching tests are marked `@pytest.mark.hardware` and excluded by default.

## Review Focus

1. **Lost ACCEPT:** the caller retries CONNECT while the callee has already accepted. The callee must re-send ACCEPT for the same session rather than start a second one or ignore the caller. Test in Task 6.
2. **Lost final ACK (decoded):** the sender never hears "decoded", so it keeps sending small bursts. The receiver must re-send ACK(decoded) on any further frame, and the sender must end within the missed-ACK bound. Test in Task 8.
3. **Rig backend not running** (flrig closed, rigctld refused, serial port missing): a clear error event, no crash, and the radio never left transmitting. PTT is released on every abort or exception path. Tests in Tasks 4 and 7.
4. **Operator presses Abort mid-burst:** audio stops, PTT goes off, and one DISCONNECT(abort) is sent if connected. Test in Task 7.
5. **Frames meant for someone else, and our own transmission:** CONNECT or data addressed to another callsign must not start or advance our sessions. Audio captured while we are keying (plus tail) is discarded, so we never decode ourselves. Test in Task 7.

---

### Task 1: Control packets

**Files:**
- Create: `hf_dsstv/link/control.py`
- Modify: `hf_dsstv/link/packets.py` (add `PacketType.OVER = 8`)
- Test: `tests/link/test_control.py`

**Interfaces:**
- Consumes: `pack_callsign`/`unpack_callsign`, `Packet`, `PacketType`, `pack_packet`/`unpack_packet` (Plan 1 Task 3).
- Produces (all frozen dataclasses with `from_call: str, to_call: str` first, `session_id: int` stored in the packet's `transfer_id` field):
  - `Connect(from_call, to_call, session_id, attempt: int, max_profile_id: int)`
  - `Accept(from_call, to_call, session_id, profile_id: int, snr_db: int)`
  - `Ack(from_call, to_call, session_id, received: int, needed: int, decoded: bool, snr_db: int)`
  - `Disconnect(from_call, to_call, session_id, reason: DisconnectReason)` where `DisconnectReason(IntEnum)`: `DONE=0, ABORT=1, TIMEOUT=2, DECLINED=3, BLOCKED=4`
  - `Over(from_call, to_call, session_id, frames_in_burst: int)`, which marks the end of a burst
- `ControlMessage = Connect | Accept | Ack | Disconnect | Over` (type alias).
- `to_packet(msg) -> Packet` and `from_packet(pkt: Packet) -> ControlMessage | None` (`None` for non-control types or malformed payloads).
- Payload layout (big-endian): `from(8) | to(8) | fields…`. `snr_db` is an int8 clamped to −128…127. `received` and `needed` are u16, `decoded`/`attempt`/`profile_id`/`frames_in_burst` are u8, `reason` is u8. Every message fits the 36-byte payload of a ROBUST codeword.

- [ ] **Step 1: Write the failing tests:**
  - Each message type round-trips through `to_packet → pack_packet(…, 42) → unpack_packet → from_packet`.
  - `snr_db = 300` clamps to 127.
  - `from_packet` returns `None` for a `DATA` packet and for a CONNECT whose payload has an invalid callsign code.
  - `PacketType.OVER == 8`.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: control packets for connected mode`.

---

### Task 2: Station config, segment table and segment guard

**Files:**
- Create: `hf_dsstv/station/__init__.py`, `hf_dsstv/station/config.py`, `hf_dsstv/station/segments.py`, `hf_dsstv/data/nz_segments.json`
- Modify: `pyproject.toml` (package data for `hf_dsstv/data/*.json`)
- Test: `tests/station/test_config.py`, `tests/station/test_segments.py`

**Interfaces:**
- `@dataclass class RigConfig`: `backend: str = "vox"` (one of `flrig|hamlib|serial|vox`), `host: str = "127.0.0.1"`, `port: int | None = None` (backend default if `None`), `serial_port: str = ""`, `serial_line: str = "RTS"`, `serial_invert: bool = False`.
- `@dataclass class StationConfig`: `callsign: str = ""`, `audio_in: str | None = None`, `audio_out: str | None = None`, `tx_level: float = 0.5`, `center_hz: float = 1500.0`, `rig: RigConfig`, `ptt_lead_ms: int = 200`, `ptt_tail_ms: int = 200`, `default_profile: str = "STANDARD"`, `redundancy: float = 0.25`, `auto_accept: bool = True`, `cw_id: bool = False`, `cw_wpm: int = 20`, `segments_file: str | None = None`, `rx_dir: str = ""`, `mmsstv_dir: str | None = None`.
- `default_config_path() -> Path`: `%APPDATA%\HF_DSSTV\config.json` on Windows, `$XDG_CONFIG_HOME/hf_dsstv/config.json` (or `~/.config/hf_dsstv/config.json`) elsewhere.
- `load_config(path: Path | None = None) -> StationConfig`: a missing file gives defaults. Unknown keys are ignored with a warning, a bad value type raises `ValueError` naming the key, and the callsign is normalised. `save_config(cfg, path=None)` writes indented JSON atomically (write to a temp file, then replace).
- `@dataclass class Segment`: `band: str, start_hz: int, end_hz: int, note: str = ""`.
- `@dataclass class SegmentTable`: `segments: list[Segment], source: str, verified: bool`.
- `load_segments(path: Path | None = None) -> SegmentTable`: defaults to the packaged `nz_segments.json`.
- `@dataclass class GuardResult`: `ok: bool, reason: str`.
- `check_segment(table: SegmentTable, dial_hz: float | None, sideband: str = "USB", center_hz: float = 1500.0, half_bw_hz: float = 250.0) -> GuardResult`:
  - Occupied RF = `dial + center ± half_bw` (USB) or `dial − center ∓ half_bw` (LSB). `ok` only if that range lies entirely inside one segment.
  - `dial_hz is None` → `ok=True` with the reason `"no frequency readout — check you are in a digital segment"`.
  - `table.verified is False` → still checks, but the reason starts with `"segment table not verified: "`.
- `nz_segments.json`: `{"source": "...", "verified": false, "segments": [...]}`. **The NZART band plan couldn't be machine-read when this plan was written**, so the file ships with `"verified": false`, `"source": "TO FILL: NZART HF band plan (state date)"` and an empty `segments` list. The operator (or the controller, once they supply the segment list) fills it in. An empty, unverified table means every check returns `ok=True` with the not-verified reason, so a missing table never blocks TX silently; it warns.

- [ ] **Step 1: Write the failing tests:**
  - Config save→load round trip.
  - A missing file gives defaults.
  - A bad type (`"tx_level": "loud"`) raises `ValueError` mentioning `tx_level`.
  - `callsign: "zl4dog"` loads as `ZL4DOG`.
  - Segment checks with a table of one segment, 14070000–14089000 Hz, verified:
    - dial 14070000, centre 1500 → ok
    - dial 14087500 → not ok, because the top edge is at 14089250
    - LSB maths is correct
    - `dial_hz=None` → ok with the no-readout reason
    - an unverified table → reason prefix as specified
  - The packaged file loads.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: station config and band-segment guard`.

---

### Task 3: Busy detector and CW ID

**Files:**
- Create: `hf_dsstv/station/busy.py`, `hf_dsstv/station/cwid.py`
- Test: `tests/station/test_busy.py`, `tests/station/test_cwid.py`

**Interfaces:**
- `class BusyDetector`: `__init__(self, center_hz: float = 1500.0, window_s: float = 2.0, threshold_db: float = 6.0)`, `feed(self, samples_8k: np.ndarray) -> None`, `is_busy(self) -> bool`, `level_db(self) -> float`.
  - In-band power is measured over `center ± 250 Hz`. The noise floor is the median per-Hz power over 300–1000 Hz and 2000–2700 Hz, scaled to the same bandwidth.
  - Busy when in-band exceeds the floor by `threshold_db` over the last `window_s`.
  - With less than `window_s` of audio, `is_busy()` returns `False`.
- `cw_id_audio(callsign: str, wpm: int = 20, tone_hz: float = 1500.0, level: float = 0.25) -> np.ndarray`:
  - 8 kHz float32 Morse audio: standard ITU timing, dot = `1.2/wpm` s, 5 ms raised-cosine keying edges.
  - Text sent: `"DE " + callsign`.
  - Characters `A–Z 0–9 /` only.

- [ ] **Step 1: Write the failing tests:**
  - White noise only → not busy.
  - Noise plus an OFDM frame from `build_frame` at +6 dB SNR in the passband → busy.
  - The same frame at 2500 Hz centre (outside the passband) → not busy.
  - Under 2 s of audio → not busy.
  - `cw_id_audio("ZL4DOG", 20)` length equals the ITU element count × 0.06 s × 8000, within ±1%, computed from a reference table in the test.
  - Its spectral peak is at 1500 ± 10 Hz.
  - Its −26 dB bandwidth is ≤ 500 Hz.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: busy detector and CW ID`.

---

### Task 4: Rig control adapters

**Files:**
- Create: `hf_dsstv/rig/__init__.py`, `hf_dsstv/rig/base.py`, `hf_dsstv/rig/flrig.py`, `hf_dsstv/rig/hamlib.py`, `hf_dsstv/rig/serial_ptt.py`, `hf_dsstv/rig/vox.py`
- Modify: `pyproject.toml` (add `pyserial`, pinned to the installed version)
- Test: `tests/rig/test_flrig.py`, `tests/rig/test_hamlib.py`, `tests/rig/test_serial.py`, `tests/rig/test_factory.py`

**Interfaces:**
- `class RigError(Exception)`: carries a human-readable message naming the backend and what failed, e.g. `"flrig not reachable at 127.0.0.1:12345 — is flrig running?"`.
- `class Rig(Protocol)`: `name: str`, `ptt(on: bool) -> None`, `get_freq() -> float | None`, `set_freq(hz: float) -> None`, `get_mode() -> str | None`, `close() -> None`. Every method raises `RigError` (never a raw socket or XML-RPC exception). A 2 s timeout on every network call.
- `FlrigRig(host="127.0.0.1", port=12345)`: `xmlrpc.client.ServerProxy`. `rig.set_ptt(1|0)`, `rig.get_vfo()` (string Hz → float), `rig.set_vfo(float)`, `rig.get_mode()`.
- `HamlibRig(host="127.0.0.1", port=4532)`: persistent TCP, newline protocol.
  - `T 1` / `T 0` must reply `RPRT 0`; any other `RPRT n` → `RigError`.
  - `f` → frequency line; `F <hz>` → `RPRT 0`; `m` → mode line, then passband line.
  - Reconnects once on a broken pipe.
- `SerialPttRig(port: str, line: str = "RTS", invert: bool = False)`: pyserial. It sets the line on `ptt(True)` and clears it on `ptt(False)`; `get_freq` returns `None`. Opening it forces the line inactive.
- `VoxRig()`: all no-ops; `get_freq()`/`get_mode()` return `None`.
- `make_rig(cfg: RigConfig) -> Rig` factory with the backend default ports.
- `ptt_guard(rig) -> contextmanager`: keys on entry and **always** un-keys on exit, including on exceptions. If un-keying raises, it retries once and then re-raises.

- [ ] **Step 1: Write the failing tests:**
  - A fake flrig `SimpleXMLRPCServer` in a thread (port 0) records `set_ptt` calls and serves `get_vfo = "14071000"`. Check that `ptt` and `get_freq` work.
  - Stopping the server makes `get_freq` raise `RigError` with "flrig" in the message.
  - A fake rigctld TCP server in a thread answers `T`, `f`, `F`, `m`. A reply of `RPRT -1` raises `RigError`. Connection refused on an unused port raises `RigError` within 3 s.
  - Serial: monkeypatch `serial.Serial` with a fake that records `rts`/`dtr`, testing RTS, DTR and invert.
  - `ptt_guard` releases PTT when the body raises (Review Focus 3).
  - `make_rig` picks the right classes and default ports.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: rig control adapters (flrig, Hamlib, serial, VOX)`.

---

### Task 5: Sans-IO session primitives and the ARQ sender

**Files:**
- Create: `hf_dsstv/session/__init__.py`, `hf_dsstv/session/actions.py`, `hf_dsstv/session/profile_select.py`, `hf_dsstv/session/arq_sender.py`
- Modify: `hf_dsstv/picture/transfer.py`. Expose the packet builders `plan_broadcast` already uses as public functions: `header_packets(header: ImageHeader, packet_size: int) -> list[bytes]` (full header, index 0 + thumbnail parts), `compact_header_packet(header, packet_size) -> bytes`, and `data_packet(transfer_id: int, order: int, fountain_packet: bytes, packet_size: int) -> bytes`. `plan_broadcast` is refactored to use them, with its output unchanged (its existing tests must still pass).
- Modify: `hf_dsstv/modem/frames.py`. Add `frame_seconds(profile: Profile) -> float` = length of a built frame / FS (control frames use ROBUST).
- Test: `tests/session/test_arq_sender.py`

**Interfaces:**
- `actions.py`:
  - `FrameSpec = tuple[Profile, FrameClass, list[bytes]]` (as `build_frame` takes it)
  - `@dataclass Transmit(frames: list[FrameSpec], cw_id: bool = False, needs_busy_check: bool = False)`
  - `SetTimer(name: str, delay_s: float)`, `CancelTimer(name: str)`, `Notify(event: SessionEvent)`
  - `SessionEvent` dataclasses: `StateChanged(state: str, detail: str)`, `Progress(received: int, needed: int)`, `Completed(header: ImageHeader)`, `Failed(reason: str)`
- `@dataclass ArqConfig`: `connect_attempts=6, connect_wait_s=8.0, burst_frames=8, ack_wait_s: float | None = None, silence_s: float | None = None, max_missed_acks=3, transfer_timeout_s=600.0, margin_packets=4`.
  - `None` means derived from the modem. With `F = frame_seconds(ROBUST)`: `ack_wait_s = 2*F + 1.5` (an ACK frame plus Over/turnaround slack), and `silence_s = 1.5*F + 0.5`.
  - `connect_wait_s` = 8.0 is the spec's value and is not derived. If `2*F + 1.5 > 8.0` (the modem frame grew), use the larger value and log it.
  - The modem's frame length may change after Plan 1's parameter spike, so no session timing may hard-code 2.32 s.
- `profile_select.choose_profile(snr_db: float, thresholds: dict[str, float] = DEFAULT_THRESHOLDS, max_profile_id: int = 2) -> Profile`: picks the highest profile whose threshold is ≤ `snr_db`, never above `max_profile_id`. `DEFAULT_THRESHOLDS = {"ROBUST": -inf, "STANDARD": 6.0, "FAST": 14.0}` (SNR in 2500 Hz). Plan 1's `docs/perf/plan1-baseline.md` may justify retuning these; if so, record the change in the task report.
- `class ArqSender`: `__init__(self, my_call: str, their_call: str, session_id: int, image_webp: bytes, header: ImageHeader, cfg: ArqConfig = ArqConfig())`. Methods, each returning `list[Action]`:
  - `start()`
  - `on_control(msg: ControlMessage, snr_db: float)`
  - `on_tx_done()`
  - `on_timer(name: str)`
  - `abort()`

  Properties: `state: SenderState` (`CONNECTING, SENDING, WAIT_ACK, DONE, FAILED`) and `failure_reason: str | None`. There is no clock inside: total time is enforced by a `"transfer"` timer of `transfer_timeout_s`, set in `start()`.
- Behaviour:
  1. **Connect:** `start()` sends `Transmit([CONNECT frame], needs_busy_check=True)` and sets `"transfer"`. After each CONNECT's `on_tx_done`, it sets `"connect"` = `connect_wait_s`. When that expires it sends another CONNECT (attempt+1). After `connect_attempts` it fails with `"no answer from <CALL>"`.
  2. **Accept:** an `Accept` for this session from `their_call` locks the profile. The header's `profile_id` and the fountain symbol size follow it. The sender builds the full header frames plus the first burst of `burst_frames` data frames, using `plan_broadcast`'s packet rules with redundancy 0 (packet order continues across bursts). The burst's last frame carries an `Over` packet: in a free slot on 2-codeword profiles, or as one extra CONTROL frame on ROBUST.
  3. **Wait for ACK:** after a burst's `on_tx_done`, it sets `"ack"` = `ack_wait_s`. An `Ack` with `decoded=True` sends `Disconnect(DONE)` with `cw_id`, then goes to DONE. An `Ack` with `decoded=False` sends a burst of `min(burst_frames, ceil((needed − received + margin_packets) / codewords_per_frame))` frames of fresh packets.
  4. **Missed ACK:** if `"ack"` expires, a burst of 2 frames is sent as a poll and the missed count goes up. Any ACK resets it. After `max_missed_acks` the sender fails with `"lost contact with <CALL>"` and sends `Disconnect(TIMEOUT)`.
  5. **Other endings:** `"transfer"` expiry fails with `"transfer timed out"` (sends `Disconnect(TIMEOUT)`). `abort()` returns `[Transmit([Disconnect(ABORT)])]` if past CONNECTING, otherwise nothing, and then FAILED. `Disconnect(DECLINED|BLOCKED)` from the callee fails with `"declined by <CALL>"` / `"<CALL> could not transmit"`.
  6. **Ignored:** messages for other session ids or other callsigns.

- [ ] **Step 1: Write the failing tests.** Drive the sender by hand with constructed messages, asserting on the actions returned:
  - **Happy path:** CONNECT → Accept(STANDARD) → burst with full header and an `Over` → Ack(decoded=False, received=10, needed=157) → burst size per the formula → Ack(decoded) → Disconnect(DONE) with `cw_id`, then DONE.
  - **No answer:** six CONNECTs then FAILED.
  - **Missed ACKs:** three poll bursts then Disconnect(TIMEOUT), then FAILED.
  - **Decline:** FAILED with "declined".
  - **Abort:** before vs. after Accept.
  - **Packet indices:** strictly increasing across bursts.
  - **`choose_profile` cases:** −3 → ROBUST, 7 → STANDARD, 20 with max 1 → STANDARD.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: sans-IO ARQ sender`.

---

### Task 6: ARQ receiver

**Files:**
- Create: `hf_dsstv/session/arq_receiver.py`
- Test: `tests/session/test_arq_receiver.py`

**Interfaces:**
- `class ArqReceiver`: `__init__(self, my_call: str, connect: Connect, connect_snr_db: float, auto_accept: bool, cfg: ArqConfig = ArqConfig())`. Methods, each returning `list[Action]`:
  - `start()`
  - `accept()`
  - `decline()`
  - `on_control(msg: ControlMessage, snr_db: float)`
  - `on_data_frame(frame: DecodedFrame)`, which forwards to an internal `TransferReceiver` and emits `Progress`
  - `on_tx_done()`
  - `on_timer(name: str)`
  - `abort()`

  Properties: `state: ReceiverState` (`PENDING_USER, ACCEPTING, RECEIVING, COMPLETE, DONE, FAILED`), `peer: str`, `image: bytes | None`, `header: ImageHeader | None`.
- Behaviour:
  1. **Start:** with `auto_accept`, `start()` sends `Accept(profile=choose_profile(connect_snr_db, max_profile_id=connect.max_profile_id), snr)`. Otherwise it emits `StateChanged("PENDING_USER", "<CALL> wants to send you a picture")` and sets `"pending"` = 50 s. On expiry it fails quietly with no transmission.
  2. **Duplicate CONNECT:** another CONNECT with the same session id from the same caller, while ACCEPTING/RECEIVING, re-sends the same Accept (Review Focus 1). While PENDING_USER it is ignored.
  3. **End of burst:** on `Over`, or when `"silence"` (`cfg.silence_s`, derived as in Task 5, after the last decoded frame in RECEIVING) expires, it sends `Ack(received, needed, decoded, snr)`. `snr` is the mean SNR of frames since the last ACK.
  4. **Complete:** when `TransferReceiver` emits `ImageComplete`, the state becomes COMPLETE and it sends `Ack(decoded=True)`. Any further data frame or `Over` re-sends `Ack(decoded=True)`, rate-limited to one per over. `Disconnect(DONE)` goes to DONE with `Completed`. A 20 s `"linger"` after COMPLETE also ends in DONE.
  5. **Timeouts and abort:** in RECEIVING with nothing decoded for 60 s → FAILED (`"lost contact with <CALL>"`), no transmission. `decline()` sends `Disconnect(DECLINED)`. `abort()` sends `Disconnect(ABORT)`.

- [ ] **Step 1: Write the failing tests:**
  - Auto-accept sends the Accept immediately, with the profile from the SNR.
  - Ask mode: PENDING_USER, then `accept()` sends the Accept; `decline()` sends DECLINED; the pending timer expires silently.
  - Duplicate CONNECT re-sends the identical Accept and makes no second session.
  - A full transfer fed from `plan_broadcast`-style DATA frames: Ack on Over, Ack(decoded) on completion, re-ack on a stray frame, and `Disconnect(DONE)` → DONE with the image bytes equal to the source.
  - Silence timer triggers an Ack.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: sans-IO ARQ receiver with auto-accept and ask mode`.

---

### Task 7: Station engine (broadcast, routing, half-duplex, guards, abort)

**Files:**
- Create: `hf_dsstv/station/ports.py`, `hf_dsstv/station/engine.py`, `hf_dsstv/session/broadcast.py`
- Test: `tests/station/test_engine.py`

**Interfaces:**
- `ports.py`:
  - `class Clock(Protocol): now() -> float`
  - `class AudioPort(Protocol)`: `read() -> np.ndarray` (8 kHz float32 captured since the last read), `play(samples_8k: np.ndarray) -> None` (starts playback, non-blocking), `is_playing() -> bool`, `stop() -> None`
  - In-memory implementations for tests: `ManualClock(t=0.0)` with `advance(dt)`, and `MemoryAudio(clock)`. `MemoryAudio` is fed by `push(samples)`. Its `is_playing()` is `True` until `clock` passes start + duration, and what it plays is collected in `.played` with timestamps.
- `broadcast.BroadcastSender(my_call, transfer_id, image_webp, header, redundancy, cw_id: bool)`: `start()` → `[Transmit(frames from plan_broadcast, cw_id=cw_id, needs_busy_check=True)]`. Then `on_tx_done()` → DONE.
- `class Station`: `__init__(self, cfg: StationConfig, audio: AudioPort, rig: Rig, clock: Clock, segments: SegmentTable)`. Methods:
  - `poll()`: call it often; it processes everything due
  - `send_broadcast(image_path: str, preset: SizePreset, quality: int) -> None`
  - `connect(callsign: str, image_path: str, preset: SizePreset, quality: int) -> None`
  - `accept_incoming()`, `decline_incoming()`, `abort()`
  - `override_guards_once()`
  - `events() -> list[StationEvent]` (drains)

  `StationEvent` dataclasses: `Log(msg)`, `Blocked(reason)`, `TxStarted(kind)`, `TxFinished()`, `RxThumbnail(from_call, webp)`, `RxProgress(from_call, received, needed)`, `RxImage(from_call, header, webp, path)`, `IncomingConnect(from_call)`, `SessionUpdate(role, state, detail)`, `RigProblem(message)`.
- Engine rules:
  1. **Receive path:** `poll()` reads audio, feeds `FrameReceiver` and `BusyDetector`, unpacks packets, and routes them:
     - control → active session, or a new `ArqReceiver` if it's a CONNECT to my callsign and no session is active
     - DATA/HEADER → active ARQ receiver if the session matches, otherwise a broadcast `TransferReceiver`

     CONNECTs to other callsigns are ignored (Review Focus 5). A frame whose header profile id isn't in `PROFILE_BY_ID` is dropped. Completed images are saved to `cfg.rx_dir` with the same names and JSON sidecar as the Plan 1 CLI, with `freq_hz` added from the rig.
  2. **Half-duplex:** audio read while transmitting, and for `ptt_tail_ms + 100 ms` after, is discarded (Review Focus 5).
  3. **Transmit path, for each `Transmit`:**
     - Segment guard, using `rig.get_freq()`. A `RigError` becomes `RigProblem` and the frequency is treated as unknown.
     - Busy check, if `needs_busy_check` and not overridden.
     - On a block: emit `Blocked`. A user-initiated session goes to FAILED. An automatic reply stays silent and logs.
     - Otherwise: build audio (frames + optional CW ID, `tx_level` scaling), `rig.ptt(True)`, wait `ptt_lead_ms`, `audio.play`. Once `is_playing()` turns false, wait `ptt_tail_ms`, `rig.ptt(False)`, and deliver `on_tx_done`.
     - Keying is wrapped so PTT is released on any exception (Review Focus 3).
  4. **Timers:** `SetTimer` / `CancelTimer` are kept against `clock.now()`.
  5. **Abort:** `abort()` stops audio immediately, un-keys, and passes the session's `abort()` actions, sending the DISCONNECT if any (Review Focus 4).
  6. **One session at a time:** a second `connect()` while busy raises `RuntimeError("a session is already active")`.

- [ ] **Step 1: Write the failing tests** with `ManualClock`, `MemoryAudio` and a recording fake rig:
  - **Broadcast to self via loopback buffer:** `.played` audio pushed into a second Station's `MemoryAudio` decodes into an `RxImage` there.
  - **Segment guard blocks:** dial outside segment → `Blocked`, no PTT. An unverified empty table → warn only.
  - **Busy blocks a connect:** pre-feed in-band noise burst. `override_guards_once()` lets it go.
  - **PTT ordering:** on → play after lead → off after tail.
  - **Abort mid-transmission:** PTT off within the same `poll()`, and DISCONNECT queued if connected.
  - **Rig raises on `ptt(False)`:** retried, `RigProblem` emitted, no exception escapes `poll()`.
  - **Addressing:** a CONNECT to another call is ignored. A Station never decodes its own transmission.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Commit** `feat: station engine with broadcast, routing, guards and abort`.

---

### Task 8: Two-station loopback harness and offline ARQ tests

**Files:**
- Create: `hf_dsstv/station/loopback.py`
- Modify: `hf_dsstv/tools/__main__.py` (add the `loopback` command)
- Test: `tests/station/test_loopback.py`

**Interfaces:**
- `@dataclass LoopbackResult`: `success: bool, airtime_s: float, elapsed_s: float, overs: list[Path], a_events: list, b_events: list, failure: str | None`.
- `run_loopback(image_path, *, mode: str = "connect" | "broadcast", caller="ZL1AAA", callee="ZL2BBB", snr_db=15.0, channel="good", freq_hz=0.0, ppm=0.0, seed=0, preset=SizePreset.QVGA, quality=60, auto_accept=True, save_dir: Path | None = None, drop: Callable[[int, str], bool] | None = None, step_s=0.1, max_s=900.0) -> LoopbackResult`:
  - Two `Station`s with `VoxRig`, `MemoryAudio`, and a shared `ManualClock` advanced in `step_s` steps.
  - Everything one station plays is passed through `simulate(…)` (channel, SNR, offset, drift; fresh seed per over) and pushed into the other's input at the right virtual time, with noise filling the gaps so the receiver sees continuous audio.
  - `drop(over_index, from_call)` can blank a whole over (for tests of lost ACCEPT/ACK).
  - With `save_dir`, each over is written as `over_<NN>_<CALL>.wav` (48 kHz) through `write_audio`, and its path recorded in `overs`. This is the operator's "test without going on air" requirement.
- CLI: `python -m hf_dsstv.tools loopback IMAGE [--mode connect|broadcast] [--snr 15] [--channel good] [--offset HZ] [--ppm PPM] [--save-dir DIR] [--ask]` prints each state change with virtual timestamps, then a summary line: success, airtime, elapsed, overs saved.

- [ ] **Step 1: Write the failing tests:**

```python
def test_connected_transfer_good_channel(tmp_path):
    r = run_loopback(test_picture(tmp_path), snr_db=15, channel="good", save_dir=tmp_path / "overs")
    assert r.success and r.failure is None
    assert r.elapsed_s <= 4 * 60          # spec §13: connected 320x240 in ≤4 min on a working path
    assert len(r.overs) >= 4 and all(p.exists() for p in r.overs)

def test_lost_final_ack_still_ends(tmp_path):            # Review Focus 2
    # drop the callee's first over that contains Ack(decoded=True)
    r = run_loopback(test_picture(tmp_path), snr_db=15, drop=drop_first_decoded_ack)
    assert r.success                       # receiver re-acks decoded on the poll burst
    assert r.elapsed_s < 6 * 60

def test_lost_accept_retry(tmp_path):                     # Review Focus 1
    r = run_loopback(test_picture(tmp_path), snr_db=15, drop=lambda i, call: i == 1 and call == "ZL2BBB")
    assert r.success

def test_moderate_channel_completes(tmp_path):
    assert run_loopback(test_picture(tmp_path), snr_db=12, channel="moderate").success

def test_no_callee_fails_cleanly(tmp_path):
    r = run_loopback(test_picture(tmp_path), callee="ZL9ZZZ", drop=lambda i, call: call == "ZL9ZZZ")
    assert not r.success and "no answer" in r.failure and r.elapsed_s < 60

def test_broadcast_mode(tmp_path):
    assert run_loopback(test_picture(tmp_path), mode="broadcast", snr_db=10, channel="moderate").success

def test_saved_overs_decode_with_plan1_rx(tmp_path):
    # the saved broadcast WAVs can be fed to `python -m hf_dsstv.tools rx` and give the same picture
    ...
```

`test_picture` writes a 320×240 photo-like gradient. `drop_first_decoded_ack` is a small stateful helper defined in the test file. Fill in the last test as its comment says.

- [ ] **Step 2–4:** FAIL → implement → PASS. Mark tests over 30 s of real runtime `@pytest.mark.perf` and report runtimes. If `test_connected_transfer_good_channel` misses 4 min, report the measured time and which overhead dominates (turnarounds, header, retries). Don't loosen the assertion without a ledger ruling.
- [ ] **Step 5: Commit** `feat: two-station loopback harness and offline ARQ tests`.

---

### Task 9: Live audio and live CLI commands

**Files:**
- Create: `hf_dsstv/audio/live.py`, `hf_dsstv/station/live.py`
- Modify: `pyproject.toml` (add `sounddevice`, pinned), `hf_dsstv/tools/__main__.py` (commands `devices`, `listen`, `send`, `connect`, `config`)
- Test: `tests/audio/test_live.py` (hardware-marked), `tests/tools/test_live_cli.py` (no hardware)

**Interfaces:**
- `list_devices() -> list[dict]`: name, index, max input/output channels, default sample rate.
- `class SoundDeviceAudio(AudioPort)`: `__init__(self, input_device: str | int | None, output_device: str | int | None, rate: int = 48000)`.
  - The input stream callback resamples to 8 kHz into a thread-safe ring buffer (60 s max; oldest dropped with a logged overrun).
  - `play` resamples to 48 kHz and plays on an output stream without blocking `poll()`.
  - Device names match by case-insensitive substring.
- `class WallClock(Clock)` (`time.monotonic`).
- `run_station(cfg: StationConfig, command: str, **kwargs) -> int`: builds `SoundDeviceAudio`, `make_rig(cfg.rig)`, `WallClock` and `load_segments(cfg.segments_file)`. Loops `station.poll()` every 50 ms and prints events as one-line logs until the command finishes or Ctrl+C. Ctrl+C calls `station.abort()` and always un-keys.
- CLI:
  - `devices`
  - `config [--set key=value …] [--show]`: edits `config.json` via `load_config`/`save_config`
  - `listen [--seconds N]`
  - `send IMAGE [--preset] [--quality]` (broadcast)
  - `connect CALL IMAGE [--preset] [--quality]`

  Each returns exit 0 on success, 1 on bad config/rig error (one-line message), and 3 if blocked by a guard.

- [ ] **Step 1: Write the failing tests:**
  - CLI tests with `run_station` monkeypatched to use `MemoryAudio` + `ManualClock` + fake rig:
    - `config --set callsign=zl4dog` persists as `ZL4DOG` to a temp config path (via an env var `HF_DSSTV_CONFIG`, honoured by `default_config_path`)
    - `send` with no callsign configured exits 1 with a message
    - `connect` blocked by the segment guard exits 3
  - Hardware test (marked): `list_devices()` returns a list. If a loopback device exists, play and record 1 s of tone.
- [ ] **Step 2–4:** FAIL → implement → PASS.
- [ ] **Step 5: Manual check (operator, not automated):** with the radio on a dummy load or the power turned right down:
  - `devices` lists the rig's sound card.
  - `config --set` for callsign, audio and rig.
  - `listen` shows the waterfall level in the log.
  - `send` keys the rig through flrig/Hamlib and un-keys afterwards.
  - Record the results in the task report.
- [ ] **Step 6: Commit** `feat: live sound-card audio and live CLI commands`.

---

## Not in this plan (Plan 3)

PySide6 app: waterfall, send/receive panes, gallery, settings dialog over `StationConfig`, Ask-mode Accept/Decline dialog driven by `IncomingConnect`, Browse MMSSTV, File → Export transmission… / Decode audio file…, and PyInstaller packaging for Windows and Linux.
