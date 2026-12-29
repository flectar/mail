//! Saving the sender of the open message, or anyone it went to, to contacts
//! in one step, from the message's menu, the menu of its sender, or the menu
//! of someone in its details. Their name and address become a contact of
//! the message's account (`Core::add_contact_from_message`), and once they
//! are saved the same menus open their contact in Contacts.

use super::*;
use std::collections::{HashMap, HashSet};
use std::future::Future;

struct Controller {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

/// The people of the message a reader shows who can be saved, as the menus
/// save them.
#[derive(Clone)]
struct Shown {
    account_id: i64,
    /// The sender's address, when they can be saved.
    sender: Option<String>,
    /// The address of everyone who can be saved, the sender first, once
    /// each.
    addresses: Vec<String>,
    /// The same addresses in lowercase.
    offered: HashSet<String>,
    /// The saved contact of each of them that has one, once it is found, by
    /// the address in lowercase.
    contacts: HashMap<String, i64>,
    /// The latest look at which of them are saved (`next_lookup`). What an
    /// earlier one finds is out of date.
    lookup: u64,
}

impl Shown {
    /// The saved contact that has `address`, if it is found.
    fn contact(&self, address: &str) -> Option<i64> {
        self.contacts
            .get(&address.trim().to_ascii_lowercase())
            .copied()
    }

    /// Whether `address` is one of the people who can be saved.
    fn offers(&self, address: &str) -> bool {
        self.offered.contains(&address.trim().to_ascii_lowercase())
    }

    /// Keep `contacts` as what they are saved as, if look `lookup` found
    /// them and none has begun since.
    fn found(&mut self, lookup: u64, contacts: HashMap<String, i64>) -> bool {
        if lookup != self.lookup {
            return false;
        }
        self.contacts = contacts;
        true
    }
}

/// `addresses` once each, whatever their case, in the order they come, and
/// the same in lowercase.
fn once_each(addresses: impl IntoIterator<Item = String>) -> (Vec<String>, HashSet<String>) {
    let mut offered = HashSet::new();
    let addresses = addresses
        .into_iter()
        .filter(|address| offered.insert(address.to_ascii_lowercase()))
        .collect();
    (addresses, offered)
}

thread_local! {
    static CONTROLLER: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
    /// The people of the message each reader shows, while any can be saved.
    static SHOWN: PerReader<Shown> = const { PerReader::new() };
    /// The last look at which people are saved, in any reader.
    static LOOKUPS: Cell<u64> = const { Cell::new(0) };
}

/// A look at which people are saved, after every one before it.
fn next_lookup() -> u64 {
    LOOKUPS.with(|lookups| {
        let lookup = lookups.get() + 1;
        lookups.set(lookup);
        lookup
    })
}

fn controller() -> Option<Rc<Controller>> {
    CONTROLLER.with(|slot| slot.borrow().clone())
}

fn shown(key: ReaderKey) -> Option<Shown> {
    SHOWN.with(|shown| shown.get(key))
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    CONTROLLER.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(Controller {
            app: app.as_weak(),
            state: Rc::clone(state),
            runtime: runtime.clone(),
        }));
    });
    attach(&ReaderRef::main(app));
}

/// Save someone of the message a reader shows, or open their contact.
pub(super) fn attach(reader: &ReaderRef) {
    reader
        .global::<SectionsUi>()
        .set_contacts(reader.app().global::<SectionsUi>().get_contacts());
    let ui = reader.global::<SenderContact>();
    let host = reader.host();
    ui.on_add(move |name, address| {
        if host.upgrade().is_some()
            && let Some(controller) = controller()
        {
            controller.add(&host, &name, &address);
        }
    });
    let host = reader.host();
    ui.on_open(move |address| open(&host, &address));
}

