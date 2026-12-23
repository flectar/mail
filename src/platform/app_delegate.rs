//! What AppKit asks the app's delegate.
//!
//! winit 0.30 makes the delegate itself and takes no other, so the app adds
//! the answers winit doesn't have to winit's class, as Slint's backend does.

use objc2::encode::Encode;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, ffi};
use objc2_app_kit::NSApplication;
use std::ffi::CString;

/// The delegate, `selector`, and the app that asks.
pub(crate) type Answer<R> = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> R;

/// Give `answer` when AppKit asks the delegate `selector`.
///
/// # Safety
///
/// `selector` belongs to a method of `NSApplicationDelegate` that has the app
/// as its only argument and returns an `R`.
pub(crate) unsafe fn answer<R: Encode>(
    main_thread: MainThreadMarker,
    selector: Sel,
    answer: Answer<R>,
) {
    let app = NSApplication::sharedApplication(main_thread);
    let Some(delegate) = app.delegate() else {
        return;
    };
    let object: &AnyObject = delegate.as_ref();
    let types = CString::new(format!("{}@:@", R::ENCODING)).unwrap_or_default();
    // SAFETY: the function has the arguments and the answer that `types`
    // names. A class that has the method already keeps its own.
    unsafe {
        ffi::class_addMethod(
            std::ptr::from_ref(object.class()).cast_mut(),
            selector,
            std::mem::transmute::<Answer<R>, Imp>(answer),
            types.as_ptr(),
        );
    }
    // AppKit may look at what a delegate has as it is set.
    app.setDelegate(Some(&delegate));
}
