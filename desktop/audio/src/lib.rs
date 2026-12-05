//! hfaudio: sound-card audio for the desktop station (cpal), as an
//! [`hfstation::ports::AudioPort`] at the 8 kHz modem rate. Port of `hf_dsstv/audio/live.py`.
//!
//! Threads:
//! - `cpal::Stream` is `!Send`, so [`CpalAudio::open`] starts a dedicated audio thread that
//!   enumerates the devices, builds and starts both streams, hands the ring-buffer ends back
//!   and then only waits for the stop signal; closing drops the streams on that thread. Start
//!   and teardown are bounded ([`OPEN_TIMEOUT`], [`TEARDOWN`]): a driver that hangs leaves the
//!   thread behind instead of hanging the station (as Python's `_bounded`).
//! - The cpal data callbacks only copy: capture mixes the channels to mono into a lock-free
//!   SPSC ring (60 s at the device rate), playback copies from another ring to every channel.
//!   No allocation, no locks, no resampling in a callback; state crosses over in atomics.
//! - Resampling runs on the caller's (station) thread in [`AudioPort::read`] and
//!   [`AudioPort::play`]. The converter state then has a single owner and needs no sharing,
//!   the cost is bounded per poll (only what arrived since the last read), and the audio
//!   thread stays a plain owner of the streams.
//!
//! Device errors never panic: open fails with an [`AudioError`]; a stream error after open is
//! recorded ([`CpalAudio::error`]), logged once, and `read` / `play` degrade to nothing.
//!
//! Level: the engine already scales each over to `tx_level` with
//! `hfstation::engine::scale_to_peak` (Python does the same in `engine.py`); here, as in
//! `SoundDeviceAudio.play`, the device-rate audio is only clipped to full scale.
use std::cell::RefCell;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat};
use hfcore::audio::resample::{StreamingDecimator, FS};
use hfcore::dsp::firwin::firwin_kaiser;
use hfstation::config::DeviceSpec;
use hfstation::ports::AudioPort;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

/// Seconds of audio each ring buffer holds (Python `RING_S`).
pub const RING_S: f64 = 60.0;
/// How long [`CpalAudio::open`] waits for the streams to start.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long closing waits for the audio thread to drop its streams (Python `TEARDOWN_S`).
pub const TEARDOWN: Duration = Duration::from_secs(2);

/// A one-line, human-readable sound-card problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioError(pub String);

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AudioError {}

fn one_line(e: impl fmt::Display) -> String {
    e.to_string().split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------- devices
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Input,
    Output,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Input => "input",
            Kind::Output => "output",
        }
    }
}

/// One sound device as cpal's default host lists it. `index` is the position in
/// [`list_devices`]; a capture and a render endpoint with the same name are two entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub index: usize,
    pub name: String,
    /// Maximum input / output channels (0 = none of that kind).
    pub inputs: u16,
    pub outputs: u16,
    /// Rate of the device's default config (0 if it has none).
    pub default_rate: u32,
}

impl DeviceInfo {
    fn channels(&self, kind: Kind) -> u16 {
        match kind {
            Kind::Input => self.inputs,
            Kind::Output => self.outputs,
        }
    }
}

fn device_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_string()).unwrap_or_else(|_| d.to_string())
}

fn max_channels(r: Result<impl Iterator<Item = cpal::SupportedStreamConfigRange>, cpal::Error>) -> u16 {
    r.map(|it| it.map(|c| c.channels()).max().unwrap_or(0)).unwrap_or(0)
}

fn enumerate(host: &cpal::Host) -> Result<Vec<(DeviceInfo, cpal::Device)>, AudioError> {
    let devs = host.devices().map_err(|e| AudioError(format!("cannot list sound devices: {}", one_line(e))))?;
    Ok(devs
        .enumerate()
        .map(|(index, d)| {
            let inputs = max_channels(d.supported_input_configs());
            let outputs = max_channels(d.supported_output_configs());
            let default = if inputs > 0 { d.default_input_config() } else { d.default_output_config() };
            let default_rate = default.map(|c| c.sample_rate()).unwrap_or(0);
            (DeviceInfo { index, name: device_name(&d), inputs, outputs, default_rate }, d)
        })
        .collect())
}

/// Every device of cpal's default host (WASAPI on Windows, ALSA on Linux). A failure to
/// enumerate is logged and gives an empty list.
pub fn list_devices() -> Vec<DeviceInfo> {
    match enumerate(&cpal::default_host()) {
        Ok(v) => v.into_iter().map(|(i, _)| i).collect(),
        Err(e) => {
            log::warn!("{e}");
            Vec::new()
        }
    }
}

