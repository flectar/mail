//! Each window has its own search. Never delay local suggestions for the
//! network, move a highlighted local result, or open a browser from typing.
use super::*;
use flectar_mail_core::graph::directory;
use slint::{Model, ModelRc};
use std::collections::HashSet;

const ROWS: usize = 6;

pub(super) fn enabled(accounts: &ModelRc<AccountRow>, id: i32) -> bool {
    accounts
        .iter()
        .any(|row| row.id == id && row.directory_enabled)
}

fn append_unique(
    suggestions: &mut Vec<Address>,
    existing: &mut HashSet<String>,
    candidates: impl IntoIterator<Item = Address>,
) {
    for contact in candidates {
        if suggestions.len() == ROWS {
            break;
        }
        if existing.insert(contact.email.to_lowercase()) {
            suggestions.push(contact);
        }
    }
}

/// A field's recipients without the spaces around them, which the field itself leaves out.
fn trimmed(recipients: &str) -> String {
    let entries: Vec<_> = recipient_field::recipient_entries(recipients).collect();
    entries.join(", ")
}

/// The contacts suggested in a window, and the text of the field they were found for.
#[derive(Default)]
pub(super) struct Suggestions {
    contacts: Vec<Address>,
    recipients: String,
}

impl Suggestions {
    /// Whether they can stay on the screen until those for `recipients` are there. The rest of
    /// the field has to be the same, and what is typed only longer or shorter. A finished address
    /// needs no suggestions.
    fn can_stay_for(&self, recipients: &str, query: &str) -> bool {
        (recipients.starts_with(&self.recipients) || self.recipients.starts_with(recipients))
            && recipient_field::parse_address(query).is_err()
    }
}

impl ComposeSession {
    pub(super) fn clear_contacts(&self, ui: &ComposerUi<'_>) -> u64 {
        let ticket = self.contact_lookup.cancel();
        self.show_contacts(ui, Suggestions::default(), 0);
        ticket
    }

    fn show_contacts(&self, ui: &ComposerUi<'_>, found: Suggestions, local_count: usize) {
        apply_compose_contacts(ui, &found.contacts, local_count);
        ui.set_contact_suggestions_outdated(false);
        *self.suggestions.borrow_mut() = found;
    }

    /// The suggestion at `index`, unless it was found for another text than `recipients`.
    pub(super) fn suggested_contact(&self, index: usize, recipients: &str) -> Option<Address> {
        let suggestions = self.suggestions.borrow();
        (suggestions.recipients == trimmed(recipients))
            .then(|| suggestions.contacts.get(index).cloned())
            .flatten()
    }

