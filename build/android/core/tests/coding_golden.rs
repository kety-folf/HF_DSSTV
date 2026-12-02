mod common;
use common::{load_fixture, load_json};
use hfcore::link::frame_header::{self, FrameClass};
use hfcore::modem::{frames, interleave, mapping};

fn close(a: f64, b: f64, what: &str) {
    let tol = 1e-9 * b.abs().max(1.0);
    assert!((a - b).abs() <= tol, "{what}: {a} vs {b}");
}

fn class_of(v: i64) -> FrameClass {
    match v {
        0 => FrameClass::Data,
        1 => FrameClass::Control,
        2 => FrameClass::Header,
        _ => panic!("class {v}"),
    }
}

#[test]
fn header_encode() {
    for pid in 0..6u8 {
        for c in 0..3i64 {
            let fx = load_fixture(&format!("header_{pid}_{c}"));
            let exp = fx.f64s("chips");
            let got = frame_header::encode(pid, class_of(c));
            assert_eq!(got, exp, "pid {pid} class {c}");
        }
    }
}

#[test]
fn header_decode() {
    let fx = load_fixture("header_decode");
    let soft = fx.f64s("soft");
    let valid = fx.u8s("valid");
    let pid = fx.i16s("profile_id");
    let fc = fx.i16s("frame_class");
    let conf = fx.f64s("confidence");
    assert_eq!(valid.len(), 20);
    for r in 0..20 {
        let got = frame_header::decode(&soft[r * 32..(r + 1) * 32]);
        if valid[r] == 1 {
            let (p, c, cf) = got.unwrap_or_else(|| panic!("row {r} should decode"));
            assert_eq!(p as i16, pid[r], "row {r}");
            assert_eq!(c as i16, fc[r], "row {r}");
            close(cf, conf[r], "confidence");
        } else {
            assert!(got.is_none(), "row {r} should be rejected");
        }
    }
}

#[test]
fn header_scramble_and_whitening() {
    let p = load_json("params");
    let s: Vec<f64> = p["HEADER_SCRAMBLE"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    assert_eq!(frame_header::HEADER_SCRAMBLE.to_vec(), s);
    let w: Vec<u8> = p["WHITENING_PRBS"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u8).collect();
    assert_eq!(w.len(), 3360);
    assert_eq!(frames::whitening_prbs(3360), w);
    assert_eq!(frames::whitening_prbs(10), w[..10].to_vec());
}

#[test]
fn mapping_all() {
    for bpc in 1..=5usize {
        let fx = load_fixture(&format!("mapping_{bpc}"));
        let cells = mapping::map_bits(&fx.u8s("bits"), bpc);
        let exp = fx.c128s("cells");
        assert_eq!(cells.len(), exp.len());
        for (i, (a, b)) in cells.iter().zip(&exp).enumerate() {
            close(a.re, b.re, &format!("bpc{bpc} cell{i} re"));
            close(a.im, b.im, &format!("bpc{bpc} cell{i} im"));
        }
        let noisy = fx.c128s("noisy_cells");
        let llr = mapping::demap_llr(&noisy, &[0.1], bpc);
        let exp = fx.f64s("llr");
        assert_eq!(llr.len(), exp.len());
        for (i, (a, b)) in llr.iter().zip(&exp).enumerate() {
            close(*a, *b, &format!("bpc{bpc} llr{i}"));
        }
        let var = fx.f64s("var_cells");
        let llr = mapping::demap_llr(&noisy, &var, bpc);
        let exp = fx.f64s("llr_per_cell_var");
        for (i, (a, b)) in llr.iter().zip(&exp).enumerate() {
            close(*a, *b, &format!("bpc{bpc} llr_pcv{i}"));
        }
    }
}

#[test]
fn interleave_all() {
    let fx = load_fixture("interleave");
    let input = fx.u8s("input");
    assert_eq!(interleave::interleave(&input), fx.u8s("interleaved"));
    assert_eq!(interleave::deinterleave(&input), fx.u8s("deinterleaved"));
    let l = fx.f64s("llr_input");
    assert_eq!(interleave::deinterleave(&l), fx.f64s("llr_deinterleaved"));
}
