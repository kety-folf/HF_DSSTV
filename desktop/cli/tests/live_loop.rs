//! The live loop of `listen` / `send` (`hftools::live::run_station`), driven in-process with
//! `MemoryAudio`, a `FakeRig` and a manual clock: translation of the harness tests of
//! `tests/tools/test_live_cli.py`. No sound card, no rig, no real time: the loop's "sleep" advances
//! the clock and feeds band noise.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use hftools::live::{
    describe_event, run_station, Command, Env, Io, Opts, POLL_S, EXIT_ABORTED, EXIT_BLOCKED, EXIT_ERROR,
    EXIT_FAILED, EXIT_OK,
};
use hfstation::config::StationConfig;
use hfstation::events::StationEvent;
use hfstation::picture::SizePreset;
use hfstation::ports::{AudioPort, Clock, FakeRig, ManualClock, MemoryAudio, Rig};
use image::{Rgb, RgbImage};

const DIAL: f64 = 14_100_000.0;
const FS: usize = 8000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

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
}

#[derive(Default)]
struct Cap {
    out: Mutex<Vec<String>>,
    err: Mutex<Vec<String>>,
}

impl Io for Cap {
    fn out(&self, line: &str) {
        lock(&self.out).push(line.to_string());
    }
    fn err(&self, line: &str) {
        lock(&self.err).push(line.to_string());
    }
}

impl Cap {
    fn out_text(&self) -> String {
        lock(&self.out).join("\n")
    }
    fn err_text(&self) -> String {
        lock(&self.err).join("\n")
    }
}

type Hook = Box<dyn Fn(&Harness) + Send + Sync>;

struct Harness {
    clock: ManualClock,
    audio: SharedAudio,
    rig: FakeRig,
    noise: Mutex<u32>,
    keys: Mutex<Vec<Option<char>>>,
    made_audio: AtomicUsize,
    made_rig: AtomicUsize,
    on_sleep: Mutex<Option<Hook>>,
    rig_error: Mutex<Option<String>>,
    audio_error: Mutex<Option<String>>,
    stop: Arc<AtomicUsize>,
    tmp: tempfile::TempDir,
}

impl Harness {
    fn new() -> Arc<Harness> {
        let clock = ManualClock::new(1000.0);
        let audio = SharedAudio(Arc::new(Mutex::new(MemoryAudio::new(clock.clone()))));
        let rig = FakeRig::new(clock.clone(), DIAL, "USB");
        Arc::new(Harness {
            clock,
            audio,
            rig,
            noise: Mutex::new(1),
            keys: Mutex::new(Vec::new()),
            made_audio: AtomicUsize::new(0),
            made_rig: AtomicUsize::new(0),
            on_sleep: Mutex::new(None),
            rig_error: Mutex::new(None),
            audio_error: Mutex::new(None),
            stop: Arc::new(AtomicUsize::new(0)),
            tmp: tempfile::tempdir().unwrap(),
        })
    }

    fn state(&self) -> PathBuf {
        self.tmp.path().join("state.json")
    }

    fn cfg(&self) -> StationConfig {
        StationConfig {
            callsign: "ZL1AAA".into(),
            rx_dir: self.tmp.path().join("rx").to_string_lossy().into_owned(),
            ..StationConfig::default()
        }
    }

    fn picture(&self) -> String {
        let p = self.tmp.path().join("pic.png");
        RgbImage::from_pixel(16, 12, Rgb([200, 30, 30])).save(&p).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn set_hook(&self, f: impl Fn(&Harness) + Send + Sync + 'static) {
        *lock(&self.on_sleep) = Some(Box::new(f));
    }

    fn played(&self) -> Vec<(f64, Vec<f32>)> {
        lock(&self.audio.0).played.clone()
    }

    /// Run the loop; the `Env` the station sees is this harness.
    fn run(self: &Arc<Self>, cfg: StationConfig, command: Command, opts: &Opts, io: &Cap) -> i32 {
        run_station(cfg, command, opts, &HarnessEnv(self.clone()), io, &self.stop, &self.state())
    }

    fn send(self: &Arc<Self>, cfg: StationConfig, io: &Cap) -> i32 {
        let opts = Opts { image: Some(self.picture()), preset: SizePreset::Small, ..Opts::default() };
        self.run(cfg, Command::Send, &opts, io)
    }

    fn listen(self: &Arc<Self>, seconds: Option<f64>, io: &Cap) -> i32 {
        let opts = Opts { seconds, ..Opts::default() };
        self.run(self.cfg(), Command::Listen, &opts, io)
    }
}

struct HarnessEnv(Arc<Harness>);

impl Env for HarnessEnv {
    fn make_rig(&self, _cfg: &StationConfig) -> Result<Box<dyn Rig>, String> {
        self.0.made_rig.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = lock(&self.0.rig_error).clone() {
            return Err(e);
        }
        Ok(Box::new(self.0.rig.clone()))
    }

