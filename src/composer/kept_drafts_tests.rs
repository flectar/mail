//! What a message being written keeps when it's saved half done.

use super::kept::Upload;
use super::tests::{Event, Setup, pick_time, plain_draft, setup, setup_on, setup_that_waits};
use super::*;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use flectar_mail_core::missing_files::{FetchedFile, WhyMissing};
use flectar_mail_core::models::MissingFile;
use std::sync::Arc;

/// [`setup`] with a core of its own, whose account 1 is the one composers send from.
pub(super) fn setup_with_core() -> (Setup, CoreMailSource) {
    with_core(setup())
}

/// [`setup_with_core`] on a runtime like the app's, whose threads load a draft while the
/// window waits for it.
pub(super) fn setup_that_loads_drafts() -> (Setup, CoreMailSource) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    with_core(setup_on(runtime.unwrap()))
}

/// [`setup_with_core`] where a download never ends, so that a test answers it.
pub(super) fn setup_that_downloads() -> (Setup, CoreMailSource, std::sync::mpsc::Receiver<Event>) {
    let (setup, events) = setup_that_waits();
    let (setup, core) = with_core(setup);
    (setup, core, events)
}

fn with_core(setup: Setup) -> (Setup, CoreMailSource) {
    let data = setup._dir.path().join("data");
    let core = setup
        ._runtime
        .block_on(CoreMailSource::start(
            flectar_mail_core::config::Paths::for_tests(&data),
            Arc::new(DevelopmentFileCredentialStore::new(
                setup._dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        ))
        .unwrap();
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                 VALUES (1, 'me@example.test', 'generic', 'password', 'me', 'imap.example.test',
                         993, 'smtp.example.test', 465, 0, 'imap',
                         '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    setup.composers.state.borrow_mut().core = Some(core.clone());
    (setup, core)
}

pub(super) fn drafts(setup: &Setup, core: &CoreMailSource) -> Vec<i64> {
    setup
        ._runtime
        .block_on(core.file_core().db.read(|conn| {
            let mut statement =
                conn.prepare("SELECT id FROM messages WHERE is_draft = 1 ORDER BY id")?;
            Ok(statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        }))
        .unwrap()
}

#[test]
fn quitting_keeps_a_message_with_half_a_recipient() {
    let (setup, core) = setup_with_core();
    setup
        .app
        .invoke_open_compose("ben@example.test, anna".into());
    let session = setup.composers.in_app().unwrap();
    let host = session.host().unwrap();
    host.ui().set_subject("Plans".into());
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    let saved = drafts(&setup, &core);
    assert_eq!(saved.len(), 1);

    let (draft, _hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(saved[0]))
        .unwrap();
    assert_eq!(draft.to.len(), 1);
    setup.composers.show_draft(&setup.app, draft);
    let ui = setup.app.global::<ComposerUi>();
    assert_eq!(ui.get_to(), "ben@example.test, anna");
}

/// While a message shows translated, a reply, a forward and a copy edited as new still take what
/// its sender wrote, in both parts.
#[test]
fn a_translated_message_is_quoted_as_it_was_written() {
    let (setup, core) = setup_with_core();
    a_sent_message(&setup, &core);
    let app = &setup.app;
    {
        let mut state = setup.composers.state.borrow_mut();
        state.conversation_messages = state.messages.clone();
        state.conversation_owner_id = Some(50);
        state.conversation_selected_index = 0;
    }
    let reader = app.global::<EmailReader>();
    reader.set_message_id(50);
    let translation = "Lleva el plano";
    app.global::<ReaderUi>()
        .set_selected_plain_text(translation.into());
    let shown = flectar_mail_core::translate::MessageTranslation {
        html: Some(format!("<p>{translation}</p>")),
        target: "es".into(),
        ..Default::default()
    };
    crate::translation::shown(50, Ok(shown));

    // A plain part that only asks for another app isn't the message, and mail
    // without HTML has its text.
    for (formatted, body) in [
        (
            true,
            "UPDATE message_bodies SET text_body = 'Your app shows no HTML' WHERE message_id = 50",
        ),
        (
            false,
            "UPDATE message_bodies SET text_body = 'Bring the plan', html_body = NULL
             WHERE message_id = 50",
        ),
    ] {
        setup
            ._runtime
            .block_on(
                core.file_core()
                    .db
                    .write(move |conn| Ok(conn.execute_batch(body)?)),
            )
            .unwrap();
        reader.set_html_part(formatted);
        for action in ["reply", "reply_all", "forward", "edit_as_new"] {
            let session = setup
                .composers
                .open_from_message(app, ReaderKey::Main, action, None)
                .unwrap();
            let written = match session.quote.borrow().as_ref() {
                Some(quote) => [
                    quote.plain.clone(),
                    quote.html.replace("<b>plan</b>", "plan"),
                ],
                None => {
                    assert_eq!(action, "edit_as_new");
                    let body = session.host().unwrap().ui().get_body().to_string();
                    [body.clone(), body]
                }
            };
            for part in written {
                assert!(part.contains("Bring the plan"), "{action}: {part}");
                assert!(!part.contains(translation), "{action}: {part}");
            }
            session.dispose();
        }
    }

    // A message with words of its own for narrow windows is read as wide as
    // the reader is.
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            Ok(conn.execute_batch(
                "UPDATE message_bodies SET html_body =
                   '<style>.narrow { display: none }
                    @media (max-width: 600px) {
                      .wide { display: none } .narrow { display: block } }</style>
                    <p class=\"wide\">For a computer</p><p class=\"narrow\">For a phone</p>'
                 WHERE message_id = 50",
            )?)
        }))
        .unwrap();
    reader.set_html_part(true);
    app.global::<ReaderUi>().set_email_viewport_height(900.0);
    for (width, words) in [(1000.0, "> For a computer"), (360.0, "> For a phone")] {
        app.global::<ReaderUi>().set_email_viewport_width(width);
        let session = setup
            .composers
            .open_from_message(app, ReaderKey::Main, "reply", None)
            .unwrap();
        let plain = session.quote.borrow().as_ref().unwrap().plain.clone();
        assert!(plain.ends_with(words), "{width}: {plain}");
        session.dispose();
    }
}

/// The composer of a draft that may have been sent says so, where it can be
/// sent again (#1621).
#[test]
fn a_draft_that_may_be_out_says_so_when_it_opens() {
    let (setup, core) = setup_with_core();
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    session.host().unwrap().ui().set_subject("Plans".into());
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    let draft_id = drafts(&setup, &core)[0];
    let opened = |uncertain: bool| {
        setup
            ._runtime
            .block_on(core.file_core().db.write(move |conn| {
                conn.execute("DELETE FROM pending_actions", [])?;
                conn.execute(
                    "INSERT INTO pending_actions
                         (account_id, kind, message_id, payload, state, created_at)
                     VALUES (1, 'send', ?1, json_object('uncertain', json(?2)), 'failed', 1)",
                    (draft_id, uncertain.to_string()),
                )?;
                Ok(())
            }))
            .unwrap();
        let (draft, _hold) = setup
            ._runtime
            .block_on(core.draft_to_edit(draft_id))
            .unwrap();
        if let Some(open) = setup.composers.in_app() {
            open.dispose();
        }
        setup.composers.show_draft(&setup.app, draft);
        let ui = setup.app.global::<ComposerUi>();
        (ui.get_message().key.to_string(), ui.get_notice_is_error())
    };
    let asks = "This message may already have been sent. If you send it again, it may arrive twice. Your draft is kept.";
    assert_eq!(opened(true), (asks.to_owned(), true));
    assert_ne!(opened(false).0, asks);
}

/// Scheduling a draft that another device sent asks as sending it does. The
/// draft stays open, and is scheduled when it's asked for again.
#[test]
fn scheduling_a_draft_that_went_out_elsewhere_asks_first() {
    let (setup, core) = setup_with_core();
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    session.host().unwrap().ui().set_subject("Plans".into());
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    let draft_id = drafts(&setup, &core)[0];
    session.dispose();
    setup
        ._runtime
        .block_on(core.file_core().db.write(move |conn| {
            conn.execute_batch(
                "UPDATE accounts SET mail_protocol = 'jmap', jmap_url = 'https://mail.example.test';
                 UPDATE messages SET message_id = 'plans@example.test';
                 INSERT INTO messages (account_id, message_id, subject, from_addr, date, is_draft)
                 VALUES (1, 'plans@example.test', 'Plans', 'me@example.test', 1, 0);",
            )?;
            Ok(())
        }))
        .unwrap();
    let (draft, _hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(draft_id))
        .unwrap();
    setup.composers.show_draft(&setup.app, draft);
    let session = setup.composers.in_app().unwrap();
    let host = session.host().unwrap();
    let preferences = host.preferences();
    preferences.set_composer_preferences_ready(true);
    preferences.set_composer_sender_email("me@example.test".into());
    let ui = host.ui();
    let schedule = || {
        let send_at = chrono::Local::now().timestamp_millis() + 3_600_000;
        session.save_or_send(
            1,
            "ben@example.test",
            "",
            "",
            "Plans",
            "Lunch?",
            true,
            Some(send_at),
        );
    };
    schedule();
    let asks = "This message may already have been sent. If you send it again, it may arrive twice. Your draft is kept.";
    assert_eq!(ui.get_message().key, asks);
    assert!(ui.get_notice_is_error() && !session.disposed.get());
    schedule();
    assert!(session.disposed.get(), "{}", ui.get_message().key);
    let sends = setup
        ._runtime
        .block_on(core.file_core().scheduled_sends())
        .unwrap();
    assert_eq!(sends.len(), 1);

    // Its copy shows in Sent only now. Another time from the Scheduled list has
    // the same words.
    setup
        ._runtime
        .block_on(core.file_core().db.write(move |conn| {
            conn.execute(
                "UPDATE messages SET message_id = (SELECT message_id FROM messages WHERE id = ?1)
                 WHERE is_draft = 0",
                [draft_id],
            )?;
            Ok(())
        }))
        .unwrap();
    let row = crate::mail::MailMessage {
        message_id: Some(draft_id),
        ..Default::default()
    };
    let later = chrono::Local::now().timestamp_millis() + 7_200_000;
    let moved = setup._runtime.block_on(core.reschedule_row(&row, later));
    let words = moved.unwrap_err().not_queued(|error| panic!("{error}"));
    assert_eq!(words.key(), asks);
}

/// The IMAP server has a draft of another app. Scheduled as it is, it keeps its Message-ID,
/// by which a copy that the other app sends is known. Changed, it is a message of its own.
#[test]
fn an_imap_draft_keeps_its_message_id_until_it_changes() {
    let (setup, core) = setup_with_core();
    for (uid, changes_first) in [(5, false), (6, true)] {
        let theirs = format!("plans{uid}@example.test");
        let mut draft = plain_draft(0, "Lunch?", None);
        draft.draft_id = None;
        let id = setup
            ._runtime
            .block_on(core.file_core().save_draft(draft))
            .unwrap();
        let store = core.file_core();
        // As the server lists it, with nothing saved here.
        let message_id = theirs.clone();
        let listed = store.db.write(move |conn| {
            conn.execute(
                "UPDATE messages SET message_id = ?2, uid = ?3, size = 100 WHERE id = ?1",
                (id, message_id, uid),
            )?;
            conn.execute("DELETE FROM drafts_meta WHERE message_id = ?1", [id])?;
            Ok(())
        });
        setup._runtime.block_on(listed).unwrap();
        let schedule = |changes: bool| {
            let (draft, _hold) = setup._runtime.block_on(core.draft_to_edit(id)).unwrap();
            setup.composers.show_draft(&setup.app, draft);
            let session = setup.composers.in_app().unwrap();
            let host = session.host().unwrap();
            let preferences = host.preferences();
            preferences.set_composer_preferences_ready(true);
            preferences.set_composer_sender_email("me@example.test".into());
            session.opened_with_sender("me@example.test");
            let ui = host.ui();
            if changes {
                let body = format!("{} Or dinner?", ui.get_body());
                let end = body.len() as i32;
                ui.invoke_edit_body(body.into(), end, end, "".into());
            }
            let send_at = chrono::Local::now().timestamp_millis() + 3_600_000;
            session.save_or_send(
                1,
                "ben@example.test",
                "",
                "",
                "Notes",
                &ui.get_body(),
                true,
                Some(send_at),
            );
            assert!(session.disposed.get(), "{}", ui.get_message().key);
            let row = store.db.read(move |conn| {
                let sql = "SELECT message_id FROM messages WHERE id = ?1";
                Ok(conn.query_row(sql, [id], |row| row.get::<_, Option<String>>(0))?)
            });
            setup._runtime.block_on(row).unwrap()
        };
        let theirs = Some(theirs);
        let first = schedule(changes_first);
        assert_eq!(first == theirs, !changes_first);
        let stopped = store.cancel_scheduled_send(id);
        setup._runtime.block_on(stopped).unwrap();
        // Opened and scheduled again as it is, it is still the same version.
        assert_eq!(schedule(false), first);
        let stopped = store.cancel_scheduled_send(id);
        setup._runtime.block_on(stopped).unwrap();
        assert_ne!(schedule(true), theirs);
    }
}

/// The notice of a message that may have been sent ends once its draft is
/// open. Why one doesn't open is said, and the user counts as told only of
/// what they could read (#1621).
#[test]
fn the_notice_of_a_message_that_may_be_out_ends_with_its_draft_open() {
    let (setup, core) = setup_with_core();
    crate::undo::install(
        &setup.app,
        &setup.composers.state,
        setup._runtime.handle(),
        crate::ExternalUrlOpener::default(),
    );
    let write = |sql: &'static str| {
        setup
            ._runtime
            .block_on(
                core.file_core()
                    .db
                    .write(move |conn| Ok(conn.execute_batch(sql)?)),
            )
            .unwrap()
    };
    let told = || {
        setup
            ._runtime
            .block_on(core.file_core().db.read(|conn| {
                Ok(conn.query_row(
                    "SELECT json_extract(payload, '$.uncertainTold') IS 1
                     FROM pending_actions WHERE id = 21",
                    [],
                    |row| row.get::<_, bool>(0),
                )?)
            }))
            .unwrap()
    };
    write(
        "INSERT INTO messages (id, account_id, subject, from_addr, date, is_draft)
         VALUES (11, 1, 'Plans', 'me@example.test', 1, 1);
         INSERT INTO pending_actions (id, account_id, kind, message_id, payload, state, created_at)
         VALUES (21, 1, 'send', 11, '{\"uncertain\":true}', 'failed', 1);",
    );
    let notice = setup.app.global::<Notice>();
    crate::undo::sends_uncertain(&setup.app);
    assert!(notice.get_shown() && !told());
    // Gone since, as on another device.
    write(
        "UPDATE pending_actions SET message_id = NULL;
         DELETE FROM messages WHERE id = 11;",
    );
    notice.invoke_act();
    assert!(notice.get_shown());
    assert_eq!(notice.get_message().key, "Could not open draft: {}");
    assert!(!told());
    notice.invoke_dismiss();

    write(
        "INSERT INTO messages (id, account_id, subject, from_addr, date, is_draft)
         VALUES (11, 1, 'Plans', 'me@example.test', 1, 1);
         INSERT INTO message_bodies (message_id, text_body) VALUES (11, 'Hello.');
         UPDATE pending_actions SET message_id = 11;",
    );
    crate::undo::sends_uncertain(&setup.app);
    assert_eq!(notice.get_action(), "open-draft");
    notice.invoke_act();
    assert!(!notice.get_shown() && told());
    assert_eq!(
        setup.app.global::<ComposerUi>().get_subject(),
        "Plans",
        "the draft is open"
    );
}

