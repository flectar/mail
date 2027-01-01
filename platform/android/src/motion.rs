//! Bridge to FlectarActivity: animationsRemoved for the Reduce motion
//! setting, takesSwipeFrom for the swipes that are Android's own,
//! navigationHasButtons for the ground its buttons stand on, feel for what a
//! finger feels, and hideFromScreenSharing for that switch.
use jni::{
    JavaVM,
    objects::{GlobalRef, JObject, JValue, JValueOwned},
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
        .map_err(|_| "motion bridge already initialized")?;
    flectar_mail::platform::configure_reduce_motion(|| {
        ask("animationsRemoved", "()Z", &[]).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read the animation setting");
            false
        })
    });
    flectar_mail::platform::configure_system_swipes(|x| {
        ask("takesSwipeFrom", "(F)Z", &[JValue::Float(x)]).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read where Android's gestures start");
            false
        })
    });
    flectar_mail::platform::configure_navigation_buttons(|| {
        ask("navigationHasButtons", "()Z", &[]).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read whether Android has buttons");
            false
        })
    });
    flectar_mail::platform::configure_touch_feedback(|what| {
        if let Err(error) = call("feel", "(I)V", &[JValue::Int(what)], |answer| answer.v()) {
            tracing::warn!(%error, "could not let the finger feel it");
        }
    });
    flectar_mail::platform::configure_screen_sharing(|hidden, keep| {
        ask(
            "hideFromScreenSharing",
            "(ZZ)Z",
            &[JValue::Bool(hidden.into()), JValue::Bool(keep.into())],
        )
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "could not switch screen sharing");
            false
        })
    });
    Ok(())
}

/// What a method of the activity answers.
fn ask(method: &str, signature: &str, arguments: &[JValue]) -> Result<bool, String> {
    call(method, signature, arguments, |answer| answer.z())
}

/// Calls a method of the activity, and `read`s what it answers.
fn call<T>(
    method: &str,
    signature: &str,
    arguments: &[JValue],
    read: impl FnOnce(JValueOwned) -> jni::errors::Result<T>,
) -> Result<T, String> {
    let bridge = BRIDGE.get().ok_or("motion bridge is not initialized")?;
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
        method,
        signature,
        arguments,
    );
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result.and_then(read).map_err(|e| e.to_string())
}
