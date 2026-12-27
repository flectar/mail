//! Native window and system-tray lifecycle wiring.
//!
//! Window close behavior, tray actions, background resource release, and
//! persistence of the background, sign-in and window-frame preferences form
//! one lifecycle boundary. Keeping that boundary here makes the application
//! composition root independent of platform window policy.

use super::*;
#[cfg(desktop)]
use crate::autostart::Occasion;
use crate::tray_ui::FlectarTray;
use flectar_mail_core::models::BackgroundSettings;
#[cfg(desktop)]
use flectar_mail_core::tasks::SpawnTask as _;

#[cfg(target_os = "macos")]
mod macos;

/// How long the window must stay minimized before its rendering buffers are
/// released. Shorter interruptions keep the rendered message ready.
#[cfg(desktop)]
const MINIMIZED_RELEASE_DELAY: Duration = Duration::from_secs(10);
/// Let Slint destroy the native surface and process pending property changes
/// that may still own image references before returning memory.
pub(super) const TRIM_DELAY: Duration = Duration::from_millis(250);
/// How long the window must stay hidden before it lets go of its mail view. A
/// window shown again sooner still has it.
const HIDDEN_RELEASE_DELAY: Duration = Duration::from_secs(60);
/// A message with large pictures, which take long to come back, stays for this
/// long on Linux. Elsewhere it stays for as long as the window is hidden.
const LARGE_PICTURES_RELEASE_DELAY: Option<Duration> = if cfg!(linux_desktop) {
    Some(Duration::from_secs(60 * 60))
} else {
    None
};
/// Coalesces the burst of startup updates applied while the window is hidden.
const HIDDEN_TRIM_DELAY: Duration = Duration::from_secs(1);

thread_local! {
    static LIFECYCLE: Lifecycle = Lifecycle::default();
}

#[derive(Default)]
struct Lifecycle {
    minimized_release: Timer,
    hidden_trim: Timer,
    hidden_release: Timer,
    large_pictures_release: Timer,
    /// The hidden window has let go of what it can since it last showed.
    released_while_hidden: Cell<bool>,
    /// The app started in the background, and its window hasn't shown yet.
    never_shown: Cell<bool>,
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
    /// The form whose unsaved changes are asked about before the app ends,
    /// and what ends it once they are discarded.
    ends_after: Cell<Option<(UnsavedForm, Ending)>>,
    /// The main window, for secondary-window lifecycle hooks.
    main_window: RefCell<Option<slint::Weak<AppWindow>>>,
    /// When the last click on the tray icon that counted arrived.
    last_tray_click: Cell<Option<Instant>>,
}

/// The tray icon, which is there for as long as this is kept.
pub(super) type KeptTray = Rc<std::cell::OnceCell<FlectarTray>>;

pub(super) fn create_and_register_window_lifecycle(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    start_hidden: bool,
    #[cfg(desktop)] instance: Option<Rc<single_instance::Primary>>,
) -> Result<KeptTray, slint::PlatformError> {
    LIFECYCLE.with(|lifecycle| lifecycle.never_shown.set(start_hidden));
    let tray = KeptTray::default();
    if cfg!(any(mobile, feature = "flatpak")) {
        // No icon there.
    } else if start_hidden {
        let _ = tray.set(make_tray(app, runtime)?);
    } else {
        // The window doesn't wait for the icon, which takes a Mac about 30 ms.
        let (app, runtime, tray) = (app.as_weak(), runtime.clone(), Rc::clone(&tray));
        crate::next_frame::after_first_frame(move || {
            let Some(app) = app.upgrade() else {
                return;
            };
            match make_tray(&app, &runtime) {
                Ok(made) => drop(tray.set(made)),
                Err(error) => tracing::error!(%error, "no tray icon"),
            }
        });
    }

    LIFECYCLE.with(|lifecycle| {
        *lifecycle.main_window.borrow_mut() = Some(app.as_weak());
    });

    app.set_integrations_available(cfg!(desktop));
    #[cfg(feature = "flatpak")]
    app.set_tray_supported(false);

    // Opening the running app from the Dock or Finder shows its window.
    #[cfg(target_os = "macos")]
    {
        let app_for_dock = app.as_weak();
        app.on_hide_dock_icon_changed(move |_| {
            if let Some(app) = app_for_dock.upgrade() {
                sync_dock_icon(&app);
            }
        });

        let app = app.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            // Again after the launch, during which winit gives an app that
            // runs outside its bundle a Dock icon.
            if let Some(app) = app.upgrade() {
                sync_dock_icon(&app);
            }
            macos::on_reopen(move || {
                let Some(app) = app.upgrade() else {
                    return;
                };
                if !app.get_notification_open_in_window() {
                    activate(&app, None);
                    return;
                }
                let reopen = Instant::now();
                if crate::notification_claim::take_for(reopen) {
                    return;
                }
                if app.window().is_visible() && !app.window().is_minimized() {
                    activate(&app, None);
                    return;
                }
                // A notification can follow the reopen. Wait before showing a
                // hidden window so we never have to hide it again afterwards.
                slint::Timer::single_shot(crate::notification_claim::REOPEN_WAIT, move || {
                    if !crate::notification_claim::take_for(reopen) {
                        activate(&app, None);
                    }
                });
            });
        });
    }

    // Settings also offers Quit when there is no tray menu.
    let app_for_quit = app.as_weak();
    app.on_quit_app(move || {
        if let Some(app) = app_for_quit.upgrade() {
            ask_to_quit(&app);
        }
    });
    follow_answers(&app.global::<UnsavedChanges>(), app.as_weak());

    // What kept a hidden window's mail view has ended.
    let app_at_rest = app.as_weak();
    app.on_view_at_rest(move || {
        if app_at_rest
            .upgrade()
            .is_some_and(|app| !app.window().is_visible())
        {
            LIFECYCLE.with(|lifecycle| lifecycle.hidden_release.restart());
        }
    });

    let app_for_close = app.as_weak();
    #[cfg(feature = "flatpak")]
    let runtime = runtime.clone();
    app.window().on_close_requested(move || {
        let Some(app) = app_for_close.upgrade() else {
            return slint::CloseRequestResponse::HideWindow;
        };
        // A menu or another popup over the window closes first, as a tap
        // outside it does (#1055).
        if crate::popup_back::close_top_popup(app.window()) {
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        // On a phone the system's back arrives as a close request: one step
        // back through the app's screens, as a mouse's back button takes.
        #[cfg(mobile)]
        let stepped_back = app.invoke_navigate_back();
        #[cfg(not(mobile))]
        let stepped_back = app.invoke_system_back_requested();
        if stepped_back {
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        if app.get_keep_running_on_close() {
            // Keep a native window reachable if a later launch cannot show
            // it, or the Flatpak is still waiting for background permission.
            #[cfg(desktop)]
            if !can_reopen(instance.as_deref()) || app.get_background_busy() {
                crate::window_chrome::minimize(app.window());
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            prepare_for_tray(&app);
            #[cfg(feature = "flatpak")]
            describe_background(&app, &runtime);
            slint::CloseRequestResponse::HideWindow
        } else if ask_about_unsaved_changes(&app, Ending::MainWindow) {
            slint::CloseRequestResponse::KeepWindowShown
        } else if other_windows() > 0 {
            quit_after_last_window();
            prepare_for_tray(&app);
            slint::CloseRequestResponse::HideWindow
        } else {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        }
    });

    Ok(tray)
}

fn make_tray(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
) -> Result<FlectarTray, slint::PlatformError> {
    let tray = FlectarTray::new()?;
    // The icon follows its setting however that changes: from Settings,
    // a restored backup or a reset.
    tray.set_enabled(app.get_show_tray_icon());
    let tray_for_setting = tray.as_weak();
    #[cfg(target_os = "macos")]
    let app_for_tray_setting = app.as_weak();
    app.on_show_tray_icon_changed(move |shown| {
        if let Some(tray) = tray_for_setting.upgrade() {
            tray.set_enabled(shown);
        }
        #[cfg(target_os = "macos")]
        if let Some(app) = app_for_tray_setting.upgrade() {
            sync_dock_icon(&app);
        }
    });
    crate::tray::attach(app, &tray, runtime);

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
        Some(app) => ask_to_quit(&app),
        None => {
            let _ = slint::quit_event_loop();
        }
    });
    Ok(tray)
}

