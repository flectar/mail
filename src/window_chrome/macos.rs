//! macOS keeps AppKit's traffic lights over a transparent, full-size title
//! bar, so the application's toolbars extend to the top of the window.
//!
//! AppKit places the traffic lights. An empty toolbar in the unified style
//! makes its title bar as high as the application's top row, 52pt, and AppKit
//! centres them in it, as in Finder and Mail. Buttons moved by hand lose their
//! place whenever AppKit lays the title bar out, as for a new title or a
//! switch between light and dark, and the ×, − and + they show under the
//! pointer stay behind.
//!
//! Like Slint's own editor, the integrated window is not movable by AppKit:
//! the transparent title bar would otherwise claim clicks on toolbar controls
//! beneath it. Empty toolbar space moves the window through Slint instead,
//! and title-bar double-clicks follow the system preference.

use super::{TitleBarAction, WindowFrame};
use crate::{AppWindow, WindowChrome};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSView, NSWindow,
    NSWindowButton, NSWindowDidEnterFullScreenNotification, NSWindowStyleMask,
    NSWindowTitleVisibility, NSWindowWillExitFullScreenNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString, NSUserDefaults};
use slint::ComponentHandle;
use slint::winit_030::winit::platform::macos::{WindowAttributesExtMacOS, WindowExtMacOS};
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::WindowAttributes;
use slint::winit_030::{WinitWindowAccessor, winit};
use std::cell::Cell;
use std::ptr::NonNull;

thread_local! {
    static INTEGRATED: Cell<bool> = const { Cell::new(false) };
}

/// Create the window with the integrated title bar when it starts enabled, so
/// the first frame is already correct.
pub(super) fn window_attributes(
    attributes: WindowAttributes,
    startup: WindowFrame,
) -> WindowAttributes {
    if startup != WindowFrame::Integrated {
        return attributes;
    }
    attributes
        .with_titlebar_transparent(true)
        .with_title_hidden(true)
        .with_fullsize_content_view(true)
        .with_unified_titlebar(true)
}

pub(super) fn register(app: &AppWindow) {
    // The first frame is drawn before the window's own can be measured.
    let chrome = app.global::<WindowChrome>();
    if !objc2::available!(macos = 26.0) {
        chrome.set_traffic_light_spacing(20.0);
    }
    chrome.set_traffic_lights_on_right(
        crate::platform::system_language()
            .is_some_and(|language| flectar_mail_core::translate::right_to_left(&language)),
    );
    // The native window is created when the event loop starts.
    let weak = app.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(app) = weak.upgrade() else {
            return;
        };
        // Only wait for creation; the returned handle is dropped at once.
        if app.window().winit_window().await.is_ok() {
            apply(&app);
            if let Some(ns_window) = app.window().with_winit_window(ns_window).flatten() {
                follow_full_screen(ns_window);
            }
        }
    });
}

pub(super) fn set_integrated(app: &AppWindow, integrated: bool) {
    INTEGRATED.set(integrated);
    apply(app);
}

fn apply(app: &AppWindow) {
    let integrated = INTEGRATED.get();
    let lights = app
        .window()
        .with_winit_window(|window: &winit::window::Window| {
            let view = ns_view(window)?;
            let ns_window = view.window()?;
            let mut mask = ns_window.styleMask();
            let full_screen = mask.contains(NSWindowStyleMask::FullScreen);
            if mask.contains(NSWindowStyleMask::FullSizeContentView) != integrated {
                // AppKit keeps the content's size, not the window's, and
                // takes the keys from the content.
                let frame = ns_window.frame();
                window.set_unified_titlebar(integrated);
                mask.set(NSWindowStyleMask::FullSizeContentView, integrated);
                ns_window.setStyleMask(mask);
                if !full_screen {
                    ns_window.setFrame_display(frame, true);
                }
                ns_window.makeFirstResponder(Some(&view));
            }
            ns_window.setTitlebarAppearsTransparent(integrated && !full_screen);
            ns_window.setTitleVisibility(if integrated {
                NSWindowTitleVisibility::Hidden
            } else {
                NSWindowTitleVisibility::Visible
            });
            ns_window.setMovable(!integrated);
            // Full screen has them in the bar that comes down with the menu
            // bar.
            if integrated && !full_screen {
                traffic_lights(&ns_window)
            } else {
                None
            }
        })
        .flatten();
    if let Some(lights) = lights {
        let chrome = app.global::<WindowChrome>();
        chrome.set_traffic_light_x(lights.x as f32);
        chrome.set_traffic_lights_on_right(lights.on_right);
        chrome.set_traffic_light_spacing(lights.spacing as f32);
        chrome.set_traffic_light_size(lights.size as f32);
    }
}

