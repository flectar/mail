//! A reply written in the reader, in a field under the message it answers. It
//! is a composer's message as any other from its first letter: kept while it's
//! written, saved to Drafts once the message is left, and checked before it's
//! sent. Its composer's window only isn't shown until the user goes on there,
//! or something keeps the reply from going out.

use super::*;

/// What the composer does with the reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReplyStep {
    Send,
    AskWhen,
}

/// A reply while it's written under the message it answers.
#[cfg_attr(not(desktop), allow(dead_code))]
pub(super) struct UnderMessage {
    /// The message it answers, by its number in the core.
    answers: i64,
    /// The reader it was last written in, which says where its composer opens.
    reader: ReaderKey,
    /// What the field holds, and how long that is in the composer's text.
    text: String,
    length: usize,
}

/// The reply to a message that a composer has open.
pub(crate) enum OpenReply {
    /// It is written under the message.
    Under {
        text: String,
        all: bool,
        sending: bool,
    },
    /// A composer shows it, with this text.
    Composer(String),
}

/// The message `reader` shows, by its number in the core, once it's known.
pub(crate) fn answered_by(reader: ReaderKey) -> Option<i64> {
    with_composers(|composers| {
        let (row, shown) = composers.shown_message(reader);
        shown.or(row?.message_id)
    })
    .flatten()
}

/// Whether a reply from `reader` is written in a window of its own.
pub(crate) fn writes_in_window(reader: ReaderKey) -> bool {
    with_composers(|composers| composers.answers_in_window(reader)).unwrap_or_default()
}

/// The reply to `message` that is open.
pub(crate) fn open_reply(message: i64) -> Option<OpenReply> {
    with_composers(|composers| {
        let session = composers.reply_to(message)?;
        let host = session.host()?;
        let ui = host.ui();
        Some(match session.under.borrow().as_ref() {
            Some(under) => OpenReply::Under {
                text: under.text.clone(),
                all: session.intent.borrow().mode == "reply_all",
                sending: ui.get_sending(),
            },
            None => OpenReply::Composer(ui.get_body().into()),
        })
    })
    .flatten()
}

/// `text` is written under the message `reader` shows, to all when `all`.
/// False when no composer could take it; a notice says why.
pub(crate) fn write(reader: ReaderKey, text: &str, all: bool) -> bool {
    with_composers(|composers| {
        let app = composers.app.upgrade()?;
        let message = answered_by(reader)?;
        let session = match composers.under(message) {
            Some(session) => session,
            None if text.is_empty() => return Some(()),
            None => {
                let action = if all { "reply_all" } else { "reply" };
                composers.open_from_message(&app, reader, action, true)?
            }
        };
        session.write_under(reader, text);
        Some(())
    })
    .flatten()
    .is_some()
}

/// The reply written under the message `reader` shows goes to its sender, or
/// to all.
pub(crate) fn answer_all(reader: ReaderKey, all: bool) {
    with_composers(|composers| {
        if let Some(session) = answered_by(reader).and_then(|message| composers.under(message)) {
            session.answer_all(reader, all);
        }
    });
}

/// Sends the reply written under the message `reader` shows, once its account's
/// settings are here, or asks in the composer when to.
pub(crate) fn answer(reader: ReaderKey, step: ReplyStep) {
    with_composers(|composers| {
        if let Some(session) = answered_by(reader).and_then(|message| composers.under(message)) {
            session.reply_step.set(Some(step));
            // Loading them goes on with it otherwise.
            if session
                .host()
                .is_some_and(|host| host.preferences().get_composer_preferences_ready())
            {
                session.take_reply_step();
            }
        }
    });
}

/// Goes on with the reply to `message` in a composer, with the selection the
/// field had: the open one, or else the saved draft `draft`.
pub(crate) fn go_on(reader: ReaderKey, message: i64, draft: Option<i64>, selection: (i32, i32)) {
    with_composers(|composers| {
        if let Some(session) = composers.reply_to(message) {
            session.show_whole(Some(selection));
            session.bring_forward();
            return;
        }
        let (Some(app), Some(core), Some(draft)) =
            (composers.app.upgrade(), composers.core(), draft)
        else {
            return;
        };
        match composers.runtime.block_on(core.draft_row(draft)) {
            Ok(Some(row)) => composers.open_draft(&app, &core, &row, reader),
            // It was deleted, or sent, meanwhile.
            Ok(None) => {}
            Err(error) => {
                crate::undo::tell(&app, UiMessage::detail("Could not open draft: {}", error));
            }
        }
    });
}

