use hfcore::link::callsign;
use hfcore::link::frame_header::FrameClass;
use hfcore::link::packets::{self, Packet, PacketType};
use hfcore::modem::frames::DecodedFrame;
use hfcore::modem::params::profile_by_name;
use hfcore::picture::fountain::{symbol_size, FountainDecoder, FountainEncoder};
use hfcore::picture::transfer::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| (self.next() >> 24) as u8).collect()
    }
}

fn frame(payloads: Vec<Option<Vec<u8>>>) -> DecodedFrame {
    DecodedFrame {
        profile: profile_by_name("STANDARD").unwrap(),
        class: FrameClass::Data,
        payloads,
        snr_db: 0.0,
        freq_offset_hz: 0.0,
        start_sample: 0,
        cells: vec![],
    }
}

fn hdr(len: u32, tid: u8) -> ImageHeader {
    ImageHeader {
        from_call: "ZL1ABC".into(), to_call: "CQ".into(), transfer_id: tid, profile_id: 1,
        width: 160, height: 120, length: len, strip_index: 0, strip_count: 0,
    }
}

fn header_packet(len: u32, tid: u8) -> Vec<u8> {
    let h = hdr(len, tid);
    // plan_broadcast refuses bad lengths, so build the packet directly
    let mut p = vec![];
    p.extend_from_slice(&callsign::pack(&h.from_call));
    p.extend_from_slice(&callsign::pack(&h.to_call));
    p.push(1);
    p.extend_from_slice(&h.width.to_be_bytes());
    p.extend_from_slice(&h.height.to_be_bytes());
    p.extend_from_slice(&len.to_be_bytes());
    p.extend_from_slice(&[0, 0]);
    packets::pack(&Packet { ptype: PacketType::CompactHeader, transfer_id: tid, index: 0, payload: p }, 42)
}

#[test]
fn random_payloads_never_panic() {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let mut rx = TransferReceiver::new(5);
    for i in 0..10_000 {
        let n = (rng.next() % 80) as usize;
        let raw = rng.bytes(n);
        let mut pk = vec![Some(raw.clone()), None];
        // also: CRC-valid packets of every type with random content
        let ptype = PacketType::from_u8((rng.next() % 9) as u8 + (i % 2) as u8).unwrap_or(PacketType::Data);
        let size = 42;
        let plen = (rng.next() % 36) as usize;
        let body = rng.bytes(plen);
        pk.push(Some(packets::pack(
            &Packet { ptype, transfer_id: (rng.next() % 4) as u8, index: (rng.next() % 50) as u16, payload: body },
            size,
        )));
        // truncated copy of a valid packet
        let valid = header_packet(1000, (rng.next() % 4) as u8);
        pk.push(Some(valid[..(rng.next() as usize) % valid.len()].to_vec()));
        let _ = rx.add_frame(&frame(pk));
    }
}

#[test]
fn absurd_header_lengths_give_no_event() {
    for len in [0u32, 10 * 1024 * 1024, u32::MAX, MAX_IMAGE_BYTES as u32 + 1] {
        let mut rx = TransferReceiver::new(200);
        let ev = rx.add_frame(&frame(vec![Some(header_packet(len, 7)), Some(header_packet(len, 7))]));
        assert!(ev.is_empty(), "len {len}: {ev:?}");
    }
    // the largest accepted length is fine and cheap
    let mut rx = TransferReceiver::new(200);
    let ev = rx.add_frame(&frame(vec![Some(header_packet(MAX_IMAGE_BYTES as u32, 7))]));
    assert!(matches!(ev.as_slice(), [TransferEvent::HeaderReceived(_)]));
}

#[test]
fn bad_header_fields_ignored() {
    // zero width, bad strip index, bad callsign code
    let mut rx = TransferReceiver::new(200);
    let mk = |f: &dyn Fn(&mut Vec<u8>)| {
        let good = header_packet(500, 9);
        let mut p = packets::unpack(&good).unwrap().payload;
        f(&mut p);
        packets::pack(&Packet { ptype: PacketType::CompactHeader, transfer_id: 9, index: 0, payload: p }, 42)
    };
    let zero_w = mk(&|p| { p[17] = 0; p[18] = 0; });
    let bad_strip = mk(&|p| { p[25] = 5; p[26] = 3; });
    let bad_call = mk(&|p| { p[0] = 0xFF; });
    let short = packets::pack(&Packet { ptype: PacketType::CompactHeader, transfer_id: 9, index: 0, payload: vec![1; 10] }, 42);
    for p in [zero_w, bad_strip, bad_call, short] {
        assert!(rx.add_frame(&frame(vec![Some(p)])).is_empty());
    }
}

#[test]
fn data_with_bad_block_number_is_ignored() {
    let prof = profile_by_name("STANDARD").unwrap();
    let sym = symbol_size(prof);
    let data: Vec<u8> = (0..500u32).map(|i| (i * 7) as u8).collect();
    let mut enc = FountainEncoder::new(&data, sym).unwrap();
    let mut dec = FountainDecoder::new(data.len(), sym).unwrap();
    for sbn in [1u8, 2, 77, 255] {
        let mut p = enc.packet(0).unwrap();
        p[0] = sbn;
        assert!(dec.add(&p).is_none());
    }
    assert_eq!(dec.received(), 0);
    assert!(dec.add(&[0u8; 3]).is_none());
    assert!(dec.add(&[]).is_none());
    // through the receiver
    let mut rx = TransferReceiver::new(200);
    let mut p = enc.packet(0).unwrap();
    p[0] = 9;
    let data_pkt = packets::pack(&Packet { ptype: PacketType::Data, transfer_id: 7, index: 0, payload: p }, 42);
    let ev = rx.add_frame(&frame(vec![Some(header_packet(500, 7)), Some(data_pkt)]));
    assert!(ev.iter().all(|e| !matches!(e, TransferEvent::ImageComplete { .. })));
    // good packets afterwards still decode
    let mut done = false;
    for i in 0..40 {
        let p = enc.packet(i).unwrap();
        let pk = packets::pack(&Packet { ptype: PacketType::Data, transfer_id: 7, index: i as u16 + 1, payload: p }, 42);
        for e in rx.add_frame(&frame(vec![Some(pk)])) {
            if let TransferEvent::ImageComplete { webp, .. } = e {
                assert_eq!(webp, data);
                done = true;
            }
        }
    }
    assert!(done);
}

#[test]
fn plan_rejects_bad_input() {
    assert!(plan_broadcast(&[], &hdr(0, 1), 0.25).is_err());
    assert!(plan_broadcast(&[1, 2, 3], &hdr(4, 1), 0.25).is_err());
    assert!(plan_broadcast(&[1, 2, 3], &hdr(3, 1), 1.5).is_err());
    let mut h = hdr(3, 1);
    h.profile_id = 99;
    assert!(plan_broadcast(&[1, 2, 3], &h, 0.25).is_err());
    h = hdr(3, 1);
    h.from_call = "bad call!".into();
    assert!(plan_broadcast(&[1, 2, 3], &h, 0.25).is_err());
}

