//! Station engine tests (port of tests/station/test_engine.py and
//! test_operator_overrides.py): ManualClock + MemoryAudio + FakeRig, no real I/O.
//!
//! Python's tests drive connected-mode sessions (`connect()`) to exercise engine rules that
//! are not ARQ-specific (guards, PTT timing, faults). Phase 1 has no ARQ, so those tests use a
//! broadcast or a scripted `StubSession` instead and keep the Python name; tests that need
//! ARQ sessions themselves are listed in the task report.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hfcore::link::callsign;
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets::{pack, Packet, PacketType};
use hfcore::modem::frames::build_frame;
use hfcore::modem::params::{profile_by_name, FRAME_SAMPLES, FS};
use hfstation::actions::{Action, FrameSpec, SessionEvent, Transmit};
use hfstation::config::{Country, StationConfig};
use hfstation::cwid::{cw_id_audio, cw_id_seconds};
use hfstation::engine::{
    scale_to_peak, Role, Station, CW_CLEAR_CAP_S, CW_GAP_S, CW_PEER_WPM, CW_REPLY_MARGIN_S, PLAY_SLACK_S,
};
use hfstation::events::StationEvent as Ev;
use hfstation::picture::{compress_webp, encode_strips, prepare_image, SizePreset};
use hfstation::ports::{AudioPort, Clock, FakeRig, ManualClock, MemoryAudio, Rig, RigError};
use hfstation::segments::{Segment, SegmentTable};
use hfstation::arq::ArqFactory;
use hfstation::session::{IgnoreConnects, Session, SessionFactory};
use hfcore::link::control::{to_packet, ControlMessage, DisconnectReason, Over};
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::profile_select::Family;
use hfstation::state::{load_busy_floor, save_busy_floor};
use image::{Rgb, RgbImage};
use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha8Rng;
use rand_distr::{Distribution, Normal};
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;
use serde_json::Value;

const DT: f64 = 0.1;
const NOISE_SD: f64 = 1e-3;
const DIAL: f64 = 14_100_000.0;
const QUALITY: u8 = 60;
const REDUNDANCY: f64 = 0.25;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn standard() -> u8 {
    profile_by_name("STANDARD").unwrap().id
}

fn unverified() -> SegmentTable {
    SegmentTable { segments: vec![], source: "test table".into(), verified: false }
}

fn verified() -> SegmentTable {
    SegmentTable {
        segments: vec![Segment { band: "20m".into(), start_hz: 14_070_000, end_hz: 14_095_000, note: "digital".into() }],
        source: "test".into(),
        verified: true,
    }
}

// ---------------------------------------------------------------- fakes
#[derive(Default)]
struct AudioFaults {
    panic_is_playing: Option<String>,
    panic_play: Option<String>,
    /// the device stopped calling back without an error: `is_playing` stays true forever
    stall_playing: bool,
    stops: usize,
}

/// A MemoryAudio the test can still reach after the station owns the port.
struct SharedAudio {
    inner: Arc<Mutex<MemoryAudio>>,
    faults: Arc<Mutex<AudioFaults>>,
}

impl AudioPort for SharedAudio {
    fn read(&mut self) -> Vec<f32> {
        lock(&self.inner).read()
    }
    fn play(&mut self, s: Vec<f32>) {
        let fault = lock(&self.faults).panic_play.clone();
        if let Some(msg) = fault {
            panic!("{msg}");
        }
        lock(&self.inner).play(s)
    }
    fn is_playing(&self) -> bool {
        let fault = lock(&self.faults).panic_is_playing.clone();
        if let Some(msg) = fault {
            panic!("{msg}");
        }
        if lock(&self.faults).stall_playing {
            return true;
        }
        lock(&self.inner).is_playing()
    }
    fn stop(&mut self) {
        lock(&self.faults).stops += 1;
        lock(&self.inner).stop()
    }
    fn error(&self) -> Option<String> {
        lock(&self.inner).error()
    }
}

/// A FakeRig with no frequency readout (VOX / serial PTT), still recording PTT.
struct NoFreqRig(FakeRig);

impl Rig for NoFreqRig {
    fn name(&self) -> &str {
        "nofreq"
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        self.0.ptt(on)
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        Ok(None)
    }
    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        self.0.set_freq(hz)
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        self.0.get_mode()
    }
    fn close(&mut self) {
        self.0.close()
    }
}

/// `hf_dsstv.rig.vox.VoxRig`: PTT is a no-op, no readouts.
struct VoxRig;

impl Rig for VoxRig {
    fn name(&self) -> &str {
        "vox"
    }
    fn ptt(&mut self, _on: bool) -> Result<(), RigError> {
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

/// A FakeRig whose `get_freq` panics while `armed` (a bug in a rig backend).
struct PanicFreqRig {
    rig: FakeRig,
    armed: Arc<AtomicBool>,
}

impl Rig for PanicFreqRig {
    fn name(&self) -> &str {
        "panicky"
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        self.rig.ptt(on)
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        if self.armed.load(Ordering::SeqCst) {
            panic!("rig backend bug in get_freq");
        }
        self.rig.get_freq()
    }
    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        self.rig.set_freq(hz)
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        self.rig.get_mode()
    }
    fn close(&mut self) {
        self.rig.close()
    }
}

// ---------------------------------------------------------------- stub session
#[derive(Clone, Debug, PartialEq)]
enum Call {
    Done(u32, f64),
    Timer(String, f64),
    Control,
    Data,
}

#[derive(Default)]
struct StubState {
    state: String,
    calls: Vec<Call>,
    start: Vec<Action>,
    on_timer: HashMap<String, Vec<Action>>,
    on_done: HashMap<u32, Vec<Action>>,
    /// timers on which the session gives up (FAILED, nothing pending)
    give_up: HashSet<String>,
    pending: Option<u32>,
    panic_start: bool,
    panic_abort: bool,
}

/// Python's StubSession: scripted actions, every call recorded with the clock time.
#[derive(Clone)]
struct Stub {
    s: Arc<Mutex<StubState>>,
    clock: ManualClock,
    peer: String,
    /// session id reported to the engine (routes picture packets of that transfer here)
    sid: Option<u8>,
    /// a received picture the session reports (header, WebP bytes)
    pic: Option<(hfcore::picture::transfer::ImageHeader, Vec<u8>)>,
}

impl Stub {
    fn new(clock: &ManualClock, start: Vec<Action>) -> Stub {
        let st = StubState { state: "RUNNING".into(), start, ..Default::default() };
        Stub { s: Arc::new(Mutex::new(st)), clock: clock.clone(), peer: "ZL2BBB".into(), sid: None, pic: None }
    }
    fn with_sid(mut self, sid: u8) -> Stub {
        self.sid = Some(sid);
        self
    }
    fn with_picture(mut self, header: hfcore::picture::transfer::ImageHeader, webp: Vec<u8>) -> Stub {
        self.pic = Some((header, webp));
        self
    }
    fn on_timer(&self, name: &str, acts: Vec<Action>) {
        lock(&self.s).on_timer.insert(name.into(), acts);
    }
    fn on_done(&self, id: u32, acts: Vec<Action>) {
        lock(&self.s).on_done.insert(id, acts);
    }
    fn calls(&self) -> Vec<Call> {
        lock(&self.s).calls.clone()
    }
    fn dones(&self) -> Vec<(u32, f64)> {
        self.calls().into_iter().filter_map(|c| if let Call::Done(id, t) = c { Some((id, t)) } else { None }).collect()
    }
    fn track(st: &mut StubState, acts: &[Action]) {
        for a in acts {
            if let Action::Transmit(t) = a {
                st.pending = Some(t.tx_id);
            }
        }
    }
    fn boxed(&self) -> Box<dyn Session> {
        Box::new(self.clone())
    }
}

impl Session for Stub {
    fn start(&mut self) -> Vec<Action> {
        let mut st = lock(&self.s);
        if st.panic_start {
            drop(st);
            panic!("bad start");
        }
        let acts = std::mem::take(&mut st.start);
        Stub::track(&mut st, &acts);
        acts
    }
    fn on_tx_done(&mut self, tx_id: u32) -> Vec<Action> {
        let mut st = lock(&self.s);
        st.calls.push(Call::Done(tx_id, self.clock.now()));
        let acts = st.on_done.remove(&tx_id).unwrap_or_default();
        Stub::track(&mut st, &acts);
        acts
    }
    fn abort(&mut self) -> Vec<Action> {
        let mut st = lock(&self.s);
        if st.panic_abort {
            drop(st);
            panic!("abort bug");
        }
        st.state = "FAILED".into();
        Vec::new()
    }
    fn on_control(&mut self, _msg: &hfcore::link::control::ControlMessage, _snr_db: f64) -> Vec<Action> {
        lock(&self.s).calls.push(Call::Control);
        Vec::new()
    }
    fn on_data_frame(&mut self, _frame: &hfcore::modem::frames::DecodedFrame) -> Vec<Action> {
        lock(&self.s).calls.push(Call::Data);
        Vec::new()
    }
    fn session_id(&self) -> Option<u8> {
        self.sid
    }
    fn received_picture(&self) -> Option<(&hfcore::picture::transfer::ImageHeader, &[u8])> {
        self.pic.as_ref().map(|(h, w)| (h, w.as_slice()))
    }
    fn on_timer(&mut self, name: &str) -> Vec<Action> {
        let mut st = lock(&self.s);
        st.calls.push(Call::Timer(name.into(), self.clock.now()));
        if st.give_up.contains(name) {
            st.state = "FAILED".into();
            st.pending = None;
            return vec![Action::Notify(SessionEvent::StateChanged {
                state: "FAILED".into(),
                detail: "transfer timed out".into(),
            })];
        }
        let acts = st.on_timer.remove(name).unwrap_or_default();
        Stub::track(&mut st, &acts);
        acts
    }
    fn state(&self) -> &str {
        // a &str borrowed from the mutex cannot be returned: the stub's states are fixed words
        match lock(&self.s).state.as_str() {
            "FAILED" => "FAILED",
            "DONE" => "DONE",
            _ => "RUNNING",
        }
    }
    fn peer(&self) -> &str {
        &self.peer
    }
    fn is_terminal(&self) -> bool {
        matches!(lock(&self.s).state.as_str(), "FAILED" | "DONE")
    }
    fn pending_tx_id(&self) -> Option<u32> {
        lock(&self.s).pending
    }
}

/// Answers every Connect with a stub session that sends an Accept (the phase-2 ArqReceiver
/// in miniature), recording (from, to).
#[derive(Clone)]
struct AcceptFactory {
    clock: ManualClock,
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl AcceptFactory {
    fn new(clock: &ManualClock) -> AcceptFactory {
        AcceptFactory { clock: clock.clone(), seen: Arc::default() }
    }
    fn seen(&self) -> Vec<(String, String)> {
        lock(&self.seen).clone()
    }
}

impl SessionFactory for AcceptFactory {
    fn on_connect(
        &mut self,
        msg: &hfcore::link::control::Connect,
        _snr_db: f64,
    ) -> Result<Option<Box<dyn Session>>, String> {
        lock(&self.seen).push((msg.from_call.clone(), msg.to_call.clone()));
        let accept = control_frame(PacketType::Accept, &msg.to_call, &msg.from_call, msg.session_id, &[2, 10]);
        let mut stub = Stub::new(&self.clock, vec![tx(vec![accept], 1)]);
        stub.peer = msg.from_call.clone();
        Ok(Some(Box::new(stub)))
    }
}

// ---------------------------------------------------------------- frames
fn control_frame(ptype: PacketType, from: &str, to: &str, sid: u8, fields: &[u8]) -> FrameSpec {
    let robust = profile_by_name("ROBUST").unwrap();
    let mut payload = Vec::new();
    payload.extend_from_slice(&callsign::pack(from));
    payload.extend_from_slice(&callsign::pack(to));
    payload.extend_from_slice(fields);
    let pkt = pack(&Packet { ptype, transfer_id: sid, index: 0, payload }, robust.info_bytes_per_codeword());
    (robust.id, FrameClass::Control, vec![pkt])
}

/// Ack("ZL4DOG", "ZL2BBB", 9, received 1, needed 2, not decoded, snr 10), `n` times.
fn ack_frames(n: usize) -> Vec<FrameSpec> {
    vec![control_frame(PacketType::Ack, "ZL4DOG", "ZL2BBB", 9, &[0, 1, 0, 2, 0, 10]); n]
}

fn connect_spec(to: &str, from: &str, sid: u8) -> FrameSpec {
    control_frame(PacketType::Connect, from, to, sid, &[1, 2])
}

fn frame_audio(spec: &FrameSpec, level: f64) -> Vec<f64> {
    let p = hfcore::modem::params::profile_by_id(spec.0).unwrap();
    let x = build_frame(p, spec.1, &spec.2, 1500.0).unwrap();
    let peak = x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    x.iter().map(|v| v * level / peak).collect()
}

fn tx(frames: Vec<FrameSpec>, id: u32) -> Action {
    Action::Transmit(Transmit { frames, cw_id: false, needs_busy_check: false, tx_id: id })
}

fn tx_busy(frames: Vec<FrameSpec>, id: u32) -> Action {
    Action::Transmit(Transmit { frames, cw_id: false, needs_busy_check: true, tx_id: id })
}

fn cw_tx(id: u32) -> Action {
    Action::Transmit(Transmit { frames: vec![], cw_id: true, needs_busy_check: false, tx_id: id })
}

fn timer(name: &str, s: f64) -> Action {
    Action::SetTimer { name: name.into(), delay_s: s }
}

// ---------------------------------------------------------------- nodes
type RigWrap = Box<dyn FnOnce(FakeRig) -> Box<dyn Rig>>;
type CfgEdit = Box<dyn FnOnce(&mut StationConfig)>;

struct Setup {
    segments: SegmentTable,
    seed: u64,
    rig: Option<RigWrap>,
    factory: Option<Box<dyn SessionFactory>>,
    busy_floor: Option<f64>,
    cfg: Option<CfgEdit>,
}

impl Default for Setup {
    fn default() -> Self {
        Setup { segments: unverified(), seed: 0, rig: None, factory: None, busy_floor: None, cfg: None }
    }
}

type Extra = Box<dyn FnMut(usize) -> Vec<f64>>;

/// One station plus its fakes; `hear` queues audio that arrives in real time.
struct Node {
    clock: ManualClock,
    audio: Arc<Mutex<MemoryAudio>>,
    faults: Arc<Mutex<AudioFaults>>,
    rig: FakeRig,
    station: Station,
    events: Vec<Ev>,
    noise: ChaCha8Rng,
    queued: Vec<f64>,
    extra: Option<Extra>,
    pushed: usize,
    cfg: StationConfig,
}

impl Node {
    fn new(dir: &Path, call: &str, clock: &ManualClock) -> Node {
        Node::with(dir, call, clock, Setup::default())
    }

