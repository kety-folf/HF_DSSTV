//! The station thread: owns the [`Station`], its rig and its sound card, polls every
//! [`POLL`], and talks to the UI only through channels ([`Command`] in, [`WorkerMsg`] out).
//!
//! PTT safety (spec: "PTT after a panic"):
//! - The worker's state ([`Worker`]) un-keys in `Drop` (station `close()`, then
//!   `release_ptt` on the rig, each inside `catch_unwind`), so a panic anywhere on the station
//!   thread un-keys while it unwinds, and the thread ends.
//! - A rig driver that panics is not trusted again: the station catches the panic itself, but
//!   the rig's lock is then poisoned and the worker ends the thread on purpose (unwinding
//!   through the drop guard).
//! - [`Watchdog`] (UI side): if the thread ends without being told to, the UI makes a fresh
//!   rig from the config and sends `ptt(false)` once (then `close()`), on a helper thread so
//!   the UI never waits on a serial port.
//! - [`WorkerHandle`]'s `Drop` sends [`Command::Shutdown`] and joins with a bounded wait.
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use hfcore::session::profile_select::Family;
use hfstation::config::StationConfig;
use hfstation::engine::{Station, MODE_POLL_S, SEGMENT_HALF_BW_HZ};
use hfstation::events::StationEvent;
use hfstation::picture::SizePreset;
use hfstation::ports::{release_ptt, AudioPort, Rig, RigError, WallClock};
use hfstation::segments::{check_segment, load_segments, sideband_of, GuardResult, SegmentTable, NO_READOUT};
use hfstation::arq::ArqFactory;
use hfstation::state::{load_busy_floor, save_busy_floor};
use image::RgbImage;

use crate::files::{export_transmission, ExportJob, FileResult};

/// Station poll period.
pub const POLL: Duration = Duration::from_millis(20);
/// How often a [`Snapshot`] goes to the UI.
pub const SNAPSHOT_EVERY: Duration = Duration::from_millis(100);
/// How long [`WorkerHandle`]'s `Drop` waits for the thread.
pub const JOIN_WAIT: Duration = Duration::from_secs(3);
/// How often the busy floor is saved (as the CLI).
pub const FLOOR_SAVE_EVERY: Duration = Duration::from_secs(60);

/// Opens the sound card and the rig for a config (runs on the station thread).
pub type Devices = Result<(Box<dyn AudioPort>, Box<dyn Rig>), String>;

pub enum Command {
    /// Broadcast a picture (already loaded; preparing and encoding run on the station thread).
    Send { image: RgbImage, preset: SizePreset, quality: u8, profile_id: u8, redundancy: f64, strips: Option<u16> },
    /// Export the transmission as a WAV file (Python's File > Export) with the current
    /// config's callsign, redundancy and centre; runs on its own thread.
    SendToFile { image: PathBuf, out: PathBuf, preset: SizePreset, quality: u8, profile: String },
    /// Connected call: send the picture at `path` to `call` (the sender session).
    Connect { call: String, path: PathBuf, preset: SizePreset, quality: u8, family: Family },
    /// The operator answers the incoming call (ask mode).
    AcceptIncoming,
    DeclineIncoming,
    Abort,
    SendBusyAnyway,
    SetIgnoreBandplan(bool),
    ReseedBusy,
    DiscardOwn,
    /// New settings: the station is rebuilt (devices reopened) when no transfer runs.
    ApplySettings(StationConfig),
    Shutdown,
}

/// The connected session the station is in (or the last one that ended), for the top bar chip
/// and the incoming-call box.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionView {
    /// sender | receiver
    pub role: String,
    /// the session's state name (e.g. CONNECTING, PENDING_USER, DONE, FAILED)
    pub state: String,
    /// the other station's callsign ("" until known)
    pub peer: String,
    /// the station's detail line for the state
    pub detail: String,
}

/// The last decoded frame (monitor view, waterfall label).
#[derive(Clone, Debug, PartialEq)]
pub struct FrameSeen {
    pub profile: String,
    pub snr_db: f64,
    pub offset_hz: f64,
    pub cells: Vec<[f32; 2]>,
    /// codewords of the frame that passed their check, of `codewords`
    pub codewords_ok: usize,
    pub codewords: usize,
}

