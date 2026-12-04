//! Parity with Python `hf_dsstv.session.{arq_config, profile_select, rate}` (fixture: session.json).
mod common;
use common::load_json;
use hfcore::picture::transfer::ImageHeader;
use hfcore::session::arq_config::ArqConfig;
use hfcore::session::profile_select::{
    allowed_profiles, choose_profile, family_name_of, offer_max_profile_id, offered_family,
    ladder, Family, DEFAULT_THRESHOLDS,
};
use hfcore::session::rate::{family_of, RateSelector, LADDER};

const TOL: f64 = 1e-9;

fn close(a: f64, b: f64, what: &str) {
    assert!((a - b).abs() <= TOL, "{what}: rust {a} python {b}");
}

fn cfg_from(kw: &serde_json::Value) -> ArqConfig {
    let mut c = ArqConfig::default();
    for (k, v) in kw.as_object().unwrap() {
        let f = v.as_f64().unwrap();
        match k.as_str() {
            "connect_wait_s" => c.connect_wait_s = Some(f),
            "silence_s" => c.silence_s = Some(f),
            "ack_wait_s" => c.ack_wait_s = Some(f),
            "linger_s" => c.linger_s = Some(f),
            "idle_s" => c.idle_s = Some(f),
            "rx_latency_s" => c.rx_latency_s = f,
            "rx_latency_single_s" => c.rx_latency_single_s = f,
            "turnaround_s" => c.turnaround_s = f,
            "max_missed_acks" => c.max_missed_acks = f as u32,
            other => panic!("unmapped field {other}"),
        }
    }
    c
}

#[test]
fn resolved_timings_match_python() {
    let fx = load_json("session");
    for case in fx["timings"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let t = cfg_from(&case["config"]).resolved();
        let want = &case["resolved"];
        close(t.frame_s, want["frame_s"].as_f64().unwrap(), name);
        close(t.connect_wait_s, want["connect_wait_s"].as_f64().unwrap(), name);
        close(t.silence_s, want["silence_s"].as_f64().unwrap(), name);
        close(t.ack_wait_s, want["ack_wait_s"].as_f64().unwrap(), name);
        close(t.linger_s, want["linger_s"].as_f64().unwrap(), name);
        close(t.idle_s, want["idle_s"].as_f64().unwrap(), name);
        close(t.pending_s, want["pending_s"].as_f64().unwrap(), name);
    }
}

/// The Python golden lists 12 rejected configs. `margin_packets: -1` is not representable here
/// (the field is u32), so the other 11 are checked by value.
#[test]
fn invalid_configs_are_rejected() {
    let fx = load_json("session");
    assert_eq!(fx["invalid_configs"].as_array().unwrap().len(), 12);
    assert!(ArqConfig::default().validate().is_ok());
    let bad = [
        ArqConfig { connect_attempts: 0, ..Default::default() },
        ArqConfig { burst_frames: 0, ..Default::default() },
        ArqConfig { max_missed_acks: 0, ..Default::default() },
        ArqConfig { max_burst_frames: 0, ..Default::default() },
        ArqConfig { transfer_timeout_s: 0.0, ..Default::default() },
        ArqConfig { pending_s: f64::INFINITY, ..Default::default() },
        ArqConfig { timeout_redundancy: 1.5, ..Default::default() },
        ArqConfig { timeout_airtime_factor: -1.0, ..Default::default() },
        ArqConfig { rx_latency_s: -0.1, ..Default::default() },
        ArqConfig { connect_wait_s: Some(0.0), ..Default::default() },
        ArqConfig { idle_s: Some(-3.0), ..Default::default() },
    ];
    for c in &bad {
        assert!(c.validate().is_err(), "accepted {c:?}");
    }
}

#[test]
fn transfer_timeouts_match_python() {
    let fx = load_json("session");
    for case in fx["timeouts"].as_array().unwrap() {
        let n = case["n_bytes"].as_u64().unwrap() as usize;
        let pid = case["profile_id"].as_u64().unwrap() as u8;
        let header = ImageHeader {
            from_call: "NOCALL".into(),
            to_call: "CQ".into(),
            transfer_id: 0,
            profile_id: pid,
            width: 320,
            height: 240,
            length: n as u32,
            strip_index: 0,
            strip_count: 0,
        };
        let cfg = if case["config"] == "high_base" {
            ArqConfig { transfer_timeout_s: 5000.0, ..Default::default() }
        } else {
            ArqConfig::default()
        };
        close(cfg.transfer_timeout_for(n, &header), case["timeout_s"].as_f64().unwrap(), "timeout");
    }
}

#[test]
fn choose_profile_matches_python() {
    let fx = load_json("session");
    for case in fx["choose"].as_array().unwrap() {
        let snr = case["snr"].as_f64().unwrap();
        let mx = case["max_profile_id"].as_i64().unwrap() as i32;
        let got = choose_profile(snr, &DEFAULT_THRESHOLDS, mx).name;
        assert_eq!(got, case["profile"].as_str().unwrap(), "snr {snr} offer {mx}");
    }
}

#[test]
fn offers_and_families_match_python() {
    let fx = load_json("session");
    for (key, want) in fx["offers"].as_object().unwrap() {
        let mx: i32 = key.parse().unwrap();
        let fam = |f: Family| if f == Family::A { "A" } else { "B" };
        assert_eq!(fam(offered_family(mx)), want["family"].as_str().unwrap(), "offer {mx}");
        let allowed = allowed_profiles(mx);
        for (name, names) in want["allowed"].as_object().unwrap() {
            let f = if name == "A" { Family::A } else { Family::B };
            let (_, rungs) = allowed.iter().find(|(x, _)| *x == f).expect("family present");
            let got: Vec<&str> = rungs.iter().map(|p| p.name).collect();
            let exp: Vec<&str> = names.as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
            assert_eq!(got, exp, "offer {mx} family {name}");
        }
        assert_eq!(allowed.len(), want["allowed"].as_object().unwrap().len());
    }
    for (name, ids) in fx["offer_ids"].as_object().unwrap() {
        let f = if name == "A" { Family::A } else { Family::B };
        assert_eq!(offer_max_profile_id(f) as u64, ids.as_u64().unwrap());
    }
    for (name, rungs) in fx["families"].as_object().unwrap() {
        let f = if name == "A" { Family::A } else { Family::B };
        let got: Vec<&str> = ladder(f).to_vec();
        let exp: Vec<&str> = rungs.as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(got, exp);
    }
    for (profile, fam) in fx["family_of"].as_object().unwrap() {
        let f = family_name_of(profile).unwrap();
        assert_eq!(if f == Family::A { "A" } else { "B" }, fam.as_str().unwrap());
        assert!(family_of(profile).unwrap().contains(&profile.as_str()));
    }
}

#[test]
fn rate_sequences_match_python() {
    let fx = load_json("session");
    for case in fx["rate"].as_array().unwrap() {
        let start = case["start"].as_str().unwrap();
        let ladder: &'static [&'static str] = match case["ladder"].as_str().unwrap() {
            "LADDER" => &LADDER,
            "A" => ladder(Family::A),
            _ => ladder(Family::B),
        };
        let mut sel = RateSelector::new(start, ladder).unwrap();
        let snrs = case["snrs"].as_array().unwrap();
        let names = case["names"].as_array().unwrap();
        for (s, want) in snrs.iter().zip(names) {
            let got = sel.on_feedback(s.as_f64().unwrap()).name;
            assert_eq!(got, want.as_str().unwrap(), "{start} at {s}");
        }
    }
}