    fn with(dir: &Path, call: &str, clock: &ManualClock, s: Setup) -> Node {
        let mut cfg = StationConfig {
            callsign: call.into(),
            rx_dir: dir.join(if call.is_empty() { "nocall" } else { call }).to_string_lossy().into_owned(),
            ..Default::default()
        };
        if let Some(f) = s.cfg {
            f(&mut cfg);
        }
        let audio = Arc::new(Mutex::new(MemoryAudio::new(clock.clone())));
        let faults = Arc::new(Mutex::new(AudioFaults::default()));
        let rig = FakeRig::new(clock.clone(), DIAL, "USB");
        let boxed_rig: Box<dyn Rig> = match s.rig {
            Some(f) => f(rig.clone()),
            None => Box::new(rig.clone()),
        };
        let station = Station::new(
            cfg.clone(),
            Box::new(SharedAudio { inner: audio.clone(), faults: faults.clone() }),
            boxed_rig,
            Box::new(clock.clone()),
            s.segments,
            s.factory.unwrap_or_else(|| Box::new(IgnoreConnects)),
            s.busy_floor,
        )
        .unwrap();
        Node {
            clock: clock.clone(),
            audio,
            faults,
            rig,
            station,
            events: Vec::new(),
            noise: ChaCha8Rng::seed_from_u64(s.seed + 100),
            queued: Vec::new(),
            extra: None,
            pushed: 0,
            cfg,
        }
    }

    fn hear(&mut self, x: &[f64]) {
        self.queued.extend_from_slice(x);
    }

    fn input(&mut self, n: usize) -> Vec<f64> {
        let normal = Normal::new(0.0, NOISE_SD).unwrap();
        let mut x: Vec<f64> = (0..n).map(|_| normal.sample(&mut self.noise)).collect();
        let k = n.min(self.queued.len());
        for (i, v) in self.queued.drain(..k).enumerate() {
            x[i] += v;
        }
        if let Some(f) = self.extra.as_mut() {
            for (xi, e) in x.iter_mut().zip(f(n)) {
                *xi += e;
            }
        }
        x
    }

    fn poll(&mut self) {
        self.station.poll();
        let ev = self.station.take_events();
        self.events.extend(ev);
    }

    fn ptt_times(&self, on: bool) -> Vec<f64> {
        self.rig.ptt_times(on)
    }
    fn played(&self) -> Vec<(f64, Vec<f32>)> {
        lock(&self.audio).played.clone()
    }
    fn is_playing(&self) -> bool {
        lock(&self.audio).is_playing()
    }

    fn logs(&self) -> Vec<String> {
        self.events.iter().filter_map(|e| if let Ev::Log(m) = e { Some(m.clone()) } else { None }).collect()
    }
    fn blocked(&self) -> Vec<String> {
        self.events.iter().filter_map(|e| if let Ev::Blocked { reason } = e { Some(reason.clone()) } else { None }).collect()
    }
    fn rig_problems(&self) -> Vec<String> {
        self.events.iter().filter_map(|e| if let Ev::RigProblem { message } = e { Some(message.clone()) } else { None }).collect()
    }
    fn updates(&self) -> Vec<(String, String, String)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                Ev::SessionUpdate { role, state, detail } => Some((role.clone(), state.clone(), detail.clone())),
                _ => None,
            })
            .collect()
    }
    fn started(&self) -> Vec<String> {
        self.events.iter().filter_map(|e| if let Ev::TxStarted { kind } = e { Some(kind.clone()) } else { None }).collect()
    }
    fn finished(&self) -> usize {
        self.events.iter().filter(|e| matches!(e, Ev::TxFinished { .. })).count()
    }
    fn rx_images(&self) -> Vec<Ev> {
        self.events.iter().filter(|e| matches!(e, Ev::RxImage { .. })).cloned().collect()
    }
    fn count(&self, f: impl Fn(&Ev) -> bool) -> usize {
        self.events.iter().filter(|e| f(e)).count()
    }

    fn send(&mut self, img: &RgbImage) {
        self.station.send_broadcast(img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, Some(16)).unwrap();
    }
}

fn step_links(nodes: &mut [Node], links: &[(usize, usize)], dt: f64) {
    let clock = nodes[0].clock.clone();
    let t0 = clock.now();
    clock.advance(dt);
    let t1 = clock.now();
    let n = ((t1 * FS as f64).round_ties_even() - (t0 * FS as f64).round_ties_even()) as usize;
    let mut ins: Vec<Vec<f64>> = nodes.iter_mut().map(|nd| nd.input(n)).collect();
    for &(src, dst) in links {
        let p = lock(&nodes[src].audio).played_between(t0, t1);
        for (x, v) in ins[dst].iter_mut().zip(p) {
            *x += v as f64;
        }
    }
    for (nd, x) in nodes.iter_mut().zip(ins) {
        let x32: Vec<f32> = x.iter().map(|&v| v as f32).collect();
        lock(&nd.audio).push(&x32);
        nd.pushed += n;
    }
    for nd in nodes.iter_mut() {
        nd.poll();
    }
}

fn run_links(nodes: &mut [Node], seconds: f64, links: &[(usize, usize)], dt: f64) {
    for _ in 0..(seconds / dt).round() as usize {
        step_links(nodes, links, dt);
    }
}

fn run_until_links(nodes: &mut [Node], cond: impl Fn(&[Node]) -> bool, max_s: f64, links: &[(usize, usize)], dt: f64) {
    let end = nodes[0].clock.now() + max_s;
    while !cond(nodes) {
        assert!(nodes[0].clock.now() < end, "condition not reached in time");
        step_links(nodes, links, dt);
    }
}

fn step(a: &mut Node) {
    step_links(std::slice::from_mut(a), &[], DT);
}

fn run(a: &mut Node, seconds: f64) {
    run_links(std::slice::from_mut(a), seconds, &[], DT);
}

fn run_dt(a: &mut Node, seconds: f64, dt: f64) {
    run_links(std::slice::from_mut(a), seconds, &[], dt);
}

fn run_until(a: &mut Node, cond: impl Fn(&Node) -> bool, max_s: f64) {
    run_until_links(std::slice::from_mut(a), |n| cond(&n[0]), max_s, &[], DT);
}

fn run_until_dt(a: &mut Node, cond: impl Fn(&Node) -> bool, max_s: f64, dt: f64) {
    run_until_links(std::slice::from_mut(a), |n| cond(&n[0]), max_s, &[], dt);
}

fn warm(a: &mut Node) {
    run(a, 10.5); // BusyDetector::ready() needs 10 s of audio
}

fn picture(color: [u8; 3]) -> RgbImage {
    RgbImage::from_pixel(16, 12, Rgb(color))
}

fn red() -> RgbImage {
    picture([200, 30, 30])
}

/// Band-limited noise 1300-1700 Hz: someone else in our passband.
fn occupant(seconds: f64, seed: u64, level: f64) -> Extra {
    let n = (seconds * FS as f64) as usize;
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let normal = Normal::new(0.0, 1.0).unwrap();
    let mut spec: Vec<Complex<f64>> = (0..n).map(|_| Complex::new(normal.sample(&mut rng), 0.0)).collect();
    let mut planner = FftPlanner::<f64>::new();
    planner.plan_fft_forward(n).process(&mut spec);
    for (k, c) in spec.iter_mut().enumerate() {
        let f = k.min(n - k) as f64 * FS as f64 / n as f64;
        if !(1300.0..=1700.0).contains(&f) {
            *c = Complex::new(0.0, 0.0);
        }
    }
    planner.plan_fft_inverse(n).process(&mut spec);
    let mut x: Vec<f64> = spec.iter().map(|c| c.re / n as f64).collect();
    let sd = (x.iter().map(|v| v * v).sum::<f64>() / n as f64 - (x.iter().sum::<f64>() / n as f64).powi(2)).sqrt();
    for v in x.iter_mut() {
        *v *= level / sd;
    }
    let mut pos = 0usize;
    Box::new(move |k| {
        let out: Vec<f64> = (pos..pos + k).map(|i| x.get(i).copied().unwrap_or(0.0)).collect();
        pos += k;
        out
    })
}

fn occ(seconds: f64) -> Extra {
    occupant(seconds, 5, 0.05)
}

fn peer_cw_window(peer: &str, cw_wpm: u32) -> f64 {
    CW_GAP_S + cw_id_seconds(peer, (cw_wpm as f64).min(CW_PEER_WPM)).unwrap() + CW_REPLY_MARGIN_S
}

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn cfg(f: impl FnOnce(&mut StationConfig) + 'static) -> Option<CfgEdit> {
    Some(Box::new(f))
}

fn peak(x: &[f32]) -> f64 {
    x.iter().fold(0.0f64, |m, v| m.max((*v as f64).abs()))
}

// ---------------------------------------------------------------- compile-time
#[test]
fn station_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Station>();
}

