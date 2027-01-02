//! Finds the signature a saved draft, or a message edited as new, has in its text, so that the
//! signature menu shows it and another choice replaces it (#1376).
//!
//! Nothing marks it in the mail, as the draft may come from another device or have been written
//! long ago. The composer looks for the blocks it would put in for the account's signatures
//! instead. Text that only resembles one of them is the user's own, and stays.

use super::*;
use flectar_mail_core::signatures::insertion_point;

/// What is known of the signature a message opened with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SignatureSearch {
    /// Nobody looked yet: the account's signatures aren't here.
    #[default]
    Due,
    /// It has none of the account's signatures, though it may have an edited one.
    Unknown,
    /// It is found, or the user chose to have none.
    Done,
}

impl ComposeSession {
    /// Leaves the signature a message opened with as it is, once the account's signatures are
    /// here, and has the menu show it. False when it is known and the message has moved to
    /// another account since, whose own takes its place.
    pub(super) fn keeps_opened_signature(&self) -> bool {
        if self.signature_search.get() != SignatureSearch::Due {
            if self.signature.borrow().is_some() {
                return false;
            }
            self.show_signature(0);
            return true;
        }
        let placed = self.reopened_at.take();
        let found = {
            let document = self.document.borrow();
            let text = document.text();
            // Above the original, or at the end. The original can end with the same one.
            [insertion_point(text), text.len()]
                .into_iter()
                .find_map(|end| Some((end, self.signature_at(&document, end)?)))
        };
        let found = found.map(|(end, (index, range, block))| {
            // A reply goes on above its signature, unless the cursor has moved meanwhile.
            self.take_field_selection();
            let selection = self.document.borrow().selection();
            if placed == Some(end) && (selection.start, selection.end) == (offset(end), offset(end))
            {
                let start = offset(range.start);
                self.edit_outside_field(|document| document.update_selection(start, start));
            }
            (index, block)
        });
        self.signature_search.set(if found.is_some() {
            SignatureSearch::Done
        } else {
            SignatureSearch::Unknown
        });
        // An agent's draft starts with the default one, as a new message does.
        if self.agent_draft.take() && found.is_none() {
            return false;
        }
        let (index, block) = found.map_or((0, None), |(index, block)| (index + 1, Some(block)));
        *self.signature.borrow_mut() = block;
        self.show_signature(index);
        true
    }

    /// Which of the account's signatures the text before `end` ends with, and its block there:
    /// the longest that fits, as one can end with another.
    fn signature_at(
        &self,
        document: &RichComposeDocument,
        end: usize,
    ) -> Option<(usize, std::ops::Range<usize>, String)> {
        let (index, range) = self
            .signatures
            .borrow()
            .iter()
            .enumerate()
            .filter_map(|(index, signature)| {
                Some((index, document.signature_before(end, &signature.html)?))
            })
            .min_by_key(|(_, range)| range.start)?;
        let text = document.text();
        let block = &text[range.clone()];
        // A name typed at the end reads as one, too. Where the account puts the line above its
        // signatures, one without it was typed, and so was one that is the whole message.
        let line = crate::rich_compose::has_separator_line(block);
        let wants_line =
            self.signature_separator.get() && !self.original_follows(&text[range.start..]);
        if !line && (wants_line || text.trim() == block.trim()) {
            return None;
        }
        (account_mail_preferences::managed_signature(text, block) == Some(range.start))
            .then(|| (index, range.clone(), block.to_owned()))
    }

    fn show_signature(&self, index: usize) {
        if let Some(host) = self.host() {
            host.preferences()
                .set_composer_signature_index(i32::try_from(index).unwrap_or(0));
        }
    }

    /// Whether choosing signature `index` would put it beside one the message opened with and
    /// nobody knows, as after an edit. "No signature" makes that one the user's text.
    pub(super) fn has_edited_signature(&self, index: i32) -> bool {
        if index == 0 {
            self.signature_search.set(SignatureSearch::Done);
        }
        self.signature_search.get() == SignatureSearch::Unknown
            && self.signature.borrow().is_none()
            && has_signature_line(self.document.borrow().text())
    }
}

fn offset(at: usize) -> i32 {
    i32::try_from(at).unwrap_or(i32::MAX)
}

/// Whether a line of the message's own in `text` is the `-- ` that stands above a signature
/// (RFC 3676 section 4.3). Quoted lines start with their quote marks, and what a forwarded
/// message says isn't the user's.
fn has_signature_line(text: &str) -> bool {
    let (own, original) = text.split_at(insertion_point(text));
    let own = if original.trim_start().starts_with("---------- ") {
        own
    } else {
        text
    };
    crate::rich_compose::has_separator_line(own)
}

