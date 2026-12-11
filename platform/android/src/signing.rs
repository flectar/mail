//! The certificate that signed this copy. Google picks the Cloud project for
//! a sign-in from it, so the app tells Flectar's own key from any other.
use jni::{
    JNIEnv, JavaVM,
    objects::{JByteArray, JObject, JValue},
};

/// Tell the app which certificate signed this copy, by its SHA-1 and SHA-256
/// digests.
pub fn install(app: &slint::android::AndroidApp) -> Result<(), String> {
    // SAFETY: AndroidApp owns these live VM and Activity references.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let digests = digest(&mut env, &activity, "SHA-1")
        .and_then(|sha1| Ok((sha1, digest(&mut env, &activity, "SHA-256")?)));
    if digests.is_err() {
        let _ = env.exception_clear();
    }
    match digests.map_err(|e| e.to_string())? {
        (Some(sha1), Some(sha256)) => {
            flectar_mail::platform::signed_with(&sha1, &sha256);
            Ok(())
        }
        _ => Err("Android did not say which certificate signed the app".into()),
    }
}

fn digest(
    env: &mut JNIEnv,
    activity: &JObject,
    algorithm: &str,
) -> jni::errors::Result<Option<Vec<u8>>> {
    let algorithm = env.new_string(algorithm)?;
    let digest = env
        .call_method(
            activity,
            "signingCertificateDigest",
            "(Ljava/lang/String;)[B",
            &[JValue::Object(&algorithm)],
        )?
        .l()?;
    if digest.is_null() {
        return Ok(None);
    }
    env.convert_byte_array(JByteArray::from(digest)).map(Some)
}
