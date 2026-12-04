//! Two-station loopback over the channel simulator (port of tests/station/test_loopback.py, same
//! names): the broadcast cases, the connected (ARQ) cases, the CW ID cases, and the six-profile
//! x whole/strips matrix. Not ported here: test_cli_loopback and test_cli_loopback_failure_exit_code
//! (Python CLI, Task 10) and test_saved_overs_decode_with_plan1_rx (tests/cross_decode.rs, needs Python).
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hfcore::link::control::{ControlMessage, DisconnectReason, Disconnect};
use hfcore::modem::frames::FrameReceiver;
use hfcore::modem::params::{profile_by_name, FS, PROFILES};
use hfcore::session::common::control_frame;
use hfstation::actions::Transmit;
use hfstation::config::StationConfig;
use hfstation::engine::Station;
use hfstation::events::StationEvent;
use hfstation::loopback::{
    count_collisions, drop_hook, noise_sigma, read_wav_8k, run_loopback, run_loopback_with, station_rx,
    DropHook, LoopbackMode, LoopbackOptions, LoopbackResult, OverRecord,
};
use hfstation::picture::{compress_webp, encode_strips, load_image, prepare_image, SizePreset};
use hfstation::ports::{ManualClock, MemoryAudio, Rig, RigError};
use hfstation::segments::SegmentTable;
use hfstation::session::IgnoreConnects;
use hfstation::sim::simulate;
use image::{Rgb, RgbImage};
use rand_chacha::rand_core::SeedableRng;
use rand_chacha::ChaCha8Rng;
use rand_distr::{Distribution, Normal};

/// Python: the CONNECT picks ROBUST on this channel.
const ROBUST_7KB_SNR: f64 = 1.0;

// ---------------------------------------------------------------- helpers
fn gradient(w: u32, h: u32, sigma: f64, seed: u64) -> RgbImage {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let n = Normal::new(0.0, sigma).unwrap();
    let mut img = RgbImage::new(w, h);
    for (x, y, p) in img.enumerate_pixels_mut() {
        let base = [
            x as f64 * 255.0 / (w - 1) as f64,
            y as f64 * 255.0 / (h - 1) as f64,
            (x + y) as f64 * 255.0 / (w + h - 2) as f64,
        ];
        *p = Rgb(base.map(|b| (b + n.sample(&mut rng)).clamp(0.0, 255.0) as u8));
    }
    img
}

/// Photo-like 320x240 noisy gradient (sigma 10).
fn test_picture(dir: &Path) -> PathBuf {
    let p = dir.join("gradient.png");
    if !p.exists() {
        gradient(320, 240, 10.0, 1).save(&p).unwrap();
    }
    p
}

/// The same gradient with noise sigma 12: about 7.8 KB at q60.
fn big_picture(dir: &Path) -> PathBuf {
    let p = dir.join("gradient12.png");
    if !p.exists() {
        gradient(320, 240, 12.0, 1).save(&p).unwrap();
    }
    p
}

/// A tiny picture for the fast protocol tests.
fn small_picture(dir: &Path) -> PathBuf {
    let p = dir.join("small.png");
    if !p.exists() {
        gradient(160, 120, 0.0, 1).save(&p).unwrap();
    }
    p
}

fn webp_of(path: &Path, preset: SizePreset) -> Vec<u8> {
    compress_webp(&prepare_image(&load_image(path).unwrap(), preset), 60)
}

fn rx_images(ev: &[(f64, StationEvent)]) -> Vec<(&hfcore::picture::transfer::ImageHeader, &Vec<u8>)> {
    ev.iter()
        .filter_map(|(_, e)| match e {
            StationEvent::RxImage { header, webp, .. } => Some((header, webp)),
            _ => None,
        })
        .collect()
}

fn small() -> LoopbackOptions {
    LoopbackOptions { preset: SizePreset::Small, ..Default::default() }
}

/// Connected run options (the default mode is broadcast).
fn conn(preset: SizePreset) -> LoopbackOptions {
    LoopbackOptions { mode: LoopbackMode::Connect, preset, ..Default::default() }
}

fn run_small(img: &Path, snr: f64, channel: &str, pid: u8, strips: Option<u16>, seed: u64) -> LoopbackResult {
    run_loopback_with(img, "ZL1AAA", "ZL2BBB", snr, channel, 0.0, 0.0, seed, pid, strips, &small())
}

