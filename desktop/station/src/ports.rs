//! Ports the station engine is driven through, plus in-memory versions for tests and the
//! two-station loopback harness (port of `hf_dsstv/station/ports.py` and `hf_dsstv/rig/base.py`).
//!
//! All audio is 8 kHz mono f32 (the modem rate). The engine is single-threaded and
//! poll()-driven: it never sleeps, it compares `Clock::now()` against deadlines.
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use hfcore::modem::params::FS;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking test thread must not turn every later call into a second panic.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- clock
pub trait Clock {
    /// Seconds on a monotonic scale (the origin is arbitrary).
    fn now(&self) -> f64;
}

/// A clock that only moves when told to. Clones share the same time, so one clone can be
/// handed to the engine / [`MemoryAudio`] / [`FakeRig`] while the test keeps another to advance.
#[derive(Clone, Debug)]
pub struct ManualClock(Arc<Mutex<f64>>);

impl ManualClock {
    pub fn new(t: f64) -> Self {
        ManualClock(Arc::new(Mutex::new(t)))
    }

    /// Move time forward by `dt` seconds. A clock cannot go backwards: negative or NaN `dt` is
    /// a test bug and panics (as the Python fake raises).
    pub fn advance(&self, dt: f64) {
        assert!(dt >= 0.0, "a clock cannot go backwards");
        *lock(&self.0) += dt;
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        ManualClock::new(0.0)
    }
}

impl Clock for ManualClock {
    fn now(&self) -> f64 {
        *lock(&self.0)
    }
}

/// Monotonic wall time in seconds since this clock was created.
#[derive(Clone, Copy, Debug)]
pub struct WallClock(Instant);

impl WallClock {
    pub fn new() -> Self {
        WallClock(Instant::now())
    }
}

impl Default for WallClock {
    fn default() -> Self {
        WallClock::new()
    }
}

impl Clock for WallClock {
    fn now(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
}

// ---------------------------------------------------------------- audio
pub trait AudioPort: Send {
    /// 8 kHz audio captured since the last read (may be empty).
    fn read(&mut self) -> Vec<f32>;
    /// Start playing `s`; returns at once.
    fn play(&mut self, s: Vec<f32>);
    fn is_playing(&self) -> bool;
    fn stop(&mut self);
    /// Why the sound card stopped working (unplugged, driver reset), or `None` while it works.
    /// A failed card neither captures nor plays, so the station must not key over it.
    fn error(&self) -> Option<String> {
        None
    }
}

fn grid(t: f64) -> i64 {
    (t * FS as f64).round_ties_even() as i64
}

/// In-memory [`AudioPort`].
///
/// Input: `push(samples)` appends to the capture buffer, `read()` drains it.
/// Output: `play` records `(clock.now(), samples)` in `played`; `is_playing()` is true until the
/// clock passes start + len/FS. `stop()` ends playback and truncates the last `played` entry to
/// what actually played, so `played` is always the audio as it went on air.
///
/// Time comes from a clock handed in at construction (a clone of the test's [`ManualClock`]),
/// exactly as the Python fake takes its clock.
pub struct MemoryAudio {
    clock: Box<dyn Clock + Send>,
    input: Vec<f32>,
    pub played: Vec<(f64, Vec<f32>)>,
    end: Option<f64>,
    /// Set to simulate a failed sound card: like the real one it then plays nothing and
    /// [`AudioPort::error`] reports this message.
    pub failure: Option<String>,
}

impl MemoryAudio {
    pub fn new(clock: impl Clock + Send + 'static) -> Self {
        MemoryAudio { clock: Box::new(clock), input: Vec::new(), played: Vec::new(), end: None, failure: None }
    }

    /// Queue captured samples for the next `read()`.
    pub fn push(&mut self, samples: &[f32]) {
        self.input.extend_from_slice(samples);
    }