/// The notice of refused recipients opens the message again for them alone, each
/// in their own field, and ends with that. The rest of the message comes along.
#[test]
fn a_message_is_edited_as_new_for_those_the_server_refused() {
    let (setup, core) = setup_with_core();
    crate::undo::install(
        &setup.app,
        &setup.composers.state,
        setup._runtime.handle(),
        crate::ExternalUrlOpener::default(),
    );
    a_sent_message(&setup, &core);
    // No list shows it.
    setup.composers.state.borrow_mut().messages.clear();
    let store = core.file_core();
    let write = |sql: &'static str| {
        let written = store.db.write(move |conn| Ok(conn.execute_batch(sql)?));
        setup._runtime.block_on(written).unwrap();
    };
    write(
        "UPDATE messages SET
             to_json = '[{\"name\":\"Ana\",\"email\":\"ana@example.test\"},
                         {\"email\":\"ben@example.test\"}]',
             cc_json = '[{\"email\":\"cem@example.test\"}]',
             bcc_json = '[{\"email\":\"eva@example.test\"},{\"email\":\"fay@example.test\"}]';
         INSERT INTO refused_recipients (message_id, recipient, reason)
         VALUES (50, 'ana@example.test', '550 a'), (50, 'eva@example.test', '550 a');",
    );
    let notice = setup.app.global::<Notice>();
    crate::undo::recipients_refused(&setup.app);
    assert_eq!(notice.get_action(), "edit-as-new");
    notice.invoke_act();
    assert!(!notice.get_shown());
    let ui = setup.app.global::<ComposerUi>();
    assert_eq!(ui.get_to(), "Ana <ana@example.test>");
    assert_eq!(
        (ui.get_cc(), ui.get_bcc()),
        ("".into(), "eva@example.test".into())
    );
    assert_eq!(ui.get_subject(), "Plans");
    let session = setup.composers.in_app().unwrap();
    assert_eq!(session.document.borrow().text(), "Bring the plan");
    let missing = session.missing_files();
    assert_eq!(missing.len(), 1, "its file comes along");
    crate::undo::recipients_refused(&setup.app);
    assert!(!notice.get_shown(), "it was told");
}

#[test]
fn a_forward_waits_for_files_that_could_not_be_fetched() {
    let (setup, core) = setup_with_core();
    let app = &setup.app;
    app.invoke_open_compose("ana@example.test".into());
    let session = setup.composers.in_app().unwrap();
    let host = session.host().unwrap();
    let ui = host.ui();
    host.preferences().set_composer_preferences_ready(true);
    let missing = MissingFile {
        message_id: 40,
        header_id: None,
        attachment_id: Some(7),
        filename: Some("report.pdf".into()),
        size: Some(9),
        text_beside: None,
    };
    // Each try ends at once here, without the file.
    session.attach_originals(&core, vec![missing.clone()]);
    assert_eq!(session.missing_files(), std::slice::from_ref(&missing));
    session.originals_fetched(vec![(missing.clone(), Err(WhyMissing::Unreachable))], false);
    assert_eq!(ui.get_links().row_count(), 1);
    let chip = ui.get_links().row_data(0).unwrap();
    assert!(chip.failed && chip.attached);
    assert_eq!(
        (chip.stem.as_str(), chip.extension.as_str()),
        ("report", ".pdf")
    );

    let send = || session.save(1, "ana@example.test", "", "", "Fwd: Report", "Here", true);
    send();
    assert!(ui.get_send_check_open());
    assert_eq!(ui.get_send_check(), "files");
    assert_eq!(ui.get_send_check_files().names, "report.pdf");
    ui.set_send_check_open(false);
    session.answer_send_check("cancel");

    // Saved, the draft remembers the file, and asks for it when it opens.
    session.save(1, "ana@example.test", "", "", "Fwd: Report", "Here", false);
    let saved = drafts(&setup, &core);
    assert_eq!(saved.len(), 1);
    let (draft, _hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(saved[0]))
        .unwrap();
    setup.composers.show_draft(app, draft);
    let session = setup.composers.in_app().unwrap();
    assert_eq!(session.missing_files(), std::slice::from_ref(&missing));
    session.originals_fetched(vec![(missing, Err(WhyMissing::Unreachable))], false);

    // Taken out, the message goes without it, and so does what is kept of the draft.
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    session.remove_link(0);
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    assert!(session.missing_files().is_empty());
    assert_eq!(app.global::<ComposerUi>().get_links().row_count(), 0);
}

/// File `number` of a message that is only on its server.
fn missing_file(number: i64) -> MissingFile {
    MissingFile {
        message_id: 50,
        header_id: None,
        attachment_id: Some(number),
        filename: Some(format!("{number}.pdf")),
        size: Some(10),
        text_beside: None,
    }
}

