//! Bridge to FormattedClipboard, for text with its formatting and for
//! pictures. Slint copies and pastes the plain text.
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue},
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
        .map_err(|_| "Clipboard bridge already initialized")?;
    flectar_mail::platform::configure_formatted_clipboard(
        flectar_mail::platform::FormattedClipboard {
            html,
            picture,
            set_html,
        },
    );
    Ok(())
}

fn html() -> Option<String> {
    let html = ask(|env, clipboard, activity| {
        let signature = "(Landroid/content/Context;)Ljava/lang/String;";
        let html = env
            .call_static_method(clipboard, "html", signature, &[activity.into()])?
            .l()?;
        if html.is_null() {
            return Ok(None);
        }
        let html: String = env.get_string(&JString::from(html))?.into();
        Ok(Some(html))
    });
    html.filter(|html| html.len() <= flectar_mail::platform::MAX_CLIPBOARD_HTML_BYTES)
}

fn picture() -> Option<Vec<u8>> {
    ask(|env, clipboard, activity| {
        let signature = "(Landroid/content/Context;)[B";
        let file = env
            .call_static_method(clipboard, "picture", signature, &[activity.into()])?
            .l()?;
        if file.is_null() {
            return Ok(None);
        }
        env.convert_byte_array(JByteArray::from(file)).map(Some)
    })
}

fn set_html(html: &str, text: &str) -> bool {
    let copied = ask(|env, clipboard, activity| {
        let signature = "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z";
        let (html, text) = (env.new_string(html)?, env.new_string(text)?);
        let arguments = [
            activity.into(),
            JValue::Object(&html),
            JValue::Object(&text),
        ];
        env.call_static_method(clipboard, "setHtml", signature, &arguments)?
            .z()
            .map(Some)
    });
    copied == Some(true)
}

/// Runs `call` with the class and the activity.
fn ask<T>(
    call: impl FnOnce(&mut JNIEnv, &JClass, &JObject) -> jni::errors::Result<Option<T>>,
) -> Option<T> {
    let bridge = BRIDGE.get()?;
    let mut env = bridge.vm.attach_current_thread().ok()?;
    let activity = bridge
        .activity
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let result = env.with_local_frame(8, |env| {
        let clipboard = crate::java::app_class(
            env,
            activity.as_obj(),
            "com.flectar.mail.FormattedClipboard",
        )?;
        call(env, &clipboard, activity.as_obj())
    });
    if result.is_err() {
        let _ = env.exception_clear();
    }
    result.unwrap_or_else(|error: jni::errors::Error| {
        tracing::warn!(%error, "the clipboard's formatting is unavailable");
        None
    })
}
