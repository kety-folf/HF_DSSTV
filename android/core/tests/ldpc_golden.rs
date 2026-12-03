mod common;
use common::load_fixture;
use hfcore::modem::ldpc::{LdpcCode, Rate};
use hfcore::modem::params::PROFILES;

fn run(name: &str, rate: Rate, k: usize) {
    let fx = load_fixture(name);
    let code = LdpcCode::get(rate);
    assert_eq!(code.k(), k);
    assert_eq!(code.n(), 672);
    assert_eq!(fx.meta["k"].as_u64().unwrap() as usize, k);
    let max_iter = fx.meta["max_iter"].as_u64().unwrap() as usize;

    let info = fx.u8s("info");
    let cws = fx.u8s("codewords");
    for i in 0..5 {
        let got = code.encode(&info[i * k..(i + 1) * k]);
        assert_eq!(got, cws[i * 672..(i + 1) * 672].to_vec(), "{name} encode {i}");
    }
    // A freshly built code behaves like the shared one.
    assert_eq!(LdpcCode::new(rate).encode(&info[..k]), cws[..672].to_vec());

    let llr = fx.f64s("llr");
    let dec = fx.u8s("decoded");
    let ok = fx.u8s("ok");
    let mut n_fail = 0;
    for i in 0..10 {
        let (bits, good) = code.decode(&llr[i * 672..(i + 1) * 672], max_iter);
        assert_eq!(good as u8, ok[i], "{name} ok flag {i}");
        assert_eq!(bits, dec[i * k..(i + 1) * k].to_vec(), "{name} decoded bits {i}");
        if !good {
            n_fail += 1;
        }
    }
    eprintln!("{name}: {n_fail} of 10 vectors fail to converge (as in Python)");
}

#[test]
fn ldpc_rate_1_2() {
    run("ldpc_1_2", Rate::R1_2, 336);
}

#[test]
fn ldpc_rate_3_4() {
    run("ldpc_3_4", Rate::R3_4, 504);
}

#[test]
fn profile_rates() {
    for p in PROFILES.iter() {
        let r = p.ldpc_rate();
        assert_eq!(LdpcCode::get(r).k(), p.info_bits_per_codeword());
    }
}

#[test]
fn encode_decode_roundtrip_default_iters() {
    let code = LdpcCode::get(Rate::R1_2);
    let info: Vec<u8> = (0..336).map(|i| ((i * 7 + 3) % 5 == 0) as u8).collect();
    let cw = code.encode(&info);
    let llr: Vec<f64> = cw.iter().map(|&b| if b == 0 { 4.0 } else { -4.0 }).collect();
    assert_eq!(code.decode(&llr, 50), (info, true));
}