/// What the top bar, waterfall and status bar show.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub station_on: bool,
    pub keyed: bool,
    /// an un-key failed; the transmitter may still be keyed
    pub ptt_stuck: bool,
    pub transmitting: bool,
    pub session_active: bool,
    pub busy_ready: bool,
    pub busy: bool,
    pub busy_for_s: f64,
    pub freq_hz: Option<f64>,
    pub mode: Option<String>,
    pub rig_ok: bool,
    pub ignore_bandplan: bool,
    /// the segment check of the current dial frequency
    pub bandplan: GuardResult,
    /// waterfall rows since the last snapshot (256 bins, 0-4 kHz)
    pub spectrum_rows: Vec<Vec<u8>>,
    pub last_frame: Option<FrameSeen>,
    /// (seconds played, total) of the over on the air
    pub tx_progress: Option<(f64, f64)>,
    pub settings_pending: bool,
    /// milliseconds the station poll took per second
    pub decode_ms_per_s: f64,
    /// sound-card input level since the last snapshot, rms dBFS (`None`: no samples)
    pub input_level_db: Option<f64>,
    /// the current (or last ended) connected session
    pub session: Option<SessionView>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Snapshot {
            station_on: false,
            keyed: false,
            ptt_stuck: false,
            transmitting: false,
            session_active: false,
            busy_ready: false,
            busy: false,
            busy_for_s: 0.0,
            freq_hz: None,
            mode: None,
            rig_ok: false,
            ignore_bandplan: false,
            bandplan: GuardResult { ok: true, reason: NO_READOUT.into() },
            spectrum_rows: Vec::new(),
            last_frame: None,
            tx_progress: None,
            settings_pending: false,
            decode_ms_per_s: 0.0,
            input_level_db: None,
            session: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkerMsg {
    Event(StationEvent),
    Snapshot(Snapshot),
    /// The station runs (`rig`: the backend name).
    StationOn { rig: String },
    /// Sending and receiving are off (devices could not be opened, bad settings).
    StationOff { reason: String },
    /// Settings arrived while a transfer runs; they apply when it ends.
    SettingsDeferred,
    /// The station was rebuilt with this config (the watchdog opens its rig).
    SettingsApplied(StationConfig),
    /// The station thread's final un-key on stop: `Ok` once `ptt(false)` succeeded.
    Unkeyed(Result<(), String>),
    /// The station thread stopped with no station (so no rig) open: nothing it could have keyed.
    /// A station closed earlier reported its own un-key then.
    NoRig,
    CommandFailed { what: String, error: String },
    FileDone(FileResult),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- shared rig
/// The rig, shared by the station and the worker (frequency/mode readout, the drop guard).
/// If the driver panics inside a call, the lock is poisoned; [`SharedRig::poisoned`] says so.
#[derive(Clone)]
struct SharedRig {
    rig: Arc<Mutex<Box<dyn Rig>>>,
    name: String,
}

impl SharedRig {
    fn new(rig: Box<dyn Rig>) -> Self {
        let name = rig.name().to_string();
        SharedRig { rig: Arc::new(Mutex::new(rig)), name }
    }

    fn poisoned(&self) -> bool {
        self.rig.is_poisoned()
    }
}

impl Rig for SharedRig {
    fn name(&self) -> &str {
        &self.name
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        lock(&self.rig).ptt(on)
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        lock(&self.rig).get_freq()
    }
    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        lock(&self.rig).set_freq(hz)
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        lock(&self.rig).get_mode()
    }
    fn close(&mut self) {
        lock(&self.rig).close()
    }
}

// ---------------------------------------------------------------- input level
/// Sum of squares of the captured samples since the last snapshot.
#[derive(Default)]
struct Level {
    sum: f64,
    n: usize,
}

/// The sound card, with its input level measured for the Settings meter (the station still
/// gets every sample unchanged).
struct Metered {
    audio: Box<dyn AudioPort>,
    level: Arc<Mutex<Level>>,
}

impl AudioPort for Metered {
    fn read(&mut self) -> Vec<f32> {
        let x = self.audio.read();
        let mut l = lock(&self.level);
        for v in x.iter().filter(|v| v.is_finite()) {
            l.sum += f64::from(*v) * f64::from(*v);
            l.n += 1;
        }
        x
    }
    fn play(&mut self, s: Vec<f32>) {
        self.audio.play(s)
    }
    fn is_playing(&self) -> bool {
        self.audio.is_playing()
    }
    fn stop(&mut self) {
        self.audio.stop()
    }
    fn error(&self) -> Option<String> {
        self.audio.error()
    }
}

/// rms dBFS since the last take (`None`: no samples), and reset.
fn take_level_db(l: &Mutex<Level>) -> Option<f64> {
    let mut l = lock(l);
    let out = (l.n > 0).then(|| 20.0 * (l.sum / l.n as f64).sqrt().max(1e-10).log10());
    *l = Level::default();
    out
}

// ---------------------------------------------------------------- handle
pub struct WorkerHandle {
    pub tx: Sender<Command>,
    pub rx: Receiver<WorkerMsg>,
    join: Option<JoinHandle<()>>,
    stopping: bool,
    disconnected: bool,
}

impl WorkerHandle {
    /// Send a command; `false` if the station thread is gone.
    pub fn send(&self, c: Command) -> bool {
        self.tx.send(c).is_ok()
    }

    /// The next message, if any (never blocks).
    pub fn try_recv(&mut self) -> Option<WorkerMsg> {
        match self.rx.try_recv() {
            Ok(m) => Some(m),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.disconnected = true;
                None
            }
        }
    }

    /// Wait up to `t` for the next message (tests).
    pub fn recv_timeout(&mut self, t: Duration) -> Option<WorkerMsg> {
        match self.rx.recv_timeout(t) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                self.disconnected = true;
                None
            }
        }
    }

    /// The thread has ended (or its channel closed) without [`WorkerHandle::shutdown`].
    pub fn died(&self) -> bool {
        !self.stopping && (self.disconnected || self.join.as_ref().is_none_or(|j| j.is_finished()))
    }

    /// The thread has ended.
    pub fn finished(&self) -> bool {
        self.join.as_ref().is_none_or(|j| j.is_finished())
    }

    /// Send [`Command::Shutdown`] and wait (once) up to `wait` for the thread and its final
    /// un-key report. Messages read meanwhile are dropped.
    pub fn shutdown(&mut self, wait: Duration) -> StopOutcome {
        self.stopping = true;
        let _ = self.tx.send(Command::Shutdown);
        let deadline = Instant::now() + wait;
        let mut unkey = None;
        while Instant::now() < deadline {
            match self.rx.recv_timeout(Duration::from_millis(5)) {
                Ok(WorkerMsg::Unkeyed(r)) => unkey = Some(Some(r)),
                Ok(WorkerMsg::NoRig) => unkey = Some(None),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.disconnected = true;
                    break;
                }
            }
            if unkey.is_some() && self.finished() {
                break;
            }
        }
        let ended = self.disconnected || self.finished();
        if let Some(j) = self.join.take() {
            if j.is_finished() {
                let _ = j.join();
            }
            // else: stuck in rig I/O; stopping keeps Drop from waiting for it again
        }
        match unkey {
            Some(Some(Ok(()))) => StopOutcome::Unkeyed,
            Some(Some(Err(e))) => StopOutcome::UnkeyFailed(e),
            Some(None) => StopOutcome::NoRig,
            // no report from a thread that has ended: it died earlier and cannot key again
            None if ended => StopOutcome::Gone,
            None => StopOutcome::NoReport,
        }
    }
}

