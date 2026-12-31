//! The card in About in Settings that offers news about Flectar Mail by
//! email. The core asks flectar.com for it
//! ([`flectar_mail_core::product_news`]), and this device's settings keep the
//! address, so the card can say where the news goes.

use super::*;
use crate::notifications::Route;
use flectar_mail_core::display;
use flectar_mail_core::product_news::{NewsError, address, ask};
use std::future::Future;

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    install_with(
        app,
        state,
        runtime,
        |address| async move { ask(&address).await },
    );
}

/// [`install`] with what asks flectar.com, or a test's stand-in.
fn install_with<Asked>(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    ask: impl Fn(String) -> Asked + 'static,
) where
    Asked: Future<Output = Result<(), NewsError>> + Send + 'static,
{
    let news = app.global::<ProductNews>();
    // Where people agree to what the app sends before they use it, as on
    // HarmonyOS, an address for news isn't part of that.
    news.set_offered(!app.get_privacy_consent_withdrawable());

    let window = app.as_weak();
    let (held, handle) = (Rc::clone(state), runtime.clone());
    news.on_subscribe(move |typed| {
        let Some(app) = window.upgrade() else {
            return;
        };
        let news = app.global::<ProductNews>();
        if news.get_sending() {
            return;
        }
        let Some(address) = address(&typed).map(str::to_owned) else {
            news.set_problem(NewsProblem::Address);
            return;
        };
        news.set_problem(NewsProblem::None);
        news.set_sending(true);
        let core = held.borrow().core.clone();
        let asked = ask(address.clone());
        let window = window.clone();
        handle.spawn(async move {
            let answer = asked.await;
            if answer.is_ok() {
                keep(core, address.clone()).await;
            }
            let _ = window.upgrade_in_event_loop(move |app| answered(&app, &address, answer));
        });
    });

    let window = app.as_weak();
    news.on_edited(move || {
        if let Some(app) = window.upgrade() {
            app.global::<ProductNews>().set_problem(NewsProblem::None);
        }
    });

    let window = app.as_weak();
    let (held, handle) = (Rc::clone(state), runtime.clone());
    news.on_use_another(move || {
        if let Some(app) = window.upgrade() {
            show_address(&app, "");
            handle.spawn(keep(held.borrow().core.clone(), String::new()));
        }
    });

    let window = app.as_weak();
    let held = Rc::clone(state);
    news.on_open_inbox(move || {
        if let Some(app) = window.upgrade() {
            open_inbox(&app, &held);
        }
    });
}

/// Saves where the news goes, or with an empty address that it goes nowhere.
async fn keep(core: Option<CoreMailSource>, address: String) {
    if let Some(core) = core
        && let Err(error) = core.set_news_address(address).await
    {
        tracing::warn!(%error, "could not save where the news goes");
    }
}

/// What flectar.com said to `address`.
fn answered(app: &AppWindow, address: &str, answer: Result<(), NewsError>) {
    let news = app.global::<ProductNews>();
    news.set_sending(false);
    match answer {
        Ok(()) => {
            show_address(app, address);
            news.set_just_asked(true);
        }
        Err(NewsError::Address) => news.set_problem(NewsProblem::Address),
        Err(NewsError::Unreachable) => news.set_problem(NewsProblem::Unreachable),
    }
}

/// Shows that the news goes to `address`, or offers it again if that is
/// empty.
pub(super) fn show_address(app: &AppWindow, address: &str) {
    let news = app.global::<ProductNews>();
    if news.get_address() != address {
        news.set_address(address.into());
        news.set_just_asked(false);
    }
    news.set_inbox_here(account_with(app, address).is_some());
}