fn pid(name: &str) -> u8 {
    profile_by_name(name).unwrap().id
}

/// Whether `msgs` carries a control message of this kind ("connect", "accept", "ack", "over", "disconnect").
fn has(msgs: &[ControlMessage], kind: &str) -> bool {
    msgs.iter().any(|m| m.kind() == kind)
}

fn acked(msgs: &[ControlMessage]) -> bool {
    msgs.iter().any(|m| matches!(m, ControlMessage::Ack(a) if a.decoded))
}

/// A stateful drop hook (Python `DropFirst`): drops the first over of `call` whose messages match
/// `pred`. The returned list records the dropped over's index.
fn drop_first(call: &'static str, pred: fn(&[ControlMessage]) -> bool) -> (DropHook, Arc<Mutex<Vec<usize>>>) {
    let dropped = Arc::new(Mutex::new(Vec::new()));
    let d2 = dropped.clone();
    let hook = drop_hook(move |i, c, msgs| {
        let mut v = d2.lock().unwrap();
        if v.is_empty() && c == call && pred(msgs) {
            v.push(i);
            true
        } else {
            false
        }
    });
    (hook, dropped)
}

/// Every over the station keyed for has an on-interval covering it, every on-interval holds an
/// over, and the two stations never keyed at the same time (S3).
fn assert_ptt_matches_overs(r: &LoopbackResult) {
    let mut calls: Vec<String> = r.over_log.iter().map(|o| o.call.clone()).collect();
    calls.sort();
    calls.dedup();
    let mut ivs: Vec<(String, f64, f64)> = Vec::new();
    for call in &calls {
        let mut on: Option<f64> = None;
        for (c, t, keyed) in r.ptt_log.iter().filter(|(c, _, _)| c == call) {
            if *keyed {
                assert!(on.is_none(), "{c} keyed twice at {t:.2}");
                on = Some(*t);
            } else {
                let t0 = on.take().unwrap_or_else(|| panic!("{c} unkeyed at {t:.2} without keying"));
                ivs.push((c.clone(), t0, *t));
            }
        }
        assert!(on.is_none(), "{call} still keyed at the end");
    }
    for o in &r.over_log {
        assert!(
            ivs.iter().any(|(c, a, b)| c == &o.call && *a <= o.start_s + 1e-6 && o.start_s + o.duration_s <= *b + 1e-6),
            "over {} of {} at {:.2}s is not inside a keyed interval",
            o.index,
            o.call,
            o.start_s
        );
    }
    for (c, a, b) in &ivs {
        assert!(
            r.over_log
                .iter()
                .any(|o| &o.call == c && o.start_s >= *a - 1e-6 && o.start_s + o.duration_s <= *b + 1e-6),
            "{c} keyed {a:.2}..{b:.2}s with no over inside"
        );
    }
    for (i, (c1, a1, b1)) in ivs.iter().enumerate() {
        for (c2, a2, b2) in &ivs[i + 1..] {
            if c1 != c2 {
                assert!(b1 <= a2 || b2 <= a1, "{c1} and {c2} were keyed together");
            }
        }
    }
}

/// A rig that does nothing (for the frame-level test, which needs a Station but no radio).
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

// ---------------------------------------------------------------- test picture
#[test]
fn test_test_picture_is_about_5kb() {
    // Python pins 4000..5500 bytes for numpy's noise; this picture uses a different (seeded)
    // noise generator, so only the order of magnitude is meaningful.
    let d = tempfile::tempdir().unwrap();
    let n = webp_of(&test_picture(d.path()), SizePreset::Qvga).len();
    assert!((3000..=7500).contains(&n), "{n} bytes");
}

// ---------------------------------------------------------------- fast broadcast runs
#[test]
fn test_broadcast_small() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let overs = d.path().join("overs");
    let opts = LoopbackOptions { save_dir: Some(overs.clone()), ..small() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 10.0, "moderate", 0.0, 0.0, 0, pid("STANDARD"), Some(16), &opts);
    assert!(r.success, "{:?}", r.failure);
    assert_eq!(r.overs.len(), 1);
    assert_eq!(r.over_log[0].call, "ZL1AAA");
    let bands = encode_strips(&prepare_image(&load_image(&img).unwrap(), SizePreset::Small), 60, 16);
    let got = rx_images(&r.b_events);
    let mut idx: Vec<u8> =
        got.iter().filter(|(h, w)| **w == bands[h.strip_index as usize]).map(|(h, _)| h.strip_index).collect();
    idx.sort();
    idx.dedup();
    assert_eq!(idx, (0..bands.len() as u8).collect::<Vec<_>>());
    assert_eq!(r.collisions, 0);
    assert!(0.0 < r.airtime_s && r.airtime_s <= r.elapsed_s + 15.0);
    assert_eq!(r.profile.as_deref(), Some("STANDARD"));
    assert!(r.transfer_timeout_s.is_none());
    // the sender never decodes its own over
    assert!(rx_images(&r.a_events).is_empty());
}

