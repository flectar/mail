//! Changes from another process reach a key-value observer on user defaults.
//! UserDefaults.didChangeNotification only reports this process's own writes.

use flectar_mail_core::managed_settings::UPDATE_KEY;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSDictionary, NSKeyValueChangeKey, NSKeyValueObservingOptions,
    NSObjectNSKeyValueObserverRegistration, NSString, NSUserDefaults,
};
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

pub(super) struct Observation {
    defaults: Retained<NSUserDefaults>,
    observer: Retained<Observer>,
    key: Retained<NSString>,
}

impl Observation {
    pub(super) fn new(defaults: Retained<NSUserDefaults>, changed: Changed) -> Self {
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