/// End the app, whatever is open in it, and ask nothing: the closing work
/// keeps what it can. This is the way out when the system ends the app.
pub(super) fn quit(app: &AppWindow) {
    let _ = app.hide();
    let _ = slint::quit_event_loop();
}

/// End the app from Settings, the tray menu, the keyboard or the desktop, once
/// the unsaved changes in its forms may go.
pub(super) fn ask_to_quit(app: &AppWindow) {
    if !ask_about_unsaved_changes(app, Ending::App) {
        quit(app);
    }
}

/// What the app asks about unsaved changes before.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Ending {
    /// The main window's close button, which leaves the composers and
    /// conversations in windows of their own open.
    MainWindow,
    App,
}

impl Ending {
    fn go_on(self, app: &AppWindow) {
        match self {
            Self::MainWindow => app
                .window()
                .dispatch_event(slint::platform::WindowEvent::CloseRequested),
            Self::App => quit(app),
        }
    }
}

/// Before the app ends: show a form with unsaved changes, and ask whether to
/// discard them. Once they are, the next such form is asked about, and after
/// the last one `end` goes on, as an app does that asks about its documents.
/// Returns whether there is such a form. Messages being written go to Drafts
/// instead.
pub(super) fn ask_about_unsaved_changes(app: &AppWindow, end: Ending) -> bool {
    let asked = ask_about_first_form(app, end);
    if let Some(form) = asked {
        LIFECYCLE.with(|lifecycle| lifecycle.ends_after.set(Some((form, end))));
    }
    asked.is_some()
}

fn ask_about_first_form(app: &AppWindow, end: Ending) -> Option<UnsavedForm> {
    // The editor of a template made from a message covers the other forms.
    let template = app.global::<TemplateForm>();
    if template.get_from_message() {
        crate::input_method::finish_word(app.window());
        if template.invoke_unsaved() {
            activate(app, None);
            template.invoke_ask(TemplateExit::Editor);
            return Some(UnsavedForm::Template);
        }
    }
    if crate::calendar_form::unsaved(app) {
        activate(app, None);
        app.set_active_view("calendar".into());
        app.global::<CalendarEditorForm>().set_confirm_discard(true);
        return Some(UnsavedForm::Event);
    }
    crate::input_method::finish_word(app.window());
    let contact = app.global::<ContactEditor>();
    if contact.invoke_unsaved() {
        activate(app, None);
        app.set_active_view("contacts".into());
        app.invoke_show_contact_editor();
        contact.invoke_ask();
        return Some(UnsavedForm::Contact);
    }
    let profile = app.global::<ProfileEditor>();
    let rules = app.global::<MailRules>();
    let form = if profile.invoke_unsaved() {
        UnsavedForm::Profile
    } else if rules.invoke_unsaved() {
        UnsavedForm::Rule
    } else {
        return composer::ask_about_unsaved_form(app, end == Ending::App);
    };
    activate(app, None);
    app.invoke_open_settings();
    app.global::<UnsavedChanges>().invoke_ask(form);
    Some(form)
}

/// Follow the answers to those questions, in the main window and in each
/// composer's own. Changes that are kept keep the app open too.
pub(super) fn follow_answers(changes: &UnsavedChanges<'_>, app: slint::Weak<AppWindow>) {
    changes.on_answered(move |form, discarded| {
        let waiting = LIFECYCLE.with(|lifecycle| lifecycle.ends_after.get());
        let Some((_, end)) = waiting.filter(|(asked, _)| *asked == form) else {
            return;
        };
        LIFECYCLE.with(|lifecycle| lifecycle.ends_after.set(None));
        if discarded {
            let app = app.clone();
            // Once the question itself is done with its answer.
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(app) = app.upgrade()
                    && !ask_about_unsaved_changes(&app, end)
                {
                    end.go_on(&app);
                }
            });
        }
    });
}

