//! Keys 1 to 9, which put the labels of the message's account on it and take
//! them off, and 0, which takes them all off.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use flectar_mail_core::models::{Label, RowRights};
use slint::ComponentHandle;
#[cfg(desktop)]
use slint::winit_030::winit::{
    event::KeyEvent,
    keyboard::{KeyCode, ModifiersState, PhysicalKey},
};

#[cfg(desktop)]
use crate::DigitKey;

use crate::{
    AppWindow, InboxState, LabelKeys, UiMessage,
    mail::{MailMessage, MailTarget},
    mail_work::{self, Operation},
    reader_host::{self, ReaderRef},
    whole_list,
};

#[cfg(desktop)]
thread_local! {
    /// The digit printed on the key pressed last, if it was pressed alone.
    static DIGIT: Cell<Option<char>> = const { Cell::new(None) };
    /// The digit printed on the key pressed last, whatever was held with it.
    static PRINTED: Cell<Option<char>> = const { Cell::new(None) };
}

thread_local! {
    /// The key pressed last is held down and asks again for what its first
    /// press did. The next change would take that back.
    pub(crate) static HELD: Cell<bool> = const { Cell::new(false) };
}

/// Takes note of a key's press before the window gets it, which hears only
/// of the character the key types.
#[cfg(desktop)]
pub(crate) fn note_key(event: &KeyEvent, modifiers: ModifiersState) {
    let alone = event.state.is_pressed() && modifiers.is_empty();
    note_digit(event);
    DIGIT.set(PRINTED.get().filter(|_| alone));
    HELD.set(event.repeat);
}

/// Takes note of the digit alone, for a window without labels.
#[cfg(desktop)]
pub(crate) fn note_digit(event: &KeyEvent) {
    PRINTED.set(printed_digit(event.physical_key));
}

/// The digit printed on the key pressed last.
#[cfg(desktop)]
pub(crate) fn digit_on_key() -> Option<char> {
    PRINTED.get()
}

/// Forgets the digit of the last key, before keys that no keyboard typed.
#[cfg(any(target_os = "macos", all(test, desktop)))]
pub(crate) fn forget_digit() {
    PRINTED.set(None);
}

/// As if the key with this digit on it was pressed last.
#[cfg(all(test, desktop))]
pub(crate) fn note_printed(digit: char) {
    PRINTED.set(Some(digit));
}

/// Tells the keys for lists and quotes in a text the digit printed on them.
#[cfg(desktop)]
pub(crate) fn find_number_keys(keys: &crate::NumberKeys<'_>) {
    keys.on_printed_digit(|| {
        digit_on_key()
            .and_then(|digit| digit.to_digit(10))
            .map_or(-1, |digit| digit as i32)
    });
}

/// The digit of a key in the row above the letters.
#[cfg(desktop)]
fn printed_digit(key: PhysicalKey) -> Option<char> {
    use KeyCode::*;
    let digits = [
        Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9,
    ];
    ('0'..='9')
        .zip(digits)
        .find_map(|(digit, code)| (key == PhysicalKey::Code(code)).then_some(digit))
}

#[cfg(desktop)]
fn find_digit_keys(keys: &LabelKeys<'_>) {
    keys.on_digit_key(|text| {
        let number = DIGIT
            .get()
            .and_then(|digit| crate::shortcuts::label_on_digit(digit, &text));
        DigitKey {
            found: number.is_some(),
            number: number.unwrap_or_default(),
        }
    });
}

/// The keys on the mail list.
pub(crate) fn register(app: &AppWindow, state: &Rc<RefCell<InboxState>>) {
    let (weak, inbox) = (app.as_weak(), Rc::clone(state));
    app.global::<LabelKeys>().on_press(move |key, row_id| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if HELD.get() {
            return;
        }
        // A selection that reaches past the loaded rows asks first.
        if row_id < 0 && inbox.borrow().selects_past_loaded() {
            return whole_list::ask(&app, &inbox, whole_list::Intent::Label(key));
        }
        let pressed = {
            let state = inbox.borrow();
            let rows = state.messages.iter().filter(|message| {
                if row_id < 0 {
                    state.checked_ids.contains(&message.id)
                } else {
                    message.id == row_id
                }
            });
            press_on(&state.labels, rows, key)
        };
        let as_asked = pressed.as_asked.iter().map(|(id, _)| *id).collect();
        if let Some(operations) = pressed.operations(&app) {
            let core = inbox.borrow().core.clone();
            let result = core
                .ok_or_else(|| "mail core is unavailable".to_owned())
                .and_then(|core| mail_work::enqueue_beside(&inbox, core, operations, as_asked));
            show(&app, result);
        }
    });
}