    fn make_audio(&self, _cfg: &StationConfig) -> Result<Box<dyn AudioPort>, String> {
        self.0.made_audio.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = lock(&self.0.audio_error).clone() {
            return Err(e);
        }
        Ok(Box::new(self.0.audio.clone()))
    }

    fn clock(&self) -> Box<dyn Clock + Send> {
        Box::new(self.0.clock.clone())
    }

    fn sleep(&self, s: f64) {
        if let Some(h) = lock(&self.0.on_sleep).as_ref() {
            h(&self.0);
        }
        self.0.clock.advance(s);
        let n = (s * FS as f64).round() as usize;
        let noise: Vec<f32> = {
            let mut st = lock(&self.0.noise);
            (0..n)
                .map(|_| {
                    *st ^= *st << 13;
                    *st ^= *st >> 17;
                    *st ^= *st << 5;
                    (*st as f64 / u32::MAX as f64 - 0.5) as f32 * 2e-3
                })
                .collect()
        };
        lock(&self.0.audio.0).push(&noise);
    }

    fn read_key(&self) -> Option<char> {
        let mut k = lock(&self.0.keys);
        if k.is_empty() { None } else { k.remove(0) }
    }
}

fn segments_file(dir: &Path) -> String {
    let p = dir.join("segments.json");
    std::fs::write(
        &p,
        r#"{"source": "test", "verified": true, "segments": [{"band": "20m", "start_hz": 14070000, "end_hz": 14095000}]}"#,
    )
    .unwrap();
    p.to_string_lossy().into_owned()
}

fn false_after_true(log: &[(f64, bool)]) -> bool {
    log.last().is_some_and(|(_, on)| !on)
}

// ---------------------------------------------------------------- send
#[test]
fn send_broadcast_keys_plays_and_unkeys() {
    let h = Harness::new();
    let io = Cap::default();
    assert_eq!(h.send(h.cfg(), &io), EXIT_OK, "{}\n{}", io.out_text(), io.err_text());
    let out = io.out_text();
    assert!(out.contains("TX broadcast") && out.contains("broadcast DONE"), "{out}");
    assert_eq!(h.rig.ptt_times(true).len(), 1);
    assert!(false_after_true(&h.rig.ptt_log()));
    let played = h.played();
    assert_eq!(played.len(), 1);
    assert!(played[0].1.len() > FS);
    assert!(!h.rig.keyed() && h.rig.closed());
}

#[test]
fn ctrl_c_mid_over_aborts_and_unkeys() {
    let h = Harness::new();
    let io = Cap::default();
    h.set_hook(|h| {
        if h.rig.keyed() && lock(&h.audio.0).is_playing() {
            h.stop.fetch_add(1, Ordering::SeqCst);
        }
    });
    assert_eq!(h.send(h.cfg(), &io), EXIT_ABORTED, "{}", io.out_text());
    assert!(!h.rig.keyed() && false_after_true(&h.rig.ptt_log()));
    assert!(!lock(&h.audio.0).is_playing());
    assert!(io.out_text().to_lowercase().contains("abort"), "{}", io.out_text());
    assert!(h.rig.closed());
}

#[test]
fn every_ctrl_c_from_the_first_key_up_still_unkeys() {
    let h = Harness::new();
    let io = Cap::default();
    h.set_hook(|h| {
        if h.rig.keyed() || !lock(&h.audio.0).played.is_empty() {
            h.stop.fetch_add(1, Ordering::SeqCst); // every sleep from the first key-up on
        }
    });
    assert_eq!(h.send(h.cfg(), &io), EXIT_ABORTED);
    assert!(!h.rig.keyed());
}

#[test]
fn ctrl_c_before_the_key_up_never_keys() {
    let h = Harness::new();
    let io = Cap::default();
    h.stop.store(1, Ordering::SeqCst);
    assert_eq!(h.send(h.cfg(), &io), EXIT_ABORTED);
    assert!(h.rig.ptt_times(true).is_empty() && h.played().is_empty());
}

#[test]
fn panic_in_the_live_loop_unkeys_and_exits_1() {
    let h = Harness::new();
    let io = Cap::default();
    // the key reader runs inside the loop: make it blow up once the transmitter is keyed
    let hh = h.clone();
    struct Boom(Arc<Harness>);
    impl Env for Boom {
        fn make_rig(&self, c: &StationConfig) -> Result<Box<dyn Rig>, String> {
            HarnessEnv(self.0.clone()).make_rig(c)
        }
        fn make_audio(&self, c: &StationConfig) -> Result<Box<dyn AudioPort>, String> {
            HarnessEnv(self.0.clone()).make_audio(c)
        }
        fn clock(&self) -> Box<dyn Clock + Send> {
            HarnessEnv(self.0.clone()).clock()
        }
        fn sleep(&self, s: f64) {
            HarnessEnv(self.0.clone()).sleep(s)
        }
        fn read_key(&self) -> Option<char> {
            if self.0.rig.keyed() {
                panic!("keyboard exploded");
            }
            None
        }
    }
    let opts = Opts { image: Some(h.picture()), preset: SizePreset::Small, ..Opts::default() };
    let code = run_station(h.cfg(), Command::Send, &opts, &Boom(hh), &io, &h.stop, &h.state());
    assert_eq!(code, EXIT_ERROR);
    assert!(!h.rig.keyed() && false_after_true(&h.rig.ptt_log()));
    assert!(io.err_text().contains("keyboard exploded"), "{}", io.err_text());
}

#[test]
fn guard_blocks_when_outside_the_segments_exit_3() {
    let h = Harness::new();
    let io = Cap::default();
    let mut cfg = h.cfg();
    cfg.segments_file = Some(segments_file(h.tmp.path()));
    h.rig.set_dial(7_100_000.0); // outside the only segment
    assert_eq!(h.send(cfg, &io), EXIT_BLOCKED, "{}", io.out_text());
    assert!(io.out_text().contains("not inside any digital segment"), "{}", io.out_text());
    assert!(h.rig.ptt_times(true).is_empty() && h.played().is_empty());
    assert!(h.rig.closed());
}

#[test]
fn cat_read_failure_blocks_and_exits_1() {
    let h = Harness::new();
    let io = Cap::default();
    let mut cfg = h.cfg();
    cfg.segments_file = Some(segments_file(h.tmp.path()));
    h.rig.set_freq_error(true);
    assert_eq!(h.send(cfg, &io), EXIT_ERROR, "{}", io.out_text());
    assert!(io.out_text().contains("could not read the frequency"), "{}", io.out_text());
    assert!(h.rig.ptt_times(true).is_empty());
}

#[test]
fn unkey_failure_at_exit_is_reported() {
    let h = Harness::new();
    let io = Cap::default();
    h.rig.fail_ptt_off(10_000);
    h.send(h.cfg(), &io);
    assert!(io.err_text().contains("may still be keyed"), "{}", io.err_text());
}

#[test]
fn max_s_stops_a_run() {
    let h = Harness::new();
    let io = Cap::default();
    let opts = Opts { image: Some(h.picture()), preset: SizePreset::Small, max_s: Some(5.0), ..Opts::default() };
    // the busy detector needs 10.5 s of listening before the first over: the limit hits first
    assert_eq!(h.run(h.cfg(), Command::Send, &opts, &io), EXIT_FAILED, "{}", io.out_text());
    assert!(io.out_text().contains("time limit of 5 s reached"), "{}", io.out_text());
    assert!(!h.rig.keyed() && h.rig.ptt_times(true).is_empty());
}

#[test]
fn send_without_callsign_or_with_a_missing_picture_opens_nothing() {
    let h = Harness::new();
    let io = Cap::default();
    let mut cfg = h.cfg();
    cfg.callsign.clear();
    assert_eq!(h.send(cfg, &io), EXIT_ERROR);
    assert!(io.err_text().contains("callsign"));
    let opts = Opts { image: Some(h.tmp.path().join("nope.png").to_string_lossy().into_owned()), ..Opts::default() };
    assert_eq!(h.run(h.cfg(), Command::Send, &opts, &io), EXIT_ERROR);
    assert!(io.err_text().contains("nope.png"));
    assert_eq!(h.made_audio.load(Ordering::SeqCst) + h.made_rig.load(Ordering::SeqCst), 0);
    assert!(h.rig.ptt_log().is_empty());
}

#[test]
fn rig_error_at_start_exits_1() {
    let h = Harness::new();
    let io = Cap::default();
    *lock(&h.rig_error) = Some("flrig at 127.0.0.1:12345: connection refused".into());
    assert_eq!(h.send(h.cfg(), &io), EXIT_ERROR);
    let err = io.err_text();
    assert!(err.contains("connection refused") && err.lines().count() == 1, "{err}");
    assert_eq!(h.made_audio.load(Ordering::SeqCst), 0);
}

#[test]
fn audio_error_at_start_exits_1_and_closes_rig() {
    let h = Harness::new();
    let io = Cap::default();
    *lock(&h.audio_error) = Some("cannot open sound input 'USB' at 48000 Hz: Invalid sample rate".into());
    assert_eq!(h.listen(Some(1.0), &io), EXIT_ERROR);
    assert!(io.err_text().contains("48000"));
    assert!(h.rig.closed());
}

// ---------------------------------------------------------------- listen
#[test]
fn listen_reports_level_and_saves_floor() {
    let h = Harness::new();
    let io = Cap::default();
    assert_eq!(h.listen(Some(15.0), &io), EXIT_OK, "{}", io.err_text());
    assert!(io.out_text().contains("dBFS"), "{}", io.out_text());
    let state: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(h.state()).unwrap()).unwrap();
    assert!(state["busy_floor_db"].as_f64().is_some_and(f64::is_finite));
    assert!(h.rig.ptt_log().iter().all(|(_, on)| !on)); // listen never keys (close() un-keys as a precaution)
    assert!(h.rig.ptt_times(true).is_empty());
    // the next run starts from the saved floor
    let io = Cap::default();
    assert_eq!(h.listen(Some(1.0), &io), EXIT_OK);
    assert!(io.out_text().contains("restored"), "{}", io.out_text());
}

