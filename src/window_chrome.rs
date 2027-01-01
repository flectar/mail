//! Integrated window frame and window controls.
//!
//! The "system" frame leaves decorations to the platform. The "integrated"
//! frame removes the title bar, draws the window controls over the top
//! corners of the application's own toolbars, and lets empty toolbar space
//! move the window. Each platform keeps the window-manager behavior users
//! already rely on:
//!
//! - Windows keeps its native frame, so DWM still provides the shadow, rounded
//!   corners, Aero Snap and the system menu. Only the caption is removed, and
//!   the drawn caption buttons are reported to Windows through non-client
//!   hit-testing, which also enables the Snap Layouts flyout.
//! - macOS keeps the native traffic lights over a transparent, full-size
//!   title bar and follows the system's title-bar double-click preference.
//! - Linux draws GTK-style controls in the order configured for GTK and KDE
//!   windows, follows the desktop's title-bar click actions, and asks the
//!   window manager for its window menu.

use crate::{AppWindow, WindowChrome};
use flectar_mail_core::models::normalized_window_frame;
use slint::ComponentHandle;
#[cfg(desktop)]
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use std::cell::Cell;

#[cfg(linux_desktop)]
mod activation;
#[cfg(linux_desktop)]
mod linux;
#[cfg(linux_desktop)]
pub(crate) use linux::ask;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
/// The unread count over the taskbar button of a copy without package
/// identity, which draws its own.
#[cfg(target_os = "windows")]
mod taskbar_badge;

/// Show the unread count on the main window's taskbar button, as a copy
/// without package identity must: Windows' own badges need one.
#[cfg(target_os = "windows")]
pub(crate) fn set_taskbar_badge(badge: Option<(u32, String)>) {
    windows::set_taskbar_badge(badge);
}

/// The main window, while it exists.
#[cfg(target_os = "windows")]
pub(crate) fn main_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    windows::main_window()
}

/// Whether AppKit's `native` is the window that `window` draws in.
#[cfg(target_os = "macos")]
pub(crate) fn draws_in(window: &slint::Window, native: &objc2_app_kit::NSWindow) -> bool {
    macos::draws_in(window, native)
}

/// The view that `window` draws in, while the native window exists.
#[cfg(appkit_look)]
pub(crate) fn view(window: &slint::Window) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
    macos::view(window)
}

/// Give the system's own parts the light or dark appearance the app has:
/// AppKit's on a Mac, the main window's frame on Windows, and a phone's own.
#[cfg(any(mobile, target_os = "macos", target_os = "windows"))]
pub(crate) fn appearance_changed(app: &AppWindow) {
    #[cfg(mobile)]
    crate::platform::appearance_changed(app);
    #[cfg(target_os = "macos")]
    macos::appearance_changed(app);
    #[cfg(target_os = "windows")]
    windows::appearance_changed(app);
}

/// The same for the frame of another window, once `appearance_changed` has
/// read the app's.
#[cfg(target_os = "windows")]
pub(crate) fn follow_theme(window: &slint::Window) {
    windows::follow_theme(window);
}

/// How long the main window still counts as the one the user is looking at
/// after it lost the focus. Trays that take the focus when clicked (Windows,
/// some X11 panels) have taken it by the time the click arrives.
const RECENT_FOCUS: std::time::Duration = std::time::Duration::from_millis(500);

thread_local! {
    /// When the main window last lost the focus.
    static FOCUS_LOST: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

/// The system gave the main window the focus, or took it.
#[cfg(desktop)]
fn focus_changed(app: &AppWindow, focused: bool) {
    let chrome = app.global::<WindowChrome>();
    // X11 and macOS also call a new window inactive that never had it.
    if !focused && chrome.get_active() {
        FOCUS_LOST.with(|lost| lost.set(Some(std::time::Instant::now())));
    }
    chrome.set_active(focused);
    if focused {
        OPENING.with(slint::Timer::stop);
        chrome.set_opening(false);
    }
}

/// How long a window that opens looks like the active one without the focus.
#[cfg(desktop)]
const FIRST_FOCUS: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(desktop)]
thread_local! {
    static OPENING: slint::Timer = slint::Timer::default();
}

