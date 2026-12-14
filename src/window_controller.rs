//! Native window and system-tray lifecycle wiring.
//!
//! Window close behavior, tray actions, background resource release, and
//! persistence of the close-to-tray, sign-in and window-frame preferences form
//! one lifecycle boundary. Keeping that boundary here makes the application
//! composition root independent of platform window policy.

use super::*;
use crate::tray_ui::FlectarTray;

#[cfg(target_os = "macos")]
mod macos;

/// How long the window must stay minimized before its rendering buffers are
/// released. Shorter interruptions keep the rendered message ready.
#[cfg(desktop)]
const MINIMIZED_RELEASE_DELAY: Duration = Duration::from_secs(10);
/// Let Slint destroy the native surface and process pending property changes
/// that may still own image references before returning memory.
pub(super) const TRIM_DELAY: Duration = Duration::from_millis(250);
/// Coalesces the burst of startup updates applied while the window is hidden.
const HIDDEN_TRIM_DELAY: Duration = Duration::from_secs(1);

thread_local! {
    static LIFECYCLE: Lifecycle = Lifecycle::default();
}

#[derive(Default)]
struct Lifecycle {
    minimized_release: Timer,
    hidden_trim: Timer,
    /// The last minimized state reported by the platform.
    minimized: Cell<bool>,
    /// Rendering was suspended because the window stayed minimized.
    released_while_minimized: Cell<bool>,
    /// Deferred until the window is first shown after a background start.
    first_show: RefCell<Vec<Box<dyn FnOnce()>>>,
    /// Maximized and full-screen state when the window was hidden.
    hidden_state: Cell<(bool, bool)>,
    /// The main window was closed while messages were being written or
    /// read in their own windows; the application ends when the last one
    /// closes.
    quit_after_composers: Cell<bool>,
    /// When the last click on the tray icon that counted arrived.
    last_tray_click: Cell<Option<Instant>>,
}

pub(super) fn create_and_register_window_lifecycle(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
) -> Result<Option<FlectarTray>, slint::PlatformError> {
    #[cfg(not(any(mobile, feature = "flatpak")))]
    let tray = Some(FlectarTray::new()?);
    #[cfg(any(mobile, feature = "flatpak"))]
    let tray: Option<FlectarTray> = None;

    #[cfg(mobile)]
    {
        app.set_close_to_tray(false);
        app.set_show_tray_icon(false);
        app.set_start_minimized(false);
        app.set_integrations_available(false);
    }
    // The Flatpak has no tray icon: closing keeps it running in the
    // background, and Settings says so.
    #[cfg(feature = "flatpak")]
    app.set_tray_supported(false);

    if let Some(tray) = tray.as_ref() {
        // The icon follows its setting however that changes: from Settings,
        // a restored backup or a reset.
        tray.set_enabled(app.get_show_tray_icon());
        let tray_for_setting = tray.as_weak();
        app.on_show_tray_icon_changed(move |shown| {
            if let Some(tray) = tray_for_setting.upgrade() {
                tray.set_enabled(shown);
            }
        });
        crate::tray::attach(app, tray, runtime);

        let app_for_tray = app.as_weak();
        tray.on_show_window(move || {
            if let Some(app) = app_for_tray.upgrade() {
                activate(&app, None);
            }
        });
        let app_for_tray_click = app.as_weak();
        tray.on_toggle_window(move || {
            if let Some(app) = app_for_tray_click.upgrade() {
                toggle_from_tray(&app);
            }
        });
        let app_for_tray_quit = app.as_weak();
        tray.on_quit_app(move || match app_for_tray_quit.upgrade() {
            Some(app) => quit(&app),
            None => {
                let _ = slint::quit_event_loop();
            }
        });
    }

    // Opening the running app from the Dock or Finder shows its window.
    #[cfg(target_os = "macos")]
    {
        let app = app.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            macos::on_reopen(move || {
                if let Some(app) = app.upgrade() {
                    activate(&app, None);
                }
            });
        });
    }

    let app_for_close = app.as_weak();
    #[cfg(feature = "flatpak")]
    let runtime = runtime.clone();
    app.window().on_close_requested(move || {
        let Some(app) = app_for_close.upgrade() else {
            return slint::CloseRequestResponse::HideWindow;
        };
        // On a phone the system's back arrives as a close request: one step
        // back through the app's screens, as a mouse's back button takes.
        #[cfg(mobile)]
        let stepped_back = app.invoke_navigate_back();
        #[cfg(not(mobile))]
        let stepped_back = app.invoke_system_back_requested();
        if stepped_back {
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        if app.get_close_to_tray() {
            prepare_for_tray(&app);
            #[cfg(feature = "flatpak")]
            describe_background(&app, &runtime);
            slint::CloseRequestResponse::HideWindow
        } else if other_windows() > 0 {
            LIFECYCLE.with(|lifecycle| lifecycle.quit_after_composers.set(true));
            prepare_for_tray(&app);
            slint::CloseRequestResponse::HideWindow
        } else {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        }
    });

    Ok(tray)
}

