//! Listen for changes to managed preferences and identify forced keys.

mod observation;

use flectar_mail_core::managed_settings::{self, MACOS_DOMAIN};
use objc2_foundation::{NSString, NSUserDefaults};
use observation::Observation;
use std::cell::OnceCell;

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
    use flectar_mail_core::managed_settings::UPDATE_KEY;
    use objc2::AnyThread;
    use objc2::rc::Retained;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Suite {
        name: Retained<NSString>,
        defaults: Retained<NSUserDefaults>,
    }

    impl Suite {
        fn new() -> Self {
            let name =
                NSString::from_str(&format!("{MACOS_DOMAIN}.watch-test-{}", std::process::id()));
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
        let suite = Suite::new();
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
}
