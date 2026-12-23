//! JNI bridge for AnimeTV's Android shell (`AnesaCore.java`).
//!
//! Enabled by the `jni` feature. Every native method takes a handle returned by
//! `nativeInit`; calls are executed on the core's Tokio runtime and returned as
//! a JSON envelope (`{"ok":true,"value":...}` or `{"ok":false,"error":"..."}`).
//! Events are drained through `nativePollEvent` by a dedicated Java thread.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use jni::objects::{JClass, JObject, JString};
use jni::sys::{jlong, jstring};
use jni::JNIEnv;
use serde_json::{json, Value};
use tokio::runtime::Runtime;
use tokio::sync::broadcast;

use crate::core::{Core, CoreConfig, CoreEvent};

struct NativeCore {
    runtime: Runtime,
    core: Arc<Core>,
    events: tokio::sync::Mutex<broadcast::Receiver<CoreEvent>>,
}

static REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<NativeCore>>>> = OnceLock::new();
static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

fn registry() -> &'static Mutex<HashMap<u64, Arc<NativeCore>>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn jstring_to_string(env: &mut JNIEnv, value: &JString) -> Result<String, String> {
    if value.is_null() {
        return Ok(String::new());
    }
    env.get_string(value)
        .map(|text| text.into())
        .map_err(|error| format!("Invalid JNI string: {error}"))
}

fn new_jstring(env: &mut JNIEnv, value: &str) -> jstring {
    match env.new_string(value) {
        Ok(text) => text.into_raw(),
        Err(error) => {
            log::error!("JNI new_string failed: {error}");
            std::ptr::null_mut()
        }
    }
}

fn error_envelope(error: impl Into<String>) -> String {
    json!({ "ok": false, "error": error.into() }).to_string()
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

fn success_envelope(value: Value) -> String {
    json!({ "ok": true, "value": value }).to_string()
}

fn lookup(handle: jlong) -> Result<Arc<NativeCore>, String> {
    if handle <= 0 {
        return Err("Invalid core handle".into());
    }
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&(handle as u64))
        .cloned()
        .ok_or_else(|| "Core is not running".to_string())
}

fn throw(env: &mut JNIEnv, message: &str) {
    let _ = env.throw_new("java/lang/IllegalStateException", message);
}

/// `static native long nativeInit(String configDir, String dataDir, String downloadDir, String doh)`
#[no_mangle]
pub extern "system" fn Java_com_amarullz_androidtv_animetvjmto_AnesaCore_nativeInit(
    mut env: JNIEnv,
    _class: JClass,
    config_dir: JString,
    data_dir: JString,
    download_dir: JString,
    doh: JString,
) -> jlong {
    /* The Java side should hold one core; refuse unbounded growth if
       nativeInit is called without nativeShutdown. */
    if registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .len()
        >= 8
    {
        throw(&mut env, "Too many active torrent cores");
        return 0;
    }
    let config_dir = match jstring_to_string(&mut env, &config_dir) {
        Ok(value) => value,
        Err(error) => {
            throw(&mut env, &error);
            return 0;
        }
    };
    let data_dir = match jstring_to_string(&mut env, &data_dir) {
        Ok(value) => value,
        Err(error) => {
            throw(&mut env, &error);
            return 0;
        }
    };
    let download_dir = match jstring_to_string(&mut env, &download_dir) {
        Ok(value) => value,
        Err(error) => {
            throw(&mut env, &error);
            return 0;
        }
    };
    let doh = match jstring_to_string(&mut env, &doh) {
        Ok(value) if value.trim().is_empty() => None,
        Ok(value) => Some(value),
        Err(error) => {
            throw(&mut env, &error);
            return 0;
        }
    };

    if config_dir.trim().is_empty() || data_dir.trim().is_empty() || download_dir.trim().is_empty() {
        throw(&mut env, "configDir, dataDir and downloadDir are required");
        return 0;
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("anesa-core")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            throw(&mut env, &format!("Failed to create runtime: {error}"));
            return 0;
        }
    };

    let config = CoreConfig {
        config_dir: config_dir.into(),
        data_dir: data_dir.into(),
        download_dir: download_dir.into(),
        doh,
    };
    let started = catch_unwind(AssertUnwindSafe(|| runtime.block_on(Core::start(config))));
    let core = match started {
        Ok(Ok(core)) => core,
        Ok(Err(error)) => {
            runtime.shutdown_background();
            throw(&mut env, &format!("Failed to start core: {error}"));
            return 0;
        }
        Err(payload) => {
            let message = panic_message(payload);
            log::error!("Core startup panicked: {message}");
            runtime.shutdown_background();
            throw(&mut env, &format!("Torrent core error: {message}"));
            return 0;
        }
    };
    let events = core.subscribe();
    let native = Arc::new(NativeCore {
        runtime,
        core,
        events: tokio::sync::Mutex::new(events),
    });

    let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
    registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(handle, native);
    handle as jlong
}

