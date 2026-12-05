//! Station thread and PTT safety, with fake audio and fake rigs (no devices are opened).
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use hfcore::modem::params::profile_by_name;
use hfdesk::worker::{stop_and_unkey, StopOutcome,
    spawn_worker_with, Command, Devices, Watchdog, WorkerHandle, WorkerMsg, WorkerOptions, JOIN_WAIT, WATCHDOG_OK,
};
use hfstation::config::StationConfig;
use hfstation::events::StationEvent;
use hfstation::picture::SizePreset;
use hfstation::ports::{AudioPort, FakeRig, MemoryAudio, Rig, RigCall, RigError, WallClock};
use image::RgbImage;

const WAIT: Duration = Duration::from_secs(20);
const INJECTED: &str = "injected rig panic";

/// Keep the injected panics out of the test output (other panics still print).
fn quiet_injected_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let p = info.payload();
            let text = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned());
            let ours = text.is_some_and(|t| t.contains(INJECTED) || t.contains("the rig driver panicked"));
            if !ours {
                previous(info);
            }
        }));
    });
}

fn cfg() -> StationConfig {
    StationConfig { callsign: "ZL1ABC".into(), ptt_lead_ms: 50, ptt_tail_ms: 50, ..StationConfig::default() }
}

fn radio() -> FakeRig {
    FakeRig::new(WallClock::new(), 7_081_000.0, "USB")
}

/// A rig that works until it has been keyed, then panics in the next `n` calls.
#[derive(Clone)]
struct PanicRig {
    inner: FakeRig,
    armed: Arc<AtomicBool>,
    panics_left: Arc<AtomicU32>,
}

impl PanicRig {
    fn new(inner: FakeRig, n: u32) -> Self {
        PanicRig { inner, armed: Arc::new(AtomicBool::new(false)), panics_left: Arc::new(AtomicU32::new(n)) }
    }

    fn maybe_panic(&self) {
        if self.armed.load(Ordering::SeqCst)
            && self.panics_left.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
        {
            panic!("{INJECTED}");
        }
    }
}

impl Rig for PanicRig {
    fn name(&self) -> &str {
        "panicky"
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        self.maybe_panic();
        let r = self.inner.ptt(on);
        if on && r.is_ok() {
            self.armed.store(true, Ordering::SeqCst);
        }
        r
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        self.maybe_panic();
        self.inner.get_freq()
    }
    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        self.maybe_panic();
        self.inner.set_freq(hz)
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        self.maybe_panic();
        self.inner.get_mode()
    }
    fn close(&mut self) {
        self.maybe_panic();
        self.inner.close()
    }
}

fn devices(rig: impl Rig + Clone + 'static) -> impl FnMut(&StationConfig) -> Devices + Send + 'static {
    move |_c: &StationConfig| {
        let audio: Box<dyn AudioPort> = Box::new(MemoryAudio::new(WallClock::new()));
        let rig: Box<dyn Rig> = Box::new(rig.clone());
        Ok((audio, rig))
    }
}

fn spawn(rig: impl Rig + Clone + 'static) -> WorkerHandle {
    spawn_worker_with(cfg(), devices(rig), WorkerOptions { state_path: None })
}

/// Read messages until `pred` holds (checked after each message and every 10 ms).
fn wait_for(h: &mut WorkerHandle, seen: &mut Vec<WorkerMsg>, mut pred: impl FnMut(&[WorkerMsg]) -> bool) {
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        if pred(seen) {
            return;
        }
        if let Some(m) = h.recv_timeout(Duration::from_millis(10)) {
            seen.push(m);
        }
    }
    panic!("timed out; messages: {:?}", seen.iter().filter(|m| !matches!(m, WorkerMsg::Snapshot(_))).collect::<Vec<_>>());
}

fn has_log(seen: &[WorkerMsg], part: &str) -> bool {
    seen.iter().any(|m| matches!(m, WorkerMsg::Event(StationEvent::Log(t)) if t.contains(part)))
}