/// How the station thread's stop went.
#[derive(Clone, Debug, PartialEq)]
pub enum StopOutcome {
    /// ptt(false) succeeded
    Unkeyed,
    /// no station (so no rig) was open when it stopped: nothing to un-key
    NoRig,
    UnkeyFailed(String),
    /// the thread had already ended without reporting (it died): it cannot key again
    Gone,
    /// the thread did not report in time and may still be running (stuck in rig I/O)
    NoReport,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        if !self.stopping {
            self.shutdown(JOIN_WAIT);
        }
    }
}

/// What the PTT state is after [`stop_and_unkey`]: `ok` only when an un-key was confirmed.
#[derive(Clone, Debug, PartialEq)]
pub struct StopReport {
    pub ok: bool,
    pub text: String,
}

/// Stop the station thread; if its un-key failed or it did not answer, send `ptt(false)` once
/// through a fresh rig (bounded by `wait` too). The text says the true outcome.
pub fn stop_and_unkey(
    handle: Option<WorkerHandle>,
    make_rig: impl FnOnce() -> Result<Box<dyn Rig>, String> + Send + 'static,
    wait: Duration,
) -> StopReport {
    let handle_outcome = handle.map(|mut h| h.shutdown(wait));
    let why = match handle_outcome.clone() {
        None => "the station thread had already stopped".to_string(),
        Some(o) => match o {
            StopOutcome::Unkeyed => return StopReport { ok: true, text: "station stopped; PTT released".into() },
            StopOutcome::NoRig => {
                return StopReport { ok: true, text: "station stopped; no rig was open, so nothing was keyed".into() }
            }
            StopOutcome::UnkeyFailed(e) => format!("the station could not un-key ({e})"),
            StopOutcome::Gone => "the station thread had already stopped without reporting".to_string(),
            StopOutcome::NoReport => "the station thread did not stop in time".to_string(),
        },
    };
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new().name("hf-ptt-release".into()).spawn(move || {
        let r = catch_unwind(AssertUnwindSafe(|| unkey_with(make_rig))).unwrap_or_else(|_| Err("the rig driver panicked".into()));
        let _ = tx.send(r);
    });
    let late = matches!(handle_outcome, Some(StopOutcome::NoReport));
    match rx.recv_timeout(wait) {
        // the late worker is still alive and could key after this: do not call it safe
        Ok(Ok(())) if late => StopReport {
            ok: false,
            text: format!("{why}; PTT off was sent through a new rig connection, but the station thread is still running. CHECK THE RADIO BY HAND."),
        },
        Ok(Ok(())) => StopReport { ok: true, text: format!("{why}; PTT off was sent through a new rig connection") },
        Ok(Err(e)) => StopReport {
            ok: false,
            text: format!("{why}, and PTT off through a new rig connection failed ({e}). UN-KEY THE RADIO BY HAND."),
        },
        Err(_) => StopReport {
            ok: false,
            text: format!("{why}, and the new rig connection did not answer. UN-KEY THE RADIO BY HAND."),
        },
    }
}
// ---------------------------------------------------------------- watchdog
/// UI side: un-keys through a fresh rig, once, when the station thread dies.
#[derive(Default)]
pub struct Watchdog {
    fired: bool,
    result: Option<Receiver<String>>,
    thread: Option<JoinHandle<()>>,
    /// The un-key outcome, kept after [`Watchdog::take_result`] handed it out.
    outcome: Option<String>,
}

