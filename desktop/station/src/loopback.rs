//! Two-station loopback (port of `hf_dsstv/station/loopback.py`): run a whole connected (ARQ) or
//! broadcast transfer offline, with no sound card, no rig and no wall-clock sleeping.
//!
//! Two [`Station`] engines (a no-op "VOX" rig that records its PTT, [`MemoryAudio`]) share one
//! [`ManualClock`] that is advanced in `step_s` steps. In each step every station's input gets
//!
//! - its own continuous AWGN stream, gaps included, at
//!   `sigma = sqrt(P_ref / 10^(snr_db/10) * 4000/2500)`, where `P_ref` is the mean power of a
//!   reference STANDARD data frame scaled exactly as the engine scales TX (peak = `tx_level`);
//! - the other station's played audio after the channel simulator, run per over as
//!   `simulate(over, snr_db = 300, channel, freq_hz, ppm, seed + over_index)` so it adds
//!   fading / offset / drift but effectively no noise of its own.
//!
//! A station never hears its own over, so the link is half-duplex. Overs are numbered globally in
//! start order (0-based, both stations). An over the drop hook rejects is not heard by the peer
//! (Ruling R9). With `save_dir` each over is written as `over_<NN>_<CALL>.wav`: the audio as
//! played (before the channel), 0.5 s of silence each side, 16-bit mono at 8 kHz, so
//! `python -m hf_dsstv.tools rx` decodes it unchanged.
//!
//! Guards: the segment table is empty and unverified and the rig has no frequency readout, as
//! in the Python harness; the busy floor is `None` (the detector learns it during the 10.5 s
//! warm-up both stations listen for first).
//!
//! Everything is seeded: the same arguments give the same run.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use hfcore::link::control::ControlMessage;
use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames::build_frame;
use hfcore::modem::params::{profile_by_id, profile_by_name, FS};
use hfcore::session::profile_select::{Family, DEFAULT_FAMILY};
use rand_chacha::rand_core::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rand_distr::{Distribution, Normal};

use crate::arq::ArqFactory;
use crate::config::StationConfig;
use crate::engine::{scale_to_peak, Station};
use crate::events::StationEvent;
use crate::picture::{compress_webp, encode_strips, load_image, prepare_image, SizePreset};
use crate::ports::{AudioPort, Clock, ManualClock, MemoryAudio, Rig, RigError};
use crate::segments::SegmentTable;
use crate::sim::simulate;

pub const SAVE_SILENCE_S: f64 = 0.5;
/// `simulate` only adds channel effects; the harness adds the noise.
pub const CHANNEL_SNR_DB: f64 = 300.0;
/// `BusyDetector::ready()` needs 10 s of audio before a busy-checked over.
pub const WARMUP_S: f64 = 10.5;
/// After the broadcast ends: time for the listener's last decodes.
pub const BROADCAST_GRACE_S: f64 = 15.0;

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn grid(t: f64) -> i64 {
    (t * FS as f64).round_ties_even() as i64
}

/// What the loopback runs: a broadcast (one over, striped), or a connected transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LoopbackMode {
    #[default]
    Broadcast,
    Connect,
}

/// Called once per over, in start order, with its global index, the station's call and the
/// control messages it carries; returning `true` blanks the over for the peer (Python's drop hook).
pub type DropHook = Arc<Mutex<dyn FnMut(usize, &str, &[ControlMessage]) -> bool + Send>>;

/// Build a [`DropHook`] from a closure.
pub fn drop_hook<F>(f: F) -> DropHook
where
    F: FnMut(usize, &str, &[ControlMessage]) -> bool + Send + 'static,
{
    Arc::new(Mutex::new(f))
}

/// Edits one station's config (by call) before it is built.
pub type CfgHook = Arc<dyn Fn(&str, &mut StationConfig) + Send + Sync>;

/// One over as played by a station (index is global, in start order).
#[derive(Clone, Debug, PartialEq)]
pub struct OverRecord {
    pub index: usize,
    pub call: String,
    /// Virtual time since the command.
    pub start_s: f64,
    /// As played (a cut over is shorter).
    pub duration_s: f64,
    /// The control messages the over carries.
    pub messages: Vec<ControlMessage>,
    /// The drop hook blanked this over for its peer.
    pub dropped: bool,
}