/// Compile-time check for the jni 0.22 API used by `nativeInitTls` (the
/// Android call itself is cfg-gated).
#[allow(dead_code)]
fn jni22_bridge_compile_check(
    raw_env: *mut jni22::sys::JNIEnv,
    raw_context: jni22::sys::jobject,
) {
    let mut unowned = unsafe { jni22::EnvUnowned::from_raw(raw_env) };
    let _ = unowned.with_env_no_catch(|env| -> Result<(), jni22::errors::Error> {
        let _context = unsafe { jni22::objects::JObject::from_raw(env, raw_context) };
        Ok(())
    });
}

/// `static native void nativeInitTls(Context context)`
///
/// Android's rustls platform verifier needs the JVM and a `Context` before
/// any rustls client (including librqbit's tracker client) can verify a
/// certificate. The Kotlin component is supplied by the
/// `org.rustls:rustls-platform-verifier` Gradle dependency.
#[no_mangle]
pub extern "system" fn Java_com_amarullz_androidtv_animetvjmto_AnesaCore_nativeInitTls(
    env: JNIEnv,
    _class: JClass,
    context: JObject,
) {
    #[cfg(target_os = "android")]
    {
        let raw_env = env.get_raw() as *mut jni22::sys::JNIEnv;
        let raw_context = context.into_raw() as jni22::sys::jobject;
        let mut unowned = unsafe { jni22::EnvUnowned::from_raw(raw_env) };
        let _ = unowned.with_env(|env| {
            let context = unsafe { jni22::objects::JObject::from_raw(env, raw_context) };
            rustls_platform_verifier::android::init_with_env(env, context)
        });
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (&env, &context);
    }
}

/// `static native String nativeCall(long handle, String method, String paramsJson)`
#[no_mangle]
pub extern "system" fn Java_com_amarullz_androidtv_animetvjmto_AnesaCore_nativeCall(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    method: JString,
    params_json: JString,
) -> jstring {
    let native = match lookup(handle) {
        Ok(native) => native,
        Err(error) => return new_jstring(&mut env, &error_envelope(error)),
    };
    let method = match jstring_to_string(&mut env, &method) {
        Ok(method) if !method.trim().is_empty() => method,
        Ok(_) => return new_jstring(&mut env, &error_envelope("Missing method name")),
        Err(error) => return new_jstring(&mut env, &error_envelope(error)),
    };
    let raw_params = match jstring_to_string(&mut env, &params_json) {
        Ok(raw) => raw,
        Err(error) => return new_jstring(&mut env, &error_envelope(error)),
    };
    let params: Value = if raw_params.trim().is_empty() {
        Value::Null
    } else {
        match serde_json::from_str(&raw_params) {
            Ok(value) => value,
            Err(error) => {
                return new_jstring(
                    &mut env,
                    &error_envelope(format!("Invalid params JSON: {error}")),
                )
            }
        }
    };

    let result = catch_unwind(AssertUnwindSafe(|| {
        native.runtime.block_on(native.core.dispatch(&method, params))
    }));
    let envelope = match result {
        Ok(Ok(value)) => success_envelope(value),
        Ok(Err(error)) => error_envelope(error),
        Err(payload) => {
            let message = panic_message(payload);
            log::error!("Core panicked during {method}: {message}");
            error_envelope(format!("Torrent core error: {message}"))
        }
    };
    new_jstring(&mut env, &envelope)
}

/// `static native String nativePollEvent(long handle, int timeoutMs)`
///
/// Returns the next event as JSON, or null when the timeout elapses.
#[no_mangle]
pub extern "system" fn Java_com_amarullz_androidtv_animetvjmto_AnesaCore_nativePollEvent(
    mut env: JNIEnv,
    _class: JClass,
    handle: jlong,
    timeout_ms: i32,
) -> jstring {
    let native = match lookup(handle) {
        Ok(native) => native,
        Err(_) => return std::ptr::null_mut(),
    };
    let timeout = Duration::from_millis(timeout_ms.clamp(0, 30_000) as u64);
    if timeout.is_zero() {
        return std::ptr::null_mut();
    }

    let event = catch_unwind(AssertUnwindSafe(|| {
        native.runtime.block_on(async {
            let mut receiver = native.events.lock().await;
            let deadline = tokio::time::Instant::now() + timeout;
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                match tokio::time::timeout(remaining, receiver.recv()).await {
                    Ok(Ok(event)) => return serde_json::to_string(&event).ok(),
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                    Err(_) => return None,
                }
            }
        })
    }))
    .unwrap_or_else(|payload| {
        log::error!("Core event poll panicked: {}", panic_message(payload));
        None
    });

    match event {
        Some(json) => new_jstring(&mut env, &json),
        None => std::ptr::null_mut(),
    }
}

/// `static native void nativeShutdown(long handle)`
#[no_mangle]
pub extern "system" fn Java_com_amarullz_androidtv_animetvjmto_AnesaCore_nativeShutdown(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle <= 0 {
        return;
    }
    let removed = registry()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&(handle as u64));
    let Some(entry) = removed else {
        return;
    };
    match Arc::try_unwrap(entry) {
        Ok(native) => {
            let NativeCore { runtime, .. } = native;
            runtime.shutdown_background();
        }
        Err(shared) => {
            // A poll/call thread still holds a reference; let it finish without
            // blocking the JNI caller (and never drop a runtime inside async).
            std::thread::spawn(move || drop(shared));
        }
    }
}