/// End the app, as Quit in the tray menu or a desktop's background-apps list
/// asks.
pub(super) fn quit(app: &AppWindow) {
    let _ = app.hide();
    let _ = slint::quit_event_loop();
}

/// Tell the desktop, in the current language, what the Flatpak does while
/// its window is closed: GNOME lists it under Background Apps with this line.
#[cfg(feature = "flatpak")]
pub(super) fn describe_background(app: &AppWindow, runtime: &tokio::runtime::Handle) {
    let status = app.global::<I18n>().invoke_background_status().to_string();
    runtime.spawn(crate::autostart::set_background_status(status));
}

pub(super) fn prepare_for_tray(app: &AppWindow) {
    let window = app.window();
    let state = (window.is_maximized(), window.is_fullscreen());
    LIFECYCLE.with(|lifecycle| {
        lifecycle.minimized_release.stop();
        lifecycle.released_while_minimized.set(false);
        lifecycle.hidden_state.set(state);
    });
    app.invoke_suspend_rendering(true);
    slint::Timer::single_shot(TRIM_DELAY, release_free_memory);
}

/// The windows of the app's other than the main one: composers' and
/// conversations'.
fn other_windows() -> usize {
    #[cfg(desktop)]
    let conversations = crate::reader_window::open_windows();
    #[cfg(mobile)]
    let conversations = 0;
    composer::open_windows() + conversations
}

/// A composer's or a conversation's window closed. Once the last one is
/// gone, a main window that was closed while they were open ends the
/// application.
pub(super) fn window_closed() {
    if LIFECYCLE.with(|lifecycle| lifecycle.quit_after_composers.get()) && other_windows() == 0 {
        let _ = slint::quit_event_loop();
    }
}

pub(super) fn show_from_tray(app: &AppWindow) {
    LIFECYCLE.with(|lifecycle| lifecycle.quit_after_composers.set(false));
    crate::window_chrome::before_show();
    if let Err(error) = app.show() {
        eprintln!("could not restore window: {error}");
        return;
    }
    // A start in the tray shows the window here first.
    #[cfg(desktop)]
    crate::window_places::shown(crate::window_places::Kind::Main, app);
    let (maximized, fullscreen) = LIFECYCLE.with(|lifecycle| {
        lifecycle.minimized.set(false);
        lifecycle.hidden_state.take()
    });
    restore_window_state(app, maximized, fullscreen);
    app.invoke_suspend_rendering(false);
    app.window().request_redraw();
    for hook in LIFECYCLE.with(|lifecycle| lifecycle.first_show.take()) {
        hook();
    }
}

/// The recreated native window starts out normal, while Slint still records
/// the old state and so ignores a request to set it again. Apply it to the
/// native window directly; Slint follows the resulting resize.
fn restore_window_state(app: &AppWindow, maximized: bool, fullscreen: bool) {
    #[cfg(desktop)]
    if maximized || fullscreen {
        use slint::winit_030::{WinitWindowAccessor, winit::window::Fullscreen};
        let app = app.as_weak();
        // The native window is created again after `show` returns.
        let _ = slint::spawn_local(async move {
            let Some(app) = app.upgrade() else {
                return;
            };
            let Ok(window) = app.window().winit_window().await else {
                return;
            };
            if fullscreen {
                window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            } else {
                window.set_maximized(true);
            }
        });
    }
    #[cfg(mobile)]
    let _ = (app, maximized, fullscreen);
}

/// A click on the tray icon. The window the user is looking at goes to the
/// tray, as closing it does with close-to-tray on; a hidden, minimized or
/// covered window comes to them instead.
fn toggle_from_tray(app: &AppWindow) {
    let counts = LIFECYCLE.with(|lifecycle| {
        tray_click_counts(
            &lifecycle.last_tray_click,
            Instant::now(),
            double_click_time(),
        )
    });
    if !counts {
        return;
    }
    let window = app.window();
    if window.is_visible() && !window.is_minimized() && crate::window_chrome::recently_focused(app)
    {
        prepare_for_tray(app);
        if let Err(error) = app.hide() {
            eprintln!("could not hide window: {error}");
        }
    } else {
        activate(app, None);
    }
}

