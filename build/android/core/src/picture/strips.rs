//! Striped-picture bookkeeping (port of the `StripAssembler`/`StripPicture`
//! bookkeeping in `picture/strips.py`). No pixel decoding: band WebP bytes are kept
//! as received and the caller decodes them.
use std::collections::BTreeMap;

use crate::picture::transfer::ImageHeader;

pub const STRIP_ROWS: usize = 16;
/// Upper bound on pictures tracked at once (Python is unbounded; oldest evicted here).
pub const MAX_PICTURES: usize = 64;

pub fn strip_count(height: usize, rows: usize) -> Result<usize, String> {
    if height == 0 || rows == 0 {
        return Err("height and rows must be positive".into());
    }
    Ok(height.div_ceil(rows))
}

/// Band `index` of a picture with base id `base_tid`: (base + index) & 0xFF.
pub fn strip_tid(base_tid: u8, index: usize) -> u8 {
    (base_tid as usize + index) as u8
}

pub fn strip_header(call: &str, base_tid: u8, index: u8, count: u8, profile_id: u8, width: u16, webp_len: usize, rows: u16) -> ImageHeader {
    ImageHeader {
        from_call: call.to_string(),
        to_call: "CQ".to_string(),
        transfer_id: strip_tid(base_tid, index as usize),
        profile_id,
        width,
        height: rows,
        length: webp_len as u32,
        strip_index: index,
        strip_count: count,
    }
}

/// State of one striped picture after a band was added.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StripStatus {
    pub from_call: String,
    pub base_tid: u8,
    pub width: u16,
    pub count: u8,
    pub rows: u16,
    pub received: Vec<u8>,
    pub missing: Vec<u8>,
    pub complete: bool,
}

struct StripPicture {
    from_call: String,
    base_tid: u8,
    width: u16,
    count: u8,
    rows: u16,
    parts: BTreeMap<u8, Vec<u8>>,
    seq: u64,
}

impl StripPicture {
    fn add(&mut self, h: &ImageHeader, webp: &[u8]) -> bool {
        if h.strip_count != self.count || h.width != self.width || h.height != self.rows {
            return false;
        }
        let idx = h.strip_index;
        if idx >= self.count || self.parts.contains_key(&idx) {
            return false;
        }
        self.parts.insert(idx, webp.to_vec());
        true
    }

    fn status(&self) -> StripStatus {
        let received: Vec<u8> = self.parts.keys().copied().collect();
        let missing: Vec<u8> = (0..self.count).filter(|i| !self.parts.contains_key(i)).collect();
        StripStatus {
            from_call: self.from_call.clone(),
            base_tid: self.base_tid,
            width: self.width,
            count: self.count,
            rows: self.rows,
            complete: missing.is_empty(),
            received,
            missing,
        }
    }
}

/// Groups received bands by (from_call, base transfer id).
#[derive(Default)]
pub struct StripAssembler {
    pictures: BTreeMap<(String, u8), StripPicture>,
    seq: u64,
}

impl StripAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one band. Returns the picture status, or None if the band is rejected.
    pub fn add(&mut self, header: &ImageHeader, webp: &[u8]) -> Option<StripStatus> {
        if header.strip_count == 0 {
            return None;
        }
        let base = header.transfer_id.wrapping_sub(header.strip_index);
        let key = (header.from_call.clone(), base);
        let stale = match self.pictures.get(&key) {
            None => true,
            Some(p) => p.count != header.strip_count || p.width != header.width,
        };
        if stale {
            if self.pictures.len() >= MAX_PICTURES && !self.pictures.contains_key(&key) {
                if let Some(old) = self.pictures.iter().min_by_key(|(_, p)| p.seq).map(|(k, _)| k.clone()) {
                    self.pictures.remove(&old);
                }
            }
            self.seq += 1;
            self.pictures.insert(
                key.clone(),
                StripPicture {
                    from_call: header.from_call.clone(),
                    base_tid: base,
                    width: header.width,
                    count: header.strip_count,
                    rows: header.height,
                    parts: BTreeMap::new(),
                    seq: self.seq,
                },
            );
        }
        let pic = self.pictures.get_mut(&key)?;
        if pic.add(header, webp) {
            Some(pic.status())
        } else {
            None
        }
    }

    /// Bytes of a stored band (for the caller to decode).
    pub fn band(&self, from_call: &str, base_tid: u8, index: u8) -> Option<&[u8]> {
        self.pictures.get(&(from_call.to_string(), base_tid))?.parts.get(&index).map(|v| v.as_slice())
    }
}