/// Device index for `spec` (after Python `match_device`): `None` or a blank name = the system
/// default (`Ok(None)`); a name = the device whose name is exactly it, else the one device
/// whose name contains it, ignoring case. Only devices with channels of `kind` qualify.
/// Errors, never the default: no match, more than one match, or a bare `Index` spec (a
/// PortAudio index from the Python app, which this enumeration cannot reproduce).
pub fn match_device(spec: Option<&DeviceSpec>, devs: &[DeviceInfo], kind: Kind) -> Result<Option<usize>, AudioError> {
    let word = kind.word();
    match spec {
        None => Ok(None),
        Some(DeviceSpec::Name(s)) if s.trim().is_empty() => Ok(None),
        // A bare index was a PortAudio index in the Python app; this enumeration differs, so
        // it could name another real device (ruling R10): never guess.
        Some(DeviceSpec::Index(i)) => Err(AudioError(format!(
            "sound {word} given as device index {i}: choose the {word} device again in Settings (see: devices)"
        ))),
        Some(DeviceSpec::Name(s)) => {
            let want = s.trim().to_lowercase();
            let usable: Vec<&DeviceInfo> = devs.iter().filter(|d| d.channels(kind) > 0).collect();
            let exact: Vec<&DeviceInfo> =
                usable.iter().copied().filter(|d| d.name.trim().to_lowercase() == want).collect();
            let found = if exact.is_empty() {
                usable.iter().copied().filter(|d| d.name.to_lowercase().contains(&want)).collect()
            } else {
                exact
            };
            match found.as_slice() {
                [] => Err(AudioError(format!("no sound {word} matching '{s}' (see: devices)"))),
                [d] => Ok(Some(d.index)),
                many => {
                    // ruling R12: an ambiguous name is an error, never the first match
                    let names: Vec<String> = many.iter().map(|d| format!("'{}'", d.name)).collect();
                    Err(AudioError(format!(
                        "sound {word} '{s}' matches more than one device: {}; choose one in Settings (see: devices)",
                        names.join(", ")
                    )))
                }
            }
        }
    }
}

// ---------------------------------------------------------------- rate conversion
fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Longest prototype filter a rate pair may need (44.1 kHz needs ~30k taps).
const MAX_TAPS: usize = 200_000;

/// Streaming polyphase rational resampler `src -> dst` (up L, down M): a Kaiser low-pass
/// (cut-off 0.425 * the lower rate, stop band at its Nyquist, 80 dB) designed at L * src;
/// output n is phase (n*M mod L) applied to the input ending at floor(n*M / L). Filter state
/// and phase carry over between calls, so any block split gives the same output.
struct Polyphase {
    l: usize,
    m: usize,
    k: usize,
    taps: Vec<f64>, // phase-major: taps[p*k + j] = h[p + j*l]
    delay_up: f64,  // group delay in samples at L * src
    hist: Vec<f64>, // hist[0] is input sample `base`
    base: i64,
    next_i: i64,
    next_p: usize,
    n_in: i64,
}

impl Polyphase {
    fn new(src: u32, dst: u32) -> Result<Self, AudioError> {
        let g = gcd(src as u64, dst as u64) as usize;
        let (l, m) = (dst as usize / g, src as usize / g);
        let fs_up = l as f64 * src as f64;
        let low = src.min(dst) as f64;
        let (cutoff, atten) = (0.425 * low, 80.0);
        let df = 0.5 * low - cutoff;
        let beta = 0.1102 * (atten - 8.7);
        let n_est = ((atten - 7.95) / (2.285 * 2.0 * std::f64::consts::PI * df / fs_up)).ceil() as usize + 1;
        let k = n_est.div_ceil(l).max(1);
        let n = k * l;
        if n > MAX_TAPS {
            return Err(AudioError(format!("unsupported sample rate conversion {src} Hz -> {dst} Hz")));
        }
        let h = firwin_kaiser(n, cutoff, beta, fs_up);
        let mut taps = vec![0.0; n];
        for p in 0..l {
            for j in 0..k {
                taps[p * k + j] = h[p + j * l] * l as f64;
            }
        }
        Ok(Polyphase {
            l,
            m,
            k,
            taps,
            delay_up: (n - 1) as f64 / 2.0,
            hist: vec![0.0; k - 1],
            base: -(k as i64 - 1),
            next_i: 0,
            next_p: 0,
            n_in: 0,
        })
    }