/// Call it as the main window is about to show.
#[cfg(desktop)]
pub(crate) fn opening(app: &AppWindow) {
    app.global::<WindowChrome>().set_opening(true);
    let app = app.as_weak();
    OPENING.with(|timer| {
        timer.start(slint::TimerMode::SingleShot, FIRST_FOCUS, move || {
            if let Some(app) = app.upgrade() {
                app.global::<WindowChrome>().set_opening(false);
            }
        });
    });
}

/// Whether the main window has the focus, or had it a moment ago.
pub(crate) fn recently_focused(app: &AppWindow) -> bool {
    focus_is_recent(
        app.global::<WindowChrome>().get_active(),
        FOCUS_LOST.with(Cell::get),
        std::time::Instant::now(),
    )
}

fn focus_is_recent(
    active: bool,
    lost: Option<std::time::Instant>,
    now: std::time::Instant,
) -> bool {
    active || lost.is_some_and(|lost| now.saturating_duration_since(lost) < RECENT_FOCUS)
}

/// The integrated frame is the default; unknown saved values fall back to the
/// system frame so a window can never start without any controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WindowFrame {
    System,
    #[default]
    Integrated,
}

impl WindowFrame {
    pub(crate) fn parse(value: &str) -> Self {
        match normalized_window_frame(value) {
            "integrated" => Self::Integrated,
            _ => Self::System,
        }
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Integrated => "integrated",
        }
    }
}

/// What a title-bar gesture does, in the vocabulary GNOME and KWin share.
/// Linux follows every configurable action; Windows and macOS only map the
/// gestures their own title bars support.
#[cfg_attr(not(linux_desktop), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleBarAction {
    ToggleMaximize,
    Minimize,
    Close,
    Menu,
    Lower,
}

/// Platform name shared with the window controls; empty where the platform
/// always owns the window frame.
pub(crate) const PLATFORM: &str = if cfg!(target_os = "windows") {
    "windows"
} else if cfg!(target_os = "macos") {
    "macos"
} else if cfg!(linux_desktop) {
    "linux"
} else {
    ""
};

thread_local! {
    static STARTUP_FRAME: Cell<WindowFrame> = const { Cell::new(WindowFrame::System) };
    /// Set while a composer's or a conversation's window is being created.
    #[cfg(desktop)]
    static CREATING_COMPOSER: Cell<bool> = const { Cell::new(false) };
}

/// Native window attributes for the main window, applied by the backend
/// selector before the window is created. Composer and conversation windows
/// keep the platform's own frame.
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[cfg_attr(target_os = "windows", allow(unused_variables))]
pub(crate) fn window_attributes(
    startup: WindowFrame,
) -> impl Fn(winit::window::WindowAttributes) -> winit::window::WindowAttributes + 'static {
    move |attributes| {
        if CREATING_COMPOSER.get() {
            #[cfg(target_os = "windows")]
            let attributes = windows::composer_window_attributes(attributes);
            return attributes;
        }
        #[cfg(target_os = "windows")]
        let attributes = windows::window_attributes(attributes);
        #[cfg(target_os = "macos")]
        let attributes = macos::window_attributes(attributes, startup);
        attributes
    }
}

/// Create a window other than the main one: a composer's or a
/// conversation's. The winit backend applies the attributes hook while the
/// component creates its window, so the hook can tell them apart: only the
/// main window gets the integrated frame.
#[cfg(desktop)]
pub(crate) fn secondary_window<T>(
    create: impl FnOnce() -> Result<T, slint::PlatformError>,
) -> Result<T, slint::PlatformError> {
    CREATING_COMPOSER.set(true);
    let window = create();
    CREATING_COMPOSER.set(false);
    window
}

