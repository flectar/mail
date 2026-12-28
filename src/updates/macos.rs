//! Changes from another process reach a key-value observer on user defaults.
//! UserDefaults.didChangeNotification only reports this process's own writes.

use flectar_mail_core::managed_settings::{self, MACOS_DOMAIN, UPDATE_KEY};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSDictionary, NSKeyValueChangeKey, NSKeyValueObservingOptions,
    NSObjectNSKeyValueObserverRegistration, NSString, NSUserDefaults,
};
use std::cell::OnceCell;
use std::ffi::c_void;
use std::ptr;

type Changed = Box<dyn Fn() + Send + Sync>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements. KVO may notify on
    // any thread. The callback only wakes the worker, never touches the UI.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "FlectarMailUpdatePolicyObserver"]
    #[ivars = Changed]
    struct Observer;

    impl Observer {
        // This instance observes exactly one key. Never trust the value in
        // a notification: the core checks whether it is still forced.
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn changed(
            &self,
            _path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            (self.ivars())();
        }
    }
);

struct Observation {
    defaults: Retained<NSUserDefaults>,
    observer: Retained<Observer>,
    key: Retained<NSString>,
}

impl Observation {
    fn new(defaults: Retained<NSUserDefaults>, changed: Changed) -> Self {
        let this = Observer::alloc().set_ivars(changed);
        // SAFETY: init is NSObject's designated initializer.
        let observer: Retained<Observer> = unsafe { msg_send![super(this), init] };
        let key = NSString::from_str(UPDATE_KEY);
        // SAFETY: the observer implements the KVO callback and stays alive
        // until Drop removes this registration. No context or values needed.
        unsafe {
            defaults.addObserver_forKeyPath_options_context(
                &observer,
                &key,
                NSKeyValueObservingOptions::empty(),
                ptr::null_mut(),
            );
        }
        Self {
            defaults,
            observer,
            key,
        }
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        // SAFETY: exactly the observer, key and context registered in new.
        unsafe {
            self.defaults.removeObserver_forKeyPath_context(
                &self.observer,
                &self.key,
                ptr::null_mut(),
            );
        }
    }
}

pub(super) fn observe() {
    thread_local! {
        static WATCH: OnceCell<Observation> = const { OnceCell::new() };
    }
    WATCH.with(|watch| {
        watch.get_or_init(|| {
            Observation::new(
                NSUserDefaults::standardUserDefaults(),
                Box::new(super::refresh_policy),
            )
        });
    });
}

/// Enumerate names only when the person asks for diagnostics. Defaults also
/// include global settings, so check the domain before copying any name.
pub(crate) fn diagnostics() -> String {
    let defaults = NSUserDefaults::standardUserDefaults();
    managed_settings::diagnostics(super::offered(), forced_names(&defaults))
}

fn forced_names(defaults: &NSUserDefaults) -> impl Iterator<Item = String> + '_ {
    let domain = NSString::from_str(MACOS_DOMAIN);
    let keys = defaults.dictionaryRepresentation().allKeys();
    (0..keys.count()).filter_map(move |index| {
        let key = keys.objectAtIndex(index);
        if !defaults.objectIsForcedForKey_inDomain(&key, &domain) {
            return None;
        }
        // A longer key counts towards the total without copying its contents.
        Some(if key.len_utf16() <= 64 {
            key.to_string()
        } else {
            String::new()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Suite {
        name: Retained<NSString>,
        defaults: Retained<NSUserDefaults>,
    }

    impl Suite {
        fn new(test: &str) -> Self {
            let name = NSString::from_str(&format!("{MACOS_DOMAIN}.{test}-{}", std::process::id()));
            let defaults =
                NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name)).unwrap();
            Self { name, defaults }
        }
    }

    impl Drop for Suite {
        fn drop(&mut self) {
            self.defaults.removePersistentDomainForName(&self.name);
        }
    }

    #[test]
    fn only_a_change_to_the_observed_key_wakes_the_worker() {
        let suite = Suite::new("watch-test");
        let defaults = &suite.defaults;
        let key = NSString::from_str(UPDATE_KEY);
        defaults.setBool_forKey(false, &key);
        let count = Arc::new(AtomicUsize::new(0));
        let changed = Arc::clone(&count);
        let watch = Observation::new(
            defaults.clone(),
            Box::new(move || {
                changed.fetch_add(1, Ordering::SeqCst);
            }),
        );
        defaults.setBool_forKey(true, &NSString::from_str("CheckForUpdate"));
        assert_eq!(count.load(Ordering::SeqCst), 0);
        defaults.setBool_forKey(true, &key);
        assert!(count.load(Ordering::SeqCst) > 0);
        assert!(!defaults.objectIsForcedForKey_inDomain(&key, &suite.name));
        assert!(!forced_names(defaults).any(|name| name == "CheckForUpdate"));

        drop(watch);
        let previous = count.load(Ordering::SeqCst);
        defaults.setBool_forKey(false, &key);
        assert_eq!(count.load(Ordering::SeqCst), previous);
    }

    #[test]
    #[ignore = "requires a macOS login session and the defaults command"]
    fn a_change_from_another_process_wakes_the_worker() {
        use std::sync::mpsc;

        let suite = Suite::new("external-watch-test");
        let (tx, rx) = mpsc::channel();
        let _watch = Observation::new(
            suite.defaults.clone(),
            Box::new(move || {
                let _ = tx.send(());
            }),
        );
        let status = std::process::Command::new("/usr/bin/defaults")
            .args([
                "write",
                &suite.name.to_string(),
                UPDATE_KEY,
                "-bool",
                "true",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        let key = NSString::from_str(UPDATE_KEY);
        assert!(suite.defaults.boolForKey(&key));
        assert!(
            !suite
                .defaults
                .objectIsForcedForKey_inDomain(&key, &suite.name)
        );
    }
}
