use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hfstation::config::*;
use serde_json::Value;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("golden").join("config")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("hfstation-config-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn config_matches_python_cases() {
    let expected = parse(&std::fs::read_to_string(golden_dir().join("expected.json")).unwrap());
    let cases = expected.as_object().unwrap();
    assert!(cases.len() >= 50, "fixtures missing: run make_golden.py config");
    for (name, want) in cases {
        let input = parse(&std::fs::read_to_string(golden_dir().join(format!("{name}.json"))).unwrap());
        let got = config_from_value(&input);
        if let Some(err) = want.get("err") {
            let msg = got.as_ref().err().unwrap_or_else(|| panic!("{name}: expected an error"));
            // the one deliberate difference: this app also has the CI-V backend
            let msg = msg.replace("'pmr171', 'civ', ", "'pmr171', ");
            assert_eq!(msg, err.as_str().unwrap(), "{name}");
        } else {
            let (cfg, warnings) = got.unwrap_or_else(|e| panic!("{name}: unexpected error {e}"));
            let mut have = config_to_value(&cfg);
            let mut want_cfg = want["ok"].clone();
            // Python keeps serial_line as written ("rts"); Rust stores the parsed line.
            let line = want_cfg["rig"]["serial_line"].as_str().unwrap().to_uppercase();
            want_cfg["rig"]["serial_line"] = Value::String(line);
            assert_eq!(have["rig"], want_cfg["rig"], "{name}: rig");
            have.as_object_mut().unwrap().remove("rig");
            want_cfg.as_object_mut().unwrap().remove("rig");
            let (h, w) = (have.as_object().unwrap(), want_cfg.as_object().unwrap());
            for (k, wv) in w {
                assert_eq!(h.get(k), Some(wv), "{name}: field {k}");
            }
            assert_eq!(h.len(), w.len(), "{name}: field count");
            let want_warn: Vec<&str> =
                want["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
            assert_eq!(warnings, want_warn, "{name}: warnings");
        }
    }
}

#[test]
fn save_then_python_loads() {
    let Ok(py) = std::env::var("HF_DSSTV_PY") else {
        eprintln!("skipped: HF_DSSTV_PY not set");
        return;
    };
    let dir = temp_dir("py");
    let path = dir.join("sub").join("config.json");
    let cfg = StationConfig {
        callsign: "ZL4DOG".into(),
        audio_in: Some("USB Audio".into()),
        audio_out: Some("3".into()),
        tx_level: 0.7,
        center_hz: 1600.0,
        rig: RigConfig {
            backend: Backend::Pmr171,
            host: "10.0.0.2".into(),
            port: Some(4532),
            serial_port: "COM3".into(),
            serial_line: Line::Dtr,
            serial_invert: true,
            serial_baud: 9600,
            civ_addr: 0xA4,
        },
        ptt_lead_ms: 150,
        ptt_tail_ms: 250,
        default_profile: "FAST".into(),
        redundancy: 0.5,
        auto_accept: false,
        cw_id: true,
        cw_wpm: 25,
        segments_file: Some("x.json".into()),
        rx_dir: "C:/rx".into(),
        mmsstv_dir: Some("C:/m".into()),
        busy_warn_s: 120.5,
        country: Country::NotListed,
        not_listed_ack: true,
    };
    save_config(&cfg, Some(&path)).unwrap();
    assert!(std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
    let script = "import sys, json\nfrom dataclasses import asdict\n\
                  from hf_dsstv.station.config import load_config\n\
                  print(json.dumps(asdict(load_config(sys.argv[1]))))";
    let out = std::process::Command::new(py)
        .current_dir(repo_root())
        .args(["-c", script])
        .arg(&path)
        .output()
        .unwrap();
    assert!(out.status.success(), "python failed: {}", String::from_utf8_lossy(&out.stderr));
    let from_py = parse(&String::from_utf8(out.stdout).unwrap());
    assert_eq!(from_py, config_to_value(&cfg));
    // And Rust reads its own file back.
    let (back, warnings) = load_config(Some(&path)).unwrap();
    assert_eq!(back, cfg);
    assert!(warnings.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saved_file_uses_python_layout() {
    let dir = temp_dir("layout");
    let path = dir.join("config.json");
    save_config(&StationConfig::default(), Some(&path)).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let expected = "{\n  \"callsign\": \"\",\n  \"audio_in\": null,\n  \"audio_out\": null,\n  \
        \"tx_level\": 0.5,\n  \"center_hz\": 1500.0,\n  \"rig\": {\n    \"backend\": \"vox\",\n    \
        \"host\": \"127.0.0.1\",\n    \"port\": null,\n    \"serial_port\": \"\",\n    \
        \"serial_line\": \"RTS\",\n    \"serial_invert\": false,\n    \"serial_baud\": 115200\n  },\n  \
        \"ptt_lead_ms\": 200,\n  \"ptt_tail_ms\": 200,\n  \"default_profile\": \"STANDARD\",\n  \
        \"redundancy\": 0.25,\n  \"auto_accept\": true,\n  \"cw_id\": false,\n  \"cw_wpm\": 20,\n  \
        \"segments_file\": null,\n  \"rx_dir\": \"\",\n  \"mmsstv_dir\": null,\n  \
        \"busy_warn_s\": 300.0,\n  \"country\": \"NZ\",\n  \"not_listed_ack\": false\n}";
    assert_eq!(text, expected);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_file_gives_defaults() {
    let dir = temp_dir("missing");
    let (cfg, warnings) = load_config(Some(&dir.join("nope.json"))).unwrap();
    assert_eq!(cfg, StationConfig::default());
    assert!(warnings.is_empty());
    assert_eq!(cfg.rig.backend, Backend::Vox);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn load_reports_unreadable_json_and_non_object() {
    let dir = temp_dir("badfile");
    let p = dir.join("c.json");
    std::fs::write(&p, "{not json").unwrap();
    assert!(load_config(Some(&p)).is_err());
    std::fs::write(&p, "[1]").unwrap();
    assert_eq!(load_config(Some(&p)).unwrap_err(), "config file must contain a JSON object");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn values_python_accepts_but_rust_types_cannot_hold_are_rejected_cleanly() {
    for (text, key) in [
        (r#"{"ptt_lead_ms": -1}"#, "ptt_lead_ms"),
        (r#"{"cw_wpm": 99999999999}"#, "cw_wpm"),
        (r#"{"rig": {"port": 70000}}"#, "rig.port"),
        (r#"{"rig": {"port": -1}}"#, "rig.port"),
    ] {
        let err = config_from_value(&parse(text)).unwrap_err();
        assert_eq!(err, format!("config key '{key}': value out of range"));
    }
    let err = config_from_value(&parse(r#"{"rig": {"serial_line": "XYZ"}}"#)).unwrap_err();
    assert_eq!(err, "config key 'rig.serial_line': must be RTS or DTR");
}

#[test]
fn default_path_env_override() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var_os("HF_DSSTV_CONFIG");
    std::env::set_var("HF_DSSTV_CONFIG", "somewhere/x.json");
    assert_eq!(default_config_path(), PathBuf::from("somewhere/x.json"));
    std::env::set_var("HF_DSSTV_CONFIG", "");
    let p = default_config_path();
    assert_eq!(p.file_name().unwrap(), "config.json");
    // this app's own file, in a folder of its own inside the Python app's settings folder
    assert_eq!(p.parent().unwrap().file_name().unwrap(), "desktop");
    let old = legacy_config_path();
    assert_eq!(old.file_name().unwrap(), "config.json");
    assert!(old.parent().unwrap().file_name().unwrap().to_string_lossy().eq_ignore_ascii_case("hf_dsstv"));
    assert_eq!(p.parent().unwrap().parent(), old.parent());
    assert_ne!(p, old);
    std::env::remove_var("HF_DSSTV_CONFIG");
    assert_eq!(default_config_path(), p);
    match saved {
        Some(v) => std::env::set_var("HF_DSSTV_CONFIG", v),
        None => {}
    }
}

#[test]
fn load_uses_env_path_when_none_given() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = temp_dir("envload");
    let p = dir.join("e.json");
    std::fs::write(&p, r#"{"cw_id": true}"#).unwrap();
    let saved = std::env::var_os("HF_DSSTV_CONFIG");
    std::env::set_var("HF_DSSTV_CONFIG", &p);
    let (cfg, _) = load_config(None).unwrap();
    match saved {
        Some(v) => std::env::set_var("HF_DSSTV_CONFIG", v),
        None => std::env::remove_var("HF_DSSTV_CONFIG"),
    }
    assert!(cfg.cw_id);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- first-run migration
/// The Python app's file as it writes it (every key, non-default values) plus a key this app
/// does not know.
const OLD_FILE: &str = r#"{
  "callsign": "ZL4DOG",
  "audio_in": "USB Audio CODEC",
  "audio_out": "Speakers (USB Audio CODEC)",
  "tx_level": 0.35,
  "center_hz": 1650.0,
  "rig": {"backend": "flrig", "host": "192.168.1.9", "port": 12345, "serial_port": "COM4",
          "serial_line": "DTR", "serial_invert": true, "serial_baud": 38400},
  "ptt_lead_ms": 250,
  "ptt_tail_ms": 150,
  "default_profile": "FAST",
  "redundancy": 0.4,
  "auto_accept": false,
  "cw_id": true,
  "cw_wpm": 22,
  "segments_file": "D:/radio/segments.json",
  "rx_dir": "D:/radio/received",
  "mmsstv_dir": "C:/MMSSTV",
  "busy_warn_s": 120.0,
  "country": "NZ",
  "not_listed_ack": false,
  "phase2_key": {"a": 1}
}"#;

#[test]
fn migrate_copies_every_value_and_leaves_the_old_file() {
    let dir = temp_dir("migrate");
    let old = dir.join("HF_DSSTV").join("config.json");
    let new = dir.join("HF_DSSTV").join("desktop").join("config.json");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, OLD_FILE).unwrap();

    let m = migrate_config(&old, &new).unwrap();
    assert_eq!(
        m,
        Migration::Copied { from: old.clone(), to: new.clone(), dropped: vec!["unknown config key 'phase2_key' ignored".into()] }
    );
    // the old file is untouched
    assert_eq!(std::fs::read_to_string(&old).unwrap(), OLD_FILE);
    // the new file has the same values as the old one
    let (from_old, _) = load_config(Some(&old)).unwrap();
    let (from_new, warnings) = load_config(Some(&new)).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(from_new, from_old);
    assert_ne!(from_new, StationConfig::default());
    let (o, n) = (parse(OLD_FILE), parse(&std::fs::read_to_string(&new).unwrap()));
    for (k, v) in o.as_object().unwrap() {
        if k != "phase2_key" {
            assert_eq!(n.get(k), Some(v), "{k}");
        }
    }
    assert!(n.get("phase2_key").is_none());
    // a second start finds the new file and does nothing
    assert_eq!(migrate_config(&old, &new).unwrap(), Migration::NotNeeded);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn migrate_never_overwrites_an_existing_new_file() {
    let dir = temp_dir("migrate-exists");
    let (old, new) = (dir.join("old.json"), dir.join("new").join("config.json"));
    std::fs::write(&old, OLD_FILE).unwrap();
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    let mine = r#"{"callsign": "ZL1AAA", "cw_id": false}"#;
    std::fs::write(&new, mine).unwrap();
    assert_eq!(migrate_config(&old, &new).unwrap(), Migration::NotNeeded);
    assert_eq!(std::fs::read_to_string(&new).unwrap(), mine);
    assert_eq!(std::fs::read_to_string(&old).unwrap(), OLD_FILE);
    // even an unusable new file is the user's: never replaced
    std::fs::write(&new, "{ not json").unwrap();
    assert_eq!(migrate_config(&old, &new).unwrap(), Migration::NotNeeded);
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "{ not json");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn migrate_without_an_old_file_or_with_a_bad_one() {
    let dir = temp_dir("migrate-bad");
    let (old, new) = (dir.join("old.json"), dir.join("new").join("config.json"));
    assert_eq!(migrate_config(&old, &new).unwrap(), Migration::NoOldFile);
    assert!(!new.exists());
    // an old file that cannot be read is an error naming both files, never a silent default;
    // nothing is written, so the next start tries again
    for bad in ["{ not json", r#"{"tx_level": "loud"}"#, "[1, 2]"] {
        std::fs::write(&old, bad).unwrap();
        let e = migrate_config(&old, &new).unwrap_err();
        assert!(e.contains(&old.display().to_string()) && e.contains(&new.display().to_string()), "{e}");
        assert!(!new.exists(), "{bad}");
        assert_eq!(std::fs::read_to_string(&old).unwrap(), bad);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn migrate_default_is_off_when_the_env_names_the_file() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved = std::env::var_os("HF_DSSTV_CONFIG");
    std::env::set_var("HF_DSSTV_CONFIG", "somewhere/never-created.json");
    let m = migrate_default_config();
    match saved {
        Some(v) => std::env::set_var("HF_DSSTV_CONFIG", v),
        None => std::env::remove_var("HF_DSSTV_CONFIG"),
    }
    assert_eq!(m.unwrap(), Migration::NotNeeded);
    assert!(!Path::new("somewhere/never-created.json").exists());
}

#[test]
fn effective_rx_dir_defaults_and_expands_home() {
    let mut c = StationConfig::default();
    let d = effective_rx_dir(&c);
    assert!(d.ends_with(Path::new("HF_DSSTV").join("received")));
    c.rx_dir = "C:/pics".into();
    assert_eq!(effective_rx_dir(&c), PathBuf::from("C:/pics"));
    c.rx_dir = "~/pics".into();
    let e = effective_rx_dir(&c);
    assert!(e.ends_with("pics") && !e.to_string_lossy().contains('~'));
}

#[test]
fn civ_backend_and_address_round_trip_and_bad_addresses_are_refused() {
    let v: Value = serde_json::json!({"rig": {"backend": "civ", "serial_port": "COM9", "civ_addr": 136, "serial_baud": 19200}});
    let (c, warnings) = config_from_value(&v).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!((c.rig.backend, c.rig.civ_addr, c.rig.serial_baud), (Backend::Civ, 0x88, 19200));
    let out = config_to_value(&c);
    assert_eq!(out["rig"]["backend"], "civ");
    assert_eq!(out["rig"]["civ_addr"], 136);
    assert_eq!(config_from_value(&out).unwrap().0, c);

    // the other backends never write the key (their files stay as the Python app writes them)
    let mut p = c.clone();
    p.rig.backend = Backend::Pmr171;
    assert!(config_to_value(&p)["rig"].get("civ_addr").is_none());

    let bad: Value = serde_json::json!({"rig": {"backend": "civ", "civ_addr": 256}});
    assert!(config_from_value(&bad).unwrap_err().contains("rig.civ_addr"));
}
