//! Broadcast transfer planning (TX) and reassembly (RX), headless (port of
//! `picture/transfer.py`; wire formats are big-endian and identical).
//!
//! Compact header payload (27 B, COMPACT_HEADER packet, index 0):
//! `pack_callsign(from)(8) | pack_callsign(to)(8) | codec(1) | width(2) | height(2) |
//! length(4) | strip_index(1) | strip_count(1)`. The IMAGE_HEADER packet (index 0)
//! carries the same fields. The profile id comes from the frame header.
use std::collections::{HashMap, HashSet};

use crate::link::callsign;
use crate::link::frame_header::FrameClass;
use crate::link::packets::{self, Packet, PacketType};
use crate::modem::frames::DecodedFrame;
use crate::modem::params::{self, profile_by_id, Profile};
use crate::picture::fountain::{pool_size, symbol_size, FountainDecoder, FountainEncoder};

pub const CODEC_WEBP: u8 = 1;
pub const COMPACT_LEN: usize = 27;
pub const FULL_HEADER_PACKETS: usize = 1;
pub const DATA_FRAMES_PER_COMPACT: usize = 8;
pub const MAX_BUFFERED_PACKETS: usize = 2000;
pub const MAX_IMAGE_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageHeader {
    pub from_call: String,
    /// "CQ" for broadcast.
    pub to_call: String,
    pub transfer_id: u8,
    pub profile_id: u8,
    pub width: u16,
    pub height: u16,
    pub length: u32,
    /// 0-based row band of a striped picture.
    pub strip_index: u8,
    /// 0 = whole picture (not striped).
    pub strip_count: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferEvent {
    HeaderReceived(ImageHeader),
    Progress { transfer_id: u8, received: usize, k: usize },
    ImageComplete { transfer_id: u8, header: ImageHeader, webp: Vec<u8> },
    /// Two active transfers from different calls share a transfer_id.
    TransferConflict { transfer_id: u8, calls: (String, String) },
}

// ---------------------------------------------------------------- crc32 (zlib)
/// zlib/Python `zlib.crc32`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c: u32 = 0xFFFF_FFFF;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// Transfer id of a whole picture: crc32(webp) & 0xFF.
pub fn whole_transfer_id(webp: &[u8]) -> u8 {
    (crc32(webp) & 0xFF) as u8
}

/// Base id of a striped picture: crc32(concat(bands)) & 0xFF.
pub fn striped_base_id(bands: &[Vec<u8>]) -> u8 {
    let all: Vec<u8> = bands.iter().flatten().copied().collect();
    (crc32(&all) & 0xFF) as u8
}

// ---------------------------------------------------------------- header coding
fn compact_bytes(h: &ImageHeader) -> Result<Vec<u8>, String> {
    let from = callsign::normalize(&h.from_call)?;
    let to = callsign::normalize(&h.to_call)?;
    let mut v = Vec::with_capacity(COMPACT_LEN);
    v.extend_from_slice(&callsign::pack(&from));
    v.extend_from_slice(&callsign::pack(&to));
    v.push(CODEC_WEBP);
    v.extend_from_slice(&h.width.to_be_bytes());
    v.extend_from_slice(&h.height.to_be_bytes());
    v.extend_from_slice(&h.length.to_be_bytes());
    v.push(h.strip_index);
    v.push(h.strip_count);
    Ok(v)
}

/// Python `unpack_callsign` raises on a code past the charset; `callsign::unpack`
/// returns "" for that, so check the 6-bit codes (charset has 38 entries) first.
fn callsign_codes_valid(b: &[u8]) -> bool {
    if b.len() != callsign::PACKED_LEN {
        return false;
    }
    let value = u64::from_be_bytes(b.try_into().unwrap()) >> 4;
    (0..10).all(|i| (((value >> (i * 6)) & 0x3F) as usize) < 38)
}

fn parse_compact(b: &[u8], transfer_id: u8, profile_id: u8) -> Option<ImageHeader> {
    if b.len() < COMPACT_LEN {
        return None;
    }
    let strip_count = b[26];
    let strip_index = b[25];
    if strip_count != 0 && strip_index >= strip_count {
        return None;
    }
    if !callsign_codes_valid(&b[0..8]) || !callsign_codes_valid(&b[8..16]) {
        return None;
    }
    Some(ImageHeader {
        from_call: callsign::unpack(&b[0..8]),
        to_call: callsign::unpack(&b[8..16]),
        transfer_id,
        profile_id,
        width: u16::from_be_bytes([b[17], b[18]]),
        height: u16::from_be_bytes([b[19], b[20]]),
        length: u32::from_be_bytes([b[21], b[22], b[23], b[24]]),
        strip_index,
        strip_count,
    })
}

fn validate(h: &ImageHeader) -> Result<&'static Profile, String> {
    let prof = profile_by_id(h.profile_id).ok_or_else(|| format!("unknown profile id {}", h.profile_id))?;
    if !(0 < h.length && h.length as usize <= MAX_IMAGE_BYTES) {
        return Err(format!("image length must be in 1..{MAX_IMAGE_BYTES}"));
    }
    Ok(prof)
}

