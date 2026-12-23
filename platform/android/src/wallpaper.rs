//! The colors Android makes from the wallpaper, which the Material look draws
//! with.
use jni::{
    JavaVM,
    objects::{JIntArray, JObject, JValue},
};

/// Read them for the window that opens now. A new wallpaper has Android start
/// the activity again.
pub fn install(app: &slint::android::AndroidApp) -> Result<(), String> {
    // SAFETY: AndroidApp owns these live VM and Activity references.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let roles = crate::java::app_class(&mut env, &activity, "com.flectar.mail.WallpaperColors")
        .and_then(|class| {
            let roles = env
                .call_static_method(
                    &class,
                    "roles",
                    "(Landroid/content/Context;)[I",
                    &[JValue::Object(&activity)],
                )?
                .l()?;
            let array = JIntArray::from(roles);
            let mut roles = vec![0; usize::try_from(env.get_array_length(&array)?).unwrap_or(0)];
            env.get_int_array_region(&array, 0, &mut roles)?;
            Ok(roles)
        });
    if roles.is_err() {
        let _ = env.exception_clear();
    }
    // Without them the window draws with Material's own, not with the ones an
    // earlier window had.
    flectar_mail::platform::set_wallpaper_colors(roles.as_deref().unwrap_or_default());
    roles.map(drop).map_err(|e| e.to_string())
}
