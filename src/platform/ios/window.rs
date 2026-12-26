//! What UIKit is told of the app's window, and draws in it.

use crate::AppWindow;
use objc2::rc::Retained;
use objc2_ui_kit::{UIUserInterfaceStyle, UIView};
use slint::ComponentHandle;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{WinitWindowAccessor, winit};

/// Give what UIKit draws in the window the light or dark style the app has: the
/// status bar's text, the keyboard, menus and alerts.
pub(crate) fn appearance_changed(app: &AppWindow) {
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
        if let Some(window) = ui_view(app.window()).and_then(|view| view.window()) {
            window.setOverrideUserInterfaceStyle(style);
        }
    });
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