fn wait_until(mut f: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < end, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn send_cmd() -> Command {
    let id = profile_by_name("HYPER").expect("profile").id;
    Command::Send {
        image: RgbImage::from_pixel(8, 8, image::Rgb([200, 40, 40])),
        preset: SizePreset::Original,
        quality: 30,
        profile_id: id,
        redundancy: 0.0,
        strips: None,
    }
}

/// Start an over: band plan off, busy check skipped once, then Send; returns once keyed.
fn key_up(h: &mut WorkerHandle, radio: &FakeRig) {
    assert!(h.send(Command::SetIgnoreBandplan(true)));
    assert!(h.send(Command::SendBusyAnyway));
    assert!(h.send(send_cmd()));
    wait_until(|| radio.keyed());
}

/// Input at a steady 0.1 (rms -20 dBFS), nothing played.
struct Steady;

impl AudioPort for Steady {
    fn read(&mut self) -> Vec<f32> {
        vec![0.1; 160]
    }
    fn play(&mut self, _s: Vec<f32>) {}
    fn is_playing(&self) -> bool {
        false
    }
    fn stop(&mut self) {}
}

#[test]
fn snapshots_carry_the_input_level_for_the_settings_meter() {
    let r = radio();
    let mut h = spawn_worker_with(
        cfg(),
        move |_c: &StationConfig| -> Devices { Ok((Box::new(Steady), Box::new(r.clone()))) },
        WorkerOptions { state_path: None },
    );
    let mut seen = Vec::new();
    wait_for(&mut h, &mut seen, |s| {
        s.iter().any(|m| matches!(m, WorkerMsg::Snapshot(x) if x.input_level_db.is_some_and(|l| (l + 20.0).abs() < 0.01)))
    });
}

#[test]
fn commands_reach_the_station() {
    let r = radio();
    let mut h = spawn(r.clone());
    let mut seen = Vec::new();
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::StationOn { .. })));

    h.send(Command::SetIgnoreBandplan(true));
    wait_for(&mut h, &mut seen, |s| has_log(s, "band plan check OFF"));
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::Snapshot(x) if x.ignore_bandplan)));
    h.send(Command::ReseedBusy);
    wait_for(&mut h, &mut seen, |s| has_log(s, "relearning the noise floor"));
    h.send(Command::DiscardOwn);
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::CommandFailed { what, .. } if what == "discard")));
    h.send(Command::SendBusyAnyway);
    wait_for(&mut h, &mut seen, |s| has_log(s, "even if the channel reads busy"));
    // the snapshot carries the rig readout
    wait_for(&mut h, &mut seen, |s| {
        s.iter().any(|m| matches!(m, WorkerMsg::Snapshot(x) if x.freq_hz == Some(7_081_000.0) && x.mode.as_deref() == Some("USB") && x.rig_ok))
    });

    h.send(send_cmd());
    wait_until(|| r.keyed());
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::Event(StationEvent::TxStarted { .. }))));
    let t = Instant::now();
    h.send(Command::Abort);
    wait_until(|| !r.keyed());
    assert!(t.elapsed() < Duration::from_millis(500), "abort took {:?}", t.elapsed());
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::Unkeyed);
}

#[test]
fn shutdown_unkeys() {
    let r = radio();
    let mut h = spawn(r.clone());
    key_up(&mut h, &r);
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::Unkeyed);
    assert!(!r.keyed());
    assert_eq!(r.ptt_log().last().map(|p| p.1), Some(false));
    assert!(!h.died(), "a requested shutdown is not a death");
    let mut w = Watchdog::new();
    assert!(!w.check(&h, || panic!("the watchdog must not open a rig after a clean shutdown")));
}

#[test]
fn dropping_the_handle_unkeys() {
    let r = radio();
    let mut h = spawn(r.clone());
    key_up(&mut h, &r);
    let t = Instant::now();
    drop(h);
    assert!(t.elapsed() < JOIN_WAIT);
    assert!(!r.keyed());
}

#[test]
fn panic_in_the_worker_unkeys_while_unwinding() {
    quiet_injected_panics();
    let r = radio();
    // the un-key at the end of the over and the station's own retry panic; then the rig works
    let mut h = spawn(PanicRig::new(r.clone(), 2));
    key_up(&mut h, &r);
    wait_until(|| h.died());
    assert!(!r.keyed(), "the drop guard un-keys while the station thread unwinds");
    assert_eq!(r.ptt_log().last().map(|p| p.1), Some(false));
}

