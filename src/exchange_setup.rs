//! Exchange Server accounts over Exchange Web Services (#809) in the account
//! forms: the Exchange choice, which only testers see for now, Autodiscover
//! for a form that leaves the server address blank, the sign-in through the
//! organization's sign-in page, and the sign-in as the account the computer
//! holds a Kerberos sign-in for.

use super::*;
use flectar_mail_core::error::CoreError;
use flectar_mail_core::exchange::Credentials;
use flectar_mail_core::exchange::{autodiscover, device};
use flectar_mail_core::models::{AddExchangeDeviceArgs, AddExchangeOAuthArgs};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

thread_local! {
    /// Where the person's answer to the open question goes.
    static ANSWER: RefCell<Option<oneshot::Sender<bool>>> = const { RefCell::new(None) };
    /// What the computer said lately about holding a Kerberos sign-in for
    /// each principal an account signs in as ([`holds_device_sign_in`]).
    static HELD: RefCell<HashMap<String, Held>> = RefCell::default();
}

/// How long the computer's answer about a principal stands before the
/// account cards ask again, as one may sign in to the organization again
/// meanwhile.
const HELD_FOR: Duration = Duration::from_secs(30);

/// The computer's answer about a principal.
struct Held {
    /// What it said, once it said something.
    held: Option<bool>,
    /// When it was last asked.
    asked: Instant,
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    ui_tasks: &UiSender<UiTaskUpdate>,
    opener: ExternalUrlOpener,
) {
    let setup = app.global::<ExchangeSetup>();
    setup.set_available(std::env::var("FLECTAR_EXCHANGE").as_deref() == Ok("1"));
    let own_browser = cfg!(all(unix, desktop));
    setup.set_web_available(
        own_browser && std::env::var("FLECTAR_OUTLOOK_WEB").as_deref() == Ok("1"),
    );
    setup.on_answer(|send| {
        if let Some(answer) = ANSWER.take() {
            let _ = answer.send(send);
        }
    });
    install_device_sign_in(app, state, runtime, ui_tasks);
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    let ui_tasks = ui_tasks.clone();
    app.on_add_exchange_oauth_account(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if app.get_account_setup_in_progress() || app.get_oauth_settings_saving() {
            return;
        }
        if app.get_oauth_in_progress() {
            app.set_sync_status(UiMessage::plain(
                "Another browser authorization is already in progress; finish it or choose Cancel.",
            ));
            return;
        }
        let email = app.get_account_email().trim().to_owned();
        if email.is_empty() {
            return;
        }
        let Some(core) = state.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Local mail data is unavailable. Retry startup.",
            ));
            return;
        };
        let args = AddExchangeOAuthArgs {
            email: email.clone(),
            display_name: None,
            ews_url: app.get_ews_url().trim().to_owned(),
            connection: MailConnectionSettings {
                trusted_certificate_pem: app.get_trusted_certificate_pem().to_string(),
                certificate_exceptions: certificate_trust::form_exceptions(&app),
                ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
            },
        };
        app.set_sync_status(if args.ews_url.is_empty() {
            UiMessage::detail("Looking for the Exchange server of {}…", domain(&email))
        } else {
            UiMessage::plain("Finding your organization's sign-in page…")
        });
        app.set_account_setup_in_progress(true);
        certificate_trust::dismiss(&app);
        let window = app.as_weak();
        let updates = ui_tasks.clone();
        let opener = opener.clone();
        runtime.spawn(async move {
            let mut args = args;
            let found = find_web_services_unsigned(
                &window,
                &args.email,
                &args.connection.trusted_certificate_pem,
                &mut args.ews_url,
                UiMessage::plain("Finding your organization's sign-in page…"),
            )
            .await;
            let added = match found {
                Ok(()) => {
                    let browser = window.clone();
                    core.add_exchange_account_oauth(args, move |url| {
                        // Cancel works once the browser has the page.
                        let _ = browser.upgrade_in_event_loop(|app| {
                            app.set_oauth_in_progress(true);
                            app.set_oauth_browser_error(false);
                            app.set_sync_status(UiMessage::plain(
                                "Complete sign-in in your browser, or choose Cancel here. If the sign-in page shows an error, your organization's administrator may need to set up Flectar Mail first.",
                            ));
                        });
                        crate::oauth_browser::begin(browser, url, opener)
                    })
                    .await
                    .map_err(setup_failed)
                }
                Err(message) => Err(message),
            };
            let update = match added {
                Ok(account) => UiTaskUpdate {
                    message: UiMessage::detail(
                        "Connected {}. Initial sync is running in the background.",
                        account.email,
                    ),
                    accounts: core.load_account_snapshot().await.ok(),
                    calendar_connections: None,
                    carddav_connections: None,
                    calendar_error: None,
                    account_removal: None,
                    clear_account_form: true,
                    finishes_account_setup: true,
                    finishes_oauth: true,
                },
                Err(message) => UiTaskUpdate {
                    message,
                    accounts: None,
                    calendar_connections: None,
                    carddav_connections: None,
                    calendar_error: None,
                    account_removal: None,
                    clear_account_form: false,
                    finishes_account_setup: true,
                    finishes_oauth: true,
                },
            };
            let _ = updates.send(update).await;
        });
    });
}

