//! `listen` and `send`: run a [`Station`] live (port of `hf_dsstv/station/live.py`).
//!
//! The parts the loop needs from the outside (rig, sound card, clock, sleeping, key presses) come
//! through [`Env`], so the tests drive the real loop with a fake rig, `MemoryAudio` and a manual
//! clock, and never touch hardware. Output goes through [`Io`] for the same reason.
//!
//! Exit codes: 0 done (or `listen` stopped); 1 bad config, rig or sound-card error, or an internal
//! error (one line on stderr); 2 the transfer failed or `max_s` ran out; 3 blocked by a guard
//! (band segment); 130 `send` interrupted with Ctrl+C.
//!
//! PTT safety: nothing here keys a rig. Every over goes through the [`Station`] (mode, segment
//! and busy guards, lead and tail, un-key). Ctrl+C sets a counter the loop checks every poll; the
//! loop then calls `Station::abort()` (audio stopped, un-keyed at once), and `Station::close()`
//! un-keys again on every way out, a panic included.
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use hfcore::link::callsign::normalize;
use hfcore::modem::params::profile_by_name;
use hfcore::session::profile_select::{Family, DEFAULT_FAMILY};
use hfstation::config::{effective_rx_dir, Backend, StationConfig};
use hfstation::engine::{Station, FREQ_READ_FAILED};
use hfstation::events::StationEvent;
use hfstation::picture::{load_image, SizePreset};
use hfstation::ports::{AudioPort, Clock, Rig, RigError};
use hfstation::segments::load_segments;
use hfstation::arq::ArqFactory;
use hfstation::state::{load_busy_floor, save_busy_floor};

pub const POLL_S: f64 = 0.05; // <= 100 ms: the engine's half-duplex mute margin assumes it
pub const LEVEL_EVERY_S: f64 = 5.0;
pub const FLOOR_SAVE_EVERY_S: f64 = 60.0;
/// Python `STRIP_ROWS`: a broadcast is sent as 16-row bands.
pub const BROADCAST_STRIP_ROWS: u16 = 16;
pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_FAILED: i32 = 2;
pub const EXIT_BLOCKED: i32 = 3;
pub const EXIT_ABORTED: i32 = 130;
pub const KEYS_HELP: &str = "keys: R relearn the noise floor, O send the next over despite the guards, \
                             A accept / D decline an incoming call, Ctrl+C stop";
const RIG_BLOCKS: [&str; 4] = ["could not key", "transmit failed", "could not build", FREQ_READ_FAILED];
pub const PTT_STUCK_MSG: &str = "the transmitter may still be keyed: un-key the radio by hand \
                                 (check the PTT / rig connection)";

/// True while the live loop runs: only then does Ctrl+C mean "abort and un-key" (the loop polls
/// the counter); otherwise the tool's other commands end at once on Ctrl+C.
pub static LIVE_ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Listen,
    Send,
    /// Send a picture to one station (connected mode).
    Connect,
}

pub struct Opts {
    pub image: Option<String>,
    pub preset: SizePreset,
    pub quality: u8,
    /// `listen`: stop after this many seconds.
    pub seconds: Option<f64>,
    pub max_s: Option<f64>,
    /// `connect`: the callee's callsign (as typed).
    pub callsign: Option<String>,
    /// `connect`: the family offered in the CONNECT.
    pub family: Family,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            image: None,
            preset: SizePreset::Qvga,
            quality: 60,
            seconds: None,
            max_s: None,
            callsign: None,
            family: DEFAULT_FAMILY,
        }
    }
}

/// Where the lines go.
pub trait Io {
    fn out(&self, line: &str);
    fn err(&self, line: &str);
}

pub struct StdIo;