/// A forward to Ben that lacks the files `why` tells of, numbered from 1.
fn forward_without(
    setup: &Setup,
    core: &CoreMailSource,
    why: &[WhyMissing],
) -> (Rc<ComposeSession>, Vec<MissingFile>) {
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    let host = session.host().unwrap();
    let preferences = host.preferences();
    preferences.set_composer_preferences_ready(true);
    preferences.set_composer_sender_email("me@example.test".into());
    host.ui().set_account_id(1);
    host.ui().set_subject("Fwd: Report".into());
    let files: Vec<_> = (1..).take(why.len()).map(missing_file).collect();
    session.attach_originals(core, files.clone());
    let answers = files.iter().cloned().zip(why.iter().map(|why| Err(*why)));
    session.count_attaching(false);
    session.originals_fetched(answers.collect(), false);
    (session, files)
}

fn here(setup: &Setup, file: &MissingFile) -> (MissingFile, Result<Vec<FetchedFile>, WhyMissing>) {
    let path = setup._dir.path().join(file.name());
    std::fs::write(&path, "0123456789").unwrap();
    let fetched = FetchedFile {
        path,
        filename: file.name(),
        size: 10,
        temporary: None,
        held: None,
    };
    (file.clone(), Ok(vec![fetched]))
}

/// The original can be deleted while its file is attached to a message being
/// written. The file goes once the message is closed.
#[test]
fn an_attached_file_of_a_deleted_original_stays_until_the_message_closes() {
    let (setup, core, _events) = setup_that_downloads();
    let (session, files) = forward_without(&setup, &core, &[WhyMissing::Failed]);
    let store = core.file_core();
    let folder = flectar_mail_core::config::Paths::for_tests(&setup._dir.path().join("data"))
        .attachments_dir(1)
        .join("5");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("report.pdf");
    std::fs::write(&path, "0123456789").unwrap();
    let written = path.to_string_lossy().into_owned();
    setup
        ._runtime
        .block_on(store.db.write(move |conn| {
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role) VALUES (1, 1, 'INBOX', 'inbox');
                 INSERT INTO messages (id, account_id, folder_id, subject, from_addr, date)
                 VALUES (50, 1, 1, 'Report', 'ana@example.test', 0);",
            )?;
            conn.execute(
                "INSERT INTO attachments (id, message_id, filename, file_path)
                 VALUES (5, 50, 'report.pdf', ?1)",
                [written],
            )?;
            Ok(())
        }))
        .unwrap();
    let fetched = FetchedFile {
        path: path.clone(),
        filename: "report.pdf".into(),
        size: 10,
        temporary: None,
        held: Some(store.hold_attachment(5)),
    };
    session.originals_fetched(vec![(files[0].clone(), Ok(vec![fetched]))], false);
    assert_eq!(session.files.borrow().len(), 1);
    setup
        ._runtime
        .block_on(store.db.write(|conn| {
            conn.execute("DELETE FROM messages WHERE id = 50", [])?;
            Ok(())
        }))
        .unwrap();
    let wait = |done: &dyn Fn() -> bool| {
        (0..400).any(|_| {
            setup._runtime.block_on(async {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            });
            done()
        })
    };
    assert!(!wait(&|| !path.exists()), "it is attached");
    session.close();
    slint::platform::update_timers_and_animations();
    drop(session);
    assert!(wait(&|| !folder.exists()), "nothing uses it");
}

/// Each file that didn't come says why, and one line speaks for all: of what the user can do
/// most about, with a way to ask again unless all are gone (#1608).
#[test]
fn files_that_did_not_come_say_what_to_do() {
    let (setup, core, _events) = setup_that_downloads();
    let ui = setup.app.global::<ComposerUi>();
    let said = |why: &[WhyMissing]| {
        let (session, _) = forward_without(&setup, &core, why);
        assert_eq!(ui.get_message().key, "", "the line says it");
        let missing = ui.get_missing();
        let chips: Vec<_> = ui
            .get_links()
            .iter()
            .map(|link| link.why.to_string())
            .collect();
        session.close();
        slint::platform::update_timers_and_animations();
        (
            missing.why.to_string(),
            missing.count,
            missing.retry,
            chips.join(" "),
        )
    };
    use WhyMissing::*;
    assert_eq!(
        said(&[Unreachable, Unreachable]),
        (
            "unreachable".into(),
            2,
            true,
            "unreachable unreachable".into()
        )
    );
    assert_eq!(
        said(&[Gone, Failed, SignIn, Unreachable]),
        (
            "sign-in".into(),
            1,
            true,
            "gone failed sign-in unreachable".into()
        )
    );
    assert_eq!(
        said(&[Gone, Failed]),
        ("failed".into(), 1, true, "gone failed".into())
    );
    assert_eq!(said(&[Gone]), ("gone".into(), 1, false, "gone".into()));
}

/// Try again asks for all files that may still come, once, and what comes goes into the
/// message (#1608).
#[test]
fn trying_again_asks_for_all_files_at_once() {
    use WhyMissing::*;
    let (setup, core, _events) = setup_that_downloads();
    let ui = setup.app.global::<ComposerUi>();
    let (session, files) = forward_without(&setup, &core, &[Unreachable, Gone, SignIn]);
    ui.invoke_retry_files();
    assert_eq!(session.attaching.get(), 1);
    assert!(ui.get_missing().trying);
    assert_eq!(ui.get_links().row_count(), 3, "they stay in sight");
    ui.invoke_retry_files();
    assert_eq!(session.attaching.get(), 1, "they're on their way");

    let answers = vec![here(&setup, &files[0]), here(&setup, &files[2])];
    session.originals_fetched(answers, true);
    assert_eq!(session.files.borrow().len(), 2);
    assert_eq!(ui.get_files_added(), 2);
    let missing = ui.get_missing();
    assert_eq!((missing.why.as_str(), missing.trying), ("gone", false));
    assert_eq!(session.missing_files(), std::slice::from_ref(&files[1]));
}

/// When the network is back, the files that couldn't be reached are asked for by
/// themselves. A download that left before is tried once more after it failed (#1608).
#[test]
fn files_are_asked_for_again_when_the_network_is_back() {
    use WhyMissing::*;
    let (setup, core, _events) = setup_that_downloads();
    let (session, files) = forward_without(&setup, &core, &[Unreachable, Gone, SignIn]);
    let asked = |session: &ComposeSession| {
        let originals = session.originals.borrow();
        originals
            .iter()
            .map(|file| file.is_asked_again())
            .collect::<Vec<_>>()
    };
    assert_eq!(asked(&session), [false; 3]);
    setup.composers.network_back();
    assert_eq!(asked(&session), [true, false, false]);
    assert!(!session.network_came_back.get());

    // It is on its way when the network goes and comes back once more.
    setup.composers.network_back();
    assert!(session.network_came_back.get());
    session.originals_fetched(vec![(files[0].clone(), Err(Unreachable))], true);
    assert_eq!(asked(&session), [false; 3]);
}

/// A download that left before the network came back is asked for once more when it fails,
/// and only once (#1608).
#[test]
fn a_download_that_failed_as_the_network_came_back_is_tried_once_more() {
    let (setup, core, events) = setup_that_downloads();
    // Its file isn't here, and its account has no worker to ask.
    a_sent_message(&setup, &core);
    let (session, _) = forward_without(&setup, &core, &[]);
    let file = MissingFile {
        filename: Some("report.pdf".into()),
        ..missing_file(70)
    };
    session.attach_originals(&core, vec![file]);
    setup.composers.network_back();
    assert!(session.network_came_back.get());
    let answers_until = |done: &dyn Fn() -> bool| {
        for _ in 0..1000 {
            while let Ok(event) = events.try_recv() {
                event();
                if done() {
                    return;
                }
            }
            setup._runtime.block_on(async {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            });
        }
        panic!("no answer came");
    };
    let asked_again = || session.originals.borrow()[0].is_asked_again();
    answers_until(&|| !session.network_came_back.get());
    assert!(asked_again());
    assert_eq!(session.attaching.get(), 1);
    answers_until(&|| session.attaching.get() == 0);
    assert!(!asked_again());
    assert_eq!(
        session.failed_originals(),
        [("report.pdf".to_string(), WhyMissing::Failed)]
    );
}

/// While sending asks something, the network's return waits for the answer: the message goes
/// at its time, or the files are asked for once it stays (#1608).
#[test]
fn the_network_comes_back_while_sending_asks() {
    let (setup, core, _events) = setup_that_downloads();
    let ui = setup.app.global::<ComposerUi>();
    let (session, files) = forward_without(&setup, &core, &[WhyMissing::Unreachable]);
    let at = chrono::Local::now() + chrono::Duration::days(2);
    let asks_as_the_network_returns = || {
        pick_time(&session, TimeFor::Send, Some(at));
        assert!(ui.get_send_check_open());
        setup.composers.network_back();
        assert_eq!(session.attaching.get(), 0);
        ui.set_send_check_open(false);
    };
    asks_as_the_network_returns();
    session.answer_send_check("cancel");
    assert_eq!(session.attaching.get(), 1, "the files are asked for now");

    session.count_attaching(false);
    session.originals_fetched(vec![(files[0].clone(), Err(WhyMissing::Unreachable))], true);
    asks_as_the_network_returns();
    session.answer_send_check("send");
    let sends = setup._runtime.block_on(core.file_core().scheduled_sends());
    let times: Vec<_> = sends.unwrap().iter().map(|send| send.send_at).collect();
    assert_eq!(times, [at.timestamp_millis()]);
}

/// The network's return is still remembered while the message goes out without a file, and
/// counts once that failed (#1608).
#[test]
fn files_are_asked_for_after_a_send_that_failed() {
    let (setup, core, _events) = setup_that_downloads();
    let (session, _) = forward_without(&setup, &core, &[WhyMissing::Unreachable]);
    session.network_came_back.set(true);
    session.send_action.set(Some(7));
    session.heed_network_back();
    assert_eq!(session.attaching.get(), 0, "it is on its way");
    setup.composers.send_finished(ComposeSendUpdate {
        action_id: 7,
        result: Err(crate::mail::NotSent::Failed("refused".into())),
    });
    assert_eq!(session.attaching.get(), 1);
}

