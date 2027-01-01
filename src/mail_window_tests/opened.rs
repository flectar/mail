//! Conversations opened in the list, whose messages are rows of their own.
use super::*;
use crate::opened_threads::{self, row_id};

/// The messages of conversation 20 as the list has them, newest first.
const NEWEST: i32 = 20;
const MIDDLE: i32 = 119;
const OLDEST: i32 = 118;

impl Mailbox {
    /// The inbox with a conversation of three messages, which is row 20, and
    /// the list's clicks handled as in the app.
    fn with_a_conversation() -> Self {
        let mail = Self::new(two_threads(), Duration::from_secs(60));
        mail.write(
            "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
             VALUES (118,1,20,1,118,'Window','first@example.test',18,1,'cached'),
                    (119,1,20,1,119,'Window','second@example.test',19,1,'cached')",
        );
        mail.write("UPDATE threads SET message_count = 3 WHERE id = 20");
        mail.write("INSERT INTO folders (id,account_id,path,role) VALUES (9,1,'Trash','trash')");
        let handle = mail.runtime.handle().clone();
        opened_threads::register(&mail.app, &mail.state, &handle);
        crate::undo::install(
            &mail.app,
            &mail.state,
            &handle,
            ExternalUrlOpener::default(),
        );
        let (weak, held) = (mail.app.as_weak(), Rc::clone(&mail.state));
        mail.app.on_select_email(move |id| {
            let app = weak.unwrap();
            let place = {
                let mut state = held.borrow_mut();
                state.opened_threads.marked = None;
                state.opened_threads.place(id)
            };
            match place {
                Some(place) => opened_threads::select(&app, &held, &handle, place),
                None => mail_view_model::select_message(&app, &held, &handle, id),
            }
            .unwrap();
        });
        mail.choose(Scope::UNIFIED_INBOX);
        mail.settle();
        mail
    }

    /// The rows of conversation 20 and those beside it, as the list has them.
    fn listed(&self) -> Vec<i32> {
        let entries = self.app.get_mail_list_entries();
        let rows = entries.iter().filter(|entry| !entry.is_header);
        let rows = rows.map(|entry| entry.email.id);
        rows.filter(|id| *id < 0 || (19..=21).contains(id))
            .collect()
    }

    /// The rows that the list shows as the open one.
    fn marked(&self) -> Vec<i32> {
        let entries = self.app.get_mail_list_entries();
        let marked = entries.iter().filter(|entry| entry.email.selected);
        marked.map(|entry| entry.email.id).collect()
    }

    /// The message in the reader.
    fn read(&self) -> i32 {
        let state = self.state.borrow();
        state.conversation_messages[state.conversation_selected_index].id
    }

    /// Settles, and reads the open conversation as the app does.
    fn settle_all(&self) {
        self.settle();
        let (row, message) = {
            let state = self.state.borrow();
            let Some(row) = selected_row(&state).filter(|_| !state.preview_closed) else {
                return;
            };
            let shown = (state.conversation_owner_id == Some(row.id))
                .then(|| {
                    state
                        .conversation_messages
                        .get(state.conversation_selected_index)
                })
                .flatten()
                .map(|message| message.id);
            let restored = state.restore_thread_message.map(|(_, message)| message);
            (row.clone(), shown.or(restored).map(i64::from))
        };
        let read = self.core.load_conversation(&row, message);
        let read = self.runtime.block_on(read).unwrap();
        mail_view_model::conversation_loaded(&mut self.state.borrow_mut(), row.id, read);
        render_current(&self.app, &self.state, self.runtime.handle()).unwrap();
    }

    /// Hands the window what its workers did, until `done`.
    fn until(&self, what: &str, done: impl Fn() -> bool) {
        for _ in 0..400 {
            self.app.invoke_drain_action_updates();
            self.app.invoke_drain_opened_threads();
            self.app.invoke_drain_navigation_updates();
            if done() {
                return self.settle_all();
            }
            self.runtime
                .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        }
        panic!("never {what}");
    }

    /// Opens conversation 20 in the list.
    fn expand(&self) {
        self.app.invoke_toggle_thread_expanded(20);
        self.until("opened", || self.listed().len() > 3);
    }

    fn click(&self, id: i32) {
        self.app.invoke_select_email(id);
        self.settle_all();
    }

    fn refresh(&self) {
        mail_work::refresh(&self.app, &self.state, self.runtime.handle(), true, &[]).unwrap();
        self.settle_all();
    }

    fn numbers(&self, query: &'static str) -> Vec<i32> {
        let db = &self.core.file_core().db;
        let read = db.read(move |conn| {
            let mut query = conn.prepare(query)?;
            let rows = query.query_map([], |row| row.get(0))?;
            Ok(rows.collect::<Result<Vec<i32>, _>>()?)
        });
        self.runtime.block_on(read).unwrap()
    }

