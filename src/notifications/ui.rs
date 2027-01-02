//! The window's side of notifications: what it shows, the words in its
//! language, and opening conversations and events. Everything here runs on
//! the window's thread.

#[cfg(any(desktop, background_checks))]
use super::reminders;
use super::{
    Act, Availability, EventRoute, FixedWords, NotificationHost, Request, Response, Route, Serving,
    Words,
};
use crate::{
    AppWindow, EventReminders, I18n, InboxState, SystemNotifications, WindowChrome,
    calendar::LocalCalendarState,
    mail_scope::{Scope, StandardMailbox},
    mail_view_model,
};
use chrono::TimeZone;
#[cfg(any(desktop, background_checks))]
use flectar_mail_core::EventReminder;
use flectar_mail_core::models::MailGrouping;
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    rc::{Rc, Weak},
    sync::Arc,
};
use tokio::sync::oneshot;

struct Window {
    app: slint::Weak<AppWindow>,
    state: Weak<RefCell<InboxState>>,
    calendar: Weak<RefCell<LocalCalendarState>>,
    host: Option<Arc<dyn NotificationHost>>,
    runtime: tokio::runtime::Handle,
    /// Queue clicks through startup, until `core_ready` drains them in order.
    waiting: Option<Vec<Response>>,
    /// Takes the platform's requests while the window is open.
    serving: Option<Serving>,
}

thread_local! {
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
    /// Whether the window has the stored settings. Until then it says that
    /// notifications are on, whatever the user chose.
    #[cfg(any(mobile, test))]
    static SETTINGS_KNOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Give the dispatcher the window, and handle clicks and buttons on
/// notifications in it from now on.
pub(crate) fn attach(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    calendar: &Rc<RefCell<LocalCalendarState>>,
    runtime: &tokio::runtime::Handle,
    host: Option<Arc<dyn NotificationHost>>,
) {
    let system = app.global::<SystemNotifications>();
    match &host {
        // No notifications here: Settings leaves them out.
        None => system.set_availability("".into()),
        Some(host) => {
            host.set_words(&fixed_words(app));
            let controls = host.controls();
            system.set_settings_openable(controls.settings);
            system.set_sound_fixed(!controls.sound);
            system.set_badge_supported(controls.badge);
            // Until the system answers.
            system.set_availability("allowed".into());
            let host = Arc::clone(host);
            system.on_open_settings(move || host.open_settings());
            #[cfg(background_checks)]
            system.on_open_app_settings(crate::platform::open_app_settings);
        }
    }
    // The app raises reminders while it runs, and most systems also while it
    // doesn't (see super::reminders): Android starts the app for them, and
    // iOS, macOS and Windows are handed them ahead.
    let reminders = app.global::<EventReminders>();
    reminders.set_supported(
        cfg!(any(desktop, background_checks))
            && host.as_ref().is_some_and(|host| host.shows_reminders()),
    );
    reminders.set_while_closed(
        cfg!(background_engine) || host.as_ref().is_some_and(|host| host.schedules_reminders()),
    );
    WINDOW.with(|window| {
        *window.borrow_mut() = Some(Window {
            app: app.as_weak(),
            state: Rc::downgrade(state),
            calendar: Rc::downgrade(calendar),
            host,
            runtime: runtime.clone(),
            waiting: Some(Vec::new()),
            serving: None,
        });
    });
    refresh_availability();
    let app = app.as_weak();
    let serving = super::serve_requests(move |request| {
        let _ = app.upgrade_in_event_loop(move |app| match request {
            Request::Respond(response) => respond(&app, response),
            Request::Raise(activation_token) => {
                crate::window_controller::activate(&app, activation_token);
            }
            Request::Quit => crate::window_controller::ask_to_quit(&app),
            Request::OpenLink(url) => app.invoke_open_email_link(url.into()),
            Request::OpenMailLinks(links) => crate::mailto_links::open(&app, "host", links),
            Request::OpenShared(shared) => crate::mailto_links::open_from_share(&app, shared),
            Request::SignInCutOff => crate::oauth_browser::cut_off(&app),
        });
    });
    WINDOW.with(|window| {
        if let Some(window) = window.borrow_mut().as_mut() {
            window.serving = Some(serving);
        }
    });
}

/// The window's event loop ended: what the platform asks from now on waits
/// for the next window.
pub(crate) fn detach() {
    let serving = WINDOW.with(|window| window.borrow_mut().as_mut()?.serving.take());
    drop(serving);
}

/// Run `f` with the window on its thread, or `None` when there is no
/// window (yet).
async fn with_window<T: Send + 'static>(
    f: impl FnOnce(&AppWindow, &Rc<RefCell<InboxState>>) -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = oneshot::channel();
    slint::invoke_from_event_loop(move || {
        let result = WINDOW.with(|window| {
            let window = window.borrow();
            let window = window.as_ref()?;
            Some(f(&window.app.upgrade()?, &window.state.upgrade()?))
        });
        let _ = tx.send(result);
    })
    .ok()?;
    rx.await.ok().flatten()
}