fn check_redundancy(r: f64) -> Result<(), String> {
    if (0.0..=1.0).contains(&r) {
        Ok(())
    } else {
        Err("redundancy must be in [0, 1]".into())
    }
}

// ---------------------------------------------------------------- plan layout
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Full,
    Compact,
    Data,
}

fn data_slots(layout: &[(FrameClass, Vec<Slot>)]) -> usize {
    layout.iter().map(|(_, s)| s.iter().filter(|x| **x == Slot::Data).count()).sum()
}

fn layout(n_data: usize, cw: usize) -> Vec<(FrameClass, Vec<Slot>)> {
    let full_header_frames = || {
        let mut s = vec![Slot::Full];
        s.extend(std::iter::repeat(Slot::Compact).take(cw - FULL_HEADER_PACKETS));
        vec![(FrameClass::Header, s)]
    };
    let mut body: Vec<(FrameClass, Vec<Slot>)> = Vec::new();
    let mut remaining = n_data as i64;
    let mut data_frames = 0usize;
    while remaining > 0 {
        body.push((FrameClass::Data, vec![Slot::Data; cw]));
        remaining -= cw as i64;
        data_frames += 1;
        if data_frames % DATA_FRAMES_PER_COMPACT == 0 && remaining > 0 {
            let mut s = vec![Slot::Compact];
            s.extend(std::iter::repeat(Slot::Data).take(cw - 1));
            body.push((FrameClass::Header, s));
            remaining -= cw as i64 - 1;
        }
    }
    let half = (data_frames / 2).max(1);
    let mut seen = 0;
    let mut cut = body.len();
    for (i, (fc, _)) in body.iter().enumerate() {
        if *fc == FrameClass::Data {
            seen += 1;
            if seen == half {
                cut = i + 1;
                break;
            }
        }
    }
    let mut out = full_header_frames();
    out.extend_from_slice(&body[..cut]);
    out.extend(full_header_frames());
    out.extend_from_slice(&body[cut..]);
    out
}

fn n_data_packets(k: usize, redundancy: f64) -> usize {
    (k as f64 * (1.0 + redundancy)).ceil() as usize
}

// ---------------------------------------------------------------- packet builders
pub fn compact_header_packet(h: &ImageHeader, packet_size: usize) -> Result<Vec<u8>, String> {
    pack_checked(PacketType::CompactHeader, h.transfer_id, 0, compact_bytes(h)?, packet_size)
}

pub fn full_header_packet(h: &ImageHeader, packet_size: usize) -> Result<Vec<u8>, String> {
    pack_checked(PacketType::ImageHeader, h.transfer_id, 0, compact_bytes(h)?, packet_size)
}

pub fn data_packet(transfer_id: u8, order: u16, fountain_packet: Vec<u8>, packet_size: usize) -> Result<Vec<u8>, String> {
    pack_checked(PacketType::Data, transfer_id, order, fountain_packet, packet_size)
}

