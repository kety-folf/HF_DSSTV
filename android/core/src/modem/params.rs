//! Fixed modem parameters (port of `hf_dsstv/modem/params.py`, on-air default only:
//! dense pilots, PILOT_SPACING = 3).

pub const FS: usize = 8000;
pub const NFFT: usize = 320;
pub const NCP: usize = 104;
pub const NSYM: usize = NFFT + NCP; // 424
pub const RAMP: usize = 72;
pub const FFT_WINDOW_OFFSET: usize = NCP;
pub const NCARRIERS: usize = 16;
pub const CARRIER_SPACING_HZ: f64 = 25.0;
pub const DEFAULT_CENTER_HZ: f64 = 1500.0;

pub const DATA_SYMBOLS: usize = 42;
pub const DATA_CELLS: usize = DATA_SYMBOLS * NCARRIERS; // 672
pub const LDPC_N: usize = 672;
pub const HEADER_CELLS: usize = 32;

/// Per-carrier amplitude (outer carriers 6 dB down, unit mean power). Literals are
/// the exact doubles numpy produces, so they match the reference bit for bit.
pub const CARRIER_GAINS: [f64; NCARRIERS] = [
    0.5264297102274288,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    1.0503653622967761,
    0.5264297102274288,
];

pub const PILOT_SEQ: [f64; NCARRIERS] =
    [1., -1., 1., 1., -1., -1., 1., -1., -1., 1., 1., 1., -1., 1., -1., -1.];
pub const REF_SEQ: [f64; NCARRIERS] =
    [-1., 1., 1., -1., 1., -1., -1., -1., 1., 1., -1., 1., 1., 1., -1., 1.];
/// Schmidl-Cox symbol: one value per carrier whose absolute bin is even.
pub const SC_SEQ: [f64; NCARRIERS / 2] = [1., 1., -1., 1., -1., -1., 1., -1.];

/// Pilot every 3rd symbol (dense layout, the only one on air).
pub const PILOT_SPACING: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymKind {
    PreambleSc,
    PreambleRef,
    Header,
    Pilot,
    Data,
}

impl SymKind {
    /// Name used by the Python reference.
    pub fn name(self) -> &'static str {
        match self {
            SymKind::PreambleSc => "preamble_sc",
            SymKind::PreambleRef => "preamble_ref",
            SymKind::Header => "header",
            SymKind::Pilot => "pilot",
            SymKind::Data => "data",
        }
    }
}

/// Symbol type list for one frame (68 symbols).
pub fn symbol_layout() -> Vec<SymKind> {
    let mut lay = vec![SymKind::PreambleSc, SymKind::PreambleRef, SymKind::Header, SymKind::Header, SymKind::Pilot];
    let mut left = DATA_SYMBOLS;
    while left > 0 {
        let k = (PILOT_SPACING - 1).min(left);
        lay.extend(std::iter::repeat(SymKind::Data).take(k));
        lay.push(SymKind::Pilot);
        left -= k;
    }
    lay
}

pub const FRAME_SYMBOLS: usize = 5 + DATA_SYMBOLS + (DATA_SYMBOLS + PILOT_SPACING - 2) / (PILOT_SPACING - 1);
pub const FRAME_SAMPLES: usize = FRAME_SYMBOLS * NSYM + RAMP;
pub const FRAME_SECONDS: f64 = FRAME_SAMPLES as f64 / FS as f64;
pub const PILOT_SYMBOLS: usize = 22;

const _: () = assert!(FRAME_SYMBOLS == 68 && FRAME_SAMPLES == 28904);

/// 16 consecutive FFT bins c-8 .. c+7, c = round(center_hz / spacing).
pub fn carrier_bins(center_hz: f64) -> Vec<usize> {
    // Python round() is half-to-even; f64::round is half-away. Values here are
    // multiples of 12.5 at worst, so handle ties explicitly.
    let x = center_hz / CARRIER_SPACING_HZ;
    let r = x.round();
    let c = if (x - x.trunc()).abs() == 0.5 && r % 2.0 != 0.0 { r - x.signum() } else { r } as i64;
    (c - (NCARRIERS as i64) / 2..c + (NCARRIERS as i64) / 2).map(|b| b as usize).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: u8,
    pub name: &'static str,
    pub bits_per_cell: usize,
    pub rate: &'static str,
    pub codewords_per_frame: usize,
}

impl Profile {
    pub fn ldpc_rate(&self) -> super::ldpc::Rate {
        super::ldpc::Rate::from_str(self.rate).unwrap_or_else(|| panic!("unknown LDPC rate {}", self.rate))
    }
    pub fn info_bits_per_codeword(&self) -> usize {
        match self.rate {
            "1/2" => 336,
            "3/4" => 504,
            r => panic!("unknown LDPC rate {r}"),
        }
    }
    pub fn info_bytes_per_codeword(&self) -> usize {
        self.info_bits_per_codeword() / 8
    }
    pub fn info_bits_per_frame(&self) -> usize {
        self.info_bits_per_codeword() * self.codewords_per_frame
    }
}

pub const PROFILES: [Profile; 6] = [
    Profile { id: 0, name: "ROBUST", bits_per_cell: 1, rate: "1/2", codewords_per_frame: 1 },
    Profile { id: 1, name: "STANDARD", bits_per_cell: 2, rate: "1/2", codewords_per_frame: 2 },
    Profile { id: 2, name: "FAST", bits_per_cell: 2, rate: "3/4", codewords_per_frame: 2 },
    Profile { id: 3, name: "HYPER", bits_per_cell: 4, rate: "3/4", codewords_per_frame: 4 },
    Profile { id: 4, name: "PSK8", bits_per_cell: 3, rate: "1/2", codewords_per_frame: 3 },
    Profile { id: 5, name: "QAM32", bits_per_cell: 5, rate: "3/4", codewords_per_frame: 5 },
];

pub fn profile_by_id(id: u8) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.id == id)
}

pub fn profile_by_name(name: &str) -> Option<&'static Profile> {
    PROFILES.iter().find(|p| p.name == name)
}