/// The app's window, asked on its thread.
pub(crate) struct Live;

impl super::Window for Live {
    async fn on_screen(&self, accounts: BTreeSet<i64>) -> Option<BTreeSet<i64>> {
        on_screen(accounts).await
    }

    async fn words(&self, summaries: Vec<(u32, Vec<String>)>) -> Option<Words> {
        words(summaries).await
    }

    async fn badge_description(&self, count: u32, grouping: MailGrouping) -> Option<String> {
        with_window(move |app, _| {
            let count = i32::try_from(count).unwrap_or(i32::MAX);
            let words = app.global::<I18n>();
            match grouping {
                MailGrouping::Conversations => {
                    words.invoke_notification_unread_conversations(count)
                }
                MailGrouping::Messages => words.invoke_notification_unread_count(count),
            }
            .to_string()
        })
        .await
    }

    fn show_badge(&self, count: Option<(u32, MailGrouping)>) {
        let conversations =
            count.is_some_and(|(_, grouping)| grouping == MailGrouping::Conversations);
        let count = count.map(|(count, _)| count);
        let _ = slint::invoke_from_event_loop(move || {
            crate::tray::show_unread(count, conversations);
        });
    }
}

#[cfg(any(desktop, background_checks))]
impl reminders::Window for Live {
    async fn words(&self, reminders: Vec<(EventReminder, i64)>) -> Option<reminders::Words> {
        with_window(move |app, _| {
            let i18n = app.global::<I18n>();
            let (today, tomorrow, all_day) = (
                i18n.invoke_reminder_today(),
                i18n.invoke_reminder_tomorrow(),
                i18n.invoke_calendar_all_day(),
            );
            let days = reminders::Days {
                today: &today,
                tomorrow: &tomorrow,
                all_day: &all_day,
            };
            reminders::Words {
                fixed: fixed_words(app),
                texts: reminders::texts(
                    &reminders,
                    &crate::date_format::current(),
                    &days,
                    &i18n.invoke_untitled_event(),
                ),
            }
        })
        .await
    }
}

/// Which of these accounts' new mail the user sees arrive: the focused
/// window shows that account's Inbox, or the unified Inbox with the account
/// in it (a mail profile can leave it out), with no search.
/// Mail never lands in a list the user looks at, so Apple's guidelines
/// and Geary skip the notification there.
async fn on_screen(accounts: BTreeSet<i64>) -> Option<BTreeSet<i64>> {
    with_window(move |app, state| {
        let window = app.window();
        let looking = window.is_visible()
            && !window.is_minimized()
            && app.global::<WindowChrome>().get_active()
            && app.get_active_view() == "mail";
        // A phone's window stays focused while the app is in the background.
        #[cfg(background_checks)]
        let looking = looking && crate::platform::app_is_active();
        let state = state.borrow();
        if !looking || !state.query.trim().is_empty() {
            return BTreeSet::new();
        }
        accounts
            .into_iter()
            .filter(|&account_id| {
                let inbox = Scope::Account {
                    account_id,
                    mailbox: StandardMailbox::Inbox,
                };
                state.scope == inbox
                    || (state.scope == Scope::UNIFIED_INBOX && state.shows_account(account_id))
            })
            .collect()
    })
    .await
}