/// What the watchdog reports after a clean un-key.
pub const WATCHDOG_OK: &str = "The station stopped after an internal error. PTT off was sent to the rig \
                               through a new connection. Sending and receiving are off: restart HF DSSTV.";

impl Watchdog {
    pub fn new() -> Self {
        Watchdog::default()
    }

    pub fn fired(&self) -> bool {
        self.fired
    }

    /// If `w` died, make a rig with `make_rig` and send `ptt(false)` once, then `close()`
    /// (on a helper thread). Returns `true` the one time it fires.
    pub fn check(
        &mut self,
        w: &WorkerHandle,
        make_rig: impl FnOnce() -> Result<Box<dyn Rig>, String> + Send + 'static,
    ) -> bool {
        if self.fired || !w.died() {
            return false;
        }
        self.fired = true;
        let (tx, rx) = mpsc::channel();
        self.result = Some(rx);
        self.thread = std::thread::Builder::new()
            .name("hf-ptt-watchdog".into())
            .spawn(move || {
                let r = catch_unwind(AssertUnwindSafe(|| unkey_with(make_rig)));
                let msg = r.unwrap_or_else(|_| Err("the rig driver panicked".into()));
                let _ = tx.send(match msg {
                    Ok(()) => WATCHDOG_OK.to_string(),
                    Err(e) => format!(
                        "The station stopped after an internal error and PTT off could not be sent ({e}). \
                         UN-KEY THE RADIO BY HAND, then restart HF DSSTV."
                    ),
                });
            })
            .ok();
        true
    }

    /// The un-key outcome once the helper thread is done (never blocks).
    pub fn take_result(&mut self) -> Option<String> {
        let r = self.result.as_ref()?.try_recv().ok();
        if r.is_some() {
            self.result = None;
            self.outcome.clone_from(&r);
        }
        r
    }

