mod common;
use common::{data_dir, load_json, to_hex};
use hfcore::modem::frames::{DecodedFrame, FrameReceiver};
use std::collections::HashSet;

pub fn read_wav(name: &str) -> Vec<f64> {
    let b = std::fs::read(data_dir().join(name)).unwrap();
    assert_eq!(&b[0..4], b"RIFF");
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if id == b"data" {
            return b[i + 8..i + 8 + n]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 as f64 / 32768.0)
                .collect();
        }
        i += 8 + n + (n & 1);
    }
    panic!("no data chunk");
}

fn decode(x: &[f64]) -> Vec<DecodedFrame> {
    let mut rx = FrameReceiver::new(1500.0);
    let mut out = Vec::new();
    for ch in x.chunks(8000) {
        out.extend(rx.feed(ch));
    }
    out.extend(rx.flush());
    out
}

fn all_ok(fr: &[DecodedFrame]) -> usize {
    fr.iter().filter(|f| f.payloads.iter().all(|p| p.is_some())).count()
}

fn py(case: &str) -> serde_json::Value {
    load_json(&format!("rx_{case}"))["rx"].clone()
}

#[test]
fn channel_cases_match_python() {
    for case in ["clean", "good", "moderate", "poor", "offset20", "ppm100"] {
        let x = read_wav(&format!("rx_{case}.wav"));
        let fr = decode(&x);
        let rx = py(case);
        let py_n = rx["frame_count"].as_u64().unwrap() as usize;
        let py_ok = rx["frames_all_payloads_ok"].as_u64().unwrap() as usize;
        let got: HashSet<String> = fr.iter().flat_map(|f| f.payloads.iter().flatten().map(|p| to_hex(p))).collect();
        let mut missing = 0;
        for f in rx["frames"].as_array().unwrap() {
            for p in f["payloads_hex"].as_array().unwrap() {
                if let Some(h) = p.as_str() {
                    if !got.contains(h) {
                        missing += 1;
                    }
                }
            }
        }
        eprintln!("{case}: rust frames {} (py {py_n}), all-ok {} (py {py_ok}), py payloads missing {missing}", fr.len(), all_ok(&fr));
        assert!(fr.len() >= py_n, "{case}: frame count {} < {py_n}", fr.len());
        assert!(all_ok(&fr) >= py_ok, "{case}: all-ok {} < {py_ok}", all_ok(&fr));
        assert_eq!(missing, 0, "{case}: payloads Python decoded are missing");
        // start samples and payloads of the common frames agree
        for pf in rx["frames"].as_array().unwrap() {
            let s = pf["start_sample"].as_i64().unwrap();
            let m = fr.iter().find(|f| (f.start_sample - s).abs() <= 2);
            if let Some(m) = m {
                for (i, p) in pf["payloads_hex"].as_array().unwrap().iter().enumerate() {
                    if let Some(h) = p.as_str() {
                        assert_eq!(m.payloads[i].as_ref().map(|b| to_hex(b)).as_deref(), Some(h), "{case} start {s}");
                    }
                }
            }
        }
    }
}

fn snr_of(tag: &str) -> f64 {
    let neg = tag.starts_with('m');
    let v: f64 = tag[1..].replace('p', ".").parse().unwrap();
    if neg {
        -v
    } else {
        v
    }
}

#[test]
fn awgn_sweeps_match_python() {
    let mut failures = Vec::new();
    for prof in ["ROBUST", "STANDARD", "FAST", "HYPER", "PSK8", "QAM32"] {
        let mut pts: Vec<(f64, String)> = std::fs::read_dir(data_dir())
            .unwrap()
            .filter_map(|e| {
                let n = e.unwrap().file_name().into_string().unwrap();
                let pre = format!("rx_awgn_{prof}_");
                n.strip_prefix(&pre).and_then(|r| r.strip_suffix(".wav")).map(|t| (snr_of(t), n[3..n.len() - 4].to_string()))
            })
            .collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(pts.len(), 5, "{prof}");
        let mut py_ok = Vec::new();
        let mut rs_ok = Vec::new();
        for (s, case) in &pts {
            let fr = decode(&read_wav(&format!("rx_{case}.wav")));
            let rx = py(case);
            py_ok.push(rx["frames_all_payloads_ok"].as_u64().unwrap() as usize);
            rs_ok.push(all_ok(&fr));
            eprintln!("{prof} {s:+.1} dB: rust all-ok {} (py {}), rust frames {} (py {})",
                rs_ok.last().unwrap(), py_ok.last().unwrap(), fr.len(), rx["frame_count"]);
        }
        for i in 1..pts.len() {
            if rs_ok[i] < py_ok[i - 1] {
                failures.push(format!("{prof} {:+.1}: rust {} < python at lower neighbour {}", pts[i].0, rs_ok[i], py_ok[i - 1]));
            }
        }
        // the top point: whatever Python decodes completely, Rust does too
        let top = pts.len() - 1;
        if rs_ok[top] < py_ok[top] {
            failures.push(format!("{prof} top: rust {} < python {}", rs_ok[top], py_ok[top]));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn garbage_input_does_not_panic() {
    let mut rx = FrameReceiver::new(1500.0);
    let mut s = 12345u64;
    let mut noise = |n: usize| -> Vec<f64> {
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((s >> 33) as f64 / (1u64 << 31) as f64 - 0.5) * 2.0
            })
            .collect()
    };
    for _ in 0..20 {
        let x = noise(8000);
        assert!(rx.feed(&x).is_empty());
    }
    let mut x = noise(8000);
    x[10] = f64::NAN;
    x[20] = f64::INFINITY;
    x[30] = f64::NEG_INFINITY;
    rx.feed(&x);
    rx.feed(&[]);
    rx.feed(&vec![1e300; 5000]);
    rx.feed(&vec![0.0; 100_000]);
    rx.flush();
    // frames cut at random points
    let wav = read_wav("rx_clean.wav");
    let mut rx = FrameReceiver::new(1500.0);
    rx.feed(&wav[..100_000]);
    rx.flush();
    for hz in [0.0, -5.0, 1e30, f64::NAN] {
        let mut rx = FrameReceiver::new(hz);
        rx.feed(&wav[..60_000]);
        rx.flush();
    }
}
