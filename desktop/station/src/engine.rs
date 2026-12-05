//! Station engine: runs one sans-IO session at a time over injected ports (port of
//! `hf_dsstv/station/engine.py`; its module docstring is the behavioural contract).
//!
//! The engine is single-threaded and `poll()`-driven. It never sleeps: PTT lead and tail,
//! playback end and session timers are all deadlines against the injected [`Clock`], so tests
//! and the loopback harness can run it with a `ManualClock` and `MemoryAudio`. Each `poll()`:
//!
//! 1. Receive. Reads the audio captured since the last poll. While we transmit, and for
//!    `ptt_tail_ms + 100 ms` after the audio ends, the samples are replaced by zeros of the
//!    same length before they reach the `FrameReceiver` (never skipped: it needs contiguous
//!    sample numbers), and they are not fed to the `BusyDetector` at all. Non-finite input
//!    samples reach the receiver as zeros. Received data never panics out of `poll()`.
//!    Decoded frames are routed:
//!    - picture packets (DATA / headers) feed the broadcast `TransferReceiver` (phase 2 adds
//!      the connected-mode receiver's own data path);
//!    - a CONNECT to my callsign with no session active goes to the [`SessionFactory`],
//!      which may start a receiver session; control packets go to an active sender or
//!      receiver session; anything from my own call is ignored.
//! 2. Timers. Expired session timers are delivered in deadline order.
//! 3. Transmit. At most one over exists. A held over first passes the mode and segment
//!    guards (rig frequency; a `RigError` is a `RigProblem` and the frequency is treated as
//!    unknown; an unverified table only warns) and, if `needs_busy_check`, waits until
//!    `BusyDetector::ready()` and the channel is clear. `override_guards_once()` skips both
//!    for every over of one session. A CW-only over first waits out the peer's CW ID. Then:
//!    PTT on, `ptt_lead_ms` later `audio.play`, playback end, `ptt_tail_ms` later PTT off and
//!    `on_tx_done(tx_id)` for that over's Transmit. If playback has not ended `PLAY_SLACK_S`
//!    after the audio's own length (a stalled output device), the audio is stopped, the
//!    transmitter un-keyed (`RigProblem`) and the session ended locally. A new Transmit from the session
//!    supersedes the current over: a playing one is stopped and un-keyed, a held one dropped.
//! 4. A terminal session whose last over has finished is closed.
//!
//! PTT safety: every rig failure is handled; un-keying uses `release_ptt` (one retry) and,
//! if that fails, is retried on every poll (`RigProblem` once) while nothing is keyed again.
//! The over's own state machine makes no rig calls between key-up and the un-key, and the
//! idle mode check is skipped while transmitting, so a rig that dies mid-over is noticed at
//! the un-key. Other rig calls are not suppressed while keyed or while the un-key is stuck
//! (as in Python): saving a received picture (e.g. an own-callsign band whose hold ends)
//! reads `get_freq` for its sidecar, and the un-key retry calls `ptt(false)`. A panic anywhere inside `poll()` is caught: the audio
//! is stopped, the transmitter un-keyed (always, keyed or not), an over in progress ends its
//! session, and the station stays usable. `close()` and `Drop` stop the audio and un-key.
use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hfcore::api::{SPECTRUM_BINS, SPECTRUM_FFT, SPECTRUM_HOP};
use hfcore::link::callsign;
use hfcore::link::control::{self, Connect, ControlMessage};
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets::{self, PacketType};
use hfcore::modem::frames::{build_frame, frame_seconds, DecodedFrame, FrameReceiver};
use hfcore::modem::params::{profile_by_id, FS};
use hfcore::picture::strips::{strip_header, StripAssembler};
use hfcore::picture::transfer::{striped_base_id, whole_transfer_id, ImageHeader, TransferEvent, TransferReceiver};
use image::RgbImage;
use rustfft::num_complex::Complex64;
use rustfft::{Fft, FftPlanner};

use hfcore::session::arq_config::ArqConfig;
use hfcore::session::profile_select::Family;

use crate::actions::{Action, SessionEvent, Transmit};
use crate::arq;
use crate::broadcast::BroadcastSender;
use crate::busy::BusyDetector;
use crate::config::{effective_rx_dir, Country, StationConfig};
use crate::cwid::{cw_id_audio, cw_id_seconds};
use crate::events::StationEvent;
use crate::picture::{compress_webp, decode_webp, encode_strips, load_image, prepare_image, SizePreset};
use crate::ports::{release_ptt, AudioPort, Clock, Rig, RigError};
use crate::rigmode::{is_sideband_mode, MODE_HINT};
use crate::segments::{check_segment, sideband_of, GuardResult, SegmentTable, NO_READOUT, UNVERIFIED_PREFIX};
use crate::session::{Session, SessionFactory};
use crate::store::{free_stem, picture_stem, save_received_picture, save_strip_picture};

/// How often the rig mode is checked while not transmitting.
pub const MODE_POLL_S: f64 = 5.0;
pub const FREQ_READ_FAILED: &str = "could not read the frequency from the rig";
/// Extra input discarded after the tail.
pub const RX_DISCARD_AFTER_S: f64 = 0.1;
/// Silence between the last frame and the CW ID (0.25 s made the frame fail to decode ~30 %
/// of the time; 1.0 s decodes every time).
pub const CW_GAP_S: f64 = 1.0;
/// A picture received under our own callsign is held this long (the operator may discard it).
pub const OWN_HOLD_S: f64 = 3.0;
/// A CW-only over waits until the peer's CW ID has ended: `CW_GAP_S` plus the peer's
/// "DE <CALL>" at `CW_PEER_WPM` (the slowest speed the config allows) plus a margin, then
/// until the channel reads clear for at most `CW_CLEAR_CAP_S`, else the CW ID is skipped.
pub const CW_PEER_WPM: f64 = 5.0;
pub const CW_REPLY_MARGIN_S: f64 = 1.0;
pub const CW_CLEAR_CAP_S: f64 = 20.0;
/// Peer call not sendable in CW: assume a long ID.
pub const CW_REPLY_FALLBACK_S: f64 = 12.0;
/// An over's playback may run this much longer than its audio before it is treated as a
/// stalled output device (more than the callback latency plus one buffer): the audio is
/// stopped and the transmitter un-keyed.
pub const PLAY_SLACK_S: f64 = 3.0;
/// How long a finished receive session's id is remembered.
pub const RECENT_S: f64 = 120.0;
/// Half the signal bandwidth the segment guard places around the centre (Python default).
pub const SEGMENT_HALF_BW_HZ: f64 = 250.0;
/// Frames of silence before a stalled broadcast transfer is dropped (Python default).
const EXPIRE_FRAMES: u64 = 200;
const MAX_ACTIONS: usize = 10_000;
const EPS: f64 = 1e-9;

const _: () = {
    // The app moves the station to a worker thread.
    const fn assert_send<T: Send>() {}
    assert_send::<Station>();
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Sender,
    Receiver,
    Broadcast,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Sender => "sender",
            Role::Receiver => "receiver",
            Role::Broadcast => "broadcast",
        }
    }
}

/// `x` scaled so its peak magnitude is `level` (zeros stay zeros), as f32.
pub fn scale_to_peak(x: &[f64], level: f64) -> Vec<f32> {
    let peak = x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    let k = if peak > 0.0 { level / peak } else { 1.0 };
    x.iter().map(|v| (v * k) as f32).collect()
}