    fn process(&mut self, x: &[f32]) -> Vec<f32> {
        self.hist.extend(x.iter().map(|&v| v as f64));
        self.n_in += x.len() as i64;
        let mut out = Vec::with_capacity((x.len() * self.l).div_ceil(self.m) + 1);
        while self.next_i < self.n_in {
            let row = &self.taps[self.next_p * self.k..(self.next_p + 1) * self.k];
            let top = (self.next_i - self.base) as usize; // x[next_i] in hist
            let acc: f64 = row.iter().enumerate().map(|(j, h)| h * self.hist[top - j]).sum();
            out.push(acc as f32);
            self.next_p += self.m;
            self.next_i += (self.next_p / self.l) as i64;
            self.next_p %= self.l;
        }
        // keep the k-1 inputs before next_i
        let keep_from = self.next_i - (self.k as i64 - 1);
        let drop = ((keep_from - self.base).max(0) as usize).min(self.hist.len());
        self.hist.drain(..drop);
        self.base += drop as i64;
        out
    }
}

enum Conv {
    Same,
    Decimate(StreamingDecimator),
    Poly(Polyphase),
}

/// Streaming sample-rate converter between a device rate and the 8 kHz modem rate (either
/// direction). Device -> 8 kHz at a multiple of 8 kHz uses hfcore's `StreamingDecimator`
/// (the filter the Python app and Android use); everything else (44.1 kHz, and 8 kHz -> any
/// rate) uses a polyphase rational resampler. Any split of the input into blocks, down to
/// one sample, gives the same output; N inputs give exactly ceil(N * dst / src) outputs.
pub struct RateConverter {
    src: u32,
    dst: u32,
    conv: Conv,
}

impl RateConverter {
    pub fn new(src: u32, dst: u32) -> Result<Self, AudioError> {
        if src == 0 || dst == 0 {
            return Err(AudioError(format!("unsupported sample rate conversion {src} Hz -> {dst} Hz")));
        }
        let conv = if src == dst {
            Conv::Same
        } else if dst == FS && src.is_multiple_of(FS) {
            Conv::Decimate(StreamingDecimator::new(src))
        } else {
            Conv::Poly(Polyphase::new(src, dst)?)
        };
        Ok(RateConverter { src, dst, conv })
    }

    /// Device rate -> 8 kHz.
    pub fn to_modem(device_rate: u32) -> Result<Self, AudioError> {
        Self::new(device_rate, FS)
    }

    /// 8 kHz -> device rate.
    pub fn from_modem(device_rate: u32) -> Result<Self, AudioError> {
        Self::new(FS, device_rate)
    }

    pub fn process(&mut self, x: &[f32]) -> Vec<f32> {
        match &mut self.conv {
            Conv::Same => x.to_vec(),
            Conv::Decimate(d) => {
                let xd: Vec<f64> = x.iter().map(|&v| v as f64).collect();
                d.process(&xd).into_iter().map(|v| v as f32).collect()
            }
            Conv::Poly(p) => p.process(x),
        }
    }

    /// Delay of the output behind the input, in output samples.
    fn delay_out(&self) -> f64 {
        match &self.conv {
            Conv::Same => 0.0,
            Conv::Decimate(d) => d.delay_samples as f64,
            Conv::Poly(p) => p.delay_up / p.m as f64,
        }
    }

    /// A whole signal (a fresh converter): the filter delay removed and the tail flushed,
    /// so the result is aligned with `x` and exactly ceil(len * dst / src) long (as Python's
    /// `resample_poly`).
    pub fn process_whole(&mut self, x: &[f32]) -> Vec<f32> {
        let n_out = (x.len() as u64 * self.dst as u64).div_ceil(self.src as u64) as usize;
        let skip = self.delay_out().round() as usize;
        let pad = ((skip + 1) as u64 * self.src as u64).div_ceil(self.dst as u64) as usize + 1;
        let mut y = self.process(x);
        y.extend(self.process(&vec![0.0; pad]));
        y.into_iter().skip(skip).take(n_out).collect()
    }
}

// ---------------------------------------------------------------- shared state
enum TimeSource {
    Real(Instant),
    Manual(AtomicU64),
}