/// Whether a click on the tray icon at `now` counts. A double-click arrives
/// as two clicks, and the second would undo the first, so a click within the
/// double-click time of the last one that counted doesn't.
fn tray_click_counts(last: &Cell<Option<Instant>>, now: Instant, double_click: Duration) -> bool {
    if last
        .get()
        .is_some_and(|last| now.saturating_duration_since(last) < double_click)
    {
        return false;
    }
    last.set(Some(now));
    true
}

/// The longest time between the two clicks of a double-click: the system's
/// setting on Windows, and elsewhere the 500 ms Slint uses for the app's own
/// double-clicks.
fn double_click_time() -> Duration {
    #[cfg(target_os = "windows")]
    {
        // SAFETY: takes no arguments and only reads a system setting.
        let millis =
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
        Duration::from_millis(u64::from(millis))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Duration::from_millis(500)
    }
}

/// Bring the window to the user from the tray or another launch: show it if
/// it is hidden, restore it if it is minimized, and ask for focus with the
/// launcher's activation token when one was forwarded.
pub(super) fn activate(app: &AppWindow, activation_token: Option<String>) {
    let window = app.window();
    if !window.is_visible() {
        show_from_tray(app);
    } else if window.is_minimized() {
        window.set_minimized(false);
    }
    #[cfg(desktop)]
    crate::window_chrome::focus(app, activation_token);
    #[cfg(mobile)]
    let _ = activation_token;
}

/// Return memory freed by startup work that ran while the window is hidden,
/// as after a start in the tray. Hiding the window trims on its own.
pub(super) fn trim_while_hidden(app: &AppWindow) {
    if app.window().is_visible() {
        return;
    }
    LIFECYCLE.with(|lifecycle| {
        lifecycle.hidden_trim.start(
            slint::TimerMode::SingleShot,
            HIDDEN_TRIM_DELAY,
            release_free_memory,
        );
    });
}

/// Run `hook` once the window is visible: now, or when a background start
/// first shows it.
pub(super) fn when_first_shown(app: &AppWindow, hook: impl FnOnce() + 'static) {
    if app.window().is_visible() {
        hook();
    } else {
        LIFECYCLE.with(|lifecycle| lifecycle.first_show.borrow_mut().push(Box::new(hook)));
    }
}

/// Follow platform minimize reports. A window that stays minimized releases
/// the same rendering buffers as one closed to the tray, and renders them
/// again as soon as it is restored. Platforms that cannot report minimization
/// (Wayland) keep everything rendered.
#[cfg(desktop)]
pub(crate) fn minimized_changed(app: &AppWindow, minimized: bool) {
    let changed = LIFECYCLE.with(|lifecycle| lifecycle.minimized.replace(minimized) != minimized);
    if !changed {
        return;
    }
    if minimized {
        let app = app.as_weak();
        LIFECYCLE.with(|lifecycle| {
            lifecycle.minimized_release.start(
                slint::TimerMode::SingleShot,
                MINIMIZED_RELEASE_DELAY,
                move || {
                    let Some(app) = app.upgrade() else {
                        return;
                    };
                    // Hiding to the tray already released everything.
                    if !LIFECYCLE.with(|lifecycle| lifecycle.minimized.get())
                        || !app.window().is_visible()
                        || app.get_render_suspended()
                    {
                        return;
                    }
                    LIFECYCLE.with(|lifecycle| lifecycle.released_while_minimized.set(true));
                    app.invoke_suspend_rendering(true);
                    slint::Timer::single_shot(TRIM_DELAY, release_free_memory);
                },
            );
        });
        return;
    }
    let resume = LIFECYCLE.with(|lifecycle| {
        lifecycle.minimized_release.stop();
        lifecycle.released_while_minimized.replace(false)
    });
    if resume {
        app.invoke_suspend_rendering(false);
        app.window().request_redraw();
    }
}

/// Whether the window was last reported minimized. Lets the platform event
/// filter skip minimize queries on ordinary frames and resizes.
#[cfg(desktop)]
pub(crate) fn reported_minimized() -> bool {
    LIFECYCLE.with(|lifecycle| lifecycle.minimized.get())
}

