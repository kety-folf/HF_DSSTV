mod common;
use common::{data_dir, load_fixture};
use hfcore::api::{build_broadcast, estimate_airtime, events_to_json, ApiEvent, Receiver, MAX_AIRTIME_S};
use hfcore::modem::mapping::map_bits;
use hfcore::modem::params::FRAME_SECONDS;

fn read_wav_i16(name: &str) -> (Vec<i16>, u32) {
    let b = std::fs::read(data_dir().join(name)).unwrap();
    assert_eq!(&b[0..4], b"RIFF");
    let mut i = 12;
    let mut rate = 0;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if id == b"fmt " {
            rate = u32::from_le_bytes(b[i + 12..i + 16].try_into().unwrap());
        }
        if id == b"data" {
            let pcm = b[i + 8..i + 8 + n].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
            return (pcm, rate);
        }
        i += 8 + n + (n & 1);
    }
    panic!("no data chunk");
}

struct Whole {
    webp: Vec<u8>,
    w: u16,
    h: u16,
}

fn whole() -> Whole {
    let fx = load_fixture("plan_STANDARD");
    Whole {
        webp: fx.u8s("webp"),
        w: fx.meta["header"]["width"].as_u64().unwrap() as u16,
        h: fx.meta["header"]["height"].as_u64().unwrap() as u16,
    }
}

struct Strips {
    bands: Vec<Vec<u8>>,
    w: u16,
    rows: u8,
    height: u16,
}

fn strips() -> Strips {
    let fx = load_fixture("plan_strips_STANDARD");
    let n = fx.meta["bands"].as_u64().unwrap() as usize;
    let rows = fx.meta["rows"].as_u64().unwrap() as u8;
    Strips {
        bands: (0..n).map(|i| fx.u8s(&format!("band{i}_webp"))).collect(),
        w: fx.meta["band0"]["header"]["width"].as_u64().unwrap() as u16,
        rows,
        height: rows as u16 * n as u16,
    }
}

fn assert_within_1lsb(got: &[i16], want: &[i16], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    let mut worst = 0i32;
    let mut off = 0usize;
    for (g, w) in got.iter().zip(want) {
        let d = (*g as i32 - *w as i32).abs();
        if d != 0 {
            off += 1;
        }
        worst = worst.max(d);
    }
    eprintln!("{what}: {} samples, {off} differ, worst {worst} LSB", got.len());
    assert!(worst <= 1, "{what}: worst difference {worst} LSB");
}

#[test]
fn build_broadcast_whole_matches_tools_tx() {
    let w = whole();
    let got = build_broadcast(&[w.webp.clone()], "ZL1ABC", 1, w.w, w.h, 0, 25, 1500.0, 48000).unwrap();
    let (want, rate) = read_wav_i16("tx_whole_48k.wav");
    assert_eq!(rate, 48000);
    assert_within_1lsb(&got, &want, "whole");
}

#[test]
fn build_broadcast_strips_matches_tools_tx() {
    let s = strips();
    let got = build_broadcast(&s.bands, "ZL1ABC", 1, s.w, s.height, s.rows, 25, 1500.0, 48000).unwrap();
    let (want, rate) = read_wav_i16("tx_strips_48k.wav");
    assert_eq!(rate, 48000);
    assert_within_1lsb(&got, &want, "strips");
}

fn feed_blocks(rx: &mut Receiver, pcm: &[i16], block: usize) -> Vec<ApiEvent> {
    let mut ev = Vec::new();
    for ch in pcm.chunks(block) {
        ev.extend(rx.feed(ch));
    }
    ev.extend(rx.flush());
    ev
}

fn b64(s: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s).unwrap()
}