    /// The played audio on the absolute 8 kHz sample grid for [t0, t1) (silence where nothing
    /// played): sample s is at time s / FS.
    pub fn played_between(&self, t0: f64, t1: f64) -> Vec<f32> {
        let (a, b) = (grid(t0), grid(t1));
        let mut out = vec![0f32; (b - a).max(0) as usize];
        for (start, x) in &self.played {
            let s0 = grid(*start);
            let lo = a.max(s0);
            let hi = b.min(s0 + x.len() as i64);
            for s in lo..hi {
                out[(s - a) as usize] += x[(s - s0) as usize];
            }
        }
        out
    }
}

impl AudioPort for MemoryAudio {
    fn read(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.input)
    }

    fn play(&mut self, s: Vec<f32>) {
        if self.failure.is_some() {
            self.end = None;
            return;
        }
        let start = self.clock.now();
        self.end = Some(start + s.len() as f64 / FS as f64);
        self.played.push((start, s));
    }

    fn is_playing(&self) -> bool {
        self.failure.is_none() && self.end.is_some_and(|e| self.clock.now() < e)
    }

    fn error(&self) -> Option<String> {
        self.failure.clone()
    }

    fn stop(&mut self) {
        if self.is_playing() {
            let now = self.clock.now();
            if let Some((start, x)) = self.played.last_mut() {
                let n = (grid(now - *start)).max(0) as usize;
                x.truncate(n);
            }
        }
        self.end = None;
    }
}

// ---------------------------------------------------------------- rig
/// Human-readable rig failure naming the backend and what failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RigError(pub String);

impl fmt::Display for RigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RigError {}

pub trait Rig: Send {
    fn name(&self) -> &str;
    fn ptt(&mut self, on: bool) -> Result<(), RigError>;
    fn get_freq(&mut self) -> Result<Option<f64>, RigError>;
    fn set_freq(&mut self, hz: f64) -> Result<(), RigError>;
    fn get_mode(&mut self) -> Result<Option<String>, RigError>;
    fn close(&mut self);
}

/// Un-key: `ptt(false)`, retry once on `RigError`, then return the second result.
pub fn release_ptt(r: &mut dyn Rig) -> Result<(), RigError> {
    match r.ptt(false) {
        Ok(()) => Ok(()),
        Err(_) => r.ptt(false),
    }
}

/// Python `ptt_guard`: keys the radio on creation and always un-keys (via [`release_ptt`], one
/// retry) when dropped, also while unwinding. If keying itself fails the radio is released
/// before the keying error is returned. Use [`PttGuard::release`] to see an un-key failure.
pub struct PttGuard<'a> {
    rig: &'a mut dyn Rig,
    armed: bool,
}

impl<'a> PttGuard<'a> {
    pub fn new(rig: &'a mut dyn Rig) -> Result<PttGuard<'a>, RigError> {
        if let Err(e) = rig.ptt(true) {
            let _ = release_ptt(rig);
            return Err(e);
        }
        Ok(PttGuard { rig, armed: true })
    }

    /// The keyed rig (for the body of the guarded section).
    pub fn rig(&mut self) -> &mut dyn Rig {
        &mut *self.rig
    }

    /// Un-key now and report a failure of the second attempt.
    pub fn release(mut self) -> Result<(), RigError> {
        self.armed = false;
        release_ptt(&mut *self.rig)
    }
}

impl Drop for PttGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = release_ptt(&mut *self.rig);
        }
    }
}

/// One call made on a [`FakeRig`] (failed ones too).
#[derive(Clone, Debug, PartialEq)]
pub enum RigCall {
    Ptt(bool),
    GetFreq,
    SetFreq(f64),
    GetMode,
    Close,
}

struct FakeRigState {
    clock: Box<dyn Clock + Send>,
    freq: f64,
    mode: String,
    ptt_log: Vec<(f64, bool)>,
    calls: Vec<RigCall>,
    keyed: bool,
    fail_on: u32,
    fail_off: u32,
    freq_error: bool,
    mode_error: bool,
    closed: bool,
}

