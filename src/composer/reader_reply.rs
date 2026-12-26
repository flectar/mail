//! A reply written in the reader, under the message it answers. It goes into
//! a composer as any other, which sends it once it has the sending account's
//! settings, and shows whatever keeps it from going out.

use super::*;

/// What the composer does with the reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyStep {
    Send,
    AskWhen,
}

/// Answers the message `reader` shows with `text`. False when no composer
/// could take it; the main window says why.
pub(crate) fn answer(reader: ReaderKey, text: &str, step: ReplyStep) -> bool {
    let session = with_composers(|composers| {
        let app = composers.app.upgrade()?;
        composers.compose_from(&app, reader, "reply", Some(text))
    });
    let Some(session) = session.flatten() else {
        return false;
    };
    session.reply_step.set(Some(step));
    true
}

impl ComposeSession {
    /// Goes on with a reply from the reader, after its account's settings
    /// came or failed to.
    pub(super) fn take_reply_step(self: &Rc<Self>) {
        let Some(step) = self.reply_step.take() else {
            return;
        };
        let Some(host) = self.host() else {
            return;
        };
        if !host.preferences().get_composer_preferences_ready() {
            return;
        }
        match step {
            ReplyStep::Send => {
                let ui = host.ui();
                self.save(
                    ui.get_account_id(),
                    &ui.get_to(),
                    &ui.get_cc(),
                    &ui.get_bcc(),
                    &ui.get_subject(),
                    &ui.get_body(),
                    true,
                );
            }
            ReplyStep::AskWhen => self.ask_time(TimeFor::Send),
        }
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use super::super::kept_drafts_tests::setup_with_core;
    use super::*;

    #[test]
    fn a_reply_from_the_reader_waits_for_its_account_and_is_checked_as_any_other() {
        let (setup, core) = setup_with_core();
        setup
            ._runtime
            .block_on(core.file_core().db.write(|conn| {
                conn.execute(
                    "INSERT INTO folders (id,account_id,path,role) VALUES (1,1,'INBOX','inbox')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count)
                     VALUES (1,1,'poster',1,1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                     VALUES (1,1,1,1,1,'Poster','anna@example.test',1,1,'cached')",
                    [],
                )?;
                Ok(())
            }))
            .unwrap();
        when_picker::register(&setup.app, &setup.composers.state, &setup.composers.runtime);
        let fixture = serde_json::json!({
            "id": 1, "account": "me@example.test", "folder": "INBOX", "sender": "Anna",
            "address": "anna@example.test", "initials": "A", "subject": "Poster", "preview": "",
            "label_summary": "", "unread": false, "starred": false, "has_attachments": false,
        });
        let mut row = MailMessage::from_fixture(serde_json::from_value(fixture).unwrap());
        row.thread_id = Some(1);
        {
            let mut state = setup.composers.state.borrow_mut();
            state.selected_id = Some(row.id);
            state.messages = vec![row];
        }

        assert!(answer(
            ReaderKey::Main,
            "The poster is attached.",
            ReplyStep::Send
        ));
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        assert_eq!(ui.get_to(), "anna@example.test");
        assert!(ui.get_body().starts_with("The poster is attached."));
        assert_eq!(session.reply_step.get(), Some(ReplyStep::Send));

        // The account's settings are here, and the file it mentions isn't.
        host.preferences().set_composer_preferences_ready(true);
        session.take_reply_step();
        assert!(ui.get_send_check_open());
        assert_eq!(ui.get_send_check(), "attachment");
        assert!(ui.get_open() && !ui.get_sending());
        assert_eq!(session.reply_step.get(), None);
        ui.set_send_check_open(false);

        // Without the settings the reply stays in the composer.
        session.reply_step.set(Some(ReplyStep::AskWhen));
        host.preferences().set_composer_preferences_ready(false);
        session.take_reply_step();
        let picker = setup.app.global::<WhenUi>();
        assert!(!picker.get_open());

        session.reply_step.set(Some(ReplyStep::AskWhen));
        host.preferences().set_composer_preferences_ready(true);
        session.take_reply_step();
        assert!(picker.get_open());
        assert_eq!(picker.get_purpose(), "send");
    }
}
