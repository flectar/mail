//! Drafts AI agents wrote, which open with the signature and the original (#2131).

use super::kept_drafts_tests::{a_sent_message, drafts, setup_that_loads_drafts};
use super::original_text_tests::{a_message_from_ana, store_the_text};
use super::tests::{Setup, config, identities, plain_draft, signature};
use super::*;
use flectar_mail_core::models::{Address, MessageFormat, SignatureDefaults};

const ORIGINAL: &str = "Bring the plan";

fn agent_draft(text: &str, answers: Option<i64>) -> SaveDraftArgs {
    SaveDraftArgs {
        draft_id: None,
        mode: if answers.is_some() { "reply" } else { "new" }.into(),
        in_reply_to_message_id: answers,
        ..plain_draft(0, text, None)
    }
}

/// Saves `draft` as an agent does.
fn save(setup: &Setup, core: &CoreMailSource, draft: SaveDraftArgs) -> i64 {
    let store = core.file_core();
    let saved = store.save_agent_draft(draft, "Test agent".into());
    setup._runtime.block_on(saved).unwrap()
}

/// Opens draft `id`. The account signs new messages "Alex" and replies "Al", as `change` leaves
/// its settings.
fn open_with(
    setup: &Setup,
    core: &CoreMailSource,
    id: i64,
    change: impl FnOnce(&mut AccountConfig),
) -> Rc<ComposeSession> {
    let (draft, _hold) = setup._runtime.block_on(core.draft_to_edit(id)).unwrap();
    setup.composers.show_draft(&setup.app, draft);
    let session = setup.composers.holding_draft(id).unwrap();
    session.take_original_until(std::time::Instant::now() + Duration::from_secs(5));
    settings_arrive(&session, change);
    session
}

fn settings_arrive(session: &ComposeSession, change: impl FnOnce(&mut AccountConfig)) {
    let defaults = SignatureDefaults {
        new_id: Some("work".into()),
        reply_id: Some("short".into()),
    };
    let settings = Settings {
        signature_list: vec![
            signature("<div><b>Alex</b></div>"),
            Signature {
                id: "short".into(),
                ..signature("<div>Al</div>")
            },
        ],
        signature_defaults: [("1".to_owned(), defaults)].into(),
        ..Default::default()
    };
    let mut account = config(1, "me@example.test");
    change(&mut account);
    let senders = identities(1, ["me@example.test", "team@example.test"]);
    session.apply_preferences(1, Ok((settings, vec![account], senders)));
}

fn open(setup: &Setup, core: &CoreMailSource, id: i64) -> Rc<ComposeSession> {
    open_with(setup, core, id, |_| {})
}

fn text(session: &ComposeSession) -> String {
    session.document.borrow().text().to_owned()
}

#[test]
fn a_new_message_from_an_agent_opens_with_the_signature() {
    let (setup, core) = setup_that_loads_drafts();
    let id = save(&setup, &core, agent_draft("Hello Ben", None));
    let session = open(&setup, &core, id);
    assert_eq!(text(&session), "Hello Ben\n\n-- \nAlex");
    assert!(session.quote.borrow().is_none());
    // It is formatted, as any message of the account.
    let html = session.document.borrow().body_html().unwrap();
    assert!(html.contains("<strong>Alex</strong>"), "{html}");
}

/// Looking at the draft doesn't make it the user's, and writing in it does.
#[test]
fn what_an_agents_draft_opens_with_is_no_edit() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    let session = open(&setup, &core, id);
    let host = session.host().unwrap();
    assert_eq!(session.is_as_opened(&host), Some(true));
    session.edit(|document| document.insert_text("!"));
    assert_eq!(session.is_as_opened(&host), Some(false));
}

#[test]
fn a_reply_from_an_agent_opens_with_the_original_in_view() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    let session = open(&setup, &core, id);
    assert_eq!(text(&session), "Will do\n\nAl");
    let quote = session.quote.borrow().clone().unwrap();
    assert!(quote.html.contains("<b>plan</b>"), "{}", quote.html);
    assert!(session.host().unwrap().ui().get_quote_expanded());
}

/// Once the user saved it, the draft is theirs and opens as they left it.
#[test]
fn what_the_user_takes_out_stays_out() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    let session = open(&setup, &core, id);
    assert!(session.signature.borrow().is_some() && session.quote.borrow().is_some());
    session.choose_signature(0);
    session.remove_quote();
    session.save_to_drafts();
    assert_eq!(drafts(&setup, &core), [id]);
    let session = open(&setup, &core, id);
    assert_eq!(text(&session).trim_end(), "Will do");
    assert!(session.quote.borrow().is_none());
}

#[test]
fn a_saved_draft_has_the_signature_and_the_original_once() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    open(&setup, &core, id).save_to_drafts();
    let session = open(&setup, &core, id);
    assert_eq!(text(&session).trim_end(), "Will do\n\nAl");
    let quote = session.quote.borrow().clone().unwrap();
    assert_eq!(quote.plain.matches(ORIGINAL).count(), 1, "{}", quote.plain);
}