/// Whether a background start leaves the user a way back to the window. A
/// tray icon is one: Linux needs a StatusNotifier host for it, which some
/// desktops (GNOME without an extension) do not provide, while Windows and
/// macOS always have one. The Flatpak has no tray icon; opening it again
/// brings the window back, and GNOME lists it under Background Apps meanwhile.
#[cfg(desktop)]
pub(super) fn can_start_hidden(runtime: &tokio::runtime::Handle) -> bool {
    if cfg!(feature = "flatpak") {
        return true;
    }
    #[cfg(linux_desktop)]
    return runtime.block_on(status_notifier_host_registered());
    #[cfg(not(linux_desktop))]
    {
        let _ = runtime;
        true
    }
}

#[cfg(linux_desktop)]
async fn status_notifier_host_registered() -> bool {
    use ashpd::zbus;
    let query = async {
        let connection = zbus::Connection::session().await.ok()?;
        let watcher = zbus::Proxy::new(
            &connection,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        )
        .await
        .ok()?;
        watcher
            .get_property::<bool>("IsStatusNotifierHostRegistered")
            .await
            .ok()
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(1), query).await,
        Ok(Some(true))
    )
}

/// Return memory once the window has gone to the tray or stayed minimized.
fn release_free_memory() {
    crate::memory::release_free_heap();
    #[cfg(target_os = "windows")]
    crate::memory::trim_working_set();
}

pub(super) fn register_window_preference_callbacks(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    // Spelling languages, the startup entry and the default email app can also
    // change in the system's own settings, so read them again whenever
    // Settings appears: from the rail, a tab or a shortcut into a settings page.
    #[cfg(desktop)]
    let launch_at_login = LaunchAtLogin::register(app, runtime);
    #[cfg(desktop)]
    let default_email_app = crate::default_email_app::DefaultEmailAppRow::register(app, runtime);
    let app_weak = app.as_weak();
    app.on_settings_shown(move || {
        if let Some(app) = app_weak.upgrade() {
            let window = app.as_weak();
            crate::spelling::settings_shown(move |installed| {
                let _ =
                    window.upgrade_in_event_loop(move |app| app.set_spelling_installed(installed));
            });
            #[cfg(desktop)]
            {
                launch_at_login.refresh(&app, false);
                if let Some(default_email_app) = &default_email_app {
                    default_email_app.refresh(&app);
                }
            }
        }
    });

    let app_weak = app.as_weak();
    let state_for_frame = Rc::clone(state);
    let runtime_for_frame = runtime.clone();
    app.global::<WindowChrome>().on_choose(move |integrated| {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        let frame = if integrated {
            window_chrome::WindowFrame::Integrated
        } else {
            window_chrome::WindowFrame::System
        };
        window_chrome::apply_preference(&app, frame);
        let Some(core) = state_for_frame.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain("Window frame updated for this session."));
            return;
        };
        match runtime_for_frame.block_on(core.set_window_frame(frame.key())) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Window frame preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save window frame preference: {}",
                error,
            )),
        }
    });

    let state = Rc::clone(state);
    let runtime = runtime.clone();
    let choose = Rc::new(move |app: &AppWindow, choice: TrayChoice, enabled: bool| {
        // The switch has already moved when its toggle arrives.
        let before = choice.before(TrayPreferences::shown(app), enabled);
        if cfg!(mobile) {
            TrayPreferences::default().show(app);
            app.set_sync_status(UiMessage::plain(
                "System tray behavior is unavailable in this package.",
            ));
            return;
        }
        let next = choice.applied(before, enabled);
        next.show(app);
        let core = state.borrow().core.clone();
        // The Flatpak may run with its window closed only while the desktop
        // allows it, which may first ask the user. The switches wait for the
        // answer, so a refusal can restore them as they were.
        #[cfg(feature = "flatpak")]
        if next.close_to_tray && !before.close_to_tray {
            app.set_tray_busy(true);
            app.set_sync_status(UiMessage::plain("Saving close behavior…"));
            let app = app.as_weak();
            let save_runtime = runtime.clone();
            runtime.spawn(async move {
                let refusal = background_refusal().await;
                let _ = app.upgrade_in_event_loop(move |app| {
                    app.set_tray_busy(false);
                    // A restored backup or a reset meanwhile saved its own.
                    if TrayPreferences::shown(&app) != next {
                        return;
                    }
                    match refusal {
                        Some(message) => {
                            before.show(&app);
                            app.set_sync_status(message);
                        }
                        None => save_tray(&app, core.as_ref(), &save_runtime, choice, before, next),
                    }
                });
            });
            return;
        }
        save_tray(app, core.as_ref(), &runtime, choice, before, next);
    });

    for choice in [
        TrayChoice::Icon,
        TrayChoice::HiddenIcon,
        TrayChoice::CloseToTray,
        TrayChoice::StartMinimized,
    ] {
        let app_weak = app.as_weak();
        let choose = Rc::clone(&choose);
        let toggled = move |enabled| {
            if let Some(app) = app_weak.upgrade() {
                choose(&app, choice, enabled);
            }
        };
        match choice {
            TrayChoice::Icon => app.on_set_show_tray_icon(toggled),
            TrayChoice::HiddenIcon => app.on_set_hide_tray_icon(toggled),
            TrayChoice::CloseToTray => app.on_set_close_to_tray(toggled),
            TrayChoice::StartMinimized => app.on_set_start_minimized(toggled),
        }
    }
}

