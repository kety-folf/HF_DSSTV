//! The JNI surface (`com.hfdsstv.app.HfCore`), a thin layer over [`crate::api`].
//!
//! Safety design:
//! * Every exported function runs its body through [`guard`] (`catch_unwind`), so a Rust
//!   panic never unwinds into the JVM. A panic becomes `IllegalStateException`
//!   ("internal error: ..."); bad input becomes `IllegalArgumentException`.
//! * `Int` parameters are range-checked before narrowing ([`check_u8`], [`check_u16`]):
//!   `as u8` would wrap 256 to 0 and silently change mode.
//! * Receiver handles are opaque ids into a registry (never raw pointers): ids start at 1 and
//!   are never reused, so a freed, zero or garbage handle is detected: `rxFree` ignores it and
//!   `rxFeed`/`rxSpectrum` throw `IllegalArgumentException`. A receiver is held by `Arc`, so a
//!   free racing a feed cannot free memory in use.
//! * A quiet panic hook logs one line per panic (Android log, or stderr off-device) instead
//!   of the default multi-line backtrace.
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe, UnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock};

use jni::objects::{JByteArray, JClass, JIntArray, JObjectArray, JShortArray, JString};
use jni::sys::{jbyteArray, jdouble, jint, jlong, jshortArray, jstring};
use jni::JNIEnv;

use crate::api::{self, Receiver};

// ------------------------------------------------------------------------------ errors

/// What crosses the boundary as an exception.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JniError {
    /// `IllegalArgumentException`: the caller passed something invalid.
    InvalidArg(String),
    /// `IllegalStateException`: a panic or a JNI failure.
    IllegalState(String),
}

impl JniError {
    pub fn message(&self) -> &str {
        match self {
            JniError::InvalidArg(m) | JniError::IllegalState(m) => m,
        }
    }
}

impl From<String> for JniError {
    fn from(m: String) -> Self {
        JniError::InvalidArg(m)
    }
}

impl From<&str> for JniError {
    fn from(m: &str) -> Self {
        JniError::InvalidArg(m.to_string())
    }
}

impl From<jni::errors::Error> for JniError {
    fn from(e: jni::errors::Error) -> Self {
        JniError::IllegalState(format!("JNI error: {e}"))
    }
}

type JResult<T> = Result<T, JniError>;

static HOOK: Once = Once::new();

fn log_line(msg: &str) {
    #[cfg(target_os = "android")]
    {
        use std::ffi::{c_char, c_int, CString};
        extern "C" {
            fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
        }
        let tag = CString::new("hfcore").unwrap();
        let text = CString::new(msg.replace('\0', " ")).unwrap();
        // SAFETY: both pointers are valid NUL-terminated strings for the call; 6 = ANDROID_LOG_ERROR.
        unsafe {
            __android_log_write(6, tag.as_ptr(), text.as_ptr());
        }
    }
    #[cfg(not(target_os = "android"))]
    eprintln!("hfcore: {msg}");
}

