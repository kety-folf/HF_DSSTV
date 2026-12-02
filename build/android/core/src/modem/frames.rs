//! Frame layer: whitening and build_frame (the receiver follows).
use crate::link::frame_header::FrameClass;
use crate::modem::interleave::interleave;
use crate::modem::ldpc::LdpcCode;
use crate::modem::ofdm_tx::modulate_frame;
use crate::modem::params::{Profile, FRAME_SAMPLES, FS, LDPC_N};
use std::sync::OnceLock;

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

/// The whitening sequence for the longest frame, computed once.
pub fn whitening() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| whitening_prbs(WHITENING_LEN))
}

/// Whitened, interleaved coded bits of one frame (codewords_per_frame * 672).
pub fn frame_coded_bits(profile: &Profile, payloads: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    if payloads.len() != profile.codewords_per_frame {
        return Err(format!(
            "{} needs {} payloads, got {}",
            profile.name,
            profile.codewords_per_frame,
            payloads.len()
        ));
    }
    let code = LdpcCode::get(profile.ldpc_rate());
    let nbytes = profile.info_bytes_per_codeword();
    let mut cws = Vec::with_capacity(payloads.len() * LDPC_N);
    for p in payloads {
        if p.len() != nbytes {
            return Err(format!("payload must be {nbytes} bytes, got {}", p.len()));
        }
        let bits: Vec<u8> = p.iter().flat_map(|&b| (0..8).rev().map(move |i| (b >> i) & 1)).collect();
        cws.extend(code.encode(&bits));
    }
    let mut coded = interleave(&cws);
    for (c, w) in coded.iter_mut().zip(whitening()) {
        *c ^= w;
    }
    Ok(coded)
}

/// Waveform (8 kHz, FRAME_SAMPLES long) of one frame carrying `payloads`.
pub fn build_frame(
    profile: &Profile,
    class: FrameClass,
    payloads: &[Vec<u8>],
    center_hz: f64,
) -> Result<Vec<f64>, String> {
    modulate_frame(profile, class, &frame_coded_bits(profile, payloads)?, center_hz)
}

/// Airtime in seconds of one built frame (same for every profile).
pub fn frame_seconds(_profile: &Profile) -> f64 {
    FRAME_SAMPLES as f64 / FS as f64
}