/// No reader shows a message any more that a reply was written under, or none
/// has the field: as when a composer closes, what was written is in Drafts.
pub(crate) fn leave(left: impl Fn(i64) -> bool) {
    with_composers(|composers| {
        let sessions = composers.sessions.borrow().clone();
        for session in sessions {
            let answers = session.under.borrow().as_ref().map(|under| under.answers);
            if answers.is_some_and(&left) && !session.disposed.get() {
                session.leave_under();
            }
        }
    });
}

impl Composers {
    fn answers_in_window(&self, reader: ReaderKey) -> bool {
        reader != ReaderKey::Main
            || self
                .app
                .upgrade()
                .is_some_and(|app| self.writes_in_windows(&app))
    }

    /// The composer open with a reply to `message`: the one written under it
    /// first.
    fn reply_to(&self, message: i64) -> Option<Rc<ComposeSession>> {
        self.under(message).or_else(|| {
            let sessions = self.sessions.borrow();
            let answers = |session: &&Rc<ComposeSession>| {
                let intent = session.intent.borrow();
                !session.disposed.get()
                    && intent.in_reply_to_message_id == Some(message)
                    && matches!(intent.mode.as_str(), "reply" | "reply_all")
            };
            sessions.iter().find(answers).cloned()
        })
    }

    fn under(&self, message: i64) -> Option<Rc<ComposeSession>> {
        let sessions = self.sessions.borrow();
        let is_under = |session: &&Rc<ComposeSession>| {
            let under = session.under.borrow();
            !session.disposed.get() && under.as_ref().is_some_and(|under| under.answers == message)
        };
        sessions.iter().find(is_under).cloned()
    }

    /// The reply written under the message `reader` shows, which goes on in a
    /// composer as a reply to its sender or to all.
    pub(super) fn goes_on(&self, reader: ReaderKey, all: bool) -> Option<Rc<ComposeSession>> {
        let session = self.under(answered_by(reader)?)?;
        if session.send_action.get().is_some() {
            return None;
        }
        session.answer_all(reader, all);
        session.show_whole(None);
        Some(session)
    }

    /// A new composer for a reply to `message` written under it in `reader`.
    /// Its window is a message's own, and stays hidden.
    pub(super) fn start_under(
        self: &Rc<Self>,
        app: &AppWindow,
        reader: ReaderKey,
        message: i64,
    ) -> Option<Rc<ComposeSession>> {
        let host = new_window(app)?;
        // Out of sight, it lays nothing out.
        #[cfg(desktop)]
        if let Host::Window(window) = &host {
            window.set_render_suspended(true);
        }
        let session = self.start_session(app, host)?;
        *session.under.borrow_mut() = Some(UnderMessage {
            answers: message,
            reader,
            text: String::new(),
            length: 0,
        });
        Some(session)
    }
}

impl ComposeSession {
    /// Whether the message is written under the one it answers, and its own
    /// window isn't shown.
    pub(super) fn is_under_message(&self) -> bool {
        self.under.borrow().is_some()
    }

    /// Puts what the field holds in the place of what it held before.
    fn write_under(self: &Rc<Self>, reader: ReaderKey, text: &str) {
        let Some(host) = self.host() else {
            return;
        };
        if self.send_action.get().is_some() {
            return;
        }
        {
            let mut under = self.under.borrow_mut();
            let Some(under) = under.as_mut() else {
                return;
            };
            under.reader = reader;
            if under.text == text {
                return;
            }
            let mut document = self.document.borrow_mut();
            let start = self.own_text_at.get();
            let end = start + under.length;
            let others = document.text().len() - under.length;
            if text.is_empty() {
                document.replace_unformatted(start..end, "", start);
            } else {
                document.update_selection(offset(start), offset(end));
                document.insert_text(text);
            }
            // The field undoes its own edits.
            document.forget_history();
            host.ui().set_body(document.text().into());
            under.length = document.text().len() - others;
            text.clone_into(&mut under.text);
        }
        self.message_changed();
    }