/// Prepare platform hooks that must observe native window creation. Call
/// after selecting the backend and before showing the main window.
pub(crate) fn prepare(startup: WindowFrame) {
    STARTUP_FRAME.set(startup);
    #[cfg(target_os = "windows")]
    windows::prepare(startup);
}

pub(crate) fn register(app: &AppWindow, #[cfg(linux_desktop)] asked: linux::Asked) {
    let chrome = app.global::<WindowChrome>();
    chrome.set_platform(PLATFORM.into());

    let weak = app.as_weak();
    chrome.on_minimize(move || {
        if let Some(app) = weak.upgrade() {
            minimize(app.window());
        }
    });
    let weak = app.as_weak();
    chrome.on_toggle_maximize(move || {
        if let Some(app) = weak.upgrade() {
            toggle_maximized(app.window());
        }
    });
    let weak = app.as_weak();
    chrome.on_close(move || {
        if let Some(app) = weak.upgrade() {
            close(app.window());
        }
    });

    #[cfg(linux_desktop)]
    linux::register(app, asked);
    #[cfg(target_os = "windows")]
    windows::register(app);
    #[cfg(target_os = "macos")]
    macos::register(app);
    apply_preference(app, STARTUP_FRAME.get());

    #[cfg(desktop)]
    register_desktop_events(app);
}

/// One of the keys `Shortcuts.quit` lists, Control+Q unless changed in
/// Settings. Never while Settings waits for a key to give an action.
#[cfg(linux_desktop)]
pub(crate) fn is_quit(
    key: &winit::keyboard::Key,
    modifiers: winit::keyboard::ModifiersState,
) -> bool {
    !crate::shortcuts::recording()
        && crate::shortcuts::winit_press(key, modifiers)
            .is_some_and(|press| crate::shortcuts::pressed(&press, &["quit"]).is_some())
}

/// Quit for Control+Q, or the key Settings gives Quit, pressed in any of
/// the app's windows, as GNOME and KDE have it. Messages being written go to
/// Drafts as the app ends, and unsaved changes in a form are asked about
/// first. Returns whether it was that key.
#[cfg(linux_desktop)]
pub(crate) fn quit_key(
    app: &AppWindow,
    event: &winit::event::KeyEvent,
    modifiers: winit::keyboard::ModifiersState,
) -> bool {
    let quits = event.state.is_pressed() && !event.repeat && is_quit(&event.logical_key, modifiers);
    if quits {
        crate::window_controller::ask_to_quit(app);
    }
    quits
}

/// Undo's key, pressed in `window`, takes back what the notice tells of (see
/// [`crate::undo::key_pressed`]). Returns whether it was that key.
#[cfg(desktop)]
pub(crate) fn undo_key(
    app: &AppWindow,
    window: &slint::Window,
    event: &winit::event::KeyEvent,
    modifiers: winit::keyboard::ModifiersState,
) -> bool {
    event.state.is_pressed()
        && !event.repeat
        && crate::shortcuts::winit_press(&event.logical_key, modifiers)
            .is_some_and(|press| crate::undo::key_pressed(app, window, &press))
}

