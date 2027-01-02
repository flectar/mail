//! The message a reply or forward shows below what's written, where it isn't all on this device
//! as the composer opens (#1841). It goes in once it is fetched. Until then only its header
//! shows, and the message isn't sent without the rest unless the user says so. A draft saved
//! meanwhile remembers that it lacks it. Pictures that come later than the text go in as well.

use super::*;
use crate::mail::COMPOSE_IMAGES_WAIT as ORIGINAL_WAIT;
use flectar_mail_core::missing_files::WhyMissing;
use flectar_mail_core::models::MissingFile;
use std::time::Instant;
use tokio::sync::oneshot::{self, error::TryRecvError};

/// The longest that opening a draft waits for a text that is most likely here by now.
const HERE_BY_NOW: Duration = Duration::from_millis(300);

/// What this device has of the message a reply or forward shows.
pub(super) struct Here {
    pub text: bool,
    pub images: bool,
}

pub(super) type Fetched = Result<ComposeSource, WhyMissing>;

/// The original's text, while it isn't here.
pub(super) struct LateText {
    missing: MissingFile,
    /// The original as it is known without its text.
    before: Option<ComposeSource>,
    /// The reader whose settings its text is read with.
    reader: ReaderKey,
    /// Why it couldn't be fetched, once that was tried.
    pub why: Option<WhyMissing>,
    /// It couldn't, and is on its way once more.
    again: bool,
}

/// `whole` as its HTML reads in `host`, which is how a reader showing it quotes it, or nothing
/// where it's quoted as it was written.
pub(super) fn quoted_as_shown(host: &ReaderRef, whole: &ComposeSource) -> String {
    whole
        .html_body
        .as_deref()
        .filter(|_| !whole.shows_messages)
        .and_then(|html| text_shown(host, html))
        .unwrap_or_default()
}

/// `source` for its addresses alone.
pub(super) fn without_text(source: ComposeSource) -> ComposeSource {
    ComposeSource {
        text_body: String::new(),
        html_body: None,
        attachments: Vec::new(),
        ..source
    }
}

fn file_name(file: &AttachmentMeta) -> String {
    file.filename.clone().unwrap_or_default()
}

/// Takes one `name` out of `names`. False when there is none.
fn take_name(names: &mut Vec<String>, name: &str) -> bool {
    let at = names.iter().position(|known| known == name);
    at.map(|at| names.remove(at)).is_some()
}

impl ComposeSession {
    /// Whether the message shows an original whose text isn't here.
    pub(super) fn lacks_text(&self) -> bool {
        self.late_text.borrow().is_some() && self.quote.borrow().is_some()
    }

    /// The text it lacks, as a draft remembers it.
    pub(super) fn missing_text(&self) -> Option<MissingFile> {
        let late = self.late_text.borrow();
        late.as_ref()
            .filter(|_| self.lacks_text())
            .map(|late| late.missing.clone())
    }

    /// Whether the text it lacks is on its way.
    pub(super) fn text_is_coming(&self) -> bool {
        self.lacks_text()
            && self
                .late_text
                .borrow()
                .as_ref()
                .is_some_and(|late| late.why.is_none() || late.again)
    }

    /// What the composer says of the text it lacks, if it does.
    pub(super) fn missing_text_summary(&self) -> Option<ComposeMissing> {
        if !self.lacks_text() {
            return None;
        }
        let late = self.late_text.borrow();
        let late = late.as_ref()?;
        Some(ComposeMissing {
            why: late.why.map_or("coming", originals::why_word).into(),
            count: 1,
            retry: late.why.is_some_and(|why| why != WhyMissing::Gone) || self.files_may_come(),
            trying: late.why.is_none() || late.again,
            original: true,
        })
    }

    /// `original`, which the message shows, came without its text.
    pub(super) fn opened_without_text(&self, original: &ComposeSource, reader: ReaderKey) {
        let files = original.attachments.iter().map(file_name).collect();
        *self.late_text.borrow_mut() = Some(LateText {
            missing: MissingFile::text_of(original.message_id, files),
            before: Some(without_text(original.clone())),
            reader,
            why: None,
            again: false,
        });
        self.quote_unplaced.set(true);
    }