#[cfg(all(test, desktop))]
mod tests {
    use super::super::kept_drafts_tests::{a_sent_message, drafts, setup_with_core};
    use super::super::tests::{Setup, config, identities, signature};
    use super::*;
    use base64::Engine;
    use flectar_mail_core::models::SignatureDefaults;

    const PLAIN: i32 = 1;
    const LINKED: i32 = 2;
    const LAYOUT: i32 = 3;
    const LONGER: i32 = 4;

    fn picture() -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(4, 4)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    /// The account's preferences are here, with its signatures above, `line` saying whether
    /// they go under a `-- ` line. Account 2 has one of its own that it starts with.
    fn preferences_arrive(session: &ComposeSession, account_id: i32, line: bool) {
        let logo = base64::engine::general_purpose::STANDARD.encode(picture());
        let layout = format!(
            "<table><tr><td><img src=\"data:image/png;base64,{logo}\" alt=\"Logo\"></td>\
             <td><a href=\"https://example.org\">Pat Lee</a><br>Support</td></tr></table>"
        );
        let mut signature_list: Vec<Signature> = [
            "<div>Alex</div>",
            "<div>Alex <b>Rivera</b><br><a href=\"https://example.org/alex\">My page</a></div>",
            layout.as_str(),
            // It ends as the first one does.
            "<div>Sam</div><div><br></div><div>Alex</div>",
        ]
        .map(signature)
        .into();
        signature_list.push(Signature {
            id: "home".into(),
            account_id: 2,
            name: "Home".into(),
            html: "<div>Sasha</div>".into(),
        });
        let home = SignatureDefaults {
            new_id: Some("home".into()),
            ..Default::default()
        };
        let settings = Settings {
            signature_list,
            signature_defaults: [("2".to_owned(), home)].into(),
            ..Default::default()
        };
        let mut accounts = vec![
            config(1, "me@example.test"),
            config(2, "sasha@example.test"),
        ];
        for account in &mut accounts {
            account.settings.signature_separator = line;
        }
        let senders = identities(
            i64::from(account_id),
            ["me@example.test", "team@example.test"],
        );
        session.apply_preferences(account_id, Ok((settings, accounts, senders)));
    }

    fn new_message(setup: &Setup, line: bool, text: &str) -> Rc<ComposeSession> {
        slint::platform::update_timers_and_animations();
        setup.app.invoke_open_compose("ben@example.test".into());
        let session = setup.composers.in_app().unwrap();
        preferences_arrive(&session, 1, line);
        session.edit(|document| document.insert_text(text));
        session
    }

    /// Opens the draft saved last, before the account's preferences are here.
    fn open_draft(setup: &Setup, core: &CoreMailSource) -> Rc<ComposeSession> {
        slint::platform::update_timers_and_animations();
        let saved = drafts(setup, core);
        let (draft, _hold) = setup
            ._runtime
            .block_on(core.draft_to_edit(*saved.last().unwrap()))
            .unwrap();
        setup.composers.show_draft(&setup.app, draft);
        setup.composers.in_app().unwrap()
    }

    fn reopened(
        setup: &Setup,
        core: &CoreMailSource,
        session: Rc<ComposeSession>,
        line: bool,
    ) -> Rc<ComposeSession> {
        session.save_to_drafts();
        assert!(session.disposed.get());
        let session = open_draft(setup, core);
        preferences_arrive(&session, 1, line);
        session
    }

    fn shown(session: &ComposeSession) -> i32 {
        let host = session.host().unwrap();
        host.preferences().get_composer_signature_index()
    }

    fn text(session: &ComposeSession) -> String {
        session.document.borrow().text().to_owned()
    }

    fn notice(session: &ComposeSession) -> String {
        session.host().unwrap().ui().get_message().key.to_string()
    }