#[test]
fn an_original_the_agent_quoted_itself_is_not_added_again() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let quoted = "Will do\n\nBen wrote:\n> Bring the plan";
    let id = save(&setup, &core, agent_draft(quoted, Some(50)));
    let session = open(&setup, &core, id);
    assert!(is_offered(&session));
    assert_eq!(text(&session).matches(ORIGINAL).count(), 1);
}

#[test]
fn an_agents_reply_follows_the_accounts_choices() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    let session = open_with(&setup, &core, id, |account| {
        account.settings.message_format = MessageFormat::PlainText;
        account.settings.reply_below_quote = true;
    });
    assert!(session.plain_text.get());
    let text = text(&session);
    let (original, own) = text.split_once("\n\n").unwrap();
    assert!(original.ends_with("> Bring the plan"), "{text}");
    assert_eq!(own, "Will do\n\n-- \nAl", "{text}");
}

fn address(email: &str) -> Vec<Address> {
    vec![Address {
        name: None,
        email: email.into(),
    }]
}

/// The original isn't in the draft, and the composer offers it.
fn is_offered(session: &ComposeSession) -> bool {
    let host = session.host().unwrap();
    session.quote.borrow().is_none() && host.ui().get_quote_left_out() == "reply"
}

/// Added, it is in view, so the user sees everything that would go out.
#[test]
fn an_original_is_offered_when_the_draft_goes_to_someone_new() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let someone = address("eve@example.test");
    for field in ["to", "cc", "bcc"] {
        let mut draft = agent_draft("Will do", Some(50));
        match field {
            "to" => draft.to.extend(someone.clone()),
            "cc" => draft.cc.clone_from(&someone),
            _ => draft.bcc.clone_from(&someone),
        }
        let id = save(&setup, &core, draft);
        let session = open(&setup, &core, id);
        assert!(is_offered(&session), "{field}");
        assert_eq!(text(&session), "Will do\n\nAl");
        session.restore_quote();
        let quote = session.quote.borrow().clone().unwrap();
        assert!(quote.plain.contains(ORIGINAL), "{}", quote.plain);
        assert!(session.host().unwrap().ui().get_quote_expanded());
        session.dispose();
    }
}

/// Everyone the fields name counts, also where the draft lists several as one.
#[test]
fn an_original_is_offered_when_one_entry_names_several_people() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let several = address("me+a@example.test, eve@other.test, me@example.test");
    for field in ["to", "bcc"] {
        let mut draft = agent_draft("Will do", Some(50));
        match field {
            "to" => draft.to.clone_from(&several),
            _ => draft.bcc.clone_from(&several),
        }
        let id = save(&setup, &core, draft);
        let session = open(&setup, &core, id);
        assert!(is_offered(&session), "{field}");
        session.dispose();
    }
}

#[test]
fn an_original_the_user_adds_goes_where_the_account_puts_it() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let draft = SaveDraftArgs {
        cc: address("eve@example.test"),
        ..agent_draft("Will do", Some(50))
    };
    let id = save(&setup, &core, draft);
    let session = open_with(&setup, &core, id, |account| {
        account.settings.reply_below_quote = true;
    });
    assert!(is_offered(&session));
    session.restore_quote();
    assert!(session.quote.borrow().is_none());
    let text = text(&session);
    let (above, _) = text.split_once("Will do").unwrap();
    assert!(above.contains(ORIGINAL), "{text}");
}

/// A copy to oneself changes nothing.
#[test]
fn an_original_goes_in_beside_a_copy_to_oneself() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let draft = SaveDraftArgs {
        bcc: address("ME+copies@example.test"),
        ..agent_draft("Will do", Some(50))
    };
    let id = save(&setup, &core, draft);
    assert!(open(&setup, &core, id).quote.borrow().is_some());
}

/// The agent may change its draft until the user saves it.
#[test]
fn whom_a_draft_goes_to_counts_each_time_it_opens() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    let session = open(&setup, &core, id);
    assert!(session.quote.borrow().is_some());
    session.dispose();
    let changed = SaveDraftArgs {
        draft_id: Some(id),
        cc: address("eve@example.test"),
        ..agent_draft("Will do", Some(50))
    };
    let id = save(&setup, &core, changed);
    assert!(is_offered(&open(&setup, &core, id)));
}

/// Lines with a quote mark may be the original, or something else.
#[test]
fn an_original_is_offered_below_quoted_lines() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    for written in ["> Bring the plan\nWill do", "Hi\nRun this\n> make plan"] {
        let id = save(&setup, &core, agent_draft(written, Some(50)));
        let session = open(&setup, &core, id);
        assert!(is_offered(&session), "{written}");
        assert_eq!(text(&session), format!("{written}\n\nAl"));
        session.dispose();
    }
}

