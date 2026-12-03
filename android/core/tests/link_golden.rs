mod common;
use common::{hex, load_json, to_hex};
use hfcore::link::packets::{self, Packet, PacketType, PACKET_OVERHEAD};
use hfcore::link::{callsign, crc};

#[test]
fn callsigns() {
    let l = load_json("link");
    for c in l["callsigns"].as_array().unwrap() {
        let input = c["input"].as_str().unwrap();
        let norm = callsign::normalize(input).unwrap();
        assert_eq!(norm, c["normalized"].as_str().unwrap());
        let packed = callsign::pack(input);
        assert_eq!(to_hex(&packed), c["packed_hex"].as_str().unwrap());
        assert_eq!(callsign::unpack(&packed), c["unpacked"].as_str().unwrap());
    }
    for bad in l["invalid_callsigns"].as_array().unwrap() {
        let e = callsign::normalize(bad.as_str().unwrap()).unwrap_err();
        assert!(!e.is_empty() && !e.contains('\n'));
    }
}

#[test]
fn crc_values() {
    let l = load_json("link");
    for c in l["crc16"].as_array().unwrap() {
        assert_eq!(crc::crc16(&hex(c["data_hex"].as_str().unwrap())) as u64, c["crc16"].as_u64().unwrap());
    }
}

#[test]
fn packets_roundtrip() {
    let l = load_json("link");
    assert_eq!(PACKET_OVERHEAD, 6);
    for p in l["packets"].as_array().unwrap() {
        let size = p["size"].as_u64().unwrap() as usize;
        let ptype = PacketType::from_u8(p["ptype"].as_u64().unwrap() as u8).unwrap();
        let pkt = Packet {
            ptype,
            transfer_id: p["transfer_id"].as_u64().unwrap() as u8,
            index: p["index"].as_u64().unwrap() as u16,
            payload: hex(p["payload_hex"].as_str().unwrap()),
        };
        let packed = packets::pack(&pkt, size);
        assert_eq!(to_hex(&packed), p["packed_hex"].as_str().unwrap());
        let un = packets::unpack(&packed).unwrap();
        assert_eq!(un.ptype as u8 as u64, p["unpack_ptype"].as_u64().unwrap());
        assert_eq!(un.transfer_id, pkt.transfer_id);
        assert_eq!(un.index, pkt.index);
        assert_eq!(to_hex(&un.payload), p["unpack_payload_hex"].as_str().unwrap());
        let corrupt = hex(p["corrupt_hex"].as_str().unwrap());
        assert_eq!(packets::unpack(&corrupt).is_some(), p["corrupt_unpacks"].as_bool().unwrap());
    }
}

#[test]
fn packet_edge_cases() {
    assert!(packets::unpack(&[1, 2, 3]).is_none());
    // valid CRC but unknown packet type 0
    let body = [0u8, 0, 0, 0];
    let c = crc::crc16(&body);
    let mut raw = body.to_vec();
    raw.extend_from_slice(&c.to_be_bytes());
    assert!(packets::unpack(&raw).is_none());
}
