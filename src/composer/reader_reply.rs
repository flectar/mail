//! A reply written in the reader, in a field under the message it answers. It
//! is a composer's message as any other from its first letter: kept while it's
//! written, saved to Drafts once the message is left, and checked before it's
//! sent. Its composer's window only isn't shown until the user goes on there,
//! or something keeps the reply from going out.

use super::*;
use crate::mail::StoredSource;
use flectar_mail_core::models::Address;
use tokio::sync::oneshot;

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
    /// That message without its text, for who a reply to it goes to.
    original: Option<ComposeSource>,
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

/// What became of a letter in the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Written {
    /// It is in the reply.
    InReply,
    /// It stays in the field until the reader has settled on its message.
    NotYet,
    /// The reply isn't written there any more: it was sent, or a composer
    /// has it.
    Elsewhere,
    /// There is no reply for it, or none could be opened, and a notice says why.
    Nowhere,
}

/// Who a reply goes to, as the field says it.
#[derive(Default)]
pub(crate) struct Addressed {
    /// Their names, or the one address in full.
    pub names: String,
    /// All of them in full.
    pub everyone: String,
    /// The address it's from, when the message didn't reach that one.
    pub from: String,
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
            // The same file may be open in two windows, and the reply is
            // written under the message in one of them.
            Some(under) if under.answers == message => OpenReply::Under {
                text: under.text.clone(),
                all: session.intent.borrow().mode == "reply_all",
                sending: ui.get_sending() || session.reply_step.get() == Some(ReplyStep::Send),
            },
            _ => OpenReply::Composer(ui.get_body().into()),
        })
    })
    .flatten()
}

/// Who the reply written under `message` goes to.
pub(crate) fn addressed(message: i64) -> Option<Addressed> {
    with_composers(|composers| composers.under(message)?.addressed()).flatten()
}

/// `text` is written in `reader` under `message`, to all when `all`. A reply is
/// opened for it when `new`, once the reader shows that message and no other
/// was chosen. `original` is the message as it was loaded, if it was.
pub(crate) fn write(
    reader: ReaderKey,
    message: i64,
    text: &str,
    all: bool,
    new: bool,
    original: impl FnOnce() -> Option<StoredSource>,
) -> Written {
    with_composers(|composers| {
        let app = composers.app.upgrade()?;
        let session = match composers.under(message) {
            Some(session) => session,
            None if text.trim().is_empty() => return None,
            None if !new || composers.reply_to(message).is_some() => {
                return Some(Written::Elsewhere);
            }
            None if answered_by(reader) != Some(message) => return Some(Written::NotYet),
            None => {
                let original = match original() {
                    Some(original) => original,
                    None => composers.stored_original(&app, message)?,
                };
                let action = if all { "reply_all" } else { "reply" };
                composers.open_from_message(&app, reader, action, Some(original))?
            }
        };
        Some(if session.write_under(reader, text) {
            Written::InReply
        } else {
            Written::Elsewhere
        })
    })
    .flatten()
    .unwrap_or(Written::Nowhere)
}

/// The reply written under `message` goes to its sender, or to all.
pub(crate) fn answer_all(message: i64, all: bool) {
    with_composers(|composers| {
        if let Some(session) = composers.under(message) {
            session.answer_all(all);
        }
    });
}