/// Save the tray choices Settings now shows, `next`; when they cannot be
/// saved, show the ones from `before` the switch moved again.
fn save_tray(
    app: &AppWindow,
    core: Option<&CoreMailSource>,
    runtime: &tokio::runtime::Handle,
    choice: TrayChoice,
    before: TrayPreferences,
    next: TrayPreferences,
) {
    let Some(core) = core else {
        // Without local data the choices last until the app quits, which
        // leaves the next start nothing to go by.
        let message = match choice {
            TrayChoice::Icon | TrayChoice::HiddenIcon => {
                UiMessage::plain("Tray icon updated for this session.")
            }
            TrayChoice::CloseToTray => {
                UiMessage::plain("Close-to-tray is active for this session.")
            }
            TrayChoice::StartMinimized => {
                before.show(app);
                UiMessage::plain("Startup changes require local mail data.")
            }
        };
        app.set_sync_status(message);
        return;
    };
    let saved = runtime.block_on(core.set_tray_settings(
        next.show_icon,
        next.hide_icon,
        next.close_to_tray,
        next.start_minimized,
    ));
    match saved {
        Ok(()) => app.set_sync_status(choice.saved(next)),
        Err(error) => {
            before.show(app);
            app.set_sync_status(choice.not_saved(error));
        }
    }
}

/// The tray choices in Settings. Closing to the tray and starting in it both
/// need a way back to the window. That is the icon, unless the user hid it
/// while closing to the tray: then the Dock, the taskbar or opening the app
/// again brings the window back. Turning either on shows the icon unless it
/// is hidden, and turning the icon off turns both off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TrayPreferences {
    pub(super) show_icon: bool,
    /// Keep running with the window closed, but without the icon. Only
    /// while closing to the tray is on.
    pub(super) hide_icon: bool,
    pub(super) close_to_tray: bool,
    pub(super) start_minimized: bool,
}

impl TrayPreferences {
    /// The choices as saved, on platforms that have them.
    pub(super) fn saved(settings: &Settings) -> Self {
        if cfg!(mobile) {
            return Self::default();
        }
        let start_minimized = settings.starts_minimized();
        let hide_icon = settings.close_to_tray && settings.hide_tray_icon;
        Self {
            // Settings from before the icon had its own switch showed it
            // whenever closing to the tray was on.
            show_icon: !hide_icon
                && (settings.show_tray_icon || settings.close_to_tray || start_minimized),
            hide_icon,
            close_to_tray: settings.close_to_tray,
            start_minimized,
        }
    }

    /// The choices as Settings shows them.
    fn shown(app: &AppWindow) -> Self {
        Self {
            show_icon: app.get_show_tray_icon(),
            hide_icon: app.get_hide_tray_icon(),
            close_to_tray: app.get_close_to_tray(),
            start_minimized: app.get_start_minimized(),
        }
    }

    pub(super) fn show(self, app: &AppWindow) {
        app.set_show_tray_icon(self.show_icon);
        app.set_hide_tray_icon(self.hide_icon);
        app.set_close_to_tray(self.close_to_tray);
        app.set_start_minimized(self.start_minimized);
    }

    fn with_icon(self, show_icon: bool) -> Self {
        Self {
            show_icon,
            hide_icon: false,
            close_to_tray: show_icon && self.close_to_tray,
            start_minimized: show_icon && self.start_minimized,
        }
    }

    fn with_hidden_icon(self, hide_icon: bool) -> Self {
        let hide_icon = hide_icon && self.close_to_tray;
        Self {
            // Showing the icon again brings it back.
            show_icon: !hide_icon && (self.show_icon || self.hide_icon),
            hide_icon,
            ..self
        }
    }

    fn with_close_to_tray(self, close_to_tray: bool) -> Self {
        let hide_icon = close_to_tray && self.hide_icon;
        // Starting in the tray, if still on, needs the icon once it is no
        // longer hidden.
        let start_needs_icon = self.hide_icon && !hide_icon && self.start_minimized;
        Self {
            show_icon: !hide_icon && (self.show_icon || close_to_tray || start_needs_icon),
            hide_icon,
            close_to_tray,
            ..self
        }
    }

