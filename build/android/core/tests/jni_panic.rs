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