#[derive(Debug)]
pub struct LoopbackResult {
    pub success: bool,
    /// Total on-air time, both stations.
    pub airtime_s: f64,
    /// Command to the moment the listener held the whole picture (or the broadcast's end on a
    /// failure). Connected: command to the sender's session end.
    pub elapsed_s: f64,
    /// Saved over files (empty without `save_dir`).
    pub overs: Vec<PathBuf>,
    /// (virtual time since the command, event) from station A (the sender) and B (the listener).
    pub a_events: Vec<(f64, StationEvent)>,
    pub b_events: Vec<(f64, StationEvent)>,
    pub failure: Option<String>,
    pub over_log: Vec<OverRecord>,
    /// Pairs of overs from both stations whose audio spans overlap in time.
    pub collisions: usize,
    /// The profile the transfer used.
    pub profile: Option<String>,
    /// Connected mode only: the sender's effective transfer timeout.
    pub transfer_timeout_s: Option<f64>,
    /// Every PTT change of both stations: (call, virtual time since the command, keyed).
    pub ptt_log: Vec<(String, f64, bool)>,
}

/// Knobs beyond [`run_loopback`]'s arguments.
#[derive(Clone)]
pub struct LoopbackOptions {
    pub mode: LoopbackMode,
    pub preset: SizePreset,
    pub quality: u8,
    /// Fraction (0.25 = 25 % repair packets).
    pub redundancy: f64,
    pub save_dir: Option<PathBuf>,
    pub step_s: f64,
    /// Virtual time bound after the command.
    pub max_s: f64,
    pub cw_id: bool,
    /// The callee's operator answers each incoming call (`ask_delay_s` after it is shown)
    /// instead of the station accepting automatically.
    pub ask: bool,
    pub ask_delay_s: f64,
    /// With `ask`: decline instead of accept.
    pub decline: bool,
    /// The callee hears nothing (its receiver is fed silence and noise only).
    pub deaf_callee: bool,
    /// The operator's family for a connected call (the offer is capped by it).
    pub family: Family,
    pub drop: Option<DropHook>,
    pub station_cfg: Option<CfgHook>,
}

impl Default for LoopbackOptions {
    fn default() -> Self {
        LoopbackOptions {
            mode: LoopbackMode::Broadcast,
            preset: SizePreset::Qvga,
            quality: 60,
            redundancy: 0.25,
            save_dir: None,
            step_s: 0.1,
            max_s: 900.0,
            cw_id: false,
            ask: false,
            ask_delay_s: 2.0,
            decline: false,
            deaf_callee: false,
            family: DEFAULT_FAMILY,
            drop: None,
            station_cfg: None,
        }
    }
}

// ---------------------------------------------------------------- ports
/// A [`MemoryAudio`] the harness can still reach after the station owns the port.
#[derive(Clone)]
struct SharedAudio(Arc<Mutex<MemoryAudio>>);

impl AudioPort for SharedAudio {
    fn read(&mut self) -> Vec<f32> {
        lock(&self.0).read()
    }
    fn play(&mut self, s: Vec<f32>) {
        lock(&self.0).play(s)
    }
    fn is_playing(&self) -> bool {
        lock(&self.0).is_playing()
    }
    fn stop(&mut self) {
        lock(&self.0).stop()
    }
    fn error(&self) -> Option<String> {
        lock(&self.0).error()
    }
}

/// `hf_dsstv.rig.vox.VoxRig`: PTT is a no-op, no readouts; every PTT change is recorded.
struct VoxRig {
    clock: ManualClock,
    ptt: Arc<Mutex<Vec<(f64, bool)>>>,
}

impl Rig for VoxRig {
    fn name(&self) -> &str {
        "vox"
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        lock(&self.ptt).push((self.clock.now(), on));
        Ok(())
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        Ok(None)
    }
    fn set_freq(&mut self, _hz: f64) -> Result<(), RigError> {
        Ok(())
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        Ok(None)
    }
    fn close(&mut self) {}
}

fn new_station(
    cfg: StationConfig,
    audio: SharedAudio,
    ptt: Arc<Mutex<Vec<(f64, bool)>>>,
    clock: &ManualClock,
) -> Result<Station, String> {
    let factory = ArqFactory::for_station(&cfg);
    Station::new(
        cfg,
        Box::new(audio),
        Box::new(VoxRig { clock: clock.clone(), ptt }),
        Box::new(clock.clone()),
        SegmentTable { segments: vec![], source: "loopback".into(), verified: false },
        Box::new(factory),
        None,
    )
}