    /// The reply goes to the message's sender, or to all, with the copies the
    /// account adds.
    fn answer_all(&self, reader: ReaderKey, all: bool) {
        let action = if all { "reply_all" } else { "reply" };
        if self.intent.borrow().mode == action || self.send_action.get().is_some() {
            return;
        }
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let Some((app, core)) = composers.app.upgrade().zip(composers.core()) else {
            return;
        };
        let (Some(row), shown) = composers.shown_message(reader) else {
            return;
        };
        let prepared = composers
            .runtime
            .block_on(core.load_compose_source(&row, shown))
            .and_then(|source| {
                prepare_message_compose(&source, action, "", |message| {
                    translated(&app, &message).into()
                })
            });
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                crate::undo::tell(
                    &app,
                    UiMessage::detail("Could not open composer: {}", error),
                );
                return;
            }
        };
        let ui = host.ui();
        let added = self.added_copies.take();
        let (_, bcc) = automatic_copies::without_added("", &ui.get_bcc(), &added);
        if let Some(opened) = self.opened_draft.borrow_mut().as_mut() {
            prepared.to.trim().clone_into(&mut opened.to);
            prepared.cc.trim().clone_into(&mut opened.cc);
        }
        ui.set_to(prepared.to.into());
        ui.set_cc(prepared.cc.into());
        ui.set_bcc(bcc.into());
        ui.set_mode(action.into());
        action.clone_into(&mut self.intent.borrow_mut().mode);
        let preferences = host.preferences();
        if preferences.get_composer_preferences_ready() {
            self.apply_copies(&preferences.get_composer_sender_email());
        }
        if let Some(session) = self.this.upgrade() {
            session.message_changed();
        }
    }

    /// The reply goes on where messages are written, with `selection` of the
    /// field's text or the caret after it. Beside a message being written, that
    /// is a window of its own.
    #[cfg(desktop)]
    pub(super) fn show_whole(self: &Rc<Self>, selection: Option<(i32, i32)>) {
        let (Some(composers), Some(host @ HostRef::Window(_))) = (self.composers(), self.host())
        else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        let Some(under) = self.under.take() else {
            return;
        };
        {
            let start = offset(self.own_text_at.get());
            let length = offset(under.length);
            let (anchor, cursor) = selection.unwrap_or((length, length));
            self.document.borrow_mut().update_selection(
                start + anchor.clamp(0, length),
                start + cursor.clamp(0, length),
            );
        }
        let in_app = composers.in_app();
        let in_window = composers.answers_in_window(under.reader)
            || in_app.as_ref().is_some_and(|open| !open.is_blank());
        if in_window {
            if let HostRef::Window(window) = &host {
                window.set_render_suspended(false);
            }
            self.show_window();
            self.expect_window(&app);
            open_composer(&host.ui());
            self.apply_document(&host);
        } else {
            if let Some(blank) = in_app {
                blank.dispose();
            }
            self.move_to_main(&app, &host);
            app.global::<ComposerUi>()
                .set_can_pop_out(composers.pop_out);
        }
        crate::quick_reply::replies_changed();
    }

    /// Phones have no field under the message.
    #[cfg(not(desktop))]
    pub(super) fn show_whole(self: &Rc<Self>, _selection: Option<(i32, i32)>) {}

    /// The message it answers is left: the reply goes to Drafts, and with
    /// nothing written it leaves nothing behind.
    fn leave_under(self: &Rc<Self>) {
        // One being sent closes once it's gone.
        if self.send_action.get().is_some() || self.reply_step.get().is_some() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        if !self.should_save_on_quit(&host.ui(), &host.ui().get_body()) {
            self.dispose();
            return;
        }
        self.save_to_drafts();
        if !self.disposed.get() {
            // Its composer says why it couldn't be saved.
            self.show_whole(None);
        }
    }

    /// Goes on with a reply from the reader, after its account's settings
    /// came or failed to.
    pub(super) fn take_reply_step(self: &Rc<Self>) {
        let Some(step) = self.reply_step.take() else {
            return;
        };
        let Some(host) = self.host() else {
            return;
        };
        let ready = host.preferences().get_composer_preferences_ready();
        if ready && step == ReplyStep::Send {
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
            crate::quick_reply::replies_changed();
        }
        // The composer shows what keeps the reply from going out, or asks when to.
        if !self.disposed.get() && self.send_action.get().is_none() {
            self.show_whole(None);
            if ready && step == ReplyStep::AskWhen {
                self.ask_time(TimeFor::Send);
            }
        }
    }
}

fn offset(at: usize) -> i32 {
    i32::try_from(at).unwrap_or(i32::MAX)
}
