//! Common test helpers: load golden fixtures from `tests/golden/data`.
#![allow(dead_code)]

use num_complex::Complex;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/data")
}

/// Plain JSON fixture (`params`, `link`, ...), or the index of an array fixture.
pub fn load_json(name: &str) -> Value {
    let path = data_dir().join(format!("{name}.json"));
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

/// Array fixture `<name>.json` + `<name>.bin`.
pub struct Fixture {
    pub meta: Value,
    index: Value,
    bin: Vec<u8>,
}

pub fn load_fixture(name: &str) -> Fixture {
    let index = load_json(name);
    let bin_name = index["bin"].as_str().expect("bin").to_string();
    let path = data_dir().join(bin_name);
    let bin = fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    Fixture { meta: index["meta"].clone(), index, bin }
}

impl Fixture {
    fn raw(&self, key: &str, dtype: &str) -> (&[u8], Vec<usize>) {
        let a = &self.index["arrays"][key];
        assert!(a.is_object(), "no array {key}");
        assert_eq!(a["dtype"].as_str().unwrap(), dtype, "dtype of {key}");
        let off = a["offset"].as_u64().unwrap() as usize;
        let n = a["nbytes"].as_u64().unwrap() as usize;
        let shape = a["shape"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as usize).collect();
        (&self.bin[off..off + n], shape)
    }
    pub fn shape(&self, key: &str) -> Vec<usize> {
        self.index["arrays"][key]["shape"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as usize).collect()
    }
    pub fn f64s(&self, key: &str) -> Vec<f64> {
        self.raw(key, "f64").0.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap())).collect()
    }
    pub fn i16s(&self, key: &str) -> Vec<i16> {
        self.raw(key, "i16").0.chunks_exact(2).map(|c| i16::from_le_bytes(c.try_into().unwrap())).collect()
    }
    pub fn u8s(&self, key: &str) -> Vec<u8> {
        self.raw(key, "u8").0.to_vec()
    }
    pub fn c128s(&self, key: &str) -> Vec<Complex<f64>> {
        let v: Vec<f64> =
            self.raw(key, "c128").0.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap())).collect();
        v.chunks_exact(2).map(|p| Complex::new(p[0], p[1])).collect()
    }
}

pub fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