/// The window lists other accounts, whose addresses the card offers.
pub(super) fn accounts_changed(app: &AppWindow) {
    let news = app.global::<ProductNews>();
    let mut own: Vec<slint::SharedString> = Vec::new();
    for account in app.get_connected_accounts().iter() {
        // A shared mailbox is not the user's own. Its address can be typed.
        if account.opened_with.is_empty()
            && address(&account.email).is_some()
            && !own.contains(&account.email)
        {
            own.push(account.email);
        }
    }
    for address in &mut own {
        *address = display::address(address).as_ref().into();
    }
    if !news.get_own_addresses().iter().eq(own.iter().cloned()) {
        news.set_own_addresses(ModelRc::new(VecModel::from(own)));
    }
    news.set_inbox_here(account_with(app, &news.get_address()).is_some());
}

/// The account in this app that `address` belongs to.
fn account_with(app: &AppWindow, address: &str) -> Option<i64> {
    app.get_connected_accounts()
        .iter()
        .find(|account| !address.is_empty() && account.email.eq_ignore_ascii_case(address))
        .map(|account| account.id.into())
}

/// Shows the inbox where the link arrives, and looks for it at once.
fn open_inbox(app: &AppWindow, state: &Rc<RefCell<InboxState>>) {
    let address = app.global::<ProductNews>().get_address();
    let Some(account_id) = account_with(app, &address) else {
        return;
    };
    app.invoke_show_mail_list();
    crate::notifications::ui::reveal(
        app,
        state,
        Route {
            account_id,
            thread_id: None,
            message_id: None,
            event: None,
        },
    );
    app.invoke_check_mail_in_view();
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;
    use crate::reader_window_tests::{Inbox, inbox_with_events, until};

    fn account(id: i32, email: &str, opened_with: &str) -> AccountRow {
        AccountRow {
            id,
            email: email.into(),
            opened_with: opened_with.into(),
            ..AccountRow::default()
        }
    }

    fn list(app: &AppWindow, accounts: Vec<AccountRow>) {
        app.set_connected_accounts(ModelRc::new(VecModel::from(accounts)));
        accounts_changed(app);
    }

    fn saved(inbox: &Inbox) -> String {
        let core = inbox.core.file_core();
        let settings = inbox.runtime.block_on(core.get_settings());
        settings.unwrap().news_address
    }

    #[test]
    fn the_card_offers_the_users_own_addresses_once_each() {
        let (inbox, _events) = inbox_with_events();
        let app = &inbox.app;
        let news = app.global::<ProductNews>();
        list(
            app,
            vec![
                account(1, "ada@example.com", ""),
                account(2, "team@example.com", "ada@example.com"),
                account(3, "ada@example.com", ""),
                account(4, "ada@localhost", ""),
                account(5, "ada@example.org", ""),
            ],
        );
        let own = news.get_own_addresses();
        assert_eq!(
            own.iter().collect::<Vec<_>>(),
            ["ada@example.com", "ada@example.org"]
        );
        // The same addresses again leave the list, and what is typed over it.
        list(
            app,
            vec![
                account(1, "ada@example.com", ""),
                account(5, "ada@example.org", ""),
            ],
        );
        assert!(news.get_own_addresses() == own);
        // One from right to left has the marks that keep its parts in order.
        list(app, vec![account(1, "דנה@example.com", "")]);
        let own = news.get_own_addresses().row_data(0).unwrap();
        assert_eq!(own, *display::address("דנה@example.com"));
        assert_ne!(own, "דנה@example.com");
    }

    #[test]
    fn the_card_follows_what_flectar_com_says_and_the_settings_keep_the_address() {
        let (inbox, events) = inbox_with_events();
        let (app, state) = (&inbox.app, &inbox.state);
        let news = app.global::<ProductNews>();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let answers = Arc::new(Mutex::new(vec![
            Ok(()),
            Err(NewsError::Address),
            Err(NewsError::Unreachable),
        ]));
        let (kept, next) = (Arc::clone(&asked), Arc::clone(&answers));
        install_with(app, state, inbox.runtime.handle(), move |address| {
            kept.lock().unwrap().push(address);
            let answer = next.lock().unwrap().pop().unwrap();
            async move { answer }
        });
        assert!(news.get_offered());
        list(app, vec![account(1, "fixture@example.test", "")]);

        // Nothing leaves the device for what is no address.
        news.invoke_subscribe("ada".into());
        assert_eq!(news.get_problem(), NewsProblem::Address);
        assert!(!news.get_sending() && asked.lock().unwrap().is_empty());
        news.invoke_edited();
        assert_eq!(news.get_problem(), NewsProblem::None);

        for problem in [NewsProblem::Unreachable, NewsProblem::Address] {
            news.invoke_subscribe("ada@example.com".into());
            assert!(news.get_sending());
            assert_eq!(news.get_problem(), NewsProblem::None);
            until(&inbox, &events, || !news.get_sending());
            assert_eq!(news.get_problem(), problem);
            assert_eq!(
                (news.get_address().as_str(), saved(&inbox).as_str()),
                ("", "")
            );
        }

        // Any case of an account's address is that account's inbox.
        news.invoke_subscribe(" Fixture@example.test ".into());
        news.invoke_subscribe("twice@example.com".into());
        until(&inbox, &events, || !news.get_sending());
        assert_eq!(news.get_problem(), NewsProblem::None);
        assert_eq!(news.get_address(), "Fixture@example.test");
        assert!(news.get_just_asked() && news.get_inbox_here());
        assert_eq!(saved(&inbox), "Fixture@example.test");
        assert_eq!(
            *asked.lock().unwrap(),
            ["ada@example.com", "ada@example.com", "Fixture@example.test"]
        );

        // The saved settings come back to the window as they are, which is
        // no news, and without the account there is no inbox to go to.
        show_address(app, "Fixture@example.test");
        assert!(news.get_just_asked());
        list(app, vec![account(2, "ada@example.com", "")]);
        assert!(!news.get_inbox_here());

        news.invoke_use_another();
        assert_eq!(news.get_address(), "");
        assert!(!news.get_just_asked());
        until(&inbox, &events, || saved(&inbox).is_empty());
    }

    #[test]
    fn a_host_with_a_consent_to_withdraw_offers_no_news() {
        let (inbox, _events) = inbox_with_events();
        let (app, state) = (&inbox.app, &inbox.state);
        app.set_privacy_consent_withdrawable(true);
        install_with(app, state, inbox.runtime.handle(), |_| async { Ok(()) });
        assert!(!app.global::<ProductNews>().get_offered());
    }

    #[test]
    fn go_to_inbox_shows_the_accounts_list_and_checks_for_the_link() {
        let (inbox, _events) = inbox_with_events();
        let (app, state) = (&inbox.app, &inbox.state);
        install_with(app, state, inbox.runtime.handle(), |_| async { Ok(()) });
        let (window, held, handle) = (
            app.as_weak(),
            Rc::clone(state),
            inbox.runtime.handle().clone(),
        );
        app.on_select_scope(move |scope| {
            let scope = scope.parse().unwrap();
            mail_view_model::choose_mailbox(&window.unwrap(), &held, &handle, scope).unwrap();
        });
        let checks = Rc::new(Cell::new(0));
        let counted = Rc::clone(&checks);
        app.on_check_mail_in_view(move || counted.set(counted.get() + 1));
        list(app, vec![account(1, "fixture@example.test", "")]);
        state.borrow_mut().scope = Scope::Unified(StandardMailbox::Archive);
        let news = app.global::<ProductNews>();

        // An address of no account here has no inbox to show.
        app.invoke_open_settings();
        show_address(app, "ada@example.com");
        news.invoke_open_inbox();
        assert_eq!(app.get_active_view(), "settings");
        assert_eq!(checks.get(), 0);

        show_address(app, "fixture@example.test");
        news.invoke_open_inbox();
        assert_eq!(app.get_active_view(), "mail");
        assert_eq!(app.get_mail_compact_page(), "list");
        let account_inbox = Scope::Account {
            account_id: 1,
            mailbox: StandardMailbox::Inbox,
        };
        assert_eq!(state.borrow().scope, account_inbox);
        assert_eq!(checks.get(), 1);
    }
}