impl Io for StdIo {
    fn out(&self, line: &str) {
        println!("{line}");
    }
    fn err(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// The outside world of the live station.
pub trait Env {
    fn make_rig(&self, cfg: &StationConfig) -> Result<Box<dyn Rig>, String>;
    fn make_audio(&self, cfg: &StationConfig) -> Result<Box<dyn AudioPort>, String>;
    /// A clock on the loop's time scale; the loop and the station each take one.
    fn clock(&self) -> Box<dyn Clock + Send>;
    fn sleep(&self, s: f64);
    /// A key pressed since the last call, lower-cased, or `None` (never blocks).
    fn read_key(&self) -> Option<char>;
}

/// Real rig, real sound card, wall clock.
pub struct RealEnv;

impl Env for RealEnv {
    fn make_rig(&self, cfg: &StationConfig) -> Result<Box<dyn Rig>, String> {
        hfrig::factory::make_rig(&cfg.rig).map_err(|e| e.to_string())
    }

    fn make_audio(&self, cfg: &StationConfig) -> Result<Box<dyn AudioPort>, String> {
        use hfaudio::{match_device, CpalAudio, Kind};
        use hfstation::config::{device_spec, DeviceSpec};
        let spec = |s: &Option<String>| s.as_deref().map(device_spec);
        let (input, output) = (spec(&cfg.audio_in), spec(&cfg.audio_out));
        // a bare index is refused (ruling R10) before any device is looked at
        for (s, kind) in [(&input, Kind::Input), (&output, Kind::Output)] {
            if let Some(DeviceSpec::Index(_)) = s {
                match_device(s.as_ref(), &[], kind).map_err(|e| e.to_string())?;
            }
        }
        let audio = CpalAudio::open(input.as_ref(), output.as_ref()).map_err(|e| e.to_string())?;
        Ok(Box::new(audio))
    }

    fn clock(&self) -> Box<dyn Clock + Send> {
        Box::new(hfstation::ports::WallClock::new())
    }

    fn sleep(&self, s: f64) {
        std::thread::sleep(std::time::Duration::from_secs_f64(s.max(0.0)));
    }

    fn read_key(&self) -> Option<char> {
        read_key_now()
    }
}

#[cfg(windows)]
fn read_key_now() -> Option<char> {
    extern "C" {
        fn _kbhit() -> i32;
        fn _getwch() -> u16;
    }
    // SAFETY: both are plain CRT console calls with no arguments and no shared state of ours.
    unsafe {
        if _kbhit() != 0 {
            let c = char::from_u32(u32::from(_getwch()))?;
            return c.to_lowercase().next();
        }
    }
    None
}

#[cfg(not(windows))]
fn read_key_now() -> Option<char> {
    None
}

// ---------------------------------------------------------------- event text
/// One line for an event (`None` for events not worth a line).
pub fn describe_event(ev: &StationEvent) -> Option<String> {
    Some(match ev {
        StationEvent::SessionUpdate { role, state, detail } => format!("{role} {state}: {detail}"),
        StationEvent::TxStarted { kind } => format!("TX {kind}"),
        StationEvent::TxProgress { to, received, needed } => format!("{to} has {received}/{needed} packets"),
        StationEvent::RxProgress { from, received, needed, .. } => {
            format!("receiving from {from}: {received}/{needed} packets")
        }
        StationEvent::IncomingConnect { from } => format!("incoming call from {from}"),
        StationEvent::RxImage { from, webp, path, .. } => match path {
            Some(p) => format!("picture from {from} ({} bytes) saved as {}", webp.len(), p.display()),
            None => format!("picture from {from} ({} bytes) could not be saved", webp.len()),
        },
        StationEvent::Blocked { reason } => format!("Blocked: {reason}"),
        StationEvent::RigProblem { message } => format!("RigProblem: {message}"),
        StationEvent::BusyWarning { busy_for_s } => format!(
            "channel busy for {busy_for_s:.0} s; if the band noise has risen, press R to relearn the \
             noise floor (O sends the next over anyway)"
        ),
        StationEvent::Log(m) => m.clone(),
        // TxFinished, FrameSeen, TxAudioProgress, OwnPictureHeld (its Log line says it)
        _ => return None,
    })
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- shared parts
/// The rig, still reachable (to close it) after the station owns it.
#[derive(Clone)]
struct SharedRig(Arc<Mutex<Box<dyn Rig>>>);

impl Rig for SharedRig {
    fn name(&self) -> &str {
        "rig"
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        lock(&self.0).ptt(on)
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        lock(&self.0).get_freq()
    }
    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        lock(&self.0).set_freq(hz)
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        lock(&self.0).get_mode()
    }
    fn close(&mut self) {
        lock(&self.0).close()
    }
}

#[derive(Default)]
struct Level {
    sum: f64,
    n: usize,
    peak: f64,
}

/// An [`AudioPort`] that measures the input level for the listen log.
struct Meter {
    audio: Box<dyn AudioPort>,
    level: Arc<Mutex<Level>>,
}

impl AudioPort for Meter {
    fn read(&mut self) -> Vec<f32> {
        let x = self.audio.read();
        let mut l = lock(&self.level);
        for v in x.iter().filter(|v| v.is_finite()) {
            let v = f64::from(*v);
            l.sum += v * v;
            l.n += 1;
            l.peak = l.peak.max(v.abs());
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

/// (rms dBFS, peak dBFS) since the last take, or `None` without audio.
fn take_level(l: &Mutex<Level>) -> Option<(f64, f64)> {
    let mut l = lock(l);
    if l.n == 0 {
        return None;
    }
    let rms = (l.sum / l.n as f64).sqrt();
    let out = (20.0 * rms.max(1e-10).log10(), 20.0 * l.peak.max(1e-10).log10());
    *l = Level::default();
    Some(out)
}

// ---------------------------------------------------------------- run
/// Run `listen` or `send` on the live station; returns the exit code. `stop` counts Ctrl+C presses.
pub fn run_station(
    cfg: StationConfig,
    command: Command,
    opts: &Opts,
    env: &dyn Env,
    io: &dyn Io,
    stop: &AtomicUsize,
    state_path: &Path,
) -> i32 {
    let err = |m: &str| io.err(&format!("error: {}", one_line(m)));
    if command == Command::Connect {
        if cfg.callsign.is_empty() {
            err("set your callsign first: hf_dsstv_tool config --set callsign=YOURCALL");
            return EXIT_ERROR;
        }
        match &opts.image {
            Some(p) if Path::new(p).is_file() => {}
            other => {
                err(&format!("picture not found: {}", other.as_deref().unwrap_or("")));
                return EXIT_ERROR;
            }
        }
        if let Err(e) = normalize(opts.callsign.as_deref().unwrap_or("")) {
            err(&format!("callsign to connect to: {e}"));
            return EXIT_ERROR;
        }
    }
    if command == Command::Send {
        if cfg.callsign.is_empty() {
            err("set your callsign first: hf_dsstv_tool config --set callsign=YOURCALL");
            return EXIT_ERROR;
        }
        match &opts.image {
            Some(p) if Path::new(p).is_file() => {}
            other => {
                err(&format!("picture not found: {}", other.as_deref().unwrap_or("")));
                return EXIT_ERROR;
            }
        }
    }
    let segments = match load_segments(cfg.segments_file.as_deref().map(Path::new)) {
        Ok(s) => s,
        Err(e) => {
            err(&format!(
                "cannot read the segments file {}: {e}",
                cfg.segments_file.as_deref().unwrap_or("(packaged)")
            ));
            return EXIT_ERROR;
        }
    };
    let mut cfg = cfg;
    cfg.rx_dir = effective_rx_dir(&cfg).to_string_lossy().into_owned();

    if cfg.rig.backend == Backend::Serial && cfg!(target_os = "linux") {
        io.out(
            "note: on Linux the serial driver may raise DTR/RTS for a few ms when the port opens, which \
             can blip PTT; if your interface keys on that, use flrig/hamlib (CAT) PTT or an interface \
             that ignores it",
        );
    }
    let rig = match env.make_rig(&cfg) {
        Ok(r) => SharedRig(Arc::new(Mutex::new(r))),
        Err(e) => {
            err(&format!("rig: {e}"));
            return EXIT_ERROR;
        }
    };
    let rig_name = lock(&rig.0).name().to_string();
    let audio = match env.make_audio(&cfg) {
        Ok(a) => a,
        Err(e) => {
            err(&e);
            let mut r = rig;
            r.close();
            return EXIT_ERROR;
        }
    };
    let level = Arc::new(Mutex::new(Level::default()));
    let floor = load_busy_floor(state_path);
    let station = Station::new(
        cfg.clone(),
        Box::new(Meter { audio, level: level.clone() }),
        Box::new(rig.clone()),
        env.clock(),
        segments,
        Box::new(ArqFactory::for_station(&cfg)),
        floor,
    );
    let mut station = match station {
        Ok(s) => s,
        Err(e) => {
            err(&e);
            let mut r = rig;
            r.close();
            return EXIT_ERROR;
        }
    };
    io.out(&format!(
        "station {}, rig {}, pictures saved to {}",
        if cfg.callsign.is_empty() { "(no callsign: receive only)" } else { &cfg.callsign },
        rig_name,
        cfg.rx_dir
    ));
    if floor.is_some() {
        io.out(&format!("busy detector: restored the noise floor from {}", state_path.display()));
    }
    io.out(KEYS_HELP);

    let mut run = Run {
        env,
        io,
        stop,
        level,
        cfg: &cfg,
        command,
        opts,
        clock: env.clock(),
        t0: 0.0,
        final_state: None,
        guard_block: None,
        rig_block: None,
        shown: Vec::new(),
        state_path: state_path.to_path_buf(),
    };
    run.t0 = run.clock.now();
    LIVE_ACTIVE.store(true, Ordering::SeqCst);
    let code = match catch_unwind(AssertUnwindSafe(|| run.run_loop(&mut station))) {
        Ok(c) => c,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            err(&format!("internal error: {msg}"));
            EXIT_ERROR
        }
    };
    shutdown(station, rig, io, state_path);
    LIVE_ACTIVE.store(false, Ordering::SeqCst);
    code
}

/// Un-key, persist the floor, close the rig (the sound card closes when the station drops).
fn shutdown(mut station: Station, mut rig: SharedRig, io: &dyn Io, state_path: &Path) {
    station.close();
    // close() never fails: a failed un-key is only an event, so show it here
    for ev in station.take_events() {
        if let StationEvent::RigProblem { message } = ev {
            io.err(&format!("error: {}", one_line(&message)));
        }
    }
    if station.ptt_stuck() {
        io.err(&format!("error: {PTT_STUCK_MSG}"));
    }
    save_floor(&station, state_path, io);
    drop(station);
    rig.close();
}

fn save_floor(station: &Station, path: &Path, io: &dyn Io) {
    if let Some(f) = station.busy_floor_db() {
        if !save_busy_floor(path, Some(f)) {
            io.err(&format!("error: could not save the noise floor to {}", path.display()));
        }
    }
}

struct Run<'a> {
    env: &'a dyn Env,
    io: &'a dyn Io,
    stop: &'a AtomicUsize,
    level: Arc<Mutex<Level>>,
    cfg: &'a StationConfig,
    command: Command,
    opts: &'a Opts,
    clock: Box<dyn Clock + Send>,
    t0: f64,
    final_state: Option<String>,
    guard_block: Option<String>,
    rig_block: Option<String>,
    shown: Vec<String>,
    state_path: PathBuf,
}

impl Run<'_> {
    fn now(&self) -> f64 {
        self.clock.now() - self.t0
    }

    fn say(&self, text: &str) {
        self.io.out(&format!("{:7.1} s  {text}", self.now()));
    }

    fn start_send(&mut self, st: &mut Station) -> Result<(), String> {
        let path = self.opts.image.as_deref().unwrap_or("");
        let prof_name = self.cfg.default_profile.to_uppercase();
        let prof = profile_by_name(&prof_name).ok_or_else(|| format!("unknown mode '{}'", self.cfg.default_profile))?;
        let img = load_image(Path::new(path))?;
        st.send_broadcast(
            &img,
            self.opts.preset,
            self.opts.quality,
            prof.id,
            self.cfg.redundancy,
            Some(BROADCAST_STRIP_ROWS),
        )
    }

    fn start_connect(&mut self, st: &mut Station) -> Result<(), String> {
        let path = self.opts.image.as_deref().unwrap_or("");
        let their = self.opts.callsign.as_deref().unwrap_or("");
        st.connect(their, Path::new(path), self.opts.preset, self.opts.quality, self.opts.family)
    }

    fn run_loop(&mut self, st: &mut Station) -> i32 {
        if self.command == Command::Send {
            if let Err(e) = self.start_send(st) {
                self.drain(st);
                self.io.err(&format!("error: {}", one_line(&e)));
                return EXIT_ERROR;
            }
        }
        if self.command == Command::Connect {
            if let Err(e) = self.start_connect(st) {
                self.drain(st);
                self.io.err(&format!("error: {}", one_line(&e)));
                return EXIT_ERROR;
            }
        }
        let (mut next_level, mut next_save) = (LEVEL_EVERY_S, FLOOR_SAVE_EVERY_S);
        loop {
            if self.stop.load(Ordering::SeqCst) > 0 {
                self.say(if st.session_state().is_some() { "Ctrl+C: aborting" } else { "Ctrl+C: stopping" });
                self.stop_now(st);
                return if self.command == Command::Listen { EXIT_OK } else { EXIT_ABORTED };
            }
            self.keys(st);
            st.poll();
            self.drain(st);
            let t = self.now();
            if self.command != Command::Listen && st.session_state().is_none() {
                return self.result();
            }
            if self.command == Command::Listen && self.opts.seconds.is_some_and(|s| t >= s) {
                return EXIT_OK;
            }
            if let Some(max) = self.opts.max_s.filter(|m| t >= *m) {
                self.say(&format!("stopping: time limit of {max} s reached"));
                self.stop_now(st);
                return EXIT_FAILED;
            }
            if self.command == Command::Listen && t >= next_level {
                next_level = t + LEVEL_EVERY_S;
                self.report_level(st);
            }
            if t >= next_save {
                next_save = t + FLOOR_SAVE_EVERY_S;
                save_floor(st, &self.state_path, self.io);
            }
            self.env.sleep(POLL_S);
        }
    }

    /// Abort (audio stopped, un-keyed at once).
    fn stop_now(&mut self, st: &mut Station) {
        st.abort();
        self.drain(st);
    }

    fn keys(&mut self, st: &mut Station) {
        match self.env.read_key() {
            Some('r') => st.reseed_busy(),
            Some('o') => st.override_guards_once(),
            Some('a') => st.accept_incoming(),
            Some('d') => st.decline_incoming(),
            _ => {}
        }
    }

    fn report_level(&mut self, st: &Station) {
        let Some((rms, peak)) = take_level(&self.level) else {
            self.say("input: no audio from the sound card");
            return;
        };
        let d = st.busy_detector();
        let mut text = format!("input {rms:.1} dBFS rms, peak {peak:.1} dBFS");
        if peak > -1.0 {
            text.push_str(" (clipping: turn the receive audio down)");
        }
        if !d.ready() {
            text.push_str("; learning the noise floor");
        } else {
            text.push_str(&format!(
                "; band {:+.1} dB over the floor, in-band {:+.1} dB, {}",
                d.abs_level_db(),
                d.level_db(),
                if d.is_busy() { "busy" } else { "clear" }
            ));
        }
        self.say(&text);
    }

    fn drain(&mut self, st: &mut Station) {
        // our own session's role: the broadcast of `send`, the sender of `connect`
        let mine = match self.command {
            Command::Send => Some("broadcast"),
            Command::Connect => Some("sender"),
            Command::Listen => None,
        };
        for ev in st.take_events() {
            if let StationEvent::IncomingConnect { from } = &ev {
                if !self.cfg.auto_accept {
                    self.say(&format!("incoming call from {from}: press A to accept, D to decline"));
                    continue;
                }
            }
            match &ev {
                StationEvent::SessionUpdate { role, state, .. } if mine == Some(role.as_str()) => {
                    self.final_state = Some(state.clone());
                }
                StationEvent::Blocked { reason } if reason != "channel busy" => {
                    if RIG_BLOCKS.iter().any(|p| reason.starts_with(p)) {
                        self.rig_block = Some(reason.clone());
                    } else {
                        self.guard_block = Some(reason.clone());
                    }
                }
                _ => {}
            }
            let Some(text) = describe_event(&ev) else { continue };
            if matches!(ev, StationEvent::Log(_)) && text.starts_with("warning:") {
                if self.shown.contains(&text) {
                    continue; // e.g. "no frequency readout" before every over with VOX
                }
                self.shown.push(text.clone());
            }
            self.say(&text);
        }
    }

    fn result(&self) -> i32 {
        if self.final_state.as_deref() == Some("DONE") {
            EXIT_OK
        } else if self.guard_block.is_some() {
            EXIT_BLOCKED
        } else if self.rig_block.is_some() {
            EXIT_ERROR
        } else {
            EXIT_FAILED
        }
    }
}