    /// Fetches the whole of message `message` when `here` lacks some of it.
    pub(super) fn fetch_whole(self: &Rc<Self>, core: &CoreMailSource, message: i64, here: &Here) {
        if here.text && here.images {
            return;
        }
        let missing = self
            .late_text
            .borrow()
            .as_ref()
            .map(|late| late.missing.clone());
        let missing = missing.unwrap_or_else(|| MissingFile::text_of(message, Vec::new()));
        self.fetch_original(core, missing, false);
        self.refresh_links();
    }

    fn fetch_original(self: &Rc<Self>, core: &CoreMailSource, missing: MissingFile, again: bool) {
        let Some(composers) = self.composers() else {
            return;
        };
        self.original_waited.set(false);
        let (mut fetched, original) = oneshot::channel();
        *self.original_coming.borrow_mut() = Some(original);
        let core = core.clone();
        let fetch = composers.runtime.spawn(async move {
            let whole = tokio::select! {
                whole = core.whole_compose_source(&missing, again) => whole,
                // The message went without it, or is gone.
                () = fetched.closed() => return,
            };
            let _ = fetched.send(whole);
        });
        let weak = Rc::downgrade(self);
        let follow = slint::spawn_local(async move {
            let _ = fetch.await;
            if let Some(session) = weak.upgrade()
                && !session.disposed.get()
            {
                session.take_original();
                session.take_reply_step();
                session.go_on_sending();
                // One that was left meanwhile goes to Drafts now.
                crate::quick_reply::replies_changed();
            }
        });
        if follow.is_err() {
            self.take_original_until(Instant::now() + ORIGINAL_WAIT);
        }
    }

    /// The whole original goes into the message if it's here by now.
    pub(super) fn take_original(&self) {
        self.take_original_until(Instant::now());
    }

    /// As [`Self::take_original`], waiting for it until `until`, unless the message has
    /// waited before.
    pub(super) fn take_original_until(&self, until: Instant) {
        let Some(composers) = self.composers() else {
            return;
        };
        let Some(mut coming) = self.original_coming.take() else {
            return;
        };
        let wait = if self.original_waited.get() {
            Duration::ZERO
        } else {
            until.saturating_duration_since(Instant::now())
        };
        if !wait.is_zero() {
            let runtime = &composers.runtime;
            let arrived = runtime.block_on(async { tokio::time::timeout(wait, &mut coming).await });
            match arrived {
                Err(_) => *self.original_coming.borrow_mut() = Some(coming),
                Ok(fetched) => self.original_fetched(fetched.ok()),
            }
            return;
        }
        match coming.try_recv() {
            Err(TryRecvError::Empty) => *self.original_coming.borrow_mut() = Some(coming),
            fetched => self.original_fetched(fetched.ok()),
        }
    }

    /// The download of the original ended, with nothing when it broke off.
    fn original_fetched(&self, fetched: Option<Fetched>) {
        match fetched.unwrap_or(Err(WhyMissing::Failed)) {
            Ok(whole) => self.put_original(whole),
            Err(why) => self.original_failed(why),
        }
    }

    fn original_failed(&self, why: WhyMissing) {
        if let Some(late) = self.late_text.borrow_mut().as_mut() {
            late.why = Some(why);
            late.again = false;
        }
        self.refresh_links();
        if let Some(session) = self.this.upgrade() {
            session.network_heard();
        }
    }