// ---------------------------------------------------------------- broadcast end to end
#[test]
fn test_broadcast_reaches_second_station_but_not_itself() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut nodes = vec![
        Node::new(d.path(), "ZL4DOG", &clock),
        Node::with(d.path(), "ZL2BBB", &clock, Setup { seed: 1, ..Default::default() }),
    ];
    let links = [(0, 1), (0, 0)]; // A also hears its own transmission
    run_links(&mut nodes, 10.5, &links, DT);
    let img = red();
    nodes[0].send(&img);
    run_until_links(&mut nodes, |n| !n[1].rx_images().is_empty() && n[0].finished() > 0, 120.0, &links, DT);
    run_links(&mut nodes, 8.0, &links, DT); // let any late decode at A surface

    // a broadcast is sent as strips: one RxImage per band, each band exactly as sent
    let bands = encode_strips(&prepare_image(&img, SizePreset::Small), QUALITY, 16);
    let ev = nodes[1].rx_images();
    assert_eq!(ev.len(), bands.len());
    let mut idx: Vec<u8> = Vec::new();
    let mut last = None;
    for e in &ev {
        let Ev::RxImage { from, header, webp, path, decoded } = e else { unreachable!() };
        idx.push(header.strip_index);
        assert_eq!(from, "ZL4DOG");
        assert!(*decoded);
        assert_eq!(webp, &bands[header.strip_index as usize]);
        assert_eq!(header.to_call, "CQ");
        assert_eq!(header.profile_id, standard());
        let p = path.clone().unwrap();
        assert!(p.exists() && p.extension().unwrap() == "png");
        assert_eq!(p.parent().unwrap(), d.path().join("ZL2BBB"));
        last = Some((p, header.strip_index, webp.clone()));
    }
    idx.sort();
    assert_eq!(idx, (0..bands.len() as u8).collect::<Vec<_>>());
    let (p, si, webp) = last.unwrap();
    let side: Value = serde_json::from_slice(&std::fs::read(p.with_extension("json")).unwrap()).unwrap();
    assert_eq!(side["complete"], Value::Bool(true));
    assert_eq!(side["missing"], serde_json::json!([]));
    assert_eq!(side["freq_hz"].as_f64(), Some(DIAL));
    assert_eq!(side["from_call"], "ZL4DOG");
    assert!(side["mean_snr_db"].as_f64().unwrap() > 10.0);
    let band_file = p.with_file_name(format!("{}_s{si:02}.webp", p.file_stem().unwrap().to_string_lossy()));
    assert_eq!(std::fs::read(band_file).unwrap(), webp);
    assert!(nodes[1].count(|e| matches!(e, Ev::RxProgress { .. })) > 0);

    // the sender never decodes its own over: its receiver was fed zeros meanwhile
    let a = &nodes[0];
    assert_eq!(a.count(|e| matches!(e, Ev::FrameSeen { .. })), 0);
    assert!(a.rx_images().is_empty() && a.count(|e| matches!(e, Ev::RxProgress { .. })) == 0);
    assert_eq!(a.started(), vec!["broadcast"]);
    assert_eq!(a.station.role(), None);
    assert!(a.updates().iter().any(|(r, s, _)| r == "broadcast" && s == "DONE"));
    assert!(nodes[1].rig.ptt_log().is_empty()); // the listener never keyed
}

#[test]
fn whole_picture_broadcast_reaches_second_station() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut nodes = vec![
        Node::new(d.path(), "ZL4DOG", &clock),
        Node::with(d.path(), "ZL2BBB", &clock, Setup { seed: 1, ..Default::default() }),
    ];
    let links = [(0, 1)];
    run_links(&mut nodes, 10.5, &links, DT);
    let img = red();
    nodes[0].station.send_broadcast(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, None).unwrap();
    run_until_links(&mut nodes, |n| !n[1].rx_images().is_empty() && n[0].finished() > 0, 120.0, &links, DT);
    let ev = nodes[1].rx_images();
    assert_eq!(ev.len(), 1);
    let Ev::RxImage { from, header, webp, path, decoded } = &ev[0] else { unreachable!() };
    assert_eq!(from, "ZL4DOG");
    assert!(*decoded);
    assert_eq!(header.strip_count, 0);
    assert_eq!((header.width, header.height), (160, 120));
    assert_eq!(webp, &compress_webp(&prepare_image(&img, SizePreset::Small), QUALITY));
    let p = path.clone().unwrap();
    assert_eq!(p.file_name().unwrap().to_string_lossy(), format!("ZL4DOG_{}.png", header.transfer_id));
    let side: Value = serde_json::from_slice(&std::fs::read(p.with_extension("json")).unwrap()).unwrap();
    assert_eq!(side["freq_hz"].as_f64(), Some(DIAL));
}

#[test]
fn estimate_broadcast_s_matches_the_over() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let img = red();
    let est = a.station.estimate_broadcast_s(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, Some(16)).unwrap();
    warm(&mut a);
    a.send(&img);
    run_until(&mut a, |n| n.finished() > 0, 200.0);
    let played = a.played();
    assert_eq!(played.len(), 1);
    assert_eq!(played[0].1.len() % FRAME_SAMPLES, 0);
    assert!((played[0].1.len() as f64 / FS as f64 - est).abs() < 1e-9);
    // a bad profile or strip height is refused
    assert!(a.station.estimate_broadcast_s(&img, SizePreset::Small, QUALITY, 99, REDUNDANCY, None).is_err());
    assert!(a.station.estimate_broadcast_s(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, Some(0)).is_err());
}

#[test]
fn plan_broadcast_is_the_estimate_without_a_station() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let a = Node::new(d.path(), "ZL4DOG", &clock);
    let img = red();
    let est = a.station.estimate_broadcast_s(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, Some(16)).unwrap();
    let p = hfstation::engine::plan_broadcast(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, Some(16), "ZL4DOG")
        .unwrap();
    assert_eq!(p.seconds, est);
    assert_eq!(p.prepared.dimensions(), (160, 120));
    assert_eq!(p.bands, 8); // 120 rows in 16-row bands
    assert!(p.bytes > 0 && p.frames > 0);
    let whole = hfstation::engine::plan_broadcast(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, None, "").unwrap();
    assert_eq!(whole.bands, 0);
}

#[test]
fn test_half_duplex_feeds_zeros_and_skips_busy_detector() {
    // Python hooks FrameReceiver.feed; here the waterfall (fed exactly what the receiver
    // gets) shows the zeros, and the busy detector reads clear right after our own over.
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut nodes = vec![Node::new(d.path(), "ZL4DOG", &clock)];
    let links = [(0, 0)];
    let mut rows: Vec<(f64, Vec<u8>)> = Vec::new();
    let mut busy_after: Vec<(f64, bool)> = Vec::new();
    let stub = Stub::new(&clock, vec![tx_busy(ack_frames(3), 1)]);
    for i in 0.. {
        step_links(&mut nodes, &links, DT);
        let t = clock.now();
        for r in nodes[0].station.spectrum_rows() {
            rows.push((t, r));
        }
        busy_after.push((t, nodes[0].station.busy_detector().is_busy()));
        if i == 105 {
            nodes[0].station.start_session(stub.boxed(), Role::Sender).unwrap();
        }
        if nodes[0].finished() > 0 && t > nodes[0].ptt_times(false)[0] + 1.5 {
            break;
        }
    }
    let a = &nodes[0];
    // every pushed sample reached the receiver path: none skipped
    assert!(rows.iter().all(|(_, r)| r.len() == 256));
    assert_eq!(rows.len(), (a.pushed - 2048) / 1024 + 1);
    let t_on = a.ptt_times(true)[0];
    let t_off = a.ptt_times(false)[0];
    let during: Vec<&Vec<u8>> = rows.iter().filter(|(t, _)| *t > t_on + 0.5 && *t <= t_off).map(|(_, r)| r).collect();
    assert!(!during.is_empty() && during.iter().all(|r| r.iter().all(|&b| b == 0)));
    let tail = a.cfg.ptt_tail_ms as f64 / 1000.0;
    let after: Vec<&Vec<u8>> = rows.iter().filter(|(t, _)| *t > t_off + tail + 0.1 + 0.5).map(|(_, r)| r).collect();
    assert!(!after.is_empty() && after.iter().all(|r| r.iter().any(|&b| b != 0)));
    // the busy detector was not fed our own (loud, in-band) over
    assert!(busy_after.iter().filter(|(t, _)| *t >= t_on).all(|(_, b)| !b));
}

#[test]
fn test_broadcast_held_until_busy_detector_ready() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    a.send(&red());
    run(&mut a, 5.0);
    assert!(a.rig.ptt_log().is_empty());
    assert!(a.updates().iter().any(|(_, _, det)| det.contains("listening")));
    run_until(&mut a, |n| !n.rig.ptt_log().is_empty(), 7.0);
    assert!(a.ptt_times(true)[0] >= 10.0 - 1e-9);
}

// ---------------------------------------------------------------- segment guard
fn seg_node(d: &Path, clock: &ManualClock) -> Node {
    Node::with(d, "ZL4DOG", clock, Setup { segments: verified(), ..Default::default() })
}

#[test]
fn test_segment_guard_blocks_outside_segment() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = seg_node(d.path(), &clock);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 3.0);
    assert!(a.rig.ptt_log().is_empty());
    let blocked = a.blocked();
    assert!(!blocked.is_empty() && blocked[0].contains("not inside any digital segment"));
    assert!(a.updates().iter().any(|(r, s, _)| r == "broadcast" && s == "FAILED"));
    assert_eq!(a.station.role(), None);
    assert!(a.played().is_empty());
    // a user retune into the segment lets the next attempt go
    a.rig.set_dial(14_080_000.0);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(!a.ptt_times(true).is_empty());
}

#[test]
fn test_override_guards_once_passes_segment_guard_once() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = seg_node(d.path(), &clock);
    warm(&mut a);
    a.station.override_guards_once();
    a.send(&red());
    run(&mut a, 1.0);
    assert!(!a.ptt_times(true).is_empty());
    a.station.abort();
    run(&mut a, 1.0);
    a.send(&red());
    run(&mut a, 1.0);
    assert_eq!(a.ptt_times(true).len(), 1); // override was used up
    assert!(!a.blocked().is_empty());
}

#[test]
fn test_segment_rechecked_after_busy_hold() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = seg_node(d.path(), &clock);
    a.rig.set_dial(14_080_000.0); // inside the segment
    warm(&mut a);
    a.extra = Some(occ(4.0));
    run(&mut a, 1.0);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(!a.blocked().is_empty() && a.blocked()[0].contains("busy"));
    a.rig.set_dial(DIAL); // the operator QSYs out of the segment during the hold
    run(&mut a, 10.0); // the channel clears
    assert!(a.rig.ptt_log().is_empty());
    assert!(a.blocked().iter().any(|r| r.contains("not inside any digital segment")));
    assert_eq!(a.station.role(), None);
}

#[test]
fn test_unverified_table_warns_only() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock); // empty, unverified
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(!a.ptt_times(true).is_empty());
    assert!(a.blocked().is_empty());
    assert!(a.logs().iter().any(|m| m.contains("not verified")));
}

#[test]
fn test_rig_frequency_error_blocks_on_a_verified_table() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = seg_node(d.path(), &clock);
    a.rig.set_freq_error(true);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig_problems().iter().any(|m| m.contains("no CAT readout")));
    assert!(a.rig.ptt_log().is_empty()); // the guard cannot be applied: never transmit
    assert!(a.blocked().iter().any(|r| r.contains("could not read the frequency")));
    assert_eq!(a.station.role(), None);
}

#[test]
fn test_wrong_mode_blocks_even_with_band_plan_ignored() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    a.rig.set_mode_name("DMR");
    a.station.set_ignore_bandplan(true);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig.ptt_log().is_empty());
    assert!(a.blocked().iter().any(|b| b.contains("DMR mode") && b.contains("USB or LSB")));
}

#[test]
fn test_mode_read_error_blocks() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.rig.set_mode_error(true);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig.ptt_log().is_empty());
    assert!(a.blocked().iter().any(|b| b.contains("could not read the radio's mode")));
}

#[test]
fn test_no_mode_readout_is_not_checked() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    a.rig.set_mode_name(""); // VOX / serial PTT: an empty readout counts as none
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(!a.ptt_times(true).is_empty());
}

