//! JNI surface of `libopen_ipcam.so`; counterpart of `NativeBridge.kt`.
//!
//! Every function runs inside [`EnvUnowned::with_env`], which catches panics. A
//! failure is logged and the Java caller gets `null`, `false` or nothing.
pub mod bridge;

use bridge::{Bridge, Front};
use ipcam_core::Demand;
use ipcam_core::media::YuvImage;
use jni::errors::{Error, LogErrorAndDefault};
use jni::objects::{JByteBuffer, JClass, JObject, JString};
use jni::sys::{jboolean, jdouble, jint, jlong};
use jni::{Env, EnvUnowned, JValue, JavaVM, jni_sig, jni_str, refs::Global};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// The one running server. Kotlin holds no pointer, so none can go stale.
static CURRENT: RwLock<Option<Arc<Bridge>>> = RwLock::new(None);
/// Serialises start and stop.
static LIFECYCLE: Mutex<()> = Mutex::new(());

fn current() -> Option<Arc<Bridge>> {
    CURRENT.read().unwrap_or_else(PoisonError::into_inner).clone()
}

fn replace(new: Option<Arc<Bridge>>) -> Option<Arc<Bridge>> {
    std::mem::replace(&mut *CURRENT.write().unwrap_or_else(PoisonError::into_inner), new)
}

struct KotlinFront {
    vm: JavaVM,
    callback: Global<JObject<'static>>,
}

impl Front for KotlinFront {
    fn command(&self, key: &str, value: &str) -> Result<(), String> {
        // Attaching is permanent per thread and cheap afterwards; the closure has its
        // own local frame, so no references pile up.
        let answer = self.vm.attach_current_thread(|env| -> Result<Option<String>, Error> {
            let key = env.new_string(key)?;
            let value = env.new_string(value)?;
            let r = env
                .call_method(
                    &self.callback,
                    jni_str!("onCommand"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&key), JValue::Object(&value)],
                )?
                .l()?;
            if r.is_null() {
                return Ok(None);
            }
            env.cast_local::<JString>(r)?.try_to_string(env).map(Some)
        });
        match answer {
            Ok(None) => Ok(()),
            Ok(Some(reason)) => Err(reason),
            Err(e) => {
                tracing::error!("onCommand failed: {e}");
                Err("the camera did not accept the command".into())
            }
        }
    }

    fn demand(&self, d: Demand) {
        let n = |v: u32| JValue::Int(jint::try_from(v).unwrap_or(jint::MAX));
        let r = self.vm.attach_current_thread(|env| -> Result<(), Error> {
            env.call_method(
                &self.callback,
                jni_str!("onDemand"),
                jni_sig!("(IIII)V"),
                &[n(d.jpeg), n(d.h264), n(d.pcm), n(d.aac)],
            )?;
            Ok(())
        });
        if let Err(e) = r {
            tracing::error!("onDemand failed: {e}");
        }
    }
}

/// The first `len` bytes of a direct buffer, or all of it.
///
/// # Safety
/// Nothing may write to or free the buffer while the slice is in use. The callers
/// below use it only within one JNI call, during which Kotlin holds the `Image` or
/// codec buffer and does not touch it.
unsafe fn direct<'a>(env: &Env<'_>, buf: &'a JByteBuffer<'_>, len: Option<jint>) -> Result<&'a [u8], Error> {
    let capacity = env.get_direct_buffer_capacity(buf)?;
    let len = match len {
        Some(n) => usize::try_from(n).unwrap_or(usize::MAX),
        None => capacity,
    };
    if len > capacity || len > isize::MAX as usize {
        return Err(Error::NullPtr("buffer shorter than stated"));
    }
    if len == 0 {
        return Ok(&[]);
    }
    let ptr = env.get_direct_buffer_address(buf)?;
    // SAFETY: the JVM reports `capacity >= len` readable bytes at the non-null `ptr`
    // (null is an error above); exclusive use is the caller's promise.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

fn to_u32(v: jint) -> u32 {
    u32::try_from(v).unwrap_or(0)
}
fn to_usize(v: jint) -> usize {
    usize::try_from(v).unwrap_or(0)
}

/// Returns "" when running, else the reason; `null` after an internal error.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_start<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    config: JString<'l>,
    callback: JObject<'l>,
) -> JString<'l> {
    env.with_env(|env| -> Result<JString<'l>, Error> {
        #[cfg(target_os = "android")]
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Debug)
                .with_filter(android_logger::FilterBuilder::new().parse("info,open_ipcam=debug").build())
                .with_tag("OpenIPCam"),
        );
        let config = config.try_to_string(env)?;
        let front =
            Arc::new(KotlinFront { vm: env.get_java_vm()?, callback: env.new_global_ref(&callback)? });
        let _guard = LIFECYCLE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(old) = replace(None) {
            old.stop();
        }
        let message = match Bridge::start(&config, front) {
            Ok(b) => {
                replace(Some(Arc::new(b)));
                String::new()
            }
            Err(e) => e,
        };
        env.new_string(message)
    })
    .resolve::<LogErrorAndDefault>()
}