    /// A draft opens with the menu on the signature it has, and another one takes its place,
    /// however the message is formatted and whatever is below it.
    #[test]
    fn a_draft_shows_the_signature_it_has_and_another_takes_its_place() {
        let (setup, core) = setup_with_core();
        for line in [true, false] {
            for plain in [false, true] {
                for answers in [false, true] {
                    for index in [PLAIN, LINKED, LAYOUT, LONGER] {
                        let case = format!("{index}, line {line}, plain {plain}, {answers}");
                        let session = new_message(&setup, line, "Hi");
                        let ui = session.host().unwrap();
                        let ui = ui.ui();
                        if answers {
                            session.set_quote(
                                &ui,
                                Some(ComposeQuote::reply("Ben wrote:", "Hello", None)),
                            );
                        }
                        session.choose_signature(index);
                        session.set_plain_text(plain);
                        let written = text(&session);
                        let session = reopened(&setup, &core, session, line);
                        assert_eq!(session.plain_text.get(), plain, "{case}");
                        assert_eq!(shown(&session), index, "{case}");
                        assert!(text(&session).starts_with(&written), "{case}");

                        // Above the original, which a plain draft has in its text.
                        let own = || {
                            let text = text(&session);
                            text[..insertion_point(&text)].trim_end().to_owned()
                        };
                        session.choose_signature(PLAIN);
                        let expected = if line && !answers {
                            "Hi\n\n-- \nAlex"
                        } else {
                            "Hi\n\nAlex"
                        };
                        assert_eq!(own(), expected, "{case}");
                        assert_eq!(shown(&session), PLAIN, "{case}");
                        session.choose_signature(0);
                        assert_eq!(own(), "Hi", "{case}");
                        session.close();
                    }
                }
            }
        }
    }

    /// One the user edited is theirs. Under its line it is known for a signature, and nothing
    /// goes in beside it unasked.
    #[test]
    fn an_edited_signature_is_never_replaced() {
        let (setup, core) = setup_with_core();
        let session = new_message(&setup, true, "Hi");
        session.choose_signature(PLAIN);
        let edited = "Hi\n\n-- \nAlex, on Mondays";
        session.edit(|document| document.load(edited, 0, 0));
        let session = reopened(&setup, &core, session, true);
        assert_eq!(shown(&session), 0);
        session.choose_signature(LONGER);
        assert_eq!(text(&session), edited);
        assert_eq!(shown(&session), 0);
        assert!(notice(&session).starts_with("Your edited signature was preserved."));
        session.choose_signature(0);
        assert_eq!(text(&session), edited);
        session.choose_signature(PLAIN);
        assert_eq!(text(&session), format!("{edited}\n\n-- \nAlex"));
        assert_eq!(shown(&session), PLAIN);
        session.close();

        // Without the line it is text like any other.
        let edited = "Hi\n\nAlex, on Mondays";
        let session = new_message(&setup, false, edited);
        let session = reopened(&setup, &core, session, false);
        assert_eq!(shown(&session), 0);
        session.choose_signature(PLAIN);
        assert_eq!(text(&session), format!("{edited}\n\nAlex"));
        session.close();

        // So is a name at the end of a sentence, or right below one, and one typed where the
        // account's signatures have their line.
        for written in [
            "Hi\n\nAlex",
            "Alex",
            "Hi Alex",
            "Hi\nAlex",
            "Hi\n\nMy page",
            "Hi\n\nAlex Rivera\nMy page",
        ] {
            let session = new_message(&setup, true, written);
            let session = reopened(&setup, &core, session, true);
            assert_eq!(shown(&session), 0, "{written}");
            session.choose_signature(LONGER);
            assert!(text(&session).starts_with(written), "{written}");
            session.close();
        }
        let session = new_message(&setup, false, "Alex");
        let session = reopened(&setup, &core, session, false);
        assert_eq!(shown(&session), 0);
        session.close();
    }

    /// Mail quoted in the text can end with the same signature, which isn't the message's.
    #[test]
    fn a_signature_in_the_original_stays() {
        let (setup, core) = setup_with_core();
        let forwarded = "\n\n---------- Forwarded message ----------\nFrom: Ben\n\nHello\n\nAlex";
        let quoted = "\n\nBen wrote:\n│ Hello\n│ \n│ Alex";
        for original in [forwarded, quoted] {
            let written = format!("Hi\n\nAlex{original}");
            let session = new_message(&setup, true, &written);
            let session = reopened(&setup, &core, session, true);
            assert_eq!(text(&session), written);
            assert_eq!(shown(&session), PLAIN);
            session.choose_signature(LONGER);
            assert_eq!(text(&session), format!("Hi\n\nSam\n\nAlex{original}"));
            session.choose_signature(0);
            assert_eq!(text(&session), format!("Hi{original}"));
            session.close();
        }
        let session = new_message(&setup, true, &format!("Hi{quoted}"));
        let session = reopened(&setup, &core, session, true);
        assert_eq!(shown(&session), 0);
    }