// ---------------------------------------------------------------- noise
/// Mean power of a STANDARD data frame scaled as the engine scales TX.
pub fn reference_power(tx_level: f64, center_hz: f64) -> Result<f64, String> {
    let prof = profile_by_name("STANDARD").ok_or("no STANDARD profile")?;
    let mut rng = ChaCha8Rng::seed_from_u64(12345);
    let pkts: Vec<Vec<u8>> = (0..prof.codewords_per_frame)
        .map(|_| {
            let mut b = vec![0u8; prof.info_bytes_per_codeword()];
            rng.fill_bytes(&mut b);
            b
        })
        .collect();
    let x = scale_to_peak(&build_frame(prof, FrameClass::Data, &pkts, center_hz)?, tx_level);
    Ok(x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64)
}

/// Noise sigma (flat 0..4 kHz) giving `snr_db` in 2500 Hz for a full-level over.
pub fn noise_sigma(snr_db: f64, tx_level: f64, center_hz: f64) -> Result<f64, String> {
    Ok((reference_power(tx_level, center_hz)? / 10f64.powf(snr_db / 10.0) * 4000.0 / 2500.0).sqrt())
}

// ---------------------------------------------------------------- the run
struct Side {
    call: String,
    station: Station,
    audio: SharedAudio,
    ptt: Arc<Mutex<Vec<(f64, bool)>>>,
    noise: ChaCha8Rng,
    events: Vec<(f64, StationEvent)>,
    played_seen: usize,
}

struct Live {
    src: usize,
    played_idx: usize,
    start_sample: i64,
    /// The over after the channel (full length as first played).
    rx: Vec<f64>,
    log_idx: usize,
}

fn failed(msg: impl Into<String>) -> LoopbackResult {
    LoopbackResult {
        success: false,
        airtime_s: 0.0,
        elapsed_s: 0.0,
        overs: vec![],
        a_events: vec![],
        b_events: vec![],
        failure: Some(msg.into()),
        over_log: vec![],
        collisions: 0,
        profile: None,
        transfer_timeout_s: None,
        ptt_log: vec![],
    }
}

static RUN_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Broadcast the picture at `img_path` from `caller` to `callee` over the simulated channel at the
/// QVGA preset, quality 60, 25 % redundancy (see [`run_loopback_with`] for the other knobs).
/// `strips`: band height in rows, or `None` for one whole picture. Success means the callee
/// decoded the picture: every band exactly as sent for strips, the one WebP for a whole picture.
#[allow(clippy::too_many_arguments)]
pub fn run_loopback(
    img_path: &Path,
    caller: &str,
    callee: &str,
    snr_db: f64,
    channel: &str,
    freq_hz: f64,
    ppm: f64,
    seed: u64,
    profile_id: u8,
    strips: Option<u16>,
) -> LoopbackResult {
    run_loopback_with(
        img_path,
        caller,
        callee,
        snr_db,
        channel,
        freq_hz,
        ppm,
        seed,
        profile_id,
        strips,
        &LoopbackOptions::default(),
    )
}

/// Run the transfer with `opts`. Broadcast: `profile_id` and `strips` apply. Connected
/// (`opts.mode == Connect`): the caller connects with `opts.family` and sends the picture; the
/// profile is the one the handshake chose, and `profile_id` and `strips` are ignored.
#[allow(clippy::too_many_arguments)]
pub fn run_loopback_with(
    img_path: &Path,
    caller: &str,
    callee: &str,
    snr_db: f64,
    channel: &str,
    freq_hz: f64,
    ppm: f64,
    seed: u64,
    profile_id: u8,
    strips: Option<u16>,
    opts: &LoopbackOptions,
) -> LoopbackResult {
    if !(opts.step_s > 0.0 && opts.step_s.is_finite()) {
        return failed("step_s must be positive");
    }
    if let Err(e) = simulate(&[0.0; 16], CHANNEL_SNR_DB, channel, 0.0, 0.0, 0, 0.0) {
        return failed(e);
    }
    let img = match load_image(img_path) {
        Ok(i) => i,
        Err(e) => return failed(e),
    };
    // keep the received pictures out of the user's rx dir
    let (rx_root, tmp) = match &opts.save_dir {
        Some(d) => (d.clone(), false),
        None => {
            let n = RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
            (std::env::temp_dir().join(format!("hf_dsstv_loopback_{}_{n}", std::process::id())), true)
        }
    };
    if let Err(e) = std::fs::create_dir_all(&rx_root) {
        return failed(format!("cannot create {}: {e}", rx_root.display()));
    }
    let r = run_inner(
        &img, img_path, caller, callee, snr_db, channel, freq_hz, ppm, seed, profile_id, strips, opts, &rx_root,
    );
    if tmp {
        let _ = std::fs::remove_dir_all(&rx_root);
    }
    r.unwrap_or_else(failed)
}