#[test]
fn test_wrong_mode_warned_once_while_receiving() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    a.rig.set_mode_name("FM");
    run(&mut a, 12.0); // several idle mode checks
    let warns: Vec<String> = a.rig_problems().into_iter().filter(|m| m.contains("FM mode")).collect();
    assert_eq!(warns.len(), 1);
    assert!(warns[0].contains("receive or transmit"));
    a.rig.set_mode_name("USB-D");
    run(&mut a, 6.0);
    assert!(a.logs().iter().any(|m| m.contains("radio mode is now USB-D: OK")));
    a.rig.set_mode_name("FM");
    run(&mut a, 6.0);
    assert_eq!(a.rig_problems().iter().filter(|m| m.contains("FM mode")).count(), 2);
}

#[test]
fn test_rig_frequency_error_warns_on_an_unverified_table() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock); // empty, unverified
    a.rig.set_freq_error(true);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig_problems().iter().any(|m| m.contains("no CAT readout")));
    assert!(!a.ptt_times(true).is_empty());
    assert!(a.logs().iter().any(|m| m.contains("no frequency readout")));
}

#[test]
fn test_no_frequency_readout_still_warns_only() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup {
        segments: verified(),
        rig: Some(Box::new(|r| Box::new(NoFreqRig(r)) as Box<dyn Rig>)),
        ..Default::default()
    };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup); // VOX / serial PTT
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(!a.ptt_times(true).is_empty());
    assert!(a.logs().iter().any(|m| m.contains("no frequency readout")));
}

#[test]
fn test_segment_guard_uses_the_rig_mode_sideband() {
    // segment 14070-14095 kHz; USB puts the signal at dial+1250..+1750, LSB at dial-1750..-1250
    let cases = [
        ("DATA-L", 14_071_000.0, false), // LSB: 14069.25-14069.75, outside (USB would pass)
        ("DATA-L", 14_080_000.0, true),
        ("LSB-D", 14_071_000.0, false),
        ("PKTLSB", 14_071_000.0, false),
        ("DATA-U", 14_071_000.0, true),
        ("USB-D", 14_080_000.0, true),
        ("DATA-R", 14_080_000.0, false), // sideband not known from the name: mode guard refuses
        ("AM", 14_080_000.0, false),     // not a sideband mode: mode guard refuses
        ("FM", 14_080_000.0, false),
        ("DMR", 14_080_000.0, false), // PMR-171 "DIGI"
    ];
    for (mode, dial, ok) in cases {
        let d = tmp();
        let clock = ManualClock::new(0.0);
        let mut a = seg_node(d.path(), &clock);
        a.rig.set_mode_name(mode);
        a.rig.set_dial(dial);
        warm(&mut a);
        a.send(&red());
        run(&mut a, 1.0);
        assert_eq!(!a.ptt_times(true).is_empty(), ok, "{mode} {dial} {:?}", a.blocked());
    }
}

// ---------------------------------------------------------------- guard override (per session, spec §11)
#[test]
fn test_override_covers_every_over_of_its_session() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let factory = AcceptFactory::new(&clock);
    let setup = Setup { segments: verified(), factory: Some(Box::new(factory.clone())), ..Default::default() };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup); // dial 14100: outside
    warm(&mut a);
    a.station.override_guards_once(); // armed before the operator starts the session
    let stub = Stub::new(&clock, vec![tx(ack_frames(1), 1), timer("x", 5.0)]);
    stub.on_timer("x", vec![tx(ack_frames(1), 2)]); // e.g. the first burst
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    run(&mut a, 10.0);
    assert_eq!(a.ptt_times(true).len(), 2); // both overs of the overridden session went out
    assert!(a.blocked().is_empty());
    a.station.abort();
    run(&mut a, 1.0);
    assert_eq!(a.station.role(), None);
    // a new, automatic session (an incoming call's Accept) is checked again
    a.hear(&vec![0.0; FS / 2]);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 33), 0.5));
    run_until(&mut a, |n| !n.blocked().is_empty(), 10.0);
    assert_eq!(a.ptt_times(true).len(), 2);
    assert!(a.blocked()[0].contains("not inside any digital segment"));
    assert_eq!(factory.seen(), vec![("ZL2BBB".to_string(), "ZL4DOG".to_string())]);
}

#[test]
fn test_override_armed_with_no_session_is_not_used_by_an_incoming_call() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup { segments: verified(), factory: Some(Box::new(AcceptFactory::new(&clock))), ..Default::default() };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    warm(&mut a);
    a.station.override_guards_once();
    a.hear(&vec![0.0; FS / 2]);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 33), 0.5));
    run_until(&mut a, |n| !n.blocked().is_empty(), 10.0);
    assert!(a.rig.ptt_log().is_empty()); // the automatic Accept is still guarded
}

#[test]
fn test_override_is_cleared_when_its_session_ends() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = seg_node(d.path(), &clock);
    warm(&mut a);
    let stub = Stub::new(&clock, vec![timer("x", 1.0)]);
    stub.on_timer("x", vec![tx(ack_frames(1), 1)]);
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    a.station.override_guards_once(); // for the active session
    a.station.abort();
    run(&mut a, 2.0);
    let stub2 = Stub::new(&clock, vec![tx(ack_frames(1), 1)]);
    a.station.start_session(stub2.boxed(), Role::Sender).unwrap();
    run(&mut a, 1.0);
    assert!(a.rig.ptt_log().is_empty() && !a.blocked().is_empty());
}

// ---------------------------------------------------------------- busy channel
#[test]
fn test_busy_channel_holds_connect_until_overridden() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.extra = Some(occupant(60.0, 5, 0.05));
    run(&mut a, 3.0);
    assert!(a.station.busy_detector().is_busy());
    a.send(&red());
    run(&mut a, 6.0);
    assert!(a.rig.ptt_log().is_empty());
    assert!(!a.blocked().is_empty() && a.blocked()[0].contains("busy"));
    assert_eq!(a.blocked().len(), 1); // reported once, not every poll
    assert!(a.updates().iter().any(|(_, _, det)| det.contains("waiting for a clear channel")));
    a.station.override_guards_once();
    run(&mut a, 0.5);
    assert!(!a.ptt_times(true).is_empty());
    assert_eq!(a.started(), vec!["broadcast"]);

    // the CONNECT half: a held connect is held the same way, and goes out once overridden
    let clock2 = ManualClock::new(0.0);
    let mut c = Node::new(&d.path().join("c"), "ZL4DOG", &clock2);
    warm(&mut c);
    c.extra = Some(occupant(60.0, 5, 0.05));
    run(&mut c, 3.0);
    assert!(c.station.busy_detector().is_busy());
    let path = d.path().join("in.png");
    red().save(&path).unwrap();
    c.station.connect("ZL2BBB", &path, SizePreset::Small, QUALITY, Family::B).unwrap();
    run(&mut c, 6.0);
    assert!(c.rig.ptt_log().is_empty());
    assert_eq!(c.blocked().len(), 1);
    assert!(c.updates().iter().any(|(_, _, det)| det.contains("waiting for a clear channel")));
    c.station.override_guards_once();
    run(&mut c, 0.5);
    assert!(!c.ptt_times(true).is_empty());
    assert_eq!(c.started(), vec!["connect"]);
    match c.station.last_tx_messages().as_slice() {
        [ControlMessage::Connect(m)] => {
            assert_eq!(m.to_call, "ZL2BBB");
            assert_eq!(m.max_profile_id, 5); // family B (default): QAM32 offered
        }
        other => panic!("expected one CONNECT, got {other:?}"),
    }
}

#[test]
fn test_busy_channel_clears_then_transmits() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.extra = Some(occ(4.0)); // leaves after 4 s
    run(&mut a, 2.0);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig.ptt_log().is_empty());
    run_until(&mut a, |n| !n.rig.ptt_log().is_empty(), 10.0);
    assert!(a.ptt_times(true)[0] > 4.0 + 10.5);
}

#[test]
fn test_held_connect_dropped_when_session_times_out() {
    // the session's transfer timer runs out while its over is held by the busy check
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.extra = Some(occ(5.0));
    run(&mut a, 1.0);
    let stub = Stub::new(&clock, vec![tx_busy(ack_frames(1), 1), timer("transfer", 3.0)]);
    lock(&stub.s).give_up.insert("transfer".into());
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    run(&mut a, 12.0); // times out while held; the channel clears afterwards
    assert_eq!(a.station.role(), None);
    assert!(a.updates().iter().any(|(_, _, det)| det.contains("transfer timed out")));
    assert!(a.rig.ptt_log().is_empty()); // the dead session's over never went out
    assert!(a.logs().iter().any(|m| m.contains("dropped a held")));
}

#[test]
fn test_busy_warning_after_configured_time() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup { cfg: cfg(|c| c.busy_warn_s = 3.0), ..Default::default() };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    warm(&mut a);
    a.extra = Some(occupant(60.0, 5, 0.05));
    a.send(&red());
    run(&mut a, 2.0);
    assert_eq!(a.count(|e| matches!(e, Ev::BusyWarning { .. })), 0);
    run(&mut a, 3.0);
    let warn: Vec<f64> =
        a.events.iter().filter_map(|e| if let Ev::BusyWarning { busy_for_s } = e { Some(*busy_for_s) } else { None }).collect();
    assert!(warn.len() == 1 && warn[0] > 3.0);
    assert!(a.logs().iter().any(|m| m.contains("reseed")));
    a.station.reseed_busy();
    assert!(!a.station.busy_detector().ready());
}

