mod common;
use common::{load_fixture, Fixture};
use hfcore::link::frame_header::FrameClass;
use hfcore::modem::ofdm_rx::demodulate;
use hfcore::modem::sync::{self, Baseband, LP_DELAY};
use num_complex::Complex64;

const CASES: [&str; 13] = [
    "clean_STANDARD",
    "awgn_STANDARD",
    "moderate_HYPER",
    "clean_ROBUST",
    "clean_FAST",
    "clean_HYPER",
    "clean_PSK8",
    "clean_QAM32",
    "awgn_ROBUST",
    "awgn_PSK8",
    "clean_STANDARD_c1525",
    "awgn_STANDARD_c1525",
    "awgn_QAM32_c1525",
];
const METRIC_CASES: [&str; 5] =
    ["clean_STANDARD", "awgn_STANDARD", "moderate_HYPER", "clean_STANDARD_c1525", "awgn_STANDARD_c1525"];

fn baseband(fx: &Fixture) -> Vec<Complex64> {
    let mut x = fx.f64s("audio");
    x.extend(std::iter::repeat(0.0).take(LP_DELAY));
    Baseband::new(fx.meta["center_hz"].as_f64().unwrap()).process(&x)
}

/// Max abs error relative to the largest magnitude of the expected array.
fn close_f(got: &[f64], exp: &[f64], tol: f64, what: &str) {
    assert_eq!(got.len(), exp.len(), "{what} length");
    let scale = exp.iter().map(|v| v.abs()).fold(1e-300, f64::max);
    let worst = got.iter().zip(exp).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max) / scale;
    eprintln!("{what}: max rel err {worst:.2e}");
    assert!(worst <= tol, "{what}: max rel diff {worst}");
}

fn close_c(got: &[Complex64], exp: &[Complex64], tol: f64, what: &str) {
    assert_eq!(got.len(), exp.len(), "{what} length");
    let scale = exp.iter().map(|z| z.norm()).fold(1e-300, f64::max);
    let worst = got.iter().zip(exp).map(|(a, b)| (a - b).norm()).fold(0.0, f64::max) / scale;
    eprintln!("{what}: max rel err {worst:.2e}");
    assert!(worst <= tol, "{what}: max rel diff {worst}");
}
#[test]
fn baseband_matches_and_is_chunk_independent() {
    for name in METRIC_CASES {
        let fx = load_fixture(&format!("rx_{name}"));
        let y = baseband(&fx);
        close_c(&y, &fx.c128s("baseband"), 1e-9, &format!("{name} baseband"));
        // chunked processing gives the identical stream
        let mut x = fx.f64s("audio");
        x.extend(std::iter::repeat(0.0).take(LP_DELAY));
        let mut bb = Baseband::new(fx.meta["center_hz"].as_f64().unwrap());
        let mut got = Vec::new();
        for ch in x.chunks(777) {
            got.extend(bb.process(ch));
        }
        assert_eq!(got, y, "{name}: chunked baseband differs");
    }
}

#[test]
fn metrics_match_python() {
    for name in METRIC_CASES {
        let fx = load_fixture(&format!("rx_{name}"));
        let y = baseband(&fx);
        let i0 = fx.meta["search_i0"].as_i64().unwrap();
        let n = fx.meta["search_n"].as_u64().unwrap() as usize;
        let (m, p) = sync::sc_metric(&y, i0, n).unwrap();
        close_f(&m, &fx.f64s("sc_m"), 1e-9, &format!("{name} sc_metric"));
        close_c(&p, &fx.c128s("sc_p"), 1e-9, &format!("{name} sc P"));
        let (m, q) = sync::pilot_metric(&y, i0, n).unwrap();
        close_f(&m, &fx.f64s("pilot_m"), 1e-9, &format!("{name} pilot_metric"));
        close_c(&q, &fx.c128s("pilot_q"), 1e-9, &format!("{name} pilot Q"));
        let (sm, sq) = sync::smoothed(sync::pilot_metric, &y, i0, n).unwrap();
        close_f(&sm, &fx.f64s("pilot_sm"), 1e-9, &format!("{name} smoothed pilot"));
        close_c(&sq, &fx.c128s("pilot_sq"), 1e-9, &format!("{name} smoothed Q"));
        close_f(&sync::smooth_abs(&sq), &fx.f64s("smooth_abs_q"), 1e-9, &format!("{name} smooth_abs"));
        let (ssm, ssp) = sync::smoothed(sync::sc_metric, &y, i0, n).unwrap();
        close_f(&ssm, &fx.f64s("sc_sm"), 1e-9, &format!("{name} smoothed sc"));
        close_c(&ssp, &fx.c128s("sc_sp"), 1e-9, &format!("{name} smoothed P"));
        let (pm, pq) = sync::smoothed(sync::pilot_metric, &y, 5, 200).unwrap();
        close_f(&pm, &fx.f64s("pad_sm"), 1e-9, &format!("{name} zero-padded smoothed"));
        close_c(&pq, &fx.c128s("pad_sq"), 1e-9, &format!("{name} zero-padded Q"));

        let (top, lo, hi) = sync::flat_top_centre(&sm).unwrap();
        assert_eq!((lo as u64, hi as u64), (fx.meta["top_lo"].as_u64().unwrap(), fx.meta["top_hi"].as_u64().unwrap()));
        assert!((top - fx.meta["top_centre"].as_f64().unwrap()).abs() <= 1e-9, "{name} flat top {top}");
        let centre = i0 as f64 + top;
        let qa = sync::q_at(&y, centre).unwrap();
        let qe = fx.meta["q_at"].as_f64().unwrap();
        assert!((qa - qe).abs() <= 1e-9 * qe.abs().max(1.0), "{name} q_at {qa} vs {qe}");
        let (sca, pp) = sync::sc_at(&y, centre).unwrap();
        assert!((sca - fx.meta["sc_at"].as_f64().unwrap()).abs() <= 1e-9, "{name} sc_at");
        let pe = &fx.meta["sc_p"];
        let pe = Complex64::new(pe[0].as_f64().unwrap(), pe[1].as_f64().unwrap());
        assert!((pp - pe).norm() <= 1e-9 * pe.norm().max(1.0), "{name} sc_at P {pp} vs {pe}");

        let pv = fx.c128s("cfo_p");
        let (ev, od) = (fx.f64s("cfo_even"), fx.f64s("cfo_odd"));
        for (i, p) in pv.iter().enumerate() {
            assert!((sync::frac_cfo_hz(*p, 60) - ev[i]).abs() <= 1e-9, "cfo even {i}");
            assert!((sync::frac_cfo_hz(*p, 61) - od[i]).abs() <= 1e-9, "cfo odd {i}");
        }
    }
}