fn pack_checked(ptype: PacketType, tid: u8, index: u16, payload: Vec<u8>, size: usize) -> Result<Vec<u8>, String> {
    if size < packets::PACKET_OVERHEAD || payload.len() > size - packets::PACKET_OVERHEAD {
        return Err("payload does not fit the packet".into());
    }
    Ok(packets::pack(&Packet { ptype, transfer_id: tid, index, payload }, size))
}

/// A plan may not use more data packets than the encoder can supply.
fn check_pool(slots: usize, pool: usize) -> Result<(), String> {
    if slots > pool {
        return Err("plan needs more fountain packets than the encoder can supply".into());
    }
    Ok(())
}

/// Frame-by-frame packet bytes for `frames::build_frame`.
pub fn plan_broadcast(
    image_bytes: &[u8],
    header: &ImageHeader,
    redundancy: f64,
) -> Result<Vec<(FrameClass, Vec<Vec<u8>>)>, String> {
    let prof = validate(header)?;
    if image_bytes.len() != header.length as usize {
        return Err("header.length does not match the image size".into());
    }
    check_redundancy(redundancy)?;
    let size = prof.info_bytes_per_codeword();
    let full = full_header_packet(header, size)?;
    let tid = header.transfer_id;
    let mut enc = FountainEncoder::new(image_bytes, symbol_size(prof))?;
    let n_data = n_data_packets(enc.k(), redundancy);
    let lay = layout(n_data, prof.codewords_per_frame);
    check_pool(data_slots(&lay), pool_size(enc.k()))?;
    let compact = compact_header_packet(header, size)?;
    let mut order = 0usize;
    let mut plan = Vec::with_capacity(lay.len());
    for (fc, slots) in lay {
        let mut pkts = Vec::with_capacity(slots.len());
        for slot in slots {
            pkts.push(match slot {
                Slot::Full => full.clone(),
                Slot::Compact => compact.clone(),
                Slot::Data => {
                    let p = data_packet(tid, order as u16, enc.packet(order)?, size)?;
                    order += 1;
                    p
                }
            });
        }
        plan.push((fc, pkts));
    }
    Ok(plan)
}

/// Airtime of `plan_broadcast` without fountain-encoding anything.
pub fn estimate_airtime_s(n_bytes: usize, header: &ImageHeader, redundancy: f64) -> Result<f64, String> {
    let prof = validate(header)?;
    check_redundancy(redundancy)?;
    if n_bytes == 0 {
        return Err("n_bytes must be positive".into());
    }
    let k = n_bytes.div_ceil(symbol_size(prof));
    let lay = layout(n_data_packets(k, redundancy), prof.codewords_per_frame);
    check_pool(data_slots(&lay), pool_size(k))?;
    Ok(lay.len() as f64 * params::FRAME_SECONDS)
}

// ---------------------------------------------------------------- receiver
type Key = (String, u8);

struct Transfer {
    uid: u64,
    key: Key,
    header: ImageHeader,
    profile_id: u8,
    sym: usize,
    k: usize,
    decoder: Option<FountainDecoder>,
    seen: HashSet<u16>,
    complete: bool,
    last_frame: u64,
}

impl Transfer {
    fn same_as(&self, h: &ImageHeader, profile: &Profile) -> bool {
        let o = &self.header;
        o.length == h.length && o.width == h.width && o.height == h.height && o.to_call == h.to_call
            && self.profile_id == profile.id
    }
}

/// Reassembles pictures from decoded frames (see the Python class docstring for the
/// lifecycle and the known transfer-id limitation). Never panics on received data.
pub struct TransferReceiver {
    pub expire_frames: u64,
    frame_no: u64,
    next_uid: u64,
    transfers: HashMap<Key, Transfer>,
    tid_key: HashMap<u8, Key>,
    pending_data: HashMap<u8, Vec<(u16, Vec<u8>)>>,
    pending_data_frame: HashMap<u8, u64>,
    conflicts: HashSet<(u8, [String; 2])>,
}