/// The sign-in as the account this computer holds a Kerberos sign-in for:
/// finding that account as the Exchange type is chosen, and adding an
/// account that signs in as it.
fn install_device_sign_in(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    ui_tasks: &UiSender<UiTaskUpdate>,
) {
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    let ui_tasks = ui_tasks.clone();
    let weak = app.as_weak();
    let looking = runtime.clone();
    app.global::<ExchangeSetup>()
        .on_look_for_device_account(move || {
            let window = weak.clone();
            looking.spawn(async move {
                // A Flatpak's sandbox keeps the computer's tickets out of reach.
                let account = if in_flatpak() {
                    None
                } else {
                    tokio::task::spawn_blocking(device::account)
                        .await
                        .ok()
                        .flatten()
                };
                let _ = window.upgrade_in_event_loop(move |app| {
                    app.global::<ExchangeSetup>()
                        .set_device_account(account.unwrap_or_default().into());
                });
            });
        });
    let weak = app.as_weak();
    app.on_add_exchange_device_account(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if app.get_account_setup_in_progress() || app.get_oauth_in_progress() {
            return;
        }
        let email = app.get_account_email().trim().to_owned();
        let principal = app
            .global::<ExchangeSetup>()
            .get_device_account()
            .to_string();
        if email.is_empty() || principal.is_empty() {
            return;
        }
        let Some(core) = state.borrow().core.clone() else {
            app.set_sync_status(UiMessage::plain(
                "Local mail data is unavailable. Retry startup.",
            ));
            return;
        };
        let mut args = AddExchangeDeviceArgs {
            email: email.clone(),
            display_name: None,
            ews_url: app.get_ews_url().trim().to_owned(),
            connection: MailConnectionSettings {
                trusted_certificate_pem: app.get_trusted_certificate_pem().to_string(),
                certificate_exceptions: certificate_trust::form_exceptions(&app),
                ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
            },
            principal: principal.clone(),
        };
        app.set_sync_status(if args.ews_url.is_empty() {
            UiMessage::detail("Looking for the Exchange server of {}…", domain(&email))
        } else {
            UiMessage::detail("Signing in as {}…", &principal)
        });
        app.set_account_setup_in_progress(true);
        certificate_trust::dismiss(&app);
        let window = app.as_weak();
        let updates = ui_tasks.clone();
        runtime.spawn(async move {
            let found = find_web_services_unsigned(
                &window,
                &args.email,
                &args.connection.trusted_certificate_pem,
                &mut args.ews_url,
                UiMessage::detail("Signing in as {}…", &principal),
            )
            .await;
            let added = match found {
                Ok(()) => core
                    .add_exchange_account_device(args)
                    .await
                    .map_err(setup_failed),
                Err(message) => Err(message),
            };
            let update = match added {
                Ok(account) => {
                    // This computer holds the sign-in it just signed in with.
                    let _ = window.upgrade_in_event_loop(move |_| {
                        remember_held(principal, true);
                    });
                    UiTaskUpdate {
                        message: UiMessage::detail(
                            "Connected {}. Initial sync is running in the background.",
                            account.email,
                        ),
                        accounts: core.load_account_snapshot().await.ok(),
                        calendar_connections: None,
                        carddav_connections: None,
                        calendar_error: None,
                        account_removal: None,
                        clear_account_form: true,
                        finishes_account_setup: true,
                        finishes_oauth: false,
                    }
                }
                Err(message) => UiTaskUpdate {
                    message,
                    accounts: None,
                    calendar_connections: None,
                    carddav_connections: None,
                    calendar_error: None,
                    account_removal: None,
                    clear_account_form: false,
                    finishes_account_setup: true,
                    finishes_oauth: false,
                },
            };
            let _ = updates.send(update).await;
        });
    });
}