/// Blocks up to a few seconds while connections and recordings are closed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_stop<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
) {
    env.with_env(|_| -> Result<(), Error> {
        let _guard = LIFECYCLE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(b) = replace(None) {
            b.stop();
        }
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_networkChanged<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
) {
    env.with_env(|_| -> Result<(), Error> {
        if let Some(b) = current() {
            b.network_changed();
        }
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

/// Returns false when the frame was not usable.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_pushYuv<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    y: JByteBuffer<'l>,
    u: JByteBuffer<'l>,
    v: JByteBuffer<'l>,
    width: jint,
    height: jint,
    y_stride: jint,
    uv_stride: jint,
    uv_pixel_stride: jint,
    ts_us: jlong,
    rotation: jint,
) -> jboolean {
    env.with_env(|env| -> Result<jboolean, Error> {
        let Some(b) = current() else { return Ok(false) };
        // SAFETY: the `Image` stays open and unwritten until this call returns.
        let (y, u, v) = unsafe { (direct(env, &y, None)?, direct(env, &u, None)?, direct(env, &v, None)?) };
        let img = YuvImage {
            width: to_u32(width),
            height: to_u32(height),
            y,
            u,
            v,
            y_stride: to_usize(y_stride),
            uv_stride: to_usize(uv_stride),
            uv_pixel_stride: to_usize(uv_pixel_stride),
        };
        match b.push_yuv(&img, ts_us, to_u32(rotation)) {
            Ok(()) => Ok(true),
            Err(e) => {
                tracing::warn!("frame dropped: {e}");
                Ok(false)
            }
        }
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_pushH264<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    data: JByteBuffer<'l>,
    size: jint,
    ts_us: jlong,
    key: jboolean,
    width: jint,
    height: jint,
) {
    env.with_env(|env| -> Result<(), Error> {
        let Some(b) = current() else { return Ok(()) };
        // SAFETY: the codec buffer is released only after this call returns.
        let data = unsafe { direct(env, &data, Some(size))? };
        b.push_h264(data, ts_us, key, to_u32(width), to_u32(height));
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_setAudioFormat<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    sample_rate: jint,
    channels: jint,
) {
    env.with_env(|_| -> Result<(), Error> {
        if let Some(b) = current() {
            b.set_audio_format(to_u32(sample_rate), u16::try_from(channels).unwrap_or(0));
        }
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_setEncoders<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    h264: jboolean,
    aac: jboolean,
) {
    env.with_env(|_| -> Result<(), Error> {
        if let Some(b) = current() {
            b.set_encoders(h264, aac);
        }
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_pushPcm<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    data: JByteBuffer<'l>,
    size: jint,
    ts_us: jlong,
) {
    env.with_env(|env| -> Result<(), Error> {
        let Some(b) = current() else { return Ok(()) };
        // SAFETY: the audio thread reuses its buffer only after this call returns.
        b.push_pcm(unsafe { direct(env, &data, Some(size))? }, ts_us);
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_pushAac<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    data: JByteBuffer<'l>,
    size: jint,
    ts_us: jlong,
) {
    env.with_env(|env| -> Result<(), Error> {
        let Some(b) = current() else { return Ok(()) };
        // SAFETY: the codec buffer is released only after this call returns.
        b.push_aac(unsafe { direct(env, &data, Some(size))? }, ts_us);
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_setSensor<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    name: JString<'l>,
    unit: JString<'l>,
    value: jdouble,
) {
    env.with_env(|env| -> Result<(), Error> {
        if let Some(b) = current() {
            b.set_sensor(&name.try_to_string(env)?, &unit.try_to_string(env)?, value);
        }
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

/// `avail` is comma separated; empty means a whole number.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_declareSetting<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    key: JString<'l>,
    value: JString<'l>,
    avail: JString<'l>,
) {
    env.with_env(|env| -> Result<(), Error> {
        if let Some(b) = current() {
            b.declare(&key.try_to_string(env)?, &value.try_to_string(env)?, &avail.try_to_string(env)?);
        }
        Ok(())
    })
    .resolve::<LogErrorAndDefault>()
}

/// False when the key is unknown or the value not allowed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_setSetting<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
    key: JString<'l>,
    value: JString<'l>,
) -> jboolean {
    env.with_env(|env| -> Result<jboolean, Error> {
        let Some(b) = current() else { return Ok(false) };
        Ok(b.set(&key.try_to_string(env)?, &value.try_to_string(env)?))
    })
    .resolve::<LogErrorAndDefault>()
}

/// JSON, or `null` when no server runs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_trueopenseat_ipcam_NativeBridge_status<'l>(
    mut env: EnvUnowned<'l>,
    _class: JClass<'l>,
) -> JString<'l> {
    env.with_env(|env| -> Result<JString<'l>, Error> {
        match current() {
            Some(b) => env.new_string(b.status_json()),
            None => Ok(JString::null()),
        }
    })
    .resolve::<LogErrorAndDefault>()
}
