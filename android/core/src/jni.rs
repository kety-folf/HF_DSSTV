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

// ------------------------------------------------------------------------------ connected-mode driver

use base64::Engine as _;
use serde_json::{json, Value};

use crate::link::callsign::normalize;
use crate::picture::transfer::ImageHeader;
use crate::session::actions::SessionEvent;
use crate::session::arq_config::ArqConfig;
use crate::session::driver::{ArqDriver, DriverCommand, DriverConfig};
use crate::session::profile_select::Family;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriverConfigJson {
    my_call: String,
    auto_accept: bool,
    cw_id: bool,
    cw_wpm: u32,
    tx_level: f64,
    center_hz: f64,
    rate: u32,
}

/// Parse and validate the driver's JSON config. Invalid values are argument errors.
pub fn parse_driver_config(json: &str) -> JResult<DriverConfig> {
    let c: DriverConfigJson =
        serde_json::from_str(json).map_err(|e| JniError::from(format!("bad driver config: {e}")))?;
    let my_call = normalize(&c.my_call).map_err(JniError::from)?;
    if c.rate == 0 || c.rate % 8000 != 0 || c.rate > 192_000 {
        return Err(format!("rate {} must be a multiple of 8000 (8000-192000)", c.rate).into());
    }
    if !c.center_hz.is_finite() || c.center_hz <= 0.0 || c.center_hz >= 4000.0 {
        return Err(format!("centerHz {} must be between 0 and 4000", c.center_hz).into());
    }
    if !c.tx_level.is_finite() || !(0.0..=1.0).contains(&c.tx_level) {
        return Err(format!("txLevel {} must be 0-1", c.tx_level).into());
    }
    if c.cw_wpm == 0 || c.cw_wpm > 60 {
        return Err(format!("cwWpm {} must be 1-60", c.cw_wpm).into());
    }
    Ok(DriverConfig {
        my_call,
        auto_accept: c.auto_accept,
        cw_id: c.cw_id,
        cw_wpm: c.cw_wpm,
        tx_level: c.tx_level,
        center_hz: c.center_hz,
        rate: c.rate,
        arq: ArqConfig::default(),
    })
}

fn family_of(v: i32) -> JResult<Family> {
    match v {
        0 => Ok(Family::A),
        1 => Ok(Family::B),
        _ => Err(format!("family must be 0 (A) or 1 (B), got {v}").into()),
    }
}

fn secs(now_ms: f64) -> JResult<f64> {
    if !now_ms.is_finite() || now_ms < 0.0 {
        return Err(format!("time {now_ms} ms must be finite and not negative").into());
    }
    Ok(now_ms / 1000.0)
}

fn header_json(h: &ImageHeader) -> Value {
    json!({
        "fromCall": h.from_call,
        "toCall": h.to_call,
        "transferId": h.transfer_id,
        "profileId": h.profile_id,
        "width": h.width,
        "height": h.height,
        "length": h.length,
        "stripIndex": h.strip_index,
        "stripCount": h.strip_count,
    })
}

/// One driver command as JSON. A Play's PCM is kept in `pcm` until the host takes it.
pub fn encode_command(cmd: DriverCommand, pcm: &mut HashMap<u64, Vec<i16>>) -> Value {
    match cmd {
        DriverCommand::Play { over_id, pcm: samples, rate, kind } => {
            let n = samples.len();
            pcm.insert(over_id, samples);
            json!({"type": "play", "overId": over_id, "rate": rate, "kind": kind, "samples": n})
        }
        DriverCommand::StopTx => json!({"type": "stop_tx"}),
        DriverCommand::Incoming { from } => json!({"type": "incoming", "from": from}),
        DriverCommand::Log(message) => json!({"type": "log", "message": message}),
        DriverCommand::Received { header, webp } => json!({
            "type": "received",
            "header": header_json(&header),
            "webp": base64::engine::general_purpose::STANDARD.encode(&webp),
        }),
        DriverCommand::Event(ev) => match ev {
            SessionEvent::StateChanged { state, detail } => {
                json!({"type": "state", "state": state, "detail": detail})
            }
            SessionEvent::Progress { received, needed } => {
                json!({"type": "progress", "received": received, "needed": needed})
            }
            SessionEvent::Completed { header } => json!({"type": "completed", "header": header_json(&header)}),
            SessionEvent::Failed { reason } => json!({"type": "failed", "reason": reason}),
        },
    }
}