/// Add the mailbox of the form's address that opens only in Outlook on the
/// web. The user signs in in a browser window, which the app opens and closes.
pub(super) fn add_outlook_web_account(
    app: &AppWindow,
    core: Option<mail::CoreMailSource>,
    runtime: &tokio::runtime::Handle,
    ui_tasks: &UiSender<UiTaskUpdate>,
) {
    let email = app.get_account_email().trim().to_owned();
    let Some(core) = core else {
        app.set_sync_status(UiMessage::plain(
            "Local mail data is unavailable. Retry startup.",
        ));
        return;
    };
    app.set_sync_status(UiMessage::plain(
        "Sign in to your mailbox in the browser window that opens. It closes by itself.",
    ));
    app.set_account_setup_in_progress(true);
    let updates = ui_tasks.clone();
    runtime.spawn(async move {
        let added = core.add_owa_account(&email).await;
        let connected = added.is_ok();
        let update = UiTaskUpdate {
            message: match added {
                Ok(account) => UiMessage::detail(
                    "Connected {}. Initial sync is running in the background.",
                    account.email,
                ),
                Err(error) => setup_failed(error),
            },
            accounts: match connected {
                true => core.load_account_snapshot().await.ok(),
                false => None,
            },
            calendar_connections: None,
            carddav_connections: None,
            calendar_error: None,
            account_removal: None,
            clear_account_form: connected,
            finishes_account_setup: true,
            finishes_oauth: false,
        };
        let _ = updates.send(update).await;
    });
}

/// The principal of the account `account_id`, when it signs in with the
/// Kerberos sign-in this computer holds, which Reconnect asks for again.
pub(super) fn device_principal(app: &AppWindow, account_id: i32) -> Option<String> {
    account_controller::connected_account_rows(app)
        .into_iter()
        .find(|account| account.id == account_id && account.device_sign_in)
        .map(|account| account.username.to_string())
}