/// Replace the default panic hook (once) with one that logs a single line.
pub fn install_quiet_panic_hook() {
    HOOK.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let loc = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
            log_line(&format!("panic caught at JNI boundary: {} ({loc})", panic_text(info.payload())));
        }));
    });
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Run `f`, turning a panic into `Err(IllegalState("internal error: <message>"))`.
pub fn guard<T>(f: impl FnOnce() -> JResult<T> + UnwindSafe) -> JResult<T> {
    install_quiet_panic_hook();
    match catch_unwind(f) {
        Ok(r) => r,
        Err(p) => Err(JniError::IllegalState(format!("internal error: {}", one_line(&panic_text(p.as_ref()))))),
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Guard `f`; on error throw the matching Java exception and return `default`.
fn run<T>(env: &mut JNIEnv, default: T, f: impl FnOnce(&mut JNIEnv) -> JResult<T>) -> T {
    let r = guard(AssertUnwindSafe(|| f(env)));
    match r {
        Ok(v) => v,
        Err(e) => {
            // If an exception is already pending (JNI call failed), leave it be.
            if !env.exception_check().unwrap_or(false) {
                let class = match e {
                    JniError::InvalidArg(_) => "java/lang/IllegalArgumentException",
                    JniError::IllegalState(_) => "java/lang/IllegalStateException",
                };
                let _ = env.throw_new(class, one_line(e.message()));
            }
            default
        }
    }
}

// ------------------------------------------------------------------------------ range checks

pub fn check_u8(name: &str, v: i32, min: i32, max: i32) -> JResult<u8> {
    if v < min || v > max || v > u8::MAX as i32 {
        return Err(format!("{name} must be {min}-{max}, got {v}").into());
    }
    Ok(v as u8)
}

pub fn check_u16(name: &str, v: i32, min: i32, max: i32) -> JResult<u16> {
    if v < min || v > max || v > u16::MAX as i32 {
        return Err(format!("{name} must be {min}-{max}, got {v}").into());
    }
    Ok(v as u16)
}

// ------------------------------------------------------------------------------ receiver registry

struct Registry {
    next: u64,
    map: HashMap<u64, Arc<Mutex<Receiver>>>,
}

static RECEIVERS: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry() -> MutexGuard<'static, Registry> {
    RECEIVERS
        .get_or_init(|| Mutex::new(Registry { next: 1, map: HashMap::new() }))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn get_receiver(h: i64) -> JResult<Arc<Mutex<Receiver>>> {
    u64::try_from(h)
        .ok()
        .and_then(|id| registry().map.get(&id).cloned())
        .ok_or_else(|| JniError::InvalidArg("invalid or freed receiver handle".into()))
}

fn lock_rx(rx: &Mutex<Receiver>) -> JResult<MutexGuard<'_, Receiver>> {
    rx.lock().map_err(|_| JniError::IllegalState("receiver is unusable after an internal error; free it".into()))
}

/// Create a receiver; returns its handle (> 0).
pub fn rx_new(rate_in: i32, center_hz: f64) -> JResult<i64> {
    let rate = u32::try_from(rate_in).map_err(|_| JniError::from(format!("input rate {rate_in} Hz must be positive")))?;
    let rx = Receiver::new(rate, center_hz)?;
    let mut reg = registry();
    let id = reg.next;
    reg.next += 1;
    reg.map.insert(id, Arc::new(Mutex::new(rx)));
    Ok(id as i64)
}

/// Feed PCM; returns the events as a JSON array.
pub fn rx_feed(h: i64, pcm: &[i16]) -> JResult<String> {
    let rx = get_receiver(h)?;
    let mut g = lock_rx(&rx)?;
    Ok(api::events_to_json(&g.feed(pcm)))
}

pub fn rx_spectrum(h: i64) -> JResult<Vec<u8>> {
    let rx = get_receiver(h)?;
    let mut g = lock_rx(&rx)?;
    Ok(g.take_spectrum())
}

/// Free a receiver; a zero, unknown or already-freed handle is a no-op.
pub fn rx_free(h: i64) {
    if let Ok(id) = u64::try_from(h) {
        let removed = registry().map.remove(&id);
        drop(removed); // dropped outside the registry lock
    }
}

/// Number of live receivers (tests).
pub fn live_receivers() -> usize {
    registry().map.len()
}

// ------------------------------------------------------------------------------ exports

fn read_bytes_array(env: &mut JNIEnv, parts: &JObjectArray) -> JResult<Vec<Vec<u8>>> {
    let n = env.get_array_length(parts)?;
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let el = env.get_object_array_element(parts, i)?;
        if el.is_null() {
            return Err(format!("parts[{i}] is null").into());
        }
        let el = JByteArray::from(el);
        out.push(env.convert_byte_array(&el)?);
        env.delete_local_ref(el)?;
    }
    Ok(out)
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_buildBroadcast<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    parts: JObjectArray<'l>,
    from_call: JString<'l>,
    profile: jint,
    width: jint,
    height: jint,
    strip_rows: jint,
    redundancy_pct: jint,
    center_hz: jdouble,
    out_rate: jint,
) -> jshortArray {
    run(&mut env, std::ptr::null_mut(), |env| {
        let parts = read_bytes_array(env, &parts)?;
        if from_call.is_null() {
            return Err("fromCall is null".into());
        }
        let call: String = env.get_string(&from_call)?.into();
        let profile = check_u8("profile", profile, 0, 255)?;
        let width = check_u16("width", width, 1, 65535)?;
        let height = check_u16("height", height, 1, 65535)?;
        let strip_rows = check_u8("stripRows", strip_rows, 0, 255)?;
        let redundancy = check_u8("redundancyPct", redundancy_pct, 0, 100)?;
        let out_rate =
            u32::try_from(out_rate).map_err(|_| JniError::from(format!("outRate {out_rate} must be positive")))?;
        let pcm = api::build_broadcast(&parts, &call, profile, width, height, strip_rows, redundancy, center_hz, out_rate)?;
        let arr = env.new_short_array(pcm.len() as jint)?;
        env.set_short_array_region(&arr, 0, &pcm)?;
        Ok(arr.into_raw())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_estimateAirtime<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    part_sizes: JIntArray<'l>,
    profile: jint,
    redundancy_pct: jint,
) -> jdouble {
    run(&mut env, 0.0, |env| {
        let n = env.get_array_length(&part_sizes)? as usize;
        let mut raw = vec![0i32; n];
        env.get_int_array_region(&part_sizes, 0, &mut raw)?;
        let mut sizes = Vec::with_capacity(n);
        for v in raw {
            sizes.push(usize::try_from(v).map_err(|_| JniError::from(format!("part size {v} is negative")))?);
        }
        let profile = check_u8("profile", profile, 0, 255)?;
        let redundancy = check_u8("redundancyPct", redundancy_pct, 0, 100)?;
        Ok(api::estimate_airtime(&sizes, profile, redundancy)?)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_rxNew<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    rate_in: jint,
    center_hz: jdouble,
) -> jlong {
    run(&mut env, 0, |_| rx_new(rate_in, center_hz))
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_rxFeed<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    h: jlong,
    pcm: JShortArray<'l>,
    n: jint,
) -> jstring {
    run(&mut env, std::ptr::null_mut(), |env| {
        let len = env.get_array_length(&pcm)?;
        if n < 0 || n > len {
            return Err(format!("n must be 0-{len}, got {n}").into());
        }
        let mut buf = vec![0i16; n as usize];
        env.get_short_array_region(&pcm, 0, &mut buf)?;
        let json = rx_feed(h, &buf)?;
        Ok(env.new_string(json)?.into_raw())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_rxSpectrum<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    h: jlong,
) -> jbyteArray {
    run(&mut env, std::ptr::null_mut(), |env| {
        let rows = rx_spectrum(h)?;
        Ok(env.byte_array_from_slice(&rows)?.into_raw())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_rxFree<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, h: jlong) {
    run(&mut env, (), |_| {
        rx_free(h);
        Ok(())
    })
}
