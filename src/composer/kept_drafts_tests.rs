//! What a message being written keeps when it's saved half done.

use super::tests::{Setup, setup};
use super::*;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use flectar_mail_core::models::MissingFile;
use std::sync::Arc;

/// [`setup`] with a core of its own, whose account 1 is the one composers send from.
fn setup_with_core() -> (Setup, CoreMailSource) {
    let setup = setup();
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

fn drafts(setup: &Setup, core: &CoreMailSource) -> Vec<i64> {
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
    save_open_messages();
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
    };
    // Each try ends at once here, without the file.
    session.attach_originals(&core, vec![missing.clone()]);
    assert_eq!(session.missing_files(), std::slice::from_ref(&missing));
    session.originals_fetched(vec![(missing.clone(), Err("not here".into()))], false);
    assert_eq!(ui.get_links().row_count(), 1);
    let chip = ui.get_links().row_data(0).unwrap();
    assert!(chip.failed && chip.attached);
    assert_eq!(chip.name, "report.pdf");

    let send = || session.save(1, "ana@example.test", "", "", "Fwd: Report", "Here", true);
    send();
    assert_eq!(ui.get_message().key, "Remove {} to send the message.");
    assert_eq!(ui.get_message().argument, "report.pdf");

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
    session.originals_fetched(vec![(missing, Err("not here".into()))], false);

    // Taken out, the message goes without it.
    session.remove_link(0);
    assert!(session.missing_files().is_empty());
    assert_eq!(app.global::<ComposerUi>().get_links().row_count(), 0);
}