#[test]
fn test_busy_floor_persisted_only_when_finite() {
    let d = tmp();
    let p = d.path().join("state").join("busy.json");
    assert!(!save_busy_floor(&p, Some(f64::NEG_INFINITY)));
    assert!(!p.exists());
    assert!(!save_busy_floor(&p, None));
    assert!(save_busy_floor(&p, Some(-42.5)));
    assert_eq!(load_busy_floor(&p), Some(-42.5));
    assert_eq!(load_busy_floor(&d.path().join("missing.json")), None);
    std::fs::write(d.path().join("junk.json"), "{not json").unwrap();
    assert_eq!(load_busy_floor(&d.path().join("junk.json")), None);
    std::fs::write(d.path().join("inf.json"), r#"{"busy_floor_db": "inf"}"#).unwrap();
    assert_eq!(load_busy_floor(&d.path().join("inf.json")), None);

    let clock = ManualClock::new(0.0);
    let fresh = Node::new(d.path(), "ZL4DOG", &clock);
    assert_eq!(fresh.station.busy_floor_db(), None);
    let seeded = Node::with(d.path(), "ZL4DOG", &clock, Setup { busy_floor: Some(-42.5), ..Default::default() });
    assert!((seeded.station.busy_floor_db().unwrap() + 42.5).abs() < 1e-9);
    let bad = Node::with(d.path(), "ZL4DOG", &clock, Setup { busy_floor: Some(f64::NAN), ..Default::default() });
    assert_eq!(bad.station.busy_floor_db(), None);
}

#[test]
fn state_json_python_format_and_unknown_keys_kept() {
    let d = tmp();
    let p = d.path().join("state.json");
    // as Python's json.dump writes it
    std::fs::write(&p, r#"{"busy_floor_db": -61.25}"#).unwrap();
    assert_eq!(load_busy_floor(&p), Some(-61.25));
    std::fs::write(&p, r#"{"busy_floor_db": -61.25, "window": {"w": 800}}"#).unwrap();
    assert!(save_busy_floor(&p, Some(-58.0)));
    let v: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
    assert_eq!(v["busy_floor_db"].as_f64(), Some(-58.0));
    assert_eq!(v["window"]["w"], 800);
    assert_eq!(load_busy_floor(&p), Some(-58.0));
    // an integer and a numeric string load as Python's float() takes them
    std::fs::write(&p, r#"{"busy_floor_db": -60}"#).unwrap();
    assert_eq!(load_busy_floor(&p), Some(-60.0));
    std::fs::write(&p, r#"{"busy_floor_db": " -7.5 "}"#).unwrap();
    assert_eq!(load_busy_floor(&p), Some(-7.5));
    // a file that is not a JSON object, or does not parse, is never overwritten
    for junk in ["[1, 2]", "{not json", "{\"busy_floor_db\": -3.0, \"x\": nan}"] {
        std::fs::write(&p, junk).unwrap();
        assert!(!save_busy_floor(&p, Some(-1.0)), "{junk}");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), junk);
    }
    // an empty file holds nothing to keep
    std::fs::write(&p, "").unwrap();
    assert!(save_busy_floor(&p, Some(-1.0)));
    assert_eq!(load_busy_floor(&p), Some(-1.0));
}

#[test]
fn state_json_python_nan_and_infinity_literals_are_kept() {
    let d = tmp();
    let p = d.path().join("state.json");
    // what Python's json.dump writes for float("nan") / float("inf")
    let python = r#"{"busy_floor_db": -50.5, "gain": NaN, "limits": [Infinity, -Infinity], "note": "NaN"}"#;
    std::fs::write(&p, python).unwrap();
    assert_eq!(load_busy_floor(&p), Some(-50.5));
    assert!(save_busy_floor(&p, Some(-48.0)));
    let text = std::fs::read_to_string(&p).unwrap();
    assert_eq!(text, r#"{"busy_floor_db":-48.0,"gain":NaN,"limits":[Infinity,-Infinity],"note":"NaN"}"#);
    assert_eq!(load_busy_floor(&p), Some(-48.0));
    // a non-finite floor itself reads as none
    std::fs::write(&p, r#"{"busy_floor_db": NaN}"#).unwrap();
    assert_eq!(load_busy_floor(&p), None);
    std::fs::write(&p, r#"{"busy_floor_db": -Infinity}"#).unwrap();
    assert_eq!(load_busy_floor(&p), None);
    // and Python reads the file back (when the interpreter is available)
    match std::env::var("HF_DSSTV_PY") {
        Err(_) => println!("skipped the Python read-back: HF_DSSTV_PY is not set"),
        Ok(py) => {
            std::fs::write(&p, python).unwrap();
            assert!(save_busy_floor(&p, Some(-48.0)));
            let out = std::process::Command::new(py)
                .args(["-I", "-c", "import json,sys; d=json.load(open(sys.argv[1])); print(d['busy_floor_db'], d['gain'], d['limits'], d['note'])"])
                .arg(&p)
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "-48.0 nan [inf, -inf] NaN");
        }
    }
}

// ---------------------------------------------------------------- PTT timing
#[test]
fn test_ptt_lead_play_tail_order() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup {
        cfg: cfg(|c| {
            c.ptt_lead_ms = 200;
            c.ptt_tail_ms = 300;
            c.tx_level = 0.4;
        }),
        ..Default::default()
    };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    warm(&mut a);
    let stub = Stub::new(&clock, vec![tx_busy(ack_frames(1), 1)]);
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    run_until_dt(&mut a, |n| !n.ptt_times(false).is_empty(), 6.0, 0.01);
    let t_on = a.ptt_times(true)[0];
    let (t_play, played) = a.played()[0].clone();
    let t_off = a.ptt_times(false)[0];
    assert!((t_play - t_on - 0.2).abs() <= 0.011);
    assert!((t_off - (t_play + played.len() as f64 / FS as f64) - 0.3).abs() <= 0.021);
    assert_eq!(a.rig.ptt_log().len(), 2);
    assert!((peak(&played) - 0.4).abs() <= 0.4 * 1e-6);
    let order: Vec<&str> = a
        .events
        .iter()
        .filter_map(|e| match e {
            Ev::TxStarted { .. } => Some("started"),
            Ev::TxFinished { .. } => Some("finished"),
            _ => None,
        })
        .collect();
    assert_eq!(order, vec!["started", "finished"]);
    assert_eq!(a.started(), vec!["ack"]);
    // on_tx_done reached the session
    assert_eq!(stub.dones().iter().map(|d| d.0).collect::<Vec<_>>(), vec![1]);
    assert!(!a.station.transmitting());

    // the connect half: a CONNECT keys like any over, and its sender then waits for the answer
    let clock2 = ManualClock::new(0.0);
    let setup = Setup {
        cfg: cfg(|c| {
            c.ptt_lead_ms = 200;
            c.ptt_tail_ms = 300;
            c.tx_level = 0.4;
        }),
        ..Default::default()
    };
    let mut b = Node::with(&d.path().join("b"), "ZL4DOG", &clock2, setup);
    warm(&mut b);
    let path = d.path().join("in.png");
    red().save(&path).unwrap();
    b.station.connect("ZL2BBB", &path, SizePreset::Small, QUALITY, Family::B).unwrap();
    run_until_dt(&mut b, |n| !n.ptt_times(false).is_empty(), 6.0, 0.01);
    let t_on = b.ptt_times(true)[0];
    let (t_play, played) = b.played()[0].clone();
    let t_off = b.ptt_times(false)[0];
    assert!((t_play - t_on - 0.2).abs() <= 0.011);
    assert!((t_off - (t_play + played.len() as f64 / FS as f64) - 0.3).abs() <= 0.021);
    assert_eq!(b.rig.ptt_log().len(), 2);
    assert_eq!(b.started(), vec!["connect"]);
    assert!(b.station.timers().iter().any(|(n, _)| n == "connect"));
    assert!(!b.station.transmitting());
}

#[test]
fn test_scale_to_peak() {
    let y = scale_to_peak(&[0.0, -2.0, 1.0], 0.5);
    assert_eq!(y, vec![0.0f32, -0.5, 0.25]);
    assert!(scale_to_peak(&[0.0; 4], 0.5).iter().all(|v| *v == 0.0));
}

// ---------------------------------------------------------------- abort
#[test]
fn test_abort_mid_burst_unkeys_at_once_and_sends_disconnect() {
    // the Disconnect half needs ARQ (phase 2); here: abort mid-over cuts audio and PTT at once
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.send(&red());
    run_until(&mut a, |n| !n.started().is_empty(), 40.0);
    run(&mut a, 1.0);
    assert!(a.rig.keyed() && a.is_playing());
    a.station.abort();
    assert!(!a.rig.keyed());
    assert!(!a.rig.ptt_log().last().unwrap().1);
    assert!(!a.is_playing());
    let burst = a.played().last().unwrap().1.clone();
    assert!(burst.len() < 3 * FS); // cut short, not played out
    run(&mut a, 3.0);
    assert_eq!(a.station.role(), None);
    assert!(!a.rig.keyed());

    // the Disconnect half: once the peer has accepted, an abort mid-burst tells it so
    let clock2 = ManualClock::new(0.0);
    let mut b = Node::new(&d.path().join("b"), "ZL4DOG", &clock2);
    warm(&mut b);
    let path = d.path().join("in.png");
    red().save(&path).unwrap();
    b.station.connect("ZL2BBB", &path, SizePreset::Small, QUALITY, Family::B).unwrap();
    run_until(&mut b, |n| !n.ptt_times(false).is_empty(), 40.0); // the CONNECT is out
    run(&mut b, 1.0); // the station is half duplex: the peer's Accept is heard after our tail
    let sid = match b.station.last_tx_messages().as_slice() {
        [ControlMessage::Connect(m)] => m.session_id,
        other => panic!("expected one CONNECT, got {other:?}"),
    };
    b.hear(&vec![0.0; FS / 2]); // a frame at sample 0 is fragile
    b.hear(&frame_audio(&control_frame(PacketType::Accept, "ZL2BBB", "ZL4DOG", sid, &[2, 10]), 0.5));
    run_until(&mut b, |n| n.started().get(1).is_some_and(|k| k == "data"), 40.0);
    run(&mut b, 1.0); // mid-burst
    assert!(b.rig.keyed() && b.is_playing());
    b.station.abort();
    assert!(!b.rig.keyed());
    assert!(
        matches!(b.station.last_tx_messages().as_slice(), [ControlMessage::Disconnect(m)] if m.reason == DisconnectReason::Abort),
        "abort sends a Disconnect(Abort) after the peer accepted"
    );
}

#[test]
fn test_abort_while_calling_is_silent() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig.keyed());
    a.station.abort();
    assert!(!a.rig.keyed() && !a.is_playing());
    run(&mut a, 3.0);
    assert_eq!(a.ptt_times(true).len(), 1);
    assert_eq!(a.station.role(), None);
    assert!(a.updates().iter().any(|(_, s, _)| s == "FAILED"));
}

// ---------------------------------------------------------------- rig failures
#[test]
fn test_rig_failing_to_unkey_is_retried_and_reported() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.rig.fail_ptt_off(2); // release_ptt's own retry also fails once
    let stub = Stub::new(&clock, vec![tx_busy(ack_frames(1), 1)]);
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    run_until(&mut a, |n| !n.rig_problems().is_empty(), 6.0); // nothing escapes poll()
    assert!(a.rig_problems()[0].contains("un-key failed"));
    assert!(a.station.ptt_stuck());
    run(&mut a, 0.5);
    assert!(!a.rig.keyed() && !a.station.ptt_stuck());
    assert_eq!(a.ptt_times(false).len(), 3);
    assert_eq!(a.rig_problems().len(), 1);
    assert!(a.logs().iter().any(|m| m == "transmitter un-keyed"));
}

#[test]
fn test_rig_failing_to_key_blocks_and_unkeys() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.rig.fail_ptt_on(1);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(!a.rig_problems().is_empty());
    assert!(!a.rig.keyed() && !a.ptt_times(false).is_empty()); // released after the failed key-up
    assert!(a.played().is_empty());
    assert_eq!(a.station.role(), None);
}

/// Review Focus 2: the rig stops answering mid-over (rigctld killed, cable pulled).
#[test]
fn rig_stops_answering_mid_over() {
    for abort in [true, false] {
        let d = tmp();
        let clock = ManualClock::new(0.0);
        let mut a = Node::new(d.path(), "ZL4DOG", &clock);
        warm(&mut a);
        let stub = Stub::new(&clock, vec![tx_busy(ack_frames(2), 1)]);
        a.station.start_session(stub.boxed(), Role::Sender).unwrap();
        run_until(&mut a, |n| n.is_playing(), 2.0);
        // every rig call fails from now on
        a.rig.fail_ptt_off(u32::MAX);
        a.rig.fail_ptt_on(u32::MAX);
        a.rig.set_freq_error(true);
        a.rig.set_mode_error(true);
        let mut slowest = Duration::ZERO;
        let mut timed_step = |a: &mut Node| {
            let t = Instant::now();
            step(a);
            slowest = slowest.max(t.elapsed());
        };
        if abort {
            a.station.abort(); // the operator presses Abort: the audio stops in that call
            assert!(!a.is_playing());
        } else {
            // the over plays out (the engine makes no rig calls mid-over, as in Python);
            // the failure shows at the un-key
            while a.rig_problems().is_empty() {
                assert!(clock.now() < 40.0, "never tried to un-key");
                timed_step(&mut a);
            }
            assert!(!a.is_playing());
        }
        let offs_before = a.ptt_times(false).len();
        for _ in 0..20 {
            let n = a.ptt_times(false).len();
            timed_step(&mut a);
            assert!(a.ptt_times(false).len() > n, "un-key not retried on this poll");
        }
        assert!(a.ptt_times(false).len() >= offs_before + 20);
        assert_eq!(a.rig_problems().iter().filter(|m| m.contains("un-key")).count(), 1);
        assert!(a.station.ptt_stuck() && a.station.keyed());
        assert!(slowest < Duration::from_millis(50), "slowest poll {slowest:?}");
        assert_eq!(a.ptt_times(true).len(), 1); // never keyed again while stuck
        // the rig answers again: un-keyed on the next poll
        a.rig.fail_ptt_off(0);
        step(&mut a);
        assert!(!a.rig.keyed() && !a.station.ptt_stuck() && !a.station.keyed());
        assert!(a.logs().iter().any(|m| m == "transmitter un-keyed"));
    }
}

#[test]
fn test_exception_inside_poll_releases_ptt() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig.keyed());
    lock(&a.faults).panic_is_playing = Some("audio device vanished".into());
    step(&mut a); // must not panic
    assert!(!a.rig.keyed());
    assert!(a.logs().iter().any(|m| m.contains("audio device vanished")));
}

