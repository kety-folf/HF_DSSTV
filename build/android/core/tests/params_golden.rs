mod common;
use common::load_json;
use hfcore::modem::params::*;

fn f64s(v: &serde_json::Value) -> Vec<f64> {
    v.as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}

#[test]
fn constants() {
    let p = load_json("params");
    assert_eq!(FS as u64, p["FS"].as_u64().unwrap());
    assert_eq!(NFFT as u64, p["NFFT"].as_u64().unwrap());
    assert_eq!(NCP as u64, p["NCP"].as_u64().unwrap());
    assert_eq!(NSYM as u64, p["NSYM"].as_u64().unwrap());
    assert_eq!(RAMP as u64, p["RAMP"].as_u64().unwrap());
    assert_eq!(NCARRIERS as u64, p["NCARRIERS"].as_u64().unwrap());
    assert_eq!(CARRIER_SPACING_HZ, p["CARRIER_SPACING_HZ"].as_f64().unwrap());
    assert_eq!(DEFAULT_CENTER_HZ, p["DEFAULT_CENTER_HZ"].as_f64().unwrap());
    assert_eq!(DATA_SYMBOLS as u64, p["DATA_SYMBOLS"].as_u64().unwrap());
    assert_eq!(LDPC_N as u64, p["LDPC_N"].as_u64().unwrap());
    assert_eq!(HEADER_CELLS as u64, p["HEADER_CELLS"].as_u64().unwrap());
    assert_eq!(PILOT_SPACING as u64, p["PILOT_SPACING"].as_u64().unwrap());
    assert_eq!(FRAME_SYMBOLS as u64, p["FRAME_SYMBOLS"].as_u64().unwrap());
    assert_eq!(FRAME_SAMPLES as u64, p["FRAME_SAMPLES"].as_u64().unwrap());
    assert_eq!(FRAME_SECONDS, p["FRAME_SECONDS"].as_f64().unwrap());
}

#[test]
fn sequences_and_gains() {
    let p = load_json("params");
    assert_eq!(CARRIER_GAINS.to_vec(), f64s(&p["CARRIER_GAINS"]));
    assert_eq!(PILOT_SEQ.to_vec(), f64s(&p["PILOT_SEQ"]));
    assert_eq!(REF_SEQ.to_vec(), f64s(&p["REF_SEQ"]));
    assert_eq!(SC_SEQ.to_vec(), f64s(&p["SC_SEQ"]));
}

#[test]
fn profiles() {
    let p = load_json("params");
    let profs = p["profiles"].as_array().unwrap();
    assert_eq!(PROFILES.len(), profs.len());
    for (rust, py) in PROFILES.iter().zip(profs) {
        assert_eq!(rust.id as u64, py["id"].as_u64().unwrap());
        assert_eq!(rust.name, py["name"].as_str().unwrap());
        assert_eq!(rust.bits_per_cell as u64, py["bits_per_cell"].as_u64().unwrap());
        assert_eq!(rust.rate, py["ldpc_rate"].as_str().unwrap());
        assert_eq!(rust.codewords_per_frame as u64, py["codewords_per_frame"].as_u64().unwrap());
        assert_eq!(rust.info_bytes_per_codeword() as u64, py["info_bytes_per_codeword"].as_u64().unwrap());
        assert_eq!(rust.info_bits_per_codeword() as u64, py["info_bits_per_codeword"].as_u64().unwrap());
        assert_eq!(profile_by_id(rust.id).unwrap().name, rust.name);
    }
    assert!(profile_by_id(6).is_none());
}

#[test]
fn layout_and_bins() {
    let p = load_json("params");
    let want: Vec<&str> = p["symbol_layout"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    let got: Vec<&str> = symbol_layout().iter().map(|k| k.name()).collect();
    assert_eq!(got, want);
    let bins: Vec<u64> = p["carrier_bins_1500"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert_eq!(carrier_bins(1500.0).iter().map(|&b| b as u64).collect::<Vec<_>>(), bins);
}
