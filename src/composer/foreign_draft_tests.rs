//! Drafts another app wrote: what they open with, go out with and are saved as (#1474).
use super::kept_drafts_tests::{html_of, kept, pause, setup_with_core};
use super::tests::{Setup, plain_draft, saved, setup};
use super::*;
use flectar_mail_core::models::UnfinishedRecipients;

const PICTURE: &str = "https://pictures.example/logo.png";

fn opened(setup: &Setup, id: i64, text: &str, html: &str) -> Rc<ComposeSession> {
    setup.app.set_compose_in_window(true);
    setup
        .composers
        .show_draft(&setup.app, plain_draft(id, text, Some(html)));
    setup.composers.holding_draft(id).unwrap()
}

/// Types `text` at the end of the message.
fn add(session: &ComposeSession, text: &str) {
    let host = session.host().unwrap();
    let ui = host.ui();
    let body = format!("{}{text}", ui.get_body());
    let end = body.len() as i32;
    ui.invoke_edit_body(body.into(), end, end, "".into());
}

fn page() -> String {
    format!(
        "<html><head><style>.note{{color:#c00000}}</style></head>\
         <body onload=\"run()\"><p>Hello <b>Ben</b>,</p><p class=\"note\">read this</p>\
         <form action=\"https://form.example\"><table><tr><td>One</td><td>Two</td></tr></table></form>\
         <script>run()</script>\
         <p onclick=\"run()\"><img src=\"{PICTURE}\" alt=\"Our logo\" width=\"120\" height=\"40\">\
         <img src=\"https://pictures.example/seen.gif\" width=\"1\" height=\"1\"></p>\
         <p>Bye</p></body></html>"
    )
}

#[test]
fn an_unchanged_draft_goes_out_with_its_own_html() {
    let setup = setup();
    // Its plain text says something else, which nobody saw.
    let session = opened(&setup, 7, "Use an app that shows HTML.", &page());
    assert!(!session.plain_text.get());
    let shown = session.document.borrow().text().to_owned();
    assert!(shown.starts_with("Hello Ben,\n\nread this\n"), "{shown:?}");
    assert!(shown.ends_with("Bye"), "{shown:?}");
    for send in [true, false] {
        let draft = saved(&session, send);
        let html = draft.body_html.unwrap();
        assert!(html.contains("<b>Ben</b>"), "{html}");
        assert!(html.contains("class=\"note\""), "{html}");
        assert!(html.contains("<td>One</td>"), "{html}");
        assert!(html.contains(PICTURE), "{html}");
        for left_out in ["script", "run()", "<form", "seen.gif"] {
            assert!(!html.contains(left_out), "{left_out} in {html}");
        }
        assert!(
            draft.body_text.starts_with("Hello Ben,"),
            "{}",
            draft.body_text
        );
        assert!(draft.body_text.contains("One\tTwo"), "{}", draft.body_text);
        assert!(!draft.body_text.contains("an app that shows"));
    }
}

/// Nor does it once the find bar has gone through it and changed nothing.
#[test]
fn a_searched_draft_goes_out_with_its_own_html() {
    let setup = setup();
    let session = opened(&setup, 7, "Hello Ben", &page());
    let before = saved(&session, true);
    let host = session.host().unwrap();
    let find = host.global::<crate::FindInText>();
    find.invoke_show();
    for direction in [0, 1, -1] {
        find.invoke_find("ben".into(), direction);
        assert_eq!(find.get_places(), 1);
    }
    find.invoke_replace("ben".into(), "Ben".into());
    find.invoke_replace_all("ben".into(), "Ben".into());
    find.invoke_replace_all("nobody".into(), "Ben".into());
    let draft = saved(&session, true);
    assert!(draft.body_html.as_ref().unwrap().contains("class=\"note\""));
    assert_eq!(draft.body_html, before.body_html);
    assert_eq!(draft.body_text, before.body_text);
}

#[test]
fn a_changed_draft_keeps_its_formatting_and_opens_the_same_again() {
    let setup = setup();
    let session = opened(&setup, 7, "Hello Ben", &page());
    add(&session, " now");
    let draft = saved(&session, false);
    let html = draft.body_html.clone().unwrap();
    assert!(!html.contains("class=\"note\""), "{html}");
    assert!(
        html.contains("<strong>Ben</strong>") || html.contains("<b>Ben</b>"),
        "{html}"
    );
    assert!(html.contains("color:#c00000"), "{html}");
    assert!(html.contains("<td>One</td>"), "{html}");
    assert!(html.contains(PICTURE), "{html}");
    assert!(!html.contains("seen.gif"), "{html}");

    // As a server gives it back.
    let served = flectar_mail_core::mime::sanitize_html(&html);
    for (id, html) in [(8, html), (9, served)] {
        let again = opened(&setup, id, &draft.body_text, &html);
        assert_eq!(
            again.document.borrow().text(),
            session.document.borrow().text()
        );
        assert!(
            again.foreign_draft.borrow().is_none(),
            "it is this app's now"
        );
        let saved = saved(&again, false);
        assert_eq!(saved.body_text, draft.body_text);
        assert_eq!(saved.body_html, draft.body_html);
    }
}