/// The output device stops calling back without an error, so `is_playing()` never turns
/// false: the over is cut `PLAY_SLACK_S` after its audio should have ended, the audio is
/// stopped, the transmitter un-keyed and the operator told why.
#[test]
fn stalled_output_releases_ptt_after_audio_length_plus_slack() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    lock(&a.faults).stall_playing = true;
    a.send(&red());
    run_until(&mut a, |n| !n.started().is_empty(), 10.0);
    let (t0, samples) = a.played()[0].clone();
    let len = samples.len() as f64 / FS as f64;
    let stops_before = lock(&a.faults).stops;
    run_until(&mut a, |n| n.clock.now() >= t0 + len + PLAY_SLACK_S - 0.2, 600.0);
    assert!(a.rig.keyed(), "un-keyed before the audio's length plus the slack");
    run_until(&mut a, |n| !n.rig.keyed(), 1.0);
    let off = *a.ptt_times(false).last().unwrap();
    assert!(off >= t0 + len + PLAY_SLACK_S - 1e-6 && off <= t0 + len + PLAY_SLACK_S + 2.0 * DT, "un-keyed at {off}");
    assert!(lock(&a.faults).stops > stops_before, "the audio was not stopped");
    assert!(!a.station.keyed() && !a.station.ptt_stuck());
    assert!(
        a.rig_problems().iter().any(|m| m.contains("cut short") && m.contains("sound output stopped")),
        "{:?}",
        a.rig_problems()
    );
    assert_eq!(a.finished(), 1);
    // nothing keys again afterwards
    let ons = a.ptt_times(true).len();
    run(&mut a, 5.0);
    assert_eq!(a.ptt_times(true).len(), ons);
    assert!(!a.rig.keyed());
}

/// The sound card has failed (USB codec unplugged) before an over: it plays nothing, so the
/// transmitter is never keyed for an empty carrier, and the operator is told why.
#[test]
fn a_failed_sound_card_never_keys_and_is_reported() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    lock(&a.audio).failure = Some("device unplugged".into());
    run(&mut a, 1.0);
    let said = a.rig_problems();
    assert_eq!(said.iter().filter(|m| m.contains("sound card stopped working")).count(), 1, "{said:?}");
    a.send(&red());
    run(&mut a, 30.0);
    assert!(a.ptt_times(true).is_empty(), "keyed over a failed sound card");
    assert!(a.started().is_empty() && a.finished() == 0);
    assert!(a.blocked().iter().any(|r| r.contains("sound card failed")), "{:?}", a.blocked());
    // reported once, not on every poll
    assert_eq!(a.rig_problems().iter().filter(|m| m.contains("sound card stopped working")).count(), 1);
}

/// The sound card fails in the middle of an over: the over is cut, PTT released at once, and
/// it is not reported as sent.
#[test]
fn a_sound_card_failing_mid_over_unkeys_at_once() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.send(&red());
    run_until(&mut a, |n| !n.started().is_empty(), 10.0);
    run(&mut a, 1.0);
    assert!(a.rig.keyed());
    lock(&a.audio).failure = Some("device unplugged".into());
    run_until(&mut a, |n| !n.rig.keyed(), 1.0);
    assert!(!a.rig.keyed(), "still keyed after the sound card failed");
    assert!(!a.station.keyed() && !a.station.ptt_stuck());
    assert!(
        a.rig_problems().iter().any(|m| m.contains("cut short") && m.contains("sound card failed")),
        "{:?}",
        a.rig_problems()
    );
}

/// A panic inside poll (here a rig backend bug in get_freq, hit by the segment guard): poll
/// returns normally, the transmitter is un-keyed, the session ends, and the station stays
/// usable (the next send keys normally once the rig behaves).
#[test]
fn panic_inside_poll_unkeys() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let armed = Arc::new(AtomicBool::new(false));
    let armed2 = armed.clone();
    let setup = Setup {
        segments: verified(),
        rig: Some(Box::new(move |r| Box::new(PanicFreqRig { rig: r, armed: armed2 }) as Box<dyn Rig>)),
        ..Default::default()
    };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    a.rig.set_dial(14_080_000.0); // inside the segment
    warm(&mut a);
    armed.store(true, Ordering::SeqCst);
    a.send(&red());
    run(&mut a, 1.0); // no panic escapes
    assert!(a.ptt_times(true).is_empty());
    assert!(!a.ptt_times(false).is_empty()); // un-keyed in the fault handler
    assert!(!a.rig.keyed() && !a.station.keyed());
    assert!(a.logs().iter().any(|m| m.contains("internal error") && m.contains("rig backend bug in get_freq")));
    assert!(a.blocked().iter().any(|r| r.contains("transmit failed")));
    assert_eq!(a.station.role(), None);
    armed.store(false, Ordering::SeqCst);
    a.send(&red());
    run(&mut a, 1.0);
    assert_eq!(a.ptt_times(true).len(), 1);
    assert!(a.rig.keyed());
}

#[test]
fn drop_unkeys_the_transmitter() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig.keyed());
    let rig = a.rig.clone();
    drop(a);
    assert!(!rig.keyed());
}

#[test]
fn close_unkeys_and_stops_audio() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.send(&red());
    run(&mut a, 1.0);
    assert!(a.rig.keyed() && a.is_playing());
    a.station.close();
    assert!(!a.rig.keyed() && !a.is_playing() && !a.station.keyed());
}

#[test]
fn test_play_failure_ends_session_and_frees_station() {
    for kind in ["broadcast", "connect"] {
        let d = tmp();
        let clock = ManualClock::new(0.0);
        let mut a = Node::new(d.path(), "ZL4DOG", &clock);
        warm(&mut a);
        if kind == "broadcast" {
            a.send(&red());
        } else {
            let stub = Stub::new(&clock, vec![tx_busy(ack_frames(1), 1)]);
            a.station.start_session(stub.boxed(), Role::Sender).unwrap();
        }
        lock(&a.faults).panic_play = Some("PortAudio error".into());
        run_dt(&mut a, 1.0, 0.01);
        assert!(!a.rig.keyed(), "{kind}");
        assert_eq!(a.station.role(), None); // ended locally, not wedged
        assert!(a.blocked().iter().any(|r| r.contains("PortAudio error")));
        assert!(a.updates().iter().any(|(_, s, _)| s == "FAILED"));
        assert_eq!(a.ptt_times(true).len(), 1);
        lock(&a.faults).panic_play = None; // the device works again
        a.send(&red());
        run(&mut a, 1.0);
        assert_eq!(a.ptt_times(true).len(), 2);
        assert!(!a.played().is_empty());
    }
}

#[test]
fn test_failing_session_start_leaves_station_idle() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let stub = Stub::new(&clock, vec![]);
    lock(&stub.s).panic_start = true;
    let err = a.station.start_session(stub.boxed(), Role::Receiver).unwrap_err();
    assert!(err.contains("bad start"));
    assert_eq!(a.station.role(), None);
    a.send(&red()); // not "already active"
}

#[test]
fn test_session_abort_raising_is_logged_and_frees_station() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let stub = Stub::new(&clock, vec![tx(ack_frames(3), 1)]);
    lock(&stub.s).panic_abort = true;
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    run(&mut a, 1.0);
    assert!(a.rig.keyed());
    a.station.abort(); // does not panic
    a.poll();
    assert!(!a.rig.keyed());
    assert!(a.logs().iter().any(|m| m.contains("abort bug")));
    assert_eq!(a.station.role(), None);
}

#[test]
fn test_received_garbage_never_raises() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let bad: Vec<f32> = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30].repeat(400);
    for _ in 0..20 {
        clock.advance(0.25);
        lock(&a.audio).push(&bad);
        a.poll();
    }
    a.poll();
    assert!(a.rig.ptt_log().is_empty());
    // the receive path still decodes afterwards
    a.hear(&vec![0.0; FS]);
    a.hear(&frame_audio(&connect_spec("ZL9ZZZ", "ZL2BBB", 7), 0.5));
    run(&mut a, 8.0);
    assert_eq!(a.count(|e| matches!(e, Ev::FrameSeen { .. })), 1);
}

// ---------------------------------------------------------------- addressing and routing
fn factory_node(d: &Path, clock: &ManualClock) -> (Node, AcceptFactory) {
    let f = AcceptFactory::new(clock);
    let setup = Setup { factory: Some(Box::new(f.clone())), ..Default::default() };
    (Node::with(d, "ZL4DOG", clock, setup), f)
}

#[test]
fn test_connect_to_another_call_is_ignored() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let (mut a, f) = factory_node(d.path(), &clock);
    warm(&mut a);
    a.hear(&frame_audio(&connect_spec("ZL9ZZZ", "ZL2BBB", 7), 0.5));
    run(&mut a, 9.0);
    assert!(a.count(|e| matches!(e, Ev::FrameSeen { .. })) > 0); // it was decoded
    assert_eq!(a.count(|e| matches!(e, Ev::IncomingConnect { .. })), 0);
    assert!(f.seen().is_empty());
    assert!(a.rig.ptt_log().is_empty() && a.station.role().is_none());
}

#[test]
fn test_connect_to_me_is_accepted() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let (mut a, f) = factory_node(d.path(), &clock);
    warm(&mut a);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 7), 0.5));
    run_until(&mut a, |n| !n.started().is_empty(), 9.0);
    let inc: Vec<String> =
        a.events.iter().filter_map(|e| if let Ev::IncomingConnect { from } = e { Some(from.clone()) } else { None }).collect();
    assert_eq!(inc, vec!["ZL2BBB"]);
    assert_eq!(f.seen(), vec![("ZL2BBB".to_string(), "ZL4DOG".to_string())]);
    assert_eq!(a.started()[0], "accept");
    assert_eq!(a.station.role(), Some(Role::Receiver));
}

#[test]
fn test_own_callsign_messages_are_ignored() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let (mut a, f) = factory_node(d.path(), &clock);
    warm(&mut a);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL4DOG", 7), 0.5));
    run(&mut a, 9.0);
    assert_eq!(a.count(|e| matches!(e, Ev::IncomingConnect { .. })), 0);
    assert!(f.seen().is_empty());
}

#[test]
fn test_ignore_connects_factory_ignores_every_call() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock); // phase 1: IgnoreConnects
    warm(&mut a);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 7), 0.5));
    run(&mut a, 9.0);
    assert!(a.count(|e| matches!(e, Ev::FrameSeen { .. })) > 0);
    assert_eq!(a.count(|e| matches!(e, Ev::IncomingConnect { .. })), 0);
    assert!(a.rig.ptt_log().is_empty() && a.station.role().is_none());
}

#[test]
fn test_one_session_at_a_time() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let img = red();
    a.send(&img);
    let e = a.station.send_broadcast(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, Some(16)).unwrap_err();
    assert!(e.contains("a session is already active"));
    let e = a.station.start_session(Stub::new(&clock, vec![]).boxed(), Role::Sender).unwrap_err();
    assert!(e.contains("a session is already active"));
    let mut nocall = Node::new(d.path(), "", &clock);
    let e = nocall.station.send_broadcast(&img, SizePreset::Small, QUALITY, standard(), REDUNDANCY, Some(16)).unwrap_err();
    assert!(e.contains("set your callsign first"));

    // connect: the same idle rule, plus the callsign rules
    let path = d.path().join("in.png");
    img.save(&path).unwrap();
    let e = a.station.connect("ZL3CCC", &path, SizePreset::Small, QUALITY, Family::B).unwrap_err();
    assert!(e.contains("a session is already active"));
    let mut idle = Node::new(d.path(), "ZL4DOG", &clock);
    let e = idle.station.connect("ZL4DOG", &path, SizePreset::Small, QUALITY, Family::B).unwrap_err();
    assert!(e.contains("cannot connect to your own callsign"));
    let e = nocall.station.connect("ZL2BBB", &path, SizePreset::Small, QUALITY, Family::B).unwrap_err();
    assert!(e.contains("set your callsign first"));
}

/// A station whose incoming calls go to the real ARQ receiver factory.
fn arq_node(dir: &Path, call: &str, clock: &ManualClock, auto_accept: bool) -> Node {
    let factory = ArqFactory { my_call: call.into(), auto_accept, cfg: ArqConfig::default() };
    Node::with(dir, call, clock, Setup { factory: Some(Box::new(factory)), ..Default::default() })
}