/// The words a batch needs: the fixed ones, and the title and body of
/// each summary, given as its count and the senders it names.
async fn words(summaries: Vec<(u32, Vec<String>)>) -> Option<Words> {
    with_window(move |app, _| {
        let fixed = fixed_words(app);
        let i18n = app.global::<I18n>();
        let summaries = summaries
            .into_iter()
            .map(|(count, senders)| {
                let title = i18n
                    .invoke_notification_new_messages(i32::try_from(count).unwrap_or(i32::MAX))
                    .into();
                let body = super::summary_body(&senders, |named, more| {
                    i18n.invoke_notification_more_senders(named.into(), more)
                        .into()
                });
                (title, body)
            })
            .collect();
        Words { fixed, summaries }
    })
    .await
}

/// Show in Settings whether the system lets the app's notifications through.
/// Asked again whenever the user may have changed it: when the window gets
/// the focus back, as after the system settings, and when the notification
/// settings change.
pub(crate) fn refresh_availability() {
    let Some((app, host, runtime)) = WINDOW.with(|window| {
        let window = window.borrow();
        let window = window.as_ref()?;
        Some((
            window.app.clone(),
            window.host.clone()?,
            window.runtime.clone(),
        ))
    }) else {
        return;
    };
    #[cfg(background_checks)]
    if let Some(app) = app.upgrade() {
        use crate::platform::BackgroundRefresh;
        let checks = match crate::platform::background_refresh() {
            BackgroundRefresh::On => "on",
            BackgroundRefresh::Off => "off",
            BackgroundRefresh::LowPower => "low-power",
        };
        app.global::<SystemNotifications>()
            .set_background_checks(checks.into());
    }
    runtime.spawn(async move {
        let availability = match host.availability().await {
            Availability::Allowed => "allowed",
            Availability::NotAsked => "not-asked",
            Availability::Denied => "denied",
            Availability::Unavailable => "unavailable",
            Availability::Refused => "refused",
        };
        let _ = app.upgrade_in_event_loop(move |app| {
            app.global::<SystemNotifications>()
                .set_availability(availability.into());
        });
    });
}

/// The app came to the front on a phone. The user may have changed the
/// system's settings meanwhile, and with an account set up it is the moment
/// to ask for permission.
#[cfg(background_checks)]
pub(crate) fn came_to_front() {
    refresh_availability();
    if let Some(app) = WINDOW.with(|window| window.borrow().as_ref()?.app.upgrade()) {
        ask_for_permission(&app);
    }
}

/// On a phone, ask the user to allow notifications while the app is in
/// front with an account to tell of, rather than once mail arrives: a check
/// in the background can't ask. Called when the accounts change, and as the
/// app comes to the front where the system wakes it to check. The accounts
/// saved from the last run show before the stored settings are read, so it
/// waits for those. Each system shows its prompt only until the user answers
/// it.
#[cfg(any(mobile, test))]
pub(crate) fn ask_for_permission(app: &AppWindow) {
    use slint::Model;
    if !SETTINGS_KNOWN.get()
        || !app.get_notifications_enabled()
        || app.get_connected_accounts().row_count() == 0
    {
        return;
    }
    #[cfg(mobile)]
    if !crate::platform::app_is_active() {
        return;
    }
    let Some((host, runtime)) = WINDOW.with(|window| {
        let window = window.borrow();
        let window = window.as_ref()?;
        Some((window.host.clone()?, window.runtime.clone()))
    }) else {
        return;
    };
    runtime.spawn(async move {
        if host.availability().await == Availability::NotAsked {
            host.request_permission().await;
            let _ = slint::invoke_from_event_loop(refresh_availability);
        }
    });
}

/// The window has the stored settings: ask now if they and the accounts it
/// already shows call for it.
#[cfg(any(mobile, test))]
pub(crate) fn settings_applied(app: &AppWindow) {
    SETTINGS_KNOWN.set(true);
    ask_for_permission(app);
}