/// Opens an agent's reply to Ana, whose message isn't on this device, with a copy to `cc`.
fn open_without_the_text(
    setup: &Setup,
    core: &CoreMailSource,
    cc: Vec<Address>,
) -> Rc<ComposeSession> {
    let draft = SaveDraftArgs {
        to: address("ana@example.test"),
        cc,
        ..agent_draft("Will do", Some(50))
    };
    let id = save(setup, core, draft);
    let (draft, _hold) = setup._runtime.block_on(core.draft_to_edit(id)).unwrap();
    setup.composers.show_draft(&setup.app, draft);
    let session = setup.composers.holding_draft(id).unwrap();
    assert!(session.late_text.borrow().is_some());
    session
}

fn the_text_arrives(setup: &Setup, core: &CoreMailSource, session: &ComposeSession) {
    store_the_text(setup, core);
    let missing = flectar_mail_core::models::MissingFile::text_of(50, Vec::new());
    let whole = core.whole_compose_source(&missing, false);
    session.put_original(setup._runtime.block_on(whole).unwrap());
}

#[test]
fn an_original_that_comes_later_is_no_edit() {
    for (settings_first, below) in [(true, false), (false, false), (true, true), (false, true)] {
        let opens = move || {
            let (setup, core) = setup_that_loads_drafts();
            a_message_from_ana(&setup, &core);
            let session = open_without_the_text(&setup, &core, Vec::new());
            let host = session.host().unwrap();
            let settings = || {
                settings_arrive(&session, |account| {
                    account.settings.reply_below_quote = below;
                });
            };
            if settings_first {
                settings();
            }
            the_text_arrives(&setup, &core, &session);
            if !settings_first {
                settings();
            }
            assert_eq!(session.is_as_opened(&host), Some(true));
            let original = if below {
                text(&session)
            } else {
                assert!(host.ui().get_quote_expanded());
                session.quote.borrow().clone().unwrap().plain
            };
            assert!(original.contains("plan and the key"), "{original}");
            assert_eq!(text(&session).matches("Al").count(), 1);
        };
        std::thread::spawn(opens).join().unwrap();
    }
}

#[test]
fn an_offered_original_gets_its_text_later() {
    let (setup, core) = setup_that_loads_drafts();
    a_message_from_ana(&setup, &core);
    let session = open_without_the_text(&setup, &core, address("eve@example.test"));
    settings_arrive(&session, |_| {});
    assert!(is_offered(&session));
    the_text_arrives(&setup, &core, &session);
    assert!(is_offered(&session));
    let host = session.host().unwrap();
    assert_eq!(session.is_as_opened(&host), Some(true));
    session.restore_quote();
    let quote = session.quote.borrow().clone().unwrap();
    assert!(quote.plain.contains("plan and the key"), "{}", quote.plain);
}

/// What the user wrote before it came is an edit still.
#[test]
fn an_original_that_comes_later_leaves_an_edit_one() {
    let (setup, core) = setup_that_loads_drafts();
    a_message_from_ana(&setup, &core);
    let session = open_without_the_text(&setup, &core, Vec::new());
    settings_arrive(&session, |_| {});
    session.edit(|document| document.insert_text("!"));
    the_text_arrives(&setup, &core, &session);
    let host = session.host().unwrap();
    assert_eq!(session.is_as_opened(&host), Some(false));
}

#[test]
fn a_signature_the_agent_wrote_is_no_edit() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let written = "Will do\n\n-- \nAl";
    let id = save(&setup, &core, agent_draft(written, Some(50)));
    let session = open_with(&setup, &core, id, |account| {
        account.settings.reply_below_quote = true;
    });
    assert!(session.signature.borrow().is_some());
    assert!(text(&session).contains(ORIGINAL));
    assert!(text(&session).ends_with(written), "{}", text(&session));
    let host = session.host().unwrap();
    assert_eq!(session.is_as_opened(&host), Some(true));
}

#[test]
fn quitting_leaves_an_agents_draft_nobody_touched() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    let is_agents = || {
        let store = core.file_core();
        let unchanged = store.agent_draft_unchanged(id);
        setup._runtime.block_on(unchanged).unwrap()
    };
    let session = open(&setup, &core, id);
    save_open_messages(Duration::from_millis(50));
    assert!(is_agents());
    let stored = setup._runtime.block_on(core.file_core().get_draft(id));
    assert_eq!(stored.unwrap().body_text, "Will do");

    session.edit(|document| document.insert_text("!"));
    save_open_messages(Duration::from_millis(50));
    assert!(!is_agents());
}

#[test]
fn quitting_keeps_what_an_agent_changed_while_its_draft_was_open() {
    let (setup, core) = setup_that_loads_drafts();
    a_sent_message(&setup, &core);
    let id = save(&setup, &core, agent_draft("Will do", Some(50)));
    open(&setup, &core, id);
    let changed = SaveDraftArgs {
        draft_id: Some(id),
        ..agent_draft("Will do it today", Some(50))
    };
    assert_eq!(save(&setup, &core, changed), id);
    save_open_messages(Duration::from_millis(50));
    let store = core.file_core();
    let stored = setup._runtime.block_on(store.get_draft(id)).unwrap();
    assert_eq!(stored.body_text, "Will do it today");
    let unchanged = store.agent_draft_unchanged(id);
    assert!(setup._runtime.block_on(unchanged).unwrap());
}
