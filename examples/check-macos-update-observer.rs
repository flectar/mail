//! Run on a Mac with `cargo run --locked --example check-macos-update-observer`.
//! macOS delivers changes from another process on the main run loop. A normal
//! Rust test runs on a worker thread while the main thread waits for it.

#[cfg(target_os = "macos")]
#[path = "../src/updates/macos/observation.rs"]
mod observation;

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use flectar_mail_core::managed_settings::MACOS_DOMAIN;
    use objc2::AnyThread;
    use objc2_foundation::{NSString, NSUserDefaults};

    // Never touch the installed app's preferences, even on a failed check.
    let domain = format!("{MACOS_DOMAIN}.external-watch-test-{}", std::process::id());
    let name = NSString::from_str(&domain);
    let defaults = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name))
        .ok_or("could not open the test suite")?;
    let result = check(&domain, &defaults);
    defaults.removePersistentDomainForName(&name);
    result
}

#[cfg(target_os = "macos")]
fn check(
    domain: &str,
    defaults: &objc2::rc::Retained<objc2_foundation::NSUserDefaults>,
) -> Result<(), Box<dyn std::error::Error>> {
    use flectar_mail_core::managed_settings::UPDATE_KEY;
    use objc2_core_foundation::{CFRunLoop, kCFRunLoopDefaultMode};
    use objc2_foundation::NSString;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let changed = Arc::new(AtomicBool::new(false));
    let received = Arc::clone(&changed);
    let _watch = observation::Observation::new(
        defaults.clone(),
        Box::new(move || received.store(true, Ordering::SeqCst)),
    );
    let key = NSString::from_str(UPDATE_KEY);
    // SAFETY: the default mode is a process-lifetime Core Foundation constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    for value in [true, false] {
        let status = std::process::Command::new("/usr/bin/defaults")
            .args(["write", domain, UPDATE_KEY, "-bool", &value.to_string()])
            .status()?;
        if !status.success() {
            return Err("defaults write failed".into());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !changed.swap(false, Ordering::SeqCst) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("timed out waiting for a change from defaults".into());
            }
            CFRunLoop::run_in_mode(mode, left.as_secs_f64(), true);
        }
        if defaults.boolForKey(&key) != value
            || defaults.objectIsForcedForKey_inDomain(&key, &NSString::from_str(domain))
        {
            return Err("expected the new value to be an ordinary preference".into());
        }
        println!("Observed {UPDATE_KEY} = {value} from another process");
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() -> Result<(), &'static str> {
    Err("Run this check on macOS")
}
