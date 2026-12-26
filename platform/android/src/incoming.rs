//! Mail links tapped in other apps and what other apps share, which
//! Incoming.java reads from the intent that brought them.

use crate::documents::strings;
use flectar_mail::{Shared, flectar_mail_core::mailto::Extras};
use jni::{
    JNIEnv,
    objects::{JClass, JObjectArray, JString},
};

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_com_flectar_mail_Incoming_nativeOpen(
    mut env: JNIEnv,
    _class: JClass,
    link: JString,
    to: JObjectArray,
    cc: JObjectArray,
    bcc: JObjectArray,
    subject: JString,
    text: JString,
    files: JObjectArray,
) {
    let mut one = |value: &JString| {
        (!value.is_null())
            .then(|| env.get_string(value).ok().map(String::from))
            .flatten()
    };
    let (link, subject, text) = (one(&link), one(&subject), one(&text));
    let mut list = |values: &JObjectArray| strings(&mut env, values).unwrap_or_default();
    flectar_mail::open_shared(Shared {
        link,
        extras: Extras {
            to: list(&to),
            cc: list(&cc),
            bcc: list(&bcc),
            subject,
            text,
        },
        files: list(&files),
    });
}