#[test]
fn test_ask_mode_accept_and_decline() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = arq_node(d.path(), "ZL4DOG", &clock, false);
    warm(&mut a);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 9), 0.5));
    run_until(&mut a, |n| n.count(|e| matches!(e, Ev::IncomingConnect { .. })) > 0, 9.0);
    run(&mut a, 2.0);
    assert!(a.rig.ptt_log().is_empty(), "nothing is sent before the operator answers");
    assert!(a.updates().iter().any(|u| u.1 == "PENDING_USER"));
    a.station.accept_incoming();
    run_until(&mut a, |n| !n.started().is_empty(), 2.0);
    assert!(matches!(a.station.last_tx_messages().first(), Some(ControlMessage::Accept(_))));

    let clock2 = ManualClock::new(0.0);
    let mut c = arq_node(d.path(), "ZL4DOG", &clock2, false);
    warm(&mut c);
    c.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 9), 0.5));
    run_until(&mut c, |n| n.count(|e| matches!(e, Ev::IncomingConnect { .. })) > 0, 9.0);
    c.station.decline_incoming();
    run_until(&mut c, |n| !n.started().is_empty(), 2.0);
    assert!(matches!(
        c.station.last_tx_messages().first(),
        Some(ControlMessage::Disconnect(m)) if m.reason == DisconnectReason::Declined
    ));
}

#[test]
fn test_mixed_data_and_over_frame_routes_data_first() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let stub = Stub::new(&clock, vec![]).with_sid(9);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    let standard = profile_by_name("STANDARD").unwrap();
    let size = standard.info_bytes_per_codeword();
    let over = Over { from_call: "ZL2BBB".into(), to_call: "ZL4DOG".into(), session_id: 9, frames_in_burst: 1 };
    let data = Packet { ptype: PacketType::Data, transfer_id: 9, index: 0, payload: vec![0; 32] };
    let over_pkt = pack(&to_packet(&ControlMessage::Over(over)), size);
    let pk = vec![pack(&data, size), over_pkt];
    a.hear(&vec![0.0; FS / 2]); // a frame at sample 0 is fragile
    a.hear(&frame_audio(&(standard.id, FrameClass::Data, pk), 0.5));
    run_until(&mut a, |_| !stub.calls().is_empty(), 10.0);
    assert_eq!(stub.calls(), vec![Call::Data, Call::Control]);
}

#[test]
fn test_incoming_connect_ignored_while_broadcasting() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let (mut a, f) = factory_node(d.path(), &clock);
    a.send(&red()); // held: not ready
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 7), 0.5));
    run(&mut a, 8.0);
    assert_eq!(a.count(|e| matches!(e, Ev::IncomingConnect { .. })), 0);
    assert!(f.seen().is_empty());
    assert_eq!(a.station.role(), Some(Role::Broadcast));
}

// ---------------------------------------------------------------- connected receive (Task 8)
/// The header and WebP of a picture a receiver session has completed.
fn received(from: &str, to: &str) -> (hfcore::picture::transfer::ImageHeader, Vec<u8>) {
    let webp = compress_webp(&red(), 60);
    let header = hfcore::picture::transfer::ImageHeader {
        from_call: from.into(),
        to_call: to.into(),
        transfer_id: 9,
        profile_id: 2,
        width: 16,
        height: 16,
        length: webp.len() as u32,
        strip_index: 0,
        strip_count: 0,
    };
    (header, webp)
}

#[test]
fn test_received_picture_is_saved_when_the_session_closes() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    let (h, webp) = received("ZL2BBB", "ZL4DOG");
    let stub = Stub::new(&clock, vec![]).with_sid(9).with_picture(h, webp);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    a.station.abort(); // the session ends with its picture: the last chance to save it
    run(&mut a, 0.1);
    let pics = a.rx_images();
    assert_eq!(pics.len(), 1);
    let Ev::RxImage { from, path, .. } = &pics[0] else { unreachable!() };
    assert_eq!(from, "ZL2BBB");
    assert!(path.as_ref().is_some_and(|p| p.exists()));
}

#[test]
fn test_picture_that_cannot_be_saved_is_reported_without_a_path() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    // a file where the receive folder should be: every save fails
    let blocker = d.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let rx = blocker.to_string_lossy().into_owned();
    let setup = Setup { cfg: cfg(move |c| c.rx_dir = rx), ..Default::default() };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    warm(&mut a);
    let (h, webp) = received("ZL2BBB", "ZL4DOG");
    let stub = Stub::new(&clock, vec![]).with_sid(9).with_picture(h, webp);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    a.station.abort();
    run(&mut a, 0.1);
    let pics = a.rx_images();
    assert_eq!(pics.len(), 1);
    assert!(matches!(&pics[0], Ev::RxImage { path: None, .. }));
    assert!(a.logs().iter().any(|l| l.contains("could not save the picture")));
}

#[test]
fn test_save_failure_is_reported_and_retried() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let blocker = d.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let rx = blocker.to_string_lossy().into_owned();
    let setup = Setup { cfg: cfg(move |c| c.rx_dir = rx), ..Default::default() };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    warm(&mut a);
    let (h, webp) = received("ZL2BBB", "ZL4DOG");
    let stub = Stub::new(&clock, vec![]).with_sid(9).with_picture(h, webp);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    // a message after the picture is complete: the save is tried and fails
    a.hear(&vec![0.0; FS / 2]);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 9), 0.5));
    run(&mut a, 6.0);
    assert!(a.logs().iter().any(|l| l.contains("could not save the picture")));
    assert!(a.rx_images().is_empty(), "a failed save is not reported until the session closes");
    // the folder is fixed: the next message retries and saves it
    std::fs::remove_file(&blocker).unwrap();
    a.hear(&vec![0.0; FS / 2]);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 9), 0.5));
    run(&mut a, 6.0);
    a.station.abort(); // the session closes: no second save
    run(&mut a, 0.1);
    let pics = a.rx_images();
    assert_eq!(pics.len(), 1);
    assert!(matches!(&pics[0], Ev::RxImage { path: Some(p), .. } if p.exists()));
}

#[test]
fn test_tx_progress_reports_each_ack() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let stub = Stub::new(
        &clock,
        vec![
            Action::Notify(SessionEvent::Progress { received: 1, needed: 3 }),
            Action::Notify(SessionEvent::Progress { received: 2, needed: 3 }),
        ],
    );
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    run(&mut a, 0.1);
    let progress: Vec<(usize, usize)> = a
        .events
        .iter()
        .filter_map(|e| if let Ev::TxProgress { received, needed, .. } = e { Some((*received, *needed)) } else { None })
        .collect();
    assert_eq!(progress, vec![(1, 3), (2, 3)]);
}

#[test]
fn test_second_caller_is_not_answered_during_a_session() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = arq_node(d.path(), "ZL4DOG", &clock, false);
    warm(&mut a);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 9), 0.5));
    run_until(&mut a, |n| n.count(|e| matches!(e, Ev::IncomingConnect { .. })) > 0, 9.0);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL3CCC", 4), 0.5));
    run(&mut a, 8.0);
    assert_eq!(a.count(|e| matches!(e, Ev::IncomingConnect { .. })), 1);
    assert_eq!(a.station.role(), Some(Role::Receiver));
}

#[test]
fn test_late_frames_of_a_finished_session_are_not_a_new_call() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = arq_node(d.path(), "ZL4DOG", &clock, true);
    warm(&mut a);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 9), 0.5));
    run_until(&mut a, |n| n.count(|e| matches!(e, Ev::IncomingConnect { .. })) > 0, 9.0);
    a.station.abort(); // the call ends; its id is remembered
    run_until(&mut a, |n| n.station.role().is_none(), 40.0);
    run(&mut a, 1.0);
    a.hear(&frame_audio(&connect_spec("ZL4DOG", "ZL2BBB", 9), 0.5)); // a late repeat of the same call
    run(&mut a, 8.0);
    assert_eq!(a.count(|e| matches!(e, Ev::IncomingConnect { .. })), 1);
    assert!(a.station.role().is_none());
}

// ---------------------------------------------------------------- own callsign
fn own_pair(d: &Path, clock: &ManualClock) -> Vec<Node> {
    vec![
        Node::new(&d.join("a"), "ZL4DOG", clock),
        Node::with(&d.join("c"), "ZL4DOG", clock, Setup { seed: 1, ..Default::default() }),
    ]
}

#[test]
fn own_callsign_picture_is_held_then_kept() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut nodes = own_pair(d.path(), &clock);
    let links = [(0, 1)];
    run_links(&mut nodes, 10.5, &links, DT);
    nodes[0].send(&red());
    run_until_links(&mut nodes, |n| n[1].count(|e| matches!(e, Ev::OwnPictureHeld { .. })) > 0, 120.0, &links, DT);
    let held_at = clock.now();
    let until = nodes[1]
        .events
        .iter()
        .find_map(|e| if let Ev::OwnPictureHeld { from, until_s } = e { Some((from.clone(), *until_s)) } else { None })
        .unwrap();
    assert_eq!(until.0, "ZL4DOG");
    assert!((until.1 - (held_at + 3.0)).abs() <= DT + 1e-9);
    assert!(nodes[1].logs().iter().any(|m| m.contains("is this intentional") && m.contains("within 3 s")));
    assert!(nodes[1].rx_images().is_empty()); // nothing saved during the hold
    assert_eq!(nodes[1].count(|e| matches!(e, Ev::RxProgress { .. })), 0); // progress not shown
    run_until_links(&mut nodes, |n| n[0].finished() > 0, 120.0, &links, DT);
    run_links(&mut nodes, 8.0, &links, DT); // the last band's decode, then its 3 s hold
    let bands = encode_strips(&prepare_image(&red(), SizePreset::Small), QUALITY, 16);
    assert_eq!(nodes[1].rx_images().len(), bands.len());
    assert!(nodes[1].logs().iter().any(|m| m.contains("own-callsign picture kept")));
    assert_eq!(nodes[1].logs().iter().filter(|m| m.contains("is this intentional")).count(), 1);
    assert!(nodes[1].rx_images().iter().all(|e| matches!(e, Ev::RxImage { path: Some(p), .. } if p.exists())));
}

#[test]
fn own_callsign_picture_discarded() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut nodes = own_pair(d.path(), &clock);
    let links = [(0, 1)];
    run_links(&mut nodes, 10.5, &links, DT);
    nodes[0].send(&red());
    run_until_links(&mut nodes, |n| n[1].count(|e| matches!(e, Ev::OwnPictureHeld { .. })) > 0, 120.0, &links, DT);
    assert!(nodes[1].station.discard_own_picture());
    run_until_links(&mut nodes, |n| n[0].finished() > 0, 120.0, &links, DT);
    run_links(&mut nodes, 8.0, &links, DT);
    let c = &mut nodes[1];
    assert!(c.logs().iter().any(|m| m.contains("discarded the own-callsign picture")));
    assert!(c.rx_images().is_empty()); // its later bands were dropped too
    assert!(!d.path().join("c").join("ZL4DOG").exists());
    assert!(!c.station.discard_own_picture()); // nothing held now
}

// ---------------------------------------------------------------- engine contract with a stub session
#[test]
fn test_superseding_transmit_cuts_current_over() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let stub = Stub::new(&clock, vec![tx(ack_frames(3), 1), timer("x", 1.0)]);
    stub.on_timer("x", vec![tx(ack_frames(1), 2)]);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    run_until(&mut a, |_| !stub.dones().is_empty(), 8.0);
    let played = a.played();
    assert_eq!(played.len(), 2);
    assert!(played[0].1.len() < FS); // cut at the timer, well before its 11 s end
    let on_off: Vec<bool> = a.rig.ptt_log().iter().map(|p| p.1).collect();
    assert_eq!(on_off, vec![true, false, true, false]);
    assert_eq!(stub.dones()[0].0, 2); // only the finished id
}

#[test]
fn test_empty_transmit_without_cw_is_skipped_and_reported() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let stub = Stub::new(&clock, vec![cw_tx(4)]);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    assert!(stub.calls().contains(&Call::Done(4, 0.0)));
    run(&mut a, 1.0);
    assert!(a.rig.ptt_log().is_empty() && a.played().is_empty());
}