struct DriverEntry {
    drv: ArqDriver,
    pcm: HashMap<u64, Vec<i16>>,
}

struct DriverRegistry {
    next: u64,
    map: HashMap<u64, Arc<Mutex<DriverEntry>>>,
}

static DRIVERS: OnceLock<Mutex<DriverRegistry>> = OnceLock::new();

fn drivers() -> MutexGuard<'static, DriverRegistry> {
    DRIVERS
        .get_or_init(|| Mutex::new(DriverRegistry { next: 1, map: HashMap::new() }))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn get_driver(h: i64) -> JResult<Arc<Mutex<DriverEntry>>> {
    u64::try_from(h)
        .ok()
        .and_then(|id| drivers().map.get(&id).cloned())
        .ok_or_else(|| JniError::InvalidArg("invalid or freed driver handle".into()))
}

fn lock_driver(d: &Mutex<DriverEntry>) -> JResult<MutexGuard<'_, DriverEntry>> {
    d.lock().map_err(|_| JniError::IllegalState("driver is unusable after an internal error; free it".into()))
}

/// Create a connected-mode driver from its JSON config; returns its handle (> 0).
pub fn arq_new(config_json: &str) -> JResult<i64> {
    let cfg = parse_driver_config(config_json)?;
    let mut reg = drivers();
    let id = reg.next;
    reg.next += 1;
    reg.map.insert(id, Arc::new(Mutex::new(DriverEntry { drv: ArqDriver::new(cfg), pcm: HashMap::new() })));
    Ok(id as i64)
}

/// Start a caller session. `family`: 0 = A, 1 = B.
pub fn arq_connect(
    h: i64,
    call: &str,
    webp: &[u8],
    width: i32,
    height: i32,
    family: i32,
    now_ms: f64,
) -> JResult<()> {
    let d = get_driver(h)?;
    let w = check_u16("width", width, 1, 65535)?;
    let hh = check_u16("height", height, 1, 65535)?;
    let fam = family_of(family)?;
    let now = secs(now_ms)?;
    let mut g = lock_driver(&d)?;
    g.drv.connect(call, webp.to_vec(), w, hh, fam, now).map_err(JniError::from)
}

/// Move the frames and audio the receiver decoded into the driver (see
/// `api::Receiver::keep_for_driver`). Audio is decoded once, in Rust.
pub fn arq_on_rx(h: i64, rx: i64, now_ms: f64) -> JResult<()> {
    let d = get_driver(h)?;
    let r = get_receiver(rx)?;
    let now = secs(now_ms)?;
    let (frames, audio) = {
        let mut rg = lock_rx(&r)?;
        (rg.take_frames(), rg.take_audio())
    };
    let mut g = lock_driver(&d)?;
    g.drv.on_rx_audio(&audio);
    g.drv.on_frames(&frames, now);
    Ok(())
}

/// Over `over_id` has finished playing. Stale or invalid ids are ignored by the driver.
pub fn arq_on_played(h: i64, over_id: i64, now_ms: f64) -> JResult<()> {
    let d = get_driver(h)?;
    let now = secs(now_ms)?;
    let id = u64::try_from(over_id).unwrap_or(0); // 0 is never issued
    lock_driver(&d)?.drv.on_played(id, now);
    Ok(())
}

pub fn arq_accept(h: i64, now_ms: f64) -> JResult<()> {
    let d = get_driver(h)?;
    let now = secs(now_ms)?;
    lock_driver(&d)?.drv.accept(now);
    Ok(())
}

pub fn arq_decline(h: i64, now_ms: f64) -> JResult<()> {
    let d = get_driver(h)?;
    let now = secs(now_ms)?;
    lock_driver(&d)?.drv.decline(now);
    Ok(())
}

pub fn arq_abort(h: i64, now_ms: f64) -> JResult<()> {
    let d = get_driver(h)?;
    let now = secs(now_ms)?;
    lock_driver(&d)?.drv.abort(now);
    Ok(())
}