#[allow(clippy::too_many_arguments)]
fn run_inner(
    img: &image::RgbImage,
    img_path: &Path,
    caller: &str,
    callee: &str,
    snr_db: f64,
    channel: &str,
    freq_hz: f64,
    ppm: f64,
    seed: u64,
    profile_id: u8,
    strips: Option<u16>,
    opts: &LoopbackOptions,
    rx_root: &Path,
) -> Result<LoopbackResult, String> {
    let clock = ManualClock::new(0.0);
    let mut sides: Vec<Side> = Vec::new();
    for (k, call) in [caller, callee].into_iter().enumerate() {
        let mut cfg = StationConfig {
            callsign: call.to_string(),
            cw_id: opts.cw_id,
            auto_accept: !opts.ask,
            rx_dir: rx_root.join(format!("rx_{}", call.replace('/', "-"))).to_string_lossy().into_owned(),
            ..StationConfig::default()
        };
        if let Some(hook) = &opts.station_cfg {
            hook(call, &mut cfg);
        }
        let audio = SharedAudio(Arc::new(Mutex::new(MemoryAudio::new(clock.clone()))));
        let ptt = Arc::new(Mutex::new(Vec::new()));
        let station = new_station(cfg, audio.clone(), ptt.clone(), &clock)?;
        sides.push(Side {
            call: call.trim().to_uppercase(),
            station,
            audio,
            ptt,
            noise: ChaCha8Rng::seed_from_u64(seed.wrapping_mul(1000).wrapping_add(1000 + k as u64)),
            events: Vec::new(),
            played_seen: 0,
        });
    }
    let (tx_level, center_hz) = (StationConfig::default().tx_level, StationConfig::default().center_hz);
    let sigma = noise_sigma(snr_db, tx_level, center_hz)?;
    let normal = Normal::new(0.0, 1.0).map_err(|e| e.to_string())?;

    let mut live: Vec<Live> = Vec::new();
    let mut active: Vec<usize> = Vec::new(); // indices into `live`, overs still on air
    let mut log: Vec<OverRecord> = Vec::new();
    let mut accept_at: Vec<f64> = Vec::new(); // operator answers (ask mode), absolute times
    let mut t_cmd = 0.0f64;
    let mut sim_err: Option<String> = None;
    let mut sender_profile: Option<String> = None;
    let mut sender_timeout: Option<f64> = None;

    macro_rules! step {
        () => {{
            let t0 = clock.now();
            clock.advance(opts.step_s);
            let (s0, s1) = (grid(t0), grid(clock.now()));
            let n = (s1 - s0).max(0) as usize;
            for si in 0..2 {
                let mut x: Vec<f64> = (0..n).map(|_| normal.sample(&mut sides[si].noise) * sigma).collect();
                // the callee of a deaf run hears only noise; a dropped over is never heard
                if !(opts.deaf_callee && si == 1) {
                    for &li in &active {
                        let lv = &live[li];
                        if lv.src == si || log[lv.log_idx].dropped {
                            continue;
                        }
                        // shorter if the over was cut
                        let cur = lock(&sides[lv.src].audio.0).played[lv.played_idx].1.len() as i64;
                        let (lo, hi) = (s0.max(lv.start_sample), s1.min(lv.start_sample + cur));
                        for s in lo..hi {
                            x[(s - s0) as usize] += lv.rx[(s - lv.start_sample) as usize];
                        }
                    }
                }
                let x32: Vec<f32> = x.iter().map(|&v| v as f32).collect();
                lock(&sides[si].audio.0).push(&x32);
            }
            // an over that has fully played is never heard again
            active.retain(|&li| {
                let lv = &live[li];
                lv.start_sample + lock(&sides[lv.src].audio.0).played[lv.played_idx].1.len() as i64 > s1
            });
            for si in 0..2 {
                sides[si].station.poll();
                let now = clock.now() - t_cmd;
                let evs = sides[si].station.take_events();
                if si == 1 && opts.ask && evs.iter().any(|e| matches!(e, StationEvent::IncomingConnect { .. })) {
                    accept_at.push(clock.now() + opts.ask_delay_s);
                }
                sides[si].events.extend(evs.into_iter().map(|e| (now, e)));
                // new overs
                loop {
                    let idx = sides[si].played_seen;
                    let (start, x) = {
                        let a = lock(&sides[si].audio.0);
                        match a.played.get(idx) {
                            Some((s, x)) => (*s, x.clone()),
                            None => break,
                        }
                    };
                    sides[si].played_seen += 1;
                    let i = log.len();
                    let call = sides[si].call.clone();
                    let messages = sides[si].station.last_tx_messages();
                    let dropped = match &opts.drop {
                        Some(hook) => {
                            let mut f = lock(hook);
                            (*f)(i, &call, &messages)
                        }
                        None => false,
                    };
                    log.push(OverRecord {
                        index: i,
                        call,
                        start_s: start - t_cmd,
                        duration_s: x.len() as f64 / FS as f64,
                        messages,
                        dropped,
                    });
                    match simulate(&x, CHANNEL_SNR_DB, channel, freq_hz, ppm, seed.wrapping_add(i as u64), 0.0) {
                        Ok(rx) => {
                            live.push(Live {
                                src: si,
                                played_idx: idx,
                                start_sample: grid(start),
                                rx: rx.into_iter().map(f64::from).collect(),
                                log_idx: i,
                            });
                            active.push(live.len() - 1);
                        }
                        Err(e) => sim_err = Some(format!("channel simulator: {e}")),
                    }
                }
            }
            // the callee's operator answers an incoming call (ask mode)
            while accept_at.first().is_some_and(|&t| clock.now() >= t - 1e-9) {
                accept_at.remove(0);
                if opts.decline {
                    sides[1].station.decline_incoming();
                } else {
                    sides[1].station.accept_incoming();
                }
                let now = clock.now() - t_cmd;
                let evs = sides[1].station.take_events();
                sides[1].events.extend(evs.into_iter().map(|e| (now, e)));
            }
            if sides[0].station.role() == Some(crate::engine::Role::Sender) {
                if let Some(p) = sides[0].station.session_profile() {
                    sender_profile = Some(p);
                }
                if let Some(t) = sides[0].station.session_transfer_timeout_s() {
                    sender_timeout = Some(t);
                }
            }
        }};
    }

    while clock.now() < WARMUP_S - 1e-9 {
        step!();
    }
    t_cmd = clock.now();
    match opts.mode {
        LoopbackMode::Broadcast => {
            sides[0]
                .station
                .send_broadcast(img, opts.preset, opts.quality, profile_id, opts.redundancy, strips)?;
        }
        LoopbackMode::Connect => {
            let peer = sides[1].call.clone();
            sides[0].station.connect(&peer, img_path, opts.preset, opts.quality, opts.family)?;
        }
    }
    let evs = sides[0].station.take_events();
    sides[0].events.extend(evs.into_iter().map(|e| (0.0, e)));

    let mut a_end: Option<f64> = None;
    let mut timed_out = false;
    loop {
        let rel = clock.now() - t_cmd;
        if a_end.is_none() && sides[0].station.session_state().is_none() {
            a_end = Some(rel);
        }
        if let Some(end) = a_end {
            if !sides[0].station.transmitting() {
                match opts.mode {
                    // the callee's last over (its Disconnect answer, if any) must be out too
                    LoopbackMode::Connect => {
                        if sides[1].station.session_state().is_none() && !sides[1].station.transmitting() {
                            break;
                        }
                    }
                    // bands arrive one by one: wait out the grace
                    LoopbackMode::Broadcast => {
                        if rel >= end + BROADCAST_GRACE_S {
                            break;
                        }
                    }
                }
            }
        }
        if sim_err.is_some() {
            break;
        }
        if rel >= opts.max_s {
            timed_out = true;
            break;
        }
        step!();
    }

    for lv in &live {
        // final durations (a cut over is shorter than first played)
        log[lv.log_idx].duration_s = lock(&sides[lv.src].audio.0).played[lv.played_idx].1.len() as f64 / FS as f64;
    }

    // what the listener holds
    let got: Vec<(&StationEvent, f64)> = sides[1].events.iter().map(|(t, e)| (e, *t)).collect();
    let prepared = prepare_image(img, opts.preset);
    let mut b_image: Option<f64> = None;
    let image_ok = match (opts.mode, strips) {
        (LoopbackMode::Broadcast, Some(rows)) => {
            // every band must arrive exactly as sent
            let expected = encode_strips(&prepared, opts.quality, rows as u32);
            let mut ok_bands = std::collections::BTreeSet::new();
            for (e, t) in &got {
                if let StationEvent::RxImage { header, webp, .. } = e {
                    if header.strip_count as usize == expected.len()
                        && expected.get(header.strip_index as usize).is_some_and(|b| b == webp)
                    {
                        ok_bands.insert(header.strip_index);
                        b_image = Some(*t);
                    }
                }
            }
            !expected.is_empty() && ok_bands.len() == expected.len()
        }
        _ => {
            let expected = compress_webp(&prepared, opts.quality);
            let hit = got.iter().find(|(e, _)| {
                matches!(e, StationEvent::RxImage { header, webp, .. } if header.strip_count == 0 && *webp == expected)
            });
            b_image = hit.map(|(_, t)| *t);
            hit.is_some()
        }
    };
    let failure = if let Some(e) = sim_err {
        Some(e)
    } else if opts.mode == LoopbackMode::Connect {
        let sender_end = final_state(&sides[0].events, "sender");
        if timed_out && a_end.is_none() {
            Some(format!("timed out after {:.0} s", opts.max_s))
        } else if sender_end.as_ref().is_none_or(|(s, _)| s != "DONE") {
            Some(sender_end.map(|(_, d)| d).unwrap_or_else(|| "the sender did not finish".into()))
        } else if !image_ok {
            Some("the receiver has no matching picture".to_string())
        } else {
            None
        }
    } else if !image_ok {
        Some(if timed_out { "timed out".to_string() } else { "the listener did not decode the picture".to_string() })
    } else {
        None
    };
    let elapsed = match opts.mode {
        LoopbackMode::Connect => a_end.unwrap_or(clock.now() - t_cmd),
        LoopbackMode::Broadcast => if image_ok { b_image.or(a_end) } else { a_end }.unwrap_or(clock.now() - t_cmd),
    };

    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(dir) = &opts.save_dir {
        let pad = vec![0f32; (SAVE_SILENCE_S * FS as f64) as usize];
        for lv in &live {
            let x = lock(&sides[lv.src].audio.0).played[lv.played_idx].1.clone();
            let rec = &log[lv.log_idx];
            let p = dir.join(format!("over_{:02}_{}.wav", rec.index, rec.call.replace('/', "-")));
            let all: Vec<f32> = pad.iter().chain(x.iter()).chain(pad.iter()).copied().collect();
            write_wav_8k(&p, &all)?;
            paths.push(p);
        }
    }

    let mut ptt_log: Vec<(String, f64, bool)> = Vec::new();
    for s in &sides {
        for (t, on) in lock(&s.ptt).iter() {
            ptt_log.push((s.call.clone(), t - t_cmd, *on));
        }
    }
    let profile = match opts.mode {
        LoopbackMode::Connect => sender_profile,
        LoopbackMode::Broadcast => profile_by_id(profile_id).map(|p| p.name.to_string()),
    };

    let [a, b] = <[Side; 2]>::try_from(sides).map_err(|_| "two stations".to_string())?;
    Ok(LoopbackResult {
        success: failure.is_none(),
        airtime_s: log.iter().map(|r| r.duration_s).sum(),
        elapsed_s: elapsed,
        overs: paths,
        a_events: a.events,
        b_events: b.events,
        failure,
        collisions: count_collisions(&log),
        over_log: log,
        profile,
        transfer_timeout_s: sender_timeout,
        ptt_log,
    })
}

