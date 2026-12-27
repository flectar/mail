//! The mail list's rows, made when the list asks for them.
//!
//! The list keeps every message it loaded, and shows only a few. The model
//! holds the order, the headers and the messages, which it shares with the
//! state, and makes a row out of them when Slint wants one.
//!
//! After a change it reports every row. Slint asks only for those on the
//! screen, and draws the ones that differ from what they were. For that, rows
//! that look the same have to be equal, down to the models of their labels.

use crate::{
    AccountPresentationSettings, FaviconImages, MailLabelRow, MailListEntry, MailNavigationTarget,
    MailboxRole,
    mail::MailMessage,
    mail_navigation::{self, ListedMessage},
    mail_view_model::make_rows,
};
use flectar_mail_core::models::Label;
use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

#[derive(Clone)]
pub(super) enum ListRow {
    /// A section's header, or a note at an end of the list.
    Header(Box<MailListEntry>),
    Message {
        message: MailMessage,
        group_key: SharedString,
        /// Its place among the list's messages, also those in closed sections.
        index: i32,
    },
}

#[derive(PartialEq, Eq, Hash)]
enum RowKey {
    Header(SharedString),
    Message(i32),
}

impl ListRow {
    fn key(&self) -> RowKey {
        match self {
            Self::Header(header) => RowKey::Header(header.group_key.clone()),
            Self::Message { message, .. } => RowKey::Message(message.id),
        }
    }

    fn message(&self) -> Option<&MailMessage> {
        match self {
            Self::Header(_) => None,
            Self::Message { message, .. } => Some(message),
        }
    }
}

/// What the rows show beside their messages.
#[derive(Default)]
pub(super) struct RowLook {
    pub(super) selected_id: Option<i32>,
    pub(super) checked_ids: HashSet<i32>,
    pub(super) favicon_icons: Rc<HashMap<String, FaviconImages>>,
    pub(super) labels: Rc<Vec<Label>>,
    pub(super) account_presentation: AccountPresentationSettings,
}

/// Models that rows share. Slint compares models by identity, so equal ones
/// have to be the same.
struct SharedModels<T>(RefCell<Vec<Rc<VecModel<T>>>>);

impl<T> Default for SharedModels<T> {
    fn default() -> Self {
        Self(RefCell::default())
    }
}

impl<T: Clone + PartialEq + 'static> SharedModels<T> {
    /// The model with what `made` has.
    fn shared(&self, made: &ModelRc<T>) -> ModelRc<T> {
        if made.row_count() == 0 {
            return ModelRc::default();
        }
        let mut models = self.0.borrow_mut();
        if let Some(same) = models.iter().find(|model| model.iter().eq(made.iter())) {
            return Rc::clone(same).into();
        }
        let model = Rc::new(made.iter().collect::<VecModel<_>>());
        models.push(Rc::clone(&model));
        model.into()
    }

    /// Lets go of those that no row on the screen has.
    fn forget_unused(&self) {
        self.0
            .borrow_mut()
            .retain(|model| Rc::strong_count(model) > 1);
    }
}

#[derive(Default)]
pub(super) struct MailListModel {
    rows: RefCell<Vec<ListRow>>,
    look: RefCell<RowLook>,
    labels: SharedModels<MailLabelRow>,
    label_categories: SharedModels<MailboxRole>,
    notify: ModelNotify,
}

impl MailListModel {
    /// Shows `rows`. Rows that stay keep their place on the screen: the list
    /// hears of each row that came or went, unless most of them did.
    pub(super) fn show(&self, rows: Vec<ListRow>, look: RowLook) {
        self.labels.forget_unused();
        self.label_categories.forget_unused();
        *self.look.borrow_mut() = look;
        let had = self.rows.borrow().len();
        if rows.is_empty() || had == 0 {
            let has = rows.len();
            *self.rows.borrow_mut() = rows;
            if had != 0 {
                self.notify.reset();
            } else if has != 0 {
                self.notify.row_added(0, has);
            }
            return;
        }

        let old_keys = self
            .rows
            .borrow()
            .iter()
            .map(ListRow::key)
            .collect::<Vec<_>>();
        let keys = rows.iter().map(ListRow::key).collect::<Vec<_>>();
        let fewer = had.min(rows.len());
        if old_keys[..fewer] != keys[..fewer] {
            let known = old_keys.iter().collect::<HashSet<_>>();
            let stay = keys.iter().filter(|key| known.contains(key)).count();
            if stay * 2 < fewer {
                *self.rows.borrow_mut() = rows;
                self.notify.reset();
                return;
            }
        }
        self.place(rows, old_keys, keys);
        for row in 0..self.row_count() {
            self.notify.row_changed(row);
        }
    }

