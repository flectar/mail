//! "Repair text encoding" in a message's More menu, for one that names the
//! wrong encoding: its text is worked out from its letters and stored so
//! (`Core::repair_text_encoding`). The same place takes it back.

use super::*;
use crate::reader_host::{shown_conversation_message, with_messages};
use flectar_mail_core::models::TextRepair;
use flectar_mail_core::tasks::SpawnTask as _;

struct Env {
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static ENV: RefCell<Option<Rc<Env>>> = const { RefCell::new(None) };
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    ENV.set(Some(Rc::new(Env {
        state: Rc::clone(state),
        runtime: runtime.clone(),
    })));
    attach(&ReaderRef::main(app));
}

/// Repair the message a reader shows, or take that back, from its menu.
pub(super) fn attach(reader: &ReaderRef) {
    let Some(env) = ENV.with_borrow(Clone::clone) else {
        return;
    };
    let host = reader.host();
    reader
        .global::<TextEncoding>()
        .on_change(move || change(&host, &env));
}

/// What the menu offers for the message a reader shows.
pub(super) fn project(reader: &ReaderRef, message: &MailMessage) {
    let ui = reader.global::<TextEncoding>();
    ui.set_offered(message.text_repair != TextRepair::None);
    ui.set_repaired(message.text_repair == TextRepair::Repaired);
}

fn change(host: &ReaderHost, env: &Rc<Env>) {
    let key = host.key();
    let core = env.state.borrow().core.clone();
    let row = crate::reader_host::row(&env.state, key);
    let (Some(reader), Some(core), Some(row), Some(id)) = (
        host.upgrade(),
        core,
        row,
        shown_conversation_message(&env.state, key),
    ) else {
        return;
    };
    let ui = reader.global::<TextEncoding>();
    if ui.get_working() {
        return;
    }
    ui.set_working(true);
    let undo = ui.get_repaired();
    let task = env
        .runtime
        .spawn_task(async move { change_stored(&core, &row, id, undo).await });
    let abort = task.abort_handle();
    let (host, env) = (host.clone(), Rc::clone(env));
    let spawned = slint::spawn_local(async move {
        let result = task.await.unwrap_or_else(|error| Err(error.to_string()));
        let Some(reader) = host.upgrade() else {
            return;
        };
        reader.global::<TextEncoding>().set_working(false);
        let (changed, message) = match result {
            Ok(read) => read,
            Err(error) => {
                crate::undo::tell(
                    reader.app(),
                    UiMessage::detail("Could not show the message: {}", error),
                );
                return;
            }
        };
        if !changed {
            crate::undo::tell(
                reader.app(),
                UiMessage::plain("No better text encoding was found."),
            );
        }
        let Some(message) = message else {
            return;
        };
        with_messages(&env.state, key, |messages| {
            if let Some(kept) = messages.iter_mut().find(|kept| kept.id == message.id) {
                *kept = message;
            }
        });
        if shown_conversation_message(&env.state, key) == Some(id) {
            crate::reader_host::show_again(&reader, &env.state, &env.runtime);
        }
    });
    if spawned.is_err() {
        abort.abort();
        ui.set_working(false);
    }
}

/// Repair message `id` of the conversation `row`, or take that back with
/// `undo`. Returns whether it reads another way now, and the message.
async fn change_stored(
    core: &CoreMailSource,
    row: &MailMessage,
    id: i64,
    undo: bool,
) -> Result<(bool, Option<MailMessage>), String> {
    let mail = core.account_preferences_core();
    let changed = if undo {
        mail.undo_text_encoding_repair(id).await.map(|()| true)
    } else {
        mail.repair_text_encoding(id).await
    };
    let changed = changed.map_err(|error| error.to_string())?;
    let conversation = core.load_conversation(row, Some(id)).await?;
    let mut messages = conversation.messages.into_iter();
    Ok((
        changed,
        messages.find(|message| i64::from(message.id) == id),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flectar_mail_core::config::Paths;
    use flectar_mail_core::mail_import::{
        ChosenFile, Destination, MailImportProgress, MailImportRequest, scan_files,
    };

    const TEXT: &str = "Добрый день! Отправляю вам счёт за январь и прошу подтвердить, что всё в \
                        порядке. Если появятся вопросы, пишите в любое время.";

    /// The message in the reader changes with the repair, and stays so when
    /// its conversation loads again while it's open.
    #[tokio::test]
    async fn a_repaired_message_stays_so_when_its_conversation_loads_again() {
        let dir = tempfile::tempdir().unwrap();
        let source = CoreMailSource::start(
            Paths::for_tests(dir.path()),
            Arc::new(
                flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore::new(
                    dir.path().join("credentials.json"),
                ),
            ),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        )
        .await
        .unwrap();
        let core = source.account_preferences_core();
        // Windows-1251, as the letters of Windows-1252 at the same places.
        let written: Vec<u8> = TEXT
            .chars()
            .map(|letter| match letter {
                'А'..='я' => (letter as u32 - 'А' as u32) as u8 + 0xc0,
                'ё' => 0xb8,
                _ => letter as u8,
            })
            .collect();
        let raw = [
            b"From: Anna <anna@example.ru>\r\nTo: me@example.com\r\nSubject: Bill\r\n\
              Date: Mon, 1 Jan 2001 10:00:00 +0000\r\nMessage-ID: <bill@example.ru>\r\n\
              Content-Type: text/plain; charset=iso-8859-1\r\n\r\n"
                .as_slice(),
            &written,
        ]
        .concat();
        let path = dir.path().join("bill.eml");
        std::fs::write(&path, raw).unwrap();
        let (progress, _) = tokio::sync::watch::channel(MailImportProgress::default());
        core.import_mail(
            MailImportRequest {
                source: scan_files(&[ChosenFile::at(path)]).unwrap(),
                folders: vec![0],
                destination: Destination::Local,
                parent_folder: None,
                loose_folder_name: "Imported".into(),
                own_addresses: Vec::new(),
            },
            progress,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .unwrap();
        let (id, thread) = core
            .db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT id, thread_id FROM messages", [], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                    })?,
                )
            })
            .await
            .unwrap();
        let mut row = crate::mail::fixture_messages().remove(0);
        row.thread_id = Some(thread);
        let shown = |message: &MailMessage| message.text.clone().unwrap_or_default();

        let before = source.load_conversation(&row, Some(id)).await.unwrap();
        assert_eq!(before.messages[0].text_repair, TextRepair::Offered);
        assert!(!shown(&before.messages[0]).contains(TEXT));
        assert!(!before.messages[0].html_part);

        let (changed, message) = change_stored(&source, &row, id, false).await.unwrap();
        let message = message.unwrap();
        assert!(changed);
        assert_eq!(message.text_repair, TextRepair::Repaired);
        assert!(shown(&message).contains(TEXT), "{}", shown(&message));
        // It keeps the margins and the font of plain text.
        assert!(!message.html_part);
        let again = source.load_conversation(&row, Some(id)).await.unwrap();
        assert!(shown(&again.messages[0]).contains(TEXT));
        assert!(!again.messages[0].html_part);

        let (_, message) = change_stored(&source, &row, id, true).await.unwrap();
        let message = message.unwrap();
        assert_eq!(message.text_repair, TextRepair::Offered);
        assert!(!message.html_part);
    }
}