/// The keys on the conversation a reader shows.
pub(crate) fn attach(reader: &ReaderRef, state: &Rc<RefCell<InboxState>>) {
    #[cfg(desktop)]
    find_digit_keys(&reader.global::<LabelKeys>());
    let (host, inbox) = (reader.host(), Rc::clone(state));
    reader.global::<LabelKeys>().on_press_shown(move |key| {
        if HELD.get() {
            return;
        }
        let (Some(reader), Some(row)) = (host.upgrade(), reader_host::row(&inbox, host.key()))
        else {
            return;
        };
        let pressed = press_on(&inbox.borrow().labels, std::iter::once(&row), key);
        let Some(operations) = pressed.operations(reader.app()) else {
            return;
        };
        match &reader {
            ReaderRef::Main(app) => show(app, enqueue(&inbox, operations)),
            // It shows its labels itself.
            #[cfg(desktop)]
            ReaderRef::Window { id, .. } => {
                crate::reader_window::change_labels(*id, operations);
            }
        }
    });
}

/// Changes to labels, each on the row with the id.
pub(crate) type LabelOperations = Vec<(i32, MailTarget, Operation)>;

pub(crate) fn enqueue(
    state: &Rc<RefCell<InboxState>>,
    operations: LabelOperations,
) -> Result<(), String> {
    let core = state.borrow().core.clone();
    let core = core.ok_or_else(|| "mail core is unavailable".to_owned())?;
    mail_work::enqueue(state, core, operations)
}

/// Tells why a change to labels didn't start.
pub(crate) fn show(app: &AppWindow, result: Result<(), String>) {
    if let Err(error) = result {
        let message = UiMessage::detail("Could not update label: {}", error);
        crate::undo::warn(app, message);
    }
}

/// Whether mail of the account with these rights can have `label`: neither
/// one of another account, nor one its server keeps when its folders don't
/// let the user label it.
pub(crate) fn can_have(label: &Label, account_id: i64, rights: RowRights) -> bool {
    label.is_auto
        || label
            .owner_account_id
            .is_none_or(|owner| owner == account_id && rights.set_keywords)
}

/// The labels the keys stand for on such mail, by their place: those it can
/// have, but for the automatic categories.
pub(crate) fn by_place(
    labels: &[Label],
    account_id: i64,
    rights: RowRights,
) -> impl Iterator<Item = &Label> {
    labels
        .iter()
        .filter(move |label| !label.is_auto && can_have(label, account_id, rights))
}

/// What a key goes by on some mail.
pub(crate) struct Labeled<'a> {
    pub(crate) account_id: i64,
    pub(crate) rights: RowRights,
    pub(crate) labels: &'a [i64],
}

/// What a key does to some mail.
pub(crate) struct Pressed<T> {
    /// The label each piece of mail gets or loses. Those of one label are
    /// next to each other, so they go in one step.
    pub(crate) changes: Vec<(T, i64)>,
    /// The mail that was already as the key leaves the rest, or whose account
    /// has no label at that place.
    pub(crate) as_asked: Vec<T>,
    /// They get the labels, rather than lose them.
    pub(crate) add: bool,
    /// Some of the mail has or lacks a label that it can't lose or get.
    pub(crate) refused: bool,
}

/// What `key` does to `rows`. When any of them lacks its account's label at
/// that place they all get it, and when none does they all lose it.
pub(crate) fn press<'a, T: Copy>(
    labels: &[Label],
    rows: impl Iterator<Item = (T, Labeled<'a>)>,
    key: i32,
) -> Pressed<T> {
    let mut chosen = Vec::new();
    let mut as_asked = Vec::new();
    let mut refused = false;
    for (row, mail) in rows {
        let has = |label: &Label| mail.labels.contains(&label.id);
        let pick = |rights| -> Vec<&Label> {
            let mut offered = by_place(labels, mail.account_id, rights);
            match usize::try_from(key - 1) {
                Ok(place) => offered.nth(place).into_iter().collect(),
                Err(_) => offered.filter(|label| has(label)).collect(),
            }
        };
        let picked = pick(mail.rights);
        if picked.is_empty() {
            if !pick(RowRights::ALL).is_empty() {
                refused = true;
            } else {
                as_asked.push(row);
            }
        }
        chosen.extend(picked.into_iter().map(|label| (row, label.id, has(label))));
    }
    let add = chosen.iter().any(|(_, _, applied)| !applied);
    let mut changes = Vec::new();
    for (row, label, applied) in chosen {
        if applied == add {
            as_asked.push(row);
        } else {
            changes.push((row, label));
        }
    }
    changes.sort_by_key(|(_, id)| labels.iter().position(|label| label.id == *id));
    Pressed {
        changes,
        as_asked,
        add,
        refused,
    }
}