    /// Does `action` on what is marked, as its key does.
    fn act(&self, action: &str) {
        let handle = self.runtime.handle();
        crate::perform_selected_action(&self.app, &self.state, handle, action).unwrap();
        self.until("done", || !mail_work::actions_pending(&self.state.borrow()));
    }
}

const TRASHED: &str = "SELECT id FROM messages WHERE folder_id = 9 ORDER BY id";
const STARRED: &str = "SELECT id FROM messages WHERE is_starred = 1 ORDER BY id";
const UNREAD: &str = "SELECT id FROM messages WHERE is_read = 0 ORDER BY id";

/// What is marked is what an action takes, and Undo names and brings back
/// that one message.
#[test]
fn an_action_on_an_opened_message_takes_that_message_alone() {
    let mail = Mailbox::with_a_conversation();
    mail.expand();
    let middle = row_id(MIDDLE);
    mail.click(middle);
    assert_eq!((mail.marked(), mail.read()), (vec![middle], MIDDLE));

    mail.act("star");
    assert_eq!(mail.numbers(STARRED), [MIDDLE]);
    mail.act("mark_unread");
    assert_eq!(mail.numbers(UNREAD), [MIDDLE]);

    // From the row's menu or its buttons, whichever row is marked.
    let handle = mail.runtime.handle();
    let oldest = row_id(OLDEST);
    crate::perform_mail_list_action(&mail.app, &mail.state, handle, oldest, "star", true).unwrap();
    mail.until("starred", || mail.numbers(STARRED).len() == 2);
    assert_eq!(mail.numbers(STARRED), [OLDEST, MIDDLE]);

    mail.act("trash");
    assert_eq!(mail.numbers(TRASHED), [MIDDLE]);
    let notice = mail.app.global::<Notice>();
    let message = notice.get_message();
    assert_eq!(message.key, "{} messages moved to Trash.");
    assert_eq!(message.argument, "1");
    assert!(notice.get_can_undo());
    notice.invoke_act();
    mail.until("brought back", || mail.numbers(TRASHED).is_empty());

    // The conversation's own row still stands for all of it.
    mail.click(20);
    mail.act("trash");
    assert_eq!(mail.numbers(TRASHED), [NEWEST, OLDEST, MIDDLE]);
    let message = notice.get_message();
    assert_eq!(message.key, "{} conversations moved to Trash.");
    mail.app.hide().unwrap();
}

/// A label's key marks the opened message alone as well.
#[test]
fn a_label_key_labels_the_opened_message_alone() {
    let mail = Mailbox::with_a_conversation();
    mail.write("INSERT INTO labels (id, name, keyword) VALUES (90, 'Receipts', 'receipts')");
    crate::label_keys::register(&mail.app, &mail.state);
    mail.expand();
    mail.click(row_id(MIDDLE));
    mail.state.borrow_mut().labels = vec![flectar_mail_core::models::Label {
        id: 90,
        name: "Receipts".into(),
        color: String::new(),
        keyword: "receipts".into(),
        position: 0,
        owner_account_id: None,
        is_auto: false,
        list_visibility: Default::default(),
    }];
    const LABELLED: &str = "SELECT message_id FROM message_labels WHERE label_id = 90";
    mail.app
        .global::<LabelKeys>()
        .invoke_press(1, row_id(MIDDLE));
    mail.until("labelled", || !mail.numbers(LABELLED).is_empty());
    assert_eq!(mail.numbers(LABELLED), [MIDDLE]);
    mail.app.hide().unwrap();
}

/// After a message the next row opens, whatever that is. After a
/// conversation the next conversation does, as the user chose.
#[test]
fn the_row_after_a_deleted_message_is_marked() {
    let mail = Mailbox::with_a_conversation();
    mail.app
        .global::<AfterRemoval>()
        .set_choice("previous".into());
    mail.expand();
    mail.click(row_id(NEWEST));
    mail.act("trash");
    assert_eq!(mail.marked(), [row_id(MIDDLE)]);
    assert_eq!(mail.read(), MIDDLE);
    mail.act("trash");
    assert_eq!(mail.marked(), [row_id(OLDEST)]);
    assert_eq!(mail.read(), OLDEST);
    assert_eq!(mail.numbers(TRASHED), [NEWEST, MIDDLE]);
    mail.app.hide().unwrap();
}

/// The last message of a conversation is followed by the next conversation.
#[test]
fn the_next_conversation_follows_the_last_opened_message() {
    let mail = Mailbox::with_a_conversation();
    mail.expand();
    mail.click(row_id(OLDEST));
    mail.act("trash");
    assert_eq!(mail.marked(), [19]);
    assert_eq!(mail.numbers(TRASHED), [OLDEST]);

    // The whole conversation takes its opened messages with it.
    mail.app
        .global::<AfterRemoval>()
        .set_choice("previous".into());
    mail.click(20);
    mail.act("trash");
    assert_eq!(mail.marked(), [21]);
    assert_eq!(mail.listed(), [21, 19]);
    mail.app.hide().unwrap();
}