/// The UI's language changed: relabel what the system keeps registered, and
/// describe the app icon's count again.
pub(crate) fn language_changed(app: &AppWindow) {
    WINDOW.with(|window| {
        if let Some(host) = window
            .borrow()
            .as_ref()
            .and_then(|window| window.host.as_ref())
        {
            host.set_words(&fixed_words(app));
            super::recount();
        }
    });
}

fn fixed_words(app: &AppWindow) -> FixedWords {
    let i18n = app.global::<I18n>();
    FixedWords {
        new_message: i18n.invoke_notification_new_message().into(),
        no_subject: i18n.invoke_notification_no_subject().into(),
        open: i18n.invoke_notification_open().into(),
        mark_read: i18n.invoke_notification_mark_read().into(),
        archive: i18n.invoke_notification_archive().into(),
        delete: i18n.invoke_notification_delete().into(),
        new_mail_channel: i18n.invoke_notification_new_mail_channel().into(),
        quiet_mail_channel: i18n.invoke_notification_quiet_mail_channel().into(),
        join: i18n.invoke_notification_join().into(),
        snooze: i18n.invoke_notification_snooze().into(),
        dismiss: i18n.invoke_notification_dismiss().into(),
        reminder_channel: i18n.invoke_notification_reminder_channel().into(),
        quiet_reminder_channel: i18n.invoke_notification_quiet_reminder_channel().into(),
    }
}

/// The click can precede both the mail store and the saved preference.
/// Keep its activation token for the window that ends up opening.
fn respond(app: &AppWindow, mut response: Response) {
    if response.act != Act::Open {
        return;
    }
    if WINDOW.with_borrow(|window| window.as_ref().is_some_and(|w| w.waiting.is_some())) {
        // A launch that starts the mail database over (#948) opens no
        // window of its own for the click: the numbers its notification has
        // are from before. The main window comes up and says what goes on.
        #[cfg(desktop)]
        let wait_for_reader = response.mail_to_open().is_some()
            && !app.get_startup_failed()
            && app.get_startup_start_over().is_empty();
        #[cfg(mobile)]
        let wait_for_reader = false;
        if !wait_for_reader {
            crate::window_controller::activate(app, response.activation_token.take());
        }
        crate::whats_new::give_way(app);
        WINDOW.with_borrow_mut(|window| {
            if let Some(waiting) = window.as_mut().and_then(|w| w.waiting.as_mut()) {
                waiting.push(response);
            }
        });
        return;
    }
    open(app, response, false);
}

/// Open what a click is about. A click on a message first asks the store
/// what its notification still names.
fn open(app: &AppWindow, mut response: Response, start_for_reader: bool) {
    let route = response.route;
    let (None, Some(message_id)) = (route.event, route.message_id) else {
        open_in_main(app, response);
        return;
    };
    let Some((core, runtime)) = WINDOW.with_borrow(|window| {
        let window = window.as_ref()?;
        let state = window.state.upgrade()?;
        Some((state.borrow().core.clone()?, window.runtime.clone()))
    }) else {
        // Nothing can look the message up.
        response.route.thread_id = None;
        response.route.message_id = None;
        open_in_main(app, response);
        return;
    };
    #[cfg(desktop)]
    let reader = if app.get_notification_open_in_window() {
        response.mail_to_open()
    } else {
        None
    };
    #[cfg(mobile)]
    let reader = None;
    let app = app.as_weak();
    runtime.spawn(async move {
        let found = look_up(&core, route, message_id, reader).await;
        // Both the reader and the main-window fallback need the UI thread.
        let _ = app.upgrade_in_event_loop(move |app| {
            show_found(&app, response, message_id, found, start_for_reader);
        });
    });
}

/// What the store says of a click on a message.
struct Found {
    /// Whether the notification is still about the message of its number.
    named: bool,
    /// The row for the conversation's own window, where one is asked for.
    #[cfg(desktop)]
    row: Option<Result<Option<crate::mail::MailMessage>, String>>,
}