#[test]
fn text_the_html_hides_does_not_go_out() {
    let setup = setup();
    let html = "<p>Hello <b>Ben</b></p><div style=\"display:none\">Nobody sees this</div>";
    let session = opened(&setup, 7, "Hello Ben Nobody sees this", html);
    assert_eq!(session.document.borrow().text(), "Hello Ben");
    let draft = saved(&session, true);
    assert_eq!(draft.body_text, "Hello Ben");
    assert!(!draft.body_html.unwrap().contains("Nobody"));
}

#[test]
fn a_quote_with_another_in_it_stays_whole_below_the_text() {
    let setup = setup();
    let html = "<p>Fine with me.</p><p>On Monday Ana wrote:</p>\
                <blockquote><p>Shall we?</p><blockquote><p>Lunch on <i>Friday</i></p>\
                </blockquote></blockquote>";
    let session = opened(&setup, 7, "Fine with me.", html);
    assert_eq!(
        session.document.borrow().text(),
        "Fine with me.\n\nOn Monday Ana wrote:"
    );
    let quote = session.quote.borrow().clone().unwrap();
    assert_eq!(quote.plain, "> Shall we?\n>\n>> Lunch on Friday");
    add(&session, " (hello)");
    let draft = saved(&session, true);
    assert_eq!(
        draft.body_text,
        "Fine with me.\n\nOn Monday Ana wrote: (hello)\n\n> Shall we?\n>\n>> Lunch on Friday"
    );
    let sent = draft.body_html.unwrap();
    assert_eq!(sent.matches("<blockquote").count(), 2, "{sent}");
    assert!(sent.contains("<i>Friday</i>"), "{sent}");

    // It opens the same again, and can be edited as text.
    let again = opened(&setup, 8, &draft.body_text, &sent);
    assert_eq!(again.quote.borrow().as_ref(), Some(&quote));
    again.edit_quote();
    assert!(
        again
            .document
            .borrow()
            .text()
            .ends_with("│ Shall we?\n│ \n│ > Lunch on Friday"),
        "{:?}",
        again.document.borrow().text()
    );
}

#[test]
fn a_draft_nothing_changed_in_stays_as_it_is() {
    let (setup, core) = setup_with_core();
    let html = page();
    let mut draft = plain_draft(0, "Hello Ben", Some(&html));
    draft.draft_id = None;
    let id = setup
        ._runtime
        .block_on(core.file_core().save_incomplete_draft(
            draft,
            UnfinishedRecipients::default(),
            Vec::new(),
        ))
        .unwrap();
    let before = html_of(&setup, &core, id);
    let open = || {
        let (draft, _hold) = setup._runtime.block_on(core.draft_to_edit(id)).unwrap();
        setup.composers.show_draft(&setup.app, draft);
        setup.composers.in_app().unwrap()
    };
    let save = |session: &Rc<ComposeSession>| {
        let body = session.host().unwrap().ui().get_body();
        session.save(1, "ben@example.test", "", "", "Notes", &body, false);
    };
    let session = open();
    pause(&session);
    assert_eq!(kept(&setup, &core), 0);
    save(&session);
    assert!(!setup.app.global::<ComposerUi>().get_open());
    assert_eq!(html_of(&setup, &core, id), before);

    let session = open();
    add(&session, "!");
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    save(&session);
    let after = html_of(&setup, &core, id);
    assert_ne!(after, before);
    assert!(after.0.ends_with("Bye!"), "{}", after.0);
}

