//! Whether the network in use is metered (#253), as Android's
//! ConnectivityManager tells: mobile data, or a network the user marked as
//! metered. The app reads it to hold back downloads on one. NetworkWatch.java
//! tells when it changes, or when there is another network or none.
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JClass, JObject, JValue},
    sys::{JNI_TRUE, jboolean, jlong},
};
use std::sync::OnceLock;

struct Bridge {
    vm: JavaVM,
    /// The application, which outlives its activities.
    context: GlobalRef,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

pub fn install(app: &slint::android::AndroidApp) -> Result<(), String> {
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    // Android owns the activity and keeps it for this call.
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    install_from(&mut env, &activity)
}

/// As [`install`], once, from any `context`: a check in the background may
/// run in a process that never had a window.
pub fn install_from(env: &mut JNIEnv, context: &JObject) -> Result<(), String> {
    if BRIDGE.get().is_some() {
        return Ok(());
    }
    let bridge = application(env, context).map_err(|error| {
        let _ = env.exception_clear();
        error.to_string()
    })?;
    if BRIDGE.set(bridge).is_err() {
        return Ok(());
    }
    flectar_mail::platform::configure_metered(|| match metered() {
        Ok(metered) => metered,
        Err(error) => {
            tracing::debug!(%error, "could not ask whether the network is metered");
            false
        }
    });
    flectar_mail::platform::configure_network_watch(|in_front| {
        follow(in_front).unwrap_or_else(|error| {
            tracing::warn!(%error, "changes of the network won't be followed");
            false
        })
    });
    Ok(())
}

fn application(env: &mut JNIEnv, context: &JObject) -> jni::errors::Result<Bridge> {
    let application = env
        .call_method(
            context,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        )?
        .l()?;
    Ok(Bridge {
        vm: env.get_java_vm()?,
        context: env.new_global_ref(application)?,
    })
}

fn metered() -> Result<bool, String> {
    with_context(ask)
}

/// Have NetworkWatch register its callback, or take it back. Whether it did.
fn follow(in_front: bool) -> Result<bool, String> {
    with_context(|env, context| {
        let class = crate::java::app_class(env, context, "com.flectar.mail.NetworkWatch")?;
        env.call_static_method(
            &class,
            "follow",
            "(Landroid/content/Context;Z)Z",
            &[JValue::Object(context), JValue::from(in_front)],
        )?
        .z()
    })
}

fn with_context<T>(
    run: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>,
) -> Result<T, String> {
    let bridge = BRIDGE
        .get()
        .ok_or("Metered connection bridge is not initialized")?;
    let mut env = bridge
        .vm
        .attach_current_thread()
        .map_err(|e| e.to_string())?;
    let result = env.with_local_frame(8, |env| run(env, bridge.context.as_obj()));
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result.map_err(|e| e.to_string())
}

/// Android called back about the network in use.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_flectar_mail_NetworkWatch_nativeChanged(
    _env: JNIEnv,
    _class: JClass,
    available: jboolean,
    metered: jboolean,
    network: jlong,
) {
    flectar_mail::platform::network_changed(
        (available == JNI_TRUE).then_some((network.cast_unsigned(), metered == JNI_TRUE)),
    );
}

/// `getSystemService(CONNECTIVITY_SERVICE).isActiveNetworkMetered()`, which
/// counts no network as metered.
fn ask(env: &mut JNIEnv, context: &JObject) -> jni::errors::Result<bool> {
    let name = env.new_string("connectivity")?;
    let manager = env
        .call_method(
            context,
            "getSystemService",
            "(Ljava/lang/String;)Ljava/lang/Object;",
            &[JValue::Object(&name)],
        )?
        .l()?;
    if manager.is_null() {
        return Ok(false);
    }
    env.call_method(&manager, "isActiveNetworkMetered", "()Z", &[])?
        .z()
}