    /// Puts `rows`, which have `keys`, in place of the present ones, which
    /// have `old_keys`, and says which came and which went.
    fn place(&self, rows: Vec<ListRow>, mut old_keys: Vec<RowKey>, keys: Vec<RowKey>) {
        let total = rows.len();
        for (index, (row, key)) in rows.into_iter().zip(keys).enumerate() {
            if index >= old_keys.len() {
                self.rows.borrow_mut().push(row);
                continue;
            }
            if old_keys[index] != key {
                let below = old_keys[index + 1..].iter().position(|old| *old == key);
                let Some(gone) = below.map(|place| place + 1) else {
                    old_keys.insert(index, key);
                    self.rows.borrow_mut().insert(index, row);
                    self.notify.row_added(index, 1);
                    continue;
                };
                old_keys.drain(index..index + gone);
                self.rows.borrow_mut().drain(index..index + gone);
                self.notify.row_removed(index, gone);
            }
            self.rows.borrow_mut()[index] = row;
        }
        let kept = old_keys.len();
        if total > kept {
            self.notify.row_added(kept, total - kept);
        } else if kept > total {
            self.rows.borrow_mut().truncate(total);
            self.notify.row_removed(total, kept - total);
        }
    }

    /// The message in `row`, unless it is a header or past the end.
    pub(super) fn listed(&self, row: usize) -> Option<ListedMessage> {
        let id = self.rows.borrow().get(row)?.message()?.id;
        let look = self.look.borrow();
        Some(ListedMessage {
            id,
            selected: look.selected_id == Some(id),
            checked: look.checked_ids.contains(&id),
        })
    }

    /// The messages shown, in the list's order.
    pub(super) fn ids(&self) -> Vec<i32> {
        let rows = self.rows.borrow();
        rows.iter()
            .filter_map(|row| Some(row.message()?.id))
            .collect()
    }

    /// Whether the list has the header of section `key`.
    pub(super) fn has_section(&self, key: &str) -> bool {
        self.rows
            .borrow()
            .iter()
            .any(|row| matches!(row, ListRow::Header(header) if header.group_key == key))
    }
}

impl Model for MailListModel {
    type Data = MailListEntry;