#[test]
fn rig_panic_during_tx_ends_the_worker_and_the_watchdog_unkeys() {
    quiet_injected_panics();
    let r = radio();
    // once keyed, every call into the rig panics: nothing on the station thread can un-key
    let mut h = spawn(PanicRig::new(r.clone(), u32::MAX));
    key_up(&mut h, &r);
    wait_until(|| h.died());
    assert!(r.keyed(), "the broken driver could not un-key");

    let mut w = Watchdog::new();
    let second = r.clone(); // a second rig object on the same radio, as make_rig(cfg) would give
    assert!(w.check(&h, move || Ok(Box::new(second) as Box<dyn Rig>)));
    assert_eq!(w.wait().as_deref(), Some(WATCHDOG_OK));
    assert!(!r.keyed());
    let calls = r.calls();
    assert_eq!(&calls[calls.len() - 2..], &[RigCall::Ptt(false), RigCall::Close]);
    // once only
    assert!(!w.check(&h, || panic!("the watchdog fires once")));
    assert_eq!(r.calls().len(), calls.len());
}

#[test]
fn watchdog_reports_a_rig_it_cannot_open() {
    let h = spawn(radio());
    // simulate a dead thread: the worker is told to stop, but the handle is not
    let tx = h.tx.clone();
    tx.send(Command::Shutdown).unwrap();
    wait_until(|| h.finished());
    assert!(h.died());
    let mut w = Watchdog::new();
    assert!(w.check(&h, || Err("COM5: access denied".into())));
    let msg = w.wait().unwrap();
    assert!(msg.contains("COM5: access denied") && msg.contains("UN-KEY THE RADIO BY HAND"), "{msg}");
}

#[test]
fn settings_applied_mid_transfer_wait_until_the_end() {
    let r = radio();
    let configs: Arc<Mutex<Vec<StationConfig>>> = Arc::default();
    let (c2, r2) = (configs.clone(), r.clone());
    let mut h = spawn_worker_with(
        cfg(),
        move |c: &StationConfig| {
            c2.lock().unwrap().push(c.clone());
            let audio: Box<dyn AudioPort> = Box::new(MemoryAudio::new(WallClock::new()));
            Ok((audio, Box::new(r2.clone()) as Box<dyn Rig>))
        },
        WorkerOptions { state_path: None },
    );
    key_up(&mut h, &r);
    let new = StationConfig { center_hz: 1600.0, ..cfg() };
    h.send(Command::ApplySettings(new));
    let mut seen = Vec::new();
    wait_for(&mut h, &mut seen, |s| s.contains(&WorkerMsg::SettingsDeferred));
    assert_eq!(configs.lock().unwrap().len(), 1, "not applied while transmitting");
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::SettingsApplied(_))));
    let finished = seen.iter().position(|m| matches!(m, WorkerMsg::Event(StationEvent::TxFinished { .. })));
    let applied = seen.iter().position(|m| matches!(m, WorkerMsg::SettingsApplied(_)));
    assert!(finished.is_some() && finished < applied, "applied only after the over ended");
    let got = configs.lock().unwrap().clone();
    assert_eq!(got.len(), 2);
    assert_eq!(got[1].center_hz, 1600.0);
    assert!(!r.keyed());
    // the rebuilt station starts with the band-plan check on again (as Python)
    assert!(has_log(&seen, "band plan check is back ON"));
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::Unkeyed);
}

#[test]
fn factory_failure_leaves_the_station_off() {
    let r = radio();
    let mut first = true;
    let r2 = r.clone();
    let mut h = spawn_worker_with(
        cfg(),
        move |_c: &StationConfig| {
            if std::mem::take(&mut first) {
                return Err("no sound card".into());
            }
            let audio: Box<dyn AudioPort> = Box::new(MemoryAudio::new(WallClock::new()));
            Ok((audio, Box::new(r2.clone()) as Box<dyn Rig>))
        },
        WorkerOptions { state_path: None },
    );
    let mut seen = Vec::new();
    wait_for(&mut h, &mut seen, |s| s.contains(&WorkerMsg::StationOff { reason: "no sound card".into() }));
    h.send(send_cmd());
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::CommandFailed { .. })));
    h.send(Command::ApplySettings(cfg()));
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::StationOn { .. })));
    assert!(!h.died());
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::Unkeyed);
}

