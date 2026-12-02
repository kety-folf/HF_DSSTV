mod common;
use common::load_fixture;
use hfcore::link::frame_header::FrameClass;
use hfcore::modem::frames;
use hfcore::modem::params::{FRAME_SAMPLES, PROFILES};

fn payloads(fx: &common::Fixture) -> Vec<Vec<u8>> {
    let shape = fx.shape("payloads");
    fx.u8s("payloads").chunks_exact(shape[1]).map(|c| c.to_vec()).collect()
}

#[test]
fn build_frame_matches_python() {
    for p in PROFILES.iter() {
        let fx = load_fixture(&format!("frame_{}", p.name));
        let pl = payloads(&fx);
        let center = fx.meta["center_hz"].as_f64().unwrap();
        assert_eq!(fx.meta["frame_class"].as_i64().unwrap(), 0);
        let bits = frames::frame_coded_bits(p, &pl).unwrap();
        assert_eq!(bits, fx.u8s("coded_bits"), "{} coded bits", p.name);
        let exp = fx.f64s("waveform");
        let got = frames::build_frame(p, FrameClass::Data, &pl, center).unwrap();
        assert_eq!(got.len(), FRAME_SAMPLES);
        assert_eq!(got.len(), exp.len());
        let worst = got.iter().zip(&exp).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(worst <= 1e-9, "{}: max abs diff {worst}", p.name);
        assert!((frames::frame_seconds(p) - FRAME_SAMPLES as f64 / 8000.0).abs() < 1e-12);
    }
}

#[test]
fn build_frame_rejects_bad_input() {
    let p = &PROFILES[1];
    let ok = vec![vec![0u8; p.info_bytes_per_codeword()]; p.codewords_per_frame];
    assert!(frames::build_frame(p, FrameClass::Data, &ok[..1], 1500.0).is_err());
    let mut bad = ok.clone();
    bad[0].pop();
    assert!(frames::build_frame(p, FrameClass::Data, &bad, 1500.0).is_err());
    assert!(frames::build_frame(p, FrameClass::Data, &ok, 100.0).is_err());
    for c in [1e30, -1e30, 1e20, f64::MAX, f64::INFINITY, f64::NAN, 0.0, -5.0, 4000.0] {
        assert!(frames::build_frame(p, FrameClass::Data, &ok, c).is_err(), "center {c}");
    }
    assert!(frames::build_frame(p, FrameClass::Data, &ok, 1500.0).is_ok());
}