    /// Wait for the helper thread and return its outcome (tests).
    pub fn wait(&mut self) -> Option<String> {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.take_result()
    }

    /// Once it fired: wait for its un-key and say whether PTT off was confirmed (`None`: no
    /// outcome, e.g. the helper thread could not start).
    pub fn confirmed(&mut self) -> Option<bool> {
        if !self.fired {
            return None;
        }
        self.wait();
        self.outcome.as_deref().map(|o| o == WATCHDOG_OK)
    }
}

fn unkey_with(make_rig: impl FnOnce() -> Result<Box<dyn Rig>, String>) -> Result<(), String> {
    let mut rig = make_rig()?;
    let r = rig.ptt(false).map_err(|e| e.to_string());
    rig.close();
    r
}

// ---------------------------------------------------------------- spawn
pub struct WorkerOptions {
    /// `state.json` for the busy floor (`None`: not loaded or saved).
    pub state_path: Option<PathBuf>,
}

impl Default for WorkerOptions {
    fn default() -> Self {
        WorkerOptions { state_path: Some(hfstation::state::default_state_path()) }
    }
}

/// Start the station thread with `cfg`; `factory` opens the sound card and the rig (also
/// again for [`Command::ApplySettings`]).
pub fn spawn_worker(
    cfg: StationConfig,
    factory: impl FnMut(&StationConfig) -> Devices + Send + 'static,
) -> WorkerHandle {
    spawn_worker_with(cfg, factory, WorkerOptions::default())
}

pub fn spawn_worker_with(
    cfg: StationConfig,
    factory: impl FnMut(&StationConfig) -> Devices + Send + 'static,
    opts: WorkerOptions,
) -> WorkerHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    let join = std::thread::Builder::new()
        .name("hf-station".into())
        .spawn(move || {
            let mut w = Worker::new(cfg, Box::new(factory), msg_tx, opts);
            w.run(&cmd_rx);
        })
        .ok();
    WorkerHandle { tx: cmd_tx, rx: msg_rx, join, stopping: false, disconnected: false }
}

// ---------------------------------------------------------------- worker
struct Worker {
    cfg: StationConfig,
    factory: Box<dyn FnMut(&StationConfig) -> Devices + Send>,
    out: Sender<WorkerMsg>,
    opts: WorkerOptions,
    station: Option<Station>,
    rig: Option<SharedRig>,
    segments: Option<SegmentTable>,
    pending: Option<StationConfig>,
    snap: Snapshot,
    next_rig_poll: Instant,
    next_snapshot: Instant,
    next_floor_save: Instant,
    load_window: (Instant, Duration),
    level: Arc<Mutex<Level>>,
}

impl Worker {
    fn new(
        cfg: StationConfig,
        factory: Box<dyn FnMut(&StationConfig) -> Devices + Send>,
        out: Sender<WorkerMsg>,
        opts: WorkerOptions,
    ) -> Self {
        let now = Instant::now();
        Worker {
            cfg,
            factory,
            out,
            opts,
            station: None,
            rig: None,
            segments: None,
            pending: None,
            snap: Snapshot::default(),
            next_rig_poll: now,
            next_snapshot: now,
            next_floor_save: now + FLOOR_SAVE_EVERY,
            load_window: (now, Duration::ZERO),
            level: Arc::new(Mutex::new(Level::default())),
        }
    }

    fn send(&self, m: WorkerMsg) {
        let _ = self.out.send(m);
    }

    fn fail(&self, what: &str, error: impl Into<String>) {
        self.send(WorkerMsg::CommandFailed { what: what.into(), error: error.into() });
    }

    fn run(&mut self, cmds: &Receiver<Command>) {
        self.start();
        let mut next = Instant::now();
        loop {
            loop {
                match cmds.try_recv() {
                    Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => return, // Drop un-keys
                    Ok(c) => self.command(c),
                    Err(TryRecvError::Empty) => break,
                }
            }
            self.tick();
            next += POLL;
            let now = Instant::now();
            if next > now {
                // wake early for a command (Abort must not wait a whole poll)
                match cmds.recv_timeout(next - now) {
                    Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                    Ok(c) => self.command(c),
                    Err(RecvTimeoutError::Timeout) => {}
                }
            } else {
                next = now;
            }
        }
    }

