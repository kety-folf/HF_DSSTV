//! Frame-level helpers (whitening for now; build_frame and the receiver follow).
use crate::modem::params::LDPC_N;

/// First n bits of the DVB-S PRBS 1 + x^14 + x^15, init 100101010000000.
pub fn whitening_prbs(n: usize) -> Vec<u8> {
    let mut reg: [u8; 15] = [1, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0]; // r1 .. r15
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let b = reg[13] ^ reg[14];
        out.push(b);
        reg.copy_within(0..14, 1);
        reg[0] = b;
    }
    out
}

/// Longest frame: QAM32, 5 codewords.
pub const WHITENING_LEN: usize = 5 * LDPC_N;