#[test]
fn test_saved_over_wav_layout() {
    // the saved over is the audio as played (peak = tx_level) with 0.5 s of silence each side
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let opts = LoopbackOptions { save_dir: Some(d.path().join("overs")), ..small() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, pid("STANDARD"), Some(16), &opts);
    assert!(r.success, "{:?}", r.failure);
    assert_eq!(r.overs[0].file_name().unwrap().to_string_lossy(), "over_00_ZL1AAA.wav");
    let spec = hound::WavReader::open(&r.overs[0]).unwrap().spec();
    assert_eq!((spec.channels, spec.sample_rate, spec.bits_per_sample), (1, 8000, 16));
    let x = read_wav_8k(&r.overs[0]).unwrap();
    assert!((x.len() as f64 / FS as f64 - (r.over_log[0].duration_s + 1.0)).abs() < 0.01);
    let pad = (0.45 * FS as f64) as usize;
    assert!(x[..pad].iter().all(|v| v.abs() < 1e-3));
    assert!(x[x.len() - pad..].iter().all(|v| v.abs() < 1e-3));
    let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    assert!((0.4..0.6).contains(&peak), "{peak}");
}

#[test]
fn test_saved_overs_decode_with_a_fresh_station() {
    // the saved WAV, read back, gives every band to an independent listening station
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let opts = LoopbackOptions { save_dir: Some(d.path().join("overs")), ..small() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, pid("STANDARD"), Some(16), &opts);
    assert!(r.success, "{:?}", r.failure);
    let ev = station_rx(&read_wav_8k(&r.overs[0]).unwrap(), 5.0).unwrap();
    let bands = encode_strips(&prepare_image(&load_image(&img).unwrap(), SizePreset::Small), 60, 16);
    let mut got: Vec<(u8, Vec<u8>)> = ev
        .iter()
        .filter_map(|e| match e {
            StationEvent::RxImage { header, webp, .. } => Some((header.strip_index, webp.clone())),
            _ => None,
        })
        .collect();
    got.sort();
    assert_eq!(got, bands.into_iter().enumerate().map(|(i, b)| (i as u8, b)).collect::<Vec<_>>());
}

#[test]
fn test_loopback_is_deterministic() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let a = run_small(&img, 12.0, "moderate", pid("STANDARD"), Some(16), 3);
    let b = run_small(&img, 12.0, "moderate", pid("STANDARD"), Some(16), 3);
    assert!(a.success && b.success);
    assert_eq!(a.elapsed_s, b.elapsed_s);
    assert_eq!(a.airtime_s, b.airtime_s);
    assert_eq!(a.over_log, b.over_log);
    assert_eq!(rx_images(&a.b_events).len(), rx_images(&b.b_events).len());
    let bytes = |r: &LoopbackResult| rx_images(&r.b_events).iter().map(|(h, w)| (h.strip_index, (*w).clone())).collect::<Vec<_>>();
    assert_eq!(bytes(&a), bytes(&b));
}

#[test]
fn unknown_channel_and_missing_image_fail_cleanly() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let r = run_small(&img, 15.0, "no-such-channel", 1, Some(16), 0);
    assert!(!r.success && r.failure.unwrap().contains("unknown channel"));
    let r = run_loopback_with(
        &d.path().join("missing.png"), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 1, None, &small(),
    );
    assert!(!r.success && r.failure.is_some());
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 99, None, &small());
    assert!(!r.success && r.failure.is_some()); // unknown profile id
}

#[test]
fn a_hopeless_channel_reports_failure_not_success() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let r = run_small(&img, -15.0, "awgn", pid("FAST"), None, 0);
    assert!(!r.success);
    assert_eq!(r.failure.as_deref(), Some("the listener did not decode the picture"));
}

