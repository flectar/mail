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
    composer::{self, Addressed, OpenReply, ReplyStep, Written},
    mail::{MailMessage, StoredSource},
    reader_host::{PerReader, ReaderHost, ReaderKey, ReaderRef, for_each_reader},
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
    text: Text,
}

/// Where the field's text is besides.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Text {
    /// The field is empty, or as good as empty.
    #[default]
    None,
    /// A reply has it. Once that was sent, the field's text is no new reply.
    InReply,
    /// Only the field has it, as no reply could be opened for it.
    Waits,
}

thread_local! {
    static SHOWN: PerReader<Shown> = const { PerReader::new() };
    /// The message under each field as it was loaded for a reply to it.
    static ORIGINALS: PerReader<StoredSource> = const { PerReader::new() };
    /// Counts the changes of the accounts, which a load begun before one misses.
    static ACCOUNTS: Cell<u64> = const { Cell::new(0) };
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
    ui.on_edited(move || {
        if let Some(reader) = host.upgrade() {
            edited(&reader);
        }
    });
    let host = reader.host();
    ui.on_entered(move || {
        if let Some(reader) = host.upgrade() {
            load_original(&reader);
        }
    });
    let host = reader.host();
    ui.on_choose_recipients(move || {
        if let Some(reader) = host.upgrade() {
            if let Some(message) = shown_in(host.key()) {
                composer::answer_all(message, to_all(&reader));
            }
            replies_changed();
        }
    });
    let host = reader.host();
    ui.on_send(move || answer(&host, ReplyStep::Send));
    let host = reader.host();
    ui.on_send_later(move || answer(&host, ReplyStep::AskWhen));
    let host = reader.host();
    ui.on_send_and_archive(move || answer(&host, ReplyStep::SendAndArchive));
    composer::answer_keys(&reader.global(), &reader.app().as_weak());
    crate::compose_zoom::attach(&reader.global());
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
            text: Text::None,
        };
        SHOWN.with(|messages| messages.set(reader.key(), shown));
        show(reader);
        // Someone went to the field while the conversation loaded.
        load_original_when_there(reader);
    } else if text_of(reader.key()) == Text::Waits {
        edited(reader);
    }
    look_for_draft(reader);
}

/// `reader` shows no message any more, or another one. A reply written under
/// it that no other window shows goes to Drafts.
pub(crate) fn clear(reader: &ReaderRef) {
    let ui = reader.global::<QuickReply>();
    if ui.get_focused() && shown_in(reader.key()).is_some() {
        // The word goes into the reply of the message that leaves, and what is
        // typed after it into none.
        finish_word(reader);
        crate::input_method::leave_field(reader.window());
        ui.set_focused(false);
        ui.set_message_left(ui.get_message_left().wrapping_add(1));
    }
    ORIGINALS.with(|originals| originals.remove(reader.key()));
    if SHOWN.with(|shown| shown.remove(reader.key())).is_some() {
        replies_changed();
    }
    address(reader, None);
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
    composer::leave(is_left);
    for_each_reader(&app, |reader| {
        show(reader);
        look_for_draft(reader);
        load_original_when_there(reader);
    });
}

/// Shows the replies in every field now, before the next key.
pub(crate) fn show_replies() {
    let app = INSTALLED
        .with_borrow(Clone::clone)
        .and_then(|installed| installed.app.upgrade());
    if let Some(app) = app {
        for_each_reader(&app, show);
    }
}

fn shown_in(key: ReaderKey) -> Option<i64> {
    SHOWN.with(|shown| shown.with(key, |shown| shown.map(|shown| shown.message)))
}

fn text_of(key: ReaderKey) -> Text {
    SHOWN
        .with(|shown| shown.with(key, |shown| shown.map(|shown| shown.text)))
        .unwrap_or_default()
}

fn set_text_of(key: ReaderKey, text: Text) {
    SHOWN.with(|shown| {
        shown.with(key, |shown| {
            if let Some(shown) = shown {
                shown.text = text;
            }
        });
    });
}

/// Whether no field is under `message` any more.
pub(crate) fn is_left(message: i64) -> bool {
    let app = INSTALLED
        .with_borrow(Clone::clone)
        .and_then(|installed| installed.app.upgrade());
    let offered = app.is_some_and(|app| app.global::<QuickReply>().get_offered());
    !offered || !is_shown(message)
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
    ui.set_offers_archive(offers_archive(reader, shown.message));
    let elsewhere = match composer::open_reply(shown.message) {
        Some(OpenReply::Under { text, all, sending }) => {
            set_text_of(
                reader.key(),
                if text.trim().is_empty() {
                    Text::None
                } else {
                    Text::InReply
                },
            );
            address(reader, composer::addressed(shown.message));
            ui.set_continues(false);
            ui.set_sending(sending);
            ui.set_recipients(i32::from(all));
            if ui.get_written() != text {
                ui.set_written(text.into());
            }
            return;
        }
        Some(OpenReply::Composer(text)) => Some(text),
        // What was typed meanwhile isn't given up for a draft.
        None if shown.text == Text::Waits => None,
        None => shown.draft.map(|(_, text)| text),
    };
    ui.set_sending(false);
    let continues = elsewhere.is_some();
    if continues || ui.get_continues() {
        ui.set_recipients(0);
    }
    ui.set_continues(continues);
    ui.set_draft(start_of(&elsewhere.unwrap_or_default()).into());
    let addressed = ORIGINALS.with(|originals| {
        originals.with(reader.key(), |original| {
            Addressed::of_reply(&original.filter(|_| !continues)?.source, to_all(reader))
        })
    });
    address(reader, addressed);
    if continues || shown.text != Text::Waits {
        set_text_of(reader.key(), Text::None);
        ui.set_written(SharedString::new());
    }
}

