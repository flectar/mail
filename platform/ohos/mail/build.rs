#[path = "../../thread-keys/link.rs"]
mod thread_keys;

fn main() {
    // The shared crate's build script defines these aliases; a dependent
    // crate still has to declare them to rustc's check-cfg lint, and set them
    // for its own cfg use (the host always targets OpenHarmony).
    println!("cargo:rustc-check-cfg=cfg(background_engine)");
    println!("cargo:rustc-check-cfg=cfg(background_checks)");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("ohos") {
        println!("cargo:rustc-cfg=background_engine");
        println!("cargo:rustc-cfg=background_checks");
        thread_keys::share_one_key("../..");
    }
}
