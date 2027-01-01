// For the build scripts of the app's libraries on Android and OpenHarmony,
// where each `thread_local!` of Rust takes one of the process's 128 pthread
// keys. thread_keys.c says how they come to share one.

/// Packs thread_keys.c and has the linker send the library's calls there.
/// `platform` is the way to platform/ from the package.
pub fn share_one_key(platform: &str) {
    let source = format!("{platform}/thread-keys/thread_keys.c");
    println!("cargo:rerun-if-changed={source}");
    cc::Build::new().file(source).compile("flectar_thread_keys");
    for call in [
        "pthread_key_create",
        "pthread_key_delete",
        "pthread_getspecific",
        "pthread_setspecific",
    ] {
        println!("cargo:rustc-cdylib-link-arg=-Wl,--wrap={call}");
    }
}