/// Whether the reply to `message` can archive it: one that is open as it was
/// begun, and otherwise as Archive is offered now.
fn offers_archive(reader: &ReaderRef, message: i64) -> bool {
    if !composer::is_offered(reader.app()) {
        return false;
    }
    composer::open_answer_archives(message).unwrap_or_else(|| {
        let row = INSTALLED.with_borrow(|installed| {
            let installed = installed.as_ref()?;
            crate::reader_host::row(&installed.state, reader.key())
        });
        row.is_some_and(|row| composer::takes(&row))
    })
}

/// Archive is offered in `reader` where it wasn't, or the other way round.
pub(crate) fn archive_changed(reader: &ReaderRef) {
    if let Some(message) = shown_in(reader.key()) {
        let offers = offers_archive(reader, message);
        reader.global::<QuickReply>().set_offers_archive(offers);
    }
}

/// The field says who its reply goes to, and from where when that isn't clear.
fn address(reader: &ReaderRef, addressed: Option<Addressed>) {
    let ui = reader.global::<QuickReply>();
    let addressed = addressed.unwrap_or_default();
    ui.set_to(addressed.names.into());
    ui.set_everyone(addressed.everyone.into());
    ui.set_from(addressed.from.into());
}

/// Loads the message under the field once someone goes there, so that it says
/// who the reply goes to, and the first letter waits for nothing.
fn load_original(reader: &ReaderRef) {
    let key = reader.key();
    let Some(message) = shown_in(key) else {
        return;
    };
    let loaded = ORIGINALS.with(|originals| originals.with(key, |original| original.is_some()));
    if loaded || composer::addressed(message).is_some() {
        return;
    }
    let Some(installed) = INSTALLED.with_borrow(Clone::clone) else {
        return;
    };
    let Some(core) = installed.state.borrow().core.clone() else {
        return;
    };
    let accounts = ACCOUNTS.get();
    let host = reader.host();
    let load = Box::pin(async move { core.stored_compose_source(message).await });
    crate::documents::run_request(&installed.runtime, load, move |original| {
        let original = match original {
            Ok(original) => original,
            Err(error) => {
                // The line comes with the first letter then.
                tracing::warn!(%error, "could not read who a reply goes to");
                return;
            }
        };
        if shown_in(host.key()) != Some(message)
            || ACCOUNTS.get() != accounts
            || composer::addressed(message).is_some()
        {
            return;
        }
        ORIGINALS.with(|originals| originals.set(host.key(), original));
        if let Some(reader) = host.upgrade() {
            show(&reader);
        }
    });
}

fn load_original_when_there(reader: &ReaderRef) {
    if reader.global::<QuickReply>().get_focused() {
        load_original(reader);
    }
}

/// Another account may answer now, from another address.
pub(crate) fn accounts_changed() {
    ACCOUNTS.set(ACCOUNTS.get().wrapping_add(1));
    ORIGINALS.with(|originals| {
        for key in originals.keys() {
            originals.remove(key);
        }
    });
    let app = INSTALLED
        .with_borrow(Clone::clone)
        .and_then(|installed| installed.app.upgrade());
    if let Some(app) = app {
        for_each_reader(&app, show);
        replies_changed();
    }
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
    let Some(message) = shown_in(reader.key()) else {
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
fn edited(reader: &ReaderRef) {
    let key = reader.key();
    let Some(message) = shown_in(key) else {
        return;
    };
    let written = reader.global::<QuickReply>().get_written();
    let new = text_of(key) != Text::InReply;
    // One whose body wasn't here yet is read again, as it may be now.
    let original = || {
        ORIGINALS
            .with(|originals| originals.remove(key))
            .filter(|original| original.read)
    };
    match composer::write(key, message, &written, to_all(reader), new, original) {
        Written::InReply => for_each_reader(reader.app(), |other| {
            if shown_in(other.key()) == Some(message) {
                show(other);
            }
        }),
        Written::Elsewhere => show(reader),
        Written::Nowhere if written.trim().is_empty() => set_text_of(key, Text::None),
        Written::Nowhere => set_text_of(key, Text::Waits),
    }
}

fn to_all(reader: &ReaderRef) -> bool {
    reader.global::<QuickReply>().get_recipients() == 1
}

fn answer(host: &ReaderHost, step: ReplyStep) {
    if let Some(reader) = host.upgrade() {
        finish_word(&reader);
        if let Some(message) = shown_in(host.key()) {
            composer::answer(message, step);
        }
        // Keys may be waiting, so the field shows it now.
        show_replies();
        replies_changed();
    }
}

/// A word an input method is still at goes into the reply with the rest.
fn finish_word(reader: &ReaderRef) {
    crate::input_method::finish_word(reader.window());
}

/// `reader`'s window closes, and the word an input method is still at in its
/// field goes into the reply.
#[cfg(desktop)]
pub(crate) fn window_closes(reader: &ReaderRef) {
    if reader.global::<QuickReply>().get_focused() {
        finish_word(reader);
    }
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