/// The addresses of the user's own accounts, who are never someone to save.
pub(super) fn own_addresses() -> Vec<String> {
    controller()
        .map(|controller| {
            controller
                .state
                .borrow()
                .connected_accounts
                .iter()
                .map(|account| account.email.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Offer to save the people of the message the reader shows, as its
/// details list them, and find which of them are saved already. No one is
/// offered when it is `withheld`.
pub(super) fn project(reader: &ReaderRef, email: &MailMessage, withheld: bool, own: &[String]) {
    let sender = sender_offered(email, withheld, own).then(|| email.address.trim().to_owned());
    let recipients = email
        .to_people
        .iter()
        .chain(&email.cc_people)
        .map(|person| person.email.trim().to_owned())
        .filter(|address| offered(address, withheld, own));
    let (addresses, offered) = once_each(sender.clone().into_iter().chain(recipients));
    if addresses.is_empty() {
        clear(reader);
        return;
    }
    let key = reader.key();
    // People shown again keep what was found of them while they are looked
    // up again, so the menus don't change under the pointer.
    let mut contacts = shown(key)
        .filter(|shown| shown.account_id == email.account_id)
        .map(|shown| shown.contacts)
        .unwrap_or_default();
    contacts.retain(|address, _| offered.contains(address));
    let people = Shown {
        account_id: email.account_id,
        sender,
        addresses,
        offered,
        contacts,
        lookup: 0,
    };
    show(reader, &people);
    SHOWN.with(|shown| shown.set(key, people));
    if let Some(controller) = controller() {
        controller.look_up(&reader.host());
    }
}

/// The reader shows no message, or one with no one who can be saved.
pub(super) fn clear(reader: &ReaderRef) {
    SHOWN.with(|shown| shown.remove(reader.key()));
    let ui = reader.global::<SenderContact>();
    ui.set_available(false);
    ui.set_saved(false);
}

/// A reader's window closed.
#[cfg(desktop)]
pub(super) fn forget(key: ReaderKey) {
    SHOWN.with(|shown| shown.remove(key));
}

/// The contacts changed: the people shown may be saved now, or no longer.
pub(super) fn refresh() {
    let Some(controller) = controller() else {
        return;
    };
    for key in SHOWN.with(PerReader::keys) {
        if let Some(host) = key.host(&controller.app) {
            controller.look_up(&host);
        }
    }
}

/// Whether someone a message is from or to can be saved as a contact: the
/// message isn't `withheld`, as a draft is, and they are someone else, with
/// an address a contact can keep.
pub(super) fn offered(address: &str, withheld: bool, own: &[String]) -> bool {
    let address = address.trim();
    !withheld
        && flectar_mail_core::carddav::vcard::usable_email(address)
        && !own
            .iter()
            .any(|own| own.trim().eq_ignore_ascii_case(address))
}

/// Whether the sender of a message can be saved: as `offered` has it, and
/// the message isn't one the user sent.
pub(super) fn sender_offered(email: &MailMessage, withheld: bool, own: &[String]) -> bool {
    !email.is_outgoing && offered(&email.address, withheld, own)
}

/// Whether a reader shows `email` itself, not the list's row that stands in
/// for it while its conversation loads. A row can name several people as
/// one, as "Ada, Grace +2" with Ada's address alone, so no one is offered
/// from it.
pub(super) fn loaded(reader: &ReaderRef, email: &MailMessage) -> bool {
    controller().is_some_and(|controller| {
        shows_loaded(
            crate::reader_host::shown_conversation_message(&controller.state, reader.key()),
            email.id,
        )
    })
}

/// Whether the message shown, `shown`, is the one its conversation has
/// `loaded` (`reader_host::shown_conversation_message`).
fn shows_loaded(loaded: Option<i64>, shown: i32) -> bool {
    loaded == Some(i64::from(shown))
}

/// Show in the reader which of its people are saved: the sender, for the
/// message's menus, and everyone in its details.
fn show(reader: &ReaderRef, people: &Shown) {
    let ui = reader.global::<SenderContact>();
    ui.set_available(people.sender.is_some());
    ui.set_saved(
        people
            .sender
            .as_deref()
            .is_some_and(|sender| people.contact(sender).is_some()),
    );
    let saved =
        |person: &MessagePerson| person.offered && people.contact(&person.address).is_some();
    let reader_ui = reader.ui();
    let mut details = reader_ui.get_selected_details();
    for list in [&details.to, &details.cc] {
        for row in 0..list.row_count() {
            if let Some(mut person) = list.row_data(row)
                && person.saved != saved(&person)
            {
                person.saved = !person.saved;
                list.set_row_data(row, person);
            }
        }
    }
    if details.from.saved != saved(&details.from) {
        details.from.saved = !details.from.saved;
        reader_ui.set_selected_details(details);
    }
}

/// Look `lookup` found `contacts` of the people a reader shows: show them,
/// unless a newer look has begun since.
fn found(reader: &ReaderRef, lookup: u64, contacts: HashMap<String, i64>) {
    let people = SHOWN.with(|shown| {
        shown.with(reader.key(), |people| {
            let people = people?;
            people.found(lookup, contacts).then(|| people.clone())
        })
    });
    if let Some(people) = people {
        show(reader, &people);
    }
}

/// Contacts, on the contact of someone a reader shows, in the main window.
fn open(host: &ReaderHost, address: &str) {
    let Some(reader) = host.upgrade() else {
        return;
    };
    if !reader.global::<SectionsUi>().get_contacts() {
        return;
    }
    let Some(id) = shown(host.key()).and_then(|people| people.contact(address)) else {
        return;
    };
    let Ok(id) = i32::try_from(id) else {
        return;
    };
    reader.raise_main();
    reader.app().invoke_show_contact(id, address.trim().into());
}

impl Controller {
    fn core(&self) -> Option<CoreMailSource> {
        self.state.borrow().core.clone()
    }

    /// Find which of the people a reader shows are saved contacts, in one
    /// look, which outdates any before it.
    fn look_up(&self, host: &ReaderHost) {
        let Some(core) = self.core() else {
            return;
        };
        let lookup = next_lookup();
        let addresses = SHOWN.with(|shown| {
            shown.with(host.key(), |people| {
                let people = people?;
                people.lookup = lookup;
                Some((people.account_id, people.addresses.clone()))
            })
        });
        let Some((account_id, addresses)) = addresses else {
            return;
        };
        self.spawn(
            host,
            async move { core.saved_contacts_with(account_id, addresses).await },
            move |reader, result| {
                if let Ok(contacts) = result {
                    found(&reader, lookup, contacts);
                }
            },
        );
    }

    /// Save someone a reader shows as a contact of the message's account.
    fn add(&self, host: &ReaderHost, name: &str, address: &str) {
        let (Some(people), Some(core)) = (shown(host.key()), self.core()) else {
            return;
        };
        if !people.offers(address) || people.contact(address).is_some() {
            return;
        }
        let name = name.to_owned();
        let address = address.trim().to_owned();
        self.spawn(
            host,
            async move {
                core.add_contact_from_message(people.account_id, &name, &address)
                    .await
            },
            |reader, result| match result {
                Ok(_) => {
                    // A concurrent save may have found an existing card without
                    // emitting an update. Resolve each reader in its own account.
                    refresh();
                    crate::undo::tell(reader.app(), UiMessage::plain("Saved to contacts."));
                }
                Err(error) => crate::undo::tell(
                    reader.app(),
                    UiMessage::detail("Could not save contact: {}", error),
                ),
            },
        );
    }

    /// Run `work` on the runtime and `apply` its result to the reader on the
    /// UI thread, while its window is open.
    fn spawn<T: Send + 'static>(
        &self,
        host: &ReaderHost,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
        apply: impl FnOnce(ReaderRef, Result<T, String>) + 'static,
    ) {
        let host = host.clone();
        let task = self.runtime.spawn(work);
        let abort = task.abort_handle();
        if slint::spawn_local(async move {
            let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
            if let Some(reader) = host.upgrade() {
                apply(reader, result);
            }
        })
        .is_err()
        {
            abort.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Shown, next_lookup, offered, once_each, shows_loaded};
    use std::collections::HashMap;

    #[cfg(desktop)]
    #[test]
    fn adding_a_sender_saves_the_contact_even_when_contacts_is_hidden() {
        use crate::reader_window_tests::{inbox_with_events, list, show_in_main, until};
        use crate::{ReaderRef, Scope, SectionsUi, SenderContact};
        use slint::ComponentHandle;

        let (inbox, events) = inbox_with_events();
        let app = &inbox.app;
        super::install(app, &inbox.state, inbox.runtime.handle());
        app.global::<SectionsUi>().set_contacts(false);
        let row = list(&inbox, Scope::UNIFIED_INBOX);
        show_in_main(&inbox, &row, 1);
        let reader = ReaderRef::main(app);
        let address = reader.ui().get_selected_details().from.address;
        assert_eq!(address, "sender@example.test");
        let sender = app.global::<SenderContact>();
        assert!(sender.get_available() && !sender.get_saved());
        sender.invoke_add(reader.ui().get_selected_sender(), address.clone());
        until(&inbox, &events, || sender.get_saved());
        let lookup = inbox
            .core
            .saved_contacts_with(row.account_id, vec![address.to_string()]);
        let saved = inbox.runtime.block_on(lookup).unwrap();
        assert!(saved.contains_key(address.as_str()));
        assert!(!app.global::<SectionsUi>().get_contacts());
        assert_eq!(app.get_active_view(), "mail");
    }

    #[test]
    fn someone_is_offered_unless_they_are_oneself_or_the_message_a_draft() {
        let own = vec!["me@home.example".to_owned()];
        assert!(offered("ada@lovelace.example", false, &own));
        assert!(offered(" Ada@Lovelace.example ", false, &own));
        // A draft is one's own.
        assert!(!offered("ada@lovelace.example", true, &own));
        // So is the address of another of one's accounts.
        assert!(!offered("Me@Home.example", false, &own));
    }

    #[test]
    fn someone_without_a_usable_address_is_not_offered() {
        for address in [
            "",
            "  ",
            "Ada Lovelace",
            "ada@",
            "ada lovelace@example.example",
        ] {
            assert!(!offered(address, false, &[]), "{address:?}");
        }
    }

    #[test]
    fn no_one_is_offered_until_the_conversation_is_here() {
        // The list's row, 7, stands in while nothing is loaded.
        assert!(!shows_loaded(None, 7));
        // Once its message 70 is here, the reader shows it.
        assert!(shows_loaded(Some(70), 70));
        assert!(!shows_loaded(Some(70), 7));
    }

    #[test]
    fn everyone_is_offered_once_in_the_order_they_come() {
        let (addresses, offered) = once_each(
            [
                "Ada@Lovelace.example",
                "grace@hopper.example",
                "ada@lovelace.EXAMPLE",
            ]
            .map(str::to_owned),
        );
        assert_eq!(addresses, ["Ada@Lovelace.example", "grace@hopper.example"]);
        assert!(offered.contains("ada@lovelace.example"));
        // Thousands of recipients, each twice.
        let many = (0..4000)
            .chain(0..4000)
            .map(|n| format!("r{n}@many.example"));
        let (addresses, offered) = once_each(many);
        assert_eq!((addresses.len(), offered.len()), (4000, 4000));
        assert_eq!(addresses[3999], "r3999@many.example");
    }

    #[test]
    fn only_the_latest_look_at_who_is_saved_is_kept() {
        let ada = "ada@lovelace.example".to_owned();
        let (addresses, offered) = once_each([ada.clone()]);
        let mut shown = Shown {
            account_id: 1,
            sender: Some(ada.clone()),
            addresses,
            offered,
            contacts: HashMap::new(),
            lookup: next_lookup(),
        };
        let first = shown.lookup;
        shown.lookup = next_lookup();
        let second = shown.lookup;
        // The first look ends after the second began.
        assert!(!shown.found(first, HashMap::from([(ada.clone(), 3)])));
        assert!(shown.found(second, HashMap::new()));
        assert_eq!(shown.contact(&ada), None);
    }
}