/// State shared between the station thread, the audio callbacks and the error callbacks.
/// Only atomics are touched from data callbacks.
struct Shared {
    time: TimeSource,
    /// Captured samples the input callback could not store (ring full).
    in_dropped: AtomicU64,
    /// Output samples the callback has taken from the ring (played or discarded).
    out_consumed: AtomicU64,
    /// The callback discards ring samples up to this count (set by `stop`).
    out_discard_until: AtomicU64,
    /// Clock (ns) when the last played sample has left the device.
    out_done_at: AtomicU64,
    failed: AtomicBool,
    error: Mutex<Option<String>>,
    xruns: AtomicU64,
}

impl Shared {
    fn new(time: TimeSource) -> Self {
        Shared {
            time,
            in_dropped: AtomicU64::new(0),
            out_consumed: AtomicU64::new(0),
            out_discard_until: AtomicU64::new(0),
            out_done_at: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            error: Mutex::new(None),
            xruns: AtomicU64::new(0),
        }
    }

    fn now_ns(&self) -> u64 {
        match &self.time {
            TimeSource::Real(t0) => t0.elapsed().as_nanos() as u64,
            TimeSource::Manual(t) => t.load(Ordering::Acquire),
        }
    }

    /// cpal error callback (not a data callback: it may format the message).
    fn on_error(&self, what: &str, e: cpal::Error) {
        use cpal::ErrorKind::*;
        match e.kind() {
            Xrun => {
                self.xruns.fetch_add(1, Ordering::Relaxed);
            }
            DeviceChanged | RealtimeDenied => {}
            _ => {
                if let Ok(mut g) = self.error.try_lock() {
                    if g.is_none() {
                        *g = Some(format!("{what}: {}", one_line(&e)));
                    }
                }
                self.failed.store(true, Ordering::Release);
            }
        }
    }
}

// ---------------------------------------------------------------- callbacks
const CHUNK: usize = 256;

/// Capture callback state: mixes each frame to mono and copies it into the ring.
struct InputSide {
    prod: HeapProd<f32>,
    channels: usize,
    shared: Arc<Shared>,
}

impl InputSide {
    fn on_data<T: Copy>(&mut self, data: &[T])
    where
        f32: FromSample<T>,
    {
        let mut chunk = [0f32; CHUNK];
        let (mut n, mut dropped) = (0, 0usize);
        for frame in data.chunks(self.channels.max(1)) {
            let sum: f32 = frame.iter().map(|&v| f32::from_sample_(v)).sum();
            chunk[n] = sum / frame.len() as f32;
            n += 1;
            if n == CHUNK {
                dropped += n - self.prod.push_slice(&chunk);
                n = 0;
            }
        }
        if n > 0 {
            dropped += n - self.prod.push_slice(&chunk[..n]);
        }
        if dropped > 0 {
            self.shared.in_dropped.fetch_add(dropped as u64, Ordering::Release);
        }
    }
}

/// Playback callback state: copies ring samples to every channel, silence when empty.
struct OutputSide {
    cons: HeapCons<f32>,
    channels: usize,
    rate: u32,
    consumed: u64,
    shared: Arc<Shared>,
}

impl OutputSide {
    fn on_data<T: Copy + FromSample<f32>>(&mut self, data: &mut [T], latency: Duration) {
        let until = self.shared.out_discard_until.load(Ordering::Acquire);
        if self.consumed < until {
            let n = self.cons.skip((until - self.consumed) as usize);
            self.consumed += n as u64;
            self.shared.out_consumed.store(self.consumed, Ordering::Release);
        }
        let (mut real, mut frames) = (0u64, 0u64);
        for frame in data.chunks_mut(self.channels.max(1)) {
            let v = match self.cons.try_pop() {
                Some(v) => {
                    real += 1;
                    v
                }
                None => 0.0,
            };
            let s = T::from_sample_(v);
            frame.iter_mut().for_each(|o| *o = s);
            frames += 1;
        }
        if real > 0 {
            self.consumed += real;
            if self.cons.is_empty() {
                let left = latency.as_nanos() as u64 + frames * 1_000_000_000 / self.rate.max(1) as u64;
                self.shared.out_done_at.store(self.shared.now_ns() + left, Ordering::Release);
            }
            self.shared.out_consumed.store(self.consumed, Ordering::Release);
        }
    }
}

// ---------------------------------------------------------------- the audio thread
/// What the audio thread hands back once its streams run.
struct Opened {
    info: OpenInfo,
    in_cons: HeapCons<f32>,
    out_prod: HeapProd<f32>,
}

