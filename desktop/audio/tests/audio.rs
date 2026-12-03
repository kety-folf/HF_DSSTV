//! hfaudio tests. Ported from `tests/audio/test_live.py` (same names where the Python test
//! translates; see the task-12 report for the ones that do not) plus the RateConverter tests
//! of the task brief.
//!
//! Only the `#[ignore]` tests named `hardware_*` touch a real sound device, and they only use
//! the Virtual Audio Cable named in [`VAC`], matched by exact name (never the default device):
//! `cargo test --release -p hfaudio -- --ignored hardware_ --nocapture --test-threads=1`.
use std::time::{Duration, Instant};

use hfaudio::testing::{fake_audio, start_with};
use hfaudio::{
    list_devices, match_device, AudioError, CpalAudio, DeviceInfo, Kind, RateConverter, OPEN_TIMEOUT,
    TEARDOWN,
};
use hfcore::audio::resample::StreamingDecimator;
use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames::{build_frame, FrameReceiver};
use hfcore::modem::params::profile_by_name;
use hfstation::config::DeviceSpec;
use hfstation::engine::scale_to_peak;
use hfstation::ports::AudioPort;

fn dev(name: &str, index: usize, inputs: u16, outputs: u16, rate: u32) -> DeviceInfo {
    DeviceInfo { index, name: name.into(), inputs, outputs, default_rate: rate }
}

fn devices() -> Vec<DeviceInfo> {
    vec![
        dev("Microsoft Sound Mapper - Input", 0, 2, 0, 44100),
        dev("Microphone (USB Audio CODEC )", 1, 2, 0, 48000),
        dev("Speakers (USB Audio CODEC )", 2, 0, 2, 48000),
        dev("Speakers (Realtek(R) Audio)", 3, 0, 2, 48000),
    ]
}

fn name(s: &str) -> DeviceSpec {
    DeviceSpec::Name(s.into())
}

// ---------------------------------------------------------------- devices
#[test]
fn test_match_device_by_substring_index_and_kind() {
    let d = devices();
    assert_eq!(match_device(None, &d, Kind::Input), Ok(None));
    assert_eq!(match_device(Some(&name("")), &d, Kind::Input), Ok(None)); // blank = default
    assert_eq!(match_device(Some(&name("usb audio")), &d, Kind::Input), Ok(Some(1)));
    assert_eq!(match_device(Some(&name("USB AUDIO")), &d, Kind::Output), Ok(Some(2)));
    assert_eq!(match_device(Some(&name("realtek")), &d, Kind::Output), Ok(Some(3)));
    // ruling R10: a bare index (Python's PortAudio index) is never resolved, even when a
    // device sits at that position with the right kind
    assert!(match_device(Some(&DeviceSpec::Index(1)), &d, Kind::Input).is_err());
    assert!(match_device(Some(&DeviceSpec::Index(3)), &d, Kind::Output).is_err());
    // output-only device
    let e = match_device(Some(&name("realtek")), &d, Kind::Input).unwrap_err();
    assert!(e.0.contains("no sound input"), "{e}");
    let e = match_device(Some(&name("nonesuch")), &d, Kind::Output).unwrap_err();
    assert!(e.0.contains("nonesuch"), "{e}");
    assert!(match_device(Some(&DeviceSpec::Index(2)), &d, Kind::Input).is_err());
    assert!(match_device(Some(&DeviceSpec::Index(99)), &d, Kind::Input).is_err());
}