/// The picker of Schedule send holds the files back as a question does, until it has a time or
/// closes without one (#1608).
#[test]
fn the_network_comes_back_while_a_time_is_picked() {
    let (setup, core, _events) = setup_that_downloads();
    when_picker::register(&setup.app, &setup.composers.state, setup._runtime.handle());
    let ui = setup.app.global::<ComposerUi>();
    let picker = setup.app.global::<WhenUi>();
    let (session, files) = forward_without(&setup, &core, &[WhyMissing::Unreachable]);
    let picks_as_the_network_returns = || {
        ui.invoke_schedule_send();
        assert!(picker.get_open());
        setup.composers.network_back();
        assert_eq!(session.attaching.get(), 0);
        picker.set_open(false);
    };
    picks_as_the_network_returns();
    picker.invoke_dismissed();
    assert_eq!(session.attaching.get(), 1, "the files are asked for now");

    session.count_attaching(false);
    session.originals_fetched(vec![(files[0].clone(), Err(WhyMissing::Unreachable))], true);
    picks_as_the_network_returns();
    picker.invoke_choose(0);
    assert_eq!(ui.get_send_check(), "files");
    assert!(ui.get_send_check_open());
    assert_eq!(session.attaching.get(), 0, "it asks something else");
    ui.set_send_check_open(false);
    session.answer_send_check("send");
    let sends = setup._runtime.block_on(core.file_core().scheduled_sends());
    assert_eq!(sends.unwrap().len(), 1);
}

/// Send names the files that aren't here, and only the user's word lets the message go
/// without them, at the time picked for it. Other files ask again (#1608).
#[test]
fn nothing_goes_out_without_a_file_unless_the_user_says_so() {
    use WhyMissing::*;
    let (setup, core, _events) = setup_that_downloads();
    let ui = setup.app.global::<ComposerUi>();
    let (session, _) = forward_without(&setup, &core, &[Gone, Gone, Unreachable, Gone, Gone]);
    let sends = || {
        setup
            ._runtime
            .block_on(core.file_core().scheduled_sends())
            .unwrap()
            .len()
    };
    let at = chrono::Local::now() + chrono::Duration::days(2);
    pick_time(&session, TimeFor::Send, Some(at));
    assert_eq!(ui.get_send_check(), "files");
    let asked = ui.get_send_check_files();
    assert_eq!((asked.count, asked.more, asked.retry), (5, 2, true));
    assert_eq!(asked.names, "1.pdf\n2.pdf\n3.pdf");
    assert_eq!(sends(), 0);

    // Going back keeps the files, and Send asks again.
    ui.set_send_check_open(false);
    session.answer_send_check("cancel");
    assert_eq!(session.missing_files().len(), 5);
    session.remove_link(0);
    pick_time(&session, TimeFor::Send, Some(at));
    assert!(ui.get_send_check_open());
    assert_eq!(ui.get_send_check_files().count, 4);
    assert_eq!(sends(), 0);

    // What the user said counts for these files, not for others.
    ui.set_send_check_open(false);
    *session.sent_without.borrow_mut() = vec!["other.pdf".into()];
    pick_time(&session, TimeFor::Send, Some(at));
    assert!(ui.get_send_check_open());

    ui.set_send_check_open(false);
    session.answer_send_check("send");
    assert_eq!(sends(), 1);
}

/// Asking for a file again, or taking one out, takes back that the message may go without
/// (#1608).
#[test]
fn trying_again_takes_back_that_a_message_may_go_without_a_file() {
    use WhyMissing::*;
    let (setup, core, _events) = setup_that_downloads();
    let ui = setup.app.global::<ComposerUi>();
    let (session, files) = forward_without(&setup, &core, &[Failed, Gone]);
    let may_go = || *session.sent_without.borrow_mut() = session.absent_files();
    may_go();
    ui.invoke_retry_files();
    session.count_attaching(false);
    session.originals_fetched(vec![(files[0].clone(), Err(Failed))], true);
    session.save(1, "ben@example.test", "", "", "Fwd: Report", "Here", true);
    assert!(ui.get_send_check_open());
    ui.set_send_check_open(false);
    session.answer_send_check("cancel");

    may_go();
    session.remove_link(0);
    session.remove_link(0);
    assert!(session.missing_files().is_empty());
    assert!(session.sent_without.borrow().is_empty());
}

/// "Try again" in the question asks for the files, and nothing is sent.
#[test]
fn the_question_before_sending_can_ask_for_the_files_again() {
    let (setup, core, _events) = setup_that_downloads();
    let ui = setup.app.global::<ComposerUi>();
    let (session, _) = forward_without(&setup, &core, &[WhyMissing::Failed]);
    session.save(1, "ben@example.test", "", "", "Fwd: Report", "Here", true);
    assert_eq!(ui.get_send_check(), "files");
    ui.set_send_check_open(false);
    session.answer_send_check("retry");
    assert!(ui.get_missing().trying);
    assert!(!session.disposed.get());
    assert_eq!(session.missing_files().len(), 1);
}

/// A file that couldn't go up by link is in the same question, and "Try again" sends it up
/// again where that can be: with a storage service, and the file still here (#1608).
#[test]
fn the_question_before_sending_can_send_a_file_up_again() {
    let (setup, core, _events) = setup_that_downloads();
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute(
                "INSERT INTO link_services
                     (id, kind, server_url, login_name, display_name, created_at)
                 VALUES (1, 'nextcloud', 'http://127.0.0.1:1/', 'me', 'Files', 0)",
                [],
            )?;
            Ok(())
        }))
        .unwrap();
    let ui = setup.app.global::<ComposerUi>();
    let (session, _) = forward_without(&setup, &core, &[]);
    let path = setup._dir.path().join("video.mp4");
    std::fs::write(&path, "0123456789").unwrap();
    session.share_by_link(vec![NewAttachment {
        path: path.clone(),
        filename: Some("video.mp4".into()),
        import: None,
    }]);
    let fails = || {
        session.count_own_files(false);
        session.link_finished(0, Err("no room".into()));
    };
    let send = || session.save(1, "ben@example.test", "", "", "Fwd: Report", "Here", true);
    assert!(session.awaits_own_files());
    fails();
    send();
    assert_eq!(ui.get_send_check(), "files");
    let asked = ui.get_send_check_files();
    assert_eq!((asked.names.as_str(), asked.retry), ("video.mp4", true));
    ui.set_send_check_open(false);
    session.answer_send_check("retry");
    assert!(session.awaits_own_files(), "it goes up again");
    assert!(!ui.get_links().row_data(0).unwrap().failed);
    assert!(!session.disposed.get());

    // Gone from the disk, it can't.
    fails();
    std::fs::remove_file(&path).unwrap();
    send();
    assert!(ui.get_send_check_open());
    assert!(!ui.get_send_check_files().retry);
}

#[test]
fn a_long_name_keeps_its_start_and_its_extension() {
    assert_eq!(short_name("report.pdf"), "report.pdf");
    assert_eq!(
        short_name("Quarterly planning notes for the whole team 2027.xlsx"),
        "Quarterly planning…2027.xlsx"
    );
    assert_eq!(short_name("a\nb.pdf"), "a b.pdf");
    assert_eq!(short_name("a\u{202e}fdp.exe"), "afdp.exe");
}

pub(super) fn html_of(
    setup: &Setup,
    core: &CoreMailSource,
    draft_id: i64,
) -> (String, Option<String>) {
    let (draft, _hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(draft_id))
        .unwrap();
    (draft.body_text, draft.body_html)
}

/// The messages the core keeps while they're written.
pub(super) fn kept(setup: &Setup, core: &CoreMailSource) -> i64 {
    setup
        ._runtime
        .block_on(core.file_core().db.read(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM open_messages", [], |row| row.get(0))?)
        }))
        .unwrap()
}

/// What the next start of the app finds, however this one ends.
fn next_start(setup: &Setup) -> CoreMailSource {
    setup
        ._runtime
        .block_on(CoreMailSource::start(
            flectar_mail_core::config::Paths::for_tests(&setup._dir.path().join("data")),
            Arc::new(DevelopmentFileCredentialStore::new(
                setup._dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        ))
        .unwrap()
}

/// Has the account keep its drafts on its server.
fn on_a_server(setup: &Setup, core: &CoreMailSource) {
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            conn.execute("UPDATE accounts SET mail_protocol = 'jmap'", [])?;
            Ok(())
        }))
        .unwrap();
}

/// The person paused.
pub(super) fn pause(session: &Rc<ComposeSession>) {
    session.rests();
    session.settle_kept();
}

fn write(session: &ComposeSession, text: &str) {
    session.edit(|document| document.insert_text(text));
}

#[test]
fn a_message_is_kept_a_moment_after_it_changes() {
    let (setup, core) = setup_with_core();
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    let host = session.host().unwrap();
    session.set_quote(
        &host.ui(),
        Some(ComposeQuote::reply(
            "On Monday, Ben wrote:",
            "See you\n│ there",
            Some("<p>See you there</p>"),
        )),
    );
    write(&session, "Bring the plan. ");
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(4, 4)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let picture = crate::rich_compose::InlineImage::from_file_bytes(png.into_inner(), "a plan");
    session.edit(|document| document.insert_image(picture.unwrap()));
    // Still being typed.
    session.message_changed();
    session.look_for_changes();
    session.settle_kept();
    assert_eq!(kept(&setup, &core), 0);
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    assert!(drafts(&setup, &core).is_empty());

    let body = session.document.borrow().text().to_owned();
    let expected = session.saved_parts(&body, false);
    let next = next_start(&setup);
    let saved = drafts(&setup, &next);
    assert_eq!(saved.len(), 1);
    assert_eq!(html_of(&setup, &next, saved[0]), expected);
    assert_eq!(kept(&setup, &next), 0);
}

#[test]
fn an_untouched_or_emptied_message_is_not_kept() {
    let (setup, core) = setup_with_core();
    setup.app.invoke_open_compose("".into());
    let session = setup.composers.in_app().unwrap();
    let host = session.host().unwrap();
    let ui = host.ui();
    // A reply as it opens, with what it answers below it.
    ui.set_to("ben@example.test".into());
    ui.set_subject("Re: Plans".into());
    session.set_quote(&ui, Some(ComposeQuote::reply("Ben wrote:", "Plans", None)));
    session.record_opened(&ui);
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);

    write(&session, "Yes");
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    session.edit(|document| document.load("", 0, 0));
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    session.close();
    assert!(drafts(&setup, &core).is_empty());
}