    fn with_start_minimized(self, start_minimized: bool) -> Self {
        Self {
            show_icon: self.show_icon || (start_minimized && !self.hide_icon),
            start_minimized,
            ..self
        }
    }
}

/// The tray switch the user turned on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrayChoice {
    Icon,
    HiddenIcon,
    CloseToTray,
    StartMinimized,
}

impl TrayChoice {
    /// The choices before this switch moved to `enabled`, given those shown
    /// after it did.
    fn before(self, shown: TrayPreferences, enabled: bool) -> TrayPreferences {
        match self {
            Self::Icon => TrayPreferences {
                show_icon: !enabled,
                ..shown
            },
            Self::HiddenIcon => TrayPreferences {
                hide_icon: !enabled,
                ..shown
            },
            Self::CloseToTray => TrayPreferences {
                close_to_tray: !enabled,
                ..shown
            },
            Self::StartMinimized => TrayPreferences {
                start_minimized: !enabled,
                ..shown
            },
        }
    }

    /// The choices once this switch is `enabled`, with those that depend on
    /// it.
    fn applied(self, before: TrayPreferences, enabled: bool) -> TrayPreferences {
        match self {
            Self::Icon => before.with_icon(enabled),
            Self::HiddenIcon => before.with_hidden_icon(enabled),
            Self::CloseToTray => before.with_close_to_tray(enabled),
            Self::StartMinimized => before.with_start_minimized(enabled),
        }
    }

    /// What the saved choice does from now on.
    fn saved(self, next: TrayPreferences) -> UiMessage {
        match self {
            Self::Icon if next.show_icon => {
                UiMessage::plain("Flectar Mail will show its icon in the system tray.")
            }
            Self::Icon => {
                UiMessage::plain("Flectar Mail will no longer show its icon in the system tray.")
            }
            Self::HiddenIcon if next.hide_icon => UiMessage::plain(
                "Flectar Mail will keep running without a tray icon when you close its window.",
            ),
            Self::HiddenIcon => {
                UiMessage::plain("Flectar Mail will show its icon in the system tray.")
            }
            Self::CloseToTray => close_behavior_saved(next.close_to_tray),
            Self::StartMinimized if !next.start_minimized => {
                UiMessage::plain("Flectar Mail will open its window when you sign in.")
            }
            Self::StartMinimized if cfg!(feature = "flatpak") => {
                UiMessage::plain("Flectar Mail will start in the background when you sign in.")
            }
            Self::StartMinimized => {
                UiMessage::plain("Flectar Mail will start in the system tray when you sign in.")
            }
        }
    }

    fn not_saved(self, error: impl ToString) -> UiMessage {
        match self {
            Self::Icon | Self::HiddenIcon => {
                UiMessage::detail("Could not save tray icon preference: {}", error)
            }
            Self::CloseToTray => UiMessage::detail("Could not save close behavior: {}", error),
            Self::StartMinimized => {
                UiMessage::detail("Could not change startup behavior: {}", error)
            }
        }
    }
}

/// Ask the desktop to let the Flatpak run with its window closed; what to
/// tell the user when it does not.
#[cfg(feature = "flatpak")]
async fn background_refusal() -> Option<UiMessage> {
    match tokio::task::spawn_blocking(crate::autostart::allow_background).await {
        Ok(Ok(true)) => None,
        Ok(Ok(false)) => Some(UiMessage::plain(
            "Your desktop did not allow Flectar Mail to run in the background.",
        )),
        Ok(Err(error)) => Some(UiMessage::detail(
            "Could not save close behavior: {}",
            error,
        )),
        Err(error) => Some(UiMessage::detail(
            "Could not save close behavior: {}",
            error,
        )),
    }
}

/// What closing the window does now.
fn close_behavior_saved(enabled: bool) -> UiMessage {
    if !enabled {
        UiMessage::plain("Closing the window will now quit Flectar Mail.")
    } else if cfg!(feature = "flatpak") {
        UiMessage::plain("Closing the window will now keep Flectar Mail running in the background.")
    } else {
        UiMessage::plain("Closing the window will now keep Flectar Mail in the tray.")
    }
}

/// The "Start automatically" switch. The operating system's startup list is
/// read and written on the blocking pool; one lock and a request counter keep
/// overlapping toggles and refreshes from applying out of order.
#[cfg(desktop)]
#[derive(Clone)]
struct LaunchAtLogin {
    supported: bool,
    runtime: tokio::runtime::Handle,
    lock: Arc<Mutex<()>>,
    requests: Arc<std::sync::atomic::AtomicU64>,
}