/// Ask the store about a click on message `message_id` of `route`. A
/// notification names its message by the number of its row, which can be
/// another message's once the mail store started over, so nothing is read by
/// that number unless the notification is still about its message. `reader` is
/// the conversation and the message for a window of their own.
async fn look_up(
    core: &crate::mail::CoreMailSource,
    route: Route,
    message_id: i64,
    reader: Option<(i64, i64)>,
) -> Found {
    let named = core
        .notification_names_its_message(route.account_id, message_id)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "notifications: the message could not be looked up");
            false
        });
    #[cfg(mobile)]
    let _ = reader;
    Found {
        named,
        #[cfg(desktop)]
        row: match reader {
            Some((thread_id, message_id)) if named => Some(
                core.notification_row(route.account_id, thread_id, message_id)
                    .await,
            ),
            _ => None,
        },
    }
}

/// Open what the store found of a click on message `message_id`: only the
/// account's Inbox where the notification is no longer about the message of
/// that number.
fn show_found(
    app: &AppWindow,
    mut response: Response,
    message_id: i64,
    found: Found,
    start_for_reader: bool,
) {
    if !found.named {
        response.route.thread_id = None;
        response.route.message_id = None;
    }
    #[cfg(desktop)]
    if let Some(row) = found.row {
        show_mail(app, response, message_id, row, start_for_reader);
        return;
    }
    #[cfg(mobile)]
    let _ = (message_id, start_for_reader);
    open_in_main(app, response);
}

#[cfg(desktop)]
fn show_mail(
    app: &AppWindow,
    mut response: Response,
    message_id: i64,
    row: Result<Option<crate::mail::MailMessage>, String>,
    start_for_reader: bool,
) {
    match row {
        Ok(Some(row)) => {
            if crate::reader_window::open_notified(
                row,
                message_id,
                response.activation_token.clone(),
            ) {
                if start_for_reader && !app.window().is_visible() {
                    crate::window_controller::quit_after_last_window();
                }
                return;
            }
        }
        Ok(None) => {
            // A stale notification mustn't select unrelated mail.
            response.route.thread_id = None;
            response.route.message_id = None;
        }
        Err(error) => tracing::warn!(%error, "notifications: could not open the conversation"),
    }
    open_in_main(app, response);
}

fn open_in_main(app: &AppWindow, response: Response) {
    crate::window_controller::activate(app, response.activation_token);
    crate::whats_new::give_way(app);
    match response.route.event {
        Some(event) => show_event(app, event),
        None => {
            if let Some(state) = WINDOW.with_borrow(|window| window.as_ref()?.state.upgrade()) {
                reveal(app, &state, response.route);
            }
        }
    }
}

/// Show the startup error for a click that is waiting for the store. A
/// successful retry will still open the mail.
#[cfg(desktop)]
pub(crate) fn startup_failed(app: &AppWindow, start_for_reader: bool) {
    let pending = WINDOW.with_borrow_mut(|window| {
        let click = window.as_mut()?.waiting.as_mut()?.last_mut()?;
        Some(click.activation_token.take())
    });
    if start_for_reader || pending.is_some() {
        crate::window_controller::activate(app, pending.flatten());
    }
}

/// Open the calendar on a reminder's occurrence, with its details, as an
/// invitation's Show in Calendar does.
fn show_event(app: &AppWindow, event: EventRoute) {
    let Some(calendar) = WINDOW.with(|window| window.borrow().as_ref()?.calendar.upgrade()) else {
        return;
    };
    let date = chrono::Local
        .timestamp_millis_opt(event.starts_at)
        .earliest()
        .map_or_else(
            || chrono::Local::now().date_naive(),
            |start| start.date_naive(),
        );
    calendar.borrow_mut().reveal = Some(event.event_id);
    if app.get_active_view() == "calendar" {
        // Already showing: no view change loads it, so the date does, and
        // the event is revealed from what it loaded.
        app.invoke_calendar_select_date(date.format("%Y-%m-%d").to_string().into());
        crate::calendar::reveal_asked_event(app, &mut calendar.borrow_mut());
    } else {
        {
            let mut calendar = calendar.borrow_mut();
            calendar.selected_date = date;
            calendar.visible_month = crate::calendar::first_of_month(date);
        }
        app.set_active_view("calendar".into());
    }
}