#[test]
fn test_match_device_ambiguous_substring_is_an_error() {
    // ruling R12: "speakers" matches two outputs: name both, pick neither
    let d = devices();
    let e = match_device(Some(&name("speakers")), &d, Kind::Output).unwrap_err();
    assert_eq!(
        e.0,
        "sound output 'speakers' matches more than one device: 'Speakers (USB Audio CODEC )', \
         'Speakers (Realtek(R) Audio)'; choose one in Settings (see: devices)"
    );
    // MME-style truncated name still matches when only one device of that kind contains it
    let mme = vec![dev("Line 1 (Virtual Audio Cable)", 0, 0, 2, 48000), dev("Line 1 (Virtual Audio Cable)", 1, 2, 0, 48000)];
    assert_eq!(match_device(Some(&name("Line 1 (Virtual Audio")), &mme, Kind::Output), Ok(Some(0)));
    assert_eq!(match_device(Some(&name("Line 1 (Virtual Audio")), &mme, Kind::Input), Ok(Some(1)));
    // two devices with the same exact name and kind are ambiguous too
    let twins = vec![dev("USB Audio CODEC", 0, 2, 0, 48000), dev("USB Audio CODEC", 1, 2, 0, 48000)];
    assert!(match_device(Some(&name("usb audio codec")), &twins, Kind::Input).is_err());
}

#[test]
fn test_match_device_prefers_exact_name() {
    let devs = vec![dev("USB Audio CODEC 2", 0, 2, 0, 48000), dev("USB Audio CODEC", 1, 2, 0, 48000)];
    assert_eq!(match_device(Some(&name("usb audio codec")), &devs, Kind::Input), Ok(Some(1)));
}

#[test]
fn test_match_device_never_falls_back_to_default() {
    // A saved device that is gone must be an error, not "use the default" (the wrong output
    // can key a radio through VOX or a Digirig).
    let d = devices();
    for kind in [Kind::Input, Kind::Output] {
        assert!(match_device(Some(&name("Line 1 (Virtual Audio Cable)")), &d, kind).is_err());
        assert!(match_device(Some(&DeviceSpec::Index(7)), &d, kind).is_err());
    }
    assert!(match_device(Some(&name("anything")), &[], Kind::Output).is_err());
}

#[test]
fn test_match_device_errors_are_one_line() {
    let d = devices();
    let e = match_device(Some(&name("nonesuch")), &d, Kind::Output).unwrap_err();
    assert_eq!(e.0, "no sound output matching 'nonesuch' (see: devices)");
    let e = match_device(Some(&DeviceSpec::Index(3)), &d, Kind::Output).unwrap_err();
    assert_eq!(e.0, "sound output given as device index 3: choose the output device again in Settings (see: devices)");
    let e = match_device(Some(&DeviceSpec::Index(1)), &d, Kind::Input).unwrap_err();
    assert_eq!(e.0, "sound input given as device index 1: choose the input device again in Settings (see: devices)");
}