fn press_on<'a>(
    labels: &[Label],
    rows: impl Iterator<Item = &'a MailMessage>,
    key: i32,
) -> Pressed<(i32, MailTarget)> {
    let rows = rows.filter_map(|row| {
        let mail = Labeled {
            account_id: row.account_id,
            rights: row.rights,
            labels: &row.labels,
        };
        Some(((row.id, MailTarget::of(row)?), mail))
    });
    press(labels, rows, key)
}

impl Pressed<(i32, MailTarget)> {
    /// The changes to make. `None` when there are none, and the user is told
    /// when that is because the mail can't be changed.
    fn operations(self, app: &AppWindow) -> Option<LabelOperations> {
        if self.changes.is_empty() {
            if self.refused {
                crate::undo::not_allowed(app);
            }
            return None;
        }
        let add = self.add;
        let operations = self.changes.into_iter();
        let operations = operations
            .map(|((row_id, target), label)| (row_id, target, Operation::Label(label, add)));
        Some(operations.collect())
    }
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

    fn pressed(rows: &[MailMessage], key: i32) -> Pressed<(i32, MailTarget)> {
        let labels = [
            label(90, None, true),
            label(1, Some(1), false),
            label(2, Some(1), false),
            label(3, Some(2), false),
        ];
        press_on(&labels, rows.iter(), key)
    }

    fn as_asked(rows: &[MailMessage], key: i32) -> Vec<i32> {
        let as_asked = pressed(rows, key).as_asked.into_iter();
        as_asked.map(|(id, _)| id).collect()
    }

    fn changes(rows: &[MailMessage], key: i32) -> Vec<(i32, i64, bool)> {
        let pressed = pressed(rows, key);
        let add = pressed.add;
        pressed
            .changes
            .into_iter()
            .map(|((id, _), label)| (id, label, add))
            .collect()
    }

    #[cfg(desktop)]
    #[test]
    fn only_the_row_above_the_letters_has_a_printed_digit() {
        let digit = |code| printed_digit(PhysicalKey::Code(code));
        assert_eq!(digit(KeyCode::Digit0), Some('0'));
        assert_eq!(digit(KeyCode::Digit9), Some('9'));
        // The number pad types its digits, or moves without Num Lock.
        assert_eq!(digit(KeyCode::Numpad1), None);
        assert_eq!(digit(KeyCode::KeyA), None);
    }

    #[test]
    fn a_key_puts_the_label_at_its_place_in_the_account() {
        let rows = [row(10, 1, &[]), row(11, 2, &[])];
        assert_eq!(changes(&rows, 1), [(10, 1, true), (11, 3, true)]);
        assert_eq!(changes(&rows, 2), [(10, 2, true)]);
        assert_eq!(as_asked(&rows, 2), [11]);
        assert!(changes(&rows, 9).is_empty());
    }

    #[test]
    fn a_mailbox_that_takes_no_labels_gets_none() {
        let mut shared = row(10, 1, &[1]);
        shared.rights.set_keywords = false;
        assert!(changes(&[shared.clone()], 1).is_empty());
        assert!(changes(&[shared.clone()], 0).is_empty());

        // The user is told, but not of a key that stands for no label.
        let labels = [label(1, Some(1), false), label(2, None, false)];
        let refused = |key| press_on(&labels[..1], std::iter::once(&shared), key).refused;
        assert!(refused(1) && refused(0));
        assert!(!refused(2));
        // Labels of no account stay on this device.
        let pressed = press_on(&labels, std::iter::once(&shared), 1);
        assert_eq!(pressed.changes[0].1, 2);
        assert!(!pressed.refused);
    }

    #[test]
    fn rows_all_get_the_label_and_lose_it_when_all_have_it() {
        let some = [row(10, 1, &[1]), row(11, 1, &[2])];
        assert_eq!(changes(&some, 1), [(11, 1, true)]);
        assert_eq!(as_asked(&some, 1), [10]);
        let all = [row(10, 1, &[1]), row(11, 1, &[1, 2])];
        assert_eq!(changes(&all, 1), [(10, 1, false), (11, 1, false)]);
        assert!(as_asked(&all, 1).is_empty());
    }

    #[test]
    fn zero_takes_every_label_off_but_not_the_category() {
        let rows = [row(10, 1, &[90, 1, 2]), row(11, 1, &[])];
        assert_eq!(changes(&rows, 0), [(10, 1, false), (10, 2, false)]);
        assert_eq!(as_asked(&rows, 0), [11]);
    }

    /// The core changes rows next to each other that do the same in one go.
    #[test]
    fn mail_that_loses_the_same_label_goes_together() {
        let rows = [row(10, 1, &[2, 1]), row(11, 1, &[1, 2])];
        let taken = [(10, 1), (11, 1), (10, 2), (11, 2)].map(|(id, label)| (id, label, false));
        assert_eq!(changes(&rows, 0), taken);
    }
}