// ---------------------------------------------------------------- 5 KB picture runs
#[test]
fn test_broadcast_mode() {
    let d = tempfile::tempdir().unwrap();
    let r = run_loopback(&test_picture(d.path()), "ZL1AAA", "ZL2BBB", 10.0, "moderate", 0.0, 0.0, 0, pid("STANDARD"), Some(16));
    assert!(r.success, "{:?}", r.failure);
    assert_eq!(r.collisions, 0);
}

// ---------------------------------------------------------------- connected runs (fast)
#[test]
fn test_small_connected_transfer_end_to_end() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let opts = LoopbackOptions { save_dir: Some(d.path().join("overs")), ..conn(SizePreset::Small) };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, pid("STANDARD"), None, &opts);
    assert!(r.success && r.failure.is_none(), "{:?}", r.failure);
    let got = rx_images(&r.b_events);
    assert_eq!(got.len(), 1);
    assert_eq!(*got[0].1, webp_of(&img, SizePreset::Small));
    // CONNECT, ACCEPT, data burst, ACK(decoded), DISCONNECT at least
    assert!(r.overs.len() >= 5 && r.overs.iter().all(|p| p.exists()));
    assert_eq!(r.overs[0].file_name().unwrap().to_string_lossy(), "over_00_ZL1AAA.wav");
    assert_eq!(r.overs[1].file_name().unwrap().to_string_lossy(), "over_01_ZL2BBB.wav");
    assert_eq!(r.over_log[0].call, "ZL1AAA");
    assert!(has(&r.over_log[0].messages, "connect"));
    assert_eq!(r.over_log[1].call, "ZL2BBB");
    assert!(has(&r.over_log[1].messages, "accept"));
    assert!(r.over_log.iter().any(|o| o.call == "ZL1AAA" && has(&o.messages, "over")));
    assert!(r.over_log.iter().any(|o| o.call == "ZL1AAA" && has(&o.messages, "disconnect")));
    assert_eq!(r.collisions, 0);
    assert!(0.0 < r.airtime_s && r.airtime_s < r.elapsed_s);
    assert!(PROFILES.iter().any(|p| Some(p.name) == r.profile.as_deref()));
}

#[test]
fn test_saved_over_is_as_played_with_silence() {
    let d = tempfile::tempdir().unwrap();
    let img = small_picture(d.path());
    let opts = LoopbackOptions { save_dir: Some(d.path().join("overs")), ..conn(SizePreset::Small) };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, pid("STANDARD"), None, &opts);
    assert!(r.success, "{:?}", r.failure);
    let rec = &r.over_log[0];
    let x = read_wav_8k(&r.overs[0]).unwrap();
    assert!((x.len() as f64 / FS as f64 - (rec.duration_s + 1.0)).abs() < 0.01); // 0.5 s silence each side
    let pad = (0.45 * FS as f64) as usize;
    assert!(x[..pad].iter().all(|v| v.abs() < 1e-3));
    assert!(x[x.len() - pad..].iter().all(|v| v.abs() < 1e-3));
    let peak = x.iter().fold(0f32, |m, v| m.max(v.abs()));
    assert!((0.4..0.6).contains(&peak), "{peak}"); // as played: peak = tx_level 0.5
}