    /// Another device's draft names its pictures by Content-ID. The signature is known with
    /// its picture back in it, and also where the picture couldn't be had.
    #[test]
    fn a_layout_is_known_by_its_content_id_picture_too() {
        let (setup, core) = setup_with_core();
        let file = setup._dir.path().join("logo.png");
        std::fs::write(&file, picture()).unwrap();
        for has_picture in [true, false] {
            let session = new_message(&setup, true, "Hi");
            session.choose_signature(LAYOUT);
            session.save_to_drafts();
            let draft_id = *drafts(&setup, &core).last().unwrap();
            let path = file.to_string_lossy().into_owned();
            setup
                ._runtime
                .block_on(core.file_core().db.write(move |conn| {
                    let html: String = conn.query_row(
                        "SELECT html_body FROM message_bodies WHERE message_id = ?1",
                        [draft_id],
                        |row| row.get(0),
                    )?;
                    let start = html.find("data:image/png").unwrap();
                    let end = start + html[start..].find('"').unwrap();
                    let html = format!("{}cid:logo@example.test{}", &html[..start], &html[end..]);
                    conn.execute(
                        "UPDATE message_bodies SET html_body = ?2 WHERE message_id = ?1",
                        (draft_id, html),
                    )?;
                    if has_picture {
                        conn.execute(
                            "INSERT INTO attachments (message_id, part_id, filename, mime_type,
                                                      content_id, is_inline, size, file_path)
                             SELECT ?1, '2', 'logo.png', 'image/png', 'logo@example.test', 1,
                                    ?2, ?3",
                            (draft_id, picture().len() as i64, path),
                        )?;
                    }
                    Ok(())
                }))
                .unwrap();
            let session = open_draft(&setup, &core);
            preferences_arrive(&session, 1, true);
            assert_eq!(shown(&session), LAYOUT, "{has_picture}");
            assert_eq!(session.document.borrow().layouts().count(), 1);
            let block = session.document.borrow().layouts().next().unwrap().clone();
            let (_, styles) = block
                .styled_text(&crate::rich_compose::CharacterStyle::default())
                .unwrap();
            let pictures = styles.iter().filter(|run| run.style.image().is_some());
            assert_eq!(pictures.count(), usize::from(has_picture));
            session.choose_signature(PLAIN);
            // Below a table there is always a line to write on.
            assert_eq!(text(&session).trim_end(), "Hi\n\n-- \nAlex");
            session.close();
        }
    }

    /// Sent mail opened to edit as new, and a send taken back, read as mail goes out.
    #[test]
    fn sent_mail_edited_as_new_shows_its_signature() {
        let (setup, core) = setup_with_core();
        for index in [LINKED, LAYOUT] {
            let session = new_message(&setup, true, "Hi");
            session.choose_signature(index);
            let (body, html) = session.saved_parts(&text(&session), true);
            session.close();
            slint::platform::update_timers_and_animations();
            if index == LINKED {
                a_sent_message(&setup, &core);
            }
            setup
                ._runtime
                .block_on(core.file_core().db.write(move |conn| {
                    conn.execute(
                        "UPDATE message_bodies SET text_body = ?1, html_body = ?2
                         WHERE message_id = 50",
                        (body, html),
                    )?;
                    Ok(())
                }))
                .unwrap();
            let session = setup
                .composers
                .open_from_message(&setup.app, ReaderKey::Main, "edit_as_new", None)
                .unwrap();
            preferences_arrive(&session, 1, true);
            assert_eq!(shown(&session), index);
            session.choose_signature(PLAIN);
            assert_eq!(text(&session), "Hi\n\n-- \nAlex");
            session.close();
        }
    }

    /// Sent from another account, a draft takes that account's signature in place of the one
    /// it has. Without one that is known, nothing goes in.
    #[test]
    fn a_draft_changes_signatures_with_its_account() {
        let (setup, core) = setup_with_core();
        for (index, written, expected) in [
            (LINKED, "Hi", "Hi\n\n-- \nSasha"),
            (0, "Hi", "Hi"),
            (0, "Hi\n\n-- \nAlexa", "Hi\n\n-- \nAlexa"),
        ] {
            let session = new_message(&setup, true, written);
            session.choose_signature(index);
            let session = reopened(&setup, &core, session, true);
            assert_eq!(shown(&session), index);
            session.host().unwrap().ui().set_account_id(2);
            preferences_arrive(&session, 2, true);
            assert_eq!(text(&session), expected);
            assert_eq!(shown(&session), i32::from(index != 0));
            session.close();
        }
    }
}