#[test]
fn receiver_decodes_whole_picture() {
    let w = whole();
    let (pcm, _) = read_wav_i16("tx_whole_48k.wav");
    let mut rx = Receiver::new(48000, 1500.0).unwrap();
    let ev = feed_blocks(&mut rx, &pcm, 4800);
    let done: Vec<_> = ev.iter().filter(|e| matches!(e, ApiEvent::Complete { .. })).collect();
    assert_eq!(done.len(), 1, "one complete event");
    match done[0] {
        ApiEvent::Complete { from, to, tid, base_tid, w: pw, h: ph, length, strip_count, webp_b64, profile_name, .. } => {
            assert_eq!(b64(webp_b64), w.webp);
            assert_eq!((from.as_str(), to.as_str()), ("ZL1ABC", "CQ"));
            assert_eq!(tid, base_tid);
            assert_eq!((*pw, *ph), (w.w, w.h));
            assert_eq!(*length as usize, w.webp.len());
            assert_eq!(*strip_count, 0);
            assert_eq!(profile_name, "STANDARD");
        }
        _ => unreachable!(),
    }
    assert!(ev.iter().any(|e| matches!(e, ApiEvent::Header { .. })));
    assert!(ev.iter().any(|e| matches!(e, ApiEvent::Progress { .. })));
}

#[test]
fn receiver_decodes_striped_picture() {
    let s = strips();
    let (pcm, _) = read_wav_i16("tx_strips_48k.wav");
    let mut rx = Receiver::new(48000, 1500.0).unwrap();
    let ev = feed_blocks(&mut rx, &pcm, 4800);
    let mut got: Vec<(u8, u8, u8, u8, u16, Vec<u8>)> = Vec::new();
    for e in &ev {
        if let ApiEvent::Complete { tid, base_tid, strip_index, strip_count, h, webp_b64, .. } = e {
            got.push((*strip_index, *strip_count, *tid, *base_tid, *h, b64(webp_b64)));
        }
    }
    got.sort_by_key(|g| g.0);
    assert_eq!(got.len(), s.bands.len());
    let base = got[0].3;
    for (i, g) in got.iter().enumerate() {
        assert_eq!(g.0 as usize, i);
        assert_eq!(g.1 as usize, s.bands.len());
        assert_eq!(g.3, base);
        assert_eq!(g.2, base.wrapping_add(i as u8));
        assert_eq!(g.4, s.rows as u16);
        assert_eq!(g.5, s.bands[i], "band {i}");
    }
}

#[test]
fn frame_events_have_cells_on_the_constellation() {
    let (pcm, _) = read_wav_i16("tx_whole_48k.wav");
    let mut rx = Receiver::new(48000, 1500.0).unwrap();
    let ev = feed_blocks(&mut rx, &pcm, 4800);
    // STANDARD = Gray QPSK
    let bits: Vec<u8> = (0..4u8).flat_map(|v| [(v >> 1) & 1, v & 1]).collect();
    let pts = map_bits(&bits, 2);
    let mut frames = 0;
    let (mut total, mut near) = (0usize, 0usize);
    for e in &ev {
        if let ApiEvent::Frame { cells, profile_name, ok, codewords, .. } = e {
            frames += 1;
            assert_eq!(profile_name, "STANDARD");
            assert_eq!(ok, codewords);
            assert!(!cells.is_empty() && cells.len() % 2 == 0 && cells.len() <= 512, "cells len {}", cells.len());
            for c in cells.chunks(2) {
                let d = pts.iter().map(|p| ((p.re - c[0]).powi(2) + (p.im - c[1]).powi(2)).sqrt()).fold(f64::MAX, f64::min);
                total += 1;
                if d < 0.25 {
                    near += 1;
                }
            }
        }
    }
    assert_eq!(frames, 28);
    eprintln!("cells within 0.25 of a QPSK point: {near}/{total}");
    assert!(near as f64 >= 0.99 * total as f64);
}