/// Sends the reply written under `message`, once its account's settings and
/// what it quotes are here, or asks in the composer when to.
pub(crate) fn answer(message: i64, step: ReplyStep) {
    with_composers(|composers| {
        if let Some(session) = composers.under(message) {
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
    /// first. No account has a message from a file, so its Message-ID says
    /// which one a reply answers, or its number where it has none.
    fn reply_to(&self, message: i64) -> Option<Rc<ComposeSession>> {
        self.under(message).or_else(|| {
            let file = (message < 0)
                .then(|| self.core()?.file_core().saved_message(message))
                .flatten();
            let header = file.as_ref().and_then(|file| file.message_id.as_deref());
            let sessions = self.sessions.borrow();
            let answers = |session: &&Rc<ComposeSession>| {
                let intent = session.intent.borrow();
                let answered = intent.in_reply_to_message_id.or(intent.answered_file);
                let named = intent.in_reply_to_header.as_deref();
                !session.disposed.get()
                    && (answered == Some(message)
                        || intent.in_reply_to_message_id.is_none()
                            && header.is_some()
                            && named.map(|named| named.trim_matches(['<', '>'])) == header)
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
        session.answer_all(all);
        session.show_whole(None);
        Some(session)
    }

    /// The message `message` as this device has it, or a notice that says why
    /// it can't be answered.
    fn stored_original(&self, app: &AppWindow, message: i64) -> Option<StoredSource> {
        let core = self.core()?;
        match self.runtime.block_on(core.stored_compose_source(message)) {
            Ok(original) => Some(original),
            Err(error) => {
                crate::undo::tell(app, UiMessage::detail("Could not open composer: {}", error));
                None
            }
        }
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
            original: None,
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

    /// Keeps `original`, the message the reply answers, for its addresses, and
    /// fetches the images that what the reply quotes still lacks.
    pub(super) fn keep_original(
        self: &Rc<Self>,
        core: &CoreMailSource,
        mut original: ComposeSource,
        lacks_images: bool,
    ) {
        let message = original.message_id;
        original.text_body = String::new();
        original.html_body = None;
        original.attachments.clear();
        if let Some(under) = self.under.borrow_mut().as_mut() {
            under.original = Some(original);
        }
        let Some(composers) = self.composers().filter(|_| lacks_images) else {
            return;
        };
        let (fetched, images) = oneshot::channel();
        *self.quoted_images.borrow_mut() = Some(images);
        let core = core.clone();
        let fetch = composers.runtime.spawn(async move {
            let _ = fetched.send(core.html_with_images(message).await);
        });
        let weak = Rc::downgrade(self);
        let follow = slint::spawn_local(async move {
            let _ = fetch.await;
            if let Some(session) = weak.upgrade()
                && !session.disposed.get()
            {
                session.take_images();
                session.take_reply_step();
                // One that was left meanwhile goes to Drafts now.
                crate::quick_reply::replies_changed();
            }
        });
        if follow.is_err() {
            self.take_images();
        }
    }

    /// Whether what the reply quotes still waits for its images.
    fn lacks_images(&self) -> bool {
        self.quoted_images.borrow().is_some()
    }

    /// The images the reply quotes go into it, once they are fetched or that
    /// took too long, as a composer waits for them when it opens.
    pub(super) fn take_images(&self) {
        let (Some(images), Some(composers)) = (self.quoted_images.take(), self.composers()) else {
            return;
        };
        let Ok(Some(html)) = composers.runtime.block_on(images) else {
            return;
        };
        // A reply below the original has it as text.
        let Some(quote) = self.quote.borrow().clone() else {
            return;
        };
        let (Some(app), Some(host)) = (composers.app.upgrade(), self.host()) else {
            return;
        };
        let whole = {
            let under = self.under.borrow();
            let Some(original) = under.as_ref().and_then(|under| under.original.as_ref()) else {
                return;
            };
            let original = ComposeSource {
                html_body: Some(html),
                ..original.clone()
            };
            prepare_message_compose(&original, "reply", "", |message| {
                translated(&app, &message).into()
            })
        };
        if let Ok(Some(whole)) = whole.map(|whole| whole.quote) {
            let quote = ComposeQuote {
                plain: quote.plain,
                ..whole
            };
            self.set_quote(&host.ui(), Some(quote));
        }
    }

    /// Who the reply goes to, with the copies the account adds.
    fn addressed(&self) -> Option<Addressed> {
        let host = self.host()?;
        let ui = host.ui();
        let fields = [ui.get_to(), ui.get_cc(), ui.get_bcc()];
        let people: Vec<_> = fields
            .iter()
            .flat_map(|field| crate::mail::split_recipients(field).0)
            .collect();
        // Until another account's settings are here, its name says it.
        let sender = host.preferences().get_composer_sender_email();
        let from = if sender.is_empty() {
            ui.get_from_label()
        } else {
            sender
        };
        let under = self.under.borrow();
        let original = under.as_ref()?.original.as_ref()?;
        Some(Addressed::new(&people, &from, original))
    }

    /// Puts what the field holds in the place of what it held before. False
    /// when the reply is on its way.
    fn write_under(self: &Rc<Self>, reader: ReaderKey, text: &str) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        if self.send_action.get().is_some() || self.reply_step.get() == Some(ReplyStep::Send) {
            return false;
        }
        {
            let mut under = self.under.borrow_mut();
            let Some(under) = under.as_mut() else {
                return false;
            };
            under.reader = reader;
            if under.text == text {
                return true;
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
        true
    }

    /// The reply goes to the message's sender, or to all, with the copies the
    /// account adds.
    fn answer_all(&self, all: bool) {
        let action = if all { "reply_all" } else { "reply" };
        if self.intent.borrow().mode == action || self.send_action.get().is_some() {
            return;
        }
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        let addresses = {
            let under = self.under.borrow();
            let Some(original) = under.as_ref().and_then(|under| under.original.as_ref()) else {
                return;
            };
            reply_addresses(original, all)
                .map(|addresses| (join_addresses(addresses.to), join_addresses(addresses.cc)))
        };
        let (to, cc) = match addresses {
            Ok(addresses) => addresses,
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
            to.trim().clone_into(&mut opened.to);
            cc.trim().clone_into(&mut opened.cc);
        }
        ui.set_to(to.into());
        ui.set_cc(cc.into());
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
        self.take_images();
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
        // One being sent closes once it's gone, and one that waits for the
        // images it quotes is looked at again then.
        if self.send_action.get().is_some()
            || self.reply_step.get().is_some()
            || self.lacks_images()
        {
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
    /// came or failed to, once the images it quotes are here too.
    pub(super) fn take_reply_step(self: &Rc<Self>) {
        if self.lacks_images() {
            return;
        }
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
            // Keys may be waiting, so the field shows it now.
            crate::quick_reply::show_replies();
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

impl Addressed {
    fn new<'a>(
        people: impl IntoIterator<Item = &'a Address>,
        from: &str,
        original: &ComposeSource,
    ) -> Self {
        let people: Vec<_> = people.into_iter().collect();
        let everyone = people
            .iter()
            .map(|address| format_address(address))
            .collect::<Vec<_>>()
            .join(", ");
        let names = if people.len() == 1 {
            everyone.clone()
        } else {
            people
                .iter()
                .map(|address| {
                    let name = address.name.as_deref().map(str::trim).unwrap_or_default();
                    if name.is_empty() {
                        address.email.as_str()
                    } else {
                        name
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let reached = original
            .to
            .iter()
            .chain(&original.cc)
            .chain(std::iter::once(&original.from))
            .any(|address| address.email.trim().eq_ignore_ascii_case(from.trim()));
        Self {
            names,
            everyone,
            from: if reached {
                String::new()
            } else {
                from.trim().to_owned()
            },
        }
    }

    /// Who a reply to `original` goes to, before it's begun.
    pub(crate) fn of_reply(original: &ComposeSource, all: bool) -> Option<Self> {
        let addresses = reply_addresses(original, all).ok()?;
        let people = addresses.to.into_iter().chain(addresses.cc);
        Some(Self::new(people, &addresses.from, original))
    }
}

fn offset(at: usize) -> i32 {
    i32::try_from(at).unwrap_or(i32::MAX)
}