/// The mail store opened: answer the clicks that came before it. They run
/// once the caller is done with the window's state.
pub(crate) fn core_ready(start_for_reader: bool) {
    let _ = slint::invoke_from_event_loop(move || {
        let Some((app, waiting)) = WINDOW.with_borrow_mut(|window| {
            let window = window.as_mut()?;
            Some((window.app.upgrade()?, window.waiting.take()?))
        }) else {
            return;
        };
        // Windows also starts the app for buttons. If no click arrived and
        // the app can't stay in the background, show the main window.
        if start_for_reader && waiting.is_empty() && !app.window().is_visible() {
            crate::window_controller::activate(&app, None);
            crate::whats_new::give_way(&app);
        }
        for response in waiting {
            open(&app, response, start_for_reader);
        }
    });
}

/// Show the conversation a notification is about, in the list that has
/// it: the one showing, when that is the unified Inbox or the account's,
/// and otherwise the account's Inbox, leaving a mail profile that leaves the
/// account out. It opens once its page arrives, the way a restored tab
/// opens its conversation.
pub(crate) fn reveal(app: &AppWindow, state: &Rc<RefCell<InboxState>>, route: Route) {
    app.set_active_view("mail".into());
    // The active mail profile can leave the account out; every account's
    // mail shows without one.
    let shown = state.borrow().shows_account(route.account_id);
    if !shown {
        app.invoke_select_mail_profile("".into());
    }
    let account_inbox = Scope::Account {
        account_id: route.account_id,
        mailbox: StandardMailbox::Inbox,
    };
    let (scope, row, searching, listed) = {
        let state = state.borrow();
        let row = match state.grouping {
            MailGrouping::Conversations => route.thread_id,
            MailGrouping::Messages => route.message_id,
        }
        .and_then(|id| i32::try_from(id).ok());
        let scope = if state.scope == Scope::UNIFIED_INBOX || state.scope == account_inbox {
            state.scope
        } else {
            account_inbox
        };
        let listed = scope == state.scope
            && row.is_some_and(|row| state.messages.iter().any(|email| email.id == row));
        (scope, row, !state.query.trim().is_empty(), listed)
    };
    match row {
        Some(row) if listed && !searching => app.invoke_select_email(row),
        row => {
            let next = row.map_or(
                mail_view_model::OpensNext::First,
                mail_view_model::OpensNext::Row,
            );
            mail_view_model::go_to(app, state, scope, "", next);
        }
    }
}

#[cfg(all(test, desktop))]
#[test]
fn a_click_waits_with_its_token_and_a_failed_lookup_still_opens_the_mail() {
    let inbox = crate::reader_window_tests::inbox();
    let app = &inbox.app;
    app.set_active_view("settings".into());
    WINDOW.set(Some(Window {
        app: app.as_weak(),
        state: Rc::downgrade(&inbox.state),
        calendar: Weak::new(),
        host: None,
        runtime: inbox.runtime.handle().clone(),
        waiting: Some(Vec::new()),
        serving: None,
    }));
    let click = Response {
        route: Route {
            account_id: 1,
            thread_id: Some(1),
            message_id: Some(1),
            event: None,
        },
        act: Act::Open,
        activation_token: Some("token".into()),
    };
    respond(app, click.clone());
    assert!(!app.window().is_visible());
    assert_eq!(app.get_active_view(), "settings");
    let waiting = WINDOW.with_borrow_mut(|w| w.as_mut().unwrap().waiting.take().unwrap());
    assert_eq!(waiting.as_slice(), std::slice::from_ref(&click));

    let selected = Rc::new(std::cell::Cell::new(None));
    let selection = Rc::clone(&selected);
    app.on_select_email(move |id| selection.set(Some(id)));
    app.set_notification_open_in_window(true);
    show_mail(app, click.clone(), 1, Err("lookup failed".into()), true);
    assert!(app.window().is_visible());
    assert_eq!(app.get_active_view(), "mail");
    assert_eq!(selected.take(), Some(1));

    // The store reported that the message no longer belongs to this route.
    show_mail(app, click, 1, Ok(None), false);
    assert_eq!(selected.get(), None);
    assert_eq!(inbox.state.borrow().pending_selection, None);
    app.hide().unwrap();
}

