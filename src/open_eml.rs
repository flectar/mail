//! "Open message file": a .eml file from the disk, shown and not kept.

use std::{path::Path, sync::Arc};

use chrono::{DateTime, Local};
use flectar_mail_core::mime::{body_text, parse_message};
use slint::ComponentHandle;
use tokio::{io::AsyncReadExt, runtime::Handle};

use crate::{
    AppWindow, OpenedMail, UiMessage,
    calendar_form::attendees_text,
    date_format::{self, DateStyle},
    documents::{DocumentDialog, DocumentFuture, DocumentProvider, run_request},
    ui_message::translated,
};

const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;

/// How much of the text the dialog shows, as of a message's source.
const MAX_SHOWN_BYTES: usize = 512 * 1024;

enum Read {
    Message(Opened),
    NotAMessage,
    TooLarge,
}

struct Opened {
    subject: String,
    from: String,
    to: String,
    sent_ms: Option<i64>,
    text: String,
    attachments: String,
}

pub(crate) fn install(app: &AppWindow, runtime: &Handle, documents: Arc<dyn DocumentProvider>) {
    let (weak, runtime) = (app.as_weak(), runtime.clone());
    app.global::<OpenedMail>().on_choose(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let import = documents.import_with(DocumentDialog {
            title: translated(&app, &UiMessage::plain("Open message file")).to_string(),
            filter: Some((
                translated(&app, &UiMessage::plain("Message files")).to_string(),
                &["eml"],
            )),
            directory: None,
        });
        let request: DocumentFuture<Option<Read>> = Box::pin(async move {
            let Some(file) = import.await? else {
                return Ok(None);
            };
            let raw = read_file(file.path()).await;
            let raw = raw.map_err(|error| error.to_string())?;
            let reading = tokio::task::spawn_blocking(move || read(&raw)).await;
            reading.map(Some).map_err(|error| error.to_string())
        });
        let weak = weak.clone();
        run_request(&runtime, request, move |opened| {
            if let Some(app) = weak.upgrade() {
                show(&app, opened);
            }
        });
    });
}

fn show(app: &AppWindow, opened: Result<Option<Read>, String>) {
    let message = match opened {
        Ok(Some(Read::Message(message))) => message,
        Ok(Some(Read::NotAMessage)) => {
            return crate::undo::tell(app, UiMessage::plain("This file isn't a message."));
        }
        Ok(Some(Read::TooLarge)) => {
            return crate::undo::tell(app, UiMessage::plain("This file is larger than 25 MB."));
        }
        Ok(None) => return,
        Err(error) => {
            let failed = UiMessage::detail("Could not open the message file: {}", error);
            return crate::undo::tell(app, failed);
        }
    };
    let sent = message
        .sent_ms
        .and_then(DateTime::from_timestamp_millis)
        .map(|sent| {
            let sent = sent.with_timezone(&Local).naive_local();
            date_format::current().date_time(DateStyle::Medium, sent)
        });
    let ui = app.global::<OpenedMail>();
    ui.set_subject(message.subject.into());
    ui.set_from(message.from.into());
    ui.set_to(message.to.into());
    ui.set_sent(sent.unwrap_or_default().into());
    ui.set_text(message.text.into());
    ui.set_attachments(message.attachments.into());
    ui.set_open(true);
}

/// The file's bytes, up to one more than [`read`] takes.
async fn read_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .await?;
    Ok(raw)
}

fn read(raw: &[u8]) -> Read {
    if raw.len() > MAX_FILE_BYTES {
        return Read::TooLarge;
    }
    let Ok(body) = parse_message(raw) else {
        return Read::NotAMessage;
    };
    let headers = body.headers;
    // Any text parses, but only a message says who wrote it or when.
    if headers.from.is_none() && headers.date_ms.is_none() {
        return Read::NotAMessage;
    }
    let mut text = body_text(body.text.as_deref(), body.html.as_deref())
        .unwrap_or_default()
        .into_owned();
    text.truncate(text.floor_char_boundary(MAX_SHOWN_BYTES));
    let attachments: Vec<String> = body
        .attachments
        .into_iter()
        .filter_map(|attachment| attachment.filename)
        .collect();
    Read::Message(Opened {
        subject: headers.subject,
        from: attendees_text(headers.from.as_slice()),
        to: attendees_text(&headers.to),
        sent_ms: headers.date_ms,
        text,
        attachments: attachments.join(", "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_file_shows_who_wrote_what() {
        let raw = b"From: Anna <anna@example.com>\r\nTo: ben@example.com\r\n\
            Date: Mon, 2 Mar 2026 10:00:00 +0000\r\nSubject: Offer\r\n\
            Content-Type: text/html\r\n\r\n<p>Hello <b>Ben</b></p>";
        let Read::Message(message) = read(raw) else {
            panic!("it is a message");
        };
        assert_eq!(message.subject, "Offer");
        assert_eq!(message.from, "Anna <anna@example.com>");
        assert_eq!(message.to, "ben@example.com");
        assert_eq!(message.sent_ms, Some(1_772_445_600_000));
        assert_eq!(message.text.trim(), "Hello Ben");
    }

    #[test]
    fn other_and_too_large_files_give_a_reason() {
        assert!(matches!(read(b"%PDF-1.7\n1 0 obj"), Read::NotAMessage));
        assert!(matches!(read(b""), Read::NotAMessage));
        let large = vec![b'a'; MAX_FILE_BYTES + 1];
        assert!(matches!(read(&large), Read::TooLarge));
    }
}