/// Sign the account `account_id` in again as `principal`, with the Kerberos
/// sign-in this computer holds. Nothing opens in the browser.
pub(super) fn reconnect_device(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    ui_tasks: &UiSender<UiTaskUpdate>,
    account_id: i32,
    principal: &str,
) {
    if app.get_account_setup_in_progress() {
        return;
    }
    let Some(core) = state.borrow().core.clone() else {
        app.set_sync_status(UiMessage::plain(
            "Local mail data is unavailable. Retry startup.",
        ));
        return;
    };
    app.set_account_setup_in_progress(true);
    app.set_sync_status(UiMessage::detail("Signing in as {}…", principal));
    let updates = ui_tasks.clone();
    runtime.spawn(async move {
        let result = core
            .reauth_account(i64::from(account_id), |_| Ok(()))
            .await
            .inspect_err(|error| {
                tracing::warn!(account_id, %error, "an account could not be signed in again")
            });
        let update = match result {
            Ok(account) => UiTaskUpdate {
                message: UiMessage::detail(
                    "Reconnected {}. Synchronization is resuming.",
                    account.email,
                ),
                accounts: core.load_account_snapshot().await.ok(),
                calendar_connections: None,
                carddav_connections: None,
                calendar_error: None,
                account_removal: None,
                clear_account_form: false,
                finishes_account_setup: true,
                finishes_oauth: false,
            },
            Err(error) => UiTaskUpdate {
                message: UiMessage::detail("Reconnection failed: {}", error),
                accounts: None,
                calendar_connections: None,
                carddav_connections: None,
                calendar_error: None,
                account_removal: None,
                clear_account_form: false,
                finishes_account_setup: true,
                finishes_oauth: false,
            },
        };
        let _ = updates.send(update).await;
    });
}

/// Whether this computer holds a Kerberos sign-in for `principal`, as it
/// said lately, for the account cards: an account that signs in with one
/// shows Reconnect where the computer holds it, and Edit, which takes the
/// account's password instead, where it doesn't. An answer that's missing
/// or old is asked for again off the UI thread, as the system may ask a
/// domain controller, and the cards follow it once it comes.
pub(super) fn holds_device_sign_in(app: &AppWindow, principal: &str) -> bool {
    let (held, ask) = HELD.with_borrow_mut(|cache| match cache.get_mut(principal) {
        Some(entry) if entry.asked.elapsed() < HELD_FOR => (entry.held.unwrap_or(false), false),
        Some(entry) => {
            entry.asked = Instant::now();
            (entry.held.unwrap_or(false), true)
        }
        None => {
            cache.insert(
                principal.to_owned(),
                Held {
                    held: None,
                    asked: Instant::now(),
                },
            );
            (false, true)
        }
    });
    if ask {
        let window = app.as_weak();
        let principal = principal.to_owned();
        std::thread::spawn(move || {
            let held = !in_flatpak() && device::holds(&principal);
            let _ = window.upgrade_in_event_loop(move |app| {
                if remember_held(principal.clone(), held) {
                    show_device_sign_in(&app, &principal, held);
                }
            });
        });
    }
    held
}

/// Keep what the computer said about `principal`. Whether it changed.
fn remember_held(principal: String, held: bool) -> bool {
    HELD.with_borrow_mut(|cache| {
        let entry = cache.entry(principal).or_insert(Held {
            held: None,
            asked: Instant::now(),
        });
        entry.asked = Instant::now();
        entry.held.replace(held) != Some(held)
    })
}

/// Show on the cards of the accounts that sign in as `principal` whether
/// they sign in with this computer's Kerberos sign-in.
fn show_device_sign_in(app: &AppWindow, principal: &str, held: bool) {
    let model = app.get_connected_accounts();
    for index in 0..model.row_count() {
        if let Some(mut account) = model.row_data(index)
            && account.device_account
            && account.username == principal
            && account.device_sign_in != held
        {
            account.device_sign_in = held;
            model.set_row_data(index, account);
        }
    }
}

/// Whether the app runs in a Flatpak, whose sandbox keeps the computer's
/// Kerberos tickets out of reach.
pub(crate) fn in_flatpak() -> bool {
    cfg!(feature = "flatpak") || std::path::Path::new("/.flatpak-info").exists()
}

/// The domain of an email address, which Autodiscover starts from.
pub(super) fn domain(email: &str) -> &str {
    email
        .trim()
        .rsplit_once('@')
        .map_or("", |(_, domain)| domain)
}

