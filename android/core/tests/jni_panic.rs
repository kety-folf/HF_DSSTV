#![cfg(feature = "jni")]
//! The JNI layer's non-JVM parts: panic guard, range checks, receiver handle registry.
use hfcore::jni::{self, JniError};

#[test]
fn panic_becomes_internal_error() {
    let r: Result<i32, JniError> = jni::guard(|| {
        let v: Vec<i32> = Vec::new();
        Ok(v[3])
    });
    match r {
        Err(JniError::IllegalState(m)) => assert!(m.starts_with("internal error: "), "{m}"),
        other => panic!("expected IllegalState, got {other:?}"),
    }
    let r: Result<(), JniError> = jni::guard(|| panic!("boom {}", 7));
    assert_eq!(r, Err(JniError::IllegalState("internal error: boom 7".into())));
}

#[test]
fn guard_passes_results_through() {
    assert_eq!(jni::guard(|| Ok(5)), Ok(5));
    assert_eq!(jni::guard::<()>(|| Err("bad".into())), Err(JniError::InvalidArg("bad".into())));
}

#[test]
fn narrowing_is_range_checked() {
    assert_eq!(jni::check_u8("stripRows", 255, 0, 255).unwrap(), 255);
    assert!(matches!(jni::check_u8("stripRows", 256, 0, 255), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::check_u8("stripRows", -1, 0, 255), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::check_u8("redundancyPct", 101, 0, 100), Err(JniError::InvalidArg(_))));
    assert_eq!(jni::check_u16("width", 65535, 1, 65535).unwrap(), 65535);
    assert!(matches!(jni::check_u16("width", 65536, 1, 65535), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::check_u16("height", 0, 1, 65535), Err(JniError::InvalidArg(_))));
}

#[test]
fn receiver_handles() {
    // rate not a multiple of 8000 is an argument error
    assert!(matches!(jni::rx_new(44100, 1500.0), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::rx_new(-48000, 1500.0), Err(JniError::InvalidArg(_))));

    let h = jni::rx_new(48000, 1500.0).unwrap();
    assert!(h > 0);
    let json = jni::rx_feed(h, &vec![0i16; 4800]).unwrap();
    assert_eq!(json, "[]");
    let _ = jni::rx_spectrum(h).unwrap();

    jni::rx_free(h);
    jni::rx_free(h); // double free: no-op
    jni::rx_free(0); // zero: no-op
    jni::rx_free(-5); // garbage: no-op
    jni::rx_free(i64::MAX);
    assert!(matches!(jni::rx_feed(h, &[0i16; 8]), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::rx_spectrum(h), Err(JniError::InvalidArg(_))));

    // a freed handle is never reused
    let h2 = jni::rx_new(48000, 1500.0).unwrap();
    assert_ne!(h, h2);
    jni::rx_free(h2);
}

#[test]
fn arq_calls_with_freed_or_bad_handles_never_panic() {
    let cfg = r#"{"myCall":"K1ABC","autoAccept":true,"cwId":false,"cwWpm":20,"txLevel":0.5,"centerHz":1500.0,"rate":8000}"#;
    // bad configs are argument errors
    assert!(matches!(jni::arq_new("not json"), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_new(&cfg.replace("8000", "44100")), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_new(&cfg.replace("0.5", "1.5")), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_new(&cfg.replace("K1ABC", "")), Err(JniError::InvalidArg(_))));

    let h = jni::arq_new(cfg).unwrap();
    assert!(h > 0);
    assert_eq!(jni::arq_poll(h, 0.0).unwrap(), "[]");
    assert_eq!(jni::arq_state(h).unwrap(), "null");
    assert!(jni::arq_take_pcm(h, 1).unwrap().is_empty());
    // bad arguments on a live handle
    assert!(matches!(jni::arq_connect(h, "K2DEF", &[1, 2], 0, 8, 0, 0.0), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_connect(h, "K2DEF", &[1, 2], 8, 8, 7, 0.0), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_connect(h, "K2DEF", &[1, 2], 8, 8, 1, f64::NAN), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_connect(h, "bad call!", &[1, 2], 8, 8, 1, 0.0), Err(JniError::InvalidArg(_))));
    // stale over ids are ignored, not errors
    jni::arq_on_played(h, -3, 0.0).unwrap();
    jni::arq_on_played(h, 999, 0.0).unwrap();
    jni::arq_accept(h, 0.0).unwrap();
    jni::arq_abort(h, 0.0).unwrap();

    jni::arq_free(h);
    jni::arq_free(h); // double free: no-op
    jni::arq_free(0);
    jni::arq_free(-9);
    assert!(matches!(jni::arq_poll(h, 0.0), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_state(h), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_take_pcm(h, 1), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_on_played(h, 1, 0.0), Err(JniError::InvalidArg(_))));
    assert!(matches!(jni::arq_on_rx(h, 1, 0.0), Err(JniError::InvalidArg(_))));
}

#[test]
fn arq_receiver_hand_off_goes_through_the_registry() {
    let cfg = r#"{"myCall":"K1ABC","autoAccept":true,"cwId":false,"cwWpm":20,"txLevel":0.5,"centerHz":1500.0,"rate":48000}"#;
    let d = jni::arq_new(cfg).unwrap();
    let rx = jni::rx_new(48000, 1500.0).unwrap();
    jni::rx_keep_for_driver(rx).unwrap();
    jni::arq_on_rx(d, rx, 0.0).unwrap();
    assert_eq!(jni::arq_poll(d, 0.0).unwrap(), "[]");
    jni::rx_free(rx);
    assert!(matches!(jni::rx_keep_for_driver(rx), Err(JniError::InvalidArg(_))));
    jni::arq_free(d);
}
