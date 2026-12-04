# Connected Mode (ARQ) for the Rust Desktop App and the Android App: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: use superpowers:subagent-driven-development (recommended)
> or superpowers:executing-plans to implement this plan task by task. Steps use checkbox (`- [ ]`)
> syntax for tracking. This document is a plan only: no code is changed by it.

**Date:** 2026-12-04. **Branch:** `connected-mode-plan` (from `PC-Rust-Rewrite` e7a09f0).
**Spec it extends:** `docs/superpowers/specs/2026-12-03-desktop-rust-egui-design.md` section 7, "Phase 2".
**Earlier plan:** `docs/superpowers/plans/2026-12-03-desktop-rust-egui.md` (phase 1, broadcast).

**Paths.** Paths are as after commit 5c13489, which moved the Android source from `build/android/`
to `android/`: `android/app` is the Android app, `android/core` is the shared crate `hfcore`,
`android/core-py` is the crate `hfcore_py`. `build/` now holds only generated output. Older docs
(the phase-1 spec, plan and ledger) still use the old `build/android/` paths.

---

## 1. Goal, scope and non-goals

**Goal (owner's words, restated).** Send a picture to one named station and know that it arrived.
The two HF DSSTV stations hold a short session: the caller sends CONNECT, the callee answers ACCEPT
(automatically or after the operator taps Accept), the caller sends the picture in bursts, the callee
reports what it is missing after each burst (ACK), the caller sends only the deficit, and both close
with DISCONNECT and a CW ID. The caller learns "picture delivered to ZL1ABC", or why it failed.

**In scope**
- The connected-mode protocol exactly as the Python reference implements it (section 2): CONNECT /
  ACCEPT / ACK / OVER / DISCONNECT, busy-checked CONNECT retries, deficit-sized bursts, header repeat,
  ack polling, lost-contact and transfer timeouts, ask mode (accept / decline) and auto-accept, profile
  choice from the CONNECT SNR, dynamic rate inside a profile family, CW ID on final overs (Ruling R14).
- Both roles (caller and callee) on both apps: the Rust desktop app (crates `hfstation`, `hfrig`,
  `hfaudio`, `hfdesk`, `hftools`) and the Android app (Kotlin app over `hfcore` via JNI).
- Interoperability Rust desktop <-> Python, Rust desktop <-> Android, Android <-> Python, proved in
  loopback before anything keys a radio.
- UI: "Connected call to <callsign>" on the Send screen, an incoming-call box with Accept / Decline,
  an always-visible connection state, the auto-accept setting, the CLI `connect` command and
  `loopback --mode connect`.

**Non-goals**
- No change to the on-air protocol or the packet layout (spec section 2 non-goal; see Q1).
- No multi-party sessions, no relaying, no store-and-forward, no several sessions at once (one session
  per station, Ruling R32: other callers are left unanswered while a session runs).
- No connected-mode striped pictures: a connected transfer sends one whole WebP, as in Python.
- No new rate/threshold tuning: the thresholds and `MANUAL_ONLY` set (PSK8, QAM32) stay as measured.
- No allow-list / block-list of callsigns (see Q8), no chat or text messages.
- No Android background operation (screen off / app in background) during a session (see Q6).
- No segment (band-plan) guard on Android in this plan (Android broadcast has none today; see Q7).

---

## 2. The protocol: what is authoritative and where it lives

**Authoritative behaviour: the Python reference, as code plus its tests.**

| Concern | Python reference (authoritative) | Tests that define it |
|---|---|---|
| Wire format of control messages | `hf_dsstv/link/control.py` | `tests/link/test_control.py` (9) |
| Packet framing, types 1..8, CRC | `hf_dsstv/link/packets.py` | already ported (`hfcore::link::packets`) |
| Session actions contract | `hf_dsstv/session/actions.py`, `common.py` (`TxNumbering`, `control_frame`, `peer_reason`) | used by every session test |
| Timers and their derivation | `hf_dsstv/session/arq_config.py` (Rulings R1..R5, transfer timeout scaling) | `test_arq_sender.py::test_arqconfig_*`, `tests/session/test_transfer_timeout.py` (8) |
| Profile choice and families | `hf_dsstv/session/profile_select.py` | `tests/session/test_family_ladder.py` (18), `test_arq_sender.py::test_choose_profile*` |
| Dynamic rate | `hf_dsstv/session/rate.py` | `tests/session/test_rate.py` (14) |
| Caller | `hf_dsstv/session/arq_sender.py` (state diagram in the module docstring, Rulings R7, R14, R18, R20) | `tests/session/test_arq_sender.py` (41) |
| Callee | `hf_dsstv/session/arq_receiver.py` (state diagram, half-duplex rules, R3, R4, R5, R20, R32) | `tests/session/test_arq_receiver.py` (48, incl. 11 sender<->receiver interop cases) |
| Engine driving sessions | `hf_dsstv/station/engine.py`: `connect`, `accept_incoming`, `decline_incoming`, `_route` (data to the ARQ receiver first, then controls), `_route_control`, `_incoming`, `_check_rx_outputs`, `_finish_receiver`, `_queue_tx`, `_kind`, `_messages` | ARQ cases of `tests/station/test_engine.py` |
| Two-station behaviour | `hf_dsstv/station/loopback.py` (`mode="connect"`, ask, deaf callee, drop hook) | ARQ cases of `tests/station/test_loopback.py` |

Where the Python behaviour and a phase-1 Rust ruling already differ (the Task 9 and Task 10 reports
list them: no KeyboardInterrupt, `pending_tx_id()` as a trait method, observation changes in tests),
the phase-1 ruling stands. Everything else follows Python; a deviation needs a ruling in the ledger.

**What `hfcore` already implements of the wire format (no second implementation anywhere):**
- `link/packets.rs`: `PacketType::{Connect=3, Accept=4, Ack=5, Disconnect=6, Over=8}` and
  `pack`/`unpack` with the CRC.
- `link/callsign.rs`: `normalize`, `pack`, `unpack` (the 8-byte callsign field of every control
  message).
- `link/frame_header.rs`: `FrameClass` incl. the CONTROL class (a control frame is one ROBUST
  CONTROL frame).
- `picture/transfer.rs`: `full_header_packet`, `compact_header_packet`, `data_packet`,
  `ImageHeader { to_call, transfer_id, .. }`, `TransferReceiver` (+ `forget`), `estimate_airtime_s`,
  `MAX_IMAGE_BYTES`.
- `picture/fountain.rs`: `FountainEncoder` (`pool_size`, `packet(order)`), `symbol_size`.
- `modem/frames.rs`: `build_frame`, `frame_seconds`, `DecodedFrame`, `FrameReceiver`;
  `modem/params.rs`: `PROFILES`, `profile_by_id`, `profile_by_name`.

**What is missing:** `hfcore::link::control` (the five messages and `DisconnectReason`). Today the
desktop engine has a private `parse_control` in `desktop/station/src/engine.rs` that copies
`from_packet`'s acceptance rules but keeps no fields. Task 1 adds the real module and Task 7 deletes
the private copy, so both apps parse and build control messages with one implementation.

---

## 3. Decision: where the connected-mode logic lives

**Recommendation: the sans-IO session logic goes into `hfcore` (shared by desktop and Android), the
driving stays per platform.** Concretely:

- `hfcore::link::control` (wire format),
- `hfcore::session::{actions, common, arq_config, profile_select, rate, arq_sender, arq_receiver}`
  (the state machines: no clock, no thread, no audio, exactly like the Python modules),
- `hfcore::station::{busy, cwid}` (pure DSP moved from `hfstation`, needed by Android for the CONNECT
  busy check and the CW ID of final overs),
- `hfcore::session::driver::ArqDriver` (a small sans-IO runner for hosts that have no station engine:
  Android; Section 5 Task 13),
- the JNI surface for the driver (`hfcore::jni`, feature `jni`).

`hfstation` keeps the engine (ports, guards, PTT sequencing, picture saving, events) and drives the
`hfcore` sessions through its existing `Session` trait, implemented in `hfstation` for the `hfcore`
types (local trait, foreign type: allowed). Android drives the same sessions through `ArqDriver` over
JNI, the same way it already uses the modem (`rxNew`/`rxFeed`/`buildBroadcast`).

**Reasons**
1. **One implementation of the protocol.** Two ports (Rust in `hfstation`, Kotlin on Android) would
   drift; protocol drift is an explicit anti-goal of the spec. With the state machines in `hfcore`,
   desktop <-> Android interop is the same code on both ends and parity with Python is proved once.
2. **It is the pattern that already works.** The modem, the fountain code and the transfer receiver
   live in `hfcore`, are golden-tested against Python, are swapped into the Python test suite by
   `core-py`, and Android reaches them over JNI with `catch_unwind` guards. Sessions are the same
   kind of code: pure, deterministic, input -> actions.
3. **The spec already says so** (section 3: "anything the desktop needs that is protocol (control
   messages, ARQ) goes INTO `hfcore` so Android can use it later").
4. **No new dependencies for `hfcore`.** The sessions need only what `hfcore` already has (fountain,
   transfer, packets, params). `busy` and `cwid` need only `rustfft`, already a dependency. The
   desktop uses `hfcore` with `default-features = false`, so nothing JNI leaks into it.
5. **Testability.** `core-py` can swap the Rust `ArqSender` / `ArqReceiver` into the Python test suite
   and into a Python two-station loopback with one Rust and one Python station: interop with Python is
   tested without a radio.

**What stays per platform, and why.** The station engine is not moved to `hfcore`: it depends on
`image`, `webp`/`libwebp-sys`, `hound` and the rig/audio port traits, and it carries desktop rules
(segment guard, rig mode watch, own-callsign hold, file store). Moving it would put a C WebP build into
the Android NDK build and rewrite a tested 1700-line engine. Android instead gets `ArqDriver`, which
does the subset the phone needs (timers, Transmit supersede, frames -> audio, busy wait, CW ID,
watchdog) with no PTT access of its own.

**Cost if this is wrong**
- *If Android never gets connected mode:* `hfcore` carries roughly 2000 lines of session code the
  Android build compiles but does not call, plus `ArqDriver` and the JNI functions if Tasks 12..14
  were done. Cost: a few hundred KB in the APK and some review time. Nothing to undo in the desktop.
- *If we had chosen `hfstation` and later needed Android:* the sessions would be moved into `hfcore`
  later (churn in `hfstation`, re-review), or ported a second time to Kotlin (two implementations,
  drift risk, parity tests doubled). This is the more expensive mistake, which is why the
  recommendation errs towards `hfcore`.
- *Known cost of the recommendation:* the over-sequencing rules (supersede, stale `on_tx_done`, CW
  wait, timers) exist twice: in the `hfstation` engine (desktop) and in `ArqDriver` (Android). Task 17
  runs both against each other and against the same scripted traces to keep them equal.

---

## 4. Architecture after the change

```
android/core (hfcore)                      shared
  link/control.rs            NEW  Connect/Accept/Ack/Disconnect/Over, DisconnectReason
  session/actions.rs         MOVED from hfstation (Action, Transmit, FrameSpec, SessionEvent)
  session/common.rs          MOVED TxNumbering + NEW control_frame, peer_reason
  session/arq_config.rs      NEW  ArqConfig, ArqTimings, resolved(), transfer_timeout_for()
  session/profile_select.rs  NEW  thresholds, families, allowed_profiles, choose_profile
  session/rate.rs            NEW  RateSelector, family_of
  session/arq_sender.rs      NEW  ArqSender
  session/arq_receiver.rs    NEW  ArqReceiver
  session/driver.rs          NEW  ArqDriver (Android host; sans-IO, clock passed in)
  station/busy.rs, cwid.rs   MOVED from hfstation (pure DSP)
  api.rs, jni.rs             EXTENDED  arq* JNI functions, Receiver frame hand-off

desktop/station (hfstation)                     desktop only
  actions.rs, session.rs     re-export hfcore types; Session trait gains typed control,
                             on_data_frame, session_id, accept/decline, image
  arq.rs                     NEW  impl Session for ArqSender/ArqReceiver, ArqFactory
  engine.rs                  connect / accept_incoming / decline_incoming, data routing,
                             receiver save + retry, TxProgress, typed control parsing
  loopback.rs                mode connect, ask, deaf callee, drop hook, transfer_timeout_s
desktop/cli (hftools)        connect, loopback --mode connect
desktop/app (hfdesk)         Send: connected call; Receive: incoming call; state banner; settings

android/app                                Android only
  HfCore.kt                  arq* externs
  radio/ConnectedController.kt NEW  owns the driver handle; RX/TX half-duplex; PTT via
                             TransmitController only
  ui/*                       connected call, incoming call, state card, auto-accept setting
```

---

## 5. Tasks

Legend: **[shared]** = `hfcore` (used by both apps), **[desktop]** = `hfstation`/`hftools`/`hfdesk`,
**[android]** = Android app. Every task: TDD, all existing suites stay green
(`cargo test --release` in `desktop/` with `HF_DSSTV_PY` set; `cargo test` in `android/core`;
`./gradlew test` for Android tasks; `pytest` unchanged), one commit per task, reviewed on its own.

Python-comparison tests read `HF_DSSTV_PY` and skip with a printed reason when it is unset (phase-1
Ruling R3). Golden fixtures are generated by `android/core/tests/golden/make_golden.py` and
committed, like the existing ones.

### Dependency order

```
T1 control ─┬─ T2 primitives ── T3 config/profile/rate ── T4 sender ── T5 receiver ── T6 parity (Python)
            │                                                              │
            │                                     T7 engine ── T8 rx save/events ── T9 loopback ── T10 CLI ── T11 desktop UI
            │                                                              │
            └──────────────────────── T12 busy+cwid ── T13 ArqDriver ── T14 JNI ── T15 Android bridge ── T16 Android UI
                                                                                                   │
                                                                         T17 cross-platform interop + on-air checklist
```
T7 needs T5; T13 needs T5 and T12; T17 needs T9 and T15. Desktop (T7..T11) and Android (T12..T16) can
run in parallel after T6. Recommended order if serial: T1..T11, then T12..T17 (Q9).

---

### Task 1 [shared]: `hfcore::link::control`

**Files:** create `android/core/src/link/control.rs`; modify `link/mod.rs`;
`tests/golden/make_golden.py` (new `control_*` fixtures); create `android/core/tests/control_golden.rs`.

**Interfaces**
```rust
#[repr(u8)] pub enum DisconnectReason { Done = 0, Abort = 1, Timeout = 2, Declined = 3, Blocked = 4 }
pub struct Connect    { pub from_call: String, pub to_call: String, pub session_id: u8, pub attempt: u8, pub max_profile_id: u8 }
pub struct Accept     { pub from_call: String, pub to_call: String, pub session_id: u8, pub profile_id: u8, pub snr_db: i8 }
pub struct Ack        { pub from_call: String, pub to_call: String, pub session_id: u8, pub received: u16, pub needed: u16, pub decoded: bool, pub snr_db: i8 }
pub struct Disconnect { pub from_call: String, pub to_call: String, pub session_id: u8, pub reason: DisconnectReason }
pub struct Over       { pub from_call: String, pub to_call: String, pub session_id: u8, pub frames_in_burst: u8 }
pub enum ControlMessage { Connect(Connect), Accept(Accept), Ack(Ack), Disconnect(Disconnect), Over(Over) }
impl ControlMessage { pub fn from_call(&self) -> &str; pub fn to_call(&self) -> &str; pub fn session_id(&self) -> u8; pub fn kind(&self) -> &'static str }
pub fn to_packet(msg: &ControlMessage) -> Packet;          // transfer_id = session id, index 0
pub fn from_packet(pkt: &Packet) -> Option<ControlMessage>; // Python's acceptance rules
pub fn clamp_snr(v: f64) -> i8;                              // _snr / _round_snr: round, clamp -128..127, non-finite -> 0
```
Payload: `from(8) | to(8) | fields`, big-endian, trailing padding ignored (`>BB`, `>Bb`, `>HHBb`, `>B`, `>B`).

**Python reference:** `hf_dsstv/link/control.py`.

**Tests**
- Port `tests/link/test_control.py` by name: `test_roundtrip`, `test_over_roundtrips_in_fast_slot`,
  `test_snr_clamps`, `test_packet_types`, `test_data_packet_is_none`, `test_bad_callsign_code_is_none`,
  `test_empty_callsign_is_none`, `test_short_payload_is_none`, `test_bad_reason_is_none`.
- Golden (parity): Python packs one of each message (incl. extreme fields: snr -128/127, received 65535,
  attempt 255, max_profile_id 5 and 200) into ROBUST and FAST slot sizes; Rust `pack(to_packet(..))`
  is byte-equal and `from_packet(unpack(..))` gives equal fields. Also a set of corrupted packets
  (bad reason 5, decoded 2, short payload, empty call) that both reject.
- Property: random field values round-trip.

**Done when:** golden byte-equal for all fixtures; no change outside `hfcore`.

---

### Task 2 [shared]: session primitives move into `hfcore`

Mechanical move, no behaviour change, so later reviews only see new logic.

**Files:** create `android/core/src/session/{mod.rs, actions.rs, common.rs}`; `lib.rs`
(`pub mod session;`); `desktop/station/src/actions.rs` and `session.rs` become re-exports
(`pub use hfcore::session::actions::*;`, `pub use hfcore::session::common::TxNumbering;`).

**Interfaces**
- `actions.rs`: `FrameSpec = (u8, FrameClass, Vec<Vec<u8>>)`, `SessionEvent`, `Transmit`, `Action`
  exactly as in `desktop/station/src/actions.rs` today.
- `common.rs`: `TxNumbering` exactly as today, plus
  `pub fn control_frame(msg: &ControlMessage) -> FrameSpec` (one ROBUST CONTROL frame, packet sized
  to ROBUST `info_bytes_per_codeword`) and `pub fn peer_reason(r: DisconnectReason, call: &str) -> String`
  (the `PEER_REASON` texts, byte-identical).

**Python reference:** `hf_dsstv/session/actions.py`, `hf_dsstv/session/common.py`.

**Tests:** existing `hfstation` tests unchanged and green (they compile through the re-exports);
new `hfcore` unit tests for `TxNumbering` (`ids_start_at_1_and_increase`, `take_done_only_for_pending`,
`wraps_past_u32_max_never_to_0`), `control_frame` (golden against Python `control_frame(msg)` packet
bytes), `peer_reason` texts for all five reasons.

---

### Task 3 [shared]: `ArqConfig`, profile selection, rate selector

**Files:** create `android/core/src/session/{arq_config.rs, profile_select.rs, rate.rs}`;
create `android/core/tests/session_config.rs`; golden fixture `arq_timings.json`.

**Interfaces**
```rust
pub struct ArqTimings { pub frame_s: f64, pub connect_wait_s: f64, pub silence_s: f64, pub ack_wait_s: f64,
                        pub linger_s: f64, pub idle_s: f64, pub pending_s: f64 }
pub struct ArqConfig { connect_attempts: u32 /*6*/, connect_wait_s: Option<f64>, burst_frames: u32 /*8*/,
    ack_wait_s: Option<f64>, silence_s: Option<f64>, max_missed_acks: u32 /*3*/, transfer_timeout_s: f64 /*600*/,
    margin_packets: u32 /*4*/, rx_latency_s: f64 /*3.5*/, rx_latency_single_s: f64 /*2.5*/, turnaround_s: f64 /*1.0*/,
    max_burst_frames: u32 /*48*/, pending_s: f64 /*50*/, linger_s: Option<f64>, idle_s: Option<f64>,
    timeout_airtime_factor: f64 /*2.5*/, timeout_margin_s: f64 /*120*/, timeout_redundancy: f64 /*0.25*/ }
impl ArqConfig { pub fn validate(&self) -> Result<(), String>; pub fn resolved(&self) -> ArqTimings;
                 pub fn transfer_timeout_for(&self, n_bytes: usize, header: &ImageHeader) -> f64 }
// profile_select
pub const DEFAULT_THRESHOLDS: [(&str, f64); 6]; pub const MANUAL_ONLY: [&str; 2];
pub enum Family { A, B }  pub const DEFAULT_FAMILY: Family = Family::B;
pub fn family_name_of(profile: &str) -> Option<Family>; pub fn offer_max_profile_id(f: Family) -> u8;
pub fn offered_family(max_profile_id: u8) -> Family;
pub fn allowed_profiles(max_profile_id: i32) -> Vec<(Family, Vec<&'static Profile>)>;
pub fn choose_profile(snr_db: f64, thresholds: &Thresholds, max_profile_id: i32) -> &'static Profile;
// rate
pub struct RateSelector { .. }  impl RateSelector { pub fn new(start: &str, ladder: &[&str], thr, up_margin_db, down_margin_db, up_confirmations) -> Result<Self,String>;
                                                    pub fn current(&self) -> &'static Profile; pub fn on_feedback(&mut self, snr_db: f64) -> &'static Profile }
pub fn family_of(profile: &str) -> Option<&'static [&'static str]>;
```
Validation errors keep Python's messages (`"{name} must be at least 1"`, `"... must be positive and finite"`).

**Python reference:** `arq_config.py`, `profile_select.py`, `rate.py`.

**Tests**
- Port by name: `tests/session/test_rate.py` (14), `tests/session/test_family_ladder.py` (18),
  `test_arq_sender.py::test_arqconfig_derived_timers`, `::test_arqconfig_frozen_explicit_and_floor`
  (the "frozen" half becomes "fields are read-only after validate" or is dropped as not applicable,
  noted in the report), `::test_choose_profile`, `::test_choose_profile_up_and_down_with_snr_and_custom_thresholds`,
  `test_transfer_timeout.py::test_effective_timeout_small_picture_keeps_the_configured_value`,
  `::test_effective_timeout_large_picture_scales_with_airtime`, `::test_effective_timeout_is_finite_and_never_below_config`.
- Golden (parity): `resolved()` for the default config and three explicit configs equals Python to
  1e-9 (connect 9.61, silence 13.34, ack 21.34, linger 49.90, idle 88.70 s with the dense frame);
  `transfer_timeout_for` for a grid of sizes x profiles equals Python to 1e-9; `choose_profile` for an
  SNR grid -10..30 dB step 0.5 x every `max_profile_id` 0..6 and 200 equals Python.
- Safety: `transfer_timeout_must_be_finite_and_positive` (NaN, inf, 0 rejected) - the one overall
  bound must always exist (safety rule S2).

---

### Task 4 [shared]: `ArqSender`

**Files:** create `android/core/src/session/arq_sender.rs`; `android/core/tests/arq_sender.rs`;
golden traces `tests/golden/data/arq_trace_sender_*.json` (generator in `make_golden.py`, see Task 6
for the trace format; Task 4 adds the sender scenarios).

**Interfaces**
```rust
pub enum SenderState { Connecting, Sending, WaitAck, Done, Failed }
pub struct ArqSender { .. }
impl ArqSender {
    pub fn new(my_call: &str, their_call: &str, session_id: u8, image_webp: Vec<u8>, header: ImageHeader,
               cfg: ArqConfig, family: Family) -> Result<Self, String>;
    pub fn start(&mut self) -> Vec<Action>;
    pub fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action>;
    pub fn on_timer(&mut self, name: &str) -> Vec<Action>;            // "transfer" | "connect" | "ack"
    pub fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action>;
    pub fn abort(&mut self) -> Vec<Action>;
    pub fn state(&self) -> SenderState; pub fn state_str(&self) -> &'static str; pub fn peer(&self) -> &str;
    pub fn session_id(&self) -> u8; pub fn pending_tx_id(&self) -> Option<u32>; pub fn is_terminal(&self) -> bool;
    pub fn profile(&self) -> Option<&'static Profile>; pub fn header(&self) -> ImageHeader;
    pub fn transfer_timeout_s(&self) -> f64; pub fn attempt(&self) -> u32; pub fn missed_acks(&self) -> u32;
    pub fn packets_sent(&self) -> usize; pub fn failure_reason(&self) -> Option<&str>;
}
```
Every input returns `Vec<Action>` and never panics on received input (Python's `try/except` becomes
"no `unwrap` on received data"; a `catch_unwind` in the engine is the backstop, as phase 1).
Notify texts are byte-identical to Python (the UI and the logs show them).

**Python reference:** `hf_dsstv/session/arq_sender.py` (module docstring = state diagram and burst
layout, Rulings R7, R14, R18, R20).

**Tests:** port `tests/session/test_arq_sender.py` by name (41 minus the 4 config/profile tests done in
Task 3 = 37), e.g. `test_start_sends_busy_checked_connect_and_transfer_timer`,
`test_no_answer_six_connects_then_failed`, `test_connect_timer_only_after_tx_done`,
`test_happy_path_standard`, `test_small_deficit_burst_size`, `test_robust_over_is_extra_control_frame`,
`test_header_repeated_when_receiver_has_none`, `test_two_polls_then_lost_contact`,
`test_transfer_timeout_while_sending`, `test_abort_before_accept_sends_nothing`,
`test_abort_after_accept_sends_disconnect`, `test_pool_exhausted_fails_cleanly`,
`test_accept_while_connect_pending_is_held_until_that_connect_finishes`,
`test_held_accept_then_abort_or_timeout_tells_the_peer`, `test_stale_tx_done_for_superseded_transmit_is_ignored`,
`test_bursts_decode_in_transfer_receiver`, `test_dynamic_rate_follows_changing_snr_inside_fast_family`,
`test_dynamic_rate_never_leaves_robust_family_either`, `test_input_never_raises`; plus
`test_transfer_timeout.py::test_sender_extends_transfer_timer_on_accept`,
`::test_sender_small_picture_keeps_its_timer`, `::test_sender_held_accept_extends_once`.
Parity: sender golden traces (Task 6 format) replay action-for-action.
New safety tests: `accept_from_another_call_or_session_is_ignored` (S5),
`every_transmit_is_addressed_to_the_peer` (S5: every control message the sender emits has
`to_call == their_call`), `every_failure_path_cancels_every_timer` (S2).

---

### Task 5 [shared]: `ArqReceiver` and in-memory sender <-> receiver interop

**Files:** create `android/core/src/session/arq_receiver.rs`; `android/core/tests/arq_receiver.rs`;
`android/core/tests/arq_interop.rs`; receiver golden traces.

**Interfaces**
```rust
pub enum ReceiverState { PendingUser, Accepting, Receiving, Complete, Done, Failed }
impl ArqReceiver {
    pub fn new(my_call: &str, connect: &Connect, connect_snr_db: f64, auto_accept: bool, cfg: ArqConfig) -> Result<Self, String>;
    pub fn start(&mut self) -> Vec<Action>; pub fn accept(&mut self) -> Vec<Action>; pub fn decline(&mut self) -> Vec<Action>;
    pub fn abort(&mut self) -> Vec<Action>; pub fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action>;
    pub fn on_timer(&mut self, name: &str) -> Vec<Action>;   // "pending" | "idle" | "silence" | "linger" | "transfer"
    pub fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action>;
    pub fn on_data_frame(&mut self, frame: &DecodedFrame) -> Vec<Action>;
    pub fn image(&self) -> Option<&[u8]>; pub fn header(&self) -> Option<ImageHeader>; pub fn peer(&self) -> &str;
    pub fn profile(&self) -> &'static Profile; pub fn received(&self) -> usize; pub fn needed(&self) -> usize;
    pub fn transfer_bound_s(&self) -> f64; /* + state, session_id, pending_tx_id, is_terminal, failure_reason */
}
```

**Python reference:** `hf_dsstv/session/arq_receiver.py` (docstring: states, half-duplex rules, the
"Accept still on air" exceptions, the "completion while a plain Ack is on air" exception).

**Tests:** port `tests/session/test_arq_receiver.py` by name (48), incl. the 11 interop cases
(`test_interop_clean_transfer`, `_first_ack_lost`, `_final_ack_lost`, `_first_accept_lost`,
`_every_over_marker_lost_uses_silence`, `test_two_consecutive_lost_frames_mid_burst_do_not_key_over_sender`,
`_final_disconnect_lost_receiver_lingers_to_done`, `_ask_mode_operator_accepts_late`,
`_ask_mode_operator_never_answers`, `_random_loss_invariants`, `_random_loss_mostly_delivers`) in
`arq_interop.rs` with a small in-memory "air" (Python's test harness: frames passed as `DecodedFrame`
with chosen losses, a fake clock driving timers). Plus `test_transfer_timeout.py::test_receiver_extends_hard_bound_from_header`,
`::test_receiver_small_picture_keeps_its_bound`. Random-loss cases use a seeded ChaCha RNG; the
invariants (never two overs at once, picture equal or failure reported, all timers cancelled at the
end) are asserted, not Python's exact random sequence.
New safety tests: `pending_call_expiry_transmits_nothing` (S5), `decline_sends_exactly_one_declined_then_nothing`
(S5), `messages_from_other_calls_or_sessions_never_answered` (S5), `idle_or_transfer_expiry_in_every_state_is_terminal` (S2).

---

### Task 6 [shared]: parity with Python (traces and the `core-py` swap)

**Files:** `android/core/tests/golden/make_golden.py` (trace generator); `android/core/tests/arq_parity.rs`;
`android/core-py/src/lib.rs` (expose `ArqSender`, `ArqReceiver`, `control.to_packet/from_packet`);
`android/core-py/hfcore_swap.py` (patch `hf_dsstv.session.arq_sender.ArqSender`,
`arq_receiver.ArqReceiver`, `link.control.to_packet/from_packet`, with wrappers returning Python
`Action` dataclasses); `android/core-py/README.md` (new swapped names).

**Trace format** (one JSON per scenario): the constructor arguments, then a list of inputs
(`start`, `tx_done{id}`, `timer{name}`, `control{hex packet, snr}`, `data{profile, class, payload hex[], snr}`,
`accept`, `decline`, `abort`) each with the exact action list Python returned (`transmit{tx_id, cw_id,
busy, frames[{profile, class, packets hex[]}]}`, `set_timer{name, delay}`, `cancel_timer{name}`,
`notify{kind, fields}`). Scenarios: the Python unit-test scenarios that do not inspect private state,
plus 20 seeded random-loss sessions recorded from Python's own sender <-> receiver interop harness.
Comparison: exact for bytes, names, texts and ids; 1e-9 for delays.

**Tests**
- `arq_parity.rs`: every trace replays identically through the Rust sessions (runs without Python:
  the traces are committed).
- `core-py` swap: `pytest -p hfcore_swap tests/session tests/link/test_control.py` passes with the Rust
  sessions swapped in (the plugin counts Rust calls; zero fallbacks for sessions). Tests that read
  private Python attributes (`_pending_kind` etc.) are listed as known differences in the core-py README,
  as Task 10b did for the modem.
- **Mixed loopback (Rust <-> Python interop):** a new swap mode swaps the sessions of ONE station only,
  so `tests/station/test_loopback.py::test_small_connected_transfer_end_to_end`, `test_lost_accept_retry`,
  `test_lost_final_ack_still_ends` and `test_ask_mode_accept` run with Python caller + Rust callee and
  Rust caller + Python callee.

---

### Task 7 [desktop]: engine wiring (connect, incoming calls, routing)

**Files:** `desktop/station/src/session.rs`, create `desktop/station/src/arq.rs`, `engine.rs`, `lib.rs`;
`desktop/station/tests/engine.rs`.

**Interfaces**
```rust
pub trait Session: Send {
    // unchanged: start, on_tx_done, abort, on_timer, state, peer, is_terminal, pending_tx_id
    fn on_control(&mut self, msg: &ControlMessage, snr_db: f64) -> Vec<Action>;   // was &[u8]
    fn on_data_frame(&mut self, _frame: &DecodedFrame) -> Vec<Action> { Vec::new() }
    fn session_id(&self) -> Option<u8> { None }
    fn accept(&mut self) -> Vec<Action> { Vec::new() }
    fn decline(&mut self) -> Vec<Action> { Vec::new() }
    fn received_picture(&self) -> Option<(ImageHeader, &[u8])> { None }
}
pub trait SessionFactory: Send { fn on_connect(&mut self, msg: &Connect, snr_db: f64) -> Result<Option<Box<dyn Session>>, String>; }
pub struct ArqFactory { pub my_call: String, pub auto_accept: bool, pub cfg: ArqConfig }   // arq.rs
impl Station {
    pub fn connect(&mut self, callsign: &str, image: &Path, preset: SizePreset, quality: u8, family: Family) -> Result<(), String>;
    pub fn accept_incoming(&mut self); pub fn decline_incoming(&mut self);   // decline also covers the own-callsign hold, as Python
    pub fn last_tx_messages(&self) -> Vec<ControlMessage>;
}
```
Engine changes (Python `engine.py` is the reference for each): delete the private `Control` /
`parse_control` and use `hfcore::link::control::from_packet`; `route` sends picture packets whose
transfer id equals the active receiver's session id to `on_data_frame` first, other picture packets to
the broadcast receiver, then every control message (`_route`); `connect` refuses own callsign,
requires idle and callsign, draws the session id from the engine RNG, builds the WebP with the
existing `prepare_image`/`compress_webp`; `TxStarted.kind` uses the message kind (`_kind`);
`ArqFactory` replaces `IgnoreConnects` in `Station::new` callers (`hfdesk`, `hftools`); its `Err` is
logged as "ignored a CONNECT: ..." (Python `_incoming`). `auto_accept` comes from `StationConfig`
(already parsed). A settings change of `auto_accept` applies to the next call.

**Tests:** un-skip by name in `tests/engine.rs`: `test_ask_mode_accept_and_decline`,
`test_connected_transfer_between_two_stations`, `test_mixed_data_and_over_frame_routes_data_first`;
complete the ARQ halves of `abort_mid_burst_unkeys_at_once_and_sends_disconnect` (the Disconnect),
`one_session_at_a_time` (connect to own call), `busy_channel_holds_connect_until_overridden`
(the `attempt` counter and Connect contents), `ptt_lead_play_tail_order` (the "connect" timer).
Existing stub-session tests keep working (stubs get the default methods). New safety tests listed
in section 6 (S1, S3, S5 engine rows).

---

### Task 8 [desktop]: received picture, events, RX while connected

**Files:** `desktop/station/src/engine.rs`, `events.rs` (no new variants expected; `TxProgress` and
`IncomingConnect` exist), `desktop/station/tests/engine.rs`.

**Behaviour (Python reference: `_check_rx_outputs`, `_finish_receiver`, `_save`, `_notify`):**
save the callee's picture as soon as the session reports it (`received_picture()`), retry on the next
frame/message if saving fails, last chance when the session ends (then `RxImage` with `path: None`);
track SNR/offset stats for the session's frames; remember `(peer, sid)` and the sid for `RECENT_S`
when a receive session ends; sender `Progress` -> `TxProgress { to, received, needed }`; receiver
`Progress` -> `RxProgress`; every `StateChanged` -> `SessionUpdate` (already). While a session runs,
broadcast frames from other stations are still decoded and saved (Python behaviour; Q3); CONNECTs
from others are ignored silently (R32).

**Tests:** un-skip `test_save_failure_is_reported_and_retried`; new
`broadcast_from_a_third_station_is_saved_during_a_session`, `second_caller_is_not_answered_during_a_session`,
`late_frames_of_a_finished_session_are_not_a_new_call` (recent memory), `tx_progress_reports_each_ack`.

---

### Task 9 [desktop]: two-station connected loopback

**Files:** `desktop/station/src/loopback.rs`, `desktop/station/tests/loopback.rs`.

**Interfaces:** `LoopbackOptions` gains `mode: LoopbackMode { Broadcast, Connect }`, `ask: bool`
(the callee's operator accepts after `ask_delay_s`), `deaf_callee: bool`, `family: Family`,
`drop: Option<Box<dyn FnMut(&OverRecord) -> bool>>` (Python's drop hook: index, call, messages);
`OverRecord` gains `messages: Vec<ControlMessage>`, `dropped: bool`; `LoopbackResult.transfer_timeout_s`
is set from the sender in connect mode. The default mode stays `Broadcast` until Task 10 flips the CLI.

**Python reference:** `hf_dsstv/station/loopback.py`.

**Tests:** un-skip by name the 19 Python cases from the Task 10 report:
`test_small_connected_transfer_end_to_end`, `test_saved_over_is_as_played_with_silence` (connected),
`test_drop_hook_sees_global_index_call_and_messages`, `test_lost_accept_retry`, `test_lost_first_ack`,
`test_lost_final_ack_still_ends`, `test_lost_data_over`, `test_no_callee_fails_cleanly`,
`test_ask_mode_accept`, `test_connected_transfer_good_channel`, `test_moderate_channel_completes`,
`test_lost_final_ack_5kb`, `test_moderate_seed9_robust_completes_with_margin`,
`test_robust_7kb_not_cut_off_by_timeout`, `test_cw_id_on_both_stations_never_collides`,
`test_frame_before_a_cw_id_decodes`, `test_slow_caller_cw_id_never_collides`
(`test_cli_loopback` and `test_cli_loopback_failure_exit_code` go to Task 10).
New: `connected_loopback_never_has_two_stations_keyed` (`count_collisions == 0` on every case: S3),
`ptt_is_off_between_every_over` (rig PTT log alternates on/off, every on interval equals an over: S3),
`every_over_is_addressed_to_the_peer` (all `messages` have `to_call` = the other station: S5),
`declined_call_ends_both_sides` (ask mode, operator declines).
Cross-decode extension (`tests/cross_decode.rs`, needs Python): the saved connected overs of a Rust
loopback decode with Python's `rx` tool to the same control messages and the same WebP.

---

### Task 10 [desktop]: CLI `connect` and `loopback --mode connect`

**Files:** `desktop/cli/src/{lib.rs, cmd_station.rs, live.rs}`, `desktop/cli/tests/{cli.rs, live_loop.rs}`.

**Behaviour:** `hf_dsstv_tool connect CALL PICTURE [--preset --quality --family A|B]` with the
Python tool's arguments and exit codes (0 delivered, 1 failed); the live loop prints `SessionUpdate`
lines and takes A / D for accept / decline of an incoming call (Python CLI keys); `loopback --mode`
default flips to `connect` (reverses phase-1 Ruling R14), `--ask` and `--deaf-callee` become real.
Remove `NO_CONNECTED_MODE`.

**Tests:** un-skip `test_cli_loopback`, `test_cli_loopback_failure_exit_code`; new
`connect_to_own_callsign_exits_1`, `connect_requires_callsign`, `live_connect_over_memory_audio_delivers`
(live_loop harness, two CLI stations on `MemoryAudio`).

---

### Task 11 [desktop]: `hfdesk` UI

**Files:** `desktop/app/src/worker.rs`, `ui/send.rs`, `ui/receive.rs`, `ui/top_bar.rs`, `ui/status.rs`,
`ui/settings.rs`, `uistate.rs`, `desktop/app/tests/worker.rs`.

**Behaviour**
- Send tab: enable "Connected call to" with a callsign field (normalised as typed, own call refused)
  and the family choice (A robust / B fast, default B); Send starts `Station::connect`; the preview
  shows the estimated airtime at the expected profile and the transfer timeout.
- Receive tab: the incoming-call box becomes live: "<CALL> wants to send you a picture", Accept /
  Decline, the remaining `pending` time counting down; it disappears on any state change.
- **Connection state always visible** (S4): while a session is active, the top bar shows a coloured
  chip "Calling ZL1ABC (2/6)" / "Sending to ZL1ABC, FAST, 120/300" / "Waiting for ZL1ABC" /
  "Receiving from ZL1ABC" / "Delivered" / "Failed: lost contact with ZL1ABC", and Abort is always
  reachable (also from the Receive tab). The chip stays for 10 s after the session ends.
- Settings: auto-accept enabled (was shown disabled).
- Worker commands `Connect { call, path, preset, quality, family }`, `AcceptIncoming`, `DeclineIncoming`.

**Tests:** worker tests `connect_command_starts_a_sender_session`, `accept_and_decline_commands_reach_the_station`,
`abort_during_session_unkeys`; UI state tests `connection_chip_shown_for_every_session_state` (S4),
`incoming_call_box_only_in_pending_state`, `connected_call_needs_a_valid_peer_callsign`.

---

### Task 12 [shared]: busy detector and CW ID into `hfcore`

**Files:** move `desktop/station/src/{busy.rs, cwid.rs}` to `android/core/src/station/`
(new `station/mod.rs`); `hfstation` re-exports them; `desktop/station/tests/{busy.rs, cwid.rs}` keep
running through the re-exports.

**Why:** a CONNECT must wait for a clear channel (`needs_busy_check`, Ruling R15) and every final
over ends with a CW ID (R14). Android has neither today.

**Tests:** existing goldens unchanged and green; `hfcore` builds with `--features jni` and without.

---

### Task 13 [shared]: `ArqDriver` (sans-IO session runner for Android)

The phone has no station engine. `ArqDriver` does what `hf_dsstv/station/engine.py` does for one
session, minus the rig and the file store, with the clock passed in and no PTT access at all.

**Files:** create `android/core/src/session/driver.rs`; `android/core/tests/arq_driver.rs`.

**Interfaces**
```rust
pub enum DriverCommand {
    /// Key (through the host's TransmitController), play `pcm` (mono i16 at `rate`), un-key, then call
    /// `on_played(over_id)`. A new Play supersedes the previous one: the host stops it first.
    Play { over_id: u64, pcm: Vec<i16>, rate: u32, kind: &'static str },
    /// Stop the current over at once and un-key (abort, session gave up, watchdog).
    StopTx,
    Event(SessionEvent), Incoming { from: String }, Log(String),
    /// The session ended and its picture (callee) is ready to save.
    Received { header: ImageHeader, webp: Vec<u8> },
}
pub struct DriverConfig { pub my_call: String, pub auto_accept: bool, pub cw_id: bool, pub cw_wpm: u32,
                          pub tx_level: f64, pub center_hz: f64, pub rate: u32, pub arq: ArqConfig }
impl ArqDriver {
    pub fn new(cfg: DriverConfig) -> Self;
    pub fn connect(&mut self, their_call: &str, webp: Vec<u8>, width: u16, height: u16, family: Family, now_s: f64) -> Result<(), String>;
    pub fn on_frames(&mut self, frames: &[DecodedFrame], now_s: f64);      // control + data routing as engine._route
    pub fn on_rx_audio(&mut self, x: &[f64]);                              // feeds the BusyDetector (zeros while keyed)
    pub fn on_played(&mut self, over_id: u64, now_s: f64);
    pub fn accept(&mut self, now_s: f64); pub fn decline(&mut self, now_s: f64); pub fn abort(&mut self, now_s: f64);
    pub fn poll(&mut self, now_s: f64) -> Vec<DriverCommand>;              // timers, busy wait, CW wait, watchdog
    pub fn state(&self) -> Option<(String /*role*/, String /*state*/, String /*peer*/)>;
}
```
Rules (each from the engine docstring): one over at a time; supersede; stale `on_played` ignored; a
held over is dropped when its tx id is no longer pending; CONNECT held while busy (with the busy
warning and a one-over override); CW-only over waits out the peer's CW ID; incoming CONNECT only when
idle and addressed to `my_call`, recent `(peer, sid)` memory; terminal session closed once its last
over has played. **Watchdog (new, S2/S3):** if a session is still active `transfer_bound + linger + 60 s`
after it started, the driver emits `StopTx`, aborts the session with its actions' Transmits dropped,
logs it and goes idle. A `Play` whose `on_played` does not arrive within its duration + `PLAY_SLACK_S`
gets `StopTx` and ends the session locally (engine rule).

**Tests:** two drivers over an in-memory air with a fake clock: clean transfer, lost Accept, lost
final Ack, ask mode accept/decline, no callee; supersede and stale `on_played`; busy hold;
`watchdog_stops_a_session_that_never_ends` (stub session that never goes terminal: S2/S3);
`play_without_on_played_is_stopped_after_slack` (S3); `driver_never_emits_play_for_an_unknown_peer` (S5);
**conformance**: the Task 7 engine tests that do not involve the rig or the store, rewritten as
scripted traces and run against both `Station` (desktop) and `ArqDriver` with the same expected
command sequence.

---

### Task 14 [shared/android boundary]: JNI for the driver

**Files:** `android/core/src/jni.rs`, `api.rs` (Receiver frame hand-off),
`android/core/tests/{jni_panic.rs, api.rs}`, `android/app/src/main/java/com/hfdsstv/app/HfCore.kt`,
`android/app/src/test/java/com/hfdsstv/app/HfCoreJsonTest.kt`.

**Interfaces (JNI, all behind `guard`/`catch_unwind`, handles like the rx handles):**
`arqNew(configJson): Long`, `arqConnect(h, call, webp, w, h, family, nowMs)`,
`arqOnRx(h, rxHandle, nowMs)` (moves the frames the existing `Receiver` decoded into the driver inside
Rust, so audio is decoded once and nothing is copied through Kotlin), `arqOnPlayed(h, overId, nowMs)`,
`arqAccept/arqDecline/arqAbort(h, nowMs)`, `arqPoll(h, nowMs): String` (JSON commands; PCM returned by
`arqTakePcm(h, overId): ShortArray`), `arqState(h): String`, `arqFree(h)`.
`api::Receiver` gains an opt-in `keep_frames` so it keeps the decoded frames until taken.

**Tests:** `jni_panic.rs` gains `arq_calls_with_freed_or_bad_handles_never_panic`; `api.rs`
`receiver_hands_frames_to_the_driver_once`; Kotlin `ArqCommandJsonTest` parses every command kind.

---

### Task 15 [android]: `ConnectedController` (bridge, half-duplex, PTT)

**Files:** create `android/app/src/main/java/com/hfdsstv/app/radio/ConnectedController.kt`;
`AppState.kt`, `radio/ReceiveController.kt` (frame hand-off hook), `radio/TransmitController.kt`
(supersede/stop API if missing), `store/PictureStore.kt` (save a connected picture),
`store/Settings.kt` (auto-accept, CW ID, CW WPM, family);
tests `android/app/src/test/java/com/hfdsstv/app/radio/ConnectedControllerTest.kt`.

**Behaviour:** one driver thread polls `arqPoll` every 20..50 ms with `SystemClock.elapsedRealtime`;
RX keeps listening during the session and pauses only while an over plays (+ tail discard), then
resumes by itself; `Play` -> `TransmitController.transmit(pcm, rate)` (the only path that keys PTT:
mode check, `PttCrashGuard`, release in `finally`), then `arqOnPlayed`; `StopTx` -> `tx.abort()`;
`Received` -> `PictureStore`; USB detach, `onStop` (Q6) and the crash guard abort the session and
un-key. The controller holds no `Ptt` reference.

**Tests (fakes for core, PTT, audio, clock):** `pttOnlyThroughTransmitController` (S1),
`modeProblemBlocksConnectedOver` (S1), `driverExceptionReleasesPttAndEndsSession` (S3),
`usbDetachDuringSessionAbortsAndUnkeys` (S3), `appStopAbortsSessionWithDisconnect` (S3, Q6),
`rxResumesAfterEachOver`, `stopTxCutsPlayingOver`, `receivedPictureIsSaved`,
`watchdogStopTxIsObeyed` (S2).

---

### Task 16 [android]: Android UI

**Files:** `ui/SendScreen.kt`, `ui/ReceiveScreen.kt`, `ui/StatusBar.kt`, `ui/SettingsScreen.kt`,
`AppState.kt`, `MainActivity.kt`; tests in `app/src/test/.../ui/`.

**Behaviour:** Send: "Broadcast" / "Connected call to [callsign]" with family; Receive: incoming-call
dialog with Accept / Decline and a countdown (ask mode); **StatusBar: a connection chip whenever a
session is active** (same texts as the desktop chip: the `SessionUpdate` detail), with Abort; Settings:
auto-accept (default per Q4), CW ID on/off and WPM, default family. Listening is started automatically
when a connected call is placed (the caller must hear the Accept).

**Tests:** `connectionChipShownForEveryState` (S4), `incomingDialogOnlyWhilePending`,
`connectedCallRequiresValidCallsign`, `abortVisibleDuringSession`.

---

### Task 17 [both]: cross-platform interop, then on air

**Files:** `desktop/station/tests/android_interop.rs` (new), docs: an on-air checklist appended to
this plan's ledger.

**Tests**
- `station_caller_driver_callee` and `driver_caller_station_callee`: a desktop `Station` and an
  `ArqDriver` (the exact Android Rust path) through the channel simulator (`sim::simulate`), good and
  moderate channels, lost Accept / lost final Ack variants. Proves desktop <-> Android interop
  without a phone.
- Python <-> driver: the Task 6 mixed loopback with the driver as one side (via `core-py`).
- Virtual Audio Cable test on the laptop (no radio; memory note): desktop app <-> desktop app and
  desktop app <-> Python app, connected mode, both roles.
- **On air (owner, asks before keying):** PC (IC-7300) <-> phone (PMR-171 or Digirig) on two nearby
  radios with the fast mode (memory note "local radio tests"): both roles, ask and auto-accept,
  abort mid-transfer, walk-away (no answer) case.

**Status (simulated, this checkout):** `desktop/station/tests/android_interop.rs` has six passing
tests: station caller to driver callee and driver caller to station callee, on the clean (awgn 25 dB),
good (20 dB) and moderate (20 dB) channels. Not done: the lost-Accept and lost-final-Ack variants (need
frame drop hooks on the streaming harness); the Python `core-py` mixed loopback (needs a built
`hfcore_py` and the Python station); the Virtual Audio Cable tests (need the laptop's audio setup).

**On-air checklist (owner runs; keying needs the owner's explicit go-ahead):**
1. Both radios on the same band and frequency, on a digital segment; confirm the PMR-171 / Digirig
   connection on each side before any over.
2. Desktop calls the phone: auto-accept on, then ask mode. Picture arrives intact (CW ID heard after each over).
3. Phone calls the desktop: ask mode, accept on the phone; then decline once and confirm the caller gets one DECLINED and stops.
4. Abort mid-transfer on each side; PTT must drop at once and the other side must report lost contact.
5. Walk-away: call a station that is off; the caller fails after its attempts and un-keys.
6. Record for each run: profile, SNR seen, number of overs, and any stuck PTT.

---

## 6. Safety rules and the tests that hold them

| # | Rule | Where it is enforced | Tests |
|---|---|---|---|
| S1 | The radio is keyed only through the station's guards. Sessions never key; they return `Transmit`. Desktop: every over goes through the engine's held-over path (segment guard, mode check, busy hold for CONNECT, rig key with lead/tail). Android: only `TransmitController.transmit` keys (mode check, crash guard). | `hfstation::engine::service_tx`; `ConnectedController` has no `Ptt` | desktop: `connect_outside_segment_is_blocked_and_session_ends`, `ack_outside_segment_is_blocked_and_session_ends`, `busy_channel_holds_connect_until_overridden` (ARQ half, Task 7), `wrong_mode_blocks_connected_over`; Android: `pttOnlyThroughTransmitController`, `modeProblemBlocksConnectedOver` |
| S2 | A session timeout always un-keys. Every session has a finite hard bound (sender "transfer", receiver "transfer" = timeout + linger); expiry is terminal in every state, cancels every timer and sends at most one final over. | `ArqConfig::validate`; sessions; engine play deadline; driver watchdog | `transfer_timeout_must_be_finite_and_positive` (T3), `test_transfer_timeout_while_sending`, `test_transfer_bound`, `every_failure_path_cancels_every_timer`, `idle_or_transfer_expiry_in_every_state_is_terminal`, engine `held_connect_dropped_when_session_times_out` (ARQ variant), `transfer_timeout_mid_burst_unkeys_after_disconnect` (T7), `watchdog_stops_a_session_that_never_ends` (T13), `watchdogStopTxIsObeyed` (T15) |
| S3 | A stuck session cannot leave PTT on. PTT is held per over, never per session: keyed only while an over plays (plus lead/tail, play deadline + `PLAY_SLACK_S`), un-keyed while waiting for the peer. Panics and exceptions in a session un-key and drop it. | engine over state machine and R11; driver `StopTx`; `TransmitController` `finally`; `PttCrashGuard` | `session_that_never_ends_never_holds_ptt` (T7: stub session in WAIT state for 1 h of fake time, `keyed()` false outside overs), `panic_in_session_on_timer_unkeys_and_drops_session` (T7), `ptt_is_off_between_every_over`, `connected_loopback_never_has_two_stations_keyed` (T9), `play_without_on_played_is_stopped_after_slack` (T13), `driverExceptionReleasesPttAndEndsSession`, `usbDetachDuringSessionAbortsAndUnkeys`, `appStopAbortsSessionWithDisconnect` (T15), existing `rig_stops_answering_mid_over`, `exception_inside_poll_releases_ptt` |
| S4 | The connection state is visible to the operator: every session state change reaches the UI, the state is shown for as long as a session exists, and Abort is reachable from it. | `SessionUpdate` events; desktop chip; Android chip | engine `every_session_state_change_emits_session_update` (T7), `connection_chip_shown_for_every_session_state` (T11), `connectionChipShownForEveryState`, `abortVisibleDuringSession` (T16) |
| S5 | A rejected or unknown peer is never transmitted to. A CONNECT not addressed to my call, from my own call, from a second caller during a session, or repeated within `RECENT_S` of a finished session is never answered; messages with another session id or call are ignored; a declined caller gets exactly one Disconnect(DECLINED) and nothing after; a pending call that expires gets nothing; every control message we send is addressed to the session's peer. | sessions' `_for_us`; engine `route_control` + recent memory; driver | existing `connect_to_another_call_is_ignored`, `own_callsign_messages_are_ignored`, `one_session_at_a_time`; `test_connect_from_other_caller_or_session_is_ignored`, `accept_from_another_call_or_session_is_ignored` (T4), `pending_call_expiry_transmits_nothing`, `decline_sends_exactly_one_declined_then_nothing` (T5), `second_caller_is_not_answered_during_a_session`, `late_frames_of_a_finished_session_are_not_a_new_call` (T8), `every_over_is_addressed_to_the_peer` (T9), `driver_never_emits_play_for_an_unknown_peer` (T13) |

Also kept from phase 1 and re-run in connected mode: CW ID on every final over (R14:
`test_cw_id_on_both_stations_never_collides`), no transmit into a busy channel for a CONNECT (R15).

---

## 7. Open questions for the owner (with recommended answers)

| # | Question | Recommendation |
|---|---|---|
| Q1 | Keep the Python-compatible wire format, or change it? | **Keep it, unchanged.** It is measured, tested and on-air compatible with the Python app; changing it breaks the spec's non-goal and every parity test. If a change is ever needed, add new packet types (9+) rather than altering 3..8. |
| Q2 | Must Android and desktop interoperate in connected mode? | **Yes, required.** It comes almost free from the shared `hfcore` sessions; Task 17 proves it in simulation before air. |
| Q3 | RX while connected: should broadcasts from other stations still be decoded and saved during a session, and what about other callers? | **Keep Python's behaviour:** broadcasts are still decoded and saved; other CONNECTs are ignored silently (no busy reply, R32); no prompt for them. |
| Q4 | Auto-accept default? (Python: on.) | **Desktop: keep the setting as stored (default on, as Python).** **Android: default off (ask)**, since the phone is hand-held with the operator present; easy to turn on. |
| Q5 | On Decline, send a DECLINED Disconnect (Python) or stay silent? | **Send it (Python behaviour).** One short over stops the caller from calling 6 times (about 83 s of air). After it the caller is ignored for `RECENT_S`. |
| Q6 | Android during a session when the app leaves the foreground or the screen turns off? | **Abort with a Disconnect and un-key** (safe, simple). A foreground service for background sessions can come later if wanted. |
| Q7 | Android has no band-plan (segment) guard today. Add one for connected mode? | **Not in this plan** (same as Android broadcast today; Digirig has no frequency readout). Revisit as a separate task for both modes, using the PMR-171 frequency. |
| Q8 | Allow-list / block-list of callsigns? | **No for now.** Ask mode covers it; S5 already guarantees no reply to anyone not addressed to us. |
| Q9 | Order of work: desktop first or both at once? | **Desktop first (T1..T11), then Android (T12..T16), then T17.** The PC has the antenna; the desktop gives the Python interop loopback early. Android starts once T6 is green. |
| Q10 | Profile family offered by default, and the manual-only profiles (PSK8, QAM32)? | **Keep family B (fast) as default and PSK8/QAM32 manual-only**, as measured; the operator can pick family A for a weak path. |

---

## 8. Sizing

**17 tasks:** 9 shared (T1..T6, T12..T14), 5 desktop (T7..T11), 2 Android (T15, T16), 1 both (T17).

| Size | Tasks |
|---|---|
| Small | T1 control, T2 primitives move, T10 CLI, T12 busy+cwid move |
| Medium | T3 config/profile/rate, T4 sender, T6 parity, T8 rx save/events, T9 loopback, T11 desktop UI, T14 JNI, T16 Android UI, T17 interop |
| Large | T5 receiver, T7 engine wiring, T13 ArqDriver, T15 Android bridge |

**The three hardest**
1. **T13 `ArqDriver`**: new safety-critical code without a one-to-one Python file; it must reproduce
   the engine's over sequencing (supersede, stale completions, busy and CW waits, held-over drop)
   and add the watchdog, and must stay equal to the desktop engine (conformance traces).
2. **T15 Android `ConnectedController`**: threads (RX loop, driver poll, TX thread, main), half-duplex
   RX pause/resume with tail discard, PTT only via `TransmitController`, USB detach and lifecycle
   aborts; hard to test without a radio, so fakes must be thorough.
3. **T5 `ArqReceiver`**: the subtle half-duplex rules (Accept still on air, stale Over, completion
   while a plain Ack is on air, two lost frames mid-burst) and 48 tests including random-loss interop.

T7 (engine wiring) is the fourth: it touches the tested phase-1 engine, so its review must check that
every phase-1 test still passes unchanged.
