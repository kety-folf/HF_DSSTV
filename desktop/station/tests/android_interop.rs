//! Desktop station <-> the Android `ArqDriver` (the same Rust code the phone runs), both directions,
//! over the channel simulator. Each over goes through `sim::simulate` and is laid on the receiving
//! end's audio timeline at the moment it starts, so both receivers hear a continuous stream, as a
//! radio does. This checks interop without a phone.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hfcore::modem::frames::FrameReceiver;
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::driver::{ArqDriver, DriverCommand, DriverConfig};
use hfcore::session::profile_select::Family;
use hfstation::arq::ArqFactory;
use hfstation::config::StationConfig;
use hfstation::engine::Station;
use hfstation::events::StationEvent;
use hfstation::picture::{compress_webp, load_image, prepare_image, SizePreset};
use hfstation::ports::{AudioPort, ManualClock, MemoryAudio, Rig, RigError};
use hfstation::segments::SegmentTable;
use hfstation::sim::{simulate, FS};
use image::{Rgb, RgbImage};

const CENTER: f64 = 1500.0;
const RATE: u32 = 8000;
const TICK_S: f64 = 0.1;
/// The callers' quality setting for the test picture.
const QUALITY: u8 = 60;
/// Background noise on both receivers, about -34 dBFS peak (a radio is never silent).
const NOISE_PEAK: f32 = 0.02;

/// A channel from `hfstation::sim` (`awgn` or one of the fading profiles) at this SNR.
#[derive(Clone, Copy)]
struct Channel {
    name: &'static str,
    snr_db: f64,
}

/// The station's audio port, shared so the harness can read what the station played.
struct Shared(Arc<Mutex<MemoryAudio>>);

impl AudioPort for Shared {
    fn read(&mut self) -> Vec<f32> {
        self.0.lock().unwrap().read()
    }
    fn play(&mut self, s: Vec<f32>) {
        self.0.lock().unwrap().play(s)
    }
    fn is_playing(&self) -> bool {
        self.0.lock().unwrap().is_playing()
    }
    fn stop(&mut self) {
        self.0.lock().unwrap().stop()
    }
}

/// No radio: PTT is a no-op (the simulated air does the carrying).
struct NullRig;

