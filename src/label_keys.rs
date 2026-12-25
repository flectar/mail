//! Keys 1 to 9, which put the labels of the message's account on it and take
//! them off, and 0, which takes them all off.

use std::{cell::RefCell, rc::Rc};

use flectar_mail_core::models::Label;
use slint::ComponentHandle;

use crate::{
    AppWindow, InboxState, LabelKeys, UiMessage,
    mail::{MailMessage, MailTarget},
    mail_work::{self, Operation},
    reader_host::{self, ReaderRef},
    ui_message::AppWindowMessages,
};

/// The keys on the mail list.
pub(crate) fn register(app: &AppWindow, state: &Rc<RefCell<InboxState>>) {
    let (weak, inbox) = (app.as_weak(), Rc::clone(state));
    app.global::<LabelKeys>().on_press(move |key, row_id| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let operations = {
            let state = inbox.borrow();
            let rows = state.messages.iter().filter(|message| {
                if row_id < 0 {
                    state.checked_ids.contains(&message.id)
                } else {
                    message.id == row_id
                }
            });
            operations(&state.labels, rows, key)
        };
        apply(&app, &inbox, operations);
    });
}

/// The keys on the conversation a reader shows.
pub(crate) fn attach(reader: &ReaderRef, state: &Rc<RefCell<InboxState>>) {
    let (host, inbox) = (reader.host(), Rc::clone(state));
    reader.global::<LabelKeys>().on_press_shown(move |key| {
        let (Some(reader), Some(row)) = (host.upgrade(), reader_host::row(&inbox, host.key()))
        else {
            return;
        };
        let operations = operations(&inbox.borrow().labels, std::iter::once(&row), key);
        match &reader {
            ReaderRef::Main(app) => apply(app, &inbox, operations),
            // Its own callback shows the labels in the window as well.
            #[cfg(desktop)]
            ReaderRef::Window { window, .. } => {
                for (_, _, operation) in operations {
                    if let Operation::Label(id, add) = operation
                        && let Ok(id) = i32::try_from(id)
                    {
                        window.invoke_toggle_mail_label(id, add);
                    }
                }
            }
        }
    });
}

fn apply(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    operations: Vec<(i32, MailTarget, Operation)>,
) {
    let core = state.borrow().core.clone();
    let Some(core) = core.filter(|_| !operations.is_empty()) else {
        return;
    };
    if let Err(error) = mail_work::enqueue(state, core, operations) {
        app.set_render_status(UiMessage::detail("Could not update label: {}", error));
    }
}

/// What `key` does to `rows`. When any of them lacks its account's label at
/// that place they all get it, and when none does they all lose it.
fn operations<'a>(
    labels: &[Label],
    rows: impl Iterator<Item = &'a MailMessage>,
    key: i32,
) -> Vec<(i32, MailTarget, Operation)> {
    // Those "Manage labels" offers for it, but for the automatic categories.
    let offered = |row: &MailMessage| {
        let (account_id, own) = (row.account_id, row.rights.set_keywords);
        labels.iter().filter(move |label| {
            !label.is_auto
                && label
                    .owner_account_id
                    .is_none_or(|owner| own && owner == account_id)
        })
    };
    let mut chosen = Vec::new();
    for row in rows {
        let Some(target) = MailTarget::of(row) else {
            continue;
        };
        if key == 0 {
            let applied = offered(row).filter(|label| row.labels.contains(&label.id));
            chosen.extend(applied.map(|label| (row.id, target, label.id, true)));
        } else if let Some(label) = usize::try_from(key - 1)
            .ok()
            .and_then(|place| offered(row).nth(place))
        {
            chosen.push((row.id, target, label.id, row.labels.contains(&label.id)));
        }
    }
    let add = chosen.iter().any(|(_, _, _, applied)| !applied);
    chosen
        .into_iter()
        .filter(|(_, _, _, applied)| *applied != add)
        .map(|(row_id, target, label_id, _)| (row_id, target, Operation::Label(label_id, add)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(id: i64, account_id: Option<i64>, is_auto: bool) -> Label {
        Label {
            id,
            name: id.to_string(),
            color: String::new(),
            keyword: id.to_string(),
            position: id,
            owner_account_id: account_id,
            is_auto,
            list_visibility: Default::default(),
        }
    }

    fn row(id: i32, account_id: i64, labels: &[i64]) -> MailMessage {
        let mut row = MailMessage::from_fixture(crate::mail::fixtures().remove(0));
        row.id = id;
        row.thread_id = Some(i64::from(id));
        row.account_id = account_id;
        row.labels = labels.to_vec();
        row
    }

    fn changes(rows: &[MailMessage], key: i32) -> Vec<(i32, i64, bool)> {
        let labels = [
            label(90, None, true),
            label(1, Some(1), false),
            label(2, Some(1), false),
            label(3, Some(2), false),
        ];
        operations(&labels, rows.iter(), key)
            .into_iter()
            .map(|(id, _, operation)| match operation {
                Operation::Label(label, add) => (id, label, add),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn a_key_puts_the_label_at_its_place_in_the_account() {
        let rows = [row(10, 1, &[]), row(11, 2, &[])];
        assert_eq!(changes(&rows, 1), [(10, 1, true), (11, 3, true)]);
        assert_eq!(changes(&rows, 2), [(10, 2, true)]);
        assert!(changes(&rows, 9).is_empty());
    }

    #[test]
    fn a_mailbox_that_takes_no_labels_gets_none() {
        let mut shared = row(10, 1, &[1]);
        shared.rights.set_keywords = false;
        assert!(changes(&[shared.clone()], 1).is_empty());
        assert!(changes(&[shared], 0).is_empty());
    }

    #[test]
    fn rows_all_get_the_label_and_lose_it_when_all_have_it() {
        let some = [row(10, 1, &[1]), row(11, 1, &[2])];
        assert_eq!(changes(&some, 1), [(11, 1, true)]);
        let all = [row(10, 1, &[1]), row(11, 1, &[1, 2])];
        assert_eq!(changes(&all, 1), [(10, 1, false), (11, 1, false)]);
    }

    #[test]
    fn zero_takes_every_label_off_but_not_the_category() {
        let rows = [row(10, 1, &[90, 1, 2]), row(11, 1, &[])];
        assert_eq!(changes(&rows, 0), [(10, 1, false), (10, 2, false)]);
    }
}