/// Timers and session steps up to `now_ms`; the commands as a JSON array.
pub fn arq_poll(h: i64, now_ms: f64) -> JResult<String> {
    let d = get_driver(h)?;
    let now = secs(now_ms)?;
    let mut g = lock_driver(&d)?;
    let cmds = g.drv.poll(now);
    let arr: Vec<Value> = cmds.into_iter().map(|c| encode_command(c, &mut g.pcm)).collect();
    Ok(Value::Array(arr).to_string())
}

/// The PCM of a Play (removed once taken). Empty when unknown or already taken.
pub fn arq_take_pcm(h: i64, over_id: i64) -> JResult<Vec<i16>> {
    let d = get_driver(h)?;
    let id = u64::try_from(over_id).unwrap_or(0);
    let mut g = lock_driver(&d)?;
    Ok(g.pcm.remove(&id).unwrap_or_default())
}

/// `null`, or `{"role","state","peer"}` of the active session.
pub fn arq_state(h: i64) -> JResult<String> {
    let d = get_driver(h)?;
    let g = lock_driver(&d)?;
    Ok(match g.drv.state() {
        None => "null".into(),
        Some((role, state, peer)) => json!({"role": role, "state": state, "peer": peer}).to_string(),
    })
}

/// Free a driver; a zero, unknown or already-freed handle is a no-op.
pub fn arq_free(h: i64) {
    if let Ok(id) = u64::try_from(h) {
        let removed = drivers().map.remove(&id);
        drop(removed);
    }
}

/// Opt a receiver into the driver hand-off (idempotent).
pub fn rx_keep_for_driver(h: i64) -> JResult<()> {
    let rx = get_receiver(h)?;
    lock_rx(&rx)?.keep_for_driver();
    Ok(())
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_rxKeepForDriver<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, h: jlong) {
    run(&mut env, (), |_| rx_keep_for_driver(h))
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqNew<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    config_json: JString<'l>,
) -> jlong {
    run(&mut env, 0, |env| {
        let s: String = env.get_string(&config_json)?.into();
        arq_new(&s)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqConnect<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    h: jlong,
    call: JString<'l>,
    webp: JByteArray<'l>,
    width: jint,
    height: jint,
    family: jint,
    now_ms: jdouble,
) {
    run(&mut env, (), |env| {
        let call: String = env.get_string(&call)?.into();
        let bytes = env.convert_byte_array(&webp)?;
        arq_connect(h, &call, &bytes, width, height, family, now_ms)
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqOnRx<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    h: jlong,
    rx: jlong,
    now_ms: jdouble,
) {
    run(&mut env, (), |_| arq_on_rx(h, rx, now_ms))
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqOnPlayed<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    h: jlong,
    over_id: jlong,
    now_ms: jdouble,
) {
    run(&mut env, (), |_| arq_on_played(h, over_id, now_ms))
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqAccept<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, h: jlong, now_ms: jdouble) {
    run(&mut env, (), |_| arq_accept(h, now_ms))
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqDecline<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, h: jlong, now_ms: jdouble) {
    run(&mut env, (), |_| arq_decline(h, now_ms))
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqAbort<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, h: jlong, now_ms: jdouble) {
    run(&mut env, (), |_| arq_abort(h, now_ms))
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqPoll<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    h: jlong,
    now_ms: jdouble,
) -> jstring {
    run(&mut env, std::ptr::null_mut(), |env| {
        let s = arq_poll(h, now_ms)?;
        Ok(env.new_string(s)?.into_raw())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqTakePcm<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    h: jlong,
    over_id: jlong,
) -> jshortArray {
    run(&mut env, std::ptr::null_mut(), |env| {
        let v = arq_take_pcm(h, over_id)?;
        let arr = env.new_short_array(v.len() as jint)?;
        env.set_short_array_region(&arr, 0, &v)?;
        Ok(arr.into_raw())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqState<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, h: jlong) -> jstring {
    run(&mut env, std::ptr::null_mut(), |env| {
        let s = arq_state(h)?;
        Ok(env.new_string(s)?.into_raw())
    })
}

#[no_mangle]
pub extern "system" fn Java_com_hfdsstv_app_HfCore_arqFree<'l>(mut env: JNIEnv<'l>, _class: JClass<'l>, h: jlong) {
    run(&mut env, (), |_| {
        arq_free(h);
        Ok(())
    })
}