#[cfg(desktop)]
impl LaunchAtLogin {
    fn register(app: &AppWindow, runtime: &tokio::runtime::Handle) -> Self {
        let this = Self {
            supported: crate::autostart::supported(),
            runtime: runtime.clone(),
            lock: Arc::default(),
            requests: Arc::default(),
        };
        app.set_launch_at_login_available(this.supported);
        if !this.supported {
            return this;
        }
        this.refresh(app, true);
        let toggle = this.clone();
        let app_weak = app.as_weak();
        app.on_set_launch_at_login(move |enabled| {
            if app_weak.upgrade().is_some() {
                toggle.set(app_weak.clone(), enabled);
            }
        });
        this
    }

    /// Read the entry into the switch. At startup, also re-point an entry
    /// whose executable was moved or replaced.
    fn refresh(&self, app: &AppWindow, repair: bool) {
        if !self.supported {
            return;
        }
        let this = self.clone();
        let app = app.as_weak();
        self.runtime.spawn_blocking(move || {
            use std::sync::atomic::Ordering;
            let _guard = this
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let requests = this.requests.load(Ordering::SeqCst);
            if repair && let Err(error) = crate::autostart::repair() {
                eprintln!("could not update the sign-in entry: {error}");
            }
            match crate::autostart::is_enabled() {
                // A toggle requested meanwhile reports its own result.
                Ok(enabled) if this.requests.load(Ordering::SeqCst) == requests => {
                    let _ = app.upgrade_in_event_loop(move |app| app.set_launch_at_login(enabled));
                }
                Ok(_) => {}
                Err(error) => eprintln!("could not read the sign-in entry: {error}"),
            }
        });
    }

