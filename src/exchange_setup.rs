//! Exchange Server accounts over Exchange Web Services (#809) in the account
//! forms: the Exchange choice, which only testers see for now, Autodiscover
//! for a form that leaves the server address blank, and the sign-in through
//! the organization's sign-in page.

use super::*;
use flectar_mail_core::exchange::Credentials;
use flectar_mail_core::exchange::autodiscover;
use flectar_mail_core::models::AddExchangeOAuthArgs;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::oneshot;

thread_local! {
    /// Where the person's answer to the open question goes.
    static ANSWER: RefCell<Option<oneshot::Sender<bool>>> = const { RefCell::new(None) };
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
    setup.on_answer(|send| {
        if let Some(answer) = ANSWER.take() {
            let _ = answer.send(send);
        }
    });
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
            let added = match find_web_services_unsigned(&window, &mut args).await {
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
                    .map_err(|error| UiMessage::detail("Account setup failed: {}", error))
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
        Ok(None) => Err(UiMessage::detail(
            "No Exchange server was found for {}. Enter its server address.",
            domain(email),
        )),
        Err(error) => Err(UiMessage::detail("Account setup failed: {}", error)),
    }
}

/// Fills in the web services address of an Exchange account that signs in
/// through its organization's sign-in page, when its form left it blank,
/// from Autodiscover v2, which needs no sign-in. The message to show when
/// it finds none.
async fn find_web_services_unsigned(
    window: &slint::Weak<AppWindow>,
    args: &mut AddExchangeOAuthArgs,
) -> Result<(), UiMessage> {
    if !args.ews_url.is_empty() {
        return Ok(());
    }
    let email = args.email.trim();
    match autodiscover::v2::discover(email, &args.connection.trusted_certificate_pem).await {
        Ok(Some(url)) => {
            args.ews_url = url.clone();
            let _ = window.upgrade_in_event_loop(move |app| {
                // The form shows where it signs in, and keeps the address
                // should that fail.
                app.set_ews_url(url.into());
                app.set_sync_status(UiMessage::plain(
                    "Finding your organization's sign-in page…",
                ));
            });
            Ok(())
        }
        Ok(None) => Err(UiMessage::detail(
            "No Exchange server was found for {}. Enter its server address.",
            domain(email),
        )),
        Err(error) => Err(UiMessage::detail("Account setup failed: {}", error)),
    }
}
