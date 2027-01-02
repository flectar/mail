//! Conversations opened in the list, whose messages are rows of their own.
use super::*;
use crate::opened_threads::{self, row_id};

/// The messages of conversation 20 as the list has them, newest first.
const NEWEST: i32 = 20;
const MIDDLE: i32 = 119;
const OLDEST: i32 = 118;

/// The inbox with a conversation of three messages, which is row 20, and the
/// list's clicks handled as in the app.
struct Opened {
    mail: Mailbox,
    /// What the reader waits for, and the last read it asked for.
    pending: Rc<mail_view_model::PendingBody>,
    requests: tokio::sync::watch::Receiver<Option<mail_view_model::BodyRequest>>,
}

impl std::ops::Deref for Opened {
    type Target = Mailbox;
    fn deref(&self) -> &Mailbox {
        &self.mail
    }
}

impl Opened {
    fn new() -> Self {
        let mail = Mailbox::new(two_threads(), Duration::from_secs(60));
        mail.write(
            "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
             VALUES (118,1,20,1,118,'Window','first@example.test',18,1,'cached'),
                    (119,1,20,1,119,'Window','second@example.test',19,1,'cached')",
        );
        mail.write("UPDATE threads SET message_count = 3 WHERE id = 20");
        mail.write(
            "INSERT INTO folders (id,account_id,path,role)
             VALUES (3,1,'Projects',NULL), (8,1,'Spam','spam'), (9,1,'Trash','trash')",
        );
        let handle = mail.runtime.handle().clone();
        opened_threads::register(&mail.app, &mail.state, &handle);
        crate::undo::install(
            &mail.app,
            &mail.state,
            &handle,
            ExternalUrlOpener::default(),
        );
        crate::handle_row_clicks(&mail.app, &mail.state, &handle);
        let (weak, held) = (mail.app.as_weak(), Rc::clone(&mail.state));
        mail.app.on_message_action(move |action| {
            crate::perform_selected_action(&weak.unwrap(), &held, &handle, &action).unwrap();
        });
        let (weak, held) = (mail.app.as_weak(), Rc::clone(&mail.state));
        let handle = mail.runtime.handle().clone();
        mail.app.on_message_action_for_email(move |id, action| {
            let app = weak.unwrap();
            let _ = crate::perform_mail_list_action(&app, &held, &handle, id, &action, false);
        });
        let pending = Rc::new(mail_view_model::PendingBody::default());
        let (asks, requests) = tokio::sync::watch::channel(None);
        let (held, waits) = (Rc::clone(&mail.state), Rc::clone(&pending));
        let generation = Cell::new(0);
        mail.app.global::<EmailReader>().on_ensure_body(move |id| {
            mail_view_model::ensure_body(&held.borrow(), id, &waits, &generation, &asks);
        });
        mail.choose(Scope::UNIFIED_INBOX);
        mail.settle();
        Self {
            mail,
            pending,
            requests,
        }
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

    /// Settles, and reads the open conversation again, as the app does when
    /// its mail changed.
    fn settle_all(&self) {
        self.settle();
        let open = mail_view_model::open_conversation(&self.state.borrow());
        let Some(open) = open else {
            return;
        };
        self.app.global::<EmailReader>().invoke_ensure_body(open);
        self.pending.set(None);
        let request = self.requests.borrow().clone();
        let (_, (core, row, message)) = request.unwrap();
        let read = core.load_conversation(&row, message);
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
        self.read_list();
        self.settle_all();
    }

    /// The list is read again, and the reader not yet.
    fn read_list(&self) {
        mail_work::refresh(&self.app, &self.state, self.runtime.handle(), true, &[]).unwrap();
        self.settle();
    }

    /// The row `id` of the list.
    fn row(&self, id: i32) -> EmailRow {
        let entries = self.app.get_mail_list_entries();
        let mut entries = entries.iter().filter(|entry| !entry.is_header);
        entries.find(|entry| entry.email.id == id).unwrap().email
    }

    fn choose_trash(&self) {
        self.choose(Scope::Account {
            account_id: 1,
            mailbox: StandardMailbox::Trash,
        });
        self.settle_all();
    }

    /// Answers the question before mail is deleted for good with yes.
    fn confirm(&self) {
        answer(&self.mail, "Delete permanently");
        self.until("done", || !mail_work::actions_pending(&self.state.borrow()));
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
/// The mail that waits for the server to delete it. It stays until then.
const DELETED: &str = "SELECT message_id FROM pending_actions WHERE kind = 'delete_permanently'";
const UNREAD: &str = "SELECT id FROM messages WHERE is_read = 0 ORDER BY id";

/// What is marked is what an action takes, and Undo names and brings back
/// that one message.
#[test]
fn an_action_on_an_opened_message_takes_that_message_alone() {
    let mail = Opened::new();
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
    let mail = Opened::new();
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
    let mail = Opened::new();
    mail.app
        .global::<AfterRemoval>()
        .set_choice("previous".into());
    mail.expand();
    mail.click(row_id(NEWEST));
    mail.act("trash");
    assert_eq!(mail.marked(), [row_id(MIDDLE)]);
    assert_eq!(mail.read(), MIDDLE);
    // The one that is left is a row like any other, and the reader shows it.
    mail.act("trash");
    assert_eq!((mail.marked(), mail.read()), (vec![20], OLDEST));
    assert_eq!(mail.listed(), [21, 20, 19]);
    assert_eq!(mail.numbers(TRASHED), [NEWEST, MIDDLE]);
    mail.app.hide().unwrap();
}

/// The last message of a conversation is followed by the next conversation.
#[test]
fn the_next_conversation_follows_the_last_opened_message() {
    let mail = Opened::new();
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
    let mail = Opened::new();
    mail.app.global::<AfterRemoval>().set_choice("list".into());
    mail.expand();
    mail.click(row_id(MIDDLE));
    mail.act("trash");
    assert!(mail.marked().is_empty());
    assert!(!mail.app.get_has_selected());
    assert!(mail.state.borrow().preview_closed);
    mail.app.hide().unwrap();
}

/// The marked message can be gone without anything done here. The list marks
/// the one that took its place as it is read, before the reader is, so no key
/// takes the whole conversation in between. That one stays unread.
#[test]
fn the_row_that_takes_the_place_of_a_message_that_is_gone_is_marked_at_once() {
    let mail = Opened::new();
    let opened = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&opened);
    mail.app.on_mark_opened(move |id| log.borrow_mut().push(id));
    mail.expand();
    mail.click(row_id(MIDDLE));
    assert_eq!(opened.take(), [row_id(MIDDLE)]);
    mail.write("DELETE FROM messages WHERE id = 119");
    mail.write("UPDATE threads SET message_count = 2 WHERE id = 20");
    mail.read_list();
    let oldest = row_id(OLDEST);
    assert_eq!((mail.marked(), mail.read()), (vec![oldest], OLDEST));
    mail.settle_all();
    assert_eq!((mail.marked(), mail.read()), (vec![oldest], OLDEST));
    assert_eq!(mail.listed(), [21, 20, row_id(NEWEST), oldest, 19]);

    // After a conversation's last row comes the next conversation. What is
    // left of this one is a row like any other.
    mail.write("DELETE FROM messages WHERE id = 118");
    mail.write("UPDATE threads SET message_count = 1 WHERE id = 20");
    mail.read_list();
    assert_eq!(mail.listed(), [21, 20, 19]);
    assert_eq!(mail.marked(), [19]);
    assert!(opened.take().is_empty());
    mail.app.hide().unwrap();
}

/// The list shows the messages it is about, and the number says how many they
/// are. So no step and no second Delete lands on one in Trash.
#[test]
fn an_opened_conversation_has_the_messages_its_list_is_about() {
    let mail = Opened::new();
    mail.write("UPDATE messages SET folder_id = 9 WHERE id IN (118, 119)");
    mail.write(
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (117,1,20,1,117,'Window','first@example.test',17,1,'cached')",
    );
    mail.write("UPDATE threads SET message_count = 4 WHERE id = 20");
    mail.refresh();
    assert_eq!(mail.row(20).message_count, 2);
    mail.expand();
    assert_eq!(mail.listed(), [21, 20, row_id(NEWEST), row_id(117), 19]);
    mail.click(row_id(NEWEST));
    mail.act("trash");
    assert_eq!((mail.marked(), mail.read()), (vec![20], 117));
    assert_eq!(mail.row(20).message_count, 1);
    mail.act("trash");
    assert_eq!(mail.marked(), [19]);
    assert_eq!(mail.numbers(TRASHED), [NEWEST, 117, OLDEST, MIDDLE]);

    // Trash has the others. Once the server has deleted one there, the next
    // opens.
    mail.choose_trash();
    mail.write("UPDATE messages SET folder_id = 1 WHERE id = 117");
    mail.refresh();
    assert_eq!(mail.row(20).message_count, 3);
    mail.app.invoke_toggle_thread_expanded(20);
    mail.until("opened", || mail.listed().len() > 1);
    let rows = [NEWEST, MIDDLE, OLDEST].map(row_id);
    assert_eq!(mail.listed()[1..], rows);
    mail.click(rows[1]);
    mail.act("delete_permanently");
    assert_eq!(mail.numbers(DELETED), [MIDDLE]);
    assert_eq!(mail.marked(), [rows[1]]);
    mail.write("DELETE FROM messages WHERE id = 119");
    mail.read_list();
    assert_eq!((mail.marked(), mail.read()), (vec![rows[2]], OLDEST));
    mail.app.hide().unwrap();
}

/// A folder inside Trash lists what was thrown away with it, so a conversation
/// opens that there and not what is left of it elsewhere.
#[test]
fn a_folder_inside_trash_opens_what_is_in_trash() {
    let mail = Opened::new();
    mail.write(
        "INSERT INTO folders (id,account_id,parent_id,path,role) VALUES (10,1,9,'Trash/Old',NULL)",
    );
    mail.write("UPDATE messages SET folder_id = 10 WHERE id IN (118, 119)");
    mail.choose(Scope::Folder(10));
    mail.settle_all();
    assert_eq!(mail.row(20).message_count, 2);
    mail.app.invoke_toggle_thread_expanded(20);
    mail.until("opened", || mail.listed().len() > 1);
    assert_eq!(mail.listed(), [20, row_id(MIDDLE), row_id(OLDEST)]);

    mail.choose(Scope::UNIFIED_INBOX);
    mail.settle_all();
    assert_eq!(mail.row(20).message_count, 1);
    mail.app.hide().unwrap();
}

/// The question is about the message that was marked as it was asked. When
/// that is gone by the yes, nothing else is deleted.
#[test]
fn deleting_for_good_takes_the_message_it_asked_about() {
    let mail = Opened::new();
    mail.write("UPDATE messages SET folder_id = 9 WHERE thread_id = 20");
    mail.choose_trash();
    mail.app.invoke_toggle_thread_expanded(20);
    mail.until("opened", || mail.listed().len() > 1);
    mail.click(row_id(MIDDLE));
    let ask = || {
        let app = &mail.app;
        app.invoke_confirm_trash_deletion("selected".into(), -1);
    };
    ask();
    mail.write("DELETE FROM messages WHERE id = 119");
    mail.write("UPDATE threads SET message_count = 2 WHERE id = 20");
    mail.read_list();
    assert_eq!(mail.marked(), [row_id(OLDEST)]);
    mail.confirm();
    assert!(mail.numbers(DELETED).is_empty());

    ask();
    mail.confirm();
    assert_eq!(mail.numbers(DELETED), [OLDEST]);
    mail.app.hide().unwrap();
}

/// A reply can be in the list before the reader has it. A click on it has the
/// reader read the conversation again and go on to it.
#[test]
fn a_reply_that_just_came_opens_once_it_is_read() {
    let mail = Opened::new();
    mail.expand();
    mail.click(row_id(MIDDLE));
    mail.write(
        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
         VALUES (120,1,20,1,120,'Window','third@example.test',20,0,'cached')",
    );
    mail.write("UPDATE threads SET message_count = 4, unread_count = 1 WHERE id = 20");
    mail.read_list();
    let reply = row_id(120);
    mail.app.invoke_select_email(reply);
    assert_eq!((mail.marked(), mail.read()), (vec![reply], MIDDLE));
    let waits = mail.pending.get().map(|(row, message, ..)| (row, message));
    assert_eq!(waits, Some((20, Some(120))));
    mail.settle_all();
    assert_eq!((mail.marked(), mail.read()), (vec![reply], 120));
    mail.settle_all();
    assert_eq!(mail.read(), 120);
    mail.app.hide().unwrap();
}

/// Archive, Move to and spam take the marked message alone as well. In the
/// Inbox an archived message has nothing left to archive.
#[test]
fn a_message_is_archived_moved_and_marked_as_spam_alone() {
    const PLACES: &str = "SELECT folder_id FROM messages WHERE thread_id = 20 ORDER BY id";
    let mail = Opened::new();
    mail.expand();
    let [newest, middle, oldest] = [NEWEST, MIDDLE, OLDEST].map(row_id);
    mail.click(middle);
    assert!(!mail.row(middle).limits.archives_nothing);
    mail.act("archive");
    assert_eq!(mail.numbers(PLACES), [1, 1, 2]);
    assert_eq!((mail.marked(), mail.read()), (vec![oldest], OLDEST));
    assert!(mail.row(middle).limits.archives_nothing);
    assert!(!mail.row(oldest).limits.archives_nothing);

    let projects = Scope::Folder(3);
    let row = {
        let mut state = mail.state.borrow_mut();
        state.mailboxes = vec![crate::mail_drop_tests::mailbox(projects, 3, "Projects")];
        state.marked_row().unwrap().clone()
    };
    let filed = Filed::of([(MailTarget::of(&row).unwrap(), vec![1])].into_iter());
    perform_mail_move(&mail.state, &[row], None, &filed, (projects, 1, 3)).unwrap();
    mail.until("moved", || {
        !mail_work::actions_pending(&mail.state.borrow())
    });
    assert_eq!(mail.numbers(PLACES), [1, 3, 2]);

    mail.click(newest);
    mail.act("spam");
    assert_eq!(mail.numbers(PLACES), [8, 3, 2]);
    mail.app.hide().unwrap();
}

/// A click returns at once, and the workers read no message's text.
#[test]
fn a_conversation_is_read_by_the_workers_and_without_its_text() {
    let mail = Opened::new();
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
    let mail = Opened::new();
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
    assert!(mail.row(ids[0]).unread);
    assert!(mail.row(ids[3]).starred);
    mail.app.hide().unwrap();
}

/// The drafts and the scheduled messages of a conversation open nothing.
#[test]
fn a_conversation_s_drafts_open_nothing() {
    let mail = Opened::new();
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

/// An opened message's row copies the link to that message, and a click on it
/// marks that one read. The conversation's row copies the newest one's.
#[test]
fn an_opened_message_has_its_own_link_and_is_read_alone() {
    let mail = Opened::new();
    mail.write("UPDATE messages SET message_id = id || '@mail.example' WHERE thread_id = 20");
    mail.write("UPDATE messages SET is_read = 0 WHERE thread_id = 20");
    mail.write("UPDATE threads SET unread_count = 3 WHERE id = 20");
    mail.refresh();
    mail.expand();
    let middle = row_id(MIDDLE);
    assert_eq!(mail.row(20).link, "mid:20@mail.example");
    assert_eq!(mail.row(row_id(NEWEST)).link, "mid:20@mail.example");
    assert_eq!(mail.row(middle).link, "mid:119@mail.example");

    let marked = Rc::new(RefCell::new(None));
    let (log, held) = (Rc::clone(&marked), Rc::clone(&mail.state));
    mail.app.on_mark_opened(move |id| {
        *log.borrow_mut() = crate::read_marking::opened(&held.borrow(), id);
    });
    mail.click(middle);
    let one = MailTarget::Message {
        id: 119,
        thread_id: 20,
    };
    assert_eq!(marked.take(), Some(one));
    mail.click(20);
    assert_eq!(marked.take(), Some(MailTarget::Thread(20)));
    mail.app.hide().unwrap();
}