#[test]
fn listen_without_a_floor_does_not_write_state() {
    let h = Harness::new();
    assert_eq!(h.listen(Some(1.0), &Cap::default()), EXIT_OK); // under the 2 s window: no floor yet
    assert!(!h.state().exists());
}

#[test]
fn listen_ctrl_c_exits_0() {
    let h = Harness::new();
    let n = AtomicUsize::new(0);
    h.set_hook(move |h| {
        if n.fetch_add(1, Ordering::SeqCst) + 1 == 30 {
            h.stop.fetch_add(1, Ordering::SeqCst);
        }
    });
    let io = Cap::default();
    assert_eq!(h.listen(None, &io), EXIT_OK);
    assert!(io.out_text().contains("Ctrl+C: stopping"), "{}", io.out_text());
}

#[test]
fn reseed_key_relearns_the_floor() {
    let h = Harness::new();
    *lock(&h.keys) = vec![None, None, Some('r')];
    let io = Cap::default();
    assert_eq!(h.listen(Some(1.0), &io), EXIT_OK);
    assert!(io.out_text().contains("relearning"), "{}", io.out_text());
}

#[test]
fn default_rx_dir_is_named_and_is_not_the_current_directory() {
    let h = Harness::new();
    let mut cfg = h.cfg();
    cfg.rx_dir = String::new();
    let d = hfstation::config::effective_rx_dir(&cfg);
    assert!(d.is_absolute() && d != std::env::current_dir().unwrap());
    let io = Cap::default();
    let opts = Opts { seconds: Some(1.0), ..Opts::default() };
    assert_eq!(h.run(cfg, Command::Listen, &opts, &io), EXIT_OK);
    assert!(io.out_text().contains(&d.display().to_string()), "{}", io.out_text());
}