// ---------------------------------------------------------------- RateConverter
fn tone(rate: u32, hz: f64, secs: f64, amp: f64) -> Vec<f32> {
    let n = (rate as f64 * secs).round() as usize;
    (0..n).map(|i| (amp * (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin()) as f32).collect()
}

/// Frequency from the interpolated first and last rising zero crossings of the middle part.
fn measure_hz(y: &[f32], rate: u32) -> f64 {
    let skip = rate as usize / 10;
    let y = &y[skip..y.len() - skip];
    let mut crossings = Vec::new();
    for i in 1..y.len() {
        let (a, b) = (y[i - 1] as f64, y[i] as f64);
        if a < 0.0 && b >= 0.0 {
            crossings.push((i - 1) as f64 + a / (a - b));
        }
    }
    let (first, last) = (crossings[0], crossings[crossings.len() - 1]);
    (crossings.len() - 1) as f64 / ((last - first) / rate as f64)
}

fn run_blocks(c: &mut RateConverter, x: &[f32], block: usize) -> Vec<f32> {
    x.chunks(block).flat_map(|b| c.process(b)).collect()
}

#[test]
fn test_rate_converter_tone_stays_at_1khz() {
    for rate in [44100u32, 48000, 96000] {
        // device -> modem
        let x = tone(rate, 1000.0, 10.0, 0.5);
        let y = run_blocks(&mut RateConverter::to_modem(rate).unwrap(), &x, 441);
        let f = measure_hz(&y, 8000);
        assert!((f - 1000.0).abs() <= 1.0, "{rate} -> 8000: {f} Hz");
        // modem -> device
        let x = tone(8000, 1000.0, 10.0, 0.5);
        let y = run_blocks(&mut RateConverter::from_modem(rate).unwrap(), &x, 80);
        let f = measure_hz(&y, rate);
        assert!((f - 1000.0).abs() <= 1.0, "8000 -> {rate}: {f} Hz");
        // and the level survives (passband gain ~1)
        let peak = y[rate as usize..].iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!((peak - 0.5).abs() < 0.01, "8000 -> {rate}: peak {peak}");
    }
}

#[test]
fn test_rate_converter_length_ratio_exact_over_10s() {
    for rate in [44100u32, 48000, 96000] {
        let x = vec![0.1f32; rate as usize * 10];
        // irregular block sizes
        let mut c = RateConverter::to_modem(rate).unwrap();
        let mut n = 0;
        let mut i = 0;
        let mut b = 1;
        while i < x.len() {
            let e = (i + b).min(x.len());
            n += c.process(&x[i..e]).len();
            i = e;
            b = b * 7 % 1013 + 1;
        }
        assert_eq!(n, 80000, "{rate} -> 8000");
        let y = run_blocks(&mut RateConverter::from_modem(rate).unwrap(), &vec![0.1f32; 80000], 333);
        assert_eq!(y.len(), rate as usize * 10, "8000 -> {rate}");
    }
}

#[test]
fn test_rate_converter_one_sample_blocks_match_whole() {
    for rate in [44100u32, 48000, 96000] {
        let x = tone(rate, 1234.0, 0.5, 0.3);
        let whole = RateConverter::to_modem(rate).unwrap().process(&x);
        let ones = run_blocks(&mut RateConverter::to_modem(rate).unwrap(), &x, 1);
        assert_eq!(whole.len(), ones.len());
        assert!(whole.iter().zip(&ones).all(|(a, b)| (a - b).abs() < 1e-6), "{rate} down");
        let x = tone(8000, 1234.0, 0.5, 0.3);
        let whole = RateConverter::from_modem(rate).unwrap().process(&x);
        let ones = run_blocks(&mut RateConverter::from_modem(rate).unwrap(), &x, 1);
        assert_eq!(whole.len(), ones.len());
        assert!(whole.iter().zip(&ones).all(|(a, b)| (a - b).abs() < 1e-6), "{rate} up");
        assert!(RateConverter::from_modem(rate).unwrap().process(&[]).is_empty());
    }
}

#[test]
fn test_rate_converter_multiples_of_8k_use_streaming_decimator() {
    let x = tone(48000, 700.0, 1.0, 0.4);
    let y = run_blocks(&mut RateConverter::to_modem(48000).unwrap(), &x, 480);
    let xd: Vec<f64> = x.iter().map(|&v| v as f64).collect();
    let want = StreamingDecimator::new(48000).process(&xd);
    assert_eq!(y.len(), want.len());
    assert!(y.iter().zip(&want).all(|(a, b)| (*a as f64 - b).abs() < 1e-6));
}

#[test]
fn test_bad_rate_rejected() {
    assert!(RateConverter::to_modem(0).is_err());
    assert!(RateConverter::from_modem(0).is_err());
    // a rate whose exact ratio to 8 kHz needs an absurd filter is an error, not a hang
    assert!(RateConverter::to_modem(44101).is_err());
    assert_eq!(RateConverter::to_modem(8000).unwrap().process(&[0.25, -0.5]), vec![0.25, -0.5]);
}

fn frame_8k() -> (Vec<f32>, Vec<Vec<u8>>) {
    let prof = profile_by_name("STANDARD").unwrap();
    let pkts: Vec<Vec<u8>> = (0..prof.codewords_per_frame)
        .map(|c| (0..prof.info_bytes_per_codeword()).map(|i| (i * 31 + c * 7 + 3) as u8).collect())
        .collect();
    let x = build_frame(prof, FrameClass::Data, &pkts, 1500.0).unwrap();
    let mut y = vec![0f32; 4000];
    y.extend(scale_to_peak(&x, 0.5));
    y.extend(vec![0f32; 4000]);
    (y, pkts)
}

fn decode(y: &[f32]) -> Vec<Vec<Option<Vec<u8>>>> {
    let yd: Vec<f64> = y.iter().map(|&v| v as f64).collect();
    let mut rx = FrameReceiver::new(1500.0);
    let mut frames = rx.feed(&yd);
    frames.extend(rx.flush());
    frames.into_iter().map(|f| f.payloads).collect()
}

#[test]
fn test_frame_through_44k1_and_back_decodes() {
    let (x, pkts) = frame_8k();
    let up = run_blocks(&mut RateConverter::from_modem(44100).unwrap(), &x, 160);
    let down = run_blocks(&mut RateConverter::to_modem(44100).unwrap(), &up, 441);
    let frames = decode(&down);
    assert_eq!(frames.len(), 1);
    let want: Vec<Option<Vec<u8>>> = pkts.into_iter().map(Some).collect();
    assert_eq!(frames[0], want);
}

// ---------------------------------------------------------------- CpalAudio (fake device)
#[test]
fn test_read_decimates_callback_blocks_to_8k() {
    let (mut a, mut d) = fake_audio(48000, 1, 48000, 1, 60.0, 0.05);
    let x: Vec<f32> = (0..48000).map(|i| (((i * 7919) % 1000) as f32 / 1000.0 - 0.5) * 0.2).collect();
    let mut got = Vec::new();
    for (k, block) in x.chunks(480).enumerate() {
        d.capture(block);
        if k % 10 == 0 {
            got.extend(a.read()); // the poll thread reads at random moments
        }
    }
    got.extend(a.read());
    assert_eq!(got.len(), 8000);
    let xd: Vec<f64> = x.iter().map(|&v| v as f64).collect();
    let want = StreamingDecimator::new(48000).process(&xd);
    assert!(got.iter().zip(&want).all(|(a, b)| (*a as f64 - b).abs() < 1e-6));
}

#[test]
fn test_input_mixes_channels_to_mono() {
    let (mut a, mut d) = fake_audio(8000, 2, 8000, 2, 60.0, 0.0);
    d.capture(&[0.2, 0.4, -1.0, 0.0, 0.5, 0.5]);
    let y = a.read();
    assert_eq!(y.len(), 3);
    assert!(y.iter().zip([0.3f32, -0.5, 0.5]).all(|(a, b)| (a - b).abs() < 1e-7), "{y:?}");
}

#[test]
fn test_input_overrun_drops_newest_and_logs() {
    // 0.1 s ring at 48 kHz = 4800 samples. The lock-free ring cannot drop its oldest samples
    // from the callback side (Python's lock-protected ring does), so the newest are dropped.
    let (mut a, mut d) = fake_audio(48000, 1, 48000, 1, 0.1, 0.05);
    for _ in 0..20 {
        d.capture(&[0.0; 480]);
    }
    let y = a.read();
    assert_eq!(y.len(), 800);
    assert_eq!(a.input_overruns(), 1);
    a.read();
    assert_eq!(a.input_overruns(), 1);
}

#[test]
fn test_play_resamples_and_does_not_block() {
    let (mut a, mut d) = fake_audio(48000, 1, 48000, 1, 60.0, 0.05);
    let x: Vec<f32> = tone(8000, 1500.0, 0.1, 0.5);
    assert!(!a.is_playing());
    a.play(x.clone()); // returns at once: nothing is written until the stream asks
    assert!(a.is_playing());
    let expected = RateConverter::from_modem(48000).unwrap().process_whole(&x);
    assert_eq!(expected.len(), 4800);
    let mut got = Vec::new();
    for _ in 0..expected.len() / 480 + 2 {
        got.extend(d.render(480));
    }
    assert!(got[..expected.len()].iter().zip(&expected).all(|(a, b)| (a - b).abs() < 1e-6));
    assert!(got[expected.len()..].iter().all(|v| *v == 0.0));
    // the last block is still in the device buffer for the stream latency
    assert!(a.is_playing());
    d.advance(0.061);
    assert!(!a.is_playing());
    assert!(d.render(480).iter().all(|v| *v == 0.0)); // silence when idle
}

#[test]
fn test_play_fills_every_output_channel() {
    let (mut a, mut d) = fake_audio(8000, 1, 8000, 2, 60.0, 0.0);
    a.play(vec![0.25, -0.25]);
    assert_eq!(d.render_interleaved(3), vec![0.25, 0.25, -0.25, -0.25, 0.0, 0.0]);
}

#[test]
fn test_stop_ends_playback_at_once() {
    let (mut a, mut d) = fake_audio(48000, 1, 48000, 1, 60.0, 0.05);
    a.play(vec![0.1; 8000]);
    d.render(480);
    a.stop();
    assert!(!a.is_playing());
    assert!(d.render(480).iter().all(|v| *v == 0.0));
    // a new over after stop plays in full
    a.play(vec![0.1; 80]);
    assert!(a.is_playing());
    assert!(d.render(480).iter().any(|v| *v != 0.0));
}

#[test]
fn test_play_clips_to_full_scale() {
    let (mut a, mut d) = fake_audio(48000, 1, 48000, 1, 60.0, 0.05);
    a.play(vec![3.0; 80]);
    assert!(d.render(480).iter().all(|v| v.abs() <= 1.0));
}

#[test]
fn test_play_longer_than_the_ring_is_fed_by_read() {
    // 0.1 s output ring; a 0.5 s over is topped up from read() as the device drains it.
    let (mut a, mut d) = fake_audio(8000, 1, 8000, 1, 0.1, 0.0);
    let x: Vec<f32> = (0..4000).map(|i| (i % 100) as f32 / 1000.0 + 0.01).collect();
    a.play(x.clone());
    let mut got = Vec::new();
    while got.len() < 4000 {
        got.extend(d.render(80));
        a.read();
        assert!(a.is_playing() || got.len() >= 4000);
    }
    assert_eq!(got, x);
}

#[test]
fn test_close_stops_playback() {
    let (mut a, mut d) = fake_audio(48000, 1, 48000, 1, 60.0, 0.05);
    a.play(vec![0.1; 8000]);
    a.close();
    assert!(!a.is_playing());
    assert!(d.render(480).iter().all(|v| *v == 0.0));
    a.close(); // idempotent
}

#[test]
fn test_stream_error_degrades_without_panic() {
    let (mut a, mut d) = fake_audio(48000, 1, 48000, 1, 60.0, 0.05);
    d.capture(&[0.1; 480]);
    a.play(vec![0.1; 800]);
    d.fail("device unplugged");
    assert!(a.error().unwrap().contains("device unplugged"));
    assert!(a.read().is_empty());
    assert!(!a.is_playing());
    a.play(vec![0.1; 800]);
    assert!(!a.is_playing());
    a.stop();
}

// ---------------------------------------------------------------- bounded teardown
#[test]
fn test_close_returns_within_bound_when_portaudio_hangs() {
    // the audio thread's stream teardown (cpal's Stream::drop) never returns
    let bound = Duration::from_millis(300);
    let mut a = start_with(|| Ok(Hang), Duration::from_secs(2), bound).unwrap();
    let t0 = Instant::now();
    a.close();
    assert!(t0.elapsed() < bound * 2 + Duration::from_millis(500));
    assert!(!a.is_playing());
    a.close(); // a second close returns at once too
    assert!(t0.elapsed() < bound * 2 + Duration::from_millis(600));
}

struct Hang;
impl Drop for Hang {
    fn drop(&mut self) {
        loop {
            std::thread::park(); // blocks forever, like a stuck driver
        }
    }
}

#[test]
fn test_stream_start_that_hangs_is_an_audio_error_within_bound() {
    let bound = Duration::from_millis(300);
    let t0 = Instant::now();
    let r = start_with(
        || -> Result<(), AudioError> {
            loop {
                std::thread::park();
            }
        },
        bound,
        bound,
    );
    let e = r.err().expect("must fail");
    assert!(e.0.contains("did not start"), "{e}");
    assert!(t0.elapsed() < bound * 3 + Duration::from_millis(500));
}

#[test]
fn test_open_error_from_the_audio_thread_is_returned() {
    let r = start_with(|| -> Result<(), AudioError> { Err(AudioError("cannot open x".into())) }, OPEN_TIMEOUT, TEARDOWN);
    assert_eq!(r.err(), Some(AudioError("cannot open x".into())));
}

#[test]
fn test_default_teardown_bound_is_about_two_seconds() {
    assert!(TEARDOWN >= Duration::from_secs(1) && TEARDOWN <= Duration::from_secs(3));
}

#[test]
fn test_cpal_audio_is_send() {
    fn send<T: Send>() {}
    send::<CpalAudio>();
}

// ---------------------------------------------------------------- real hardware (VAC only)
/// The only device a test may open: Virtual Audio Cable's line, matched by exact name for
/// both directions (it appears once as a capture and once as a render endpoint).
const VAC: &str = "Line 1 (Virtual Audio Cable)";

fn vac_index(devs: &[DeviceInfo], kind: Kind) -> usize {
    let hits: Vec<&DeviceInfo> = devs
        .iter()
        .filter(|d| d.name == VAC && if kind == Kind::Input { d.inputs > 0 } else { d.outputs > 0 })
        .collect();
    assert!(!hits.is_empty(), "no {kind:?} device named exactly {VAC:?}; devices: {devs:#?}");
    hits[0].index
}

#[test]
#[ignore]
fn hardware_list_devices() {
    let devs = list_devices();
    for d in &devs {
        println!("{:3} in {} out {} {:6} Hz  {}", d.index, d.inputs, d.outputs, d.default_rate, d.name);
    }
    assert!(!devs.is_empty());
    for (i, d) in devs.iter().enumerate() {
        assert_eq!(d.index, i);
    }
}

#[test]
#[ignore]
fn hardware_open_unknown_device_fails() {
    // never opens anything: the spec is not found, so open() must fail before any stream
    let e = CpalAudio::open(Some(&name("hfaudio-no-such-device")), Some(&name("hfaudio-no-such-device")));
    let e = e.err().expect("must fail");
    assert!(e.0.contains("hfaudio-no-such-device"), "{e}");
}

#[test]
#[ignore]
fn hardware_loopback_vac() {
    let devs = list_devices();
    // both VAC endpoints must exist under exactly this name before anything is opened
    vac_index(&devs, Kind::Input);
    vac_index(&devs, Kind::Output);
    // the exact name is unique per kind, so open() resolves it (never the default)
    let mut a = CpalAudio::open(Some(&name(VAC)), Some(&name(VAC))).expect("open VAC");
    let info = a.info().clone();
    println!("opened {info:?}");
    assert_eq!((info.input_name.as_str(), info.output_name.as_str()), (VAC, VAC));
    let (x, pkts) = frame_8k();
    std::thread::sleep(Duration::from_millis(300));
    a.read();
    a.play(x.clone());
    let mut y = Vec::new();
    let t0 = Instant::now();
    while a.is_playing() && t0.elapsed() < Duration::from_secs_f64(x.len() as f64 / 8000.0 + 5.0) {
        std::thread::sleep(Duration::from_millis(20));
        y.extend(a.read());
    }
    std::thread::sleep(Duration::from_millis(1000));
    y.extend(a.read());
    println!(
        "played {:.2} s, recorded {:.2} s, error {:?}, overruns {}",
        x.len() as f64 / 8000.0,
        y.len() as f64 / 8000.0,
        a.error(),
        a.input_overruns()
    );
    a.close();
    let frames = decode(&y);
    println!("decoded {} frame(s)", frames.len());
    assert_eq!(frames.len(), 1);
    let want: Vec<Option<Vec<u8>>> = pkts.into_iter().map(Some).collect();
    assert_eq!(frames[0], want);
}