/// (state, detail) of the last terminal SessionUpdate for `role` (Python `_final_state`).
fn final_state(events: &[(f64, StationEvent)], role: &str) -> Option<(String, String)> {
    let mut out = None;
    for (_, e) in events {
        if let StationEvent::SessionUpdate { role: r, state, detail } = e {
            if r == role && (state == "DONE" || state == "FAILED") {
                out = Some((state.clone(), detail.clone()));
            }
        }
    }
    out
}

/// Pairs of overs from different stations whose audio spans overlap in time (audio only: PTT
/// lead and tail are not part of an over's span).
pub fn count_collisions(log: &[OverRecord]) -> usize {
    let mut n = 0;
    for (i, r) in log.iter().enumerate() {
        for q in &log[i + 1..] {
            if q.call != r.call && q.start_s < r.start_s + r.duration_s && r.start_s < q.start_s + q.duration_s {
                n += 1;
            }
        }
    }
    n
}

// ---------------------------------------------------------------- WAV and cross-decode helpers
/// 16-bit mono PCM at 8 kHz (what `python -m hf_dsstv.tools` reads and writes: it accepts
/// 8000-48000 Hz and writes `PCM_16`).
pub fn write_wav_8k(path: &Path, x: &[f32]) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: FS as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| format!("{}: {e}", path.display()))?;
    for &v in x {
        let s = if v.is_finite() { (v.clamp(-1.0, 1.0) as f64 * 32767.0).round() as i16 } else { 0 };
        w.write_sample(s).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

/// Read a WAV (any rate, first channel, int or float) as 8 kHz modem-rate audio.
pub fn read_wav_8k(path: &Path) -> Result<Vec<f32>, String> {
    let mut r = hound::WavReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let all: Vec<f64> = match spec.sample_format {
        hound::SampleFormat::Float => {
            r.samples::<f32>().map(|s| s.map(f64::from)).collect::<Result<_, _>>().map_err(|e| e.to_string())?
        }
        hound::SampleFormat::Int => {
            let scale = 2f64.powi(spec.bits_per_sample as i32 - 1);
            r.samples::<i32>().map(|s| s.map(|v| v as f64 / scale)).collect::<Result<_, _>>().map_err(|e| e.to_string())?
        }
    };
    let mono: Vec<f64> = all.chunks(ch).map(|c| c[0]).collect();
    let y = if spec.sample_rate == FS as u32 { mono } else { hfcore::audio::resample::to_modem_rate(&mono, spec.sample_rate) };
    Ok(y.into_iter().map(|v| v as f32).collect())
}

/// Play `audio` (8 kHz) into one listening station in 0.1 s steps on a manual clock, followed by
/// `tail_s` of silence so the last frames decode, and return every event it raised. The
/// station is `ZL9ZZZ` (unlikely to be the sender), unverified segments, no rig readout.
pub fn station_rx(audio: &[f32], tail_s: f64) -> Result<Vec<StationEvent>, String> {
    let clock = ManualClock::new(0.0);
    let shared = SharedAudio(Arc::new(Mutex::new(MemoryAudio::new(clock.clone()))));
    let rx_root = std::env::temp_dir().join(format!(
        "hf_dsstv_station_rx_{}_{}",
        std::process::id(),
        RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let cfg = StationConfig {
        callsign: "ZL9ZZZ".into(),
        rx_dir: rx_root.to_string_lossy().into_owned(),
        ..StationConfig::default()
    };
    let ptt = Arc::new(Mutex::new(Vec::new()));
    let mut st = new_station(cfg, shared.clone(), ptt, &clock)?;
    let mut events = Vec::new();
    let block = FS / 10;
    let total = audio.len() + (tail_s * FS as f64) as usize;
    let mut pos = 0;
    while pos < total {
        let end = (pos + block).min(total);
        let chunk: Vec<f32> = (pos..end).map(|i| audio.get(i).copied().unwrap_or(0.0)).collect();
        lock(&shared.0).push(&chunk);
        clock.advance((end - pos) as f64 / FS as f64);
        st.poll();
        events.extend(st.take_events());
        pos = end;
    }
    drop(st);
    let _ = std::fs::remove_dir_all(&rx_root);
    Ok(events)
}