/// The devices and rates actually opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenInfo {
    pub input_name: String,
    pub input_rate: u32,
    pub output_name: String,
    pub output_rate: u32,
}

struct AudioThread {
    stop_tx: Option<mpsc::Sender<()>>,
    done_rx: mpsc::Receiver<()>,
    handle: Option<JoinHandle<()>>,
    teardown: Duration,
}

impl AudioThread {
    /// Run `body` on a new thread; it builds the streams (`G`, kept alive on that thread)
    /// and returns what the caller needs. Waits at most `open_timeout` for it.
    fn start<G: 'static>(
        body: impl FnOnce() -> Result<(Opened, G), AudioError> + Send + 'static,
        open_timeout: Duration,
        teardown: Duration,
    ) -> Result<(AudioThread, Opened), AudioError> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("hfaudio".into())
            .spawn(move || {
                match body() {
                    Ok((opened, guard)) => {
                        if ready_tx.send(Ok(opened)).is_ok() {
                            let _ = stop_rx.recv(); // Err = the owner is gone: stop too
                        }
                        drop(guard);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
                let _ = done_tx.send(());
            })
            .map_err(|e| AudioError(format!("cannot start the audio thread: {}", one_line(e))))?;
        let mut t = AudioThread { stop_tx: Some(stop_tx), done_rx, handle: Some(handle), teardown };
        match ready_rx.recv_timeout(open_timeout) {
            Ok(Ok(opened)) => Ok((t, opened)),
            Ok(Err(e)) => {
                t.close();
                Err(e)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                t.stop_tx = None; // if it ever finishes starting, it stops at once
                t.handle = None; // left behind: a stuck driver call cannot be interrupted
                Err(AudioError(format!(
                    "sound devices did not start within {} s (driver not responding)",
                    open_timeout.as_secs_f64()
                )))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                t.close();
                Err(AudioError("the audio thread failed while opening the sound devices".into()))
            }
        }
    }

    /// Stop the streams; waits at most `teardown`, then leaves a stuck thread behind.
    fn close(&mut self) {
        let Some(tx) = self.stop_tx.take() else { return };
        drop(tx);
        match self.done_rx.recv_timeout(self.teardown) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.handle = None;
                log::warn!(
                    "sound stream teardown did not finish within {} s (driver not responding); continuing without it",
                    self.teardown.as_secs_f64()
                );
            }
        }
    }
}

/// The matched device (`Some(index)` into `devs`), or the system default for `None`.
fn resolve(
    host: &cpal::Host,
    devs: &[(DeviceInfo, cpal::Device)],
    index: Option<usize>,
    kind: Kind,
) -> Result<cpal::Device, AudioError> {
    match index {
        Some(i) => Ok(devs[i].1.clone()),
        None => match kind {
            Kind::Input => host.default_input_device(),
            Kind::Output => host.default_output_device(),
        }
        .ok_or_else(|| AudioError(format!("no default sound {} device", kind.word()))),
    }
}

macro_rules! build_stream {
    ($kind:ident, $dev:expr, $fmt:expr, $cfg:expr, $side:expr, $err:expr, $what:expr) => {{
        let mut side = $side;
        let r = build_stream!(@formats $kind, $dev, $fmt, $cfg, side, $err;
            F32 => f32, F64 => f64, I16 => i16, I32 => i32, U16 => u16, I8 => i8, U8 => u8);
        match r {
            Some(r) => r.map_err(|e| AudioError(format!("cannot open {}: {}", $what, one_line(e)))),
            None => Err(AudioError(format!("cannot open {}: sample format {} not supported", $what, $fmt))),
        }
    }};
    (@formats input, $dev:expr, $fmt:expr, $cfg:expr, $side:ident, $err:expr; $($f:ident => $t:ty),*) => {
        match $fmt {
            $(SampleFormat::$f => Some($dev.build_input_stream::<$t, _, _>(
                $cfg, move |d: &[$t], _: &cpal::InputCallbackInfo| $side.on_data(d), $err, None)),)*
            _ => None,
        }
    };
    (@formats output, $dev:expr, $fmt:expr, $cfg:expr, $side:ident, $err:expr; $($f:ident => $t:ty),*) => {
        match $fmt {
            $(SampleFormat::$f => Some($dev.build_output_stream::<$t, _, _>(
                $cfg,
                move |d: &mut [$t], info: &cpal::OutputCallbackInfo| {
                    let ts = info.timestamp();
                    $side.on_data(d, ts.playback.saturating_duration_since(ts.callback))
                },
                $err,
                None)),)*
            _ => None,
        }
    };
}