#[test]
fn each_open_message_keeps_to_one_draft_of_its_own() {
    let (setup, core) = setup_with_core();
    on_a_server(&setup, &core);
    setup.app.set_compose_in_window(true);
    setup.app.invoke_open_compose("first@example.test".into());
    setup.app.invoke_open_compose("second@example.test".into());
    let sessions = setup.composers.sessions.borrow().clone();
    assert_eq!(sessions.len(), 2);
    for round in ["One. ", "Two. ", "Three. "] {
        for session in &sessions {
            write(session, round);
            session.keep_now(Upload::Now);
            session.settle_kept();
        }
    }
    let saved = drafts(&setup, &core);
    assert_eq!(saved.len(), 2);
    for (session, id) in sessions.iter().zip(&saved) {
        assert_eq!(session.intent.borrow().draft_id, Some(*id));
        // Opened from Drafts, it is the composer it is written in.
        assert!(Rc::ptr_eq(
            &setup.composers.holding_draft(*id).unwrap(),
            session
        ));
        session.save_to_drafts();
        assert!(session.disposed.get());
    }
    assert_eq!(drafts(&setup, &core), saved);
    assert_eq!(kept(&setup, &core), 0);
    assert_eq!(drafts(&setup, &next_start(&setup)), saved);
}

#[test]
fn a_discarded_message_takes_its_draft_along_and_gives_an_older_one_back() {
    let (setup, core) = setup_with_core();
    on_a_server(&setup, &core);
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    write(&session, "Never mind");
    session.keep_now(Upload::Now);
    session.settle_kept();
    assert_eq!(drafts(&setup, &core).len(), 1);
    session.close();
    assert!(drafts(&setup, &core).is_empty());

    // A draft that was there before is as it was before.
    setup
        .app
        .invoke_open_compose("ben@example.test, anna".into());
    let session = setup.composers.in_app().unwrap();
    write(&session, "As it was");
    session.save_to_drafts();
    let saved = drafts(&setup, &core);
    assert_eq!(saved.len(), 1);
    let before = html_of(&setup, &core, saved[0]);
    let open = || {
        let (draft, _hold) = setup
            ._runtime
            .block_on(core.draft_to_edit(saved[0]))
            .unwrap();
        setup.composers.show_draft(&setup.app, draft);
        setup.composers.in_app().unwrap()
    };
    let session = open();
    // Only looked at, it isn't touched.
    session.keep_now(Upload::Now);
    session.settle_kept();
    assert_eq!(kept(&setup, &core), 0);
    write(&session, "Changed. ");
    session.keep_now(Upload::Now);
    session.settle_kept();
    assert_ne!(html_of(&setup, &core, saved[0]), before);
    session.close();
    assert_eq!(drafts(&setup, &core), saved);
    assert_eq!(html_of(&setup, &core, saved[0]), before);
    let session = open();
    assert_eq!(
        session.host().unwrap().ui().get_to(),
        "ben@example.test, anna"
    );
}

#[test]
fn a_message_that_could_not_be_queued_stays_one_draft() {
    let (setup, core) = setup_with_core();
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    write(&session, "Hello");
    pause(&session);
    session.save_to_drafts();
    let saved = drafts(&setup, &core);

    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    write(&session, "Hello");
    // As sending leaves it when the message was saved and then refused.
    session.not_queued(&core, saved[0], None);
    write(&session, ", Ben");
    pause(&session);
    let next = next_start(&setup);
    assert_eq!(drafts(&setup, &next), saved, "it went into the same draft");
    session.close();
    assert!(drafts(&setup, &core).is_empty());
}

/// Undo opens the message again as it was before it was sent: discarding it leaves nothing
/// behind, unless it came from Drafts or goes there now (#1607).
#[test]
fn a_message_whose_sending_is_undone_can_be_discarded() {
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
    let send_and_undo = |session: Rc<ComposeSession>| {
        let host = session.host().unwrap();
        let preferences = host.preferences();
        preferences.set_composer_preferences_ready(true);
        preferences.set_composer_sender_email("me@example.test".into());
        let body = host.ui().get_body();
        session.save(1, "ben@example.test", "", "", "Plans", &body, true);
        assert!(session.disposed.get(), "{}", host.ui().get_message().key);
        setup.app.global::<Notice>().invoke_act();
        setup.composers.in_app().unwrap()
    };
    let new = || {
        setup.app.invoke_open_compose("ben@example.test".into());
        let session = setup.composers.in_app().unwrap();
        write(&session, "Never mind");
        session
    };

    let session = send_and_undo(new());
    assert_eq!(session.host().unwrap().ui().get_body(), "Never mind");
    // Nobody discarded it yet, so it is safe in Drafts.
    pause(&session);
    assert_eq!(drafts(&setup, &core).len(), 1);
    session.close();
    assert!(drafts(&setup, &core).is_empty());
    assert_eq!(kept(&setup, &core), 0);

    // Sent and taken back once more, it is still that message.
    let session = send_and_undo(send_and_undo(new()));
    session.close();
    assert!(drafts(&setup, &core).is_empty());

    let session = send_and_undo(new());
    session.save_to_drafts();
    let saved = drafts(&setup, &core);
    assert_eq!(saved.len(), 1);

    let (draft, hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(saved[0]))
        .unwrap();
    setup.composers.show_draft(&setup.app, draft);
    let session = send_and_undo(setup.composers.in_app().unwrap());
    session.close();
    assert_eq!(drafts(&setup, &core), saved);
    drop(hold);

    // It is as it was before it was changed and sent, its files too.
    let open = || {
        let (draft, _hold) = setup
            ._runtime
            .block_on(core.draft_to_edit(saved[0]))
            .unwrap();
        setup.composers.show_draft(&setup.app, draft);
        setup.composers.in_app().unwrap()
    };
    let file = setup._dir.path().join("plan.txt");
    std::fs::write(&file, "Monday").unwrap();
    let session = open();
    session.attach(vec![NewAttachment {
        path: file,
        filename: Some("plan.txt".into()),
        import: None,
    }]);
    session.save_to_drafts();
    let before = html_of(&setup, &core, saved[0]);
    let session = open();
    write(&session, "Changed. ");
    session.remove_attachment(0);
    let session = send_and_undo(session);
    assert_ne!(html_of(&setup, &core, saved[0]), before);
    session.close();
    assert_eq!(drafts(&setup, &core), saved);
    assert_eq!(html_of(&setup, &core, saved[0]), before);
    let session = open();
    let files = session.files.borrow();
    assert_eq!(files.len(), 1);
    assert_eq!(std::fs::read(&files[0].path).unwrap(), b"Monday");
}

#[test]
fn a_signature_being_written_is_not_kept() {
    let (setup, core) = setup_with_core();
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    *session.signature_target.borrow_mut() = Some(SignatureTarget {
        account_id: 1,
        id: String::new(),
        return_to_settings: false,
    });
    write(&session, "Ana");
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    // The same text in a message is.
    *session.signature_target.borrow_mut() = None;
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
}

/// A saved draft with `text`, open again.
fn reopened(setup: &Setup, core: &CoreMailSource, to: &str, text: &str) -> Rc<ComposeSession> {
    setup.app.invoke_open_compose(to.into());
    let session = setup.composers.in_app().unwrap();
    write(&session, text);
    session.save_to_drafts();
    let saved = drafts(setup, core);
    let (draft, _hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(*saved.last().unwrap()))
        .unwrap();
    setup.composers.show_draft(&setup.app, draft);
    setup.composers.in_app().unwrap()
}

#[test]
fn a_reopened_draft_is_kept_when_only_its_formatting_changes() {
    let (setup, core) = setup_with_core();
    let session = reopened(&setup, &core, "ben@example.test", "Bring the plan");
    pause(&session);
    assert_eq!(kept(&setup, &core), 0, "it was only opened");

    let bold = || session.edit(|document| document.format("bold", "Bring the plan", 0, 5));
    bold();
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    // As it was, it needs no note.
    bold();
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    bold();
    pause(&session);
    let next = next_start(&setup);
    let saved = drafts(&setup, &next);
    assert_eq!(saved.len(), 1);
    let html = html_of(&setup, &next, saved[0]).1.unwrap();
    assert!(
        html.contains("<strong>Bring</strong>") || html.contains("<b>Bring</b>"),
        "{html}"
    );
}