    fn row_count(&self) -> usize {
        self.rows.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<MailListEntry> {
        let rows = self.rows.borrow();
        let (message, group_key, index) = match rows.get(row)? {
            ListRow::Header(header) => return Some((**header).clone()),
            ListRow::Message {
                message,
                group_key,
                index,
            } => (message, group_key, *index),
        };
        let look = self.look.borrow();
        let mut email = make_rows(
            std::slice::from_ref(message),
            look.selected_id,
            &look.checked_ids,
            &look.favicon_icons,
            &look.labels,
            &look.account_presentation,
        )
        .pop()?;
        email.labels = self.labels.shared(&email.labels);
        email.label_categories = self.label_categories.shared(&email.label_categories);
        let below = rows.get(row + 1).and_then(ListRow::message);
        Some(MailListEntry {
            is_header: false,
            group_key: group_key.clone(),
            group_kind: SharedString::new(),
            group_count: 0,
            expanded: false,
            parted: !email.selected
                && below.is_some_and(|below| look.selected_id != Some(below.id)),
            email_index: index,
            email,
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// The message a key leads to ([`mail_navigation::target`]). The mail list
/// tells without making a row of each message.
pub(super) fn navigation_target(
    entries: ModelRc<MailListEntry>,
    current_id: i32,
    movement: SharedString,
    step: i32,
) -> MailNavigationTarget {
    match entries.as_any().downcast_ref::<MailListModel>() {
        Some(list) => mail_navigation::target_among(
            list.row_count(),
            |row| list.listed(row),
            current_id,
            &movement,
            step,
        ),
        None => mail_navigation::target(entries, current_id, movement, step),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::private_unstable_api::re_exports::{
        ModelChangeListener, ModelChangeListenerContainer,
    };
    use std::pin::Pin;

    /// What the list hears: the rows it would have from it, and how often it
    /// starts anew.
    #[derive(Default)]
    struct Heard {
        rows: Vec<bool>,
        resets: usize,
    }
    #[derive(Default)]
    struct Listener(Rc<RefCell<Heard>>);
    impl ModelChangeListener for Listener {
        fn row_changed(self: Pin<&Self>, row: usize) {
            self.0.borrow_mut().rows[row] = true;
        }
        fn row_added(self: Pin<&Self>, index: usize, count: usize) {
            let added = std::iter::repeat_n(true, count);
            let rows = &mut self.0.borrow_mut().rows;
            rows.splice(index..index, added);
        }
        fn row_removed(self: Pin<&Self>, index: usize, count: usize) {
            self.0.borrow_mut().rows.drain(index..index + count);
        }
        fn reset(self: Pin<&Self>) {
            self.0.borrow_mut().resets += 1;
        }
    }

    fn row(id: i32, index: usize) -> ListRow {
        let mut message = MailMessage::default();
        message.id = id;
        message.labels = vec![1];
        ListRow::Message {
            message,
            group_key: SharedString::new(),
            index: index as i32,
        }
    }

    fn header(count: i32) -> ListRow {
        ListRow::Header(Box::new(MailListEntry {
            is_header: true,
            group_key: "today".into(),
            group_count: count,
            ..Default::default()
        }))
    }

    fn look(selected_id: i32, label: &str) -> RowLook {
        RowLook {
            selected_id: Some(selected_id),
            labels: Rc::new(vec![Label {
                id: 1,
                name: label.into(),
                color: "#6b7280".into(),
                keyword: label.into(),
                position: 0,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            }]),
            ..Default::default()
        }
    }

    #[test]
    fn rows_that_look_the_same_are_equal() {
        let model = MailListModel::default();
        let show = |selected, label| {
            model.show(vec![row(1, 0), row(2, 1), row(3, 2)], look(selected, label));
            model.iter().collect::<Vec<_>>()
        };
        let before = show(1, "Work");
        assert_eq!(before[0].email.labels.row_count(), 1);
        assert!(before == show(1, "Work"));
        let other = show(2, "Work");
        assert_eq!(
            [0, 1, 2].map(|row| before[row] == other[row]),
            [false, false, true]
        );
        // The models of a label that no row has any longer go.
        assert!(show(2, "Home").iter().zip(&other).all(|(a, b)| a != b));
        drop((before, other));
        show(2, "Home");
        assert_eq!(model.labels.0.borrow().len(), 1);
    }

    #[test]
    fn a_line_parts_two_messages_unless_one_is_open() {
        let model = MailListModel::default();
        let rows = vec![
            row(1, 0),
            row(2, 1),
            row(3, 2),
            row(4, 3),
            header(1),
            row(5, 4),
        ];
        model.show(rows, look(3, "Work"));
        let parted = model.iter().map(|entry| entry.parted).collect::<Vec<_>>();
        assert_eq!(parted, [true, false, false, false, false, false]);
    }

    #[test]
    fn the_list_hears_which_rows_come_and_go_while_most_stay() {
        let model = MailListModel::default();
        let heard = Rc::new(RefCell::new(Heard::default()));
        let listener = Box::pin(ModelChangeListenerContainer::new(Listener(heard.clone())));
        model
            .model_tracker()
            .attach_peer(listener.as_ref().model_peer());
        let show = |ids: &[i32]| {
            heard.borrow_mut().rows.fill(false);
            let rows = ids.iter().enumerate().map(|(index, id)| row(*id, index));
            model.show(rows.collect(), look(1, "Work"));
            assert_eq!(model.ids(), ids);
            let shown = model
                .iter()
                .map(|entry| (entry.email.id, entry.email_index));
            assert!(shown.eq(ids.iter().copied().zip(0..)));
        };
        for ids in [
            [1, 2, 3, 4, 5].as_slice(),
            &[0, 1, 2, 3, 4],
            &[0, 2, 3, 4],
            &[4, 0, 2, 3],
            &[4, 0, 2, 3, 6, 7, 8],
            &[4, 0],
        ] {
            show(ids);
            // Every row there is was reported, once or again.
            assert_eq!(heard.borrow().rows, vec![true; ids.len()]);
        }
        assert_eq!(heard.borrow().resets, 0);
        show(&[10, 11, 12]);
        assert_eq!(heard.borrow().resets, 1);
        model.show(Vec::new(), RowLook::default());
        assert_eq!(heard.borrow().resets, 2);
        assert_eq!(model.row_count(), 0);
    }

    #[test]
    fn headers_are_no_messages() {
        let model = MailListModel::default();
        model.show(vec![header(1), row(1, 0)], look(1, "Work"));
        assert!(model.has_section("today") && !model.has_section("yesterday"));
        assert!(model.listed(0).is_none() && model.listed(2).is_none());
        let message = model.listed(1).unwrap();
        assert_eq!((message.id, message.selected), (1, true));
        assert_eq!(model.ids(), [1]);
    }
}
