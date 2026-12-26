//! The reply written under the open message (ui/quick-reply.slint). It is a
//! composer's message from its first letter (src/composer/reader_reply.rs), and
//! the field of every window that shows the message shows it.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use slint::{ComponentHandle, SharedString, Timer};
use tokio::runtime::Handle;

use crate::{
    AppWindow, InboxState, QuickReply, UiMessage,
    composer::{self, OpenReply, ReplyStep},
    mail::MailMessage,
    reader_host::{PerReader, ReaderHost, ReaderRef, for_each_reader},
    ui_message::AppWindowMessages,
};

/// A saved draft that answers a message, and how its text starts.
type Draft = (i64, String);

#[derive(Clone)]
struct Shown {
    /// The message the reader shows, by its number in the core, its
    /// conversation, and a draft that answers it.
    message: i64,
    thread: Option<i64>,
    draft: Option<Draft>,
}

thread_local! {
    static SHOWN: PerReader<Shown> = const { PerReader::new() };
    static INSTALLED: RefCell<Option<Installed>> = const { RefCell::new(None) };
    /// The fields are looked at again on the next turn of the event loop.
    static CHANGING: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone)]
struct Installed {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: Handle,
}

pub(crate) fn install(app: &AppWindow, state: &Rc<RefCell<InboxState>>, runtime: &Handle) {
    INSTALLED.set(Some(Installed {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
    }));
    attach(&ReaderRef::main(app));
    let (weak, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
    app.global::<QuickReply>().on_set_offered(move |enabled| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        offer(&app, enabled);
        let Some(core) = state.borrow().core.clone() else {
            return;
        };
        match runtime.block_on(core.set_reply_under_message(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Reply preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the reply preference: {}",
                error,
            )),
        }
    });
}

/// Shows the field in every reader, or in none. What was written there goes to
/// Drafts with it. Phones and tablets have none, whatever another device says.
pub(crate) fn offer(app: &AppWindow, enabled: bool) {
    let enabled = enabled && cfg!(desktop);
    app.global::<QuickReply>().set_offered(enabled);
    #[cfg(desktop)]
    crate::reader_window::quick_reply_offered(enabled);
    replies_changed();
}

pub(crate) fn attach(reader: &ReaderRef) {
    let ui = reader.global::<QuickReply>();
    let host = reader.host();
    ui.on_edited(move || edited(&host));
    let host = reader.host();
    ui.on_choose_recipients(move || {
        if let Some(reader) = host.upgrade() {
            composer::answer_all(host.key(), to_all(&reader));
            replies_changed();
        }
    });
    let host = reader.host();
    ui.on_send(move || answer(&host, ReplyStep::Send));
    let host = reader.host();
    ui.on_send_later(move || answer(&host, ReplyStep::AskWhen));
    let host = reader.host();
    ui.on_go_on(move |anchor, cursor| {
        if let Some(reader) = host.upgrade() {
            finish_word(&reader);
            if let Some(shown) = SHOWN.with(|shown| shown.get(reader.key())) {
                let draft = shown.draft.map(|(draft, _)| draft);
                composer::go_on(reader.key(), shown.message, draft, (anchor, cursor));
            }
        }
    });
}

/// `reader` shows a message, or shows it again.
pub(crate) fn project(reader: &ReaderRef, email: &MailMessage) {
    let before = SHOWN.with(|shown| shown.get(reader.key()));
    // While a conversation loads, its message isn't known yet. One that loads
    // again keeps its field.
    let Some(message) = composer::answered_by(reader.key()) else {
        if before.is_none_or(|before| before.thread.is_none() || before.thread != email.thread_id) {
            clear(reader);
        }
        return;
    };
    if before.is_none_or(|before| before.message != message) {
        clear(reader);
        let shown = Shown {
            message,
            thread: email.thread_id,
            draft: None,
        };
        SHOWN.with(|messages| messages.set(reader.key(), shown));
        show(reader);
    }
    look_for_draft(reader);
}

/// `reader` shows no message any more, or another one. A reply written under
/// it that no other window shows goes to Drafts.
pub(crate) fn clear(reader: &ReaderRef) {
    if SHOWN.with(|shown| shown.remove(reader.key())).is_some() {
        replies_changed();
    }
    let ui = reader.global::<QuickReply>();
    ui.set_ready(false);
    ui.set_continues(false);
    ui.set_recipients(0);
    ui.set_sending(false);
    ui.set_written(SharedString::new());
}

/// A reply was opened, saved, sent or left, or a reader shows another message:
/// the fields follow, once what changed it is done.
pub(crate) fn replies_changed() {
    if INSTALLED.with_borrow(Option::is_none) || CHANGING.replace(true) {
        return;
    }
    Timer::single_shot(Duration::ZERO, || {
        CHANGING.set(false);
        settle();
    });
}