fn panic_text(p: &(dyn Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

/// Python `repr(float)` for the values a bad readout can hold.
fn float_repr(f: f64) -> String {
    if f.is_nan() {
        "nan".into()
    } else if f.is_infinite() {
        if f < 0.0 { "-inf".into() } else { "inf".into() }
    } else {
        format!("{f:?}")
    }
}

fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// The control messages a transmit carries (Python `_messages`).
fn tx_messages(tx: &Transmit) -> Vec<ControlMessage> {
    let mut out = Vec::new();
    for (_, _, pkts) in &tx.frames {
        for raw in pkts {
            if let Some(pkt) = packets::unpack(raw).filter(|p| !is_picture(p.ptype)) {
                if let Some(msg) = control::from_packet(&pkt) {
                    out.push(msg);
                }
            }
        }
    }
    out
}

fn is_picture(p: PacketType) -> bool {
    matches!(p, PacketType::Data | PacketType::ImageHeader | PacketType::CompactHeader)
}

/// Waterfall rows: the private `Spectrum` of `hfcore::api` (same constants), fed with
/// exactly what the frame receiver gets.
struct Spectrum {
    buf: Vec<f64>,
    rows: Vec<u8>,
    fft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    norm: f64,
}

/// Unread rows kept at most (about 4 minutes).
const MAX_PENDING_ROWS: usize = 2048;

impl Spectrum {
    fn new() -> Self {
        let n = SPECTRUM_FFT;
        let window: Vec<f64> =
            (0..n).map(|i| 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()).collect();
        let norm = 2.0 / window.iter().sum::<f64>();
        Spectrum { buf: Vec::new(), rows: Vec::new(), fft: FftPlanner::new().plan_fft_forward(n), window, norm }
    }

    fn push(&mut self, x: &[f64]) {
        self.buf.extend_from_slice(x);
        let mut off = 0;
        let mut spec = vec![Complex64::new(0.0, 0.0); SPECTRUM_FFT];
        while self.buf.len() - off >= SPECTRUM_FFT {
            for (i, s) in spec.iter_mut().enumerate() {
                *s = Complex64::new(self.buf[off + i] * self.window[i], 0.0);
            }
            self.fft.process(&mut spec);
            let group = SPECTRUM_FFT / 2 / SPECTRUM_BINS;
            for b in 0..SPECTRUM_BINS {
                let m = spec[b * group..(b + 1) * group].iter().map(|c| c.norm()).fold(0.0, f64::max) * self.norm;
                let db = 20.0 * m.max(1e-10).log10();
                self.rows.push((((db + 100.0) / 100.0).clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            off += SPECTRUM_HOP;
        }
        self.buf.drain(..off);
        let cap = MAX_PENDING_ROWS * SPECTRUM_BINS;
        if self.rows.len() > cap {
            let cut = self.rows.len() - cap;
            self.rows.drain(..cut);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverState {
    Held,
    Lead,
    Playing,
    Tail,
}

struct Over {
    /// The session generation this over belongs to.
    gen: u64,
    tx: Transmit,
    kind: String,
    state: OverState,
    audio: Vec<f32>,
    /// `audio` was built (once, when the guards first let the over go).
    audio_built: bool,
    deadline: f64,
    segment_checked: bool,
    /// waited at least one poll at the busy guard
    held: bool,
    said_listening: bool,
    said_busy: bool,
    said_warned: bool,
    /// clock time before which the over is not keyed
    not_before: f64,
    play_t0: f64,
    play_len: f64,
}

/// (from, width, height, strip_count, base transfer id): one own-callsign picture.
type OwnKey = (String, u16, u16, u8, u8);

struct HeldPicture {
    at: f64,
    header: ImageHeader,
    webp: Vec<u8>,
    tid: u8,
}

type Stats = (Vec<f64>, Vec<f64>);

pub struct Station {
    cfg: StationConfig,
    rx_dir: PathBuf,
    audio: Box<dyn AudioPort>,
    rig: Box<dyn Rig>,
    clock: Box<dyn Clock + Send>,
    segments: SegmentTable,
    factory: Box<dyn SessionFactory>,
    my_call: String,
    frx: FrameReceiver,
    busy: BusyDetector,
    spectrum: Spectrum,
    bcast_rx: TransferReceiver,
    bcast_calls: HashMap<u8, String>,
    bcast_stats: HashMap<u8, Stats>,
    bcast_progress: HashMap<u8, usize>,
    strips: StripAssembler,
    strip_stems: HashMap<(String, u8), String>,
    events: Vec<StationEvent>,
    session: Option<Box<dyn Session>>,
    role: Option<Role>,
    session_gen: u64,
    /// session id of the CONNECT that started the active receiver session
    receiver_sid: Option<u8>,
    /// running timers: name -> deadline, in the order first set
    timers: Vec<(String, f64)>,
    over: Option<Over>,
    keyed: bool,
    ptt_stuck: bool,
    /// The sound card's failure was reported (once per failure).
    audio_failed_said: bool,
    mode_next_check: f64,
    mode_warned: Option<String>,
    audio_end: f64,
    /// [start, end or None while keyed]
    mute: Vec<(f64, Option<f64>)>,
    override_session: Option<u64>,
    override_next: bool,
    busy_override: bool,
    busy_skip_once: bool,
    ignore_bandplan: bool,
    recent: HashMap<(String, u8), f64>,
    recent_tids: HashMap<u8, f64>,
    own_hold: Vec<HeldPicture>,
    own_prompt_key: Option<OwnKey>,
    own_discarded: HashSet<OwnKey>,
    /// xorshift state for session ids (Python `self._rng`)
    rng: u64,
    /// ARQ config for the sessions this station starts (Python `arq_cfg`)
    arq_cfg: ArqConfig,
    /// control messages of the last over started (Python `last_tx_messages`)
    last_tx_msgs: Vec<ControlMessage>,
    /// SNR and offset of the frames the active receiver session decoded (Python `_rx_stats`)
    rx_stats: Stats,
    /// the active receiver's picture has been saved (Python `_rx_saved`)
    rx_saved: bool,
}

fn seed_from_clock() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    nanos | 1 // xorshift must not start at zero
}

impl Station {
    /// `busy_floor_db`: the persisted busy-detector floor (ignored unless finite).
    pub fn new(
        cfg: StationConfig,
        audio: Box<dyn AudioPort>,
        rig: Box<dyn Rig>,
        clock: Box<dyn Clock + Send>,
        segments: SegmentTable,
        factory: Box<dyn SessionFactory>,
        busy_floor_db: Option<f64>,
    ) -> Result<Station, String> {
        let my_call = if cfg.callsign.is_empty() { String::new() } else { callsign::normalize(&cfg.callsign)? };
        hfcore::modem::ofdm_tx::bins(cfg.center_hz)?;
        let mut busy = BusyDetector::new(cfg.center_hz, 2.0, 3.0, 4.0, 10.0, 1.0 / 30.0);
        if let Some(f) = busy_floor_db.filter(|f| f.is_finite()) {
            let _ = busy.seed_floor(f);
        }
        Ok(Station {
            rx_dir: effective_rx_dir(&cfg),
            frx: FrameReceiver::new(cfg.center_hz),
            // a "not listed" country starts with the check off (acknowledged in Settings)
            ignore_bandplan: cfg.country == Country::NotListed,
            cfg,
            audio,
            rig,
            clock,
            segments,
            factory,
            my_call,
            busy,
            spectrum: Spectrum::new(),
            bcast_rx: TransferReceiver::new(EXPIRE_FRAMES),
            bcast_calls: HashMap::new(),
            bcast_stats: HashMap::new(),
            bcast_progress: HashMap::new(),
            strips: StripAssembler::new(),
            strip_stems: HashMap::new(),
            events: Vec::new(),
            session: None,
            role: None,
            session_gen: 0,
            receiver_sid: None,
            timers: Vec::new(),
            over: None,
            keyed: false,
            ptt_stuck: false,
            audio_failed_said: false,
            mode_next_check: 0.0,
            mode_warned: None,
            audio_end: 0.0,
            mute: Vec::new(),
            override_session: None,
            override_next: false,
            busy_override: false,
            busy_skip_once: false,
            recent: HashMap::new(),
            recent_tids: HashMap::new(),
            own_hold: Vec::new(),
            own_prompt_key: None,
            own_discarded: HashSet::new(),
            rng: seed_from_clock(),
            arq_cfg: ArqConfig::default(),
            last_tx_msgs: Vec::new(),
            rx_stats: Stats::default(),
            rx_saved: false,
        })
    }

    // ------------------------------------------------------------ state
    pub fn role(&self) -> Option<Role> {
        self.role
    }

    /// The active session's state text, or `None` when idle.
    pub fn session_state(&self) -> Option<String> {
        self.session.as_ref().map(|s| s.state().to_string())
    }

    /// Running session timers: (name, deadline in clock time).
    pub fn timers(&self) -> Vec<(String, f64)> {
        self.timers.clone()
    }

    pub fn keyed(&self) -> bool {
        self.keyed
    }

    /// True while an un-key has failed (the transmitter may still be keyed).
    pub fn ptt_stuck(&self) -> bool {
        self.ptt_stuck
    }

    pub fn transmitting(&self) -> bool {
        self.keyed || self.over.as_ref().is_some_and(|o| o.state != OverState::Held)
    }

    pub fn take_events(&mut self) -> Vec<StationEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn busy_detector(&self) -> &BusyDetector {
        &self.busy
    }

    /// The busy detector's idle floor if it has one (finite), for persisting.
    pub fn busy_floor_db(&self) -> Option<f64> {
        self.busy.floor_db().filter(|f| f.is_finite())
    }

    pub fn reseed_busy(&mut self) {
        self.busy.reseed();
        self.log("busy detector: relearning the noise floor from the next 10 s");
    }

    /// Waterfall rows since the last call: 256 bytes each (0-4000 Hz, -100..0 dB -> 0..255),
    /// one per 1024 samples; zeros while the receiver input is muted.
    pub fn spectrum_rows(&mut self) -> Vec<Vec<u8>> {
        let rows = std::mem::take(&mut self.spectrum.rows);
        rows.chunks(SPECTRUM_BINS).map(|r| r.to_vec()).collect()
    }

    // ------------------------------------------------------------ commands
    /// Operator: transmit the next busy-checked over even if the channel reads busy. Only that
    /// one over; the segment check still applies.
    pub fn send_busy_anyway_once(&mut self) {
        self.busy_skip_once = true;
        self.log("the next over is sent even if the channel reads busy");
    }

    /// Operator: skip the band-plan (segment) check until switched off again.
    pub fn set_ignore_bandplan(&mut self, on: bool) {
        self.ignore_bandplan = on;
        self.log(if on {
            "band plan check OFF: transmitting without the segment check"
        } else {
            "band plan check on"
        });
    }

    pub fn ignore_bandplan(&self) -> bool {
        self.ignore_bandplan
    }

    /// Override the guards for one session: the active session if there is one, else the
    /// next session the operator starts. The segment guard is skipped for every over of that
    /// session; the busy hold for ONE over only (the first busy-checked over it releases).
    /// Cleared when the session ends; never applies to an incoming call or a later session.
    pub fn override_guards_once(&mut self) {
        self.busy_override = true;
        if self.session.is_some() {
            self.override_session = Some(self.session_gen);
            self.override_next = false;
            self.log("segment guard overridden for this session; busy check for the next over");
        } else {
            self.override_next = true;
            self.log("the next session you start skips the segment guard (and the busy check for its first over)");
        }
    }

    /// On-air seconds of the broadcast `send_broadcast` would start (frames only: no CW ID,
    /// no tail), without transmitting or starting a session.
    pub fn estimate_broadcast_s(
        &self,
        img: &RgbImage,
        preset: SizePreset,
        quality: u8,
        profile_id: u8,
        redundancy: f64,
        strips: Option<u16>,
    ) -> Result<f64, String> {
        plan_broadcast(img, preset, quality, profile_id, redundancy, strips, &self.my_call).map(|p| p.seconds)
    }

    /// Broadcast `img` (prepared to `preset`). `strips`: band height in rows (1-255; the
    /// Python app always sends 16-row strips), or `None` for one whole picture.
    pub fn send_broadcast(
        &mut self,
        img: &RgbImage,
        preset: SizePreset,
        quality: u8,
        profile_id: u8,
        redundancy: f64,
        strips: Option<u16>,
    ) -> Result<(), String> {
        self.require_idle()?;
        let call = self.require_call()?;
        let (s, detail) = build_broadcast(img, preset, quality, profile_id, redundancy, strips, &call, true)?;
        self.emit(StationEvent::SessionUpdate { role: "broadcast".into(), state: "READY".into(), detail });
        self.start_session(Box::new(s), Role::Broadcast)
    }

    /// Call `callsign` and send `image` (prepared to `preset`, WebP at `quality`) once it answers
    /// (Python `connect`). `family` is the operator's family; the offer is capped by it.
    pub fn connect(
        &mut self,
        callsign: &str,
        image: &Path,
        preset: SizePreset,
        quality: u8,
        family: Family,
    ) -> Result<(), String> {
        self.require_idle()?;
        let call = self.require_call()?;
        let their = callsign::normalize(callsign)?;
        if their == call {
            return Err("cannot connect to your own callsign".into());
        }
        let img = prepare_image(&load_image(image)?, preset);
        let webp = compress_webp(&img, quality);
        let sid = self.next_session_id();
        let header = ImageHeader {
            from_call: call.clone(),
            to_call: their.clone(),
            transfer_id: sid,
            profile_id: 0,
            width: img.width() as u16,
            height: img.height() as u16,
            length: webp.len() as u32,
            strip_index: 0,
            strip_count: 0,
        };
        let s = arq::new_sender(&call, &their, sid, &webp, header, self.arq_cfg.clone(), family)?;
        self.start_session(s, Role::Sender)
    }

    /// Operator accepts the incoming call (Python `accept_incoming`).
    pub fn accept_incoming(&mut self) {
        if self.role == Some(Role::Receiver) && self.session.is_some() {
            let actions = self.session.as_mut().map(|s| s.accept()).unwrap_or_default();
            self.run(actions, true);
        } else {
            self.log("no incoming call to accept");
        }
    }

    /// Operator declines the incoming call. While the own-callsign prompt is up, D discards that
    /// picture instead (Python `decline_incoming`).
    pub fn decline_incoming(&mut self) {
        if self.discard_own_picture() {
            return;
        }
        if self.role == Some(Role::Receiver) && self.session.is_some() {
            let actions = self.session.as_mut().map(|s| s.decline()).unwrap_or_default();
            self.run(actions, true);
        } else {
            self.log("no incoming call to decline");
        }
    }

    /// Transfer timeout of the active session, if it is a connected sender (harness reporting).
    pub fn session_transfer_timeout_s(&self) -> Option<f64> {
        self.session.as_ref().and_then(|s| s.transfer_timeout_s())
    }

    /// Profile name of the active session's connected transfer, once known (harness reporting).
    pub fn session_profile(&self) -> Option<String> {
        self.session.as_ref().and_then(|s| s.profile_name())
    }

    /// The audio the engine would key for `tx` (tests: the over as it is built, with no PTT).
    #[doc(hidden)]
    pub fn render_over(&mut self, tx: &Transmit) -> Result<Vec<f32>, String> {
        self.build_audio(tx)
    }

    /// Control messages of the last over the engine started (Python `last_tx_messages`).
    pub fn last_tx_messages(&self) -> Vec<ControlMessage> {
        self.last_tx_msgs.clone()
    }

    /// Reseed the session-id generator (tests and reproducible runs; Python `rng=`).
    pub fn seed_rng(&mut self, seed: u64) {
        self.rng = seed | 1;
    }

    fn next_session_id(&mut self) -> u8 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        (x & 0xFF) as u8
    }

    /// Drop a picture held because it came from our own callsign (the Python CLI's D key);
    /// its later bands are dropped too. `false` if nothing is held.
    pub fn discard_own_picture(&mut self) -> bool {
        if self.own_hold.is_empty() {
            return false;
        }
        let n = self.own_hold.len();
        for h in std::mem::take(&mut self.own_hold) {
            self.own_discarded.insert(own_key(&h.header, h.tid));
        }
        self.log(&format!(
            "discarded the own-callsign picture ({n} held band(s); its other bands will be dropped too)"
        ));
        true
    }

    /// Stop audio and un-key at once, then hand the session's abort actions on.
    pub fn abort(&mut self) {
        let r = catch_unwind(AssertUnwindSafe(|| self.abort_inner()));
        if let Err(p) = r {
            self.fault(&panic_text(&*p));
        }
    }

    /// Run an already-built sans-IO session (`connect`/`send_broadcast` and incoming
    /// CONNECTs use this). If the session's `start()` panics, the station stays idle.
    pub fn start_session(&mut self, mut session: Box<dyn Session>, role: Role) -> Result<(), String> {
        self.require_idle()?;
        let actions = catch_unwind(AssertUnwindSafe(|| session.start())).map_err(|p| panic_text(&*p))?;
        self.session_gen += 1;
        self.session = Some(session);
        self.role = Some(role);
        self.receiver_sid = None;
        self.rx_stats = Stats::default();
        self.rx_saved = false;
        self.override_session = None;
        if self.override_next && matches!(role, Role::Sender | Role::Broadcast) {
            self.override_next = false; // armed by the operator for this session
            self.override_session = Some(self.session_gen);
        } else {
            self.busy_override = self.override_next; // kept only while still armed
        }
        self.timers.clear();
        let r = catch_unwind(AssertUnwindSafe(|| {
            self.run(actions, true);
            self.maybe_end();
        }));
        if let Err(p) = r {
            let msg = panic_text(&*p);
            self.fault(&msg);
            return Err(msg);
        }
        Ok(())
    }

    /// Stop audio and make sure the transmitter is un-keyed (e.g. at exit). PTT off is sent
    /// even if the station believes it is not keyed.
    ///
    /// Terminal: call it when the station is being shut down. The current over is dropped
    /// without `on_tx_done`, so an active session is left waiting; the station is not meant
    /// to be polled or given commands afterwards (`Drop` calls it again, which is harmless).
    pub fn close(&mut self) {
        let _ = catch_unwind(AssertUnwindSafe(|| self.fail_safe(None, true)));
    }

    pub fn poll(&mut self) {
        let r = catch_unwind(AssertUnwindSafe(|| self.poll_inner()));
        if let Err(p) = r {
            self.fault(&panic_text(&*p));
        }
    }

    // ------------------------------------------------------------ internals
    fn emit(&mut self, ev: StationEvent) {
        self.events.push(ev);
    }

    fn log(&mut self, msg: &str) {
        self.emit(StationEvent::Log(msg.to_string()));
    }

    fn rig_problem(&mut self, msg: String) {
        self.emit(StationEvent::RigProblem { message: msg });
    }

    fn require_idle(&self) -> Result<(), String> {
        if self.session.is_some() {
            return Err("a session is already active".into());
        }
        Ok(())
    }

    fn require_call(&self) -> Result<String, String> {
        if self.my_call.is_empty() {
            return Err("set your callsign first".into());
        }
        Ok(self.my_call.clone())
    }

    fn poll_inner(&mut self) {
        if self.ptt_stuck {
            self.unkey();
        }
        self.watch_audio();
        self.receive();
        self.watch_mode();
        self.flush_own_hold();
        self.run_timers();
        self.service_tx();
        self.maybe_end();
        self.prune();
    }

    /// Tell the operator once when the sound card fails: the waterfall just goes flat otherwise.
    fn watch_audio(&mut self) {
        match self.audio.error() {
            Some(e) if !self.audio_failed_said => {
                self.audio_failed_said = true;
                self.rig_problem(format!(
                    "the sound card stopped working ({e}): nothing is received or sent. Check the \
                     cable, then restart the station"
                ));
            }
            None => self.audio_failed_said = false,
            Some(_) => {}
        }
    }

    /// A panic was caught: report it, stop the audio, un-key and end an over's session.
    fn fault(&mut self, msg: &str) {
        self.log(&format!("internal error: {msg}"));
        let _ = catch_unwind(AssertUnwindSafe(|| self.fail_safe(Some(msg), true)));
    }

    /// Stop the audio and un-key (always with `force_unkey`, else only when keyed or stuck).
    /// With `error`, an over that was dropped also ends its session locally, as a block does:
    /// the session would otherwise wait for an `on_tx_done` that never comes.
    fn fail_safe(&mut self, error: Option<&str>, force_unkey: bool) {
        let ov = self.over.take();
        let _ = catch_unwind(AssertUnwindSafe(|| self.audio.stop()));
        if force_unkey || self.keyed || self.ptt_stuck {
            self.unkey();
        }
        let (Some(err), Some(ov)) = (error, ov) else { return };
        if ov.gen != self.session_gen || self.session.is_none() {
            return;
        }
        let reason = format!("transmit failed: {err}");
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| self.end_locally(&reason))) {
            // never let the fault path panic
            self.log(&format!("could not end the session after a fault: {}", panic_text(&*p)));
            let _ = catch_unwind(AssertUnwindSafe(|| self.drop_session()));
            if self.session.is_some() {
                self.session = None;
                self.role = None;
                self.timers.clear();
            }
        }
    }

    fn abort_inner(&mut self) {
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| self.audio.stop())) {
            self.log(&format!("audio stop failed: {}", panic_text(&*p)));
        }
        self.cut();
        if self.keyed {
            self.unkey();
        }
        let Some(s) = self.session.as_mut() else { return };
        match catch_unwind(AssertUnwindSafe(|| s.abort())) {
            Err(p) => {
                self.log(&format!("session abort failed ({}); session dropped", panic_text(&*p)));
                self.drop_session();
            }
            Ok(actions) => {
                self.run(actions, true);
                self.maybe_end();
            }
        }
    }

    /// End the active session without transmitting: Blocked(reason), its abort() actions
    /// with every Transmit discarded, and a SessionUpdate. If abort() panics or leaves it
    /// running, the session is dropped anyway.
    fn end_locally(&mut self, reason: &str) {
        self.emit(StationEvent::Blocked { reason: reason.to_string() });
        let Some(s) = self.session.as_mut() else { return };
        let ok = match catch_unwind(AssertUnwindSafe(|| s.abort())) {
            Ok(actions) => {
                self.run(actions, false);
                true
            }
            Err(p) => {
                self.log(&format!("session abort failed ({}); session dropped", panic_text(&*p)));
                false
            }
        };
        let state = match (&self.session, ok) {
            (Some(s), true) => s.state().to_string(),
            _ => "FAILED".to_string(),
        };
        let role = self.role.map_or("?", Role::as_str).to_string();
        self.emit(StationEvent::SessionUpdate { role, state, detail: format!("blocked: {reason}") });
        if self.over.as_ref().is_some_and(|o| o.gen == self.session_gen) {
            self.over = None;
        }
        if ok && self.session.as_ref().is_some_and(|s| s.is_terminal()) {
            self.maybe_end();
        } else {
            self.drop_session();
        }
    }

    /// Forget the active session at once (it could not be ended normally).
    fn drop_session(&mut self) {
        if self.session.is_none() {
            return;
        }
        if self.over.as_ref().is_some_and(|o| o.gen == self.session_gen) {
            self.cut();
        }
        self.close_session();
    }

    fn close_session(&mut self) {
        if self.role == Some(Role::Receiver) {
            self.finish_receiver();
        }
        self.session = None;
        self.role = None;
        self.receiver_sid = None;
        self.override_session = None;
        self.busy_override = self.override_next;
        self.timers.clear();
    }

    // -- PTT
    fn unkey(&mut self) -> bool {
        let rig = &mut self.rig;
        let r = catch_unwind(AssertUnwindSafe(|| release_ptt(rig.as_mut())))
            .unwrap_or_else(|p| Err(RigError(format!("rig backend panicked: {}", panic_text(&*p)))));
        if let Err(e) = r {
            if !self.ptt_stuck {
                self.rig_problem(format!("could not un-key the transmitter: {e}"));
            }
            self.ptt_stuck = true;
            return false;
        }
        if self.ptt_stuck {
            self.log("transmitter un-keyed");
        }
        self.ptt_stuck = false;
        self.keyed = false;
        let now = self.clock.now();
        let tail = self.cfg.ptt_tail_ms as f64 / 1000.0;
        let end = (now + RX_DISCARD_AFTER_S).max(self.audio_end + tail + RX_DISCARD_AFTER_S);
        for m in self.mute.iter_mut().filter(|m| m.1.is_none()) {
            m.1 = Some(end);
        }
        true
    }

    /// Stop the current over at once (superseded or aborted).
    fn cut(&mut self) {
        let Some(ov) = self.over.take() else { return };
        if ov.state == OverState::Held {
            return;
        }
        if ov.state == OverState::Playing {
            if let Err(p) = catch_unwind(AssertUnwindSafe(|| self.audio.stop())) {
                self.log(&format!("audio stop failed: {}", panic_text(&*p)));
            }
        }
        if ov.state != OverState::Tail {
            self.audio_end = self.clock.now();
        }
        self.unkey();
    }

    // -- receive
    fn muted(&self, n: usize, now: f64) -> Vec<bool> {
        (0..n)
            .map(|i| {
                let t = now - (n - 1 - i) as f64 / FS as f64; // the last sample was captured "now"
                self.mute.iter().any(|&(start, end)| t >= start - EPS && end.is_none_or(|e| t < e))
            })
            .collect()
    }

    fn receive(&mut self) {
        let x = self.audio.read();
        if x.is_empty() {
            return;
        }
        let now = self.clock.now();
        let dsp = catch_unwind(AssertUnwindSafe(|| {
            let mask = self.muted(x.len(), now);
            if mask.iter().any(|m| *m) {
                let free: Vec<f32> = x.iter().zip(&mask).filter(|(_, m)| !**m).map(|(v, _)| *v).collect();
                self.busy.feed(&free);
            } else {
                self.busy.feed(&x);
            }
            let y: Vec<f64> = x
                .iter()
                .zip(&mask)
                .map(|(&v, &m)| if m || !v.is_finite() { 0.0 } else { v as f64 })
                .collect();
            self.spectrum.push(&y);
            self.frx.feed(&y)
        }));
        let frames = match dsp {
            Ok(f) => f,
            Err(p) => {
                self.log(&format!("receive error: {}", panic_text(&*p)));
                self.frx = FrameReceiver::new(self.cfg.center_hz); // its state may be broken
                return;
            }
        };
        for fr in frames {
            self.emit(StationEvent::FrameSeen {
                profile: fr.profile.name.to_string(),
                snr_db: fr.snr_db,
                offset_hz: fr.freq_offset_hz,
                cells: fr.cells.iter().map(|c| [c.re as f32, c.im as f32]).collect(),
                codewords_ok: fr.payloads.iter().filter(|p| p.is_some()).count(),
                codewords: fr.payloads.len(),
            });
            if let Err(p) = catch_unwind(AssertUnwindSafe(|| self.route(&fr))) {
                self.log(&format!("could not handle a received frame: {}", panic_text(&*p)));
            }
        }
    }

    /// Python `_route`: picture packets of the active receiver's transfer go to its session first,
    /// other picture packets to the broadcast receiver, then every control message not from us.
    fn route(&mut self, fr: &DecodedFrame) {
        let mut tids: Vec<u8> = Vec::new();
        let mut controls: Vec<ControlMessage> = Vec::new();
        for raw in fr.payloads.iter().flatten() {
            let Some(pkt) = packets::unpack(raw) else { continue };
            if is_picture(pkt.ptype) {
                if !tids.contains(&pkt.transfer_id) {
                    tids.push(pkt.transfer_id);
                }
            } else if let Some(msg) = control::from_packet(&pkt) {
                if msg.from_call() != self.my_call {
                    controls.push(msg);
                }
            }
        }
        if !tids.is_empty() {
            let to_session = self.role == Some(Role::Receiver)
                && self.session.as_ref().and_then(|s| s.session_id()).is_some_and(|sid| tids.contains(&sid));
            if to_session {
                Self::track(&mut self.rx_stats, fr);
                let actions = self.session.as_mut().map(|s| s.on_data_frame(fr)).unwrap_or_default();
                self.run(actions, true);
                self.check_rx_outputs();
            } else {
                self.broadcast_frame(fr, &tids);
            }
        }
        for msg in controls {
            self.route_control(&msg, fr.snr_db);
        }
    }

    /// Python `_route_control`: with no session, a CONNECT to my call that is not a late frame of
    /// a finished call starts a receiver; otherwise a sender or receiver session takes the message.
    fn route_control(&mut self, msg: &ControlMessage, snr_db: f64) {
        if self.session.is_none() {
            if let ControlMessage::Connect(c) = msg {
                if !self.my_call.is_empty()
                    && c.to_call == self.my_call
                    && !self.recent.contains_key(&(c.from_call.clone(), c.session_id))
                {
                    self.incoming(c, snr_db);
                }
            }
            return;
        }
        if matches!(self.role, Some(Role::Sender | Role::Receiver)) {
            let actions = self.session.as_mut().map(|s| s.on_control(msg, snr_db)).unwrap_or_default();
            self.run(actions, true);
            if self.role == Some(Role::Receiver) {
                self.check_rx_outputs();
            }
        }
    }

    /// Save the active receiver's picture as soon as the session has it. A failed save is retried
    /// on the next frame or message; the last chance is when the session closes (Python
    /// `_check_rx_outputs`).
    fn check_rx_outputs(&mut self) {
        if self.role != Some(Role::Receiver) || self.rx_saved {
            return;
        }
        let pic = self.session.as_ref().and_then(|s| s.received_picture()).map(|(h, img)| (h.clone(), img.to_vec()));
        if let Some((h, webp)) = pic {
            let stats = self.rx_stats.clone();
            self.rx_saved = self.save_picture(h, webp, stats, false);
        }
    }

    /// Python `_incoming`: build the responder with the factory and run it as the receiver. An
    /// `Err` from the factory is logged as "ignored a CONNECT".
    fn incoming(&mut self, c: &Connect, snr_db: f64) {
        let s = match self.factory.on_connect(c, snr_db) {
            Ok(Some(s)) => s,
            Ok(None) => return,
            Err(e) => {
                self.log(&format!("ignored a CONNECT: {e}"));
                return;
            }
        };
        let peer = s.peer().to_string();
        self.emit(StationEvent::IncomingConnect { from: peer });
        match self.start_session(s, Role::Receiver) {
            Ok(()) => self.receiver_sid = Some(c.session_id),
            Err(e) => self.log(&format!("ignored a CONNECT: {e}")),
        }
    }

    fn track(stats: &mut Stats, fr: &DecodedFrame) {
        if fr.snr_db.is_finite() {
            stats.0.push(fr.snr_db);
        }
        if fr.freq_offset_hz.is_finite() {
            stats.1.push(fr.freq_offset_hz);
        }
    }

    fn broadcast_frame(&mut self, fr: &DecodedFrame, tids: &[u8]) {
        // late frames of a finished receive session
        let fresh: Vec<u8> = tids.iter().copied().filter(|t| !self.recent_tids.contains_key(t)).collect();
        if fresh.is_empty() {
            return;
        }
        for t in fresh {
            Self::track(self.bcast_stats.entry(t).or_default(), fr);
        }
        for ev in self.bcast_rx.add_frame(fr) {
            match ev {
                TransferEvent::HeaderReceived(h) => {
                    self.bcast_calls.insert(h.transfer_id, h.from_call);
                }
                TransferEvent::Progress { transfer_id: tid, received, k } => {
                    let call = self.bcast_calls.get(&tid).cloned().unwrap_or_default();
                    // our own callsign: progress is not shown (the picture is held)
                    if call.is_empty() || call == self.my_call {
                        continue;
                    }
                    if self.bcast_progress.get(&tid) != Some(&received) {
                        self.bcast_progress.insert(tid, received);
                        self.emit(StationEvent::RxProgress { from: call, tid, received, needed: k });
                    }
                }
                TransferEvent::ImageComplete { transfer_id: tid, header, webp } => {
                    if header.from_call.is_empty() {
                        continue;
                    }
                    if header.from_call == self.my_call {
                        // hold it so the operator can discard it before it is saved
                        self.hold_own(header, webp, tid);
                    } else {
                        self.complete_broadcast(header, webp, tid);
                    }
                }
                TransferEvent::TransferConflict { .. } => {}
            }
        }
    }

    fn complete_broadcast(&mut self, header: ImageHeader, webp: Vec<u8>, tid: u8) {
        self.bcast_progress.remove(&tid);
        let stats = self.bcast_stats.remove(&tid).unwrap_or_default();
        if header.strip_count > 0 {
            self.save_strip(header, webp, stats);
        } else {
            self.save(ImageHeader { transfer_id: tid, ..header }, webp, stats);
        }
    }

    fn hold_own(&mut self, header: ImageHeader, webp: Vec<u8>, tid: u8) {
        let key = own_key(&header, tid);
        if self.own_discarded.contains(&key) {
            // the operator discarded this picture: drop its bands
            self.bcast_stats.remove(&tid);
            self.bcast_progress.remove(&tid);
            return;
        }
        if self.own_prompt_key.as_ref() != Some(&key) {
            // one prompt per picture, not per band
            self.own_prompt_key = Some(key);
            self.log(&format!(
                "picture from our own callsign {} received: is this intentional? press D within {} s \
                 to discard it; otherwise it is kept",
                self.my_call, OWN_HOLD_S
            ));
        }
        let until = self.clock.now() + OWN_HOLD_S;
        self.emit(StationEvent::OwnPictureHeld { from: header.from_call.clone(), until_s: until });
        self.own_hold.push(HeldPicture { at: until, header, webp, tid });
    }

    /// Keep the held pictures whose time is up (the operator did not discard them).
    fn flush_own_hold(&mut self) {
        if self.own_hold.is_empty() {
            return;
        }
        let now = self.clock.now();
        let (due, keep): (Vec<HeldPicture>, Vec<HeldPicture>) =
            std::mem::take(&mut self.own_hold).into_iter().partition(|h| h.at <= now + EPS);
        self.own_hold = keep;
        if due.is_empty() {
            return;
        }
        self.log(&format!("own-callsign picture kept ({} band(s), no answer)", due.len()));
        for h in due {
            self.complete_broadcast(h.header, h.webp, h.tid);
        }
    }

    /// Keep one band and emit the picture so far (missing bands are black).
    fn save_strip(&mut self, h: ImageHeader, webp: Vec<u8>, stats: Stats) {
        let status = if decode_webp(&webp).is_some() { self.strips.add(&h, &webp) } else { None };
        let Some(status) = status else {
            self.log(&format!("band {}/{} from {} rejected", h.strip_index as u32 + 1, h.strip_count, h.from_call));
            return;
        };
        let rx_dir = &self.rx_dir;
        let stem = self
            .strip_stems
            .entry((status.from_call.clone(), status.base_tid))
            .or_insert_with(|| free_stem(rx_dir, &picture_stem(&status.from_call, status.base_tid)))
            .clone();
        let freq = self.read_freq();
        let strips = &self.strips;
        let res = save_strip_picture(
            &self.rx_dir,
            &status,
            &stem,
            h.strip_index,
            &webp,
            |i| strips.band(&status.from_call, status.base_tid, i),
            mean(&stats.0),
            mean(&stats.1),
            freq,
        );
        match res {
            Err(e) => self.log(&format!("could not save band from {}: {e}", status.from_call)),
            Ok(path) => {
                self.emit(StationEvent::RxImage {
                    from: status.from_call.clone(),
                    header: ImageHeader { transfer_id: status.base_tid, ..h },
                    webp,
                    path: Some(path),
                    decoded: true,
                });
                if status.complete {
                    self.log(&format!("all {} bands received from {}", status.count, status.from_call));
                }
            }
        }
    }

    /// Save a whole picture and emit RxImage (with path `None` if saving failed).
    fn save(&mut self, header: ImageHeader, webp: Vec<u8>, stats: Stats) {
        self.save_picture(header, webp, stats, true);
    }

    /// Save a whole picture; true if it was saved. A failure is logged, and with `report_failure`
    /// RxImage is still emitted with path `None` (Python `_save`).
    fn save_picture(&mut self, header: ImageHeader, webp: Vec<u8>, stats: Stats, report_failure: bool) -> bool {
        let freq = self.read_freq();
        match save_received_picture(&self.rx_dir, &header, &webp, mean(&stats.0), mean(&stats.1), freq) {
            Err(e) => {
                self.log(&format!("could not save the picture from {}: {e}", header.from_call));
                if report_failure {
                    let from = header.from_call.clone();
                    self.emit(StationEvent::RxImage { from, header, webp, path: None, decoded: false });
                }
                false
            }
            Ok((png, ok)) => {
                let path = if ok { png } else { png.with_extension("webp") };
                if !ok {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.log(&format!("picture from {} would not decode; raw data kept in {name}", header.from_call));
                }
                let from = header.from_call.clone();
                self.emit(StationEvent::RxImage { from, header, webp, path: Some(path), decoded: ok });
                true
            }
        }
    }

    /// A receive session is closing: remember its id for `RECENT_S`, and make the last attempt
    /// to save its picture (RxImage with path `None` if that fails too).
    fn finish_receiver(&mut self) {
        if let Some(sid) = self.session.as_ref().and_then(|s| s.session_id()) {
            let until = self.clock.now() + RECENT_S;
            let peer = self.session.as_ref().map(|s| s.peer().to_string()).unwrap_or_default();
            self.recent.insert((peer, sid), until);
            self.recent_tids.insert(sid, until);
        }
        let pic = self.session.as_ref().and_then(|s| s.received_picture()).map(|(h, img)| (h.clone(), img.to_vec()));
        if let (Some((h, webp)), false) = (pic, self.rx_saved) {
            self.rx_saved = true;
            let stats = std::mem::take(&mut self.rx_stats);
            self.save_picture(h, webp, stats, true);
        }
    }

    // -- rig queries
    fn read_freq(&mut self) -> Option<f64> {
        match self.rig.get_freq() {
            Err(e) => {
                self.rig_problem(format!("could not read the frequency: {e}"));
                None
            }
            Ok(f) => f.filter(|f| f.is_finite()),
        }
    }

    /// The segment guard for the next over. A rig with no frequency readout only warns; a
    /// readout that FAILS blocks when the table is verified (the guard cannot be applied).
    fn segment_check(&mut self) -> GuardResult {
        let raw = match self.rig.get_freq() {
            Err(e) => {
                self.rig_problem(format!("could not read the frequency: {e}"));
                return self.freq_unreadable(&e.to_string());
            }
            Ok(v) => v,
        };
        if let Some(f) = raw.filter(|f| !f.is_finite()) {
            return self.freq_unreadable(&format!("bad frequency {}", float_repr(f)));
        }
        let mut sideband = "USB";
        if raw.is_some() {
            let mode = match self.rig.get_mode() {
                Err(e) => {
                    self.rig_problem(format!("could not read the mode: {e}"));
                    None
                }
                Ok(m) => m,
            };
            sideband = sideband_of(mode.as_deref());
        }
        check_segment(&self.segments, raw, sideband, self.cfg.center_hz, SEGMENT_HALF_BW_HZ)
    }

    fn freq_unreadable(&self, why: &str) -> GuardResult {
        if self.segments.verified {
            return GuardResult { ok: false, reason: format!("{FREQ_READ_FAILED} ({why}); not transmitting") };
        }
        check_segment(&self.segments, None, "USB", self.cfg.center_hz, SEGMENT_HALF_BW_HZ)
    }

    /// Why the rig's mode stops the next over (`None`: USB/LSB, a data-sideband mode, or no
    /// mode readout). Applies even with the band-plan override.
    fn mode_block_reason(&mut self) -> Option<String> {
        match self.rig.get_mode() {
            Err(e) => {
                self.rig_problem(format!("could not read the mode: {e}"));
                Some(format!("could not read the radio's mode ({e}); not transmitting"))
            }
            Ok(m) if is_sideband_mode(m.as_deref()) == Some(false) => {
                Some(format!("the radio is in {} mode: {MODE_HINT}; not transmitting", m.unwrap_or_default()))
            }
            Ok(_) => None,
        }
    }

    /// While not transmitting, check the rig mode every `MODE_POLL_S` and warn once per wrong
    /// mode, so a radio left in CW, FM or DMR is noticed while receiving.
    fn watch_mode(&mut self) {
        if self.transmitting() {
            return;
        }
        let now = self.clock.now();
        if now < self.mode_next_check {
            return;
        }
        self.mode_next_check = now + MODE_POLL_S;
        let Ok(mode) = self.rig.get_mode() else { return }; // the TX guard reports read failures
        if is_sideband_mode(mode.as_deref()) == Some(false) {
            let m = mode.unwrap_or_default();
            if self.mode_warned.as_ref() != Some(&m) {
                self.rig_problem(format!(
                    "the radio is in {m} mode: {MODE_HINT}. HF_DSSTV cannot receive or transmit in this mode."
                ));
                self.mode_warned = Some(m);
            }
        } else if self.mode_warned.is_some() {
            self.mode_warned = None;
            self.log(&format!("radio mode is now {}: OK", mode.as_deref().unwrap_or("None")));
        }
    }

    // -- sessions
    /// Execute actions of the active session in order (a Transmit only with `allow_tx`).
    fn run(&mut self, actions: Vec<Action>, allow_tx: bool) {
        let mut q: VecDeque<Action> = actions.into();
        let mut n = 0;
        while let Some(a) = q.pop_front() {
            n += 1;
            if n > MAX_ACTIONS {
                self.log("too many session actions in one step; dropped the rest");
                return;
            }
            let active = self.session.is_some();
            match a {
                Action::Transmit(t) => {
                    if allow_tx && active {
                        self.queue_tx(t, &mut q);
                    }
                }
                Action::SetTimer { name, delay_s } => {
                    if active {
                        let due = self.clock.now() + delay_s;
                        match self.timers.iter_mut().find(|(n, _)| *n == name) {
                            Some(t) => t.1 = due,
                            None => self.timers.push((name, due)),
                        }
                    }
                }
                Action::CancelTimer { name } => self.timers.retain(|(n, _)| *n != name),
                Action::Notify(ev) => self.notify(ev),
            }
        }
    }

    fn notify(&mut self, ev: SessionEvent) {
        let role = self.role.map_or("?", Role::as_str).to_string();
        let peer = self.session.as_ref().map(|s| s.peer().to_string()).unwrap_or_default();
        match ev {
            SessionEvent::StateChanged { state, detail } => {
                self.emit(StationEvent::SessionUpdate { role, state, detail })
            }
            SessionEvent::Progress { received, needed } => {
                if self.role == Some(Role::Receiver) {
                    let tid = self.receiver_sid.unwrap_or(0);
                    self.emit(StationEvent::RxProgress { from: peer, tid, received, needed });
                } else {
                    self.emit(StationEvent::TxProgress { to: peer, received, needed });
                }
            }
            SessionEvent::Completed { .. } => match self.role {
                Some(Role::Receiver) => {} // phase 2: the connected-mode receiver saves its picture
                Some(Role::Sender) => self.log(&format!("picture delivered to {peer}")),
                _ => self.log("broadcast sent"),
            },
            SessionEvent::Failed { reason } => self.log(&format!("{role} session ended: {reason}")),
        }
    }

    fn run_timers(&mut self) {
        for _ in 0..1000 {
            if self.session.is_none() || self.timers.is_empty() {
                return;
            }
            // earliest deadline; ties go to the timer set first (Python min() over a dict)
            let mut i = 0;
            for (k, t) in self.timers.iter().enumerate() {
                if t.1 < self.timers[i].1 {
                    i = k;
                }
            }
            if self.timers[i].1 > self.clock.now() + EPS {
                return;
            }
            let (name, _) = self.timers.remove(i);
            if let Some(s) = self.session.as_mut() {
                let actions = s.on_timer(&name);
                self.run(actions, true);
            }
        }
    }

    fn maybe_end(&mut self) {
        let Some(s) = self.session.as_ref() else { return };
        if !s.is_terminal() {
            return;
        }
        if self.over.as_ref().is_some_and(|o| o.gen == self.session_gen) {
            return; // its final over is still to go out
        }
        self.close_session();
    }

    fn prune(&mut self) {
        let now = self.clock.now();
        self.mute.retain(|m| m.1.is_none_or(|e| e > now - 60.0));
        self.recent.retain(|_, v| *v > now);
        self.recent_tids.retain(|_, v| *v > now);
    }

    fn on_tx_done(&mut self, tx_id: u32) {
        if let Some(s) = self.session.as_mut() {
            let actions = s.on_tx_done(tx_id);
            self.run(actions, true);
        }
    }

    // -- transmit
    fn queue_tx(&mut self, tx: Transmit, q: &mut VecDeque<Action>) {
        if self.over.is_some() {
            self.cut(); // a new Transmit supersedes the current over
        }
        if tx.frames.is_empty() && !(tx.cw_id && self.cfg.cw_id) {
            // nothing to send
            if let Some(s) = self.session.as_mut() {
                q.extend(s.on_tx_done(tx.tx_id));
            }
            return;
        }
        let kind = self.kind(&tx);
        self.last_tx_msgs = tx_messages(&tx);
        let not_before = if tx.frames.is_empty() {
            // CW-only over: never key over the peer's own CW ID
            self.clock.now() + self.peer_cw_window()
        } else {
            0.0
        };
        self.over = Some(Over {
            gen: self.session_gen,
            tx,
            kind,
            state: OverState::Held,
            audio: Vec::new(),
            audio_built: false,
            deadline: 0.0,
            segment_checked: false,
            held: false,
            said_listening: false,
            said_busy: false,
            said_warned: false,
            not_before,
            play_t0: 0.0,
            play_len: 0.0,
        });
    }

    /// Seconds from now until the peer's CW ID (if it sends one) has ended.
    fn peer_cw_window(&self) -> f64 {
        let wpm = (self.cfg.cw_wpm as f64).min(CW_PEER_WPM);
        let peer = self.session.as_ref().map(|s| s.peer().to_string()).unwrap_or_default();
        let cw = cw_id_seconds(&peer, wpm).unwrap_or(CW_REPLY_FALLBACK_S);
        CW_GAP_S + cw + CW_REPLY_MARGIN_S
    }

    fn kind(&self, tx: &Transmit) -> String {
        if self.role == Some(Role::Broadcast) {
            return "broadcast".into();
        }
        if tx.frames.iter().any(|f| f.1 != FrameClass::Control) {
            return "data".into();
        }
        // Python `_kind`: the first control message's kind name, else CW
        match tx_messages(tx).first() {
            Some(msg) => msg.kind().into(),
            None => "cw".into(),
        }
    }

    fn service_tx(&mut self) {
        for _ in 0..16 {
            if self.ptt_stuck {
                return;
            }
            let Some(state) = self.over.as_ref().map(|o| o.state) else { return };
            let now = self.clock.now();
            match state {
                OverState::Held => {
                    let o = self.over.as_ref().expect("over");
                    let (tx_id, cw_only, not_before) = (o.tx.tx_id, o.tx.frames.is_empty(), o.not_before);
                    let current = o.gen == self.session_gen;
                    let pending = self.session.as_ref().filter(|_| current).and_then(|s| s.pending_tx_id());
                    if pending != Some(tx_id) {
                        // the session gave up on it while it was held (e.g. its transfer timer
                        // ran out during a busy hold): never send it
                        let kind = self.over.take().map(|o| o.kind).unwrap_or_default();
                        self.log(&format!("dropped a held {kind} over the session no longer needs"));
                        return;
                    }
                    if now < not_before - EPS {
                        return;
                    }
                    if cw_only && !self.cw_clear(now) {
                        return;
                    }
                    if !self.guards() || !self.prepare_audio() || !self.key() {
                        return;
                    }
                }
                OverState::Lead => {
                    let o = self.over.as_mut().expect("over");
                    if now < o.deadline - EPS {
                        return;
                    }
                    let audio = std::mem::take(&mut o.audio);
                    let len = audio.len() as f64 / FS as f64;
                    self.audio.play(audio);
                    let o = self.over.as_mut().expect("over");
                    o.state = OverState::Playing;
                    o.play_t0 = now;
                    o.play_len = len;
                    let kind = o.kind.clone();
                    self.emit(StationEvent::TxStarted { kind });
                }
                OverState::Playing => {
                    if let Some(e) = self.audio.error() {
                        // the card died mid-over: the rest of the over never went out
                        let kind = self.over.as_ref().map(|o| o.kind.clone()).unwrap_or_default();
                        self.rig_problem(format!(
                            "the {kind} transmission was cut short because the sound card failed ({e}); \
                             un-keying the transmitter"
                        ));
                        self.audio_end = now;
                        self.fail_safe(Some("the sound card failed"), false);
                        self.emit(StationEvent::TxFinished { kind });
                        return;
                    }
                    if self.audio.is_playing() {
                        let o = self.over.as_ref().expect("over");
                        if now < o.play_t0 + o.play_len + PLAY_SLACK_S - EPS {
                            let (done_s, total_s) = ((now - o.play_t0).min(o.play_len), o.play_len);
                            self.emit(StationEvent::TxAudioProgress { done_s, total_s });
                            return;
                        }
                        self.stalled_output(now);
                        return;
                    }
                    self.audio_end = now;
                    let tail = self.cfg.ptt_tail_ms as f64 / 1000.0;
                    let o = self.over.as_mut().expect("over");
                    o.state = OverState::Tail;
                    o.deadline = now + tail;
                }
                OverState::Tail => {
                    if now < self.over.as_ref().expect("over").deadline - EPS {
                        return;
                    }
                    let ov = self.over.take().expect("over");
                    self.unkey();
                    self.emit(StationEvent::TxFinished { kind: ov.kind.clone() });
                    if ov.gen == self.session_gen {
                        self.on_tx_done(ov.tx.tx_id);
                    }
                }
            }
        }
    }

    /// The over's audio still reports playing `PLAY_SLACK_S` after it should have ended (the
    /// output device stopped calling back without an error): stop the audio, un-key, tell the
    /// operator, and end the over's session locally (the next over would stall the same way).
    fn stalled_output(&mut self, now: f64) {
        let kind = self.over.as_ref().map(|o| o.kind.clone()).unwrap_or_default();
        self.rig_problem(format!(
            "the {kind} transmission was cut short because the sound output stopped; un-keying the transmitter"
        ));
        self.audio_end = now;
        self.fail_safe(Some("the sound output stopped"), false);
        self.emit(StationEvent::TxFinished { kind });
    }

    /// A CW-only over, past its wait: true once the channel reads clear. Held for at most
    /// `CW_CLEAR_CAP_S`; then the CW ID is skipped (logged) and the session gets its
    /// `on_tx_done`, so a terminal session never hangs.
    fn cw_clear(&mut self, now: f64) -> bool {
        if self.busy.ready() && !self.busy.is_busy() {
            return true;
        }
        let not_before = self.over.as_ref().map_or(0.0, |o| o.not_before);
        if now >= not_before + CW_CLEAR_CAP_S - EPS {
            if let Some(ov) = self.over.take() {
                self.log(&format!("CW ID skipped: the channel did not clear within {CW_CLEAR_CAP_S} s"));
                self.on_tx_done(ov.tx.tx_id);
            }
        }
        false
    }

    /// The guards for the held over: mode, segment, busy. False: not keyed (yet).
    fn guards(&mut self) -> bool {
        let (gen, needs_busy, kind, checked) = {
            let o = self.over.as_ref().expect("over");
            (o.gen, o.tx.needs_busy_check, o.kind.clone(), o.segment_checked)
        };
        // segment override: every over of the overridden session; busy override: only the
        // first busy-checked over it releases
        let seg_override = self.override_session == Some(gen) && gen == self.session_gen;
        let busy_override = (seg_override && self.busy_override) || self.busy_skip_once;
        if !checked {
            self.over.as_mut().expect("over").segment_checked = true;
            if let Some(reason) = self.mode_block_reason() {
                self.block(&reason);
                return false;
            }
            if !seg_override && !self.ignore_bandplan {
                let res = self.segment_check();
                if !res.ok {
                    self.block(&res.reason);
                    return false;
                }
                if res.reason.starts_with(UNVERIFIED_PREFIX) || res.reason == NO_READOUT {
                    self.log(&format!("warning: {}", res.reason));
                }
            }
        }
        if needs_busy && busy_override {
            self.busy_override = false; // used up by this over
            self.busy_skip_once = false;
            self.log(&format!("busy check skipped for this {kind} over (operator override)"));
        } else if needs_busy {
            if !self.busy.ready() {
                let o = self.over.as_mut().expect("over");
                o.held = true;
                if !o.said_listening {
                    o.said_listening = true;
                    self.update("listening to the channel before transmitting");
                }
                return false;
            }
            if self.busy.is_busy() {
                let busy_for = self.busy.busy_for_s();
                let warn_s = self.cfg.busy_warn_s;
                let o = self.over.as_mut().expect("over");
                o.held = true;
                let say_busy = !std::mem::replace(&mut o.said_busy, true);
                let warn = busy_for > warn_s && !o.said_warned;
                if warn {
                    o.said_warned = true;
                }
                if say_busy {
                    self.emit(StationEvent::Blocked { reason: "channel busy".into() });
                    self.update("waiting for a clear channel");
                }
                if warn {
                    self.emit(StationEvent::BusyWarning { busy_for_s: busy_for });
                    self.log(&format!(
                        "channel busy for {busy_for:.0} s; if the band noise has risen, reseed the busy \
                         detector (reseed_busy)"
                    ));
                }
                return false;
            }
        }
        let held = self.over.as_ref().expect("over").held;
        if held {
            // the operator may have changed the mode while it was held
            if let Some(reason) = self.mode_block_reason() {
                self.block(&reason);
                return false;
            }
            if !seg_override && !self.ignore_bandplan {
                // the operator may have retuned meanwhile: check the segment again
                let res = self.segment_check();
                if !res.ok {
                    self.block(&res.reason);
                    return false;
                }
            }
        }
        if seg_override {
            self.log(&format!("segment guard overridden for this {kind} over"));
        }
        true
    }

    fn update(&mut self, detail: &str) {
        let peer = self.session.as_ref().map(|s| s.peer().to_string()).unwrap_or_default();
        let mut detail = detail.to_string();
        if self.role == Some(Role::Sender) && !peer.is_empty() {
            detail.push_str(&format!(" (calling {peer})"));
        }
        let state = self.session_state().unwrap_or_default();
        let role = self.role.map_or("?", Role::as_str).to_string();
        self.emit(StationEvent::SessionUpdate { role, state, detail });
    }

    /// A guard (or the rig) stopped the held over: nothing is sent and the session ends
    /// locally without transmitting.
    fn block(&mut self, reason: &str) {
        self.over = None;
        if self.role == Some(Role::Receiver) {
            self.log(&format!("automatic reply not sent: {reason}"));
        }
        self.end_locally(reason);
    }

    fn build_audio(&mut self, tx: &Transmit) -> Result<Vec<f32>, String> {
        let t = self.cfg.tx_level;
        let level = if t > 1e-6 { t.min(1.0) } else { 1e-6 };
        let mut parts: Vec<Vec<f32>> = Vec::new();
        if !tx.frames.is_empty() {
            let mut x: Vec<f64> = Vec::new();
            for (pid, fc, pkts) in &tx.frames {
                let p = profile_by_id(*pid).ok_or_else(|| format!("unknown profile id {pid}"))?;
                x.extend(build_frame(p, *fc, pkts, self.cfg.center_hz)?);
            }
            parts.push(scale_to_peak(&x, level));
        }
        if tx.cw_id && self.cfg.cw_id {
            match cw_id_audio(&self.my_call, self.cfg.cw_wpm, self.cfg.center_hz, level) {
                Err(e) => self.log(&format!("CW ID skipped: {e}")),
                Ok(cw) => {
                    if !parts.is_empty() {
                        parts.push(vec![0.0; (CW_GAP_S * FS as f64) as usize]);
                    }
                    let cw: Vec<f64> = cw.iter().map(|&v| v as f64).collect();
                    parts.push(scale_to_peak(&cw, level));
                }
            }
        }
        Ok(parts.concat())
    }

    /// Build the held over's audio once. False: nothing to key (blocked, or empty and done).
    fn prepare_audio(&mut self) -> bool {
        let o = self.over.as_ref().expect("over");
        if o.audio_built {
            return true;
        }
        let tx = o.tx.clone();
        let audio = match self.build_audio(&tx) {
            Ok(a) => a,
            Err(e) => {
                self.block(&format!("could not build the audio: {e}"));
                return false;
            }
        };
        if audio.is_empty() {
            self.over = None;
            self.on_tx_done(tx.tx_id);
            return false;
        }
        let o = self.over.as_mut().expect("over");
        o.audio = audio;
        o.audio_built = true;
        true
    }

    /// Key up for the held over, whose audio [`Self::prepare_audio`] built.
    fn key(&mut self) -> bool {
        if let Some(e) = self.audio.error() {
            // a failed card plays nothing: keying would only send an empty carrier
            self.block(&format!("the sound card failed ({e}); not keying the transmitter"));
            return false;
        }
        let now = self.clock.now();
        self.keyed = true; // set first: any failure from here on un-keys
        self.audio_end = now;
        self.mute.push((now, None));
        if let Err(e) = self.rig.ptt(true) {
            self.rig_problem(format!("could not key the transmitter: {e}"));
            self.unkey();
            self.block(&format!("could not key the transmitter: {e}"));
            return false;
        }
        let lead = self.cfg.ptt_lead_ms as f64 / 1000.0;
        let o = self.over.as_mut().expect("over");
        o.state = OverState::Lead;
        o.deadline = now + lead;
        true
    }
}

impl Drop for Station {
    /// Never leave the transmitter keyed (also while unwinding).
    fn drop(&mut self) {
        self.close();
    }
}

fn own_key(h: &ImageHeader, tid: u8) -> OwnKey {
    (h.from_call.clone(), h.width, h.height, h.strip_count, tid.wrapping_sub(h.strip_index))
}

/// What a broadcast of a picture would send (the desktop Send tab's preview and estimate): the
/// same plan `send_broadcast` builds, without a station or a transmitter.
#[derive(Clone, Debug)]
pub struct BroadcastPlan {
    /// on-air seconds of the frames (no CW ID, no tail)
    pub seconds: f64,
    pub frames: usize,
    /// WebP bytes of the picture (all bands)
    pub bytes: usize,
    /// bands sent; 0 for one whole picture
    pub bands: usize,
    /// the picture as it goes out (prepared to the size preset, before WebP)
    pub prepared: RgbImage,
}

/// [`BroadcastPlan`] of a broadcast of `img` from `call` (the call only shapes the header).
pub fn plan_broadcast(
    img: &RgbImage,
    preset: SizePreset,
    quality: u8,
    profile_id: u8,
    redundancy: f64,
    strips: Option<u16>,
    call: &str,
) -> Result<BroadcastPlan, String> {
    let call = if call.is_empty() { "N0CALL" } else { call };
    let prepared = prepare_image(img, preset);
    let (s, _, bytes, bands) = build_prepared(&prepared, quality, profile_id, redundancy, strips, call, false)?;
    let prof = profile_by_id(profile_id).ok_or_else(|| format!("unknown profile id {profile_id}"))?;
    let frames = s.n_frames();
    Ok(BroadcastPlan { seconds: frames as f64 * frame_seconds(prof), frames, bytes, bands, prepared })
}

/// The broadcast session `send_broadcast` starts, and its READY detail text.
#[allow(clippy::too_many_arguments)]
fn build_broadcast(
    img: &RgbImage,
    preset: SizePreset,
    quality: u8,
    profile_id: u8,
    redundancy: f64,
    strips: Option<u16>,
    call: &str,
    cw_id: bool,
) -> Result<(BroadcastSender, String), String> {
    let img = prepare_image(img, preset);
    build_prepared(&img, quality, profile_id, redundancy, strips, call, cw_id).map(|(s, detail, _, _)| (s, detail))
}

/// [`build_broadcast`] of an already prepared picture; also returns the WebP bytes and bands.
#[allow(clippy::too_many_arguments)]
fn build_prepared(
    img: &RgbImage,
    quality: u8,
    profile_id: u8,
    redundancy: f64,
    strips: Option<u16>,
    call: &str,
    cw_id: bool,
) -> Result<(BroadcastSender, String, usize, usize), String> {
    let prof = profile_by_id(profile_id).ok_or_else(|| format!("unknown profile id {profile_id}"))?;
    let width = u16::try_from(img.width()).map_err(|_| "picture too wide".to_string())?;
    match strips {
        Some(rows) => {
            if !(1..=255).contains(&rows) {
                return Err("strips must be 1-255 rows".into());
            }
            // sent as horizontal strips so receivers can keep partial pictures
            let bands = encode_strips(img, quality, rows as u32);
            if bands.is_empty() || bands.iter().any(|b| b.is_empty()) {
                return Err("could not encode the picture".into());
            }
            let count = bands.len();
            if count > 255 {
                return Err(format!("{count} strips: at most 255 (use taller strips)"));
            }
            let base = striped_base_id(&bands);
            let headers: Vec<ImageHeader> = bands
                .iter()
                .enumerate()
                .map(|(i, b)| strip_header(call, base, i as u8, count as u8, prof.id, width, b.len(), rows))
                .collect();
            let s = BroadcastSender::striped(call, &bands, &headers, redundancy, cw_id)?;
            let bytes: usize = bands.iter().map(|b| b.len()).sum();
            let detail = format!(
                "broadcast {}x{}, {count} strips, {bytes} bytes, {}, {} frames",
                img.width(),
                count * rows as usize,
                prof.name,
                s.n_frames()
            );
            Ok((s, detail, bytes, count))
        }
        None => {
            let webp = compress_webp(img, quality);
            if webp.is_empty() {
                return Err("could not encode the picture".into());
            }
            let height = u16::try_from(img.height()).map_err(|_| "picture too tall".to_string())?;
            let tid = whole_transfer_id(&webp);
            let header = ImageHeader {
                from_call: call.to_string(),
                to_call: "CQ".into(),
                transfer_id: tid,
                profile_id: prof.id,
                width,
                height,
                length: webp.len() as u32,
                strip_index: 0,
                strip_count: 0,
            };
            let s = BroadcastSender::new(call, tid as u32, &webp, &header, redundancy, cw_id)?;
            let detail =
                format!("broadcast {}x{}, {} bytes, {}, {} frames", width, height, webp.len(), prof.name, s.n_frames());
            Ok((s, detail, webp.len(), 0))
        }
    }
}
