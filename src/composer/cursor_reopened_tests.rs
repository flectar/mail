//! Where the cursor is in a saved message that opens again (#1843).

use super::kept_drafts_tests::{drafts, setup_with_core};
use super::tests::{Setup, config, identities, on_screen, pick_time, press_key, settle, signature};
use super::*;

const ORIGINAL: &str = "Hello\n\nMarta\nRegards";
const QUOTED: &str = "Marta wrote:\n> Hello\n>\n> Marta\n> Regards";

/// The account's preferences arrive, with "Alex" as its signature, under a `-- ` line when
/// `line` says so.
fn preferences_arrive(session: &ComposeSession, line: bool) {
    let settings = Settings {
        signature_list: vec![signature("<div>Alex</div>")],
        ..Default::default()
    };
    let mut account = config(1, "me@example.test");
    account.settings.signature_separator = line;
    let senders = identities(1, ["me@example.test", "team@example.test"]);
    session.apply_preferences(1, Ok((settings, vec![account], senders)));
}

fn message(setup: &Setup, mode: &str, plain: bool, text: &str) -> Rc<ComposeSession> {
    slint::platform::update_timers_and_animations();
    if let Some(open) = setup.composers.in_app() {
        open.dispose();
    }
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    preferences_arrive(&session, true);
    session.set_plain_text(plain);
    session.intent.borrow_mut().mode = mode.into();
    session.edit(|document| document.insert_text(text));
    session
}

/// A reply with the original below its text.
fn reply(setup: &Setup, plain: bool, text: &str) -> Rc<ComposeSession> {
    let session = message(setup, "reply", plain, text);
    let host = session.host().unwrap();
    let quote = ComposeQuote::reply("Marta wrote:", ORIGINAL, None);
    session.set_quote(&host.ui(), Some(quote));
    session
}

/// Saves the message and opens it again from Drafts.
fn reopened(
    setup: &Setup,
    core: &CoreMailSource,
    session: Rc<ComposeSession>,
) -> Rc<ComposeSession> {
    session.save_to_drafts();
    assert!(session.disposed.get());
    open_last(setup, core)
}

fn open_last(setup: &Setup, core: &CoreMailSource) -> Rc<ComposeSession> {
    slint::platform::update_timers_and_animations();
    let draft_id = *drafts(setup, core).last().unwrap();
    let (draft, _hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(draft_id))
        .unwrap();
    setup.composers.show_draft(&setup.app, draft);
    setup.composers.in_app().unwrap()
}

/// What the message says with "|" at the cursor, which the window has in the same place.
fn with_cursor(session: &ComposeSession) -> String {
    let document = session.document.borrow();
    let selection = document.selection();
    assert_eq!(selection.start, selection.end);
    let host = session.host().unwrap();
    let ui = host.ui();
    assert_eq!(ui.get_body(), document.text());
    assert_eq!(ui.get_selection_start(), selection.start);
    assert_eq!(ui.get_selection_end(), selection.end);
    let (above, below) = document.text().split_at(selection.start as usize);
    format!("{above}|{below}")
}

#[test]
fn typing_in_a_reopened_plain_reply_goes_on_above_the_original() {
    let (setup, core) = setup_with_core();
    on_screen(&setup.app);
    let session = reopened(&setup, &core, reply(&setup, true, "Yes"));
    let host = session.host().unwrap();
    settle(host.window());
    press_key(host.window(), "!");
    settle(host.window());
    assert_eq!(with_cursor(&session), format!("Yes!|\n\n{QUOTED}"));
}

#[test]
fn typing_in_a_reopened_reply_goes_on_right_above_the_signature() {
    let (setup, core) = setup_with_core();
    on_screen(&setup.app);
    let session = reply(&setup, true, "Yes");
    session.choose_signature(1);
    let session = reopened(&setup, &core, session);
    let host = session.host().unwrap();
    settle(host.window());
    preferences_arrive(&session, true);
    settle(host.window());
    press_key(host.window(), "!");
    settle(host.window());
    assert_eq!(with_cursor(&session), format!("Yes!|\n\nAlex\n\n{QUOTED}"));
}

#[test]
fn a_reopened_reply_has_its_cursor_after_the_own_text() {
    let (setup, core) = setup_with_core();
    let marked = QUOTED.replace("\n>\n", "\n> \n").replace("\n>", "\n│");
    // Below the editor, left out, and as text the person turned it into.
    let formatted = reply(&setup, false, "Yes");
    assert_eq!(with_cursor(&reopened(&setup, &core, formatted)), "Yes|");
    let left_out = message(&setup, "reply", true, "Yes");
    assert_eq!(with_cursor(&reopened(&setup, &core, left_out)), "Yes|");
    for plain in [true, false] {
        let quoted = if plain { QUOTED } else { &marked };
        let by_hand = message(&setup, "reply_all", plain, &format!("Yes\n\n{quoted}"));
        assert_eq!(
            with_cursor(&reopened(&setup, &core, by_hand)),
            format!("Yes|\n\n{quoted}")
        );
        let line = quoted.lines().last().unwrap();
        for expected in [
            // Below the original.
            format!("Yes\n\n{quoted}\n\nMore|"),
            format!("{quoted}\n\nYes|"),
            // Between its lines, and under a line quoted by hand, with or without a word on
            // whose it is.
            format!("{quoted}\nYes|\n{line}"),
            format!("{line}\nYes|\n\n{quoted}"),
            format!("You said:\n{line}\n\nYes|\n\n{quoted}"),
            // Nothing in it is the person's own for sure.
            format!("You said:\n{line}\n\n{quoted}|"),
        ] {
            let text = expected.replace('|', "");
            let answer = message(&setup, "reply", plain, &text);
            assert_eq!(with_cursor(&reopened(&setup, &core, answer)), expected);
        }
    }
}