impl Rig for NullRig {
    fn name(&self) -> &str {
        "null"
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

/// Which end transmits (the one whose over is dropped).
#[derive(Clone, Copy, PartialEq)]
enum Tx {
    Station,
    Driver,
}

/// Events the harness schedules for later (an over's playback ending).
enum Later {
    /// The driver's over has finished playing.
    Played(u64),
}

/// One receiving end's audio: the overs laid on its timeline, and how far it has been read.
#[derive(Default)]
struct Line {
    samples: Vec<f32>,
    cursor: usize,
}

impl Line {
    /// Lays `y` onto the timeline from sample `at` (overs add up, as they do on the air).
    fn place(&mut self, at: usize, y: &[f32]) {
        let at = at.max(self.cursor);
        if self.samples.len() < at + y.len() {
            self.samples.resize(at + y.len(), 0.0);
        }
        for (i, v) in y.iter().enumerate() {
            self.samples[at + i] += v;
        }
    }

    /// The samples up to sample index `until`, consumed.
    fn take_to(&mut self, until: usize) -> Vec<f32> {
        let until = until.max(self.cursor);
        let mut out: Vec<f32> = self.samples.get(self.cursor..until).map(|s| s.to_vec()).unwrap_or_default();
        out.resize(until - self.cursor, 0.0);
        self.cursor = until;
        out
    }
}

struct Harness {
    clock: ManualClock,
    now: f64,
    station: Station,
    audio: Arc<Mutex<MemoryAudio>>,
    /// How many of the station's played overs have been carried to the driver already.
    seen: usize,
    drv: ArqDriver,
    rx: FrameReceiver,
    ch: Channel,
    seed: u64,
    noise_state: u64,
    /// The audio reaching each receiver.
    to_station: Line,
    to_driver: Line,
    later: Vec<(f64, Later)>,
    driver_cmds: Vec<DriverCommand>,
    station_events: Vec<StationEvent>,
    /// Overs each end has sent so far (1-based ordinals match `drop`).
    station_overs: usize,
    driver_overs: usize,
    /// The over to lose on the air: the `n`th over sent by end `tx`. It is played and reported
    /// played, but never reaches the other receiver.
    drop: Option<(Tx, usize)>,
    dropped: usize,
}

impl Harness {
    fn new(ch: Channel, drop: Option<(Tx, usize)>) -> Self {
        let clock = ManualClock::new(0.0);
        let audio = Arc::new(Mutex::new(MemoryAudio::new(clock.clone())));
        let cfg = StationConfig { callsign: "K1ABC".into(), auto_accept: true, ..StationConfig::default() };
        let factory = ArqFactory::for_station(&cfg);
        let station = Station::new(
            cfg,
            Box::new(Shared(audio.clone())),
            Box::new(NullRig),
            Box::new(clock.clone()),
            SegmentTable { segments: vec![], source: "interop".into(), verified: false },
            Box::new(factory),
            None,
        )
        .expect("station");
        let drv = ArqDriver::new(DriverConfig {
            my_call: "K2DEF".into(),
            auto_accept: true,
            cw_id: false,
            cw_wpm: 20,
            tx_level: 0.5,
            center_hz: CENTER,
            rate: RATE,
            arq: ArqConfig::default(),
        });
        Harness {
            clock,
            now: 0.0,
            station,
            audio,
            seen: 0,
            drv,
            rx: FrameReceiver::new(CENTER),
            ch,
            seed: 1,
            noise_state: 0x5DEE_CE66_D1CE_4E5B,
            to_station: Line::default(),
            to_driver: Line::default(),
            later: Vec::new(),
            driver_cmds: Vec::new(),
            station_events: Vec::new(),
            station_overs: 0,
            driver_overs: 0,
            drop,
            dropped: 0,
        }
    }

    /// True when the `n`th over of end `tx` is the one to lose; counts it.
    fn lose(&mut self, tx: Tx, n: usize) -> bool {
        let hit = self.drop == Some((tx, n));
        if hit {
            self.dropped += 1;
        }
        hit
    }

    fn sample_at(t: f64) -> usize {
        (t * FS as f64).round() as usize
    }

    /// An over as the receiving end hears it: through the channel.
    fn through_channel(&mut self, x: &[f32]) -> Vec<f32> {
        let y = simulate(x, self.ch.snr_db, self.ch.name, 0.0, 0.0, self.seed, 0.0).expect("channel");
        self.seed = self.seed.wrapping_add(1);
        y
    }

    /// Low-level noise for `n` samples: a deterministic LCG, so runs repeat exactly.
    fn noise(&mut self, n: usize) -> Vec<f32> {
        (0..n)
            .map(|_| {
                self.noise_state = self.noise_state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u = (self.noise_state >> 33) as f64 / (1u64 << 31) as f64;
                ((u * 2.0 - 1.0) as f32) * NOISE_PEAK
            })
            .collect()
    }

    fn tick(&mut self) {
        self.now += TICK_S;
        self.clock.advance(TICK_S);
        let now = self.now;

        // 1. The station; its new overs are heard by the driver from the moment they start.
        self.station.poll();
        self.station_events.extend(self.station.take_events());
        let fresh: Vec<(f64, Vec<f32>)> = self.audio.lock().unwrap().played[self.seen..].to_vec();
        self.seen += fresh.len();
        for (start, samples) in fresh {
            self.station_overs += 1;
            if self.lose(Tx::Station, self.station_overs) {
                continue;
            }
            let y = self.through_channel(&samples);
            self.to_driver.place(Self::sample_at(start), &y);
        }

        // 2. The driver; its overs are heard by the station from the moment they start.
        for cmd in self.drv.poll(now) {
            match cmd {
                DriverCommand::Play { over_id, pcm, rate, .. } => {
                    let x: Vec<f32> = pcm.iter().map(|&s| f32::from(s) / 32767.0).collect();
                    let dur = pcm.len() as f64 / f64::from(rate);
                    self.driver_overs += 1;
                    if !self.lose(Tx::Driver, self.driver_overs) {
                        let y = self.through_channel(&x);
                        self.to_station.place(Self::sample_at(now), &y);
                    }
                    self.later.push((now + dur, Later::Played(over_id)));
                }
                other => self.driver_cmds.push(other),
            }
        }

        // 3. Each receiver takes the audio up to now: the air plus background noise.
        let until_st = Self::sample_at(now);
        let st_block = self.to_station.take_to(until_st);
        let n = st_block.len();
        let st_block: Vec<f32> = st_block.iter().zip(self.noise(n)).map(|(a, b)| a + b).collect();
        self.audio.lock().unwrap().push(&st_block);

        let drv_block = self.to_driver.take_to(until_st);
        let n = drv_block.len();
        let noise = self.noise(n);
        let drv_block: Vec<f32> = drv_block.iter().zip(noise).map(|(a, b)| a + b).collect();
        let xs: Vec<f64> = drv_block.iter().map(|&v| f64::from(v)).collect();
        self.drv.on_rx_audio(&xs);
        let frames = self.rx.feed(&xs);
        self.drv.on_frames(&frames, now);

        // 4. Overs that finished playing are reported to the driver.
        while let Some(i) = self.later.iter().position(|(t, _)| *t <= now + 1e-9) {
            let (t, Later::Played(id)) = self.later.remove(i);
            self.drv.on_played(id, t);
        }
    }

    fn run_until(&mut self, limit: f64, mut done: impl FnMut(&Harness) -> bool) {
        while self.now < limit && !done(self) {
            self.tick();
        }
    }

    fn driver_received(&self) -> Option<Vec<u8>> {
        self.driver_cmds.iter().find_map(|c| match c {
            DriverCommand::Received { webp, .. } => Some(webp.clone()),
            _ => None,
        })
    }

    fn station_received(&self) -> Option<Vec<u8>> {
        self.station_events.iter().find_map(|e| match e {
            StationEvent::RxImage { from, webp, .. } if from == "K2DEF" => Some(webp.clone()),
            _ => None,
        })
    }
}

fn test_picture(dir: &Path) -> PathBuf {
    let p = dir.join("interop.png");
    let mut img = RgbImage::new(160, 120);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgb([(x * 255 / 159) as u8, (y * 255 / 119) as u8, ((x + y) % 256) as u8]);
    }
    img.save(&p).unwrap();
    p
}

/// The WebP the station sends for this picture (the same bytes `Station::connect` produces).
fn station_webp(path: &Path) -> Vec<u8> {
    compress_webp(&prepare_image(&load_image(path).unwrap(), SizePreset::Qvga), QUALITY)
}

/// Runs a station-called session; returns how many overs the drop removed (0 when none was asked).
fn station_calls_driver(ch: Channel, drop: Option<(Tx, usize)>) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let path = test_picture(dir.path());
    let mut h = Harness::new(ch, drop);
    h.station.connect("K2DEF", &path, SizePreset::Qvga, QUALITY, Family::B).expect("connect");
    h.run_until(900.0, |h| h.driver_received().is_some());
    let got = h.driver_received().expect("the Android driver received the picture");
    assert_eq!(got, station_webp(&path));
    h.dropped
}