/// A click opens the message its notification was shown for, in a window of
/// its own where one is asked for, and no message that has that one's number
/// since (#948).
#[cfg(all(test, desktop))]
#[test]
fn a_click_opens_only_the_message_its_notification_was_shown_for() {
    let inbox = crate::reader_window_tests::inbox();
    let app = &inbox.app;
    WINDOW.set(Some(Window {
        app: app.as_weak(),
        state: Rc::downgrade(&inbox.state),
        calendar: Weak::new(),
        host: None,
        runtime: inbox.runtime.handle().clone(),
        waiting: None,
        serving: None,
    }));
    let core = inbox.state.borrow().core.clone().unwrap();
    // The notification of message 1 is on screen. Message 2 has the number
    // of a message that is gone, which a notification on screen was for.
    inbox
        .runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute(
                "INSERT INTO notification_outbox (account_id, message_id, notified_message_id,
                   thread_id, state, created_at, delivered_at)
                 VALUES (1, 1, 1, 1, 'delivered', 1, 1), (1, NULL, 2, NULL, 'delivered', 1, 1)",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    let click = |id| Response {
        route: Route {
            account_id: 1,
            thread_id: Some(id),
            message_id: Some(id),
            event: None,
        },
        act: Act::Open,
        activation_token: None,
    };
    let found = |id, reader| {
        inbox
            .runtime
            .block_on(look_up(&core, click(id).route, id, reader))
    };
    let selected = Rc::new(std::cell::Cell::new(None));
    let selection = Rc::clone(&selected);
    app.on_select_email(move |id| selection.set(Some(id)));

    // In the main window.
    let store = found(1, None);
    assert!(store.named && store.row.is_none());
    show_found(app, click(1), 1, store, false);
    assert!(app.window().is_visible());
    assert_eq!(selected.take(), Some(1));
    assert_eq!(crate::reader_window::open_windows(), 0);

    // In a window of its own.
    let store = found(1, click(1).mail_to_open());
    assert!(store.named && matches!(store.row, Some(Ok(Some(_)))));
    show_found(app, click(1), 1, store, false);
    assert_eq!(crate::reader_window::open_windows(), 1);
    assert_eq!(selected.get(), None);

    // The message of a number from before is not read for a window, and
    // none opens: the main window shows the account's Inbox.
    let store = found(2, click(2).mail_to_open());
    assert!(!store.named && store.row.is_none());
    show_found(app, click(2), 2, store, false);
    assert_eq!(crate::reader_window::open_windows(), 1);
    assert_eq!(selected.get(), None);
    assert_eq!(inbox.state.borrow().pending_selection, None);

    crate::reader_window::close_all();
    app.hide().unwrap();
}

/// A click that comes while the launch starts the mail database over (#948)
/// brings the main window up, which says so, and still waits for the store.
#[cfg(all(test, desktop))]
#[test]
fn a_click_during_a_start_over_brings_the_main_window_up() {
    let inbox = crate::reader_window_tests::inbox();
    let app = &inbox.app;
    WINDOW.set(Some(Window {
        app: app.as_weak(),
        state: Rc::downgrade(&inbox.state),
        calendar: Weak::new(),
        host: None,
        runtime: inbox.runtime.handle().clone(),
        waiting: Some(Vec::new()),
        serving: None,
    }));
    let click = Response {
        route: Route {
            account_id: 1,
            thread_id: Some(1),
            message_id: Some(1),
            event: None,
        },
        act: Act::Open,
        activation_token: Some("token".into()),
    };
    app.set_startup_start_over("running".into());
    respond(app, click.clone());
    assert!(app.window().is_visible());
    let waiting = WINDOW.with_borrow_mut(|w| w.as_mut().unwrap().waiting.take().unwrap());
    assert_eq!(
        waiting,
        [Response {
            activation_token: None,
            ..click
        }]
    );
    app.hide().unwrap();
}
