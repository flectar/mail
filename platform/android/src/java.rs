//! Calls into the app's own Java classes from Rust threads.

use jni::{
    JNIEnv,
    objects::{JClass, JObject, JObjectArray, JValue},
};

/// The app class `name` (dotted, as `com.flectar.mail.Notifications`), from
/// `context`'s class loader. `FindClass` uses the system class loader on
/// threads Java didn't start, which can't see the app's classes.
pub(super) fn app_class<'local>(
    env: &mut JNIEnv<'local>,
    context: &JObject,
    name: &str,
) -> jni::errors::Result<JClass<'local>> {
    let loader = env
        .call_method(context, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
        .l()?;
    let name = env.new_string(name)?;
    let class = env
        .call_method(
            &loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&name)],
        )?
        .l()?;
    Ok(JClass::from(class))
}

/// A Java `String[]` of `values`.
pub(super) fn string_array<'local>(
    env: &mut JNIEnv<'local>,
    values: &[impl AsRef<str>],
) -> jni::errors::Result<JObjectArray<'local>> {
    let array = env.new_object_array(
        i32::try_from(values.len()).unwrap_or(i32::MAX),
        "java/lang/String",
        JObject::null(),
    )?;
    for (index, value) in values.iter().enumerate() {
        let value = env.new_string(value.as_ref())?;
        env.set_object_array_element(&array, i32::try_from(index).unwrap_or(i32::MAX), value)?;
    }
    Ok(array)
}