    /// The message shows `whole`, and answers it as it would have from the start.
    pub(super) fn put_original(&self, whole: ComposeSource) {
        let Some(composers) = self.composers() else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        // What an agent's draft gets is how it opens, not an edit that makes it the user's.
        let agents_as_opened = self.host().filter(|host| self.is_agents_as_opened(host));
        let late = self.late_text.take();
        let action = if self.intent.borrow().mode == "forward" {
            "forward"
        } else {
            "reply"
        };
        let reader = late.as_ref().map_or(ReaderKey::Main, |late| late.reader);
        let as_shown = late
            .as_ref()
            .and_then(|_| reader.host(&composers.app)?.upgrade())
            .or_else(|| ReaderKey::Main.host(&composers.app)?.upgrade())
            .filter(|_| late.is_some())
            .map(|host| quoted_as_shown(&host, &whole))
            .unwrap_or_default();
        let prepared = prepare_message_compose(&whole, action, &as_shown, |message| {
            translated(&app, &message).into()
        });
        if late.is_some() && whole.html_body.is_some() {
            self.original_is_formatted();
        }
        match prepared.map(|prepared| prepared.quote) {
            Ok(Some(quote)) => self.show_whole_quote(quote, late.is_some()),
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "an original that came later could not be shown"),
        }
        if let Some(late) = late {
            if action == "forward" {
                self.carry_files_of(late.missing.text_beside.unwrap_or_default(), &whole);
            } else {
                self.address_whole(late.before, whole);
            }
        }
        if let Some(host) = agents_as_opened {
            self.opened_whole(&host);
        }
        self.refresh_links();
    }

    /// The original below the message, or the one the user left out, is `whole`: all of it
    /// when its text was missing, or else with the pictures that were.
    fn show_whole_quote(&self, whole: ComposeQuote, lacked_text: bool) {
        let filled = |shown: &ComposeQuote| ComposeQuote {
            plain: if lacked_text {
                whole.plain.clone()
            } else {
                shown.plain.clone()
            },
            ..whole.clone()
        };
        if let Some(left_out) = self.left_out_quote.borrow_mut().as_mut() {
            *left_out = filled(left_out);
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let Some(quote) = self.quote.borrow().as_ref().map(filled) else {
            return;
        };
        let ui = host.ui();
        let expanded = ui.get_quote_expanded();
        self.set_quote(&ui, Some(quote));
        ui.set_quote_expanded(expanded);
        self.render_quote(&host);
        if lacked_text {
            self.place_late_quote();
        }
    }

    /// The original that came later goes above the reply where the account answers below it,
    /// once both are known.
    pub(super) fn place_late_quote(&self) {
        let Some(below) = self.answers_below.get().filter(|_| !self.lacks_text()) else {
            return;
        };
        if self.quote_unplaced.take()
            && below
            && let Some(session) = self.this.upgrade()
        {
            // An unfinished word would end by it.
            session.after_unfinished_word(|session| session.move_quote_above());
        }
    }

    /// The original goes above what's written, for an account that answers below it, and the
    /// cursor stays at its letter. Undo doesn't reach further back, as one step there would
    /// take the original away.
    fn move_quote_above(&self) {
        let Some(host) = self.host() else {
            return;
        };
        let Some(quote) = self.quote.borrow().clone().filter(|quote| !quote.forward) else {
            return;
        };
        let quoted = self.quote_for_editor(&quote);
        self.set_quote(&host.ui(), None);
        let inserted = format!("{quoted}\n\n");
        let by = i32::try_from(inserted.len()).unwrap_or(i32::MAX);
        self.edit_outside_field(|document| {
            let at = document.selection();
            document.replace_unformatted(0..0, &inserted, 0);
            document.update_selection(at.start.saturating_add(by), at.end.saturating_add(by))
        });
        self.document.borrow_mut().forget_history();
        self.own_text_at
            .set(self.own_text_at.get() + inserted.len());
        self.reopened_at
            .set(self.reopened_at.get().map(|at| at + inserted.len()));
        if let Some(opened) = self.opened_draft.borrow_mut().as_mut() {
            opened.has_quote = false;
            quoted.trim().clone_into(&mut opened.body);
        }
    }

    /// The forward carries the files of `whole` that nobody knew of without its text, beside
    /// those named `known`, and none that the text shows.
    fn carry_files_of(&self, mut known: Vec<String>, whole: &ComposeSource) {
        let mut new = whole.attachments.clone();
        new.retain(|file| !take_name(&mut known, &file_name(file)));
        for picture in &whole.pictures {
            let name = file_name(picture);
            if take_name(&mut known, &name) {
                self.drop_carried_file(&name);
            }
        }
        let core = self.composers().and_then(|composers| composers.core());
        if let (Some(session), Some(core)) = (self.this.upgrade(), core) {
            session.attach_originals(&core, originals::files_of(whole.message_id, new));
        }
    }

    /// Takes out the original's file `name`, here or on its way, unless the user did.
    fn drop_carried_file(&self, name: &str) {
        if self.drop_original(name) {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        {
            let mut files = self.files.borrow_mut();
            // One the user picked has its import.
            let carried = |file: &ComposeFile| file._import.is_none() && file.filename == name;
            let Some(at) = files.iter().position(carried) else {
                return;
            };
            let file = files.remove(at);
            apply_compose_files(&host.ui(), &files);
            if let Some(opened) = self.opened_draft.borrow_mut().as_mut() {
                let same = |known: &(String, u64)| known.0 == file.filename && known.1 == file.size;
                if let Some(at) = opened.files.iter().position(same) {
                    opened.files.remove(at);
                }
            }
        }
        self.refresh_photos();
    }

    /// The reply goes where `whole` says, unless others were chosen. Mail stored without its
    /// Reply-To has that only with its text.
    fn address_whole(&self, before: Option<ComposeSource>, whole: ComposeSource) {
        let whole = without_text(whole);
        self.now_answers(&whole);
        let (Some(before), Some(host)) = (before, self.host()) else {
            return;
        };
        let mode = self.intent.borrow().mode.clone();
        let all = mode == "reply_all";
        let (Ok(was), Ok(now)) = (reply_addresses(&before, all), reply_addresses(&whole, all))
        else {
            return;
        };
        let ui = host.ui();
        let said = (ui.get_to(), ui.get_cc());
        if join_addresses(was.to).trim() != said.0.trim() {
            return;
        }
        let (cc, _) =
            automatic_copies::without_added(&said.1, &ui.get_bcc(), &self.added_copies.borrow());
        if join_addresses(was.cc).trim() == cc.trim() {
            self.address_as(&mode, &whole);
        } else {
            let to = join_addresses(now.to);
            if let Some(opened) = self.opened_draft.borrow_mut().as_mut() {
                to.trim().clone_into(&mut opened.to);
            }
            ui.set_to(to.into());
        }
        if (ui.get_to(), ui.get_cc()) != said {
            self.shows_others();
        }
    }

    /// The draft was saved without the text that `missing` stands for: it goes in now, or as
    /// soon as it comes.
    pub(super) fn go_on_without_text(self: &Rc<Self>, core: &CoreMailSource, missing: MissingFile) {
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        let Some(app) = composers.app.upgrade() else {
            return;
        };
        let before = composers
            .runtime
            .block_on(core.known_compose_source(&missing));
        // Plain text has the original's header in what's written, where it can't be told from
        // the user's own words once more comes below it.
        if self.quote.borrow().is_none() {
            let forward = self.intent.borrow().mode == "forward";
            let action = if forward { "forward" } else { "reply" };
            let header = before
                .clone()
                .and_then(|before| {
                    let before = without_text(before);
                    let say = |message: UiMessage| -> String { translated(&app, &message).into() };
                    prepare_message_compose(&before, action, "", say)
                        .ok()?
                        .quote
                })
                .unwrap_or(ComposeQuote {
                    forward,
                    plain: String::new(),
                    html: String::new(),
                });
            let written = {
                let document = self.document.borrow();
                let text = document.text().trim_end();
                let own = text.strip_suffix(header.plain.trim_end());
                let own = own.map(|own| own.trim_end_matches('\n').len());
                own.map(|own| own..document.text().len())
            };
            if let Some(range) = written.filter(|_| !header.plain.is_empty()) {
                let mut document = self.document.borrow_mut();
                let start = range.start;
                let caret = usize::try_from(document.selection().end).unwrap_or(start);
                document.replace_unformatted(range, "", caret.min(start));
                document.forget_history();
                if self.reopened_at.get().is_some() {
                    self.reopened_at.set(Some(start));
                }
            }
            self.set_quote(&host.ui(), Some(header));
            self.apply_document(&host);
            self.place_field_cursor();
        }
        *self.late_text.borrow_mut() = Some(LateText {
            missing: missing.clone(),
            before,
            reader: ReaderKey::Main,
            why: None,
            again: false,
        });
        self.quote_unplaced.set(true);
        self.follow_late_original();
        self.fetch_original(core, missing, false);
        self.take_original_until(Instant::now() + HERE_BY_NOW);
        self.refresh_links();
    }

    /// Asks once more for the text that couldn't be fetched, if `wanted` says so of the reason.
    pub(super) fn fetch_text_again(
        self: &Rc<Self>,
        core: &CoreMailSource,
        wanted: impl Fn(WhyMissing) -> bool,
    ) {
        let missing = {
            let mut late = self.late_text.borrow_mut();
            let Some(late) = late
                .as_mut()
                .filter(|late| !late.again && late.why.is_some_and(wanted))
            else {
                return;
            };
            late.again = true;
            late.missing.clone()
        };
        self.fetch_original(core, missing, true);
        self.refresh_links();
    }

    /// Whether sending has to wait for the original, or for what the user says about one that
    /// doesn't come. A reply under the message it answers has waited, and goes without.
    pub(super) fn waits_to_send(
        self: &Rc<Self>,
        ui: &ComposerUi<'_>,
        send_at: Option<i64>,
    ) -> bool {
        if self.text_confirmed.get() || self.quote.borrow().is_none() || self.is_under_message() {
            return false;
        }
        let coming = self.original_coming.borrow().is_some();
        if self.lacks_text() {
            if !coming || !self.text_is_coming() {
                self.ask_about_text(ui, AskedSend::of(ui, send_at));
                return true;
            }
        } else if !coming || self.original_waited.get() {
            return false;
        }
        self.wait_with(ui, AskedSend::of(ui, send_at));
        true
    }

    /// Whether files the message carries aren't ready yet.
    pub(super) fn files_are_coming(&self) -> bool {
        self.attaching.get() > 0 || self.photos.on() && self.photos.busy()
    }

    /// The send waits for what is on its way: a short while for the original, and for its
    /// files until they are here.
    fn wait_with(self: &Rc<Self>, ui: &ComposerUi<'_>, asked: AskedSend) {
        *self.waiting_send.borrow_mut() = Some(asked);
        ui.set_sending(true);
        ui.set_notice(UiMessage::plain("Sending message…"), false);
        let weak = Rc::downgrade(self);
        self.original_limit
            .start(slint::TimerMode::SingleShot, ORIGINAL_WAIT, move || {
                if let Some(session) = weak.upgrade()
                    && !session.disposed.get()
                {
                    session.take_text_without_pictures();
                    session.original_waited.set(true);
                    session.go_on_sending();
                }
            });
    }

    /// The user would rather wait again for the original than send without it.
    pub(super) fn wait_longer(self: &Rc<Self>, ui: &ComposerUi<'_>, asked: AskedSend) {
        self.original_waited.set(false);
        self.wait_with(ui, asked);
        self.go_on_sending();
    }

    /// The text may be here, and only a picture in it still on its way.
    fn take_text_without_pictures(&self) {
        let message = self
            .late_text
            .borrow()
            .as_ref()
            .and_then(|late| Some(late.before.as_ref()?.message_id));
        let composers = self.composers();
        let (Some(message), Some(composers)) = (message, composers) else {
            return;
        };
        let Some(core) = composers.core() else {
            return;
        };
        let stored = composers
            .runtime
            .block_on(core.stored_compose_source(message));
        if let Ok(stored) = stored
            && stored.read
        {
            self.put_original(stored.source);
        }
    }

    /// Goes on with a send that waited for the original or its files, or that asked about the
    /// original, once they came or took too long.
    pub(super) fn go_on_sending(self: &Rc<Self>) {
        if self.original_coming.borrow().is_some() && !self.original_waited.get() {
            return;
        }
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let lacks_text = self.lacks_text() && !self.text_confirmed.get();
        if !lacks_text && self.files_are_coming() && self.waiting_send.borrow().is_some() {
            // Which files there are may be known only now.
            ui.set_notice(UiMessage::plain("Sending message…"), false);
            return;
        }
        let asked = self
            .stop_waiting_to_send()
            .or_else(|| self.stop_asking_about_text(&ui));
        let Some(asked) = asked else {
            return;
        };
        if lacks_text {
            self.original_waited.set(false);
            self.ask_about_text(&ui, asked);
        } else {
            self.go_on_with(&ui, asked);
        }
        self.heed_network_back();
    }

    /// Goes on with what the user asked for, to those the message said it goes to then.
    pub(super) fn go_on_with(self: &Rc<Self>, ui: &ComposerUi<'_>, asked: AskedSend) {
        let now = chrono::Local::now().timestamp_millis();
        if self.goes_to_others(ui, &asked) {
            // Nobody has seen that yet. The next Send keeps the time.
            ui.set_notice(UiMessage::detail("Replies go to {}", ui.get_to()), false);
            self.held_time.set(asked.send_at);
        } else if asked.send_at.is_some_and(|at| at <= now) {
            // The clock passed the time meanwhile.
            self.ask_time_saying(TimeFor::Send, "past");
        } else if self.files_are_coming() {
            self.wait_with(ui, asked);
        } else {
            self.send_shown(ui, asked.send_at);
        }
    }

    fn goes_to_others(&self, ui: &ComposerUi<'_>, asked: &AskedSend) -> bool {
        ui.get_to() != asked.to || ui.get_cc() != asked.cc
    }

    /// Closes the question about the original's text, if that is what sending asks.
    fn stop_asking_about_text(&self, ui: &ComposerUi<'_>) -> Option<AskedSend> {
        if self.lacks_text() {
            return None;
        }
        let question = self
            .send_question
            .borrow_mut()
            .take_if(|question| question.check == "original")?;
        ui.set_send_check_open(false);
        Some(question.send)
    }

    /// Ends the wait of a send, if one waits.
    fn stop_waiting_to_send(&self) -> Option<AskedSend> {
        let waiting = self.waiting_send.take()?;
        self.original_limit.stop();
        if let Some(host) = self.host() {
            host.ui().set_sending(false);
            host.ui().set_notice(UiMessage::EMPTY, false);
        }
        Some(waiting)
    }

    /// The app ends while the message waited to be sent: it goes now if the original came, to
    /// those it said. False when it stays, for its draft.
    pub(super) fn sends_waiting_message(self: &Rc<Self>) -> bool {
        let (Some(asked), Some(host)) = (self.stop_waiting_to_send(), self.host()) else {
            return false;
        };
        let ui = host.ui();
        let lacks_text = self.lacks_text() && !self.text_confirmed.get();
        if lacks_text || self.files_are_coming() || self.goes_to_others(&ui, &asked) {
            return false;
        }
        self.original_waited.set(true);
        self.send_shown(&ui, asked.send_at);
        self.disposed.get() || self.send_action.get().is_some()
    }

    fn ask_about_text(&self, ui: &ComposerUi<'_>, send: AskedSend) {
        let retry = self
            .late_text
            .borrow()
            .as_ref()
            .is_some_and(|late| late.why != Some(WhyMissing::Gone));
        ui.set_send_check("original".into());
        ui.set_send_check_files(send_check_files(&[], retry));
        ui.set_send_check_open(true);
        *self.send_question.borrow_mut() = Some(SendQuestion {
            check: "original",
            send,
        });
    }

    /// The message goes out without the text it lacks. A forward still says whose message it
    /// carries files of. A reply says nothing of one that doesn't follow.
    pub(super) fn go_without_text(&self) {
        if !self.lacks_text() {
            return;
        }
        *self.late_text.borrow_mut() = None;
        *self.original_coming.borrow_mut() = None;
        let forward = self
            .quote
            .borrow()
            .as_ref()
            .is_some_and(|quote| quote.forward);
        if let Some(host) = self.host().filter(|_| !forward) {
            self.set_quote(&host.ui(), None);
        }
        self.refresh_links();
    }

    /// Lets go of the original with the message.
    pub(super) fn forget_original(&self) {
        *self.original_coming.borrow_mut() = None;
        *self.late_text.borrow_mut() = None;
        *self.waiting_send.borrow_mut() = None;
        self.held_time.set(None);
        self.quote_unplaced.set(false);
        self.original_limit.stop();
        self.original_waited.set(false);
    }
}