#[cfg(desktop)]
fn register_desktop_events(app: &AppWindow) {
    let chrome = app.global::<WindowChrome>();
    // Wayland and Windows say nothing of a window that never gets the focus.
    chrome.set_active(false);
    let weak = app.as_weak();
    chrome.on_title_bar_gesture(move |gesture, x, y| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if let Some(action) = title_bar_action(&app, &gesture) {
            perform(&app, action, x, y);
        }
    });

    // Slint keeps one winit event filter per window; this module owns it.
    let weak = app.as_weak();
    let modifiers = Cell::new(winit::keyboard::ModifiersState::empty());
    crate::next_frame::report_redraws();
    app.window().on_winit_window_event(move |_, event| {
        let Some(app) = weak.upgrade() else {
            return EventResult::Propagate;
        };
        // Input, resizing and focus changes leave freed memory behind; return
        // it once the window goes still. Repaints don't count: a blinking text
        // cursor would keep the countdown from ever ending.
        if matches!(event, winit::event::WindowEvent::RedrawRequested) {
            #[cfg(appkit_look)]
            crate::look::apple::sidebar::before_frame(&app);
            // Work waiting for this frame runs once it is drawn.
            crate::next_frame::redraw();
            crate::spare_frames::drawn();
        } else {
            crate::memory::window_used();
        }
        PRESSED.set(matches!(
            event,
            winit::event::WindowEvent::MouseInput {
                state: winit::event::ElementState::Pressed,
                ..
            }
        ));
        // A key pressed anywhere hands help to the keyboard, so the help of a
        // control under a resting pointer does not stay over what the key
        // opened.
        if let winit::event::WindowEvent::KeyboardInput { event, .. } = event
            && event.state.is_pressed()
        {
            crate::label_keys::note_key(event, modifiers.get());
            app.global::<crate::ActionTooltip>().set_keyboard(true);
        }
        #[cfg(linux_desktop)]
        if let winit::event::WindowEvent::KeyboardInput { event, .. } = event
            && quit_key(&app, event, modifiers.get())
        {
            return EventResult::PreventDefault;
        }
        if let winit::event::WindowEvent::KeyboardInput { event, .. } = event
            && undo_key(&app, app.window(), event, modifiers.get())
        {
            return EventResult::PreventDefault;
        }
        match event {
            winit::event::WindowEvent::ModifiersChanged(state) => modifiers.set(state.state()),
            // Files dragged from elsewhere go into an open message.
            winit::event::WindowEvent::HoveredFile(_) => crate::composer::files_hovered(true),
            winit::event::WindowEvent::HoveredFileCancelled => {
                crate::composer::files_hovered(false)
            }
            winit::event::WindowEvent::DroppedFile(path) => {
                crate::composer::file_dropped(path.clone())
            }
            // Tab shortcuts work wherever focus is, as in a browser, except in
            // the composer and the calendar editor, which keep their keys
            // (a minimized composer doesn't).
            // Like the dimmed tabs, they wait while a dialog is open.
            winit::event::WindowEvent::KeyboardInput { event, .. }
                if event.state.is_pressed()
                    && app.global::<crate::TabsUi>().get_enabled()
                    && !app.global::<crate::ComposerUi>().get_modal()
                    && !app.get_calendar_editor_shown()
                    && !app.get_dialog_open() =>
            {
                if let Some(command) = crate::tabs::shortcut(&event.logical_key, modifiers.get()) {
                    app.global::<crate::TabsUi>()
                        .invoke_command(command.key().into());
                    return EventResult::PreventDefault;
                }
            }
            // A mouse's back button closes an open menu first, as a click
            // outside it does, and then steps back through the app's screens.
            // Forward opens again the message back closed, as in a browser.
            winit::event::WindowEvent::MouseInput {
                state: winit::event::ElementState::Pressed,
                button: winit::event::MouseButton::Back,
                ..
            } => {
                if crate::popup_back::close_top_popup(app.window()) || app.invoke_navigate_back() {
                    return EventResult::PreventDefault;
                }
            }
            winit::event::WindowEvent::MouseInput {
                state: winit::event::ElementState::Pressed,
                button: winit::event::MouseButton::Forward,
                ..
            } => {
                if app.invoke_navigate_forward() {
                    return EventResult::PreventDefault;
                }
            }
            #[cfg(system_material)]
            winit::event::WindowEvent::CursorMoved { .. } => {
                crate::look::windows::settings::pointer_moved(&app);
            }
            winit::event::WindowEvent::Focused(focused) => {
                focus_changed(&app, *focused);
                #[cfg(appkit_look)]
                crate::look::apple::settings::set_in_front(&app, *focused);
                if *focused {
                    crate::default_email_app::window_focused(&app);
                    crate::notifications::ui::refresh_availability();
                }
                #[cfg(linux_desktop)]
                if *focused && app.global::<WindowChrome>().get_integrated() {
                    linux::refresh(&app);
                }
                // A window with the focus isn't minimized, and one that shows
                // for the first time isn't either. The X server answers that
                // only once the window manager is done with the window.
                if cfg!(linux_desktop) && *focused {
                    crate::window_controller::minimized_changed(&app, false);
                } else if crate::next_frame::is_drawn() {
                    report_minimized(&app);
                }
            }
            winit::event::WindowEvent::Moved(_) => {
                crate::window_places::changed(crate::window_places::Kind::Main, &app);
            }
            winit::event::WindowEvent::Resized(size) => {
                crate::window_places::changed(crate::window_places::Kind::Main, &app);
                // Windows reports minimizing as a resize to zero.
                if size.width == 0
                    || size.height == 0
                    || crate::window_controller::reported_minimized()
                {
                    report_minimized(&app);
                }
            }
            winit::event::WindowEvent::Occluded(_) => report_minimized(&app),
            // X11 may restore a window without another event; its first frame
            // is the earliest reliable signal.
            winit::event::WindowEvent::RedrawRequested
                if crate::window_controller::reported_minimized() =>
            {
                report_minimized(&app);
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

/// Forward the platform's minimized state to the window lifecycle. Wayland
/// cannot report it, so nothing is released there.
#[cfg(desktop)]
fn report_minimized(app: &AppWindow) {
    if let Some(minimized) = app
        .window()
        .with_winit_window(|window| window.is_minimized())
        .flatten()
    {
        crate::window_controller::minimized_changed(app, minimized);
    }
}

/// Apply a saved preference. Every desktop platform switches immediately.
pub(crate) fn apply_preference(app: &AppWindow, frame: WindowFrame) {
    let chrome = app.global::<WindowChrome>();
    chrome.set_preference(frame.key().into());
    let integrated = !PLATFORM.is_empty() && frame == WindowFrame::Integrated;
    chrome.set_integrated(integrated);
    #[cfg(linux_desktop)]
    if integrated {
        linux::refresh(app);
    }
    #[cfg(target_os = "windows")]
    windows::set_enabled(integrated);
    #[cfg(target_os = "macos")]
    macos::set_integrated(app, integrated);
}

#[cfg(desktop)]
#[cfg_attr(not(linux_desktop), allow(unused_variables))]
fn title_bar_action(app: &AppWindow, gesture: &str) -> Option<TitleBarAction> {
    #[cfg(linux_desktop)]
    return linux::title_bar_action(app, gesture);
    #[cfg(target_os = "windows")]
    return windows::title_bar_action(gesture);
    #[cfg(target_os = "macos")]
    return macos::title_bar_action(gesture);
    #[allow(unreachable_code)]
    None
}

#[cfg(desktop)]
fn perform(app: &AppWindow, action: TitleBarAction, x: f32, y: f32) {
    let window = app.window();
    match action {
        TitleBarAction::ToggleMaximize => toggle_maximized(window),
        TitleBarAction::Minimize => minimize(window),
        TitleBarAction::Close => close(window),
        TitleBarAction::Menu => show_window_menu(window, x, y),
        TitleBarAction::Lower => {
            #[cfg(linux_desktop)]
            linux::lower(window);
        }
    }
}

/// Open the window manager's window menu at a window-relative position.
#[cfg(desktop)]
fn show_window_menu(window: &slint::Window, x: f32, y: f32) {
    // Winit implements the window menu on Windows and Wayland.
    #[cfg(linux_desktop)]
    if linux::show_x11_window_menu(window) {
        return;
    }
    let scale = window.scale_factor();
    window.with_winit_window(|window| {
        window.show_window_menu(winit::dpi::PhysicalPosition::new(
            f64::from(x * scale),
            f64::from(y * scale),
        ));
    });
}

#[cfg(desktop)]
thread_local! {
    /// Whether the main window's latest event is the press of a mouse button.
    static PRESSED: Cell<bool> = const { Cell::new(false) };
}

/// Draws what the press of a mouse button changed at once, as
/// [`draw_at_once`] does. The pointer often reached what it presses a moment
/// before, and that still fades in. A held key goes on at the beat, so it
/// draws no more frames than the display shows.
pub(crate) fn draw_press_at_once(window: &slint::Window) {
    #[cfg(desktop)]
    if PRESSED.get() {
        draw_at_once(window);
    }
    #[cfg(not(desktop))]
    let _ = window;
}

/// Draws what just changed without waiting for the next beat of 60 a second,
/// which Slint keeps on X11 by a timer. A change that follows right after
/// another one would wait there for up to a beat, and nothing is gained by it,
/// as no display is waited for. Elsewhere the display sets the pace.
pub(crate) fn draw_at_once(window: &slint::Window) {
    #[cfg(linux_desktop)]
    linux::draw_at_once(window);
    #[cfg(not(linux_desktop))]
    let _ = window;
}

/// Minimize a window. Wayland never tells whether a window is minimized, so
/// winit can't say it, and Slint would record the first request for good and
/// drop every later one. There the request goes straight to winit, and Slint
/// never takes the window for minimized.
pub(crate) fn minimize(window: &slint::Window) {
    #[cfg(desktop)]
    if window.with_winit_window(|window| {
        let unknowable = window.is_minimized().is_none();
        if unknowable {
            window.set_minimized(true);
        }
        unknowable
    }) == Some(true)
    {
        return;
    }
    window.set_minimized(true);
}

fn toggle_maximized(window: &slint::Window) {
    window.set_maximized(!window.is_maximized());
}

/// Keep the launcher's activation token and clear it from the environment.
///
/// # Safety
///
/// Changes the environment: no other thread may be running.
#[cfg(desktop)]
pub(crate) unsafe fn take_launch_activation_token() {
    // SAFETY: forwarded from the caller.
    #[cfg(linux_desktop)]
    unsafe {
        activation::take_launch_token()
    };
}

/// The activation token this process was launched with, for its first window
/// or to forward to an already running instance.
#[cfg(desktop)]
pub(crate) fn launch_activation_token() -> Option<String> {
    #[cfg(linux_desktop)]
    return activation::launch_token();
    #[cfg(not(linux_desktop))]
    None
}

/// A later launch was handed to this process with `token`, which from now on
/// is the one for a process that replaces it.
#[cfg(desktop)]
pub(crate) fn launched_again(token: Option<String>) {
    #[cfg(linux_desktop)]
    activation::launched_again(token);
    #[cfg(not(linux_desktop))]
    let _ = token;
}

/// The window is on screen. A token it used is of no use to a process that
/// replaces this one later.
#[cfg(desktop)]
#[cfg_attr(not(any(linux_desktop, feature = "gpu-renderer")), allow(dead_code))]
pub(crate) fn launch_shown() {
    #[cfg(linux_desktop)]
    activation::shown();
}

/// The token of the last launch as an environment variable, so a process that
/// replaces this one can still use it.
#[cfg(desktop)]
pub(crate) fn launch_activation_variable() -> Option<(&'static str, String)> {
    #[cfg(linux_desktop)]
    return activation::launch_token_variable();
    #[cfg(not(linux_desktop))]
    None
}

/// Ask the platform to focus a window, using a launcher's activation
/// token where the desktop requires one. A window shown from the tray is
/// created again first, so this waits for the native window.
#[cfg(desktop)]
pub(crate) fn focus(
    app: &(impl slint::ComponentHandle + 'static),
    activation_token: Option<String>,
) {
    let app = app.as_weak();
    let _ = slint::spawn_local(async move {
        let Some(app) = app.upgrade() else {
            return;
        };
        let Ok(window) = app.window().winit_window().await else {
            return;
        };
        #[cfg(linux_desktop)]
        if let Some(token) = activation_token.as_deref() {
            let activated = activation::activate(&window, token);
            activation::used(token);
            // A start that ends in the graphics driver leaves no window, and
            // the process that takes over opens one for the same launch.
            if !crate::gpu_start::under_way() {
                launch_shown();
            }
            if activated {
                return;
            }
        }
        #[cfg(not(linux_desktop))]
        let _ = activation_token;
        window.focus_window();
    });
}

/// Prepare platform hooks before the main window is shown again. Hiding it
/// destroys the native window, and Slint creates the new one without the
/// attributes hook passed to the backend selector.
pub(crate) fn before_show(app: &AppWindow) {
    #[cfg(target_os = "windows")]
    windows::rearm();
    #[cfg(appkit_look)]
    crate::look::apple::sidebar::before_show(app);
    // The new window doesn't have the focus the one before was closed with.
    #[cfg(desktop)]
    if !app.window().has_winit_window() {
        app.global::<WindowChrome>().set_active(false);
        opening(app);
    }
    let _ = app;
}

/// Follow the same path as the platform close button so tray and
/// back-navigation policies apply unchanged.
fn close(window: &slint::Window) {
    window.dispatch_event(slint::platform::WindowEvent::CloseRequested);
}

#[cfg(all(test, linux_desktop))]
mod tests {
    use super::is_quit;
    use super::winit::keyboard::{Key, ModifiersState, NamedKey};

    #[test]
    fn only_control_q_quits() {
        let _list = crate::shortcuts::use_listed_defaults();
        let control = ModifiersState::CONTROL;
        let q = Key::Character("q".into());
        assert!(is_quit(&q, control));
        assert!(is_quit(&Key::Character("Q".into()), control));
        assert!(!is_quit(&q, ModifiersState::empty()));
        assert!(!is_quit(&q, control | ModifiersState::SHIFT));
        assert!(!is_quit(&q, control | ModifiersState::ALT));
        assert!(!is_quit(&Key::Character("w".into()), control));
        assert!(!is_quit(&Key::Named(NamedKey::Escape), control));
    }
}

#[cfg(test)]
mod focus_tests {
    use super::{RECENT_FOCUS, focus_is_recent};
    use std::time::{Duration, Instant};

    #[test]
    fn a_tray_that_took_the_focus_a_moment_ago_still_counts_it() {
        let now = Instant::now();
        assert!(focus_is_recent(true, None, now));
        assert!(!focus_is_recent(false, None, now));
        assert!(focus_is_recent(
            false,
            Some(now - Duration::from_millis(100)),
            now
        ));
        assert!(!focus_is_recent(false, Some(now - RECENT_FOCUS), now));
    }
}

#[cfg(all(test, desktop))]
mod active_tests {
    use super::*;
    use slint::platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    };
    use std::rc::Rc;

    struct Headless(Rc<MinimalSoftwareWindow>, Rc<Cell<std::time::Duration>>);

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }

        fn duration_since_start(&self) -> std::time::Duration {
            self.1.get()
        }
    }

    /// New mail is told of, and the tray icon brings the window to the front,
    /// unless the user is looking at the window.
    #[test]
    fn a_window_without_the_focus_yet_is_not_the_active_one() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(std::time::Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless(window, clock.clone()))).unwrap();
        let app = AppWindow::new().unwrap();
        let active = || app.global::<WindowChrome>().get_active();
        let looks_active = || app.global::<WindowChrome>().get_looks_active();
        let wait = |time| {
            clock.set(clock.get() + time);
            slint::platform::update_timers_and_animations();
        };

        register_desktop_events(&app);
        opening(&app);
        assert!(!active() && looks_active());
        focus_changed(&app, false);
        assert!(!recently_focused(&app), "it never had the focus");
        focus_changed(&app, true);
        assert!(active() && looks_active());

        // Closed with the focus, and shown again without it.
        before_show(&app);
        assert!(!active() && !recently_focused(&app));
        focus_changed(&app, true);
        focus_changed(&app, false);
        assert!(!active() && recently_focused(&app));
        assert!(!looks_active(), "a window that lost it shows that at once");

        before_show(&app);
        wait(FIRST_FOCUS / 2);
        focus_changed(&app, false);
        assert!(!active() && looks_active());
        wait(FIRST_FOCUS);
        assert!(!looks_active(), "nobody gave it the focus");
    }
}
