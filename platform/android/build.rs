#[path = "../thread-keys/link.rs"]
mod thread_keys;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Android's loader knows a loaded library by its SONAME, and rustc gives
    // a cdylib none. The package holds this library once for each look, and
    // the one NativeActivity starts asks the loader which of the two is
    // loaded (entry.c), so each carries the name of its file.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        let library = if std::env::var_os("CARGO_FEATURE_LOOK_MATERIAL").is_some() {
            "libflectar_mail_android_look.so"
        } else {
            "libflectar_mail_android.so"
        };
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,{library}");
        thread_keys::share_one_key("..");
    }
}