#[test]
fn demodulate_matches_python() {
    for name in CASES {
        let fx = load_fixture(&format!("rx_{name}"));
        let y = baseband(&fx);
        let i0 = fx.meta["search_i0"].as_i64().unwrap();
        let n = fx.meta["search_n"].as_u64().unwrap() as usize;
        let center_hz = fx.meta["center_hz"].as_f64().unwrap();
        let r0 = fx.meta["r0"].as_i64().unwrap();
        // the same chain the receiver uses: smoothed pilot metric -> flat-top centre -> SC correlation
        let (sm, _) = sync::smoothed(sync::pilot_metric, &y, i0, n).unwrap();
        let centre = i0 as f64 + sync::flat_top_centre(&sm).unwrap().0;
        assert!((centre - fx.meta["centre"].as_f64().unwrap()).abs() <= 1e-9, "{name} centre");
        let (_, p) = sync::sc_at(&y, centre).unwrap();
        let res = demodulate(&y, centre, p, center_hz, r0).unwrap_or_else(|| panic!("{name}: demodulate gave None"));
        assert_eq!(res.profile_id as i64, fx.meta["res_profile_id"].as_i64().unwrap(), "{name} profile");
        assert_eq!(res.class, FrameClass::from_u8(fx.meta["res_class"].as_u64().unwrap() as u8).unwrap(), "{name} class");
        let m = |k: &str| fx.meta[k].as_f64().unwrap();
        assert!((res.snr_db - m("snr")).abs() <= 1e-6, "{name} snr {} vs {}", res.snr_db, m("snr"));
        assert!((res.freq_offset_hz - m("cfo")).abs() <= 1e-6, "{name} cfo");
        assert!((res.start - m("start")).abs() <= 1e-6, "{name} start");
        assert!((res.coherence - m("coherence")).abs() <= 1e-9, "{name} coherence");
        assert!((res.drift_ppm - m("drift")).abs() <= 1e-6, "{name} drift");
        let exp = fx.f64s("llr");
        assert_eq!(res.llr.len(), exp.len(), "{name} llr length");
        let mut worst = 0.0f64;
        let mut sign_flips = 0;
        for (a, b) in res.llr.iter().zip(&exp) {
            worst = worst.max((a - b).abs() / b.abs().max(1.0));
            if (*a > 0.0) != (*b > 0.0) {
                sign_flips += 1;
            }
        }
        assert_eq!(sign_flips, 0, "{name}: hard decisions differ");
        assert!(worst <= 1e-6, "{name}: worst relative LLR error {worst}");
        close_c(&res.cells, &fx.c128s("cells"), 1e-6, &format!("{name} cells"));
    }
}

#[test]
fn noise_and_bad_input_give_none() {
    let fx = load_fixture("rx_noise");
    let y = baseband(&fx);
    let centre = fx.meta["centre"].as_f64().unwrap();
    let (_, p) = sync::sc_at(&y, centre).unwrap();
    let r0 = fx.meta["r0"].as_i64().unwrap();
    assert!(demodulate(&y, centre, p, 1500.0, r0).is_none());

    // receiver-supplied garbage must not panic
    let fx = load_fixture("rx_clean_STANDARD");
    let y = baseband(&fx);
    let centre = fx.meta["centre"].as_f64().unwrap();
    let (_, p) = sync::sc_at(&y, centre).unwrap();
    assert!(demodulate(&y, centre, p, 1500.0, -80).is_some());
    assert!(demodulate(&y[..2000], centre, p, 1500.0, -80).is_none(), "truncated input");
    assert!(demodulate(&y, -5.0, p, 1500.0, -80).is_none(), "negative centre");
    assert!(demodulate(&y, f64::NAN, p, 1500.0, -80).is_none(), "NaN centre");
    assert!(demodulate(&y, centre, Complex64::new(f64::NAN, 0.0), 1500.0, -80).is_none());
    assert!(demodulate(&y, centre, p, 0.0, -80).is_none(), "bad centre_hz");
    assert!(demodulate(&y, centre, p, 1e30, -80).is_none(), "bad centre_hz");
    assert!(demodulate(&[], centre, p, 1500.0, -80).is_none());
    assert!(sync::sc_at(&y[..100], centre).is_none());
    assert!(sync::q_at(&y[..100], centre).is_none());
}
