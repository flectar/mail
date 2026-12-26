use super::*;
use crate::reader_window_tests::{Inbox, inbox_with_events, until, write};

fn ignored(inbox: &Inbox) -> Vec<i64> {
    let core = inbox.core.file_core();
    let mail = inbox.runtime.block_on(core.ignored_mail()).unwrap();
    let mut threads = mail.threads.into_iter().collect::<Vec<_>>();
    threads.sort_unstable();
    threads
}

/// The conversations the list marks.
fn marked() -> usize {
    IGNORED.with_borrow(|mail| mail.threads.len())
}

/// The entry in either menu takes every checked conversation, and one Undo
/// takes the choice back for all of them.
#[test]
fn checked_conversations_are_ignored_together_and_undone_together() {
    let (inbox, events) = inbox_with_events();
    let named = "UPDATE messages SET message_id = 'mail-' || id || '@example.test'";
    write(&inbox, named);
    let (app, state) = (&inbox.app, &inbox.state);
    crate::undo::install(
        app,
        state,
        inbox.runtime.handle(),
        ExternalUrlOpener::default(),
    );
    install(app, state, inbox.runtime.handle());
    let (menu, notice) = (app.global::<IgnoreMail>(), app.global::<Notice>());
    show_checked(app, &state.borrow());
    assert!(!menu.get_can_ignore_checked(), "nothing is checked");

    let rows = state.borrow().messages.iter().map(|row| row.id).collect();
    state.borrow_mut().checked_ids = rows;
    show_checked(app, &state.borrow());
    assert!(menu.get_can_ignore_checked() && !menu.get_checked_ignored());

    menu.invoke_ignore_checked(true);
    until(&inbox, &events, || marked() == 2);
    assert_eq!(ignored(&inbox), [1, 2]);
    assert!(menu.get_checked_ignored());
    let told = notice.get_message();
    assert_eq!(told.key, "{} conversations ignored.");
    assert_eq!(told.argument, "2");
    assert!(notice.get_can_undo());

    notice.invoke_act();
    until(&inbox, &events, || ignored(&inbox).is_empty());
    mail_changed(app);
    until(&inbox, &events, || marked() == 0);
    assert!(!menu.get_checked_ignored());

    // The menu of one checked row takes the others along, and ends it for all.
    let row = state.borrow().messages[0].id;
    menu.invoke_ignore_row(row, true);
    until(&inbox, &events, || marked() == 2);
    menu.invoke_ignore_row(row, false);
    until(&inbox, &events, || marked() == 0);
    assert!(ignored(&inbox).is_empty());

    // Nothing would know the replies to mail without a Message-ID.
    write(
        &inbox,
        "UPDATE messages SET message_id = NULL WHERE thread_id = 2",
    );
    menu.invoke_ignore_checked(true);
    until(&inbox, &events, || marked() == 1);
    assert_eq!(notice.get_message().argument, "1");
    menu.invoke_ignore_checked(false);
    until(&inbox, &events, || marked() == 0);
    write(&inbox, named);

    // The menu of a row that isn't checked takes that one alone.
    state.borrow_mut().checked_ids.clear();
    menu.invoke_ignore_row(row, true);
    until(&inbox, &events, || marked() == 1);
}
