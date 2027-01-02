//! Show the quoted message in replies (open_quote.rs).

use super::reader_reply_tests::{Reading, reading};
use super::*;
use crate::OpenQuote;
use flectar_mail_core::models::MessageFormat;

impl Reading {
    /// Whether the composer in the main window shows the original, once the
    /// account's settings are here.
    fn quote_is_open(&self) -> bool {
        self.until(|| self.composers.in_app().is_some());
        let session = self.composers.in_app().unwrap();
        let host = session.host().unwrap();
        self.until(|| host.preferences().get_composer_preferences_ready());
        host.ui().get_quote_expanded()
    }

    fn answers_with(&self, action: &str) -> bool {
        self.inbox.app.invoke_compose_message_action(action.into());
        self.quote_is_open()
    }

    fn put_away(&self) {
        self.composers.in_app().unwrap().dispose();
        self.turn();
    }
}

#[test]
fn a_new_reply_shows_its_original_when_settings_say_so() {
    let reading = reading();
    for shown in [false, true, false] {
        show_quote_in_replies(&reading.inbox.app, shown);
        for (action, open) in [("reply", shown), ("reply_all", shown), ("forward", true)] {
            assert_eq!(reading.answers_with(action), open, "{action}, {shown}");
            let session = reading.composers.in_app().unwrap();
            // The reply is written above it.
            assert_eq!(session.document.borrow().selection().start, 0, "{action}");
            reading.put_away();
        }
    }
}

#[test]
fn an_original_that_was_removed_comes_back_as_new_replies_show_it() {
    let reading = reading();
    for shown in [false, true] {
        show_quote_in_replies(&reading.inbox.app, shown);
        reading.answers_with("reply");
        let session = reading.composers.in_app().unwrap();
        session.remove_quote();
        assert!(!reading.quote_is_open());
        session.restore_quote();
        assert_eq!(reading.quote_is_open(), shown);
        reading.put_away();
    }
}

#[test]
fn a_draft_of_a_reply_opens_with_its_original_folded() {
    let reading = reading();
    show_quote_in_replies(&reading.inbox.app, true);
    assert!(reading.answers_with("reply"));
    let session = reading.composers.in_app().unwrap();
    // A plain text draft has the original in its text.
    session.set_plain_text(false);
    session.edit_outside_field(|document| document.insert_text("Yes, please."));
    session.save_to_drafts();
    reading.until(|| reading.sessions().is_empty());

    reading.show(1);
    reading.until(|| reading.field().get_continues());
    reading.field().invoke_go_on(0, 0);
    assert!(!reading.quote_is_open());
    let session = reading.composers.in_app().unwrap();
    assert_eq!(session.host().unwrap().ui().get_quote(), "reply");
}

/// The field under a message has no room for it, the composer that the reply goes on in does.
#[test]
fn a_reply_from_the_field_shows_its_original_in_the_composer() {
    let reading = reading();
    show_quote_in_replies(&reading.inbox.app, true);
    reading.type_in("Yes, please.");
    let session = reading.session();
    assert!(!session.host().unwrap().ui().get_quote_expanded());
    reading.field().invoke_go_on(0, 0);
    assert!(reading.quote_is_open());
}

/// The account's settings come after the composer, and the original with them.
#[test]
fn the_original_waits_for_the_settings_of_the_account() {
    let reading = reading();
    show_quote_in_replies(&reading.inbox.app, true);
    let core = reading.inbox.core.file_core();
    let expanded = || {
        let session = reading.composers.in_app().unwrap();
        session.host().unwrap().ui().get_quote_expanded()
    };
    for (below, format) in [
        (false, MessageFormat::Formatted),
        (false, MessageFormat::PlainText),
        (true, MessageFormat::Formatted),
        (true, MessageFormat::PlainText),
    ] {
        let case = format!("{below}, {format:?}");
        reading
            .inbox
            .runtime
            .block_on(async {
                core.set_account_reply_below_quote(1, below).await?;
                core.set_account_message_format(1, format, false).await
            })
            .unwrap();
        reading
            .inbox
            .app
            .invoke_compose_message_action("reply".into());
        assert!(!expanded(), "{case}");
        // An account that answers below the original has it in the text.
        assert_eq!(reading.quote_is_open(), !below, "{case}");
        let session = reading.composers.in_app().unwrap();
        let host = session.host().unwrap();
        assert_eq!(host.ui().get_quote().is_empty(), below, "{case}");
        let plain = format == MessageFormat::PlainText;
        assert_eq!(session.plain_text.get(), plain, "{case}");
        reading.put_away();
    }
}

#[test]
fn the_original_opens_though_the_settings_cannot_be_read() {
    let reading = reading();
    show_quote_in_replies(&reading.inbox.app, true);
    let app = &reading.inbox.app;
    app.invoke_compose_message_action("reply".into());
    let session = reading.composers.in_app().unwrap();
    let host = session.host().unwrap();
    assert!(!host.ui().get_quote_expanded());
    session.preferences_loaded(1, Err("no".into()));
    assert!(host.ui().get_quote_expanded());
}

/// What someone does before the settings are here is theirs.
#[test]
fn a_reply_keeps_what_was_done_before_its_original_opens() {
    let reading = reading();
    show_quote_in_replies(&reading.inbox.app, true);
    let app = &reading.inbox.app;
    let begin = || {
        app.invoke_compose_message_action("reply".into());
        reading.composers.in_app().unwrap()
    };

    let session = begin();
    session.edit_outside_field(|document| document.insert_text("Yes"));
    let cursor = session.document.borrow().selection();
    assert!(reading.quote_is_open());
    assert!(session.document.borrow().text().starts_with("Yes"));
    assert_eq!(session.document.borrow().selection(), cursor);
    reading.put_away();

    // Opened and folded by hand.
    let session = begin();
    let host = session.host().unwrap();
    for open in [true, false] {
        host.ui().set_quote_expanded(open);
        session.layout_changed();
    }
    assert!(!reading.quote_is_open());
    reading.put_away();

    // Removed.
    begin().remove_quote();
    assert!(!reading.quote_is_open());
    reading.put_away();

    // Closed, with another message in its place.
    begin().dispose();
    app.invoke_open_compose("".into());
    assert!(!reading.quote_is_open());
}

#[test]
fn the_switch_is_kept() {
    let reading = reading();
    let core = reading.inbox.core.file_core();
    let saved = || {
        let settings = reading.inbox.runtime.block_on(core.get_settings());
        settings.unwrap().show_quote_in_replies
    };
    assert!(!saved());
    for on in [true, false] {
        let switch = reading.inbox.app.global::<OpenQuote>();
        switch.set_in_replies(on);
        switch.invoke_set_in_replies(on);
        assert_eq!(saved(), on);
        assert_eq!(reading.answers_with("reply"), on);
        reading.put_away();
    }
}