/// In full screen the title bar comes down over the toolbars with the menu
/// bar, and a transparent one would show them under the traffic lights.
fn follow_full_screen(ns_window: Retained<NSWindow>) {
    // SAFETY: the names are constants of AppKit.
    let changes = unsafe {
        [
            (NSWindowDidEnterFullScreenNotification, true),
            (NSWindowWillExitFullScreenNotification, false),
        ]
    };
    for (name, full_screen) in changes {
        let window = ns_window.clone();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            window.setTitlebarAppearsTransparent(INTEGRATED.get() && !full_screen);
        });
        // SAFETY: AppKit posts these on the main thread, where the observer
        // without a queue is called too.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(name),
                Some(&ns_window),
                None,
                &block,
            )
        };
        // The main window lasts as long as the app, and so does the observer.
        std::mem::forget(observer);
    }
}

/// Give what AppKit draws the light or dark appearance the app has: title
/// bars, menus and panels, and the sidebar of the Apple-style look. Where the
/// app's is the system's, AppKit goes by that itself.
pub(super) fn appearance_changed(app: &AppWindow) {
    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    // SAFETY: the names are constants of AppKit.
    let name = unsafe {
        match app.get_theme_mode().as_str() {
            "light" => Some(NSAppearanceNameAqua),
            "dark" => Some(NSAppearanceNameDarkAqua),
            _ => None,
        }
    };
    let appearance = name.and_then(NSAppearance::appearanceNamed);
    NSApplication::sharedApplication(main_thread).setAppearance(appearance.as_deref());
}

/// The view that `window` draws in, while the native window exists.
#[cfg(appkit_look)]
pub(super) fn view(window: &slint::Window) -> Option<Retained<NSView>> {
    window.with_winit_window(ns_view).flatten()
}

/// Whether `native` is the window that `window` draws in.
pub(super) fn draws_in(window: &slint::Window, native: &NSWindow) -> bool {
    window
        .with_winit_window(ns_window)
        .flatten()
        .is_some_and(|window| std::ptr::eq(&*window, native))
}

fn ns_window(window: &winit::window::Window) -> Option<Retained<NSWindow>> {
    ns_view(window)?.window()
}

fn ns_view(window: &winit::window::Window) -> Option<Retained<NSView>> {
    let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    // SAFETY: winit's content view outlives this call, and winit only hands
    // out its window on the main thread.
    unsafe { Retained::retain(handle.ns_view.cast().as_ptr()) }
}

/// Where AppKit has the traffic lights: how far the close button is from the
/// window's side, the way from one button to the next, and their size.
struct TrafficLights {
    x: f64,
    /// They start at the right side where the Mac's own language reads from
    /// right to left, whichever the app is in.
    on_right: bool,
    spacing: f64,
    size: f64,
}

/// Toolbars reserve room from the system's own metrics, which differ between
/// macOS releases (14pt buttons 23pt apart from macOS 26).
fn traffic_lights(ns_window: &NSWindow) -> Option<TrafficLights> {
    let [close, minimize] = [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
    ]
    .map(|kind| {
        let button = ns_window.standardWindowButton(kind)?;
        Some(button.convertRect_toView(button.bounds(), None))
    });
    let (close, minimize) = (close?, minimize?);
    let spacing = minimize.origin.x - close.origin.x;
    let on_right = spacing < 0.0;
    Some(TrafficLights {
        x: if on_right {
            ns_window.frame().size.width - close.origin.x - close.size.width
        } else {
            close.origin.x
        },
        on_right,
        spacing: spacing.abs(),
        size: close.size.width,
    })
}

pub(super) fn title_bar_action(gesture: &str) -> Option<TitleBarAction> {
    if gesture != "double" {
        return None;
    }
    // System Settings > Desktop & Dock > "Double-click a window's title bar
    // to". "Fill" and an unset preference zoom, as AppKit does.
    let key = NSString::from_str("AppleActionOnDoubleClick");
    let action = NSUserDefaults::standardUserDefaults()
        .stringForKey(&key)
        .map(|value| value.to_string());
    match action.as_deref() {
        Some("None") => None,
        Some("Minimize") => Some(TitleBarAction::Minimize),
        _ => Some(TitleBarAction::ToggleMaximize),
    }
}