    fn set(&self, app: slint::Weak<AppWindow>, enabled: bool) {
        use std::sync::atomic::Ordering;
        let request = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
        let this = self.clone();
        self.runtime.spawn_blocking(move || {
            let _guard = this
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Only the latest request is applied; it supersedes this one.
            if this.requests.load(Ordering::SeqCst) != request {
                return;
            }
            use crate::autostart::Applied;
            let result = crate::autostart::set_enabled(enabled).map_err(|error| error.to_string());
            let actual = crate::autostart::is_enabled()
                .unwrap_or(enabled == matches!(result, Ok(Applied::Done)));
            let _ = app.upgrade_in_event_loop(move |app| {
                app.set_launch_at_login(actual);
                app.set_sync_status(match result {
                    Ok(Applied::Done) if enabled => {
                        UiMessage::plain("Flectar Mail will start when you sign in.")
                    }
                    Ok(Applied::Done) => {
                        UiMessage::plain("Flectar Mail will no longer start when you sign in.")
                    }
                    Ok(Applied::NeedsApproval) if cfg!(target_os = "windows") => UiMessage::plain(
                        "Turn on Flectar Mail under Startup apps in Windows Settings to finish.",
                    ),
                    Ok(Applied::NeedsApproval) => UiMessage::plain(
                        "Allow Flectar Mail under Login Items in System Settings to finish.",
                    ),
                    Err(error) => UiMessage::detail("Could not change startup behavior: {}", error),
                });
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::TrayChoice::{CloseToTray, HiddenIcon, Icon, StartMinimized};
    use super::{TrayPreferences, tray_click_counts};
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    /// The icon, closing to the tray and starting in it.
    const fn tray(show_icon: bool, close_to_tray: bool, start_minimized: bool) -> TrayPreferences {
        TrayPreferences {
            show_icon,
            hide_icon: false,
            close_to_tray,
            start_minimized,
        }
    }

    /// Closing to the tray, and starting in it, with the icon hidden.
    const fn hidden(start_minimized: bool) -> TrayPreferences {
        TrayPreferences {
            show_icon: false,
            hide_icon: true,
            close_to_tray: true,
            start_minimized,
        }
    }

    const OFF: TrayPreferences = tray(false, false, false);

    #[test]
    fn hiding_the_icon_keeps_closing_to_the_tray() {
        let closing = tray(true, true, false);
        assert_eq!(closing.with_hidden_icon(true), hidden(false));
        // Either switch brings the icon back and keeps closing to the tray.
        assert_eq!(hidden(false).with_hidden_icon(false), closing);
        assert_eq!(hidden(false).with_icon(true), closing);
        // Starting in the tray keeps the icon hidden.
        assert_eq!(hidden(false).with_start_minimized(true), hidden(true));
        // Without closing to the tray there is nothing to hide the icon for.
        assert_eq!(OFF.with_hidden_icon(true), OFF);
        assert_eq!(tray(true, false, true).with_hidden_icon(true), tray(true, false, true));
    }

    #[test]
    fn closing_normally_again_shows_the_icon_only_if_something_needs_it() {
        assert_eq!(hidden(false).with_close_to_tray(false), OFF);
        assert_eq!(hidden(true).with_close_to_tray(false), tray(true, false, true));
        // Closing to the tray again starts with the icon shown.
        assert_eq!(
            hidden(false).with_close_to_tray(false).with_close_to_tray(true),
            tray(true, true, false)
        );
    }

    #[test]
    fn closing_or_starting_in_the_tray_shows_its_icon() {
        let closing = OFF.with_close_to_tray(true);
        assert!(closing.show_icon && closing.close_to_tray && !closing.start_minimized);
        let starting = OFF.with_start_minimized(true);
        assert!(starting.show_icon && starting.start_minimized && !starting.close_to_tray);
        // Turning them off again leaves the icon as the user set it.
        assert!(closing.with_close_to_tray(false).show_icon);
    }

    #[test]
    fn hiding_the_icon_turns_off_what_needs_it() {
        let all = OFF.with_close_to_tray(true).with_start_minimized(true);
        assert_eq!(all.with_icon(false), OFF);
        assert_eq!(OFF.with_icon(true), tray(true, false, false));
    }

    #[test]
    fn a_failed_save_restores_the_choices_from_before_the_switch_moved() {
        let all = tray(true, true, true);
        // (switch, before, turned on, after)
        let cases = [
            (Icon, all, false, OFF),
            (CloseToTray, OFF, true, tray(true, true, false)),
            (StartMinimized, OFF, true, tray(true, false, true)),
            (CloseToTray, all, false, tray(true, false, true)),
            (HiddenIcon, tray(true, true, false), true, hidden(false)),
            (HiddenIcon, hidden(true), false, all),
            (CloseToTray, hidden(false), false, OFF),
        ];
        for (choice, before, enabled, next) in cases {
            // Settings shows the switch in its new position by the time its
            // toggle arrives.
            let mut shown = before;
            match choice {
                Icon => shown.show_icon = enabled,
                HiddenIcon => shown.hide_icon = enabled,
                CloseToTray => shown.close_to_tray = enabled,
                StartMinimized => shown.start_minimized = enabled,
            }
            assert_eq!(choice.before(shown, enabled), before, "{choice:?}");
            assert_eq!(choice.applied(before, enabled), next, "{choice:?}");
        }
    }

    #[test]
    fn saved_choices_show_the_icon_that_brings_the_window_back() {
        use flectar_mail_core::models::Settings;
        let saved = |show_tray_icon, close_to_tray, start_minimized| {
            TrayPreferences::saved(&Settings {
                show_tray_icon,
                close_to_tray,
                start_minimized,
                ..Settings::default()
            })
        };
        assert_eq!(saved(false, false, None), OFF);
        // Closing to the tray once kept the icon, and started there too.
        assert_eq!(saved(false, true, None), tray(true, true, true));
        assert_eq!(saved(false, false, Some(true)), tray(true, false, true));
        assert_eq!(saved(true, true, Some(false)), tray(true, true, false));

        let saved_hidden = |close_to_tray, start_minimized| {
            TrayPreferences::saved(&Settings {
                show_tray_icon: true,
                hide_tray_icon: true,
                close_to_tray,
                start_minimized,
                ..Settings::default()
            })
        };
        assert_eq!(saved_hidden(true, Some(false)), hidden(false));
        assert_eq!(saved_hidden(true, Some(true)), hidden(true));
        // Hiding the icon counts only while closing to the tray.
        assert_eq!(saved_hidden(false, Some(false)), tray(true, false, false));
    }

    #[test]
    fn the_second_click_of_a_double_click_on_the_icon_does_not_count() {
        let double_click = Duration::from_millis(500);
        let last = Cell::new(None);
        let first = Instant::now();
        assert!(tray_click_counts(&last, first, double_click));
        // The second click, and a third soon after: the time runs from the
        // last click that counted.
        let after = |millis| first + Duration::from_millis(millis);
        assert!(!tray_click_counts(&last, after(200), double_click));
        assert!(!tray_click_counts(&last, after(450), double_click));
        assert!(tray_click_counts(&last, after(500), double_click));
        assert!(!tray_click_counts(&last, after(700), double_click));
    }
}
