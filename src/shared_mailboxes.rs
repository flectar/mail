//! Shared mailboxes: Settings → Accounts adds a Microsoft 365 one to a work
//! or school Outlook account, or one its server shares to a JMAP account,
//! whose sign-in opens it (`flectar_mail_core::shared_mailboxes`).

use super::*;
use flectar_mail_core::shared_mailboxes::SharedMailboxRefusal;
use slint::SharedString;

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    ui_tasks: &UiSender<UiTaskUpdate>,
    opener: ExternalUrlOpener,
) {
    let weak = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    let ui_tasks = ui_tasks.clone();
    app.global::<SharedMailboxes>()
        .on_add(move |owner_id, address| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let ui = app.global::<SharedMailboxes>();
            if ui.get_adding() || app.get_oauth_in_progress() {
                return;
            }
            let (core, owner) = {
                let state = state.borrow();
                let Some(core) = state.core.clone() else {
                    return;
                };
                let owner = state
                    .connected_accounts
                    .iter()
                    .find(|account| account.id == i64::from(owner_id))
                    .map(|account| account.email.clone())
                    .unwrap_or_default();
                (core, owner)
            };
            ui.set_adding(true);
            ui.set_error(SharedString::default());
            let address = address.trim().to_owned();
            let weak = app.as_weak();
            let updates = ui_tasks.clone();
            let opener = opener.clone();
            let browser_app = weak.clone();
            runtime.spawn(async move {
                let mut asked = false;
                let result = core
                    .add_shared_mailbox(i64::from(owner_id), &address, |url| {
                        asked = true;
                        let _ = browser_app.upgrade_in_event_loop(|app| {
                            app.set_oauth_in_progress(true);
                            app.set_oauth_browser_error(false);
                            app.set_sync_status(UiMessage::plain(
                                "Complete sign-in in your browser, or choose Cancel here.",
                            ));
                        });
                        crate::oauth_browser::begin(browser_app, url, opener)
                    })
                    .await;
                if let Ok(Ok(account)) = &result {
                    let _ = updates
                        .send(UiTaskUpdate {
                            message: UiMessage::detail(
                                "Connected {}. Initial sync is running in the background.",
                                &account.email,
                            ),
                            accounts: core.load_account_snapshot().await.ok(),
                            account_removal: None,
                            calendar_connections: None,
                            carddav_connections: None,
                            calendar_error: None,
                            clear_account_form: false,
                            finishes_account_setup: false,
                            finishes_oauth: false,
                        })
                        .await;
                }
                let _ = weak.upgrade_in_event_loop(move |app| {
                    if asked {
                        app.set_oauth_in_progress(false);
                        app.set_oauth_authorization_url("".into());
                        app.set_oauth_browser_error(false);
                        app.set_sync_status(UiMessage::EMPTY);
                    }
                    show(&app, owner_id, &owner, &address, result);
                });
            });
        });
}

/// Closes the dialog once the shared mailbox is added, or says why it
/// wasn't.
fn show(
    app: &AppWindow,
    owner_id: i32,
    owner: &str,
    address: &str,
    result: Result<Result<Account, SharedMailboxRefusal>, String>,
) {
    let ui = app.global::<SharedMailboxes>();
    ui.set_adding(false);
    // Closed, or opened for another account, since.
    if ui.get_account_id() != owner_id {
        return;
    }
    let message = match result {
        Ok(Ok(_)) => {
            ui.set_account_id(-1);
            return;
        }
        Ok(Err(refusal)) => refusal_message(refusal, owner, address),
        Err(error) => UiMessage::detail("Could not add the shared mailbox: {}", error),
    };
    ui.set_error(translated(app, &message));
}

/// Why the shared mailbox at `address` wasn't added to the account `owner`.
fn refusal_message(refusal: SharedMailboxRefusal, owner: &str, address: &str) -> UiMessage {
    match refusal {
        SharedMailboxRefusal::NotAnAddress => {
            UiMessage::plain("Enter the shared mailbox's email address.")
        }
        SharedMailboxRefusal::NotWorkAccount => UiMessage::plain(
            "Only work or school Outlook accounts and JMAP accounts open shared mailboxes.",
        ),
        SharedMailboxRefusal::OwnAddress => {
            UiMessage::plain("That's this account's own address. Enter the shared mailbox's.")
        }
        SharedMailboxRefusal::AlreadyAdded => UiMessage::detail("{} is added already.", address),
        SharedMailboxRefusal::OtherAccount => UiMessage::detail(
            "{} is already an account on this device. Remove it first to add it as a shared mailbox.",
            address,
        ),
        SharedMailboxRefusal::NeedsSignIn => UiMessage::detail(
            "{} needs to sign in again first. Choose Reconnect on its card, then add the mailbox.",
            owner,
        ),
        SharedMailboxRefusal::NotOpened => UiMessage::arguments(
            "Microsoft signed in {} but didn't open {}. Check that it's the mailbox's main address, not an alias, and that this account has Full Access to it.",
            owner,
            address,
        ),
        SharedMailboxRefusal::Refused => UiMessage::detail(
            "Microsoft refused to open {}. Check the address, and that this account has Full Access to it.",
            address,
        ),
        SharedMailboxRefusal::NotShared(shared) if shared.is_empty() => UiMessage::arguments(
            "The server doesn't share a mailbox at {} with {}. Check the address, or ask the server's administrator to share it.",
            address,
            owner,
        ),
        SharedMailboxRefusal::NotShared(shared) => UiMessage::arguments(
            "The server doesn't share a mailbox at {} with this account. It shares {}.",
            address,
            shared.join(", "),
        ),
        SharedMailboxRefusal::CannotSend => UiMessage::detail(
            "The server shares {} with this account but doesn't let it send from that mailbox. Ask the server's administrator to allow sending from it.",
            address,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_refusal_names_the_mailbox_or_the_account_it_is_about() {
        let owner = "megan@contoso.test";
        let address = "sales@contoso.test";
        let english = |refusal| refusal_message(refusal, owner, address).english();
        assert_eq!(
            english(SharedMailboxRefusal::AlreadyAdded),
            "sales@contoso.test is added already."
        );
        assert!(english(SharedMailboxRefusal::OtherAccount).starts_with("sales@contoso.test "));
        assert!(english(SharedMailboxRefusal::NeedsSignIn).starts_with("megan@contoso.test "));
        assert!(english(SharedMailboxRefusal::NotOpened).starts_with(
            "Microsoft signed in megan@contoso.test but didn't open sales@contoso.test."
        ));
        assert!(english(SharedMailboxRefusal::Refused).contains("sales@contoso.test"));
        assert_eq!(
            english(SharedMailboxRefusal::NotShared(vec![
                "team@contoso.test".into(),
                "help@contoso.test".into()
            ])),
            "The server doesn't share a mailbox at sales@contoso.test with this account. It shares team@contoso.test, help@contoso.test."
        );
        assert!(
            english(SharedMailboxRefusal::NotShared(Vec::new())).starts_with(
                "The server doesn't share a mailbox at sales@contoso.test with megan@contoso.test."
            )
        );
        assert_eq!(
            english(SharedMailboxRefusal::CannotSend),
            "The server shares sales@contoso.test with this account but doesn't let it send from that mailbox. Ask the server's administrator to allow sending from it."
        );
    }
}
