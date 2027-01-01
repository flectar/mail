//! Message source (#253): the open message as it arrived, every header field
//! included, as mail clients show a message's source. A conversation shows
//! the source of the message open in it.

#[cfg(all(desktop, windows))]
mod encrypted;
#[cfg(desktop)]
mod smime;

use super::*;
use crate::mail::MailTarget;
use slint::SharedString;

/// The text the reader shows at most; a longer message saves as a file.
const SHOWN_BYTES: usize = 512 * 1024;

/// What a reader's source view shows.
#[derive(Default)]
struct Source {
    /// Bumped each time an original is asked for, so an older answer that
    /// comes late goes nowhere.
    asked: u64,
    /// The message asked for, once that is known.
    message_id: Option<i64>,
    /// A pending choice belongs to this window and this request only.
    #[cfg(all(desktop, windows))]
    pending: Option<Box<encrypted::Pending>>,
    /// Native work already running keeps its permit after cancellation.
    fetch: Option<tokio::task::AbortHandle>,
    /// The subject and the bytes of the original shown, which Save writes.
    shown: Option<(String, Vec<u8>)>,
}

struct Env {
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
}

thread_local! {
    static ENV: RefCell<Option<Rc<Env>>> = const { RefCell::new(None) };
    static SOURCES: PerReader<Source> = const { PerReader::new() };
}

fn with_source<T>(key: ReaderKey, f: impl FnOnce(&mut Source) -> T) -> Option<T> {
    SOURCES.with(|sources| sources.with(key, |source| source.map(f)))
}

fn update_source(key: ReaderKey, update: impl FnOnce(&mut Source)) {
    with_source(key, update);
}

// Checking a request number mustn't clone the previous message's bytes.
fn request_number(key: ReaderKey) -> u64 {
    SOURCES.with(|sources| sources.with(key, |s| s.map_or(0, |s| s.asked)))
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    documents: Arc<dyn documents::DocumentProvider>,
) {
    ENV.set(Some(Rc::new(Env {
        state: Rc::clone(state),
        runtime: runtime.clone(),
        documents,
    })));
    attach(&ReaderRef::main(app));
}

/// Show and save the original of the message a reader shows.
pub(super) fn attach(reader: &ReaderRef) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    let ui = reader.global::<MessageSource>();
    #[cfg(all(desktop, windows))]
    encrypted::attach(reader, &env);
    let host = reader.host();
    ui.on_close(move || {
        if let Some(reader) = host.upgrade() {
            hide(&reader);
        }
    });
    #[cfg(desktop)]
    {
        ui.set_smime_available(true);
        let env = Rc::clone(&env);
        let host = reader.host();
        ui.on_check_smime(move || {
            if let Some(reader) = host.upgrade() {
                show(&reader, &env.state, &env.runtime, true);
            }
        });
    }
    {
        let env = Rc::clone(&env);
        let host = reader.host();
        ui.on_show(move || {
            let Some(reader) = host.upgrade() else {
                return;
            };
            show(&reader, &env.state, &env.runtime, false);
        });
    }
    let host = reader.host();
    ui.on_save(move || {
        let Some(shown) = with_source(host.key(), |s| s.shown.clone()).flatten() else {
            return;
        };
        let Some(core) = env
            .state
            .borrow()
            .core
            .as_ref()
            .map(CoreMailSource::account_preferences_core)
        else {
            return;
        };
        let window = host.clone();
        let (subject, bytes) = shown;
        let request = export(Arc::clone(&env.documents), core, subject, bytes);
        documents::run_request(&env.runtime, request, move |saved| {
            if let (Err(error), Some(reader)) = (saved, window.upgrade()) {
                reader
                    .app()
                    .set_render_status(UiMessage::failed("Could not save the message: {}", error));
            }
        });
    });
}

/// Save the original of the message with `subject` where the user picks.
/// Says whether they picked a place.
pub(super) fn export(
    documents: Arc<dyn documents::DocumentProvider>,
    core: Arc<flectar_mail_core::Core>,
    subject: String,
    bytes: Vec<u8>,
) -> documents::DocumentFuture<bool> {
    Box::pin(async move {
        let file = tempfile::Builder::new()
            .prefix("original-")
            .suffix(".eml")
            .tempfile()
            .map_err(|error| error.to_string())?;
        tokio::fs::write(file.path(), &bytes)
            .await
            .map_err(|error| error.to_string())?;
        let path = file.into_temp_path();
        // Where downloads go, as attachments save.
        let dialog = documents::download_dialog_for(&core).await;
        let saved = documents
            .export_with(path.to_path_buf(), saved_name(&subject), dialog)
            .await;
        drop(path);
        saved
    })
}

/// The reader closed or moved on. A slow fetch would otherwise hold up
/// checks in every other window.
pub(super) fn forget(key: ReaderKey) {
    if let Some(fetch) = SOURCES
        .with(|sources| sources.remove(key))
        .and_then(|s| s.fetch)
    {
        fetch.abort();
    }
}