#[test]
fn a_direction_chosen_for_an_empty_last_line_is_kept() {
    let (setup, core) = setup_with_core();
    let session = reopened(&setup, &core, "ben@example.test", "Bring the plan");
    let text = "Bring the plan\n";
    session.edit(|document| document.load(text, 0, 0));
    session.opened_whole(&session.host().unwrap());
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    let end = text.len() as i32;
    session.edit(|document| document.format("direction:rtl", text, end, end));
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    let next = next_start(&setup);
    let saved = drafts(&setup, &next);
    assert_eq!(saved.len(), 1);
    let html = html_of(&setup, &next, saved[0]).1.unwrap();
    assert!(html.contains(r#"dir="rtl""#), "{html}");
}

#[test]
fn a_draft_with_automatic_copies_is_untouched_when_it_is_only_opened() {
    let (setup, core) = setup_with_core();
    let session = reopened(&setup, &core, "ben@example.test", "Hello");
    let host = session.host().unwrap();
    // As it was saved with them, before the account's preferences are here.
    host.ui().set_cc("archive@example.test".into());
    session.opened_whole(&host);
    session.sender_chosen.set(false);
    session.copies.borrow_mut().insert(
        "me@example.test".into(),
        flectar_mail_core::models::AutomaticCopies {
            cc: vec![Address {
                name: None,
                email: "archive@example.test".into(),
            }],
            bcc: Vec::new(),
        },
    );
    session.apply_copies("me@example.test");
    assert_ne!(*session.added_copies.borrow(), Default::default());
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    // Taking one out is a change.
    host.ui().set_cc("".into());
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
}

#[test]
fn a_pasted_layout_is_written_once() {
    let (setup, core) = setup_with_core();
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    let layout = "<table><tr><td>Pat Lee</td><td>Support</td></tr></table>";
    session.edit(|document| document.paste_html(layout, PastedLayout::Keep).unwrap());
    assert_eq!(session.document.borrow().layouts().count(), 1);
    pause(&session);
    write(&session, " and more");
    pause(&session);
    let notes: Vec<String> = setup
        ._runtime
        .block_on(core.file_core().db.read(|conn| {
            Ok(conn
                .prepare("SELECT message_json FROM open_messages")?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?)
        }))
        .unwrap();
    assert_eq!(notes.len(), 1);
    assert!(!notes[0].contains("<table"), "{}", notes[0]);

    let body = session.document.borrow().text().to_owned();
    let expected = session.saved_parts(&body, false);
    assert!(expected.0.contains("Pat Lee"));
    let next = next_start(&setup);
    let saved = drafts(&setup, &next);
    assert_eq!(html_of(&setup, &next, saved[0]), expected);
}

#[test]
fn a_note_that_fails_is_tried_again_and_the_composer_says_so() {
    let (setup, core) = setup_with_core();
    let store = |sql: &'static str| {
        setup
            ._runtime
            .block_on(
                core.file_core()
                    .db
                    .write(move |conn| Ok(conn.execute_batch(sql)?)),
            )
            .unwrap();
    };
    store(
        "CREATE TRIGGER refuse BEFORE INSERT ON open_messages
         BEGIN SELECT RAISE(ABORT, 'full'); END",
    );
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    let ui = setup.app.global::<ComposerUi>();
    write(&session, "The last sentence");
    pause(&session);
    // It waits before the next try, though nothing changes.
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    assert_eq!(ui.get_message().key, "");
    for _ in 0..2 {
        session.retry_now();
        pause(&session);
    }
    assert_eq!(ui.get_message().key, "Compose failed: {}");
    store("DROP TRIGGER refuse");
    session.retry_now();
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    assert_eq!(ui.get_message().key, "");

    // What the composer says since then isn't about that, and stays.
    store(
        "CREATE TRIGGER refuse BEFORE UPDATE ON open_messages
         BEGIN SELECT RAISE(ABORT, 'full'); END",
    );
    write(&session, "One more");
    pause(&session);
    for _ in 0..2 {
        session.retry_now();
        pause(&session);
    }
    assert_eq!(ui.get_message().key, "Compose failed: {}");
    ui.set_notice(UiMessage::plain("Attaching the original's files…"), false);
    store("DROP TRIGGER refuse");
    session.retry_now();
    pause(&session);
    assert_eq!(ui.get_message().key, "Attaching the original's files…");
}

#[test]
fn a_message_that_rests_is_noted_to_stay() {
    use flectar_mail_core::open_messages::OpenNote::{Passing, Settled};

    let (setup, core) = setup_with_core();
    let look = |session: &Rc<ComposeSession>| {
        session.look_for_changes();
        session.settle_kept();
    };
    let parts_given = || {
        setup
            ._runtime
            .block_on(core.file_core().db.read(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM given", [], |row| row.get::<_, i64>(0))?)
            }))
            .unwrap()
    };
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            Ok(conn.execute_batch(
                "CREATE TABLE given (name TEXT);
                 CREATE TRIGGER given_parts BEFORE INSERT ON open_message_parts
                 BEGIN INSERT INTO given VALUES (new.name); END",
            )?)
        }))
        .unwrap();
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    let quote = ComposeQuote::reply("Ben wrote:", "Plans", Some("<p>Plans</p>"));
    let host = session.host().unwrap();
    session.set_quote(&host.ui(), Some(quote));
    session.record_opened(&host.ui());

    // Typed in for long, it is written as it is, and once more when it rests.
    write(&session, "A long paragraph. ");
    session.typed_for_long();
    session.settle_kept();
    assert_eq!(session.take_notes(), [Passing]);
    look(&session);
    assert!(
        session.take_notes().is_empty(),
        "it was typed in a moment ago"
    );
    assert!(session.next_look().unwrap() <= Duration::from_secs(2));
    session.rests();
    session.settle_kept();
    assert_eq!(session.take_notes(), [Settled]);
    assert_eq!(parts_given(), 2, "the original's text and HTML, once");
    session.rests();
    session.settle_kept();
    assert!(session.take_notes().is_empty());
    assert_eq!(kept(&setup, &core), 1);

    // So it is when the app closes or leaves the front in between.
    write(&session, "Another. ");
    session.typed_for_long();
    for _ in 0..2 {
        session.keep_now(Upload::No);
        session.settle_kept();
    }
    assert_eq!(session.take_notes(), [Passing, Settled]);

    // And when all of it is taken out again.
    session.edit(|document| document.load("", 0, 0));
    session.typed_for_long();
    session.settle_kept();
    assert_eq!(kept(&setup, &core), 0);
    for _ in 0..2 {
        session.rests();
        session.settle_kept();
    }
    assert_eq!(session.take_notes(), [Passing, Settled]);
    // With nothing left to do, nothing runs.
    assert_eq!(session.next_look(), None);
}

/// Each change starts the wait by itself, wherever it is made.
#[test]
fn every_change_in_a_composer_is_looked_at() {
    let (setup, _core) = setup_with_core();
    setup.app.set_compose_in_window(true);
    setup.app.invoke_open_compose("".into());
    let session = setup.composers.sessions.borrow()[0].clone();
    let host = session.host().unwrap();
    host.window().set_size(slint::PhysicalSize::new(1400, 900));
    host.window().take_snapshot().unwrap();
    slint::platform::update_timers_and_animations();
    session.edit(|document| document.insert_text("Hello"));
    let text = |document: &mut RichComposeDocument| document.format("bold", "Hello", 0, 5);
    type Change<'a> = &'a dyn Fn(&ComposerUi);
    host.preferences()
        .set_composer_sender_identities(ModelRc::new(VecModel::from(vec![SenderIdentityChoice {
            email: "sales@example.test".into(),
            label: "Sales".into(),
        }])));
    let changes: [(&str, Change); 10] = [
        ("to", &|ui| ui.set_to("ben@example.test".into())),
        ("cc", &|ui| ui.set_cc("ana@example.test".into())),
        ("bcc", &|ui| ui.set_bcc("eve@example.test".into())),
        ("subject", &|ui| ui.set_subject("Plans".into())),
        ("sender", &|_| session.choose_sender(0)),
        ("receipt", &|ui| ui.set_request_receipt(true)),
        ("importance", &|ui| ui.set_importance(1)),
        ("format", &|_| session.edit(text)),
        ("body", &|ui| ui.set_body("Hello, Ben".into())),
        ("sending", &|ui| ui.set_sending(!ui.get_sending())),
    ];
    for (what, change) in changes {
        slint::platform::update_timers_and_animations();
        session.settle_kept();
        session.kept_is_quiet();
        assert_eq!(session.next_look(), None);
        change(&host.ui());
        slint::platform::update_timers_and_animations();
        assert!(session.next_look().is_some(), "{what}");
    }
}

/// Saved without being asked, it would no longer be the agent's.
#[test]
fn a_message_an_agent_asked_to_send_has_no_upload_due() {
    use flectar_mail_core::open_messages::OpenNote::Settled;

    let (setup, core) = setup_with_core();
    on_a_server(&setup, &core);
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    session.save(1, "ben@example.test", "", "", "Plans", "Thursday", false);
    let saved = drafts(&setup, &core);
    let (draft, _hold) = setup
        ._runtime
        .block_on(core.draft_to_edit(saved[0]))
        .unwrap();
    assert!(setup.composers.show_review(draft, "Claude"));
    let session = setup.composers.holding_draft(saved[0]).unwrap();
    write(&session, "Changed. ");
    pause(&session);
    assert_eq!(session.take_notes(), [Settled]);
    session.uploaded_long_ago();
    session.look_for_changes();
    session.settle_kept();
    assert!(session.take_notes().is_empty());
    assert_eq!(session.next_look(), None);
}

#[test]
fn a_discard_that_fails_is_told() {
    let (setup, core) = setup_with_core();
    crate::undo::install(
        &setup.app,
        &setup.composers.state,
        setup._runtime.handle(),
        crate::ExternalUrlOpener::default(),
    );
    on_a_server(&setup, &core);
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    write(&session, "Never mind");
    session.keep_now(Upload::Now);
    session.settle_kept();
    let saved = drafts(&setup, &core);
    assert_eq!(saved.len(), 1);
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            Ok(conn.execute_batch(
                "CREATE TRIGGER refuse BEFORE DELETE ON messages
                 BEGIN SELECT RAISE(ABORT, 'full'); END",
            )?)
        }))
        .unwrap();
    session.close();
    assert_eq!(drafts(&setup, &core), saved);
    let notice = setup.app.global::<Notice>();
    assert!(notice.get_shown());
    assert_eq!(notice.get_message().key, "Could not discard the draft: {}");
}

#[test]
fn an_emptied_message_takes_the_draft_it_was_saved_to_along() {
    let (setup, core) = setup_with_core();
    on_a_server(&setup, &core);
    setup.app.invoke_open_compose("".into());
    let session = setup.composers.in_app().unwrap();
    write(&session, "Never mind");
    session.keep_now(Upload::Now);
    session.settle_kept();
    assert_eq!(drafts(&setup, &core).len(), 1);
    session.edit(|document| document.load("", 0, 0));
    pause(&session);
    assert!(drafts(&setup, &core).is_empty());
    assert_eq!(session.intent.borrow().draft_id, None);
    // Written again, it is a new one.
    write(&session, "After all");
    session.keep_now(Upload::Now);
    session.settle_kept();
    assert_eq!(drafts(&setup, &core).len(), 1);
}

