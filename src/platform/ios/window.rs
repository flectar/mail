//! What UIKit is told of the app's window, and draws in it.

use crate::AppWindow;
use i_slint_core::mirroring::is_right_to_left;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{ClassType, MainThreadMarker, ffi, msg_send, sel};
use objc2_ui_kit::{
    UIMutableTraits, UISemanticContentAttribute, UITraitEnvironmentLayoutDirection,
    UIUserInterfaceLayoutDirection, UIUserInterfaceStyle, UIView,
};
use slint::ComponentHandle;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{WinitWindowAccessor, winit};
use std::cell::Cell;

/// Give what UIKit draws in the window the light or dark style the app has: the
/// status bar's text, the keyboard, menus and alerts. They also go the way the
/// app reads, where UIKit goes by the iPhone's language otherwise. The swipe
/// that goes a page back turns around as well.
pub(crate) fn appearance_changed(app: &AppWindow) {
    super::edge_swipe::turn();
    let app = app.as_weak();
    // The app starts before its window is made.
    let _ = slint::spawn_local(async move {
        let Some(app) = app.upgrade() else {
            return;
        };
        if app.window().winit_window().await.is_err() {
            return;
        }
        let style = match app.get_theme_mode().as_str() {
            "light" => UIUserInterfaceStyle::Light,
            "dark" => UIUserInterfaceStyle::Dark,
            _ => UIUserInterfaceStyle::Unspecified,
        };
        let direction = if is_right_to_left() {
            UITraitEnvironmentLayoutDirection::RightToLeft
        } else {
            UITraitEnvironmentLayoutDirection::LeftToRight
        };
        if let Some(window) = ui_view(app.window()).and_then(|view| view.window()) {
            window.setOverrideUserInterfaceStyle(style);
            if let Some(scene) = window.windowScene() {
                scene.traitOverrides().setLayoutDirection(direction);
            }
        }
        if let Some(main) = MainThreadMarker::new() {
            turn_views(main);
        }
    });
}

thread_local! {
    /// Whether UIKit was told to turn its views around.
    static TURNED: Cell<bool> = const { Cell::new(false) };
}

/// Turns the views around that UIKit makes from now on. With the scene's
/// direction alone, half of a menu stays as it was.
fn turn_views(main: MainThreadMarker) {
    let own_way = UIView::userInterfaceLayoutDirectionForSemanticContentAttribute(
        UISemanticContentAttribute::Unspecified,
        main,
    );
    let right_to_left = is_right_to_left();
    let way = if right_to_left == (own_way == UIUserInterfaceLayoutDirection::RightToLeft) {
        UISemanticContentAttribute::Unspecified
    } else if right_to_left {
        UISemanticContentAttribute::ForceRightToLeft
    } else {
        UISemanticContentAttribute::ForceLeftToRight
    };
    // Some of the system's views have a way of their own, so nothing is told
    // before the app goes another way than the system.
    let turned = way != UISemanticContentAttribute::Unspecified;
    if !TURNED.replace(turned) && !turned {
        return;
    }
    type Set = unsafe extern "C-unwind" fn(&AnyObject, Sel, UISemanticContentAttribute);
    // SAFETY: what stands for every view passes each message for one on, and
    // this one takes the attribute alone. It has no such method itself, which
    // `msg_send!` stops at in a debug build.
    unsafe {
        let every_view: Retained<AnyObject> = msg_send![UIView::class(), appearance];
        let set = std::mem::transmute::<Imp, Set>(ffi::objc_msgSend);
        set(&every_view, sel!(setSemanticContentAttribute:), way);
    }
}

/// The view that `window` draws in, while the native window exists.
pub(crate) fn ui_view(window: &slint::Window) -> Option<Retained<UIView>> {
    window.with_winit_window(native).flatten()
}

fn native(window: &winit::window::Window) -> Option<Retained<UIView>> {
    let RawWindowHandle::UiKit(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: winit's view outlives this call, and winit only hands it out on
    // the main thread.
    unsafe { Retained::retain(handle.ui_view.cast().as_ptr()) }
}
