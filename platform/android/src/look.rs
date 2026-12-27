//! What FlectarApplication found of the app's two looks. The package holds
//! the app once in each as a library, and FlectarApplication loads the one
//! to start in as the process starts, before any Rust runs.
use jni::{JavaVM, objects::JObject};

/// Tell the app whether the package holds the Material look as well, and
/// whether its library failed to load for the saved choice.
pub fn install(app: &slint::android::AndroidApp) -> Result<(), String> {
    // SAFETY: AndroidApp owns these live VM and Activity references.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let result = crate::java::app_class(&mut env, &activity, "com.flectar.mail.FlectarApplication")
        .and_then(|class| {
            let packaged = env
                .call_static_method(&class, "materialLookPackaged", "()Z", &[])?
                .z()?;
            let failed = env
                .call_static_method(&class, "materialLookFailed", "()Z", &[])?
                .z()?;
            Ok((packaged, failed))
        });
    if result.is_err() {
        let _ = env.exception_clear();
    }
    let (packaged, failed) = result.map_err(|e| e.to_string())?;
    flectar_mail::system_look::packaged(packaged, failed);
    Ok(())
}
