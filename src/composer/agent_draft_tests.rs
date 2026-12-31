//! Drafts AI agents wrote, which open with the signature and the original (#2131).

use super::kept_drafts_tests::{a_sent_message, drafts, setup_that_loads_drafts};
use super::tests::{Setup, config, identities, plain_draft, signature};
use super::*;
use flectar_mail_core::models::{MessageFormat, SignatureDefaults};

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
    session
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
    assert!(session.quote.borrow().is_none());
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
