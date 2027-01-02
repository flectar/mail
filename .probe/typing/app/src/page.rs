//! The page with fields alone. It is for the app's main branch, which has no text input of its own on an iPhone.
use slint::ComponentHandle;
use std::ffi::c_char;

mod watch;

slint::slint! {
    import { State, Form } from "../ui/form.slint";
    export { State, Form }
}

// What the native half can ask of the other pages.
#[unsafe(no_mangle)]
extern "C" fn typing_set_text(_: *const c_char) {}
#[unsafe(no_mangle)]
extern "C" fn typing_finish(_: *const c_char) {}
#[unsafe(no_mangle)]
extern "C" fn typing_focus(_: i32) {}

#[unsafe(no_mangle)]
extern "C" fn typing_main() {
    watch::prepare();
    let form = Form::new().unwrap();
    watch::watch(&form.global::<State>(), |_| {});
    form.global::<State>()
        .set_strip(std::env::var_os("STRIP").is_some());
    form.run().unwrap();
}