impl TransferReceiver {
    pub fn new(expire_frames: u64) -> Self {
        TransferReceiver {
            expire_frames,
            frame_no: 0,
            next_uid: 0,
            transfers: HashMap::new(),
            tid_key: HashMap::new(),
            pending_data: HashMap::new(),
            pending_data_frame: HashMap::new(),
            conflicts: HashSet::new(),
        }
    }

    pub fn reset(&mut self) {
        *self = TransferReceiver::new(self.expire_frames);
    }

    pub fn forget(&mut self, from_call: &str, transfer_id: u8) {
        let call = callsign::normalize(from_call).unwrap_or_else(|_| from_call.to_string());
        self.drop_key(&(call, transfer_id));
    }

    fn drop_key(&mut self, key: &Key) {
        self.transfers.remove(key);
        let tid = key.1;
        if self.tid_key.get(&tid) == Some(key) {
            self.tid_key.remove(&tid);
            // latest active; ties go to the earliest created (Python max() over dict order)
            let best = self
                .transfers
                .values()
                .filter(|t| t.key.1 == tid && !t.complete)
                .max_by_key(|t| (t.last_frame, std::cmp::Reverse(t.uid)))
                .map(|t| t.key.clone());
            if let Some(b) = best {
                self.tid_key.insert(tid, b);
            }
        }
        let call = &key.0;
        self.conflicts.retain(|c| !(c.0 == tid && c.1.contains(call)));
    }

    fn expire(&mut self) {
        let limit = self.expire_frames;
        let stale: Vec<Key> = self
            .transfers
            .iter()
            .filter(|(_, t)| self.frame_no - t.last_frame > limit)
            .map(|(k, _)| k.clone())
            .collect();
        for k in stale {
            self.drop_key(&k);
        }
        let stale_pending: Vec<u8> =
            self.pending_data_frame.iter().filter(|(_, f)| self.frame_no - **f > limit).map(|(t, _)| *t).collect();
        for t in stale_pending {
            self.pending_data.remove(&t);
            self.pending_data_frame.remove(&t);
        }
    }

    pub fn add_frame(&mut self, frame: &DecodedFrame) -> Vec<TransferEvent> {
        self.frame_no += 1;
        self.expire();
        let mut events = Vec::new();
        let mut touched: Vec<(Key, u64)> = Vec::new();
        for raw in frame.payloads.iter().flatten() {
            if let Some(pkt) = packets::unpack(raw) {
                self.handle(pkt, frame.profile, &mut events, &mut touched);
            }
        }
        for (key, uid) in touched {
            if let Some(t) = self.transfers.get(&key) {
                if t.uid == uid && !t.complete {
                    if let Some(d) = &t.decoder {
                        events.push(TransferEvent::Progress {
                            transfer_id: t.header.transfer_id,
                            received: d.received(),
                            k: t.k,
                        });
                    }
                }
            }
        }
        events
    }

    fn active_key(&self, tid: u8) -> Option<Key> {
        let key = self.tid_key.get(&tid)?;
        self.transfers.contains_key(key).then(|| key.clone())
    }

    fn handle(&mut self, pkt: Packet, profile: &'static Profile, events: &mut Vec<TransferEvent>, touched: &mut Vec<(Key, u64)>) {
        let tid = pkt.transfer_id;
        match pkt.ptype {
            PacketType::CompactHeader | PacketType::ImageHeader if pkt.ptype == PacketType::CompactHeader || pkt.index == 0 => {
                if let Some(h) = parse_compact(&pkt.payload, tid, profile.id) {
                    self.on_header(h, profile, events, touched);
                }
            }
            PacketType::Data => match self.active_key(tid) {
                None => {
                    let buf = self.pending_data.entry(tid).or_default();
                    if buf.len() < MAX_BUFFERED_PACKETS {
                        buf.push((pkt.index, pkt.payload));
                    }
                    self.pending_data_frame.insert(tid, self.frame_no);
                }
                Some(key) => {
                    let frame_no = self.frame_no;
                    if let Some(t) = self.transfers.get_mut(&key) {
                        t.last_frame = frame_no;
                    }
                    self.feed(&key, pkt.index, &pkt.payload, events, touched);
                }
            },
            _ => {}
        }
    }

