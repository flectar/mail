//! Exchange Server accounts over Exchange Web Services (#809) in the account
//! forms: the Exchange choice, which only testers see until Exchange accounts
//! send and change their mail, and Autodiscover for a form that leaves the
//! server address blank.

use super::*;
use flectar_mail_core::exchange::Credentials;
use flectar_mail_core::exchange::autodiscover;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::oneshot;

thread_local! {
    /// Where the person's answer to the open question goes.
    static ANSWER: RefCell<Option<oneshot::Sender<bool>>> = const { RefCell::new(None) };
}

pub(super) fn install(app: &AppWindow) {
    let setup = app.global::<ExchangeSetup>();
    setup.set_available(std::env::var("FLECTAR_EXCHANGE").as_deref() == Ok("1"));
    setup.on_answer(|send| {
        if let Some(answer) = ANSWER.take() {
            let _ = answer.send(send);
        }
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
