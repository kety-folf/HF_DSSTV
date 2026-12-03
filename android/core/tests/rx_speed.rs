mod common;
use hfcore::modem::frames::FrameReceiver;
use std::time::Instant;

fn wav(name: &str) -> Vec<f64> {
    let b = std::fs::read(common::data_dir().join(name)).unwrap();
    let mut i = 12;
    while i + 8 <= b.len() {
        let n = u32::from_le_bytes(b[i + 4..i + 8].try_into().unwrap()) as usize;
        if &b[i..i + 4] == b"data" {
            return b[i + 8..i + 8 + n].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32768.0).collect();
        }
        i += 8 + n + (n & 1);
    }
    panic!("no data chunk");
}

/// Real-time requirement: 60 s of STANDARD audio decodes in under 6 s (run with --release).
#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release")]
fn sixty_seconds_standard_in_under_six_seconds() {
    let x = wav("rx_good.wav");
    let n = 60 * 8000;
    assert!(x.len() >= n);
    let x = &x[..n];
    let t = Instant::now();
    let mut rx = FrameReceiver::new(1500.0);
    let mut frames = 0;
    for ch in x.chunks(8000) {
        frames += rx.feed(ch).len();
    }
    frames += rx.flush().len();
    let dt = t.elapsed().as_secs_f64();
    eprintln!("60 s of STANDARD audio: {frames} frames in {dt:.2} s");
    assert!(frames >= 10, "only {frames} frames");
    assert!(dt < 6.0, "took {dt:.2} s");
}