#[test]
fn events_serialise_to_the_json_contract() {
    let s = strips();
    let (pcm, _) = read_wav_i16("tx_strips_48k.wav");
    let mut rx = Receiver::new(48000, 1500.0).unwrap();
    let ev = feed_blocks(&mut rx, &pcm[..pcm.len() / 3], 4800);
    let json = events_to_json(&ev);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let arr = v.as_array().unwrap();
    assert!(!arr.is_empty());
    let mut kinds = std::collections::BTreeSet::new();
    for e in arr {
        let t = e["type"].as_str().unwrap();
        kinds.insert(t.to_string());
        match t {
            "header" => {
                for k in ["from", "to", "tid", "w", "h", "length", "strip_index", "strip_count", "profile", "profile_name"] {
                    assert!(!e[k].is_null(), "header.{k}");
                }
            }
            "progress" => {
                assert!(e["tid"].is_u64() && e["received"].is_u64() && e["k"].is_u64());
            }
            "frame" => {
                assert!(e["snr_db"].is_f64() && e["freq_offset_hz"].is_f64() && e["cells"].is_array());
            }
            "complete" => {
                assert!(e["webp_b64"].is_string() && e["strip_count"].as_u64().unwrap() == s.bands.len() as u64);
                assert!(e["base_tid"].is_u64() && e["strip_index"].is_u64());
            }
            other => panic!("unexpected event type {other}"),
        }
    }
    for k in ["header", "progress", "frame", "complete"] {
        assert!(kinds.contains(k), "no {k} event in {kinds:?}");
    }
    assert_eq!(events_to_json(&[]), "[]");
}

#[test]
fn kept_audio_is_bounded_when_no_driver_collects_it() {
    let mut rx = Receiver::new(8000, 1500.0).unwrap();
    rx.keep_for_driver();
    // a minute of audio that nobody takes: only the newest KEEP_AUDIO_MAX samples stay
    for i in 0..60 {
        let block: Vec<f64> = vec![i as f64 * 1e-3; 8000];
        rx.feed_modem_rate(&block);
    }
    let audio = rx.take_audio();
    assert_eq!(audio.len(), hfcore::api::KEEP_AUDIO_MAX);
    assert_eq!(audio[audio.len() - 1], 59.0 * 1e-3, "the newest audio is kept");
    assert!(rx.take_audio().is_empty(), "taken once");
}

#[test]
fn receiver_hands_frames_to_the_driver_once() {
    let webp: Vec<u8> = (0..400u32).map(|i| (i * 13 % 256) as u8).collect();
    let pcm = build_broadcast(&[webp], "ZL1ABC", 1, 8, 8, 0, 25, 1500.0, 48000).unwrap();
    let mut rx = Receiver::new(48000, 1500.0).unwrap();

    // off by default: nothing is kept
    feed_blocks(&mut rx, &pcm, 4800);
    assert!(rx.take_frames().is_empty());
    assert!(rx.take_audio().is_empty());

    rx.keep_for_driver();
    feed_blocks(&mut rx, &pcm, 4800);
    let frames = rx.take_frames();
    assert!(!frames.is_empty(), "the decoded frames are kept for the driver");
    assert!(rx.take_frames().is_empty(), "a second take gets nothing: handed over once");
    let audio = rx.take_audio();
    assert!(!audio.is_empty(), "the 8 kHz audio is kept alongside the frames");
    assert!(rx.take_audio().is_empty());
}

