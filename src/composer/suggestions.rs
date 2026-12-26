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

impl ComposeSession {
    pub(super) fn clear_contacts(&self, ui: &ComposerUi<'_>) -> u64 {
        let ticket = self.contact_lookup.cancel();
        self.contacts.borrow_mut().clear();
        apply_compose_contacts(ui, &[], 0);
        ticket
    }

    pub(super) fn search_contacts(self: &Rc<Self>, recipients: &str, account: i32, typed: bool) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let ui = host.ui();
        let ticket = self.clear_contacts(&ui);
        let query = compose_recipient_query(recipients);
        let (false, Some(core)) = (query.is_empty(), composers.core()) else {
            return;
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
                    return;
                }
                match local {
                    Ok(Ok(found)) => append_unique(&mut suggestions, &mut existing, found),
                    Ok(Err(error)) => ui.set_notice(
                        UiMessage::detail("Could not load contacts: {}", error),
                        true,
                    ),
                    Err(_) => return,
                }
                *session.contacts.borrow_mut() = suggestions.clone();
                apply_compose_contacts(&ui, &suggestions, suggestions.len());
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
                *session.contacts.borrow_mut() = suggestions;
                apply_compose_contacts(&ui, &session.contacts.borrow(), local_count);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