fn settle() {
    let Some(app) = INSTALLED
        .with_borrow(Clone::clone)
        .and_then(|installed| installed.app.upgrade())
    else {
        return;
    };
    let offered = app.global::<QuickReply>().get_offered();
    composer::leave(|message| !offered || !is_shown(message));
    for_each_reader(&app, |reader| {
        show(reader);
        look_for_draft(reader);
    });
}

fn is_shown(message: i64) -> bool {
    SHOWN.with(|shown| {
        shown
            .keys()
            .into_iter()
            .any(|key| shown.get(key).is_some_and(|shown| shown.message == message))
    })
}

/// Shows the reply to the message `reader` shows: what is written under it, or
/// that it goes on in a composer.
fn show(reader: &ReaderRef) {
    let Some(shown) = SHOWN.with(|shown| shown.get(reader.key())) else {
        return;
    };
    let ui = reader.global::<QuickReply>();
    ui.set_ready(true);
    ui.set_in_window(composer::writes_in_window(reader.key()));
    let elsewhere = match composer::open_reply(shown.message) {
        Some(OpenReply::Under { text, all, sending }) => {
            ui.set_continues(false);
            ui.set_sending(sending);
            ui.set_recipients(i32::from(all));
            if ui.get_written() != text {
                ui.set_written(text.into());
            }
            return;
        }
        Some(OpenReply::Composer(text)) => Some(text),
        None => shown.draft.map(|(_, text)| text),
    };
    ui.set_sending(false);
    let continues = elsewhere.is_some();
    if continues || ui.get_continues() {
        ui.set_recipients(0);
    }
    ui.set_continues(continues);
    ui.set_draft(start_of(&elsewhere.unwrap_or_default()).into());
    ui.set_written(SharedString::new());
}

/// The first lines of a reply that goes on elsewhere, in one.
fn start_of(text: &str) -> String {
    let words = text.split_whitespace().take(40).collect::<Vec<_>>();
    words.join(" ")
}

/// Looks for a saved draft that answers the message `reader` shows.
fn look_for_draft(reader: &ReaderRef) {
    if !reader.global::<QuickReply>().get_offered() {
        return;
    }
    let Some(message) = SHOWN.with(|shown| shown.get(reader.key()).map(|shown| shown.message))
    else {
        return;
    };
    let Some(installed) = INSTALLED.with_borrow(Clone::clone) else {
        return;
    };
    let Some(core) = installed.state.borrow().core.clone() else {
        return;
    };
    let host = reader.host();
    let look = Box::pin(async move { core.draft_answering(message).await });
    crate::documents::run_request(&installed.runtime, look, move |draft| {
        let draft = match draft {
            Ok(draft) => draft,
            Err(error) => {
                tracing::warn!(%error, "could not look for a draft of a reply");
                return;
            }
        };
        found_draft(&host, message, draft);
    });
}

fn found_draft(host: &ReaderHost, message: i64, draft: Option<Draft>) {
    let changed = SHOWN.with(|shown| {
        shown.with(host.key(), |shown| {
            shown
                .filter(|shown| shown.message == message && shown.draft != draft)
                .map(|shown| shown.draft = draft)
        })
    });
    if changed.is_some()
        && let Some(reader) = host.upgrade()
    {
        show(&reader);
    }
}

/// The field changed: the reply does, and with it the field of every other
/// window that shows the message.
fn edited(host: &ReaderHost) {
    let Some(reader) = host.upgrade() else {
        return;
    };
    let ui = reader.global::<QuickReply>();
    let written = ui.get_written();
    if !composer::write(host.key(), &written, to_all(&reader)) {
        return;
    }
    let Some(message) = SHOWN.with(|shown| shown.get(host.key()).map(|shown| shown.message)) else {
        return;
    };
    for_each_reader(reader.app(), |other| {
        let shown = SHOWN.with(|shown| shown.get(other.key()).map(|shown| shown.message));
        if other.key() != host.key() && shown == Some(message) {
            show(other);
        }
    });
}

fn to_all(reader: &ReaderRef) -> bool {
    reader.global::<QuickReply>().get_recipients() == 1
}

fn answer(host: &ReaderHost, step: ReplyStep) {
    if let Some(reader) = host.upgrade() {
        finish_word(&reader);
        composer::answer(host.key(), step);
        replies_changed();
    }
}

/// A word an input method is still at goes into the reply with the rest.
fn finish_word(reader: &ReaderRef) {
    crate::input_method::finish_word(reader.window());
}

/// The app ends: so do the words input methods are still at in the fields.
pub(crate) fn finish_words() {
    let app = INSTALLED
        .with_borrow(Clone::clone)
        .and_then(|installed| installed.app.upgrade());
    if let Some(app) = app {
        for_each_reader(&app, |reader| {
            if SHOWN.with(|shown| shown.get(reader.key())).is_some() {
                finish_word(reader);
            }
        });
    }
}