#[test]
fn test_drop_hook_sees_global_index_call_and_messages() {
    let d = tempfile::tempdir().unwrap();
    let seen: Arc<Mutex<Vec<(usize, String, Vec<ControlMessage>)>>> = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let hook = drop_hook(move |i, call, msgs| {
        s2.lock().unwrap().push((i, call.to_string(), msgs.to_vec()));
        false
    });
    let opts = LoopbackOptions { drop: Some(hook), ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(r.success);
    let seen = seen.lock().unwrap();
    let idx: Vec<usize> = seen.iter().map(|(i, _, _)| *i).collect();
    assert_eq!(idx, (0..seen.len()).collect::<Vec<_>>());
    assert_eq!(idx, r.over_log.iter().map(|o| o.index).collect::<Vec<_>>());
    assert_eq!(seen[0].1, "ZL1AAA");
    assert!(has(&seen[0].2, "connect"));
    assert_eq!(seen[1].1, "ZL2BBB");
    assert!(has(&seen[1].2, "accept"));
}

#[test]
fn test_lost_accept_retry() {
    // Review Focus 1
    let d = tempfile::tempdir().unwrap();
    let hook = drop_hook(|i, call, _| i == 1 && call == "ZL2BBB");
    let opts = LoopbackOptions { drop: Some(hook), ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(r.success, "{:?}", r.failure);
    assert!(r.over_log[1].dropped && has(&r.over_log[1].messages, "accept"));
    assert!(r.over_log.iter().filter(|o| has(&o.messages, "connect")).count() >= 2, "the CONNECT was repeated");
}

#[test]
fn test_lost_first_ack() {
    let d = tempfile::tempdir().unwrap();
    let (hook, dropped) = drop_first("ZL2BBB", |m| has(m, "ack"));
    let opts = LoopbackOptions { drop: Some(hook), ..conn(SizePreset::Qvga) };
    let r = run_loopback_with(&test_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(!dropped.lock().unwrap().is_empty() && r.success, "{:?}", r.failure);
}

#[test]
fn test_lost_final_ack_still_ends() {
    // Review Focus 2
    let d = tempfile::tempdir().unwrap();
    let (hook, dropped) = drop_first("ZL2BBB", acked);
    let opts = LoopbackOptions { drop: Some(hook), ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    let first = dropped.lock().unwrap().first().copied();
    assert!(first.is_some());
    assert!(r.success, "{:?}", r.failure); // receiver re-acks decoded on the poll burst
    assert!(r.elapsed_s < 6.0 * 60.0);
    // the sender polled after the lost ACK, and the receiver answered decoded again
    let after = r.over_log.iter().filter(|o| o.index > first.unwrap());
    assert!(after.into_iter().any(|o| o.call == "ZL2BBB" && acked(&o.messages)));
}

#[test]
fn test_lost_data_over() {
    // the sender's first data burst (with its Over) is lost entirely
    let d = tempfile::tempdir().unwrap();
    let (hook, dropped) = drop_first("ZL1AAA", |m| has(m, "over"));
    let opts = LoopbackOptions { drop: Some(hook), ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(!dropped.lock().unwrap().is_empty() && r.success, "{:?}", r.failure);
}

#[test]
fn test_no_callee_fails_cleanly() {
    let d = tempfile::tempdir().unwrap();
    let opts = LoopbackOptions { deaf_callee: true, ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL9ZZZ", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(!r.success);
    assert!(r.failure.as_deref().is_some_and(|f| f.contains("no answer")), "{:?}", r.failure);
    assert!(r.elapsed_s < 95.0, "{}", r.elapsed_s); // Ruling R8
    assert_eq!(r.over_log.iter().filter(|o| has(&o.messages, "connect")).count(), 6);
}

#[test]
fn test_ask_mode_accept() {
    let d = tempfile::tempdir().unwrap();
    let opts = LoopbackOptions { ask: true, ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(r.success, "{:?}", r.failure);
    assert!(r.b_events.iter().any(|(_, e)| matches!(e, StationEvent::IncomingConnect { .. })));
    assert!(r.b_events.iter().any(|(_, e)| matches!(e, StationEvent::SessionUpdate { state, .. } if state == "PENDING_USER")));
}

#[test]
fn declined_call_ends_both_sides() {
    let d = tempfile::tempdir().unwrap();
    let opts = LoopbackOptions { ask: true, decline: true, ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(!r.success, "a declined call is not a success");
    assert!(r.failure.is_some());
    assert!(r.elapsed_s < 300.0, "the run ended on its own: {:.1} s", r.elapsed_s);
    // both stations reached a terminal state
    let terminal = |ev: &[(f64, StationEvent)], role: &str| {
        ev.iter().any(|(_, e)| {
            matches!(e, StationEvent::SessionUpdate { role: r, state, .. }
                if r == role && (state == "DONE" || state == "FAILED"))
        })
    };
    assert!(terminal(&r.a_events, "sender"), "the caller's session did not end");
    assert!(terminal(&r.b_events, "receiver"), "the callee's session did not end");
}

// ---------------------------------------------------------------- 5 KB picture runs (connected)
#[test]
fn test_connected_transfer_good_channel() {
    // snr 20 (not 15): the CONNECT carries the operator's family, which moves the measured
    // connect SNR on this channel from 15.06 to 13.27 dB; 20 is well above the FAST threshold.
    let d = tempfile::tempdir().unwrap();
    let img = test_picture(d.path());
    let opts = LoopbackOptions { save_dir: Some(d.path().join("overs")), ..conn(SizePreset::Qvga) };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", 20.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(r.success && r.failure.is_none(), "{:?}", r.failure);
    assert!(r.elapsed_s <= 4.0 * 60.0, "{:.1} s", r.elapsed_s); // spec 13
    assert!(r.overs.len() >= 4 && r.overs.iter().all(|p| p.exists()));
    let got = rx_images(&r.b_events);
    assert_eq!(got.len(), 1);
    assert_eq!(*got[0].1, webp_of(&img, SizePreset::Qvga));
}

#[test]
fn test_moderate_channel_completes() {
    let d = tempfile::tempdir().unwrap();
    let r = run_loopback_with(&test_picture(d.path()), "ZL1AAA", "ZL2BBB", 12.0, "moderate", 0.0, 0.0, 0, 0, None, &conn(SizePreset::Qvga));
    assert!(r.success, "{:?}", r.failure);
}

#[test]
fn test_lost_final_ack_5kb() {
    let d = tempfile::tempdir().unwrap();
    let (hook, dropped) = drop_first("ZL2BBB", acked);
    let opts = LoopbackOptions { drop: Some(hook), ..conn(SizePreset::Qvga) };
    let r = run_loopback_with(&test_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(!dropped.lock().unwrap().is_empty() && r.success, "{:?}", r.failure);
    // 6 min was set for the 3.083 s frame; the bound scales to the 3.613 s dense frame (7.0 min)
    // by 3.613/3.083 (measured with the dense frame: 364.4 s).
    assert!(r.elapsed_s < 6.0 * 60.0 * 3.613 / 3.083, "{:.1} s", r.elapsed_s);
}

#[test]
fn test_moderate_seed9_robust_completes_with_margin() {
    // this seed's CONNECT reads low, so the callee picks ROBUST; at a fixed 600 s timeout it
    // finished only 4 s inside it
    let d = tempfile::tempdir().unwrap();
    let r = run_loopback_with(&test_picture(d.path()), "ZL1AAA", "ZL2BBB", 12.0, "moderate", 0.0, 0.0, 9, 0, None, &conn(SizePreset::Qvga));
    assert!(r.success, "{:?}", r.failure);
    // Python picks STANDARD on this seed (its numpy noise draw reads the CONNECT low, the callee
    // falls back to family A). The Rust harness draws ChaCha8 noise, so seed 9 is a different
    // realisation here and the callee may pick any family-B or family-A rung: the pinned invariant
    // is that the transfer completes inside its scaled timeout, not which rung the noise chose.
    assert!(r.profile.as_deref().is_some_and(|p| PROFILES.iter().any(|q| q.name == p)), "{:?}", r.profile);
    let timeout = r.transfer_timeout_s.expect("connected sender reports its timeout");
    assert!(timeout > 600.0, "{timeout}");
    assert!(r.elapsed_s < 0.75 * timeout, "{:.1} s of {timeout:.1}", r.elapsed_s);
}

#[test]
fn test_robust_7kb_not_cut_off_by_timeout() {
    let d = tempfile::tempdir().unwrap();
    let img = big_picture(d.path());
    let n = webp_of(&img, SizePreset::Qvga).len();
    assert!((7000..=8500).contains(&n), "{n} bytes");
    let opts = LoopbackOptions { max_s: 2400.0, ..conn(SizePreset::Qvga) };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", ROBUST_7KB_SNR, "awgn", 0.0, 0.0, 0, 0, None, &opts);
    assert!(r.success, "{:?}", r.failure);
    assert_eq!(r.profile.as_deref(), Some("ROBUST"));
    assert!(r.elapsed_s > 600.0, "{:.1} s", r.elapsed_s); // longer than the old fixed timeout allowed
    let timeout = r.transfer_timeout_s.expect("connected sender reports its timeout");
    assert!(r.elapsed_s < timeout, "{:.1} s of {timeout:.1}", r.elapsed_s);
}

// ---------------------------------------------------------------- CW ID (final review I1, I2)
#[test]
fn test_cw_id_on_both_stations_never_collides() {
    let d = tempfile::tempdir().unwrap();
    for seed in 1..=3 {
        let opts = LoopbackOptions { cw_id: true, ..conn(SizePreset::Small) };
        let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 20.0, "good", 0.0, 0.0, seed, 0, None, &opts);
        assert!(r.success, "{:?}", r.failure);
        assert_eq!(r.collisions, 0, "{:?}", r.over_log.iter().map(|o| (&o.call, o.start_s, o.duration_s)).collect::<Vec<_>>());
        // the callee decoded the caller's Disconnect (despite the CW after it) and answered with
        // its own CW-only ID once the caller's had ended
        let n = r.over_log.len();
        let (last, prev) = (&r.over_log[n - 1], &r.over_log[n - 2]);
        assert_eq!(last.call, "ZL2BBB");
        assert!(last.messages.is_empty());
        assert!(has(&prev.messages, "disconnect"));
        assert!(last.start_s >= prev.start_s + prev.duration_s);
    }
}

#[test]
fn test_frame_before_a_cw_id_decodes() {
    let clock = ManualClock::new(0.0);
    let cfg = StationConfig { callsign: "ZL1AAA".into(), cw_id: true, ..StationConfig::default() };
    let (tx_level, center) = (cfg.tx_level, cfg.center_hz);
    let mut st = Station::new(
        cfg,
        Box::new(MemoryAudio::new(clock.clone())),
        Box::new(NullRig),
        Box::new(clock.clone()),
        SegmentTable { segments: vec![], source: "test".into(), verified: false },
        Box::new(IgnoreConnects),
        None,
    )
    .unwrap();
    let msg = ControlMessage::Disconnect(Disconnect {
        from_call: "ZL1AAA".into(),
        to_call: "ZL2BBB".into(),
        session_id: 41,
        reason: DisconnectReason::Done,
    });
    let over = st
        .render_over(&Transmit { frames: vec![control_frame(&msg)], cw_id: true, needs_busy_check: false, tx_id: 1 })
        .unwrap();
    for snr in [20.0, 10.0] {
        let sigma = noise_sigma(snr, tx_level, center).unwrap();
        let noise = Normal::new(0.0, sigma).unwrap();
        let mut ok = 0;
        for seed in 0..20u64 {
            let y = simulate(&over, 300.0, "good", 0.0, 0.0, seed, 0.0).unwrap();
            let mut x: Vec<f64> = vec![0.0; 2 * FS as usize];
            x.extend(y.iter().map(|&v| v as f64));
            x.extend(std::iter::repeat(0.0).take(8 * FS as usize));
            let mut rng = ChaCha8Rng::seed_from_u64(seed);
            for v in x.iter_mut() {
                *v += noise.sample(&mut rng);
            }
            let mut rx = FrameReceiver::new(center);
            let mut got = Vec::new();
            for chunk in x.chunks(800) {
                got.extend(rx.feed(chunk));
            }
            if got.iter().any(|g| g.payloads.first().and_then(|p| p.as_ref()).is_some_and(|p| !p.is_empty())) {
                ok += 1;
            }
        }
        // with the old 0.25 s gap: 14/20 and 13/20
        assert_eq!(ok, 20, "snr {snr}: {ok}/20");
    }
}

#[test]
fn test_slow_caller_cw_id_never_collides() {
    // re-review R2: the caller sends its CW ID at 8 wpm, the callee at 20 wpm
    let d = tempfile::tempdir().unwrap();
    let hook_cfg: hfstation::loopback::CfgHook =
        Arc::new(|call: &str, cfg: &mut StationConfig| cfg.cw_wpm = if call == "ZL1AAA" { 8 } else { 20 });
    for seed in 1..=3 {
        let opts = LoopbackOptions { cw_id: true, station_cfg: Some(hook_cfg.clone()), ..conn(SizePreset::Small) };
        let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 20.0, "good", 0.0, 0.0, seed, 0, None, &opts);
        assert!(r.success, "{:?}", r.failure);
        assert_eq!(r.collisions, 0, "{:?}", r.over_log.iter().map(|o| (&o.call, o.start_s, o.duration_s)).collect::<Vec<_>>());
    }
}

// ---------------------------------------------------------------- new safety tests (S3, S5)
#[test]
fn connected_loopback_never_has_two_stations_keyed() {
    let d = tempfile::tempdir().unwrap();
    for (cw_id, seed) in [(false, 1u64), (true, 2u64)] {
        let opts = LoopbackOptions { cw_id, ..conn(SizePreset::Small) };
        let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, seed, 0, None, &opts);
        assert!(r.success, "{:?}", r.failure);
        assert_eq!(count_collisions(&r.over_log), 0);
        assert_eq!(r.collisions, 0);
        assert_ptt_matches_overs(&r);
    }
}

#[test]
fn ptt_is_off_between_every_over() {
    // the rig's PTT log: every key-down interval holds exactly the overs of its station, and
    // every over sits inside one (the same check as above, on the rig log, with a drop)
    let d = tempfile::tempdir().unwrap();
    let (hook, _dropped) = drop_first("ZL2BBB", |m| has(m, "ack"));
    let opts = LoopbackOptions { drop: Some(hook), ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(r.success, "{:?}", r.failure);
    assert!(!r.ptt_log.is_empty());
    assert_ptt_matches_overs(&r);
}

#[test]
fn every_over_is_addressed_to_the_peer() {
    // S5: each control message an over carries is addressed to the other station
    let d = tempfile::tempdir().unwrap();
    let opts = LoopbackOptions { cw_id: true, ..conn(SizePreset::Small) };
    let r = run_loopback_with(&small_picture(d.path()), "ZL1AAA", "ZL2BBB", 15.0, "good", 0.0, 0.0, 0, 0, None, &opts);
    assert!(r.success, "{:?}", r.failure);
    let peer = |o: &OverRecord| if o.call == "ZL1AAA" { "ZL2BBB" } else { "ZL1AAA" };
    let mut checked = 0;
    for o in &r.over_log {
        for m in &o.messages {
            assert_eq!(m.to_call(), peer(o), "over {} of {} carries a message to {}", o.index, o.call, m.to_call());
            checked += 1;
        }
    }
    assert!(checked > 0, "the run carried no control messages to check");
}

// ---------------------------------------------------------------- the six-profile matrix
/// A broadcast has no retransmission, so a strips run only completes if every band survives the
/// fading "good" channel first time. At 15 dB that holds for ROBUST, STANDARD, FAST and PSK8 but
/// not for HYPER (16QAM 3/4) and QAM32 (32QAM 3/4), which need roughly 20 dB or more on the
/// 1.5 Hz-spread path (docs/perf/dense_default.md; measured here over 4 seeds: HYPER and QAM32
/// lose 1-4 bands of 15 at 15 and 17 dB, and still lose one at 20 dB on 1 of 4 seeds). Their
/// strips cases therefore run at 25 dB; their whole-picture cases (one WebP spread over every
/// frame) pass at 15 dB. Python's receiver, fed the same condition through its own simulator,
/// loses bands too and Rust is within one band of it on every seed (HYPER 15/14/13/15 and QAM32
/// 12/14/15/12 of 15 bands, identical in both): tests/cross_decode.rs
/// `hyper_and_qam32_strips_at_15_db_python_loses_bands_too`.
fn matrix_case(name: &str, strips: Option<u16>) {
    let snr = if strips.is_some() && matches!(name, "HYPER" | "QAM32") { 25.0 } else { 15.0 };
    let d = tempfile::tempdir().unwrap();
    let img = test_picture(d.path());
    let t = std::time::Instant::now();
    // ROBUST strips need 1044 s of air
    let opts = LoopbackOptions { max_s: 1800.0, ..Default::default() };
    let r = run_loopback_with(&img, "ZL1AAA", "ZL2BBB", snr, "good", 0.0, 0.0, 0, pid(name), strips, &opts);
    eprintln!(
        "{name} strips={strips:?} snr={snr}: success={} airtime={:.1}s elapsed={:.1}s wall={:.1}s",
        r.success,
        r.airtime_s,
        r.elapsed_s,
        t.elapsed().as_secs_f64()
    );
    assert!(r.success, "{name} {strips:?}: {:?}", r.failure);
    assert_eq!(r.collisions, 0);
    if strips.is_none() {
        let got = rx_images(&r.b_events);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, &webp_of(&img, SizePreset::Qvga));
    }
}

macro_rules! matrix {
    ($($test:ident: $name:literal),* $(,)?) => {$(
        mod $test {
            use super::*;
            #[test]
            fn whole() { matrix_case($name, None); }
            #[test]
            fn strips() { matrix_case($name, Some(16)); }
        }
    )*};
}

matrix! {
    robust: "ROBUST",
    standard: "STANDARD",
    fast: "FAST",
    hyper: "HYPER",
    psk8: "PSK8",
    qam32: "QAM32",
}

#[test]
fn matrix_covers_every_profile() {
    assert_eq!(PROFILES.len(), 6);
}