fn replace(key: ReaderKey, message_id: Option<i64>) -> u64 {
    let asked = request_number(key).wrapping_add(1);
    forget(key);
    SOURCES.with(|sources| {
        sources.set(
            key,
            Source {
                asked,
                message_id,
                ..Default::default()
            },
        );
    });
    asked
}

async fn fetch<T>(
    key: ReaderKey,
    asked: u64,
    task: tokio::task::JoinHandle<flectar_mail_core::error::Result<T>>,
) -> Result<T, String> {
    update_source(key, |s| s.fetch = Some(task.abort_handle()));
    let result = task.await;
    update_source(key, |s| {
        if s.asked == asked {
            s.fetch = None;
        }
    });
    result
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// The file a message with `subject` saves as, named as a message forwarded
/// as a file is.
pub(super) fn saved_name(subject: &str) -> String {
    use flectar_mail_core::mime::{message_file_name, without_bidi_controls};
    let name = message_file_name(&without_bidi_controls(subject));
    documents::safe_name(name.as_deref().unwrap_or("message.eml"), None)
}

enum View {
    Original(Vec<u8>),
    #[cfg(desktop)]
    Signature(Result<Box<flectar_mail_core::smime::Signature>, flectar_mail_core::smime::Failure>),
}

/// Both views use the original of the very same message, including in
/// conversation windows. A signature check never uses the rendered body.
fn show(
    reader: &ReaderRef,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    signature: bool,
) {
    let ui = reader.global::<MessageSource>();
    let key = reader.key();
    let selected =
        crate::reader_host::row(state, key).zip(crate::reader_host::shown_target(state, key));
    let core = state
        .borrow()
        .core
        .as_ref()
        .map(CoreMailSource::account_preferences_core);
    let (Some((row, target)), Some(core)) = (selected, core) else {
        return;
    };
    let (selected_id, subject) = (row.id, row.subject);
    let known_id = match target {
        MailTarget::Message { id, .. } => Some(id),
        _ => None,
    };
    let asked = replace(key, known_id);
    clear(&ui);
    ui.set_smime(signature);
    ui.set_loading(true);
    ui.set_shown(true);
    let host = reader.host();
    let state = Rc::clone(state);
    let runtime = runtime.clone();
    if slint::spawn_local(async move {
        let current = || {
            let reader = host.upgrade()?;
            if request_number(key) != asked
                || crate::reader_host::row(&state, key).map(|row| row.id) != Some(selected_id)
                || (signature && !reader.global::<MessageSource>().get_shown())
            {
                return None;
            }
            if let Some(shown) = crate::reader_host::shown_conversation_message(&state, key)
                && !opened(&reader, shown)
            {
                return None;
            }
            Some(reader)
        };
        // Wait before fetching the message. A queued check should hold no
        // original, and may already have been replaced when its turn comes.
        #[cfg(desktop)]
        let permit = if signature {
            let Some(permit) = smime::wait(
                &runtime,
                &current,
                smime::CHECK_TIMEOUT,
                smime::CHECK_SLOT.acquire(),
            )
            .await
            else {
                return;
            };
            Some(permit.expect("slot never closed"))
        } else {
            None
        };
        if current().is_none() {
            return;
        }
        // A request made while a conversation loads initially names just
        // the thread. Record the ID before starting the slow server fetch so
        // opening another message can cancel it too.
        let id = if let Some(id) = known_id {
            Ok(id)
        } else {
            let core = Arc::clone(&core);
            let task = runtime.spawn(async move {
                core.get_latest_thread_body(target.thread_id())
                    .await
                    .map(|body| body.id)
            });
            fetch(key, asked, task).await
        };
        let original = match id {
            Ok(id) => {
                if request_number(key) != asked {
                    return;
                }
                update_source(key, |s| s.message_id = Some(id));
                if current().is_none() {
                    return;
                }
                let task = runtime.spawn(async move { core.message_original(id).await });
                fetch(key, asked, task).await
            }
            Err(error) => Err(error),
        };
        let original = match original {
            #[cfg(desktop)]
            Ok(bytes) if signature => {
                if current().is_none() {
                    return;
                }
                let task = runtime.spawn_blocking(move || {
                    // Closing a window cannot interrupt spawn_blocking.
                    let _permit = permit;
                    View::Signature(flectar_mail_core::smime::check(&bytes).map(Box::new))
                });
                let Some(result) =
                    smime::wait(&runtime, &current, smime::CHECK_TIMEOUT, task).await
                else {
                    return;
                };
                result.map_err(|error| error.to_string())
            }
            other => other.map(View::Original),
        };
        let Some(reader) = current() else {
            return;
        };
        let ui = reader.global::<MessageSource>();
        ui.set_loading(false);
        match original {
            #[cfg(desktop)]
            Ok(View::Signature(checked)) => smime::show(&ui, checked),
            Ok(View::Original(bytes)) => {
                let (text, partial) = shown_text(&bytes);
                ui.set_text(text.as_str().into());
                ui.set_partial(partial);
                update_source(key, |s| s.shown = Some((subject.to_string(), bytes)));
            }
            Err(error) => ui.set_error(translated(
                reader.app(),
                &UiMessage::detail("Could not read the message source: {}", error),
            )),
        }
    })
    .is_err()
    {
        reset(&ui);
    }
}

fn reset(ui: &MessageSource<'_>) {
    clear(ui);
    ui.set_shown(false);
}

fn clear(ui: &MessageSource<'_>) {
    ui.set_loading(false);
    ui.set_text(SharedString::default());
    ui.set_error(SharedString::default());
    ui.set_partial(false);
    ui.set_smime(false);
    ui.set_encrypted(Default::default());
    ui.set_report(Default::default());
    ui.set_signed_part(false);
    ui.set_raw_part(false);
}

/// `reader` shows message `id` of its conversation, so the original of
/// another goes. Returns whether what it shows stays.
pub(super) fn opened(reader: &ReaderRef, id: i64) -> bool {
    let stays = SOURCES.with(|sources| {
        sources.with(reader.key(), |source| {
            source
                .and_then(|source| source.message_id)
                .is_none_or(|message_id| message_id == id)
        })
    });
    if !stays {
        hide(reader);
    }
    stays
}

/// Detached windows keep their own rows. Clear private views while the
/// account of each selected row is still known, before removing any tabs.
pub(super) fn account_removed(app: &AppWindow, state: &RefCell<InboxState>, account: i64) {
    crate::reader_host::for_each_reader(app, |reader| {
        if !reader
            .global::<MessageSource>()
            .get_encrypted()
            .phase
            .is_empty()
            && crate::reader_host::row(state, reader.key())
                .is_none_or(|row| row.account_id == account)
        {
            hide(reader);
        }
    });
}

/// Never restore a certificate choice or private text from a hidden
/// window or tab. Other source views keep their usual lifetime.
pub(super) fn leave_private(reader: &ReaderRef) {
    if !reader
        .global::<MessageSource>()
        .get_encrypted()
        .phase
        .is_empty()
    {
        hide(reader);
    }
}

/// Stop showing an original, as when another message opens.
pub(super) fn hide(reader: &ReaderRef) {
    replace(reader.key(), None);
    let ui = reader.global::<MessageSource>();
    reset(&ui);
}

/// A message's bytes as the reader shows them: as text, any bytes that
/// aren't UTF-8 replaced, and only the start of a long message. Returns
/// whether it's only the start.
fn shown_text(bytes: &[u8]) -> (String, bool) {
    let partial = bytes.len() > SHOWN_BYTES;
    let shown = &bytes[..bytes.len().min(SHOWN_BYTES)];
    (String::from_utf8_lossy(shown).into_owned(), partial)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(desktop)]
    #[test]
    fn smime_leaving_mail_or_hiding_a_reader_forgets_private_text() {
        let (inbox, _) = crate::reader_window_tests::inbox_with_events();
        let reader = ReaderRef::main(&inbox.app);
        let ui = reader.global::<MessageSource>();
        let show = || {
            ui.set_shown(true);
            ui.set_encrypted(SmimeReader {
                phase: "read".into(),
                text: "Private".into(),
                ..Default::default()
            });
        };
        show();
        crate::window_controller::minimized_changed(&inbox.app, true);
        assert!(!ui.get_shown() && ui.get_encrypted().text.is_empty());
        crate::window_controller::minimized_changed(&inbox.app, false);
        show();
        crate::mail_view_model::leave_mail(&inbox.app, &mut inbox.state.borrow_mut());
        assert!(!ui.get_shown() && ui.get_encrypted().text.is_empty());
        show();
        let renderer = Rc::new(RefCell::new(GpuEmailRenderer::default()));
        reader_suspended(&reader, &renderer, true, false);
        assert!(!ui.get_shown() && ui.get_encrypted().text.is_empty());

        ui.set_shown(true);
        ui.set_text("Original".into());
        reader_suspended(&reader, &renderer, true, false);
        assert!(ui.get_shown() && ui.get_text() == "Original");
    }

    #[test]
    fn a_long_message_shows_its_start() {
        assert_eq!(
            shown_text(b"Subject: Hi\r\n\r\nBody"),
            ("Subject: Hi\r\n\r\nBody".into(), false)
        );
        let long = vec![b'a'; SHOWN_BYTES + 1];
        let (text, partial) = shown_text(&long);
        assert!(partial);
        assert_eq!(text.len(), SHOWN_BYTES);
        // Bytes that aren't UTF-8 show as replacement characters.
        assert_eq!(shown_text(b"caf\xe9").0, "caf\u{fffd}");
    }

    #[test]
    fn a_message_without_a_subject_saves_as_message() {
        assert_eq!(saved_name("  "), "message.eml");
        assert_eq!(saved_name("\u{202E}"), "message.eml");
        assert_eq!(saved_name(" Invoice "), "Invoice.eml");
    }

    #[test]
    fn a_saved_message_stays_a_message() {
        assert_eq!(saved_name("Re: FT 2026/00123"), "Re FT 2026 00123.eml");
        let long = saved_name(&"\u{1F4C4}".repeat(300));
        assert!(long.len() <= 255 && long.ends_with(".eml"), "{long}");
    }
}