/// Tell the desktop, in the current language, what the Flatpak does while
/// its window is closed: GNOME lists it under Background Apps with this line.
#[cfg(feature = "flatpak")]
pub(super) fn describe_background(app: &AppWindow, runtime: &tokio::runtime::Handle) {
    let status = app.global::<I18n>().invoke_background_status().to_string();
    runtime.spawn_task(crate::autostart::set_background_status(status));
}

pub(super) fn prepare_for_tray(app: &AppWindow) {
    let window = app.window();
    let state = (window.is_maximized(), window.is_fullscreen());
    LIFECYCLE.with(|lifecycle| {
        lifecycle.minimized_release.stop();
        lifecycle.released_while_minimized.set(false);
        lifecycle.hidden_state.set(state);
    });
    // A window hidden before its first frame starts again when it is shown.
    #[cfg(desktop)]
    {
        crate::gpu_start::abandoned();
        // Links waited for that frame.
        mailto_links::open_pending_soon(app);
    }
    app.invoke_suspend_rendering(true);
    // The hour counts from here, also when one ran out in a window that failed
    // to hide.
    app.set_large_pictures_may_go(false);
    slint::Timer::single_shot(TRIM_DELAY, release_free_memory);
    #[cfg(target_os = "macos")]
    schedule_dock_icon_sync(app.as_weak());
    release_if_still_hidden(app);
}

/// Let go of what the hidden window shows, unless it is shown again soon.
fn release_if_still_hidden(app: &AppWindow) {
    let app = app.as_weak();
    let large_pictures_app = app.clone();
    LIFECYCLE.with(|lifecycle| {
        lifecycle.hidden_release.start(
            slint::TimerMode::SingleShot,
            HIDDEN_RELEASE_DELAY,
            move || {
                if let Some(app) = app.upgrade() {
                    release_hidden(&app);
                }
            },
        );
    });
    if let Some(delay) = LARGE_PICTURES_RELEASE_DELAY {
        LIFECYCLE.with(|lifecycle| {
            lifecycle.large_pictures_release.start(
                slint::TimerMode::SingleShot,
                delay,
                move || {
                    let Some(app) = large_pictures_app.upgrade() else {
                        return;
                    };
                    // What else keeps the view still does. Once that ends, the
                    // view goes as it does without large pictures.
                    app.set_large_pictures_may_go(true);
                    if app.get_view_releasable() {
                        release_hidden(&app);
                    }
                },
            );
        });
    }
}

/// Whether the macOS Dock icon should hide: only when the user chose it,
/// the menu bar icon is visible to reopen or quit the app, and no window
/// is currently open.
#[cfg(any(target_os = "macos", test))]
fn should_hide_dock_icon(
    hide_dock_icon: bool,
    show_tray_icon: bool,
    main_visible: bool,
    secondary_windows: usize,
) -> bool {
    hide_dock_icon && show_tray_icon && !main_visible && secondary_windows == 0
}

/// Note whether the Dock icon is shown, and say whether it comes back after the
/// app had hidden it.
#[cfg(any(target_os = "macos", test))]
fn dock_icon_returns(hidden: &Cell<bool>, visible: bool) -> bool {
    hidden.replace(!visible) && visible
}

#[cfg(target_os = "macos")]
pub(super) fn sync_dock_icon(app: &AppWindow) {
    let hide = should_hide_dock_icon(
        app.get_hide_dock_icon(),
        app.get_show_tray_icon(),
        app.window().is_visible(),
        other_windows(),
    );
    macos::set_dock_icon_visible(!hide);
}

#[cfg(target_os = "macos")]
fn schedule_dock_icon_sync(app: slint::Weak<AppWindow>) {
    // Wait a turn so the window being closed or hidden is no longer visible.
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(app) = app.upgrade() {
            sync_dock_icon(&app);
        }
    });
}

/// A composer's or conversation's window is about to be shown; restore the
/// Dock icon on macOS so the app has its menu bar and appears in Cmd+Tab.
#[cfg(desktop)]
pub(super) fn window_opened() {
    #[cfg(linux_desktop)]
    crate::launch_code::leaves_tray();
    #[cfg(target_os = "macos")]
    macos::set_dock_icon_visible(true);
}

/// Let go of what the hidden window shows, as far as it can be built again:
/// the mail view, as when another view takes its place, and the caches. While
/// a draft or a conversation is open in a window of its own, everything stays,
/// and `window_closed` asks again.
fn release_hidden(app: &AppWindow) {
    if app.window().is_visible() || other_windows() > 0 {
        return;
    }
    let never_shown = LIFECYCLE.with(|lifecycle| {
        lifecycle.released_while_hidden.set(true);
        lifecycle.never_shown.get()
    });
    // Before the window first shows there is no view, and `instantiate` would
    // make all the others. A menu that was open goes with the view it belongs to.
    if !never_shown && app.get_view_releasable() && !crate::popup_back::popup_open(app.window()) {
        // Rows that came or went since the window hid move the list first, so
        // that the place it is left at counts them.
        instantiate(app);
        app.invoke_release_view();
        instantiate(app);
        app.invoke_product_changed("".into());
    }
    slint::platform::software_renderer::clear_rendering_caches();
    #[cfg(linux_desktop)]
    crate::launch_code::stays_in_tray();
    crate::memory::release_while_hidden();
    // That work brought back pages that were trimmed when the window closed.
    // The database frees its part on a thread of its own.
    #[cfg(target_os = "windows")]
    {
        let app = app.as_weak();
        slint::Timer::single_shot(TRIM_DELAY, move || {
            if app.upgrade().is_some_and(|app| !app.window().is_visible()) {
                crate::memory::trim_working_set();
            }
        });
    }
}