    fn on_header(&mut self, h: ImageHeader, profile: &'static Profile, events: &mut Vec<TransferEvent>, touched: &mut Vec<(Key, u64)>) {
        if !(0 < h.length && h.length as usize <= MAX_IMAGE_BYTES && h.width > 0 && h.height > 0) {
            return;
        }
        let key: Key = (h.from_call.clone(), h.transfer_id);
        let mut fresh = false;
        if let Some(t) = self.transfers.get(&key) {
            if !t.same_as(&h, profile) {
                self.drop_key(&key);
            }
        }
        if !self.transfers.contains_key(&key) {
            let sym = symbol_size(profile);
            let decoder = match FountainDecoder::new(h.length as usize, sym) {
                Ok(d) => d,
                Err(_) => return,
            };
            let uid = self.next_uid;
            self.next_uid += 1;
            self.transfers.insert(
                key.clone(),
                Transfer {
                    uid,
                    key: key.clone(),
                    header: h.clone(),
                    profile_id: profile.id,
                    sym,
                    k: (h.length as usize).div_ceil(sym),
                    decoder: Some(decoder),
                    seen: HashSet::new(),
                    complete: false,
                    last_frame: self.frame_no,
                },
            );
            fresh = true;
        }
        let complete = {
            let t = self.transfers.get_mut(&key).unwrap();
            t.last_frame = self.frame_no;
            t.complete
        };
        if !complete {
            if let Some(cur) = self.active_key(h.transfer_id) {
                let cur_complete = self.transfers[&cur].complete;
                if cur != key && !cur_complete {
                    let mut calls = [cur.0.clone(), key.0.clone()];
                    let pair_calls = {
                        calls.sort();
                        calls.clone()
                    };
                    if self.conflicts.insert((h.transfer_id, pair_calls)) {
                        events.push(TransferEvent::TransferConflict {
                            transfer_id: h.transfer_id,
                            calls: (cur.0.clone(), key.0.clone()),
                        });
                    }
                }
            }
            self.tid_key.insert(h.transfer_id, key.clone());
        } else if !self.tid_key.contains_key(&h.transfer_id) {
            self.tid_key.insert(h.transfer_id, key.clone());
        }
        if fresh {
            events.push(TransferEvent::HeaderReceived(h.clone()));
            self.pending_data_frame.remove(&h.transfer_id);
            for (index, payload) in self.pending_data.remove(&h.transfer_id).unwrap_or_default() {
                self.feed(&key, index, &payload, events, touched);
            }
        }
    }

    fn feed(&mut self, key: &Key, index: u16, payload: &[u8], events: &mut Vec<TransferEvent>, touched: &mut Vec<(Key, u64)>) {
        let Some(t) = self.transfers.get_mut(key) else { return };
        if t.complete || t.seen.contains(&index) {
            return;
        }
        let Some(dec) = t.decoder.as_mut() else { return };
        t.seen.insert(index);
        let take = payload.len().min(t.sym + 4);
        let out = dec.add(&payload[..take]);
        match touched.iter_mut().find(|(k, _)| k == key) {
            Some(e) => e.1 = t.uid,
            None => touched.push((key.clone(), t.uid)),
        }
        if let Some(out) = out {
            if out.len() >= t.header.length as usize {
                t.complete = true;
                t.decoder = None;
                events.push(TransferEvent::ImageComplete {
                    transfer_id: t.header.transfer_id,
                    header: t.header.clone(),
                    webp: out[..t.header.length as usize].to_vec(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check_pool;

    #[test]
    fn pool_exceeded_is_an_error() {
        assert!(check_pool(10, 10).is_ok());
        assert!(check_pool(11, 10).unwrap_err().contains("fountain packets"));
    }
}