fn ring_len(rate: u32, ring_s: f64) -> usize {
    ((rate as f64 * ring_s) as usize).max(1)
}

/// Runs on the audio thread: match, build and start both streams.
fn open_streams(
    input: Option<DeviceSpec>,
    output: Option<DeviceSpec>,
    shared: Arc<Shared>,
) -> Result<(Opened, (cpal::Stream, cpal::Stream)), AudioError> {
    let host = cpal::default_host();
    let devs = enumerate(&host)?;
    // both specs are matched before any stream is built
    let infos: Vec<DeviceInfo> = devs.iter().map(|(i, _)| i.clone()).collect();
    let in_idx = match_device(input.as_ref(), &infos, Kind::Input)?;
    let out_idx = match_device(output.as_ref(), &infos, Kind::Output)?;
    let in_dev = resolve(&host, &devs, in_idx, Kind::Input)?;
    let out_dev = resolve(&host, &devs, out_idx, Kind::Output)?;
    let (in_name, out_name) = (device_name(&in_dev), device_name(&out_dev));

    let in_what = format!("sound input '{in_name}'");
    let cfg = in_dev.default_input_config().map_err(|e| AudioError(format!("cannot open {in_what}: {}", one_line(e))))?;
    let (in_rate, in_fmt, in_cfg) = (cfg.sample_rate(), cfg.sample_format(), cfg.config());
    let (in_prod, in_cons) = HeapRb::<f32>::new(ring_len(in_rate, RING_S)).split();
    let side = InputSide { prod: in_prod, channels: in_cfg.channels as usize, shared: shared.clone() };
    let sh = shared.clone();
    let w = in_what.clone();
    let err = move |e: cpal::Error| sh.on_error(&w, e);
    let in_stream = build_stream!(input, in_dev, in_fmt, in_cfg, side, err, in_what)?;

    let out_what = format!("sound output '{out_name}'");
    let cfg = out_dev.default_output_config().map_err(|e| AudioError(format!("cannot open {out_what}: {}", one_line(e))))?;
    let (out_rate, out_fmt, out_cfg) = (cfg.sample_rate(), cfg.sample_format(), cfg.config());
    let (out_prod, out_cons) = HeapRb::<f32>::new(ring_len(out_rate, RING_S)).split();
    let side = OutputSide { cons: out_cons, channels: out_cfg.channels as usize, rate: out_rate, consumed: 0, shared: shared.clone() };
    let sh = shared.clone();
    let w = out_what.clone();
    let err = move |e: cpal::Error| sh.on_error(&w, e);
    let out_stream = build_stream!(output, out_dev, out_fmt, out_cfg, side, err, out_what)?;

    in_stream.play().map_err(|e| AudioError(format!("cannot start {in_what} at {in_rate} Hz: {}", one_line(e))))?;
    out_stream.play().map_err(|e| AudioError(format!("cannot start {out_what} at {out_rate} Hz: {}", one_line(e))))?;
    let info = OpenInfo { input_name: in_name, input_rate: in_rate, output_name: out_name, output_rate: out_rate };
    Ok((Opened { info, in_cons, out_prod }, (in_stream, out_stream)))
}

// ---------------------------------------------------------------- CpalAudio
struct Out {
    prod: HeapProd<f32>,
    pending: Vec<f32>,
    pos: usize,
    pushed: u64,
}

impl Out {
    /// Move as much of the pending over into the ring as fits.
    fn top_up(&mut self) {
        if self.pos < self.pending.len() {
            let n = self.prod.push_slice(&self.pending[self.pos..]);
            self.pos += n;
            self.pushed += n as u64;
        }
        if self.pos >= self.pending.len() && !self.pending.is_empty() {
            self.pending = Vec::new();
            self.pos = 0;
        }
    }
}

/// [`AudioPort`] on real sound cards, 8 kHz mono in and out at any device rate.
pub struct CpalAudio {
    info: OpenInfo,
    shared: Arc<Shared>,
    in_cons: HeapCons<f32>,
    to_modem: RateConverter,
    out: RefCell<Out>,
    seen_dropped: u64,
    input_overruns: u32,
    logged_failure: bool,
    closed: bool,
    thread: Option<AudioThread>,
}