#[test]
fn a_reopened_reply_has_its_cursor_above_the_signature() {
    let (setup, core) = setup_with_core();
    for plain in [true, false] {
        // Above the original, where no line stands over it, it is known once the account's
        // signatures are here.
        let session = reply(&setup, plain, "Yes");
        session.choose_signature(1);
        let session = reopened(&setup, &core, session);
        preferences_arrive(&session, true);
        let original = if plain {
            format!("\n\n{QUOTED}")
        } else {
            String::new()
        };
        assert_eq!(with_cursor(&session), format!("Yes|\n\nAlex{original}"));
        // At the end of the message the line says so at once.
        let session = message(&setup, "reply", plain, "Yes");
        session.choose_signature(1);
        let session = reopened(&setup, &core, session);
        assert_eq!(with_cursor(&session), "Yes|\n\n-- \nAlex");
        preferences_arrive(&session, true);
        assert_eq!(with_cursor(&session), "Yes|\n\n-- \nAlex");
    }
    // A cursor that has moved by then stays.
    let session = reply(&setup, true, "Yes");
    session.choose_signature(1);
    let session = reopened(&setup, &core, session);
    session.edit(|document| document.update_selection(1, 1));
    preferences_arrive(&session, true);
    assert_eq!(with_cursor(&session), format!("Y|es\n\nAlex\n\n{QUOTED}"));
}

/// The account's setting says on which side of the original an empty reply goes on.
#[test]
fn a_reply_saved_without_a_word_opens_where_the_account_answers() {
    let (setup, core) = setup_with_core();
    let session = reopened(&setup, &core, reply(&setup, true, ""));
    assert_eq!(with_cursor(&session), format!("|\n\n{QUOTED}"));
    assert!(session.document.borrow_mut().history("undo").is_none());
    assert_eq!(session.is_as_opened(&session.host().unwrap()), Some(true));

    setup
        ._runtime
        .block_on(core.file_core().set_account_reply_below_quote(1, true))
        .unwrap();
    let session = reply(&setup, true, "");
    assert!(session.start_below_quote());
    let session = reopened(&setup, &core, session);
    assert_eq!(with_cursor(&session), format!("{QUOTED}\n\n|"));
    // One saved before the account answered there gets the room below, too.
    let session = reopened(&setup, &core, reply(&setup, true, ""));
    assert_eq!(with_cursor(&session), format!("{QUOTED}\n\n|"));
    assert_eq!(session.is_as_opened(&session.host().unwrap()), Some(true));
}

#[test]
fn other_reopened_messages_have_their_cursor_at_the_end() {
    let (setup, core) = setup_with_core();
    let forwarded = "Look\n\n---------- Forwarded message ----------\nFrom: Marta\n\nHello";
    let quoted = format!("Yes\n\n{QUOTED}");
    for (mode, text) in [
        ("forward", forwarded),
        ("new", "Hello"),
        ("new", "Hello\n\n-- \nAlex"),
        // As a draft of another app, of which nobody knows that it answers.
        ("new", &quoted),
    ] {
        let session = reopened(&setup, &core, message(&setup, mode, true, text));
        assert_eq!(with_cursor(&session), format!("{text}|"), "{mode}");
    }
}

/// Undo and a scheduled message that opens again go on where the person was.
#[test]
fn a_message_taken_back_has_its_cursor_where_it_was() {
    let (setup, core) = setup_with_core();
    crate::undo::install(
        &setup.app,
        &setup.composers.state,
        setup._runtime.handle(),
        crate::ExternalUrlOpener::default(),
    );
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute(
                "INSERT INTO sender_identities (account_id, email, is_primary, is_provider_default)
                 VALUES (1, 'me@example.test', 1, 1)",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    let send =
        |session: &Rc<ComposeSession>, cursor: i32, at: Option<chrono::DateTime<chrono::Local>>| {
            session.edit(|document| document.update_selection(cursor, cursor));
            let host = session.host().unwrap();
            let preferences = host.preferences();
            preferences.set_composer_preferences_ready(true);
            preferences.set_composer_sender_email("me@example.test".into());
            host.ui().set_subject("Plans".into());
            let body = host.ui().get_body();
            match at {
                Some(at) => pick_time(session, TimeFor::Send, Some(at)),
                None => session.save(1, "ben@example.test", "", "", "Plans", &body, true),
            }
            assert!(session.disposed.get(), "{}", host.ui().get_message().key);
        };
    for plain in [true, false] {
        send(&reply(&setup, plain, "Yes, on Monday"), 4, None);
        setup.app.global::<Notice>().invoke_act();
        let session = setup.composers.in_app().unwrap();
        assert!(with_cursor(&session).starts_with("Yes,| on Monday"));
        // Only that once: from Drafts it opens after the text.
        let session = reopened(&setup, &core, session);
        assert!(with_cursor(&session).starts_with("Yes, on Monday|"));

        let session = reply(&setup, plain, "Yes, on Monday");
        send(
            &session,
            4,
            Some(chrono::Local::now() + chrono::Duration::days(1)),
        );
        let session = open_last(&setup, &core);
        assert!(with_cursor(&session).starts_with("Yes,| on Monday"));
    }
    // Saving drops the line breaks at the end, and there is room above the original anyway.
    for (text, expected) in [("Yes\n", "Yes|"), ("Yes\n\n", "Yes|"), ("", "|")] {
        send(&reply(&setup, true, text), text.len() as i32, None);
        setup.app.global::<Notice>().invoke_act();
        let session = setup.composers.in_app().unwrap();
        assert_eq!(with_cursor(&session), format!("{expected}\n\n{QUOTED}"));
    }
}