/// Bring back the view `release_hidden` let go of. It takes the keys, unless
/// they are with something outside it, such as a tab or a dialog.
fn restore_view(app: &AppWindow) {
    LIFECYCLE.with(|lifecycle| {
        lifecycle.hidden_release.stop();
        lifecycle.large_pictures_release.stop();
    });
    app.set_large_pictures_may_go(false);
    if !app.get_view_released() {
        return;
    }
    use i_slint_core::input::FocusReason;
    let window = i_slint_core::window::WindowInner::from_pub(app.window());
    let outside = window.focus_item.borrow().clone();
    app.invoke_restore_view();
    instantiate(app);
    if let Some(item) = outside.upgrade() {
        // An activated window leaves the focus ring as it was, but gives the
        // keys to nothing that is scrolled out of sight.
        let reason = if item.is_visible() {
            FocusReason::WindowActivation
        } else {
            FocusReason::Programmatic
        };
        window.set_focus_item(&item, true, reason);
    }
    if app.get_active_view() == "mail" {
        app.invoke_product_changed("mail".into());
    }
}

/// Slint creates and drops conditional elements at the next layout, which a
/// hidden window doesn't get.
fn instantiate(app: &AppWindow) {
    i_slint_core::window::WindowInner::from_pub(app.window()).ensure_tree_instantiated();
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

/// Only secondary windows are open, either after closing the main window
/// or after starting directly in a reader. Showing the main window cancels it.
pub(super) fn quit_after_last_window() {
    LIFECYCLE.with(|lifecycle| lifecycle.quit_after_composers.set(true));
}

/// A composer's or a conversation's window closed. Once the last one is
/// gone, a main window that was closed while they were open ends the
/// application.
pub(super) fn window_closed() {
    if LIFECYCLE.with(|lifecycle| lifecycle.quit_after_composers.get()) && other_windows() == 0 {
        let _ = slint::quit_event_loop();
    }
    #[cfg(target_os = "macos")]
    if let Some(app) = LIFECYCLE.with(|lifecycle| lifecycle.main_window.borrow().clone()) {
        schedule_dock_icon_sync(app);
    }
    LIFECYCLE.with(|lifecycle| lifecycle.hidden_release.restart());
}

pub(super) fn show_from_tray(app: &AppWindow) {
    LIFECYCLE.with(|lifecycle| lifecycle.quit_after_composers.set(false));
    #[cfg(linux_desktop)]
    crate::launch_code::leaves_tray();
    #[cfg(target_os = "macos")]
    macos::set_dock_icon_visible(true);
    crate::window_chrome::before_show(app);
    // A window closed to the background was destroyed. The event loop
    // creates it again, and in GPU mode its device, as at the first start.
    #[cfg(desktop)]
    {
        use slint::winit_030::WinitWindowAccessor;
        if !app.window().has_winit_window() {
            crate::gpu_start::showing(app);
        }
    }
    if let Err(error) = app.show() {
        tracing::warn!(%error, "could not restore window");
        #[cfg(desktop)]
        crate::gpu_start::abandoned();
        return;
    }
    let (maximized, fullscreen) = LIFECYCLE.with(|lifecycle| {
        lifecycle.minimized.set(false);
        lifecycle.released_while_hidden.set(false);
        lifecycle.never_shown.set(false);
        lifecycle.hidden_state.take()
    });
    restore_window_state(app, maximized, fullscreen);
    crate::composer::tell_what_came_back(app);
    restore_view(app);
    app.invoke_suspend_rendering(false);
    app.window().request_redraw();
    crate::whats_new::window_opened(app);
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

/// A tray click hides the focused window or brings a hidden, minimized or
/// covered window back.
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
            tracing::warn!(%error, "could not hide window");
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
/// as after a background start, and let go of the rest a while later. Hiding
/// the window does both on its own.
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
    // More mail doesn't put it off. While other windows are open, the last one
    // to close asks for it.
    let asked = LIFECYCLE.with(|lifecycle| {
        lifecycle.hidden_release.running() || lifecycle.released_while_hidden.get()
    });
    if !asked && other_windows() == 0 {
        release_if_still_hidden(app);
    }
}

/// Run `hook` once the window is visible: now, or when a background start
/// first shows it.
#[cfg(desktop)]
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

/// The Dock can reopen the app on macOS. Elsewhere the launcher must
/// reach this instance, even on desktops without a tray host.
#[cfg(desktop)]
pub(super) fn can_reopen(instance: Option<&single_instance::Primary>) -> bool {
    cfg!(target_os = "macos") || instance.is_some_and(single_instance::Primary::can_reopen)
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
    #[cfg(desktop)] cache_dir: &std::path::Path,
) {
    // Spelling languages, the startup entry and the default email app can also
    // change in the system's own settings, so read them again whenever
    // Settings appears: from the rail, a tab or a shortcut into a settings page.
    #[cfg(desktop)]
    let launch_at_login = LaunchAtLogin::register(app, state, runtime, cache_dir);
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
                launch_at_login.settings_shown(&app);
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

    let toggle = |choice: BackgroundChoice| {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        move |enabled: bool| {
            let Some(app) = app.upgrade() else {
                return;
            };
            if cfg!(mobile) {
                apply_background_settings(&app, BackgroundSettings::default());
                return;
            }
            let core = state.borrow().core.clone();
            #[cfg(feature = "flatpak")]
            if matches!(choice, BackgroundChoice::KeepRunning) && enabled {
                request_background(&app, core, &runtime);
                return;
            }
            choice.save(&app, core.as_ref(), &runtime, enabled);
        }
    };
    app.on_set_show_tray_icon(toggle(BackgroundChoice::Icon));
    app.on_set_keep_running_on_close(toggle(BackgroundChoice::KeepRunning));
    app.on_set_start_in_background(toggle(BackgroundChoice::StartInBackground));
    app.on_set_hide_dock_icon(toggle(BackgroundChoice::HideDockIcon));
}

pub(super) fn apply_background_settings(app: &AppWindow, settings: BackgroundSettings) {
    app.set_show_tray_icon(cfg!(desktop) && settings.show_tray_icon);
    app.set_keep_running_on_close(cfg!(desktop) && settings.keep_running_on_close);
    app.set_start_in_background(cfg!(desktop) && settings.start_in_background);
    app.set_hide_dock_icon(cfg!(target_os = "macos") && settings.hide_dock_icon);
}

fn background_settings(app: &AppWindow) -> BackgroundSettings {
    BackgroundSettings {
        show_tray_icon: app.get_show_tray_icon(),
        keep_running_on_close: app.get_keep_running_on_close(),
        start_in_background: app.get_start_in_background(),
        hide_dock_icon: app.get_hide_dock_icon(),
    }
}

#[derive(Clone, Copy)]
enum BackgroundChoice {
    Icon,
    KeepRunning,
    StartInBackground,
    HideDockIcon,
}

impl BackgroundChoice {
    fn set(self, settings: &mut BackgroundSettings, enabled: bool) {
        match self {
            Self::Icon => settings.show_tray_icon = enabled,
            Self::KeepRunning => settings.keep_running_on_close = enabled,
            Self::StartInBackground => settings.start_in_background = enabled,
            Self::HideDockIcon => settings.hide_dock_icon = enabled,
        }
    }

    fn save(
        self,
        app: &AppWindow,
        core: Option<&CoreMailSource>,
        runtime: &tokio::runtime::Handle,
        enabled: bool,
    ) {
        // Only write the switch that moved. On failure put it back without
        // disturbing any of the other choices.
        let revert = || {
            let mut previous = background_settings(app);
            self.set(&mut previous, !enabled);
            apply_background_settings(app, previous);
        };
        let Some(core) = core else {
            // A session-only preference cannot affect the next sign-in.
            app.set_sync_status(match self {
                Self::Icon | Self::HideDockIcon => {
                    UiMessage::plain("Icon preference updated for this session.")
                }
                Self::KeepRunning => UiMessage::plain("Close behavior updated for this session."),
                Self::StartInBackground => {
                    revert();
                    UiMessage::plain("Startup changes require local mail data.")
                }
            });
            return;
        };
        let saved = runtime.block_on(core.update_settings(move |settings| {
            self.set(&mut settings.background, enabled);
        }));
        app.set_sync_status(match saved {
            Ok(()) => self.saved(enabled),
            Err(error) => {
                revert();
                match self {
                    Self::Icon | Self::HideDockIcon => {
                        UiMessage::detail("Could not save icon preference: {}", error)
                    }
                    Self::KeepRunning => {
                        UiMessage::detail("Could not save close behavior: {}", error)
                    }
                    Self::StartInBackground => {
                        UiMessage::detail("Could not change startup behavior: {}", error)
                    }
                }
            }
        });
    }

    fn saved(self, enabled: bool) -> UiMessage {
        match self {
            Self::Icon | Self::HideDockIcon => UiMessage::plain("Icon preference saved."),
            Self::KeepRunning if enabled => UiMessage::plain(
                "Closing the window will now keep Flectar Mail running in the background.",
            ),
            Self::KeepRunning => UiMessage::plain("Closing the window will now quit Flectar Mail."),
            Self::StartInBackground if enabled => {
                UiMessage::plain("Flectar Mail will start in the background when you sign in.")
            }
            Self::StartInBackground => {
                UiMessage::plain("Flectar Mail will open its window when you sign in.")
            }
        }
    }
}

/// Keep the switches still until the desktop answers. A restored backup
/// or a reset can replace the pending choices in the meantime.
#[cfg(feature = "flatpak")]
fn request_background(
    app: &AppWindow,
    core: Option<CoreMailSource>,
    runtime: &tokio::runtime::Handle,
) {
    let pending = background_settings(app);
    app.set_background_busy(true);
    app.set_sync_status(UiMessage::plain("Saving close behavior…"));
    let app = app.as_weak();
    let save_runtime = runtime.clone();
    runtime.spawn_task(async move {
        let refusal = background_refusal().await;
        let _ = app.upgrade_in_event_loop(move |app| {
            app.set_background_busy(false);
            if background_settings(&app) != pending {
                return;
            }
            if let Some(message) = refusal {
                app.set_keep_running_on_close(false);
                app.set_sync_status(message);
            } else {
                BackgroundChoice::KeepRunning.save(&app, core.as_ref(), &save_runtime, true);
            }
        });
    });
}

/// Ask the desktop to let the Flatpak run with its window closed; what to
/// tell the user when it does not.
#[cfg(feature = "flatpak")]
async fn background_refusal() -> Option<UiMessage> {
    match flectar_mail_core::tasks::spawn_blocking(crate::autostart::allow_background).await {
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
    /// Where macOS's last answer is kept.
    cache_dir: Arc<std::path::Path>,
    /// Whether the switch shows an answer, be it the last one.
    #[cfg(target_os = "macos")]
    filled: Rc<Cell<bool>>,
}

/// How long after a start the entry is read on macOS, and only by a copy of
/// the app that hasn't yet. The system then checks the whole app, which must
/// not hold up the start.
#[cfg(target_os = "macos")]
const ASK_AFTER: Duration = Duration::from_secs(10);

#[cfg(desktop)]
impl LaunchAtLogin {
    fn register(
        app: &AppWindow,
        state: &Rc<RefCell<InboxState>>,
        runtime: &tokio::runtime::Handle,
        cache_dir: &std::path::Path,
    ) -> Self {
        let this = Self {
            supported: crate::autostart::supported(),
            runtime: runtime.clone(),
            lock: Arc::default(),
            requests: Arc::default(),
            cache_dir: cache_dir.into(),
            #[cfg(target_os = "macos")]
            filled: Rc::default(),
        };
        app.set_launch_at_login_available(this.supported);
        if !this.supported {
            return this;
        }
        #[cfg(target_os = "macos")]
        this.clone().refresh_later(app.as_weak(), Rc::clone(state));
        #[cfg(not(target_os = "macos"))]
        {
            let _ = state;
            this.refresh(app, Occasion::Start);
        }
        let toggle = this.clone();
        let app_weak = app.as_weak();
        app.on_set_launch_at_login(move |enabled| {
            if app_weak.upgrade().is_some() {
                toggle.set(app_weak.clone(), enabled);
            }
        });
        this
    }

    /// Read the entry once the start is over and the mail is there.
    #[cfg(target_os = "macos")]
    fn refresh_later(self, app: slint::Weak<AppWindow>, state: Rc<RefCell<InboxState>>) {
        Timer::single_shot(ASK_AFTER, move || {
            let Some(window) = app.upgrade() else {
                return;
            };
            if state.borrow().core.is_none() || window.get_mail_page_loading() {
                self.refresh_later(app, state);
            } else {
                self.refresh(&window, Occasion::Start);
            }
        });
    }

    /// Settings opens. On macOS the answer takes a moment, so the switch shows
    /// the last one until then.
    fn settings_shown(&self, app: &AppWindow) {
        #[cfg(target_os = "macos")]
        if self.supported
            && !self.filled.replace(true)
            && let Some(enabled) = crate::autostart::last_answer(&self.cache_dir)
        {
            app.set_launch_at_login(enabled);
        }
        self.refresh(app, Occasion::Settings);
    }

    /// Read the entry into the switch. At startup, also re-point an entry
    /// whose executable was moved or replaced.
    fn refresh(&self, app: &AppWindow, occasion: Occasion) {
        if !self.supported {
            return;
        }
        use std::sync::atomic::Ordering;
        let requests = self.requests.load(Ordering::SeqCst);
        let this = self.clone();
        let app = app.as_weak();
        self.runtime.spawn_blocking_task(move || {
            let _guard = this
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match crate::autostart::read(occasion, &this.cache_dir) {
                // A toggle requested meanwhile reports its own result.
                Ok(Some(enabled)) if this.requests.load(Ordering::SeqCst) == requests => {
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
        self.runtime.spawn_blocking_task(move || {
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
            let actual = crate::autostart::read(Occasion::Changed, &this.cache_dir)
                .ok()
                .flatten()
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
    use super::BackgroundChoice::{HideDockIcon, Icon, KeepRunning, StartInBackground};
    use super::{BackgroundSettings, dock_icon_returns, should_hide_dock_icon, tray_click_counts};
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    #[test]
    fn changing_or_reverting_one_switch_leaves_the_others_alone() {
        let all = BackgroundSettings {
            show_tray_icon: true,
            keep_running_on_close: true,
            start_in_background: true,
            hide_dock_icon: true,
        };
        for (choice, expected) in [
            (
                Icon,
                BackgroundSettings {
                    show_tray_icon: false,
                    ..all
                },
            ),
            (
                KeepRunning,
                BackgroundSettings {
                    keep_running_on_close: false,
                    ..all
                },
            ),
            (
                StartInBackground,
                BackgroundSettings {
                    start_in_background: false,
                    ..all
                },
            ),
            (
                HideDockIcon,
                BackgroundSettings {
                    hide_dock_icon: false,
                    ..all
                },
            ),
        ] {
            let mut settings = all;
            choice.set(&mut settings, false);
            assert_eq!(settings, expected);
            choice.set(&mut settings, true);
            assert_eq!(settings, all);
        }
    }

    #[test]
    fn dock_icon_hides_only_in_the_background_with_the_menu_bar_icon_shown() {
        assert!(should_hide_dock_icon(true, true, false, 0));
        assert!(!should_hide_dock_icon(false, true, false, 0));
        assert!(!should_hide_dock_icon(true, false, false, 0));
        assert!(!should_hide_dock_icon(true, true, true, 0));
        assert!(!should_hide_dock_icon(true, true, false, 1));
    }

    #[test]
    fn dock_icon_returns_once_after_each_time_it_was_hidden() {
        let hidden = Cell::new(false);
        let shown = [true, false, false, true, true, false, true]
            .map(|visible| dock_icon_returns(&hidden, visible));
        assert_eq!(shown, [false, false, false, true, false, false, true]);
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

    thread_local! {
        /// How far `skip` has moved the clock of the timers.
        static SKIPPED: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
    }

    fn skip(minutes: u64) {
        SKIPPED.set(SKIPPED.get() + Duration::from_secs(60 * minutes));
        slint::platform::update_timers_and_animations();
    }

    /// The app's window, showing mail. The second one draws it.
    fn mail_window() -> (
        crate::AppWindow,
        std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
    ) {
        use slint::ComponentHandle;
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use slint::platform::{Platform, WindowAdapter};
        use std::rc::Rc;
        struct Headless(Rc<MinimalSoftwareWindow>, Instant);
        impl Platform for Headless {
            fn duration_since_start(&self) -> Duration {
                self.1.elapsed() + SKIPPED.get()
            }
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone(), Instant::now()))).unwrap();
        let app = crate::AppWindow::new().unwrap();
        app.window().set_size(slint::PhysicalSize::new(1320, 800));
        app.set_connected_accounts(slint::ModelRc::new(slint::VecModel::from(vec![
            crate::AccountRow {
                id: 1,
                ..Default::default()
            },
        ])));
        app.set_startup_ready(true);
        app.set_startup_hydrated(true);
        app.set_active_view("mail".into());
        app.show().unwrap();
        for _ in 0..3 {
            draw(&app, &window);
        }
        (app, window)
    }

    fn draw(
        app: &crate::AppWindow,
        window: &slint::platform::software_renderer::MinimalSoftwareWindow,
    ) {
        use slint::ComponentHandle;
        slint::platform::update_timers_and_animations();
        app.window().request_redraw();
        window.draw_if_needed(|renderer| {
            renderer.render(&mut vec![slint::Rgb8Pixel::default(); 1320 * 800], 1320);
        });
    }

    /// A hidden window gets no layout. Mail that comes before its view goes
    /// still counts in the place the list is left at.
    #[test]
    fn the_list_is_left_at_the_rows_it_showed() {
        use slint::ComponentHandle;
        let (app, window) = mail_window();
        let entry = |id| crate::MailListEntry {
            email: crate::EmailRow {
                id,
                ..Default::default()
            },
            ..Default::default()
        };
        let entries = std::rc::Rc::new(slint::VecModel::from(
            (1..=60).map(entry).collect::<Vec<_>>(),
        ));
        app.set_email_count(60);
        app.set_mail_list_entries(entries.clone().into());
        let ui = app.global::<crate::TabsUi>();
        ui.set_list_restore_view(
            format!(
                "{}\n{}\n{}",
                app.get_selected_scope(),
                app.get_search_query(),
                app.get_search_filter()
            )
            .into(),
        );
        ui.set_list_restore(900.0);
        ui.set_list_restore_request(ui.get_list_restore_request() + 1);
        let began = Instant::now();
        while (ui.get_list_offset() - 900.0).abs() > 1.0
            && began.elapsed() < Duration::from_secs(20)
        {
            draw(&app, &window);
            std::thread::sleep(Duration::from_millis(10));
        }
        ui.set_list_restore(-1.0);
        draw(&app, &window);
        let left = ui.get_list_offset();
        assert!((left - 900.0).abs() < 2.0, "the list is at {left}");
        let height = ui.get_list_content_height() / 60.0;

        app.hide().unwrap();
        entries.insert(0, entry(61));
        super::release_hidden(&app);
        assert!(app.get_view_released());
        let moved = ui.get_list_offset() - left;
        assert!((moved - height).abs() < 2.0, "{moved} for {height}");
        let whole = ui.get_list_content_height();
        assert!((whole - 61.0 * height).abs() < 2.0, "{whole} for {height}");
    }

    /// Asks for a place of the mail list as tabs do for the view that is back.
    fn ask_for_list_at(app: &crate::AppWindow, place: f32) {
        use slint::ComponentHandle;
        let ui = app.global::<crate::TabsUi>();
        ui.set_list_restore_view(
            format!(
                "{}\n{}\n{}",
                app.get_selected_scope(),
                app.get_search_query(),
                app.get_search_filter()
            )
            .into(),
        );
        ui.set_list_restore(place);
        ui.set_list_restore_request(ui.get_list_restore_request() + 1);
    }

    /// One layout, a look at it and the changes it leads to. Whether there was any.
    fn lay_out_once(app: &crate::AppWindow, look: impl FnOnce()) -> bool {
        use slint::ComponentHandle;
        let component = i_slint_core::window::WindowInner::from_pub(app.window()).component();
        let laid_out = i_slint_core::item_tree::ensure_item_tree_instantiated(&component);
        look();
        i_slint_core::properties::ChangeTracker::run_change_handlers_once() || laid_out
    }

    /// New mail can push the open message out of the part of the list that
    /// shows. A view that is built again goes to that message first, and the
    /// list still comes back at the top it was left at, without room above
    /// its first row, which is lower than the others.
    #[test]
    fn the_list_comes_back_at_its_top() {
        use slint::ComponentHandle;
        let (app, window) = mail_window();
        app.global::<crate::MailListNavigation>()
            .on_target(crate::mail_navigation::target);
        let message = |id| crate::MailListEntry {
            email: crate::EmailRow {
                id,
                selected: id == 5,
                ..Default::default()
            },
            ..Default::default()
        };
        let entries = std::rc::Rc::new(slint::VecModel::from(vec![crate::MailListEntry {
            is_header: true,
            ..Default::default()
        }]));
        entries.extend((1..=28).map(message));
        app.set_mail_list_entries(entries.clone().into());
        for _ in 0..3 {
            draw(&app, &window);
        }
        let ui = app.global::<crate::TabsUi>();
        assert_eq!(ui.get_list_offset(), 0.0);

        app.hide().unwrap();
        super::release_hidden(&app);
        for id in 101..=103 {
            entries.insert(1, message(id));
        }
        app.show().unwrap();
        super::restore_view(&app);
        ask_for_list_at(&app, 0.0);
        // One layout at a time, as the next one hides a wrong one.
        let mut highest = 0.0_f32;
        let began = Instant::now();
        while ui.get_list_restore() >= 0.0 && began.elapsed() < Duration::from_secs(20) {
            slint::platform::update_timers_and_animations();
            for _ in 0..10 {
                let more = lay_out_once(&app, || highest = highest.min(ui.get_list_offset()));
                if !more {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(highest, 0.0, "room above the first row");
        draw(&app, &window);
        assert_eq!(ui.get_list_offset(), 0.0);
    }

    /// A mail list with these numbers of messages under its date headers.
    fn list_mail_under_headers(app: &crate::AppWindow, groups: &[i32]) {
        let mut rows = vec![];
        let mut id = 0;
        for messages in groups {
            rows.push(crate::MailListEntry {
                is_header: true,
                ..Default::default()
            });
            for _ in 0..*messages {
                id += 1;
                rows.push(crate::MailListEntry {
                    email: crate::EmailRow {
                        id,
                        subject: format!("Subject {id}.").into(),
                        ..Default::default()
                    },
                    ..Default::default()
                });
            }
        }
        app.set_mail_list_entries(slint::ModelRc::new(slint::VecModel::from(rows)));
    }

    /// Lays out until nothing changes any more, over the timers as well. How
    /// often that was, up to 100.
    fn lay_out(app: &crate::AppWindow) -> u32 {
        let mut rounds = 0;
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            while rounds < 100 && lay_out_once(app, || ()) {
                rounds += 1;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        rounds
    }

    /// Close to the top a date header is just in the list or just out of it,
    /// which changes the mean height of the rows and with it the place. Which
    /// places that are depends on the groups, so this goes through all of them.
    #[test]
    fn a_list_left_near_its_top_comes_to_rest() {
        use slint::ComponentHandle;
        let (app, _window) = mail_window();
        app.global::<crate::MailListNavigation>()
            .on_target(crate::mail_navigation::target);
        let ui = app.global::<crate::TabsUi>();
        let mut wrong = vec![];
        for first in [4, 7, 28] {
            list_mail_under_headers(&app, &[first, 40 - first]);
            for from in [200.0, 700.0] {
                for to in (0..100_u8).step_by(3).map(f32::from) {
                    ask_for_list_at(&app, from);
                    lay_out(&app);
                    ask_for_list_at(&app, to);
                    let rounds = lay_out(&app);
                    let at = ui.get_list_offset();
                    if rounds >= 100 || at < 0.0 {
                        wrong.push(format!(
                            "{first} in the first group, {from} to {to}: {at}, {rounds} rounds"
                        ));
                    }
                }
            }
            let began = Instant::now();
            while ui.get_list_restore() >= 0.0 && began.elapsed() < Duration::from_secs(5) {
                lay_out(&app);
            }
            assert_eq!(ui.get_list_restore(), -1.0, "it still asks");
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// The first message that reaches below a line across the list, and where
    /// its row starts.
    fn message_at_the_line(app: &crate::AppWindow) -> (String, f32) {
        use i_slint_core::accessibility::AccessibleStringProperty;
        use i_slint_core::items::AccessibleRole;
        use slint::ComponentHandle;
        let component = i_slint_core::window::WindowInner::from_pub(app.window()).component();
        let root = i_slint_core::item_tree::ItemRc::new_root(component);
        let mut found: Option<(String, f32)> = None;
        root.visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::ListItem {
                let label = item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .unwrap_or_default();
                let top = item.map_to_window(item.geometry().origin).y;
                if label.contains("Subject ")
                    && top + item.geometry().height() > 300.0
                    && found.as_ref().is_none_or(|(_, other)| top < *other)
                {
                    found = Some((label.into(), top));
                }
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        found.expect("the list shows a message")
    }

    /// Whoever comes back to a list finds the rows they left, not only the
    /// same number: a row out of view counts as high as the mean of those in
    /// view, so one number can stand for two places.
    #[test]
    fn a_list_comes_back_to_the_rows_it_showed() {
        use slint::ComponentHandle;
        let (app, _window) = mail_window();
        app.global::<crate::MailListNavigation>()
            .on_target(crate::mail_navigation::target);
        let ui = app.global::<crate::TabsUi>();
        // Here a header has just come into the rows laid out or just left
        // them, and the list ends at the other place of the same number. That
        // lasts until it counts with the heights of its rows.
        let two_places = [
            40, 260, 320, 420, 540, 620, 760, 860, 980, 1060, 1080, 1160, 1180, 1340,
        ];
        let mut wrong = vec![];
        for (groups, height, step, steps, known) in [
            (&[4, 36][..], 800, 3, 40, &[][..]),
            (&[7, 33], 800, 3, 40, &[]),
            (&[28, 12], 800, 3, 40, &[]),
            (&[6, 2, 3, 2, 30], 1016, 20, 75, &two_places),
        ] {
            app.window()
                .set_size(slint::PhysicalSize::new(1320, height));
            list_mail_under_headers(&app, groups);
            ask_for_list_at(&app, 0.0);
            lay_out(&app);
            ui.set_list_restore(-1.0);
            // Scrolled there by hand.
            let mut left = vec![];
            for down in 0..steps {
                left.push((down * step, ui.get_list_offset(), message_at_the_line(&app)));
                app.window()
                    .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                        position: slint::LogicalPosition::new(480.0, 400.0),
                        delta_x: 0.0,
                        delta_y: -(step as f32),
                    });
                lay_out(&app);
            }
            for from in [0.0, 700.0] {
                for (down, offset, (message, top)) in &left {
                    ask_for_list_at(&app, from);
                    lay_out(&app);
                    ask_for_list_at(&app, *offset);
                    let rounds = lay_out(&app);
                    let (now, at) = message_at_the_line(&app);
                    let moved = now != *message || (at - top).abs() > 1.0;
                    if rounds >= 100 || moved && !known.contains(down) {
                        wrong.push(format!(
                            "{groups:?}, {down} down, from {from}: {message} at {top}, then {now} at {at}"
                        ));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// A message with large pictures stays for an hour on Linux, counted from
    /// the last time the window was closed, and elsewhere for good.
    #[test]
    fn large_pictures_stay_in_a_hidden_window() {
        use slint::ComponentHandle;
        let (app, window) = mail_window();
        let reader = app.global::<crate::ReaderUi>();
        let close = || {
            super::prepare_for_tray(&app);
            app.hide().unwrap();
            slint::platform::update_timers_and_animations();
        };
        let open = || {
            super::restore_view(&app);
            app.show().unwrap();
            for _ in 0..3 {
                draw(&app, &window);
            }
        };
        // As the app does when something that kept the view ends.
        app.on_view_at_rest(|| {
            super::LIFECYCLE.with(|lifecycle| lifecycle.hidden_release.restart());
        });
        reader.set_large_pictures(true);
        draw(&app, &window);
        close();
        skip(59);
        assert!(!app.get_view_released());
        open();
        close();
        skip(59);
        assert!(!app.get_view_released());
        skip(1);
        assert_eq!(app.get_view_released(), cfg!(linux_desktop));
        open();
        assert!(!app.get_view_released());

        // What keeps other mail keeps this too. When that ends, the view goes
        // after the usual minute.
        close();
        app.global::<crate::Notice>().set_shown(true);
        skip(60);
        assert!(!app.get_view_released());
        app.global::<crate::Notice>().set_shown(false);
        slint::platform::update_timers_and_animations();
        skip(1);
        assert_eq!(app.get_view_released(), cfg!(linux_desktop));
        open();

        // Without them it goes after a minute.
        reader.set_large_pictures(false);
        close();
        skip(1);
        assert!(app.get_view_released());
    }

    /// The mail view takes the keys when it comes back, but not from
    /// something outside it, such as a tab.
    #[test]
    fn the_keys_stay_outside_the_mail_view_that_comes_back() {
        use i_slint_core::{input::FocusReason, window::WindowInner};
        use slint::ComponentHandle;
        let (app, _window) = mail_window();
        let inner = WindowInner::from_pub(app.window());
        let focused = || inner.focus_item.borrow().upgrade();
        assert!(focused().is_some());

        app.invoke_release_view();
        super::instantiate(&app);
        assert!(focused().is_none(), "the keys were in the mail view");
        // All that can have the keys now is outside it.
        inner.focus_next_item();
        let outside = focused().expect("something outside the mail view");
        super::restore_view(&app);
        assert!(!app.get_view_released());
        assert!(focused() == Some(outside.clone()));

        // Keys that were in the view are in it again.
        inner.set_focus_item(&outside, false, FocusReason::Programmatic);
        app.invoke_release_view();
        super::instantiate(&app);
        super::restore_view(&app);
        assert!(focused().is_some_and(|item| item != outside));
    }
}