/// Only in Drafts, though. Saving a draft that lies in Trash takes it out of there,
/// whether or not something changed in it.
#[test]
fn saving_an_unchanged_draft_leaves_it_alone_only_in_drafts() {
    let (setup, core) = setup_with_core();
    let store = core.file_core();
    let trash = store.db.write(|conn| {
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (60, 1, 'Trash', 'trash')",
            [],
        )?;
        Ok(())
    });
    setup._runtime.block_on(trash).unwrap();
    let html = page();
    for (uid, html) in [(5, None), (7, Some(html.as_str()))] {
        for trashed in [false, true] {
            let uid = uid + i64::from(trashed);
            let mut draft = plain_draft(0, "Hello Ben", html);
            draft.draft_id = None;
            let saved =
                store.save_incomplete_draft(draft, UnfinishedRecipients::default(), Vec::new());
            let id = setup._runtime.block_on(saved).unwrap();
            // As the server lists it, with nothing saved here.
            let listed = store.db.write(move |conn| {
                conn.execute(
                    "UPDATE messages SET uid = ?2, size = 100 WHERE id = ?1",
                    [id, uid],
                )?;
                conn.execute("DELETE FROM drafts_meta WHERE message_id = ?1", [id])?;
                conn.execute("DELETE FROM pending_actions WHERE message_id = ?1", [id])?;
                if trashed {
                    conn.execute("UPDATE messages SET folder_id = 60 WHERE id = ?1", [id])?;
                }
                Ok(())
            });
            setup._runtime.block_on(listed).unwrap();

            let (draft, _hold) = setup._runtime.block_on(core.draft_to_edit(id)).unwrap();
            setup.composers.show_draft(&setup.app, draft);
            let session = setup.composers.in_app().unwrap();
            let body = session.host().unwrap().ui().get_body();
            session.save(1, "ben@example.test", "", "", "Notes", &body, false);
            assert!(session.disposed.get());

            let now = store.db.read(move |conn| {
                Ok(conn.query_row::<(String, bool, bool), _, _>(
                    "SELECT f.role, EXISTS (SELECT 1 FROM drafts_meta WHERE message_id = m.id),
                            EXISTS (SELECT 1 FROM pending_actions
                                    WHERE message_id = m.id AND kind = 'move')
                     FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            });
            let (role, written, moves) = setup._runtime.block_on(now).unwrap();
            let case = format!("with HTML {}, in Trash {trashed}", html.is_some());
            assert_eq!(role, "drafts", "{case}");
            assert_eq!((written, moves), (trashed, trashed), "{case}");
        }
    }
}

/// Another subject is a change too, and the text goes on with the HTML it had.
#[test]
fn a_draft_kept_while_it_is_written_has_its_own_html() {
    let (setup, core) = setup_with_core();
    let html = page();
    let session = opened(&setup, 7, "Hello Ben", &html);
    session
        .host()
        .unwrap()
        .ui()
        .set_subject("Other notes".into());
    pause(&session);
    assert_eq!(kept(&setup, &core), 1);
    let with_subject = saved(&session, false).body_html.unwrap();
    assert!(with_subject.contains("class=\"note\""), "{with_subject}");
}

#[test]
fn a_new_message_from_a_paste_or_a_copy_has_no_picture_of_the_web() {
    let mut document = crate::rich_compose::RichComposeDocument::default();
    let html = format!("<p>See <img src=\"{PICTURE}\" width=\"90\" height=\"30\"> this</p>");
    document.load_foreign_html(&html).unwrap();
    assert_eq!(document.images().count(), 0);
    let mut document = crate::rich_compose::RichComposeDocument::default();
    document
        .paste_html(&html, crate::rich_compose::PastedLayout::Merge)
        .unwrap();
    assert_eq!(document.images().count(), 0);
}

/// Its text can be moved about and translated, and its pictures on the web come along. In
/// another message the rest goes in without them.
#[test]
fn a_draft_keeps_its_pictures_of_the_web_when_its_text_is_cut_and_translated() {
    let setup = setup();
    let html = format!(
        "<p>See <b>this</b> <img src=\"{PICTURE}\" width=\"90\" height=\"30\"></p>\
         <table><tr><td>One</td><td><img src=\"{PICTURE}?2\"></td></tr></table>"
    );
    let session = opened(&setup, 7, "See this", &html);
    let host = session.host().unwrap();
    let text = session.document.borrow().text().to_owned();
    let end = text.len() as i32;
    let (copied, _) = {
        let mut document = session.document.borrow_mut();
        document.update_selection(0, end);
        document.selection_html().unwrap()
    };
    let written = || session.document.borrow().body_html().unwrap();
    let before = written();
    assert!(before.contains(PICTURE) && before.contains(&format!("{PICTURE}?2")));

    // Cut and pasted.
    session.edit(|document| document.insert_text(""));
    assert_eq!(session.document.borrow().text(), "");
    assert!(session.paste_html(&host, &copied));
    assert_eq!(written(), before);

    // Translated.
    let translation = crate::rich_compose::without_copied_mark(&copied).replace("this", "das");
    let revision = session.document.borrow().revision();
    let end = session.document.borrow().text().len();
    let task = setup._runtime.spawn(std::future::pending::<()>());
    session.translation.replace(Some(task.abort_handle()));
    session.translated(task.id(), revision, 0..end, false, Ok(Ok(translation)));
    assert_eq!(written(), before.replace("this", "das"));

    let mut other = crate::rich_compose::RichComposeDocument::default();
    other
        .paste_html(&copied, crate::rich_compose::PastedLayout::Merge)
        .unwrap();
    let html = other.body_html().unwrap();
    assert!(!html.contains(PICTURE), "{html}");
    assert!(html.contains("<strong>this</strong>"), "{html}");
    assert!(html.contains("<td>One</td>"), "{html}");
}