    /// Open the devices and build the station for `self.cfg`; on failure the station is off.
    fn start(&mut self) {
        match self.build() {
            Ok(()) => {
                let name = self.rig.as_ref().map(|r| r.name.clone()).unwrap_or_default();
                self.next_rig_poll = Instant::now();
                self.send(WorkerMsg::StationOn { rig: name });
            }
            Err(reason) => self.send(WorkerMsg::StationOff { reason }),
        }
        self.snap.station_on = self.station.is_some();
    }

    fn build(&mut self) -> Result<(), String> {
        let segments = load_segments(self.cfg.segments_file.as_deref().map(std::path::Path::new)).map_err(|e| {
            format!("cannot read the segments file {}: {e}", self.cfg.segments_file.as_deref().unwrap_or("(packaged)"))
        })?;
        let (audio, rig) = (self.factory)(&self.cfg)?;
        let audio = Box::new(Metered { audio, level: self.level.clone() });
        let rig = SharedRig::new(rig);
        let floor = self.opts.state_path.as_deref().and_then(load_busy_floor);
        // The rig is shared before Station::new so a failure there still un-keys and closes it.
        self.rig = Some(rig.clone());
        let station = Station::new(
            self.cfg.clone(),
            audio,
            Box::new(rig),
            Box::new(WallClock::new()),
            segments.clone(),
            Box::new(ArqFactory::for_station(&self.cfg)),
            floor,
        )?;
        self.segments = Some(segments);
        self.station = Some(station);
        Ok(())
    }

