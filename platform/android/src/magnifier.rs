//! Bridge to FlectarActivity.showMagnifier / dismissMagnifier for Android's
//! native `android.widget.Magnifier` during touch text selection drags.
use jni::{
    JavaVM,
    objects::{GlobalRef, JObject, JValue},
};
use std::sync::{Mutex, OnceLock, PoisonError};

struct Bridge {
    vm: JavaVM,
    activity: Mutex<GlobalRef>,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

pub fn install(app: &slint::android::AndroidApp) -> Result<(), String> {
    // Android owns both references; GlobalRef retains the Activity.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = env
        .new_global_ref(unsafe { JObject::from_raw(app.activity_as_ptr().cast()) })
        .map_err(|e| e.to_string())?;
    drop(env);
    if let Some(bridge) = BRIDGE.get() {
        *bridge
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = activity;
        return Ok(());
    }
    BRIDGE
        .set(Bridge {
            vm,
            activity: Mutex::new(activity),
        })
        .map_err(|_| "Selection magnifier bridge already initialized")?;
    flectar_mail::platform::configure_magnifier(flectar_mail::platform::MagnifierBridge {
        show: Box::new(|x_px, y_px| {
            if let Err(error) = show_magnifier(x_px, y_px) {
                tracing::warn!(%error, "could not show selection magnifier");
            }
        }),
        dismiss: Box::new(|| {
            if let Err(error) = dismiss_magnifier() {
                tracing::warn!(%error, "could not dismiss selection magnifier");
            }
        }),
    });
    Ok(())
}

fn show_magnifier(x_px: f32, y_px: f32) -> Result<(), String> {
    let bridge = BRIDGE
        .get()
        .ok_or("Selection magnifier bridge is not initialized")?;
    let mut env = bridge
        .vm
        .attach_current_thread()
        .map_err(|e| e.to_string())?;
    let result = env.call_method(
        bridge
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_obj(),
        "showMagnifier",
        "(FF)V",
        &[JValue::Float(x_px), JValue::Float(y_px)],
    );
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result.map(|_| ()).map_err(|e| e.to_string())
}

fn dismiss_magnifier() -> Result<(), String> {
    let bridge = BRIDGE
        .get()
        .ok_or("Selection magnifier bridge is not initialized")?;
    let mut env = bridge
        .vm
        .attach_current_thread()
        .map_err(|e| e.to_string())?;
    let result = env.call_method(
        bridge
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_obj(),
        "dismissMagnifier",
        "()V",
        &[],
    );
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result.map(|_| ()).map_err(|e| e.to_string())
}