#[test]
fn busy_warning_offers_reseed() {
    let text = describe_event(&StationEvent::BusyWarning { busy_for_s: 400.0 }).unwrap();
    assert!(text.contains("400") && text.contains('R'), "{text}");
}

#[test]
fn poll_interval_is_at_most_100_ms() {
    assert!(POLL_S > 0.0 && POLL_S <= 0.1);
}

// ---------------------------------------------------------------- connect (connected mode)
#[test]
fn connect_to_own_callsign_exits_1() {
    // the station refuses to call itself; nothing is transmitted
    let h = Harness::new();
    let io = Cap::default();
    let opts = Opts {
        image: Some(h.picture()),
        callsign: Some("ZL1AAA".into()),
        preset: SizePreset::Small,
        ..Opts::default()
    };
    assert_eq!(h.run(h.cfg(), Command::Connect, &opts, &io), EXIT_ERROR, "{}", io.err_text());
    assert!(io.err_text().contains("own callsign"), "{}", io.err_text());
    assert!(h.played().is_empty(), "a refused call keyed nothing");
}

#[test]
fn connect_requires_a_callsign_to_call() {
    let h = Harness::new();
    let io = Cap::default();
    let opts = Opts { image: Some(h.picture()), preset: SizePreset::Small, ..Opts::default() };
    assert_eq!(h.run(h.cfg(), Command::Connect, &opts, &io), EXIT_ERROR);
    assert!(io.err_text().contains("callsign to connect to"), "{}", io.err_text());
    assert!(h.played().is_empty());
}
