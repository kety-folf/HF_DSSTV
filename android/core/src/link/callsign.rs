//! Amateur callsign validation and 8-byte packing (port of `link/callsign.py`).
//! 10 characters x 6 bits (60 bits, first char most significant) + 4 zero pad bits.

const CHARSET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
const WIDTH: usize = 10;
pub const PACKED_LEN: usize = 8;

/// Strip, upper-case, validate `[A-Z0-9/]{1,10}`.
pub fn normalize(s: &str) -> Result<String, String> {
    // Python str.strip() strips Unicode whitespace; so does trim().
    let cleaned = s.trim().to_uppercase();
    let ok = !cleaned.is_empty()
        && cleaned.chars().count() <= WIDTH
        && cleaned.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '/');
    if ok {
        Ok(cleaned)
    } else {
        Err(format!("invalid callsign: {s:?}"))
    }
}

/// Pack a callsign (normalised first). Panics if invalid; call `normalize` to check.
pub fn pack(s: &str) -> [u8; PACKED_LEN] {
    let text = normalize(s).unwrap_or_else(|e| panic!("{e}"));
    let mut value: u64 = 0;
    for i in 0..WIDTH {
        let ch = text.as_bytes().get(i).copied().unwrap_or(b' ');
        let code = CHARSET.iter().position(|&c| c == ch).expect("charset") as u64;
        value = (value << 6) | code;
    }
    value <<= 4;
    value.to_be_bytes()
}

/// Unpack 8 bytes to a callsign (trailing spaces removed). Invalid input (wrong
/// length or a code past the charset) gives an empty string.
pub fn unpack(b: &[u8]) -> String {
    if b.len() != PACKED_LEN {
        return String::new();
    }
    let value = u64::from_be_bytes(b.try_into().unwrap()) >> 4;
    let mut out = String::new();
    for i in 0..WIDTH {
        let shift = (WIDTH - 1 - i) * 6;
        let code = ((value >> shift) & 0x3F) as usize;
        match CHARSET.get(code) {
            Some(&c) => out.push(c as char),
            None => return String::new(),
        }
    }
    out.trim_end_matches(' ').to_string()
}