#[test]
fn test_cw_only_over_when_cw_id_enabled() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup {
        cfg: cfg(|c| {
            c.cw_id = true;
            c.cw_wpm = 25;
            c.tx_level = 0.3;
        }),
        ..Default::default()
    };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    let stub = Stub::new(&clock, vec![cw_tx(4)]);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    run_until(&mut a, |_| !stub.dones().is_empty(), 45.0);
    let played = a.played()[0].1.clone();
    assert_eq!(played.len(), cw_id_audio("ZL4DOG", 25, 1500.0, 0.5).unwrap().len());
    assert!((peak(&played) - 0.3).abs() <= 0.3 * 1e-6);
    assert_eq!(a.started()[0], "cw");
}

#[test]
fn test_cw_only_over_waits_out_the_peers_cw_id() {
    // final review I1: the callee's CW-only ID follows the caller's Disconnect, whose own CW
    // ID is still on air when the Disconnect is decoded
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup {
        cfg: cfg(|c| {
            c.cw_id = true;
            c.cw_wpm = 25;
        }),
        ..Default::default()
    };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    let stub = Stub::new(&clock, vec![cw_tx(4)]);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    run_until(&mut a, |n| !n.rig.ptt_log().is_empty(), 45.0);
    let window = CW_GAP_S + cw_id_seconds("ZL2BBB", 25f64.min(CW_PEER_WPM)).unwrap();
    assert!(a.ptt_times(true)[0] >= window); // keyed only after the peer's ID could end
}

#[test]
fn test_cw_appended_to_final_over_only_when_enabled() {
    let d = tmp();
    let disc = control_frame(PacketType::Disconnect, "ZL4DOG", "ZL2BBB", 9, &[0]);
    let mut sizes = HashMap::new();
    for cw in [false, true] {
        let clock = ManualClock::new(0.0);
        let setup = Setup { cfg: cfg(move |c| c.cw_id = cw), ..Default::default() };
        let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
        let t = Action::Transmit(Transmit { frames: vec![disc.clone()], cw_id: true, needs_busy_check: false, tx_id: 1 });
        let stub = Stub::new(&clock, vec![t]);
        a.station.start_session(stub.boxed(), Role::Sender).unwrap();
        run_until(&mut a, |n| !n.played().is_empty(), 2.0);
        sizes.insert(cw, a.played()[0].1.len());
        if cw {
            assert_eq!(a.started(), vec!["disconnect"]);
        }
    }
    assert_eq!(sizes[&false], FRAME_SAMPLES);
    let cw_len = cw_id_audio("ZL4DOG", 20, 1500.0, 0.5).unwrap().len();
    assert_eq!(sizes[&true], FRAME_SAMPLES + (CW_GAP_S * FS as f64) as usize + cw_len);
}

#[test]
fn test_timers_follow_the_clock() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    let stub = Stub::new(
        &clock,
        vec![
            timer("a", 2.0),
            timer("b", 1.0),
            Action::CancelTimer { name: "b".into() },
            timer("c", 0.5),
            timer("c", 3.0),
        ],
    );
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    assert_eq!(a.station.timers().len(), 2);
    run(&mut a, 4.0);
    let fired: Vec<(String, f64)> =
        stub.calls().into_iter().filter_map(|c| if let Call::Timer(n, t) = c { Some((n, t)) } else { None }).collect();
    assert_eq!(fired.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), vec!["a", "c"]);
    assert!((fired[0].1 - 2.0).abs() <= DT + 1e-9);
    assert!((fired[1].1 - 3.0).abs() <= DT + 1e-9);
}

#[test]
fn test_cw_only_over_waits_for_a_clear_channel_then_gives_up() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup { cfg: cfg(|c| c.cw_id = true), ..Default::default() };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    warm(&mut a);
    a.extra = Some(occupant(120.0, 5, 0.05)); // the channel never clears
    let stub = Stub::new(&clock, vec![cw_tx(4)]);
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    let window = peer_cw_window("ZL2BBB", 20);
    run_until(&mut a, |_| !stub.dones().is_empty(), window + CW_CLEAR_CAP_S + 2.0);
    assert!(a.rig.ptt_log().is_empty() && a.played().is_empty()); // never keyed over the occupant
    assert!(a.logs().iter().any(|m| m.contains("CW ID skipped")));
    let t_done = stub.dones()[0].1;
    assert!(t_done >= 10.5 + window + CW_CLEAR_CAP_S - DT);
}

#[test]
fn test_cw_only_over_sent_once_the_channel_clears() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup { cfg: cfg(|c| c.cw_id = true), ..Default::default() };
    let mut a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    warm(&mut a);
    let stub = Stub::new(&clock, vec![cw_tx(4)]);
    let window = peer_cw_window("ZL2BBB", 20);
    a.extra = Some(occ(window + 5.0)); // still busy when the wait ends
    a.station.start_session(stub.boxed(), Role::Receiver).unwrap();
    run_until(&mut a, |n| !n.rig.ptt_log().is_empty(), window + 20.0);
    assert!(a.ptt_times(true)[0] > 10.5 + window + 5.0); // held until the occupant left
}

#[test]
fn test_busy_override_covers_one_over_and_retries_are_held() {
    // re-review R1: the segment override lasts the session, the busy override one over
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = seg_node(d.path(), &clock); // dial 14100: outside
    warm(&mut a);
    a.station.override_guards_once();
    let stub = Stub::new(&clock, vec![tx_busy(ack_frames(1), 1)]);
    stub.on_done(1, vec![timer("connect", 10.08)]);
    stub.on_timer("connect", vec![tx_busy(ack_frames(1), 2)]);
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    run(&mut a, 5.0);
    assert_eq!(a.ptt_times(true).len(), 1); // over #1 went (segment overridden)
    a.extra = Some(occ(25.0)); // the channel turns busy before the retry
    run(&mut a, 15.0); // the retry is due
    assert_eq!(a.ptt_times(true).len(), 1); // the retry is held by the busy check
    assert!(a.blocked().iter().any(|r| r == "channel busy"));
    run_until(&mut a, |n| n.ptt_times(true).len() == 2, 30.0); // sent once clear
    assert!(!a.blocked().iter().any(|r| r.contains("digital segment")));
}

// ---------------------------------------------------------------- operator overrides
fn vox_station(d: &Path) -> (Station, ManualClock) {
    let clock = ManualClock::new(0.0);
    let cfg = StationConfig { callsign: "ZL1AAA".into(), rx_dir: d.join("rx").to_string_lossy().into_owned(), ..Default::default() };
    // an empty segment table: every frequency is outside a known digital segment
    let st = Station::new(
        cfg,
        Box::new(MemoryAudio::new(clock.clone())),
        Box::new(VoxRig),
        Box::new(clock.clone()),
        SegmentTable { segments: vec![], source: "t".into(), verified: false },
        Box::new(IgnoreConnects),
        None,
    )
    .unwrap();
    (st, clock)
}

#[test]
fn test_ignore_bandplan_lets_broadcast_start() {
    // a verified table and a dial (14100 kHz) outside every segment: only the switch decides
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = seg_node(d.path(), &clock);
    warm(&mut a);
    let seg_blocks = |n: &Node| n.blocked().iter().filter(|r| r.contains("not inside any digital segment")).count();
    // (a) switch off: blocked, PTT never goes on
    assert!(!a.station.ignore_bandplan());
    a.send(&picture([30, 90, 160]));
    run(&mut a, 1.0);
    assert_eq!(seg_blocks(&a), 1);
    assert!(a.rig.ptt_log().is_empty() && a.played().is_empty());
    assert_eq!(a.station.role(), None);
    // (b) switch on: the over keys and plays
    a.station.set_ignore_bandplan(true);
    assert!(a.station.ignore_bandplan());
    a.send(&picture([30, 90, 160]));
    run(&mut a, 1.0);
    assert!(a.logs().iter().any(|m| m.contains("band plan check OFF")));
    assert_eq!(a.ptt_times(true).len(), 1);
    assert!(a.rig.keyed() && a.is_playing());
    assert_eq!(a.started(), vec!["broadcast"]);
    assert_eq!(seg_blocks(&a), 1);
    a.station.abort();
    run(&mut a, 1.0);
    // (c) switch off again: the next over is blocked
    a.station.set_ignore_bandplan(false);
    a.send(&picture([30, 90, 160]));
    run(&mut a, 1.0);
    assert_eq!(seg_blocks(&a), 2);
    assert_eq!(a.ptt_times(true).len(), 1);
    assert_eq!(a.played().len(), 1);
}

#[test]
fn ignore_bandplan_with_a_vox_rig_starts_the_broadcast() {
    // Python's original case: VoxRig (no readouts), an unverified empty table
    let d = tmp();
    let (mut st, clock) = vox_station(d.path());
    st.set_ignore_bandplan(true);
    st.send_broadcast(&picture([30, 90, 160]), SizePreset::Small, 60, standard(), REDUNDANCY, Some(16)).unwrap();
    for _ in 0..3 {
        clock.advance(0.1);
        st.poll();
    }
    let events = st.take_events();
    assert!(!events.iter().any(|e| matches!(e, Ev::Blocked { reason } if reason.to_lowercase().contains("segment"))));
    assert!(st.role().is_some());
}

#[test]
fn test_busy_anyway_is_one_over_only() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    warm(&mut a);
    a.extra = Some(occupant(60.0, 5, 0.05));
    run(&mut a, 3.0);
    assert!(a.station.busy_detector().is_busy());
    a.station.send_busy_anyway_once();
    assert!(a.station.take_events().iter().any(|e| matches!(e, Ev::Log(m) if m.contains("even if the channel reads busy"))));
    let stub = Stub::new(&clock, vec![tx_busy(ack_frames(1), 1)]);
    stub.on_done(1, vec![tx_busy(ack_frames(1), 2)]);
    a.station.start_session(stub.boxed(), Role::Sender).unwrap();
    run(&mut a, 10.0);
    assert_eq!(a.ptt_times(true).len(), 1); // the next over only
    assert!(a.blocked().iter().any(|r| r == "channel busy"));
}

#[test]
fn not_listed_country_starts_with_the_band_plan_check_off() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let setup = Setup {
        cfg: cfg(|c| {
            c.country = Country::NotListed;
            c.not_listed_ack = true;
        }),
        ..Default::default()
    };
    let a = Node::with(d.path(), "ZL4DOG", &clock, setup);
    assert!(a.station.ignore_bandplan());
    let b = Node::new(d.path(), "ZL4DOG", &clock);
    assert!(!b.station.ignore_bandplan());
}

#[test]
fn spectrum_rows_are_256_bins_per_1024_samples() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    run(&mut a, 2.0); // 16000 samples
    let rows = a.station.spectrum_rows();
    assert_eq!(rows.len(), (16000 - 2048) / 1024 + 1);
    assert!(rows.iter().all(|r| r.len() == 256));
    assert!(a.station.spectrum_rows().is_empty()); // drained
}

#[test]
fn frame_seen_reports_each_decoded_frame() {
    let d = tmp();
    let clock = ManualClock::new(0.0);
    let mut a = Node::new(d.path(), "ZL4DOG", &clock);
    a.hear(&vec![0.0; FS / 2]);
    a.hear(&frame_audio(&connect_spec("ZL9ZZZ", "ZL2BBB", 7), 0.5));
    run(&mut a, 9.0);
    let seen: Vec<(String, f64, usize, usize, usize)> = a
        .events
        .iter()
        .filter_map(|e| match e {
            Ev::FrameSeen { profile, snr_db, cells, codewords_ok, codewords, .. } => {
                Some((profile.clone(), *snr_db, cells.len(), *codewords_ok, *codewords))
            }
            _ => None,
        })
        .collect();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "ROBUST");
    assert!(seen[0].1 > 10.0 && seen[0].2 > 0);
    // a clean frame: every codeword of the profile passed (the monitor's "Codewords")
    let robust = hfcore::modem::params::profile_by_name("ROBUST").unwrap();
    assert_eq!((seen[0].3, seen[0].4), (robust.codewords_per_frame, robust.codewords_per_frame));
}