#[test]
fn a_phone_keeps_messages_at_once_and_uploads_them_when_it_is_hidden() {
    let (setup, core) = setup_with_core();
    on_a_server(&setup, &core);
    setup.app.invoke_open_compose("ben@example.test".into());
    let session = setup.composers.in_app().unwrap();
    write(&session, "One. ");
    super::kept::app_left_the_front();
    session.settle_kept();
    assert_eq!(kept(&setup, &core), 1);
    assert!(
        drafts(&setup, &core).is_empty(),
        "it is only beside another"
    );
    assert!(session.is_looked_after());

    super::kept::app_was_hidden();
    session.settle_kept();
    let saved = drafts(&setup, &core);
    assert_eq!(saved.len(), 1);
    assert!(!session.is_looked_after());
    super::kept::app_came_back();
    assert!(session.is_looked_after());

    // A moment later the newer version waits for its time in the queue, where the app may be
    // gone by then.
    let before = html_of(&setup, &core, saved[0]);
    write(&session, "Two. ");
    super::kept::app_was_hidden();
    session.settle_kept();
    assert_eq!(drafts(&setup, &core), saved);
    assert_ne!(html_of(&setup, &core, saved[0]), before);
    let waiting: i64 = setup
        ._runtime
        .block_on(core.file_core().db.read(|conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM pending_actions
                 WHERE kind = 'save_draft' AND state = 'pending'",
                [],
                |row| row.get(0),
            )?)
        }))
        .unwrap();
    assert_eq!(waiting, 1);
    // Hidden once more, the time stays the same.
    let Upload::In(wait) = session.upload_when_hidden(false) else {
        panic!("it waits");
    };
    super::kept::app_came_back();
    write(&session, "Three. ");
    super::kept::app_was_hidden();
    session.settle_kept();
    assert!(matches!(session.upload_when_hidden(false), Upload::In(again) if again <= wait));
    let next = next_start(&setup);
    assert_eq!(drafts(&setup, &next), saved);

    // Large files wait for a connection that isn't paid for by the byte.
    session.close();
    setup.app.invoke_open_compose("ana@example.test".into());
    let session = setup.composers.in_app().unwrap();
    session.files.borrow_mut().push(crate::ComposeFile {
        path: setup._dir.path().join("video.mp4"),
        filename: "video.mp4".into(),
        size: 3 * 1024 * 1024,
        _import: None,
        _held: None,
        shrinkable: false,
        original: None,
    });
    assert_eq!(session.upload_when_hidden(false), Upload::Now);
    assert_eq!(session.upload_when_hidden(true), Upload::No);
}

/// A draft whose text is still on the server opens once it is here, and the user reads why if
/// it doesn't come. The draft asked for last is the one that opens, beside a message that was
/// started meanwhile.
#[test]
fn a_draft_opens_once_its_text_came_from_the_server() {
    let (setup, core) = setup_that_loads_drafts();
    crate::undo::install(
        &setup.app,
        &setup.composers.state,
        setup._runtime.handle(),
        crate::ExternalUrlOpener::default(),
    );
    let sql = |sql: &'static str| {
        let store = core.file_core();
        let ran = store.db.write(move |conn| Ok(conn.execute_batch(sql)?));
        setup._runtime.block_on(ran).unwrap();
    };
    sql(
        "INSERT INTO folders (id, account_id, path, role) VALUES (65, 1, 'Drafts', 'drafts');
         INSERT INTO threads (id, account_id, subject_norm, last_message_at, message_count)
           VALUES (60, 1, 'plans', 5, 2);
         INSERT INTO messages (id, account_id, thread_id, folder_id, subject, from_addr, to_json,
                               date, is_read, is_outgoing, is_draft)
           VALUES (61, 1, 60, 65, 'Plans', 'me@example.test',
                   '[{\"email\":\"ben@example.test\"}]', 4, 1, 1, 1),
                  (62, 1, 60, 65, 'More plans', 'me@example.test', '[]', 5, 1, 1, 1);",
    );
    let row = |id| MailMessage {
        message_id: Some(id),
        thread_id: Some(60),
        account_id: 1,
        label: "DRAFT".into(),
        ..Default::default()
    };
    let composers = &setup.composers;
    let told = || {
        let notice = setup.app.global::<Notice>();
        notice.get_shown().then(|| notice.get_message().key)
    };

    composers.load_draft(&setup.app, &core, &row(61), ReaderKey::Main);
    assert_eq!(
        told().unwrap(),
        "This message couldn't be downloaded. Check the connection and try again."
    );
    sql("UPDATE accounts SET sync_state = 'needs_reauth'");
    composers.load_draft(&setup.app, &core, &row(61), ReaderKey::Main);
    assert_eq!(
        told().unwrap(),
        "Sign in again on this device to keep getting mail."
    );
    assert!(composers.in_app().is_none());

    sql("INSERT INTO message_bodies (message_id, text_body)
         VALUES (61, 'See you there'), (62, 'And then')");
    let loaded = |id| {
        let loaded = setup._runtime.block_on(core.load_draft(&row(id)));
        assert!(loaded.is_ok());
        loaded
    };
    let asked = composers.drafts_asked.get();
    let arrived = |asked, loaded| {
        composers.draft_arrived(&setup.app, asked, loaded, ReaderKey::Main);
    };
    crate::undo::loading(&setup.app);
    arrived(asked - 1, loaded(62));
    assert!(composers.in_app().is_none(), "another one was asked for");
    assert_eq!(told().unwrap(), "Loading message…");
    arrived(asked - 1, Err(DraftRefused::NotDownloaded));
    assert_eq!(told().unwrap(), "This message couldn't be downloaded.");

    crate::undo::loading(&setup.app);
    arrived(asked, loaded(61));
    assert_eq!(told(), None);
    let open = composers.in_app().unwrap();
    assert_eq!(open.intent.borrow().draft_id, Some(61));

    arrived(asked, loaded(62));
    let still = composers.in_app().unwrap();
    assert!(Rc::ptr_eq(&open, &still));
    let beside = composers.holding_draft(62).unwrap();
    assert!(!beside.is_in_app());
}

/// Puts a message the user sent in the store, with a file that isn't here, and shows it.
pub(super) fn a_sent_message(setup: &Setup, core: &CoreMailSource) {
    setup
        ._runtime
        .block_on(core.file_core().db.write(|conn| {
            Ok(conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role) VALUES (50, 1, 'Sent', 'sent');
                 INSERT INTO threads (id, account_id, subject_norm, last_message_at, message_count)
                   VALUES (50, 1, 'plans', 5, 1);
                 INSERT INTO messages (id, account_id, thread_id, folder_id, uid, subject,
                                       from_addr, to_json, date, is_read, is_outgoing, body_state)
                   VALUES (50, 1, 50, 50, 5, 'Plans', 'me@example.test',
                           '[{\"email\":\"ben@example.test\"}]', 5, 1, 1, 'cached');
                 INSERT INTO message_bodies (message_id, text_body, html_body)
                   VALUES (50, 'Bring the plan', '<div>Bring the <b>plan</b></div>');
                 INSERT INTO attachments (id, message_id, filename, mime_type, size, is_inline)
                   VALUES (70, 50, 'report.pdf', 'application/pdf', 9, 0);",
            )?)
        }))
        .unwrap();
    show_the_sent_message(setup);
}

/// Shows that message, also after a saved draft had the list read again.
fn show_the_sent_message(setup: &Setup) {
    let mut state = setup.composers.state.borrow_mut();
    state.messages = vec![crate::mail::MailMessage {
        id: 50,
        thread_id: Some(50),
        message_id: Some(50),
        account_id: 1,
        ..Default::default()
    }];
    state.selected_id = Some(50);
}

/// Opens a received message to edit as new, whose HTML shows `pictures`, its parts: each one's
/// name, type and file.
fn edited_with_pictures(
    text: &str,
    pictures: &[(&'static str, &'static str, Vec<u8>)],
) -> (Setup, CoreMailSource, Rc<ComposeSession>) {
    let mut html = format!("<p>Hi <b>Ben</b></p>{text}");
    for (name, ..) in pictures {
        html.push_str(&format!("<p><img src=\"cid:{name}@x\"></p>"));
    }
    edited(html, "Bring the plan".into(), pictures, false)
}

/// Opens a message with `html` and `plain` text and `pictures` as its parts to edit as new:
/// one that was received, or the local copy of a sent one, whose parts have no files here.
fn edited(
    html: String,
    plain: String,
    pictures: &[(&'static str, &'static str, Vec<u8>)],
    sent: bool,
) -> (Setup, CoreMailSource, Rc<ComposeSession>) {
    let (setup, core) = setup_with_core();
    a_sent_message(&setup, &core);
    let mut parts = Vec::new();
    for (name, mime_type, file) in pictures {
        let path = setup._dir.path().join(name);
        std::fs::write(&path, file).unwrap();
        let path = (!sent).then(|| path.to_string_lossy().into_owned());
        parts.push((*name, *mime_type, file.len() as i64, path));
    }
    setup
        ._runtime
        .block_on(core.file_core().db.write(move |conn| {
            conn.execute("UPDATE messages SET is_outgoing = ?1", [sent])?;
            conn.execute(
                "UPDATE message_bodies SET html_body = ?1, text_body = ?2",
                [html, plain],
            )?;
            conn.execute("DELETE FROM attachments", [])?;
            for (index, (name, mime_type, size, path)) in parts.into_iter().enumerate() {
                conn.execute(
                    "INSERT INTO attachments (message_id, part_id, filename, mime_type, size,
                                              content_id, is_inline, file_path)
                     VALUES (50, ?1, ?2, ?3, ?4, ?2 || '@x', 1, ?5)",
                    (index.to_string(), name, mime_type, size, path),
                )?;
            }
            Ok(())
        }))
        .unwrap();
    let session = setup
        .composers
        .open_from_message(&setup.app, ReaderKey::Main, "edit_as_new", None)
        .unwrap();
    (setup, core, session)
}

fn photo(bytes: usize) -> Vec<u8> {
    let mut file = Vec::new();
    image::DynamicImage::new_rgb8(40, 20)
        .write_to(
            &mut std::io::Cursor::new(&mut file),
            image::ImageFormat::Png,
        )
        .unwrap();
    file.resize(bytes.max(file.len()), 0);
    file
}

fn missing_names(session: &ComposeSession) -> Vec<String> {
    let missing = session.missing_files();
    missing.iter().map(|file| file.name()).collect()
}

/// What the composer can't show of a message edited as new comes along as a file, and what it
/// shows doesn't come twice (#1788).
#[test]
fn an_edited_copy_attaches_the_pictures_it_cannot_show() {
    let shown = photo(0);
    let (_setup, _core, session) = edited_with_pictures(
        "",
        &[
            ("shown.png", "image/png", shown.clone()),
            ("phone.heic", "image/heic", b"\0\0\0\x18ftypheic".to_vec()),
            ("large.png", "image/png", photo((8 << 20) + 1)),
        ],
    );
    let document = session.document.borrow();
    let images: Vec<_> = document.images().collect();
    assert_eq!(images.len(), 1);
    assert_eq!(*images[0].data, *shown);
    assert!(document.text().starts_with("Hi Ben"));
    let mut files = missing_names(&session);
    files.sort();
    assert_eq!(files, ["large.png", "phone.heic"]);
}