impl CpalAudio {
    /// Open `input` and `output` (`None` or a blank name = the system default; a spec that
    /// matches no device is an error, never the default) and start both streams at each
    /// device's default rate.
    pub fn open(input: Option<&DeviceSpec>, output: Option<&DeviceSpec>) -> Result<CpalAudio, AudioError> {
        let shared = Arc::new(Shared::new(TimeSource::Real(Instant::now())));
        let (i, o, sh) = (input.cloned(), output.cloned(), shared.clone());
        let (thread, opened) = AudioThread::start(move || open_streams(i, o, sh), OPEN_TIMEOUT, TEARDOWN)?;
        Self::assemble(opened, shared, Some(thread))
    }

    fn assemble(opened: Opened, shared: Arc<Shared>, mut thread: Option<AudioThread>) -> Result<CpalAudio, AudioError> {
        let to_modem = match RateConverter::to_modem(opened.info.input_rate) {
            Ok(c) => c,
            Err(e) => {
                if let Some(t) = thread.as_mut() {
                    t.close();
                }
                return Err(e);
            }
        };
        Ok(CpalAudio {
            info: opened.info,
            shared,
            in_cons: opened.in_cons,
            to_modem,
            out: RefCell::new(Out { prod: opened.out_prod, pending: Vec::new(), pos: 0, pushed: 0 }),
            seen_dropped: 0,
            input_overruns: 0,
            logged_failure: false,
            closed: false,
            thread,
        })
    }

    pub fn info(&self) -> &OpenInfo {
        &self.info
    }

    /// The first stream error since open (device unplugged and similar), if any.
    pub fn error(&self) -> Option<String> {
        if !self.shared.failed.load(Ordering::Acquire) {
            return None;
        }
        let msg = self.shared.error.lock().ok().and_then(|g| g.clone());
        Some(msg.unwrap_or_else(|| "sound stream failed".into()))
    }

    /// Times `read` found captured audio dropped because the ring was full.
    pub fn input_overruns(&self) -> u32 {
        self.input_overruns
    }

    /// Buffer under/overruns the backend reported.
    pub fn xruns(&self) -> u64 {
        self.shared.xruns.load(Ordering::Relaxed)
    }

    fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }

    fn note_failure(&mut self) {
        if !self.logged_failure {
            self.logged_failure = true;
            log::error!("{}", self.error().unwrap_or_default());
        }
    }

    /// Stop playback and the streams (bounded by [`TEARDOWN`]). Idempotent.
    pub fn close(&mut self) {
        self.stop();
        self.closed = true;
        if let Some(mut t) = self.thread.take() {
            t.close();
        }
    }
}

impl AudioPort for CpalAudio {
    fn read(&mut self) -> Vec<f32> {
        self.out.get_mut().top_up();
        if self.failed() {
            self.note_failure();
            return Vec::new();
        }
        let mut x = vec![0f32; self.in_cons.occupied_len()];
        let n = self.in_cons.pop_slice(&mut x);
        x.truncate(n);
        let dropped = self.shared.in_dropped.load(Ordering::Acquire);
        if dropped > self.seen_dropped {
            self.input_overruns += 1;
            log::warn!(
                "audio input overrun: dropped {:.1} s of audio",
                (dropped - self.seen_dropped) as f64 / self.info.input_rate.max(1) as f64
            );
            self.seen_dropped = dropped;
        }
        self.to_modem.process(&x)
    }

    fn play(&mut self, s: Vec<f32>) {
        self.stop();
        if self.closed {
            return;
        }
        if self.failed() {
            self.note_failure();
            return;
        }
        let y = match RateConverter::from_modem(self.info.output_rate) {
            Ok(mut c) => c.process_whole(&s),
            Err(e) => {
                log::error!("{e}");
                return;
            }
        };
        let out = self.out.get_mut();
        out.pending = y.into_iter().map(|v| v.clamp(-1.0, 1.0)).collect();
        out.pos = 0;
        out.top_up();
    }

    fn is_playing(&self) -> bool {
        if self.failed() {
            return false;
        }
        let Ok(mut out) = self.out.try_borrow_mut() else { return false };
        out.top_up();
        if out.pos < out.pending.len() {
            return true;
        }
        if out.pushed <= self.shared.out_discard_until.load(Ordering::Acquire) {
            return false; // stopped, nothing new since
        }
        if self.shared.out_consumed.load(Ordering::Acquire) < out.pushed {
            return true;
        }
        self.shared.now_ns() < self.shared.out_done_at.load(Ordering::Acquire)
    }