#[test]
fn window_close_while_keyed() {
    let r = radio();
    let mut h = spawn(r.clone());
    key_up(&mut h, &r);
    let rep = stop_and_unkey(Some(h), || -> Result<Box<dyn Rig>, String> { panic!("no fresh rig needed") }, JOIN_WAIT);
    assert!(rep.ok, "{}", rep.text);
    assert!(rep.text.contains("PTT released"), "{}", rep.text);
    assert!(!r.keyed());
}

#[test]
fn drop_guard_unkey_fails_then_fresh_rig_succeeds() {
    let r = radio();
    let mut h = spawn(r.clone());
    key_up(&mut h, &r);
    r.fail_ptt_off(1000);
    let fresh = r.clone();
    let rep = stop_and_unkey(
        Some(h),
        move || {
            fresh.fail_ptt_off(0);
            Ok(Box::new(fresh) as Box<dyn Rig>)
        },
        JOIN_WAIT,
    );
    assert!(rep.ok, "{}", rep.text);
    assert!(rep.text.contains("new rig connection"), "{}", rep.text);
    assert!(!rep.text.contains("PTT released"), "{}", rep.text);
    assert!(!r.keyed());
}

#[test]
fn both_unkeys_fail() {
    let r = radio();
    let mut h = spawn(r.clone());
    key_up(&mut h, &r);
    r.fail_ptt_off(1000);
    let rep = stop_and_unkey(Some(h), || Err("port busy".to_string()), JOIN_WAIT);
    assert!(!rep.ok, "{}", rep.text);
    assert!(rep.text.contains("UN-KEY THE RADIO BY HAND"), "{}", rep.text);
    assert!(!rep.text.contains("PTT released"), "{}", rep.text);
    assert!(r.keyed());
}
/// A rig whose PTT off hangs for a while (stuck rig I/O in the station thread).
#[derive(Clone)]
struct SlowOffRig {
    inner: FakeRig,
    hang: Duration,
}

impl Rig for SlowOffRig {
    fn name(&self) -> &str {
        "slow"
    }
    fn ptt(&mut self, on: bool) -> Result<(), RigError> {
        if !on && self.inner.keyed() {
            std::thread::sleep(self.hang);
        }
        self.inner.ptt(on)
    }
    fn get_freq(&mut self) -> Result<Option<f64>, RigError> {
        self.inner.get_freq()
    }
    fn set_freq(&mut self, hz: f64) -> Result<(), RigError> {
        self.inner.set_freq(hz)
    }
    fn get_mode(&mut self) -> Result<Option<String>, RigError> {
        self.inner.get_mode()
    }
    fn close(&mut self) {
        self.inner.close()
    }
}

#[test]
fn a_late_worker_is_not_called_safe_even_if_the_fresh_rig_works() {
    let r = radio();
    let mut h = spawn(SlowOffRig { inner: r.clone(), hang: Duration::from_millis(1500) });
    key_up(&mut h, &r);
    let fresh = radio();
    let rep = stop_and_unkey(Some(h), move || Ok(Box::new(fresh) as Box<dyn Rig>), Duration::from_millis(200));
    assert!(!rep.ok, "{}", rep.text);
    assert!(rep.text.contains("CHECK THE RADIO BY HAND"), "{}", rep.text);
    assert!(!rep.text.contains("PTT released"), "{}", rep.text);
    wait_until(|| !r.keyed()); // the stuck thread finishes later
}

#[test]
fn no_rig_at_stop_is_not_reported_as_released() {
    // the rig cannot be opened: the station never has a rig to un-key through
    let mut h = spawn_worker_with(
        cfg(),
        |_c: &StationConfig| -> Devices { Err("rig port not found".into()) },
        WorkerOptions { state_path: None },
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::NoRig);
}

