//! RaptorQ fountain-code wrapper (port of `picture/fountain.py`).
//!
//! The `raptorq` crate is pinned to `=2.0.2`, the exact source the Python package
//! `raptorq 2.0.2` is built from (the PyO3 module lives in the same crate), so packets
//! are byte-identical. `mtu` is the *symbol size*; serialized packets are `4 + mtu`
//! bytes (1 byte source block number + 3 byte ESI, then the symbol).
use std::panic::{catch_unwind, AssertUnwindSafe};

use raptorq::{Decoder, Encoder, EncodingPacket, ObjectTransmissionInformation};

use crate::link::packets::PACKET_OVERHEAD;
use crate::modem::params::Profile;

pub const PAYLOAD_ID: usize = 4;
pub const ALIGN: usize = 8;

/// Largest multiple of 8 with symbol + 4 <= info bytes - PACKET_OVERHEAD.
pub fn symbol_size(profile: &Profile) -> usize {
    let avail = profile.info_bytes_per_codeword().saturating_sub(PACKET_OVERHEAD + PAYLOAD_ID);
    (avail / ALIGN) * ALIGN
}

/// Distinct packets a `FountainEncoder` of `k` source symbols can serve.
pub fn pool_size(k: usize) -> usize {
    (4 * k).max(k + 64)
}

fn check_params(transfer_length: usize, symbol_size: usize) -> Result<(), String> {
    if transfer_length == 0 {
        return Err("data must be non-empty".into());
    }
    if symbol_size == 0 || symbol_size > u16::MAX as usize {
        return Err(format!("bad symbol size {symbol_size}"));
    }
    Ok(())
}

pub struct FountainEncoder {
    symbol_size: usize,
    k: usize,
    enc: Encoder,
    pool: Option<Vec<Vec<u8>>>,
}

impl FountainEncoder {
    pub fn new(data: &[u8], symbol_size: usize) -> Result<Self, String> {
        check_params(data.len(), symbol_size)?;
        Ok(FountainEncoder {
            symbol_size,
            k: data.len().div_ceil(symbol_size),
            enc: Encoder::with_defaults(data, symbol_size as u16),
            pool: None,
        })
    }

    pub fn k(&self) -> usize {
        self.k
    }

    pub fn pool_size(&self) -> usize {
        pool_size(self.k)
    }

    fn build(&mut self) -> Result<&Vec<Vec<u8>>, String> {
        if self.pool.is_none() {
            let total = self.pool_size();
            let repair = (total - self.k) as u32;
            let mut pool: Vec<Vec<u8>> =
                self.enc.get_encoded_packets(repair).iter().map(|p| p.serialize()).collect();
            if pool.len() < total || pool.iter().any(|p| p.len() != self.symbol_size + PAYLOAD_ID) {
                return Err("raptorq produced unexpected packets".into());
            }
            pool.truncate(total);
            self.pool = Some(pool);
        }
        Ok(self.pool.as_ref().unwrap())
    }

    /// Packet number `order` (0..pool_size-1): k source packets, then repair packets.
    pub fn packet(&mut self, order: usize) -> Result<Vec<u8>, String> {
        let pool = self.build()?;
        pool.get(order).cloned().ok_or_else(|| format!("packet index {order} out of range"))
    }
}

pub struct FountainDecoder {
    packet_len: usize,
    dec: Decoder,
    received: usize,
    result: Option<Vec<u8>>,
}

impl FountainDecoder {
    pub fn new(transfer_length: usize, symbol_size: usize) -> Result<Self, String> {
        check_params(transfer_length, symbol_size)?;
        let cfg = ObjectTransmissionInformation::with_defaults(transfer_length as u64, symbol_size as u16);
        // Decoder::new allocates per source block; callers bound transfer_length
        // (transfer.rs rejects headers above MAX_IMAGE_BYTES before getting here).
        let dec = catch_unwind(|| Decoder::new(cfg)).map_err(|_| "raptorq decoder setup failed".to_string())?;
        Ok(FountainDecoder { packet_len: symbol_size + PAYLOAD_ID, dec, received: 0, result: None })
    }

    pub fn received(&self) -> usize {
        self.received
    }

    /// Feed a packet; returns the data once decodable, else None. Malformed packets
    /// (wrong length, source block number != 0, native panic) are ignored, never panic.
    pub fn add(&mut self, packet: &[u8]) -> Option<Vec<u8>> {
        if let Some(r) = &self.result {
            return Some(r.clone());
        }
        if packet.len() != self.packet_len {
            return None;
        }
        if packet[0] != 0 {
            // Our transfers are a single source block; raptorq panics on an
            // out-of-range block number.
            return None;
        }
        let pkt = EncodingPacket::deserialize(packet);
        let out = catch_unwind(AssertUnwindSafe(|| self.dec.decode(pkt))).ok()?;
        self.received += 1;
        if let Some(o) = out {
            self.result = Some(o);
        }
        self.result.clone()
    }
}
