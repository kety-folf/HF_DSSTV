mod common;
use common::load_fixture;
use hfcore::audio::resample::{from_modem_rate, to_modem_rate, StreamingDecimator};

fn assert_close(name: &str, got: &[f64], want: &[f64]) {
    assert_eq!(got.len(), want.len(), "{name}: length");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!((g - w).abs() <= 1e-9, "{name}[{i}]: {g} vs {w}");
    }
}

#[test]
fn to_modem_matches_scipy() {
    let fx = load_fixture("resample");
    assert_close("to_modem", &to_modem_rate(&fx.f64s("to_modem_in"), 48000), &fx.f64s("to_modem_out"));
}

#[test]
fn from_modem_matches_scipy() {
    let fx = load_fixture("resample");
    assert_close("from_modem", &from_modem_rate(&fx.f64s("from_modem_in"), 48000), &fx.f64s("from_modem_out"));
}

#[test]
fn decimator_matches_whole_and_any_block_size() {
    let fx = load_fixture("resample");
    let x = fx.f64s("stream_in");
    assert_eq!(fx.meta["decimator_delay_samples"].as_u64().unwrap(), 20);
    assert_close("whole", &StreamingDecimator::new(48000).process(&x), &fx.f64s("stream_whole_out"));
    for blk in [4800usize, 1000, 7] {
        let mut d = StreamingDecimator::new(48000);
        let out: Vec<f64> = x.chunks(blk).flat_map(|c| d.process(c)).collect();
        assert_close(&format!("blk{blk}"), &out, &fx.f64s(&format!("stream_out_{blk}")));
    }
}

#[test]
fn decimator_block_split_is_bit_identical() {
    let fx = load_fixture("resample");
    let x = fx.f64s("stream_in");
    let whole = StreamingDecimator::new(48000).process(&x);
    for blk in [1usize, 5, 13, 999] {
        let mut d = StreamingDecimator::new(48000);
        let out: Vec<f64> = x.chunks(blk).flat_map(|c| d.process(c)).collect();
        assert_eq!(out, whole, "block {blk}");
    }
}