/// The HTML and the text of a message whose signature is laid out in a table with a logo, and
/// the logo's address in it.
fn signed_with_a_logo(logo: &[u8]) -> (String, String, String) {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(logo);
    let address = format!("data:image/png;base64,{encoded}");
    let signature = format!(
        "<table><tr><td><img src=\"{address}\" alt=\"Logo\"></td><td><b>Ana</b></td></tr></table>"
    );
    let mut document = RichComposeDocument::default();
    // Its text has the letters a reference to a picture starts with.
    document.load("Acid: 5 ml", 10, 10);
    document.replace_signature(None, 10, Some(&signature), false, true);
    let html = document.body_html().unwrap();
    let plain = crate::rich_compose::with_plain_text_quotes(&document.plain_text());
    assert!(html.contains(&address));
    (html, plain, address)
}

fn assert_shows_the_logo(session: &ComposeSession, address: &str) {
    let document = session.document.borrow();
    assert_eq!(document.text(), "Acid: 5 ml\n\n-- \n\u{fffc}");
    assert!(document.layouts().next().unwrap().html.contains(address));
}

/// A logo in a signature laid out in a table stays there and doesn't come as a file as well.
#[test]
fn an_edited_copy_keeps_the_logo_of_its_signature_once() {
    let logo = photo(0);
    let (html, plain, address) = signed_with_a_logo(&logo);
    let picture = ("image1.png", "image/png", logo);
    let (_setup, _core, session) = edited(html, plain, &[picture], true);
    assert_shows_the_logo(&session, &address);
    assert!(missing_names(&session).is_empty());
}

/// Beside the logo, a picture the signature can't show comes as a file.
#[test]
fn an_edited_copy_attaches_what_its_signature_cannot_show() {
    let logo = photo(0);
    let (html, plain, address) = signed_with_a_logo(&logo);
    let html = html.replace(&address, "cid:logo.png@x").replacen(
        "<td>",
        "<td><img src=\"cid:phone.heic@x\">",
        1,
    );
    assert!(html.contains("phone.heic"));
    let pictures = [
        ("logo.png", "image/png", logo),
        ("phone.heic", "image/heic", b"\0\0\0\x18ftypheic".to_vec()),
    ];
    let (_setup, _core, session) = edited(html, plain, &pictures, false);
    assert_shows_the_logo(&session, &address);
    assert_eq!(missing_names(&session), ["phone.heic"]);
}

/// Photos larger than the text a style sheet is read for don't keep its margins out.
#[test]
fn an_edited_copy_with_a_large_photo_keeps_the_margins_of_its_style_sheet() {
    let html = "<style>p { margin: 0 }</style>\
                <p>Hi Ben,</p><p><img src=\"cid:plan.png@x\"></p><p>Bye</p>";
    let picture = ("plan.png", "image/png", photo(3 << 20));
    let (_setup, _core, session) = edited(html.into(), "The plan".into(), &[picture], false);
    assert_eq!(session.document.borrow().text(), "Hi Ben,\n\u{fffc}\nBye");
}

/// Its HTML can hold more than a message may send, which it says as it opens.
#[test]
fn an_edited_copy_over_the_limit_says_so() {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(photo(13 << 20));
    let two = format!("<p><img src=\"data:image/png;base64,{encoded}\"></p>").repeat(2);
    let (setup, _core, session) = edited_with_pictures(&two, &[]);
    assert_eq!(session.document.borrow().images().count(), 2);
    let notice = setup.app.global::<ComposerUi>().get_message();
    assert_eq!(
        notice.key,
        "Images and attachments can take up to 25 MB in all."
    );
}

/// All its pictures do when its text is too long to open with its formatting.
#[test]
fn an_edited_copy_with_too_much_text_attaches_all_pictures() {
    let long = "<i></i>".repeat(crate::compose_paste::MAX_HTML_BYTES / 7 + 1);
    let picture = ("shown.png", "image/png", photo(0));
    let (_setup, _core, session) = edited_with_pictures(&long, &[picture]);
    assert_eq!(session.document.borrow().images().count(), 0);
    assert_eq!(missing_names(&session), ["shown.png"]);
}

/// A message edited as new leaves nothing behind until something in it changes, also with
/// what goes into it by itself, and any one change is kept (#1508).
#[test]
fn a_message_edited_as_new_is_kept_only_once_it_changes() {
    let (setup, core) = setup_with_core();
    a_sent_message(&setup, &core);
    let report = setup._dir.path().join("report.pdf");
    std::fs::write(&report, "the report").unwrap();
    let open = || {
        show_the_sent_message(&setup);
        let session = setup
            .composers
            .open_from_message(&setup.app, ReaderKey::Main, "edit_as_new", None)
            .unwrap();
        assert_eq!(session.host().unwrap().ui().get_to(), "ben@example.test");
        // The account adds its copies, and the file arrives.
        session.copies.borrow_mut().insert(
            "me@example.test".into(),
            flectar_mail_core::models::AutomaticCopies {
                cc: vec![Address {
                    name: None,
                    email: "archive@example.test".into(),
                }],
                bcc: Vec::new(),
            },
        );
        session
            .host()
            .unwrap()
            .preferences()
            .set_composer_sender_email("me@example.test".into());
        session.apply_copies("me@example.test");
        assert_eq!(
            session.host().unwrap().ui().get_cc(),
            "archive@example.test"
        );
        let missing = session.missing_files();
        assert_eq!(missing.len(), 1);
        pause(&session);
        assert_eq!(kept(&setup, &core), 0, "its file is on its way");
        let file = flectar_mail_core::missing_files::FetchedFile {
            path: report.clone(),
            filename: "report.pdf".into(),
            size: 10,
            temporary: None,
            held: None,
        };
        session.originals_fetched(vec![(missing[0].clone(), Ok(vec![file]))], false);
        assert_eq!(session.files.borrow().len(), 1);
        session
    };

    let session = open();
    pause(&session);
    assert_eq!(kept(&setup, &core), 0, "it was only opened");
    session.keep_now(Upload::Now);
    session.settle_kept();
    save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
    assert!(drafts(&setup, &core).is_empty());
    session.close();
    slint::platform::update_timers_and_animations();

    type Change<'a> = &'a dyn Fn(&ComposeSession);
    let changes: [(&str, Change); 6] = [
        ("bold", &|session| {
            session.edit(|document| document.format("bold", "Bring the plan", 0, 5));
        }),
        ("text", &|session| {
            session.edit(|document| document.insert_text("Please "));
        }),
        ("importance", &|session| {
            session.host().unwrap().ui().set_importance(1);
        }),
        ("receipt", &|session| {
            session.host().unwrap().ui().set_request_receipt(true);
        }),
        ("copy", &|session| {
            session.host().unwrap().ui().set_cc("".into());
        }),
        ("file", &|session| session.files.borrow_mut().clear()),
    ];
    for (number, (what, change)) in changes.into_iter().enumerate() {
        let session = open();
        change(&session);
        pause(&session);
        assert_eq!(kept(&setup, &core), 1, "{what}");
        save_open_messages(crate::mail::COMPOSE_IMAGES_WAIT);
        assert_eq!(drafts(&setup, &core).len(), number + 1, "{what}");
        assert!(session.disposed.get(), "{what}");
        slint::platform::update_timers_and_animations();
    }
}

/// Continue editing opens the draft the reader shows, one of a conversation in Trash, and
/// puts it back into Drafts. Where it can't, the draft stays closed and the user reads why
/// (#1370).
#[test]
fn continue_editing_takes_a_draft_out_of_trash() {
    let (setup, core) = setup_that_loads_drafts();
    crate::undo::install(
        &setup.app,
        &setup.composers.state,
        setup._runtime.handle(),
        ExternalUrlOpener::default(),
    );
    let sql = |sql: &'static str| {
        setup
            ._runtime
            .block_on(
                core.file_core()
                    .db
                    .write(move |conn| Ok(conn.execute_batch(sql)?)),
            )
            .unwrap();
    };
    let folder = || {
        setup
            ._runtime
            .block_on(core.file_core().db.read(|conn| {
                Ok(
                    conn.query_row("SELECT folder_id FROM messages WHERE id = 61", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                )
            }))
            .unwrap()
    };
    sql(
        "INSERT INTO folders (id, account_id, path, role) VALUES (60, 1, 'Trash', 'trash');
         INSERT INTO threads (id, account_id, subject_norm, last_message_at, message_count)
           VALUES (60, 1, 'plans', 5, 2);
         INSERT INTO messages (id, account_id, thread_id, folder_id, subject, from_addr, to_json,
                               date, is_read, is_outgoing, is_draft, body_state)
           VALUES (61, 1, 60, 60, 'Re: Plans', 'me@example.test',
                   '[{\"email\":\"ben@example.test\"}]', 4, 1, 1, 1, 'cached'),
                  (62, 1, 60, 60, 'Plans', 'ben@example.test', '[]', 5, 1, 0, 0, 'cached');
         INSERT INTO message_bodies (message_id, text_body) VALUES (61, 'See you there');",
    );
    {
        let mut state = setup.composers.state.borrow_mut();
        let row = crate::mail::MailMessage {
            id: 60,
            thread_id: Some(60),
            account_id: 1,
            folder: "Trash".into(),
            label: "MAIL".into(),
            rights: flectar_mail_core::models::RowRights::ALL,
            ..Default::default()
        };
        let shown = |id, label: &str| crate::mail::MailMessage {
            id,
            label: label.into(),
            ..row.clone()
        };
        state.conversation_messages = vec![shown(62, "MAIL"), shown(61, "DRAFT")];
        state.conversation_owner_id = Some(60);
        state.conversation_selected_index = 1;
        state.selected_id = Some(60);
        state.messages = vec![row];
    }
    let open = || {
        setup
            .composers
            .open_from_message(&setup.app, ReaderKey::Main, "edit_draft", None);
        setup.composers.in_app()
    };

    let notice = setup.app.global::<Notice>();
    assert!(open().is_none());
    assert_eq!(folder(), 60);
    assert!(notice.get_shown());
    assert_eq!(notice.get_message().key, "Could not open draft: {}");
    assert_eq!(notice.get_message().argument, "not found: no drafts folder");

    sql("INSERT INTO folders (id, account_id, path, role) VALUES (65, 1, 'Drafts', 'drafts')");
    let session = open().unwrap();
    assert_eq!(session.intent.borrow().draft_id, Some(61));
    assert_eq!(
        setup.app.global::<ComposerUi>().get_to(),
        "ben@example.test"
    );
    assert_eq!(folder(), 65);
    assert_eq!(drafts(&setup, &core), [61]);
}