#[test]
fn no_rig_at_exit_opens_no_fresh_rig_and_raises_no_alarm() {
    // a missing serial port: exit must not try a fresh rig (it would fail the same way) and
    // must not say "UN-KEY THE RADIO BY HAND" when nothing was ever keyed
    let h = spawn_worker_with(
        cfg(),
        |_c: &StationConfig| -> Devices { Err("rig port not found".into()) },
        WorkerOptions { state_path: None },
    );
    std::thread::sleep(Duration::from_millis(200));
    let opened = Arc::new(AtomicBool::new(false));
    let o = opened.clone();
    let rep = stop_and_unkey(
        Some(h),
        move || {
            o.store(true, Ordering::SeqCst);
            Err("rig port not found".into())
        },
        JOIN_WAIT,
    );
    assert!(rep.ok, "{}", rep.text);
    assert!(!opened.load(Ordering::SeqCst), "a fresh rig was opened");
    assert!(!rep.text.contains("PTT released") && !rep.text.contains("BY HAND"), "{}", rep.text);
}
// ---------------------------------------------------------------- connected calls (Task 11)
fn connect_cmd(name: &str) -> Command {
    let p = std::env::temp_dir().join(format!("hfdesk_connect_{}_{name}.png", std::process::id()));
    RgbImage::from_pixel(32, 24, image::Rgb([90, 160, 60])).save(&p).unwrap();
    Command::Connect {
        call: "ZL2BBB".into(),
        path: p,
        preset: SizePreset::Small,
        quality: 60,
        family: hfcore::session::profile_select::Family::B,
    }
}

#[test]
fn connect_command_starts_a_sender_session() {
    let r = radio();
    let mut h = spawn(r.clone());
    let mut seen = Vec::new();
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::StationOn { .. })));
    h.send(connect_cmd("start"));
    wait_for(&mut h, &mut seen, |s| {
        s.iter().any(|m| matches!(m, WorkerMsg::Snapshot(x) if x.session.as_ref().is_some_and(|v| v.role == "sender" && v.peer == "ZL2BBB")))
    });
    h.send(Command::Abort);
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::Unkeyed);
}

#[test]
fn accept_and_decline_commands_reach_the_station() {
    // nothing is pending here, so the station has nothing to answer: the commands must be
    // accepted without a failure, and the station keeps working afterwards
    let mut h = spawn(radio());
    let mut seen = Vec::new();
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::StationOn { .. })));
    h.send(Command::AcceptIncoming);
    h.send(Command::DeclineIncoming);
    h.send(Command::ReseedBusy);
    wait_for(&mut h, &mut seen, |s| has_log(s, "relearning the noise floor"));
    assert!(!seen.iter().any(|m| matches!(m, WorkerMsg::CommandFailed { .. })), "{seen:?}");
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::Unkeyed);
}

#[test]
fn abort_during_session_unkeys() {
    let r = radio();
    let mut h = spawn(r.clone());
    let mut seen = Vec::new();
    wait_for(&mut h, &mut seen, |s| s.iter().any(|m| matches!(m, WorkerMsg::StationOn { .. })));
    // the fake dial is outside every digital segment: lift the band-plan guard so the session runs
    h.send(Command::SetIgnoreBandplan(true));
    wait_for(&mut h, &mut seen, |s| has_log(s, "band plan check OFF"));
    h.send(connect_cmd("abort"));
    wait_for(&mut h, &mut seen, |s| {
        s.iter().any(|m| matches!(m, WorkerMsg::Event(StationEvent::SessionUpdate { role, .. }) if role == "sender"))
    });
    h.send(Command::Abort);
    wait_for(&mut h, &mut seen, |s| {
        s.iter().any(|m| matches!(m, WorkerMsg::Event(StationEvent::SessionUpdate { role, state, detail })
            if role == "sender" && state == "FAILED" && detail == "aborted"))
    });
    wait_until(|| !r.keyed());
    assert!(!r.keyed());
    assert_eq!(h.shutdown(JOIN_WAIT), StopOutcome::Unkeyed);
}
