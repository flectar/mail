//! Address books (#909): those of a JMAP account's contacts, as its server
//! has them, and under their owners' names those others share with it
//! (#1294). The user creates, renames and deletes them, chooses which ones
//! show on this device, and makes one the default, where new contacts go.
//! Each change goes to the server, and the list then shows what it answered.

use super::*;
use flectar_mail_core::models::{
    AddressBookChange, JmapAddressBook, JmapAddressBooks, SharedAddressBooks,
};
use slint::SharedString;

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<AddressBooksUi>();
    {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        ui.on_load(move |account_id| {
            let Some(app) = app.upgrade() else {
                return;
            };
            let ui = app.global::<AddressBooksUi>();
            ui.set_account_id(account_id);
            ui.set_loading(true);
            ui.set_busy(false);
            ui.set_error(SharedString::default());
            ui.set_rows(ModelRc::default());
            ui.set_may_create(false);
            ui.set_has_default(false);
            ui.set_step(SharedString::default());
            ui.set_step_error(SharedString::default());
            if let Some(core) = state.borrow().core.clone() {
                run(&app, &runtime, core, account_id, None);
            }
        });
    }
    {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        ui.on_submit_step(move |account_id, name| {
            let Some(app) = app.upgrade() else {
                return;
            };
            let ui = app.global::<AddressBooksUi>();
            let id = ui.get_step_id().to_string();
            let name = name.to_string();
            let change = match ui.get_step().as_str() {
                "create" => AddressBookChange::Create { name },
                "rename" => AddressBookChange::Rename { id, name },
                "delete" => AddressBookChange::Delete { id },
                _ => return,
            };
            let sharer = ui.get_step_sharer();
            ui.set_step_error(SharedString::default());
            make(&app, &state, &runtime, account_id, &sharer, change);
        });
    }
    {
        let app = app.as_weak();
        let state = Rc::clone(state);
        let runtime = runtime.clone();
        ui.on_set_subscribed(move |account_id, sharer, id, subscribed| {
            if let Some(app) = app.upgrade() {
                let change = AddressBookChange::Subscribe {
                    id: id.to_string(),
                    subscribed,
                };
                make(&app, &state, &runtime, account_id, &sharer, change);
            }
        });
    }
    let app = app.as_weak();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    ui.on_make_default(move |account_id, id| {
        if let Some(app) = app.upgrade() {
            let change = AddressBookChange::MakeDefault { id: id.to_string() };
            make(&app, &state, &runtime, account_id, "", change);
        }
    });
}

/// Makes `change` to account `account_id`'s address books, or to those of
/// `sharer`, the server's id of someone who shares theirs with it, if the
/// dialog still shows them and no other change is on its way.
fn make(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    account_id: i32,
    sharer: &str,
    change: AddressBookChange,
) {
    let ui = app.global::<AddressBooksUi>();
    if ui.get_account_id() != account_id || ui.get_busy() {
        return;
    }
    let Some(core) = state.borrow().core.clone() else {
        return;
    };
    ui.set_busy(true);
    let sharer = (!sharer.is_empty()).then(|| sharer.to_owned());
    run(app, runtime, core, account_id, Some((sharer, change)));
}

/// Lists account `account_id`'s address books, first making `change`, if
/// any, to its own or to those of the sharer named with it.
fn run(
    app: &AppWindow,
    runtime: &tokio::runtime::Handle,
    core: CoreMailSource,
    account_id: i32,
    change: Option<(Option<String>, AddressBookChange)>,
) {
    let app = app.as_weak();
    runtime.spawn(async move {
        let account = i64::from(account_id);
        let books = match &change {
            Some((sharer, change)) => {
                core.change_jmap_address_books(account, sharer.clone(), change.clone())
                    .await
            }
            None => core.jmap_address_books(account).await,
        };
        let change = change.map(|(_, change)| change);
        let _ = app.upgrade_in_event_loop(move |app| show(&app, account_id, change, books));
    });
}

fn show(
    app: &AppWindow,
    account_id: i32,
    change: Option<AddressBookChange>,
    books: Result<JmapAddressBooks, String>,
) {
    let ui = app.global::<AddressBooksUi>();
    // Closed, or opened for another account, since.
    if ui.get_account_id() != account_id {
        return;
    }
    ui.set_loading(false);
    ui.set_busy(false);
    let books = match books {
        Ok(books) => books,
        Err(error) => {
            let message = failure(change.as_ref(), error);
            match change {
                // The step stays open and says why.
                Some(
                    AddressBookChange::Create { .. }
                    | AddressBookChange::Rename { .. }
                    | AddressBookChange::Delete { .. },
                ) => ui.set_step_error(translated(app, &message)),
                _ => ui.set_error(translated(app, &message)),
            }
            // A switch flipped goes back to what the server has.
            let rows = ui.get_rows().iter().collect::<Vec<_>>();
            ui.set_rows(ModelRc::new(VecModel::from(rows)));
            return;
        }
    };
    // A server may keep its default, and says nothing then (RFC 9610
    // section 2.3).
    let kept = match &change {
        Some(AddressBookChange::MakeDefault { id }) => !books
            .books
            .iter()
            .any(|book| book.id == *id && book.is_default),
        _ => false,
    };
    ui.set_error(if kept {
        translated(
            app,
            &UiMessage::plain("The server kept its default address book."),
        )
    } else {
        SharedString::default()
    });
    ui.set_step(SharedString::default());
    ui.set_may_create(books.may_create);
    ui.set_has_default(books.has_default);
    ui.set_rows(ModelRc::new(VecModel::from(rows(&books))));
}