/// Runs a driver-called session; returns how many overs the drop removed.
fn driver_calls_station(ch: Channel, drop: Option<(Tx, usize)>) -> usize {
    let dir = tempfile::tempdir().unwrap();
    let path = test_picture(dir.path());
    let webp = station_webp(&path);
    let mut h = Harness::new(ch, drop);
    let now = h.now;
    h.drv.connect("K1ABC", webp.clone(), 160, 120, Family::B, now).expect("connect");
    h.run_until(900.0, |h| h.station_received().is_some());
    let got = h.station_received().expect("the desktop station received the picture");
    assert_eq!(got, webp);
    h.dropped
}

const CLEAN: Channel = Channel { name: "awgn", snr_db: 25.0 };
const GOOD: Channel = Channel { name: "good", snr_db: 20.0 };
const MODERATE: Channel = Channel { name: "moderate", snr_db: 20.0 };

#[test]
fn station_caller_driver_callee_clean_channel() {
    assert_eq!(station_calls_driver(CLEAN, None), 0);
}

#[test]
fn driver_caller_station_callee_clean_channel() {
    assert_eq!(driver_calls_station(CLEAN, None), 0);
}

#[test]
fn station_caller_driver_callee_good_channel() {
    assert_eq!(station_calls_driver(GOOD, None), 0);
}

#[test]
fn driver_caller_station_callee_good_channel() {
    assert_eq!(driver_calls_station(GOOD, None), 0);
}

#[test]
fn station_caller_driver_callee_moderate_channel() {
    assert_eq!(station_calls_driver(MODERATE, None), 0);
}

#[test]
fn driver_caller_station_callee_moderate_channel() {
    assert_eq!(driver_calls_station(MODERATE, None), 0);
}

/// The callee's Accept is lost: the caller must retry the Accept round and still deliver.
#[test]
fn station_caller_lost_accept_is_recovered() {
    assert_eq!(station_calls_driver(GOOD, Some((Tx::Driver, 1))), 1, "the Accept over was dropped");
}

#[test]
fn driver_caller_lost_accept_is_recovered() {
    assert_eq!(driver_calls_station(GOOD, Some((Tx::Station, 1))), 1, "the Accept over was dropped");
}