/// Fills in the web services address of an Exchange account whose form
/// left it blank, from Autodiscover, which asks before the password goes to
/// a site outside the address's domain. The message to show when it finds
/// none.
pub(super) async fn find_web_services(
    window: &slint::Weak<AppWindow>,
    args: &mut AddPasswordAccountArgs,
) -> Result<(), UiMessage> {
    if args.mail_protocol != MailProtocol::Exchange || !args.ews_url.trim().is_empty() {
        return Ok(());
    }
    let email = args.email.trim();
    let credentials = Credentials {
        user: match args.username.trim() {
            "" => email.to_owned(),
            username => username.to_owned(),
        },
        password: args.password.clone(),
    };
    let asking = window.clone();
    let email_domain = domain(email).to_owned();
    let confirm = move |site: String| -> Pin<Box<dyn Future<Output = bool> + Send>> {
        let (answer, answered) = oneshot::channel();
        let email_domain = email_domain.clone();
        let _ = asking.upgrade_in_event_loop(move |app| {
            // A question still open would go unanswered, which says no.
            ANSWER.set(Some(answer));
            let setup = app.global::<ExchangeSetup>();
            setup.set_question_domain(email_domain.into());
            setup.set_question_site(site.into());
            setup.set_question_open(true);
        });
        // A window that closed, or a question it couldn't ask, says no.
        Box::pin(async move { answered.await.unwrap_or(false) })
    };
    let found = autodiscover::discover(
        email,
        &credentials,
        &args.connection.trusted_certificate_pem,
        &confirm,
    )
    .await;
    match found {
        Ok(Some(found)) => {
            let url = found.ews_url.clone();
            args.ews_url = found.ews_url;
            let _ = window.upgrade_in_event_loop(move |app| {
                // The form shows where it signs in, and keeps the address
                // should that fail.
                app.set_ews_url(url.into());
                app.set_sync_status(UiMessage::plain("Signing in to Exchange…"));
            });
            Ok(())
        }
        Ok(None) => {
            tracing::warn!("no Exchange server was found for a new account");
            Err(UiMessage::detail(
                "No Exchange server was found for {}. Enter its server address.",
                domain(email),
            ))
        }
        Err(error) => Err(setup_failed(error)),
    }
}

/// What the form says when it couldn't add an account or save its changes. The
/// log gets a line too, since the form closes with its message.
pub(crate) fn setup_failed(error: impl std::fmt::Display) -> UiMessage {
    tracing::warn!(%error, "an account could not be set up");
    UiMessage::detail("Account setup failed: {}", error)
}

/// As [`setup_failed`], for the mail servers of an account with a password.
/// What Google said when it asked for an app password comes apart from the
/// text.
pub(crate) fn mail_setup_failed(error: CoreError) -> UiMessage {
    if let CoreError::AppPasswordNeeded { answer, for_smtp } = &error {
        tracing::warn!(%error, "an account could not be set up");
        return UiMessage::app_password_needed(answer, *for_smtp);
    }
    setup_failed(error)
}

/// Fills in `ews_url`, the web services address of an Exchange account that
/// signs in without a password, when its form left it blank, from
/// Autodiscover v2, which needs no sign-in. Once found, `next` says what
/// comes next. The message to show when it finds none.
async fn find_web_services_unsigned(
    window: &slint::Weak<AppWindow>,
    email: &str,
    trusted_certificate_pem: &str,
    ews_url: &mut String,
    next: UiMessage,
) -> Result<(), UiMessage> {
    if !ews_url.is_empty() {
        return Ok(());
    }
    let email = email.trim();
    match autodiscover::v2::discover(email, trusted_certificate_pem).await {
        Ok(Some(url)) => {
            ews_url.clone_from(&url);
            let _ = window.upgrade_in_event_loop(move |app| {
                // The form shows where it signs in, and keeps the address
                // should that fail.
                app.set_ews_url(url.into());
                app.set_sync_status(next);
            });
            Ok(())
        }
        Ok(None) => {
            tracing::warn!("no Exchange server was found for a new account");
            Err(UiMessage::detail(
                "No Exchange server was found for {}. Enter its server address.",
                domain(email),
            ))
        }
        Err(error) => Err(setup_failed(error)),
    }
}