/// What says that `change`, or reading the address books, failed, and why.
fn failure(change: Option<&AddressBookChange>, error: String) -> UiMessage {
    match change {
        None => UiMessage::detail("Could not read the address books: {}", error),
        Some(AddressBookChange::Create { .. }) => {
            UiMessage::detail("Could not create the address book: {}", error)
        }
        Some(AddressBookChange::Rename { .. }) => {
            UiMessage::detail("Could not rename the address book: {}", error)
        }
        Some(AddressBookChange::Delete { .. }) => {
            UiMessage::detail("Could not delete the address book: {}", error)
        }
        Some(AddressBookChange::Subscribe {
            subscribed: true, ..
        }) => UiMessage::detail("Could not sync the address book: {}", error),
        Some(AddressBookChange::Subscribe {
            subscribed: false, ..
        }) => UiMessage::detail("Could not stop syncing the address book: {}", error),
        Some(AddressBookChange::MakeDefault { .. }) => {
            UiMessage::detail("Could not make the address book the default: {}", error)
        }
    }
}

/// The account's own address books, then those of each person who shares some
/// with it, under a heading with their name.
fn rows(books: &JmapAddressBooks) -> Vec<AddressBookRow> {
    let own = books.books.iter().map(|book| row("", book));
    let theirs = books.others.iter().flat_map(|others| {
        std::iter::once(heading(others)).chain(
            others
                .books
                .iter()
                .map(|book| row(&others.remote_account_id, book)),
        )
    });
    own.chain(theirs).collect()
}

/// The heading over the address books someone shares with the account. The
/// address is left out where it's all that is known as their name.
fn heading(others: &SharedAddressBooks) -> AddressBookRow {
    let owner = &others.owner;
    let address = owner
        .address
        .as_deref()
        .filter(|address| *address != owner.name);
    AddressBookRow {
        heading: true,
        sharer: others.remote_account_id.as_str().into(),
        name: owner.name.as_str().into(),
        address: address.unwrap_or_default().into(),
        ..Default::default()
    }
}

/// An address book of the account's own, or of `sharer`, the server's id of
/// whom it belongs to.
fn row(sharer: &str, book: &JmapAddressBook) -> AddressBookRow {
    AddressBookRow {
        id: book.id.as_str().into(),
        sharer: sharer.into(),
        name: book.name.as_str().into(),
        is_default: book.is_default,
        subscribed: book.is_subscribed,
        writable: book.may_write,
        deletable: book.may_delete,
        shared: book.shared,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::models::ShareOwner;

    fn book() -> JmapAddressBook {
        JmapAddressBook {
            id: "b1".into(),
            name: "Team".into(),
            is_default: true,
            is_subscribed: false,
            may_write: true,
            may_delete: false,
            shared: true,
        }
    }

    /// Each address book becomes a row as the server has it, and each change
    /// that fails says what failed.
    #[test]
    fn address_books_become_rows() {
        let books = JmapAddressBooks {
            may_create: true,
            has_default: true,
            books: vec![book()],
            others: Vec::new(),
        };
        let rows = rows(&books);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.id.as_str(), row.name.as_str()), ("b1", "Team"));
        assert!(row.is_default && !row.subscribed && row.writable);
        assert!(!row.deletable && row.shared);
        let delete = AddressBookChange::Delete { id: "b1".into() };
        assert_eq!(
            failure(Some(&delete), "forbidden".into()).english(),
            "Could not delete the address book: forbidden"
        );
        let read = failure(None, "offline".into());
        assert_eq!(read.key(), "Could not read the address books: {}");
    }

    /// Those come after the account's own, under a heading with the name of
    /// whoever shares them, and each names the account it is in, as two of
    /// them may have the same id.
    #[test]
    fn address_books_of_others_come_under_their_names() {
        let shared = |id: &str, name: &str, address: Option<&str>| SharedAddressBooks {
            remote_account_id: id.into(),
            owner: ShareOwner {
                name: name.into(),
                address: address.map(str::to_owned),
            },
            books: vec![book()],
        };
        let team = "team@example.com";
        let books = JmapAddressBooks {
            may_create: true,
            has_default: true,
            books: vec![book()],
            others: vec![
                shared("a2", "Alice Example", Some("alice@example.com")),
                shared("a3", team, Some(team)),
                shared("a4", "Bob", None),
            ],
        };
        let rows = rows(&books);
        let shown = rows
            .iter()
            .map(|row| {
                (
                    row.heading,
                    row.sharer.as_str(),
                    row.id.as_str(),
                    row.name.as_str(),
                    row.address.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            [
                (false, "", "b1", "Team", ""),
                (true, "a2", "", "Alice Example", "alice@example.com"),
                (false, "a2", "b1", "Team", ""),
                // An address known as the name isn't shown twice.
                (true, "a3", "", team, ""),
                (false, "a3", "b1", "Team", ""),
                (true, "a4", "", "Bob", ""),
                (false, "a4", "b1", "Team", ""),
            ]
        );
    }
}