/// A recording, scriptable rig. Clones are handles to the same rig: give the engine a clone
/// (as `Box<dyn Rig>`) and keep one to script failures and inspect what happened.
///
/// Failure script: `fail_ptt_on(n)` makes the next `n` `ptt(true)` calls fail, then they
/// succeed; `fail_ptt_off(n)` does the same for `ptt(false)` (so `fail_ptt_off(1)` exercises
/// [`release_ptt`]'s single retry and `fail_ptt_off(2)` its give-up).
#[derive(Clone)]
pub struct FakeRig(Arc<Mutex<FakeRigState>>);

impl FakeRig {
    pub fn new(clock: impl Clock + Send + 'static, freq: f64, mode: &str) -> Self {
        FakeRig(Arc::new(Mutex::new(FakeRigState {
            clock: Box::new(clock),
            freq,
            mode: mode.to_string(),
            ptt_log: Vec::new(),
            calls: Vec::new(),
            keyed: false,
            fail_on: 0,
            fail_off: 0,
            freq_error: false,
            mode_error: false,
            closed: false,
        })))
    }

    pub fn fail_ptt_on(&self, n: u32) {
        lock(&self.0).fail_on = n;
    }
    pub fn fail_ptt_off(&self, n: u32) {
        lock(&self.0).fail_off = n;
    }
    pub fn set_freq_error(&self, on: bool) {
        lock(&self.0).freq_error = on;
    }
    pub fn set_mode_error(&self, on: bool) {
        lock(&self.0).mode_error = on;
    }
    pub fn set_dial(&self, hz: f64) {
        lock(&self.0).freq = hz;
    }
    pub fn dial(&self) -> f64 {
        lock(&self.0).freq
    }
    pub fn set_mode_name(&self, mode: &str) {
        lock(&self.0).mode = mode.to_string();
    }
    pub fn keyed(&self) -> bool {
        lock(&self.0).keyed
    }
    pub fn closed(&self) -> bool {
        lock(&self.0).closed
    }
    /// Every `ptt()` call as (clock time, requested state), failed ones too.
    pub fn ptt_log(&self) -> Vec<(f64, bool)> {
        lock(&self.0).ptt_log.clone()
    }
    /// Times of the `ptt(on)` calls.
    pub fn ptt_times(&self, on: bool) -> Vec<f64> {
        lock(&self.0).ptt_log.iter().filter(|(_, v)| *v == on).map(|(t, _)| *t).collect()
    }
    pub fn calls(&self) -> Vec<RigCall> {
        lock(&self.0).calls.clone()
    }
}

impl Rig for FakeRig {
    fn name(&self) -> &str {
        "fake"
    }

    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        let mut s = lock(&self.0);
        let t = s.clock.now();
        s.ptt_log.push((t, on));
        s.calls.push(RigCall::Ptt(on));
        if on && s.fail_on > 0 {
            s.fail_on -= 1;
            return Err(RigError("fake: key failed".into()));
        }
        if !on && s.fail_off > 0 {
            s.fail_off -= 1;
            return Err(RigError("fake: un-key failed".into()));
        }
        s.keyed = on;
        Ok(())
    }

    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        let mut s = lock(&self.0);
        s.calls.push(RigCall::GetFreq);
        if s.freq_error {
            return Err(RigError("fake: no CAT readout".into()));
        }
        Ok(Some(s.freq))
    }

    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        let mut s = lock(&self.0);
        s.calls.push(RigCall::SetFreq(hz));
        s.freq = hz;
        Ok(())
    }

    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        let mut s = lock(&self.0);
        s.calls.push(RigCall::GetMode);
        if s.mode_error {
            return Err(RigError("fake: no mode readout".into()));
        }
        Ok(Some(s.mode.clone()))
    }

    fn close(&mut self) {
        let mut s = lock(&self.0);
        s.calls.push(RigCall::Close);
        s.closed = true;
    }
}