    /// Close the station (un-key), save the floor, un-key the rig again and close it.
    /// Never panics (it also runs while unwinding).
    /// Returns the un-key outcome (`None`: no rig was open).
    fn stop_station(&mut self) -> Option<Result<(), String>> {
        if let Some(mut st) = self.station.take() {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                st.close();
                let floor = st.busy_floor_db();
                let events = st.take_events();
                drop(st); // the sound card closes here
                for ev in events {
                    self.send(WorkerMsg::Event(ev));
                }
                if let (Some(p), Some(f)) = (self.opts.state_path.as_deref(), floor) {
                    save_busy_floor(p, Some(f));
                }
            }));
        }
        let outcome = self.rig.take().map(|mut rig| {
            // hamlib / flrig do not un-key on drop: un-key explicitly
            let r = catch_unwind(AssertUnwindSafe(|| release_ptt(&mut rig).map_err(|e| e.to_string())))
                .unwrap_or_else(|_| Err("the rig driver panicked".into()));
            let _ = catch_unwind(AssertUnwindSafe(|| rig.close()));
            r
        });
        self.snap.station_on = false;
        self.snap.keyed = false;
        self.snap.transmitting = false;
        self.snap.session_active = false;
        outcome
    }

    fn command(&mut self, c: Command) {
        match c {
            Command::ApplySettings(cfg) => {
                self.pending = Some(cfg);
                if self.busy_transferring() {
                    self.send(WorkerMsg::SettingsDeferred);
                } else {
                    self.apply_pending();
                }
                return;
            }
            Command::SendToFile { image, out, preset, quality, profile } => {
                if self.cfg.callsign.is_empty() {
                    self.fail("export", "set your callsign in Settings first");
                    return;
                }
                let job = ExportJob {
                    image,
                    out,
                    call: self.cfg.callsign.clone(),
                    profile,
                    preset,
                    quality,
                    redundancy: self.cfg.redundancy,
                    center_hz: self.cfg.center_hz,
                };
                let tx = self.out.clone();
                let started = std::thread::Builder::new()
                    .name("hf-export".into())
                    .spawn(move || {
                        let _ = tx.send(WorkerMsg::FileDone(export_transmission(&job)));
                    });
                if let Err(e) = started {
                    self.fail("export", format!("could not start the export: {e}"));
                }
                return;
            }
            Command::Shutdown => return, // handled by run()
            _ => {}
        }
        let Some(st) = self.station.as_mut() else {
            self.fail("station", "the station is off");
            return;
        };
        match c {
            Command::Send { image, preset, quality, profile_id, redundancy, strips } => {
                if let Err(e) = st.send_broadcast(&image, preset, quality, profile_id, redundancy, strips) {
                    self.fail("send", e);
                }
            }
            Command::Connect { call, path, preset, quality, family } => {
                match st.connect(&call, &path, preset, quality, family) {
                    Ok(()) => {
                        self.snap.session = Some(SessionView {
                            role: "sender".into(),
                            state: "CONNECTING".into(),
                            peer: call.trim().to_uppercase(),
                            detail: String::new(),
                        });
                    }
                    Err(e) => self.fail("connect", e),
                }
            }
            Command::AcceptIncoming => st.accept_incoming(),
            Command::DeclineIncoming => st.decline_incoming(),
            Command::Abort => st.abort(),
            Command::SendBusyAnyway => st.send_busy_anyway_once(),
            Command::SetIgnoreBandplan(on) => st.set_ignore_bandplan(on),
            Command::ReseedBusy => st.reseed_busy(),
            Command::DiscardOwn => {
                if !st.discard_own_picture() {
                    self.fail("discard", "no own-callsign picture is held");
                }
            }
            Command::ApplySettings(_) | Command::SendToFile { .. } | Command::Shutdown => {}
        }
        self.forward_events();
    }

    /// A transfer runs (session active, over held or on the air, or PTT keyed).
    fn busy_transferring(&self) -> bool {
        self.station.as_ref().is_some_and(|s| s.role().is_some() || s.transmitting() || s.keyed())
    }

    fn apply_pending(&mut self) {
        let Some(cfg) = self.pending.take() else { return };
        let was_off = self.station.as_ref().is_some_and(Station::ignore_bandplan);
        if let Some(Err(e)) = self.stop_station() {
            self.send(WorkerMsg::Event(StationEvent::RigProblem { message: format!("could not un-key before restarting: {e}") }));
        }
        self.cfg = cfg;
        self.start();
        if was_off && !self.station.as_ref().is_some_and(Station::ignore_bandplan) {
            // as Python: a rebuilt station starts with the check on
            self.send(WorkerMsg::Event(StationEvent::Log(
                "band plan check is back ON: the station was restarted, so the 'Ignore band plan' override was cleared"
                    .into(),
            )));
        }
        self.send(WorkerMsg::SettingsApplied(self.cfg.clone()));
    }

    fn forward_events(&mut self) {
        let Some(st) = self.station.as_mut() else { return };
        for ev in st.take_events() {
            match &ev {
                StationEvent::FrameSeen { profile, snr_db, offset_hz, cells, codewords_ok, codewords } => {
                    self.snap.last_frame = Some(FrameSeen {
                        profile: profile.clone(),
                        snr_db: *snr_db,
                        offset_hz: *offset_hz,
                        cells: cells.clone(),
                        codewords_ok: *codewords_ok,
                        codewords: *codewords,
                    });
                }
                StationEvent::TxAudioProgress { done_s, total_s } => self.snap.tx_progress = Some((*done_s, *total_s)),
                StationEvent::TxFinished { .. } => self.snap.tx_progress = None,
                StationEvent::RigProblem { .. } => self.snap.rig_ok = false,
                StationEvent::SessionUpdate { role, state, detail } if role == "sender" || role == "receiver" => {
                    let peer = self.snap.session.as_ref().map(|s| s.peer.clone()).unwrap_or_default();
                    self.snap.session = Some(SessionView {
                        role: role.clone(),
                        state: state.clone(),
                        peer,
                        detail: detail.clone(),
                    });
                }
                StationEvent::IncomingConnect { from } => {
                    self.snap.session = Some(SessionView {
                        role: "receiver".into(),
                        state: "PENDING_USER".into(),
                        peer: from.clone(),
                        detail: String::new(),
                    });
                }
                StationEvent::RxProgress { from, .. } => {
                    if let Some(s) = self.snap.session.as_mut() {
                        s.peer = from.clone();
                    }
                }
                StationEvent::TxProgress { to, .. } => {
                    if let Some(s) = self.snap.session.as_mut() {
                        s.peer = to.clone();
                    }
                }
                _ => {}
            }
            let _ = self.out.send(WorkerMsg::Event(ev));
        }
    }

    fn tick(&mut self) {
        let Some(st) = self.station.as_mut() else { return };
        let t0 = Instant::now();
        st.poll();
        self.note_load(t0.elapsed());
        if self.rig.as_ref().is_some_and(SharedRig::poisoned) {
            // The station caught the driver's panic, but a rig that panicked is not trusted
            // again: end the thread (the drop guard un-keys; the UI watchdog then reopens the
            // rig just to un-key, as Android's PttCrashGuard).
            self.forward_events();
            panic!("the rig driver panicked; the station thread stops");
        }
        self.forward_events();
        let now = Instant::now();
        if self.pending.is_some() && !self.busy_transferring() {
            self.apply_pending();
            return;
        }
        if now >= self.next_rig_poll && !self.busy_transferring_keyed() {
            self.next_rig_poll = now + Duration::from_secs_f64(MODE_POLL_S);
            self.poll_rig();
        }
        if let Some(st) = self.station.as_mut() {
            self.snap.spectrum_rows.extend(st.spectrum_rows());
        }
        if now >= self.next_floor_save {
            self.next_floor_save = now + FLOOR_SAVE_EVERY;
            if let (Some(p), Some(f)) = (self.opts.state_path.as_deref(), self.station.as_ref().and_then(Station::busy_floor_db)) {
                save_busy_floor(p, Some(f));
            }
        }
        if now >= self.next_snapshot {
            self.next_snapshot = now + SNAPSHOT_EVERY;
            self.send_snapshot();
        }
    }

    /// Keyed or an over on the air: no rig readout then (as the engine's mode check).
    fn busy_transferring_keyed(&self) -> bool {
        self.station.as_ref().is_some_and(|s| s.transmitting() || s.keyed())
    }

    fn note_load(&mut self, d: Duration) {
        let (start, sum) = &mut self.load_window;
        *sum += d;
        let span = start.elapsed();
        if span >= Duration::from_secs(1) {
            self.snap.decode_ms_per_s = sum.as_secs_f64() * 1000.0 / span.as_secs_f64();
            *start = Instant::now();
            *sum = Duration::ZERO;
        }
    }

    /// Read the dial frequency and mode for the top bar and the band-plan badge.
    fn poll_rig(&mut self) {
        let Some(rig) = self.rig.as_mut() else { return };
        let freq = rig.get_freq();
        let mode = rig.get_mode();
        self.snap.rig_ok = freq.is_ok() && mode.is_ok();
        self.snap.freq_hz = freq.ok().flatten().filter(|f| f.is_finite());
        self.snap.mode = mode.ok().flatten();
        if let Some(seg) = &self.segments {
            let sb = sideband_of(self.snap.mode.as_deref());
            self.snap.bandplan = check_segment(seg, self.snap.freq_hz, sb, self.cfg.center_hz, SEGMENT_HALF_BW_HZ);
        }
    }

    fn send_snapshot(&mut self) {
        if let Some(st) = self.station.as_ref() {
            let b = st.busy_detector();
            self.snap.station_on = true;
            self.snap.keyed = st.keyed();
            self.snap.ptt_stuck = st.ptt_stuck();
            self.snap.transmitting = st.transmitting();
            self.snap.session_active = st.role().is_some();
            self.snap.busy_ready = b.ready();
            self.snap.busy = b.ready() && b.is_busy();
            self.snap.busy_for_s = b.busy_for_s();
            self.snap.ignore_bandplan = st.ignore_bandplan();
        }
        self.snap.input_level_db = take_level_db(&self.level);
        self.snap.settings_pending = self.pending.is_some();
        let mut s = self.snap.clone();
        s.spectrum_rows = std::mem::take(&mut self.snap.spectrum_rows);
        self.send(WorkerMsg::Snapshot(s));
    }
}

impl Drop for Worker {
    /// The drop guard: runs on Shutdown and while a panic unwinds the station thread.
    fn drop(&mut self) {
        let r = catch_unwind(AssertUnwindSafe(|| self.stop_station())).unwrap_or_else(|_| Some(Err("panic while stopping".into())));
        // no station open: nothing this thread could have keyed (a station closed earlier
        // reported its own un-key); a panic while stopping is still an un-key failure
        self.send(match r {
            Some(r) => WorkerMsg::Unkeyed(r),
            None => WorkerMsg::NoRig,
        });
    }
}