    pub(super) fn search_contacts(self: &Rc<Self>, recipients: &str, account: i32, typed: bool) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let ui = host.ui();
        let query = compose_recipient_query(recipients);
        let (false, Some(core)) = (query.is_empty(), composers.core()) else {
            self.clear_contacts(&ui);
            return;
        };
        // An empty list for a moment would close the menu and open it again for each letter.
        let recipients = trimmed(recipients);
        let ticket = if typed && self.suggestions.borrow().can_stay_for(&recipients, &query) {
            ui.set_contact_suggestions_outdated(true);
            self.contact_lookup.cancel()
        } else {
            self.clear_contacts(&ui)
        };
        let mut existing = HashSet::new();
        for field in [ui.get_to(), ui.get_cc(), ui.get_bcc()] {
            for entry in recipient_field::recipient_entries(&field) {
                if let Ok(address) = recipient_field::parse_address(entry) {
                    existing.insert(address.email.to_lowercase());
                }
            }
        }
        let account_id = (account > 0).then_some(i64::from(account));
        let remote = typed && enabled(&ui.get_accounts(), account) && directory::searchable(&query);
        let weak = self.reference();
        let source = core.clone();
        let local_query = query.clone();
        let task = composers.runtime.spawn_task(async move {
            source
                .list_contacts(local_query, account_id, ROWS as i64)
                .await
        });
        self.contact_lookup.track(&task);
        let runtime = composers.runtime.clone();
        let _ = slint::spawn_local(async move {
            let local = task.await;
            let mut suggestions = Vec::new();
            {
                let Some(session) = weak.upgrade().filter(|s| s.contact_lookup.current(ticket))
                else {
                    return;
                };
                let Some(host) = session.host() else { return };
                let ui = host.ui();
                if ui.get_account_id() != account {
                    session.clear_contacts(&ui);
                    return;
                }
                match local {
                    Ok(Ok(found)) => append_unique(&mut suggestions, &mut existing, found),
                    Ok(Err(error)) => ui.set_notice(
                        UiMessage::detail("Could not load contacts: {}", error),
                        true,
                    ),
                    Err(_) => {
                        session.clear_contacts(&ui);
                        return;
                    }
                }
                let found = Suggestions {
                    contacts: suggestions.clone(),
                    recipients: recipients.clone(),
                };
                session.show_contacts(&ui, found, suggestions.len());
                if !remote || suggestions.len() >= ROWS || !enabled(&ui.get_accounts(), account) {
                    return;
                }
            }
            // Only the unfinished token ever leaves the device, never the
            // message, previous addressees or the contents of the other rows.
            let task = runtime.spawn_task(async move {
                tokio::time::sleep(company_directory::DEBOUNCE).await;
                core.account_preferences_core()
                    .search_company_directory(i64::from(account), &query)
                    .await
            });
            let Some(session) = weak.upgrade() else {
                task.abort();
                return;
            };
            session.contact_lookup.track(&task);
            drop(session);
            let Ok(Ok(matches)) = task.await else { return };
            let Some(session) = weak.upgrade().filter(|s| s.contact_lookup.current(ticket)) else {
                return;
            };
            let Some(host) = session.host() else { return };
            let ui = host.ui();
            if ui.get_account_id() != account || !enabled(&ui.get_accounts(), account) {
                return;
            }
            let local_count = suggestions.len();
            append_unique(
                &mut suggestions,
                &mut existing,
                matches.people.iter().map(company_directory::address),
            );
            if suggestions.len() > local_count {
                let found = Suggestions {
                    contacts: suggestions,
                    recipients,
                };
                session.show_contacts(&ui, found, local_count);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        kept_drafts_tests::with_core,
        tests::{Event, Setup, click_button, labelled, press_key, settle, setup_with_events},
    };
    use super::*;
    use slint::platform::Key;

    /// A new message with the cursor in To, and a few contacts to suggest. An answer comes only
    /// when the test asks for it.
    struct Typing {
        setup: Setup,
        events: std::sync::mpsc::Receiver<Event>,
    }

    impl Typing {
        fn new() -> Self {
            let (setup, events) = setup_with_events();
            let (setup, core) = with_core(setup);
            let contacts = [("John", "john"), ("Joan", "joan"), ("Jill", "jill")];
            setup
                ._runtime
                .block_on(core.file_core().db.write(move |conn| {
                    for (name, user) in contacts {
                        let contact = Address {
                            name: Some(name.into()),
                            email: format!("{user}@example.com"),
                        };
                        flectar_mail_core::db::repo::contacts::harvest(conn, 1, &contact, true, 1)?;
                    }
                    Ok(())
                }))
                .unwrap();
            let window = setup.app.window();
            window.set_size(slint::PhysicalSize::new(1400, 900));
            setup.app.invoke_open_compose("".into());
            settle(window);
            Self { setup, events }
        }

        fn ui(&self) -> ComposerUi<'_> {
            self.setup.app.global()
        }

        fn key(&self, key: impl Into<slint::SharedString>) {
            press_key(self.setup.app.window(), key);
            settle(self.setup.app.window());
        }

        /// Lets the search finish, without the interface hearing of it yet.
        fn search(&self) {
            self.setup
                ._runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(100)).await });
        }

        fn deliver(&self) {
            self.events.try_iter().for_each(|event| event());
            settle(self.setup.app.window());
        }

        /// Waits for the suggestions for the text of now, of which there have to be some.
        fn answer(&self) {
            for _ in 0..100 {
                self.search();
                self.deliver();
                // Nothing is outdated either before the first answer, when nothing is suggested.
                if !self.ui().get_contact_suggestions_outdated() && !self.suggested().is_empty() {
                    return;
                }
            }
            panic!("no answer");
        }

        fn suggested(&self) -> Vec<String> {
            let mut names: Vec<_> = self
                .ui()
                .get_contact_suggestions()
                .iter()
                .map(|row| row.name.to_string())
                .collect();
            names.sort();
            names
        }

        fn menu_shows(&self, name: &str) -> bool {
            labelled(self.setup.app.window(), &format!("Select {name}")).is_some()
        }
    }

    #[test]
    fn suggestions_for_an_earlier_text_stay_but_cannot_be_taken() {
        let typing = Typing::new();
        typing.key("j");
        assert!(typing.suggested().is_empty());
        typing.answer();
        typing.key("o");
        assert_eq!(typing.suggested(), ["Jill", "Joan", "John"]);
        assert!(typing.menu_shows("Jill"), "the menu closed between letters");

        // A click does nothing, and the menu stays for the suggestions to come.
        click_button(typing.setup.app.window(), "Select Jill");
        settle(typing.setup.app.window());
        assert_eq!(typing.ui().get_to(), "jo");
        assert!(typing.menu_shows("Jill"));
        for index in 0..3 {
            assert_eq!(typing.ui().invoke_select_contact(index, "jo".into()), "jo");
        }
        typing.answer();
        assert_eq!(typing.suggested(), ["Joan", "John"]);
        assert!(!typing.menu_shows("Jill"));

        // Return makes a chip of what is typed, as without suggestions.
        typing.key("a");
        assert_eq!(typing.suggested(), ["Joan", "John"]);
        typing.key(Key::Return);
        assert_eq!(typing.ui().get_to(), "joa");
        assert!(typing.suggested().is_empty());

        // Once they fit, Return takes the first.
        for letter in ["j", "o", "h"] {
            typing.key(letter);
        }
        typing.answer();
        assert_eq!(typing.suggested(), ["John"]);
        typing.key(Key::Return);
        assert_eq!(typing.ui().get_to(), "joa, John <john@example.com>, ");
        assert!(typing.suggested().is_empty());
    }

    #[test]
    fn tab_goes_on_while_the_suggestions_are_for_an_earlier_text() {
        let typing = Typing::new();
        typing.key("j");
        typing.answer();
        typing.key("o");
        assert!(typing.menu_shows("John"));
        typing.key(Key::Tab);
        assert_eq!(typing.ui().get_to(), "jo");
        assert!(!typing.menu_shows("John"));
    }

    #[test]
    fn an_empty_field_and_a_finished_address_close_the_suggestions_at_once() {
        let typing = Typing::new();
        typing.key("j");
        typing.answer();
        assert!(typing.menu_shows("John"));
        typing.key(Key::Backspace);
        assert!(typing.suggested().is_empty());
        assert!(!typing.menu_shows("John"));

        for letter in ["j", "o"] {
            typing.key(letter);
        }
        typing.answer();
        assert!(typing.menu_shows("John"));
        for letter in ["@", "x", ".", "d", "e"] {
            typing.key(letter);
        }
        assert_eq!(typing.ui().get_to(), "jo@x.de");
        assert!(typing.suggested().is_empty());
        assert!(!typing.menu_shows("John"));
    }

    #[test]
    fn an_answer_for_an_earlier_text_is_dropped() {
        let typing = Typing::new();
        typing.key("j");
        typing.answer();
        typing.key("o");
        typing.search();
        // The answer for "jo" is there, but the next letter comes first.
        press_key(typing.setup.app.window(), "a");
        typing.deliver();
        assert_eq!(typing.suggested(), ["Jill", "Joan", "John"]);
        assert!(typing.ui().get_contact_suggestions_outdated());
        typing.answer();
        assert_eq!(typing.suggested(), ["Joan"]);
    }

    #[test]
    fn suggestions_stay_only_while_the_same_entry_is_typed() {
        let found = |recipients: &str| Suggestions {
            contacts: Vec::new(),
            recipients: trimmed(recipients),
        };
        let stay = |before: &str, now: &str| {
            let query = compose_recipient_query(now);
            found(before).can_stay_for(&trimmed(now), &query)
        };
        assert!(stay("jo", "joh"));
        assert!(stay("joh", "jo "));
        assert!(stay("a@example.com, jo", "a@example.com,  joh"));
        assert!(!stay("jo", "ma"));
        assert!(!stay("a@example.com, jo", "b@example.com, joh"));
        assert!(!stay("jo@example.co", "jo@example.com"));
    }

    fn address(email: &str) -> Address {
        Address {
            name: None,
            email: email.into(),
        }
    }
    #[test]
    fn local_results_keep_their_positions_and_win_over_duplicates() {
        let mut existing = HashSet::from(["added@test.dev".to_owned()]);
        let mut suggestions = vec![];
        append_unique(&mut suggestions, &mut existing, [address("Local@test.dev")]);
        append_unique(
            &mut suggestions,
            &mut existing,
            [
                address("ADDED@test.dev"),
                address("local@test.dev"),
                address("new@test.dev"),
            ],
        );
        assert_eq!(suggestions.len(), 2);
        assert_eq!(suggestions[0].email, "Local@test.dev");
        assert_eq!(suggestions[1].email, "new@test.dev");
        append_unique(
            &mut suggestions,
            &mut existing,
            (0..12).map(|i| address(&format!("{i}@test.dev"))),
        );
        assert_eq!(suggestions.len(), ROWS);
    }
}