/// Who chose to come back to the list does so after one message too.
#[test]
fn a_deleted_message_goes_back_to_the_list_as_chosen() {
    let mail = Mailbox::with_a_conversation();
    mail.app.global::<AfterRemoval>().set_choice("list".into());
    mail.expand();
    mail.click(row_id(MIDDLE));
    mail.act("trash");
    assert!(mail.marked().is_empty());
    assert!(!mail.app.get_has_selected());
    assert!(mail.state.borrow().preview_closed);
    mail.app.hide().unwrap();
}

/// The marked message can be gone without anything done here. What the reader
/// shows then is marked, so that the keys have a row to go on from.
#[test]
fn a_marked_message_that_is_gone_leaves_what_the_reader_shows_marked() {
    let mail = Mailbox::with_a_conversation();
    mail.expand();
    mail.click(row_id(MIDDLE));
    mail.write("DELETE FROM messages WHERE id = 119");
    mail.write("UPDATE threads SET message_count = 2 WHERE id = 20");
    // The list is read again first, where the conversation stands in.
    mail_work::refresh(&mail.app, &mail.state, mail.runtime.handle(), true, &[]).unwrap();
    mail.settle();
    assert_eq!((mail.marked(), mail.read()), (vec![20], MIDDLE));
    mail.settle_all();
    assert_ne!(mail.read(), MIDDLE);
    assert_eq!(mail.marked(), [row_id(mail.read())]);
    assert_eq!(mail.listed(), [21, 20, row_id(20), row_id(OLDEST), 19]);

    // One message is left, which is a row like any other.
    mail.write("DELETE FROM messages WHERE id = 118");
    mail.write("UPDATE threads SET message_count = 1 WHERE id = 20");
    mail.refresh();
    assert_eq!(mail.listed(), [21, 20, 19]);
    assert_eq!(mail.marked(), [20]);
    mail.app.hide().unwrap();
}

/// A click returns at once, and the workers read no message's text.
#[test]
fn a_conversation_is_read_by_the_workers_and_without_its_text() {
    let mail = Mailbox::with_a_conversation();
    mail.write(
        "INSERT INTO message_bodies (message_id, text_body)
         SELECT id, 'The whole text' FROM messages WHERE thread_id = 20",
    );
    mail.app.invoke_toggle_thread_expanded(20);
    assert_eq!(mail.listed(), [21, 20, 19]);
    mail.until("opened", || mail.listed().len() > 3);
    let [newest, middle, oldest] = [NEWEST, MIDDLE, OLDEST].map(row_id);
    assert_eq!(mail.listed(), [21, 20, newest, middle, oldest, 19]);
    {
        let state = mail.state.borrow();
        let rows = state.opened_threads.messages(20).unwrap();
        assert!(
            rows.iter()
                .all(|row| row.text.is_none() && row.html.is_none())
        );
    }
    // Closed while it is still read, it stays closed.
    mail.app.invoke_toggle_thread_expanded(20);
    assert_eq!(mail.listed(), [21, 20, 19]);
    mail.app.invoke_toggle_thread_expanded(20);
    mail.app.invoke_toggle_thread_expanded(20);
    for _ in 0..20 {
        mail.runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        mail.app.invoke_drain_opened_threads();
    }
    assert_eq!(mail.listed(), [21, 20, 19]);
    mail.app.hide().unwrap();
}

/// A refresh reads the opened conversations again with the rest of the list.
#[test]
fn a_refresh_brings_an_opened_conversation_up_to_date() {
    let mail = Mailbox::with_a_conversation();
    mail.expand();
    mail.write(
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (120,1,20,1,120,'Window','third@example.test',20,0,'cached')",
    );
    mail.write("UPDATE threads SET message_count = 4, unread_count = 1 WHERE id = 20");
    mail.write("UPDATE messages SET is_starred = 1 WHERE id = 118");
    mail.refresh();
    let ids = [120, NEWEST, MIDDLE, OLDEST].map(row_id);
    assert_eq!(mail.listed()[2..6], ids);
    let entries = mail.app.get_mail_list_entries();
    let row = |id: i32| {
        let mut entries = entries.iter();
        entries.find(|entry| entry.email.id == id).unwrap().email
    };
    assert!(row(ids[0]).unread);
    assert!(row(ids[3]).starred);
    mail.app.hide().unwrap();
}

/// The drafts and the scheduled messages of a conversation open nothing.
#[test]
fn a_conversation_s_drafts_open_nothing() {
    let mail = Mailbox::with_a_conversation();
    for scheduled in [false, true] {
        {
            let mut state = mail.state.borrow_mut();
            let row = state.messages.iter_mut().find(|row| row.id == 20).unwrap();
            (row.in_drafts, row.in_scheduled) = (!scheduled, scheduled);
            assert!(crate::mail::OpenedRow::of(row).is_none());
        }
        mail.app.invoke_toggle_thread_expanded(20);
        assert!(!mail.state.borrow().opened_threads.opens(20));
    }
    mail.app.hide().unwrap();
}