fn tone(freq: f64, amp: f64, rate: u32, secs: f64) -> Vec<i16> {
    (0..(rate as f64 * secs) as usize)
        .map(|i| (amp * 32768.0 * (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin()).round() as i16)
        .collect()
}

#[test]
fn spectrum_tone_peaks_in_the_right_bin() {
    let mut rx = Receiver::new(48000, 1500.0).unwrap();
    assert!(rx.take_spectrum().is_empty());
    let x = tone(1000.0, 0.1, 48000, 2.0); // -20 dBFS
    for ch in x.chunks(4800) {
        rx.feed(ch);
    }
    let s = rx.take_spectrum();
    assert!(!s.is_empty() && s.len() % 256 == 0);
    let rows = s.len() / 256;
    // 2 s = 16000 modem samples: (16000 - 2048) / 1024 + 1 = 14 rows (the decimator delay may cost one)
    assert!((12..=14).contains(&rows), "rows {rows}");
    let want = (-20.0 + 100.0) / 100.0 * 255.0;
    // skip the first rows (filter start-up)
    for r in 2..rows {
        let row = &s[r * 256..(r + 1) * 256];
        let (peak, &val) = row.iter().enumerate().max_by_key(|(_, v)| **v).unwrap();
        assert_eq!(peak, 64, "row {r}");
        assert!((val as f64 - want).abs() <= 10.0, "row {r}: {val} vs {want}");
    }
    assert!(rx.take_spectrum().is_empty(), "second call with no new audio");
}

#[test]
fn silence_and_extremes_never_panic() {
    let mut rx = Receiver::new(48000, 1500.0).unwrap();
    assert!(rx.feed(&[]).is_empty());
    assert!(rx.feed(&vec![0i16; 48000]).is_empty());
    let s = rx.take_spectrum();
    assert!(!s.is_empty() && s.iter().all(|&b| b == 0), "silence reads 0");
    let loud: Vec<i16> = (0..96000).map(|i| if i % 2 == 0 { i16::MAX } else { i16::MIN }).collect();
    rx.feed(&loud);
    rx.feed(&vec![i16::MIN; 5000]);
    let mut st = 7u64;
    let noise: Vec<i16> = (0..96000)
        .map(|_| {
            st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (st >> 48) as i16
        })
        .collect();
    assert!(rx.feed(&noise).iter().all(|e| !matches!(e, ApiEvent::Complete { .. })));
    rx.take_spectrum();
    rx.flush();
    // after a flush the receiver still works
    rx.feed(&[1, 2, 3]);
}

#[test]
fn bad_arguments_are_errors_not_panics() {
    for rate in [0u32, 1, 44100, 12345, 8001, 200_000, u32::MAX] {
        assert!(Receiver::new(rate, 1500.0).is_err(), "rate {rate}");
    }
    for hz in [f64::NAN, f64::INFINITY, -5.0, 0.0, 1e300, 4000.0] {
        assert!(Receiver::new(48000, hz).is_err(), "centre {hz}");
    }
    assert!(Receiver::new(8000, 1500.0).is_ok());
    assert!(Receiver::new(96000, 300.0).is_ok());

    let w = whole();
    let p = vec![w.webp.clone()];
    let ok = |call: &str, prof: u8, wd: u16, ht: u16, rows: u8, red: u8, hz: f64, rate: u32| {
        build_broadcast(&p, call, prof, wd, ht, rows, red, hz, rate)
    };
    assert!(ok("ZL1ABC", 1, w.w, w.h, 0, 25, 1500.0, 8000).is_ok());
    assert!(ok("", 1, w.w, w.h, 0, 25, 1500.0, 48000).is_err(), "empty call");
    assert!(ok("not a call!!", 1, w.w, w.h, 0, 25, 1500.0, 48000).is_err());
    assert!(ok("ZL1ABC", 9, w.w, w.h, 0, 25, 1500.0, 48000).is_err(), "profile");
    assert!(ok("ZL1ABC", 1, 0, w.h, 0, 25, 1500.0, 48000).is_err(), "width");
    assert!(ok("ZL1ABC", 1, w.w, 0, 0, 25, 1500.0, 48000).is_err(), "height");
    assert!(ok("ZL1ABC", 1, w.w, w.h, 0, 101, 1500.0, 48000).is_err(), "redundancy");
    assert!(ok("ZL1ABC", 1, w.w, w.h, 0, 25, f64::NAN, 48000).is_err(), "centre");
    assert!(ok("ZL1ABC", 1, w.w, w.h, 0, 25, 1500.0, 0).is_err(), "rate");
    assert!(ok("ZL1ABC", 1, w.w, w.h, 0, 25, 1500.0, 96000).is_err(), "rate");
    assert!(ok("ZL1ABC", 1, w.w, w.h, 16, 25, 1500.0, 48000).is_err(), "1 band for a taller picture");
    assert!(build_broadcast(&[], "ZL1ABC", 1, 1, 1, 0, 25, 1500.0, 48000).is_err());
    assert!(build_broadcast(&[vec![]], "ZL1ABC", 1, 1, 1, 0, 25, 1500.0, 48000).is_err(), "empty webp");
    assert!(build_broadcast(&[p[0].clone(), p[0].clone()], "ZL1ABC", 1, 1, 1, 0, 25, 1500.0, 48000).is_err());
    assert!(build_broadcast(&[vec![0u8; 300_000]], "ZL1ABC", 1, 1, 1, 0, 25, 1500.0, 48000).is_err(), "too big");
    let many: Vec<Vec<u8>> = (0..256).map(|_| vec![1u8; 10]).collect();
    assert!(build_broadcast(&many, "ZL1ABC", 1, 10, 256, 1, 25, 1500.0, 48000).is_err(), "256 strips");

    assert!(estimate_airtime(&[], 1, 25).is_err());
    assert!(estimate_airtime(&[0], 1, 25).is_err());
    assert!(estimate_airtime(&[100], 9, 25).is_err());
    assert!(estimate_airtime(&[100], 1, 101).is_err());
    assert!(estimate_airtime(&[1_000_000], 1, 25).is_err());
}

/// The app's Settings range (Settings.CENTER_RANGE, 300-2700 Hz) is all usable by the core.
#[test]
fn settings_centre_range_is_accepted() {
    let mut hz = 300.0;
    while hz <= 2700.0 {
        assert!(Receiver::new(8000, hz).is_ok(), "centre {hz}");
        assert!(Receiver::new(48000, hz).is_ok(), "centre {hz}");
        hz += 12.5;
    }
}

#[test]
fn over_the_airtime_cap_is_refused_before_building() {
    // ROBUST carries about 12 B/s: 30 KB at 25 % is far over 20 min.
    let big = vec![0x5Au8; 30_000];
    let a = estimate_airtime(&[big.len()], 0, 25).unwrap();
    assert!(a > MAX_AIRTIME_S, "{a}");
    let t0 = std::time::Instant::now();
    let e = build_broadcast(&[big.clone()], "ZL1ABC", 0, 320, 240, 0, 25, 1500.0, 48000).unwrap_err();
    assert!(e.contains("too long on air"), "{e}");
    assert!(e.contains("faster profile"), "{e}");
    assert!(t0.elapsed().as_millis() < 500, "refused without encoding: {:?}", t0.elapsed());
    // striped: the cap is on the whole picture (all bands together)
    let bands: Vec<Vec<u8>> = (0..15).map(|_| vec![0x5Au8; 2_000]).collect();
    assert!(estimate_airtime(&bands.iter().map(|b| b.len()).collect::<Vec<_>>(), 0, 25).unwrap() > MAX_AIRTIME_S);
    let e = build_broadcast(&bands, "ZL1ABC", 0, 320, 240, 16, 25, 1500.0, 48000).unwrap_err();
    assert!(e.contains("too long on air"), "{e}");
    // the same data on a fast profile is under the cap (estimate only; not built here)
    assert!(estimate_airtime(&[big.len()], 5, 0).unwrap() < MAX_AIRTIME_S);
}

#[test]
fn airtime_matches_the_plan() {
    let w = whole();
    let a = estimate_airtime(&[w.webp.len()], 1, 25).unwrap();
    assert!((a - 28.0 * FRAME_SECONDS).abs() < 1e-9, "{a}");
    let s = strips();
    let sizes: Vec<usize> = s.bands.iter().map(|b| b.len()).collect();
    let a = estimate_airtime(&sizes, 1, 25).unwrap();
    assert!((a - 23.0 * FRAME_SECONDS).abs() < 1e-9, "{a}");
}