    fn error(&self) -> Option<String> {
        CpalAudio::error(self)
    }

    fn stop(&mut self) {
        let out = self.out.get_mut();
        out.pending = Vec::new();
        out.pos = 0;
        let until = out.pushed.max(self.shared.out_discard_until.load(Ordering::Acquire));
        self.shared.out_discard_until.store(until, Ordering::Release);
    }
}

impl Drop for CpalAudio {
    fn drop(&mut self) {
        self.close();
    }
}

// ---------------------------------------------------------------- test support
/// Test doubles: a [`CpalAudio`] whose callbacks the test runs itself (no device), and a
/// bounded audio thread around any body. Not part of the API.
#[doc(hidden)]
pub mod testing {
    use super::*;

    /// The device side of a fake [`CpalAudio`]: runs the data callbacks and the clock.
    pub struct FakeDevice {
        input: InputSide,
        output: OutputSide,
        out_channels: usize,
        latency: Duration,
        shared: Arc<Shared>,
    }

    impl FakeDevice {
        /// Input callback with interleaved samples.
        pub fn capture(&mut self, interleaved: &[f32]) {
            self.input.on_data(interleaved);
        }

        /// Output callback for `frames` frames; returns all channels interleaved.
        pub fn render_interleaved(&mut self, frames: usize) -> Vec<f32> {
            let mut d = vec![0f32; frames * self.out_channels];
            self.output.on_data(&mut d, self.latency);
            d
        }

        /// Output callback for `frames` frames; returns channel 0.
        pub fn render(&mut self, frames: usize) -> Vec<f32> {
            let ch = self.out_channels;
            self.render_interleaved(frames).into_iter().step_by(ch).collect()
        }

        pub fn advance(&self, secs: f64) {
            if let TimeSource::Manual(t) = &self.shared.time {
                t.fetch_add((secs * 1e9) as u64, Ordering::AcqRel);
            }
        }

        /// The backend reports a fatal stream error (device unplugged).
        pub fn fail(&self, msg: &str) {
            let e = cpal::Error::with_message(cpal::ErrorKind::DeviceNotAvailable, msg.to_string());
            self.shared.on_error("sound output 'fake'", e);
        }
    }

    pub fn fake_audio(
        in_rate: u32,
        in_channels: usize,
        out_rate: u32,
        out_channels: usize,
        ring_s: f64,
        latency_s: f64,
    ) -> (CpalAudio, FakeDevice) {
        let shared = Arc::new(Shared::new(TimeSource::Manual(AtomicU64::new(100_000_000_000))));
        let (in_prod, in_cons) = HeapRb::<f32>::new(ring_len(in_rate, ring_s)).split();
        let (out_prod, out_cons) = HeapRb::<f32>::new(ring_len(out_rate, ring_s)).split();
        let info = OpenInfo { input_name: "fake".into(), input_rate: in_rate, output_name: "fake".into(), output_rate: out_rate };
        let audio = CpalAudio::assemble(Opened { info, in_cons, out_prod }, shared.clone(), None).expect("rate");
        let dev = FakeDevice {
            input: InputSide { prod: in_prod, channels: in_channels, shared: shared.clone() },
            output: OutputSide { cons: out_cons, channels: out_channels, rate: out_rate, consumed: 0, shared: shared.clone() },
            out_channels,
            latency: Duration::from_secs_f64(latency_s),
            shared,
        };
        (audio, dev)
    }

    /// A [`CpalAudio`] whose audio thread runs `body` in place of opening the devices and
    /// keeps its result alive until closed (8 kHz, rings unused).
    pub fn start_with<G: 'static>(
        body: impl FnOnce() -> Result<G, AudioError> + Send + 'static,
        open_timeout: Duration,
        teardown: Duration,
    ) -> Result<CpalAudio, AudioError> {
        let shared = Arc::new(Shared::new(TimeSource::Real(Instant::now())));
        let (_, in_cons) = HeapRb::<f32>::new(1).split();
        let (out_prod, _) = HeapRb::<f32>::new(1).split();
        let info = OpenInfo { input_name: "fake".into(), input_rate: FS, output_name: "fake".into(), output_rate: FS };
        let opened = Opened { info, in_cons, out_prod };
        let (thread, opened) = AudioThread::start(move || body().map(|g| (opened, g)), open_timeout, teardown)?;
        CpalAudio::assemble(opened, shared, Some(thread))
    }
}
