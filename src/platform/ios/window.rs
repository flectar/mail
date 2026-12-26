//! What UIKit is told of the app's window, and draws in it.

use crate::AppWindow;
use i_slint_core::mirroring::is_right_to_left;
use objc2::rc::Retained;
use objc2_ui_kit::{
    UIMutableTraits, UITraitEnvironmentLayoutDirection, UIUserInterfaceStyle, UIView,
};
use slint::ComponentHandle;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::{WinitWindowAccessor, winit};

/// Give what UIKit draws in the window the light or dark style the app has: the
/// status bar's text, the keyboard, menus and alerts. What it shows for the app
/// also goes the way the app reads, such as a menu or an alert, which has a
/// window of its own. UIKit goes by the iPhone's language otherwise. The swipe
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
