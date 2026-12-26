//! What to do when Gmail has another version of a draft than the one this
//! device uploaded last, as another app changed it.
//!
//! Each edit of a draft gives it a new message on Gmail, so its id tells. An
//! ordinary save or send doesn't ask. A save after a send that was taken back,
//! or after one that failed for good, goes up beside the other version. A
//! scheduled send, and one after such a save, puts that one aside first. So
//! nobody's text is lost, and two drafts never have one Message-ID: once one is
//! sent, the other would count as sent.
//!
//! A send that checks first, as another of the user's devices could have sent
//! the message, ends instead: the other version can be what the user wrote or
//! threw away there. What goes out late can be sent again, and what went out
//! can't be taken back.

use super::*;
use crate::error::{CHANGED_ELSEWHERE, SENT_ALREADY, VERSION_NOT_KEPT};
use sha2::{Digest, Sha256};

/// What a send does when Gmail has another version of its draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Other {
    /// It goes over that one, and doesn't ask.
    GivesWay,
    /// That one becomes a draft of its own first.
    GoesAside,
    /// Nothing goes out, also when the draft is gone there or in Trash. A
    /// device that sends another one's draft as it is asks for that by itself.
    EndsTheSend,
}

/// The message that Gmail has in a draft now, next to the one we uploaded.
enum Version {
    /// Ours, or none was there before. An upload of ours whose answer was lost
    /// is another message with the same text.
    Known,
    /// Ours, in Trash.
    Trashed,
    /// Another app's.
    Theirs { message_id: String, raw: Vec<u8> },
    /// The draft went out as this message.
    Sent(Value),
    /// The draft is another one by now.
    Left,
    /// Gmail has it no more, and it didn't go out.
    Gone,
}

async fn on_gmail(api: &GmailApi, ours: &PreparedDraft) -> Result<Version> {
    let Some(known) = ours.provider_message_id.as_deref() else {
        return Ok(Version::Known);
    };
    let Some(draft_id) = ours.provider_draft_id.as_deref() else {
        // A list of the drafts had another message for it.
        let url = format!("{GMAIL_API}/messages/{}?format=minimal", urlencode(known));
        return match api.get_json(&url, cost::MESSAGES_GET).await {
            Ok(_) => Ok(Version::Known),
            Err(CoreError::NotFound(_)) => Ok(Version::Left),
            Err(error) => Err(error),
        };
    };
    let draft = match api.get_draft(draft_id).await {
        Ok(draft) => draft,
        Err(CoreError::NotFound(_)) => {
            let sent = api
                .find_sent_by_message_id(GMAIL_API, &ours.message_id)
                .await?;
            return Ok(sent.map_or(Version::Gone, Version::Sent));
        }
        Err(error) => return Err(error),
    };
    let message_id = draft
        .pointer("/message/id")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Other("Gmail draft omitted message id".into()))?
        .to_owned();
    if message_id == known {
        let labels = draft.pointer("/message/labelIds").and_then(Value::as_array);
        let trashed = labels.is_some_and(|labels| labels.iter().any(|label| label == "TRASH"));
        return Ok(if trashed {
            Version::Trashed
        } else {
            Version::Known
        });
    }
    let size = draft
        .pointer("/message/sizeEstimate")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    let raw = match api.raw_message_at(GMAIL_API, &message_id, size).await {
        Ok(raw) => raw,
        Err(CoreError::NotFound(_)) => {
            return Err(CoreError::Network(
                "the Gmail draft changed again; waiting to read it".into(),
            ));
        }
        Err(error) => return Err(error),
    };
    if same_draft(&raw, &ours.raw)? {
        return Ok(Version::Known);
    }
    Ok(Version::Theirs { message_id, raw })
}

/// Whether two versions of a draft have the same subject, recipients, text
/// and files. Encryption and a signature differ each time, so such a draft is
/// never the same.
fn same_draft(one: &[u8], other: &[u8]) -> Result<bool> {
    let content = |raw: &[u8]| -> Result<_> {
        let parsed = crate::mime::parse_message(raw)?;
        let trimmed = |text: Option<String>| text.map(|text| text.trim().to_owned());
        let headers = parsed.headers;
        let mut html = trimmed(parsed.html);
        // Each upload names the pictures in the text anew.
        if let Some(html) = &mut html {
            for (number, file) in parsed.attachments.iter().enumerate() {
                if let Some(id) = &file.content_id {
                    *html = html.replace(&format!("cid:{id}"), &format!("cid:{number}"));
                }
            }
        }
        Ok((
            (headers.subject, headers.to, headers.cc, headers.bcc),
            (trimmed(parsed.text), html),
        ))
    };
    let message = |raw| {
        mail_parser::MessageParser::default()
            .parse(raw)
            .ok_or_else(|| CoreError::Mime("unparseable draft".into()))
    };
    let (first, second) = (message(one)?, message(other)?);
    let files = |message: &mail_parser::Message| -> Vec<(Option<String>, Vec<u8>)> {
        use mail_parser::MimeHeaders;
        message
            .attachments()
            .map(|part| {
                let name = part.attachment_name().map(str::to_owned);
                (name, part.contents().to_vec())
            })
            .collect()
    };
    Ok(content(one)? == content(other)? && files(&first) == files(&second))
}

/// Before a save after a send that was taken back or failed. Returns whether
/// the draft is one of its own now, beside another app's version, and so has to
/// be prepared again.
pub(super) async fn before_save(
    ctx: &SyncCtx,
    api: &GmailApi,
    draft_id: i64,
    ours: &PreparedDraft,
) -> Result<bool> {
    let found = on_gmail(api, ours).await?;
    if matches!(found, Version::Known | Version::Trashed | Version::Gone) {
        return Ok(false);
    }
    if set_apart(ctx, draft_id).await? {
        return Ok(true);
    }
    if let Version::Theirs { message_id, raw } = found {
        put_aside(api, draft_id, ours, &message_id, &raw).await?;
    }
    Ok(false)
}

/// Make the draft one of its own, unless a send of it waits. Returns whether
/// it is.
pub(super) async fn set_apart(ctx: &SyncCtx, draft_id: i64) -> Result<bool> {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // While this one waited, sync left the other version out.
            repo::gmail::read_again(&tx, draft_id)?;
            let apart = repo::messages::set_apart_unless_sending(&tx, draft_id)?;
            tx.commit()?;
            Ok(apart)
        })
        .await
}

/// Before a save makes a draft anew that is gone from Gmail, which may have
/// `sent` it. A send of it that waits ends then, and otherwise keeps the
/// Message-ID, by which the other devices know it. Returns whether the draft is
/// one of its own now, and so has to be prepared again.
pub(super) async fn leave_gone(ctx: &SyncCtx, draft_id: i64, sent: bool) -> Result<bool> {
    let left = ctx.db.write(move |conn| {
        let tx = conn.transaction()?;
        if sent {
            // The one that an earlier save made anew is gone as well.
            repo::actions::forget_made_anew(&tx, draft_id)?;
        }
        let ended = match sent {
            true => repo::sent_drafts::end_waiting(&tx, draft_id)?,
            false => None,
        };
        repo::gmail::read_again(&tx, draft_id)?;
        let apart = ended.is_some() || repo::messages::set_apart_unless_sending(&tx, draft_id)?;
        if !apart {
            repo::actions::note_made_anew(&tx, draft_id)?;
        }
        tx.commit()?;
        Ok((ended, apart))
    });
    let (ended, apart) = left.await?;
    if let Some(send) = ended {
        crate::queue::tell_uncertain(ctx, send);
    }
    Ok(apart)
}

/// Before a scheduled send updates its draft, or one after a save that failed
/// or a send that was taken back: another app's version goes up again as a
/// draft of its own. When that fails, so does the send for now, and nothing
/// goes out. With [`Other::EndsTheSend`] the send ends. Returns the message as
/// which the draft went out already.
pub(super) async fn before_send(
    api: &GmailApi,
    action_id: i64,
    draft_id: i64,
    ours: &PreparedDraft,
    other: Other,
) -> Result<Option<Value>> {
    match on_gmail(api, ours).await? {
        Version::Known => {}
        Version::Sent(sent) => return Ok(Some(sent)),
        _ if other == Other::EndsTheSend => {
            return Err(changed_elsewhere(&api.ctx, action_id, draft_id).await?);
        }
        Version::Theirs { message_id, raw } => {
            put_aside(api, draft_id, ours, &message_id, &raw).await?;
        }
        Version::Trashed | Version::Left | Version::Gone => {}
    }
    Ok(None)
}

/// What a send that checks first ends with, as Gmail has no longer the draft
/// that this device knew. The text here stays as a draft of its own.
pub(super) async fn changed_elsewhere(
    ctx: &SyncCtx,
    action_id: i64,
    draft_id: i64,
) -> Result<CoreError> {
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            repo::actions::note_only_here(&tx, draft_id)?;
            repo::actions::set_state(&tx, action_id, "failed", Some(CHANGED_ELSEWHERE))?;
            leave_theirs(&tx, draft_id)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(CoreError::NotSent(CHANGED_ELSEWHERE))
}

/// What a send ends with when the message in Sent with its Message-ID isn't
/// the text here, as Gmail never got that: another app sent the draft as it
/// was there. The text here stays as a draft of its own.
pub(super) async fn sent_without(
    ctx: &SyncCtx,
    action_id: i64,
    draft_id: i64,
    message_id: &str,
) -> Result<Option<CoreError>> {
    let message_id = message_id.to_owned();
    let error = CoreError::SendUncertain(SENT_ALREADY.into());
    let said = error.to_string();
    let without = ctx.db.write(move |conn| {
        let tx = conn.transaction()?;
        if !repo::actions::may_have_newer_text(&tx, draft_id)?
            || repo::sent_drafts::was_handed(&tx, action_id, &message_id)?
        {
            return Ok(false);
        }
        let made_anew = repo::actions::made_anew(&tx, action_id)?;
        repo::actions::fail_uncertain(&tx, action_id, &said)?;
        if made_anew {
            // What Gmail has of the draft since is the text here.
            repo::gmail::read_again(&tx, draft_id)?;
            repo::actions::save_with_new_id(&tx, draft_id)?;
        } else {
            leave_theirs(&tx, draft_id)?;
        }
        tx.commit()?;
        Ok(true)
    });
    Ok(without.await?.then_some(error))
}

/// Make the draft one of its own once its send ended, which its schedule then
/// ends with. The next pass reads what Gmail has.
fn leave_theirs(conn: &rusqlite::Connection, draft_id: i64) -> Result<()> {
    repo::gmail::read_again(conn, draft_id)?;
    repo::messages::set_apart(conn, draft_id)
}

/// Upload `raw`, which Gmail has as `theirs` in the draft of `ours`, as a new
/// draft. The send of the draft notes that, so its next try doesn't again. When
/// Gmail's answer was lost, the Message-ID tells: it comes from what the draft
/// is a copy of.
async fn put_aside(
    api: &GmailApi,
    draft_id: i64,
    ours: &PreparedDraft,
    theirs: &str,
    raw: &[u8],
) -> Result<()> {
    let db = &api.ctx.db;
    let done = db.read(move |conn| repo::actions::put_aside(conn, draft_id));
    if done.await?.as_deref() == Some(theirs) {
        return Ok(());
    }
    let old = ours.message_id.trim_matches(['<', '>']);
    let domain = old
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain);
    let digest = Sha256::digest(format!("{old}\n{theirs}").as_bytes());
    let name = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let message_id = format!("{name}@{domain}");
    if api.has_message(GMAIL_API, &message_id).await? {
        return Ok(());
    }
    let copy = with_message_id(raw, &message_id);
    match api
        .upsert_draft(None, &copy, ours.provider_thread_id.as_deref())
        .await
    {
        Ok(_) => {}
        Err(error) if refused(&error) => {
            tracing::warn!(%error, "Gmail didn't keep another version of a draft");
            return Err(CoreError::NotSent(VERSION_NOT_KEPT));
        }
        Err(error) => return Err(error),
    }
    let theirs = theirs.to_owned();
    db.write(move |conn| repo::actions::note_put_aside(conn, draft_id, &theirs))
        .await
}

/// The message `raw` with another Message-ID.
fn with_message_id(raw: &[u8], message_id: &str) -> Vec<u8> {
    let mut copy = format!("Message-ID: <{message_id}>\r\n").into_bytes();
    let (mut rest, mut dropping) = (raw, false);
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(rest.len(), |at| at + 1);
        let (line, after) = rest.split_at(end);
        if matches!(line, b"\r\n" | b"\n") {
            break;
        }
        // A folded field goes on in lines that start with a space.
        if !matches!(line[0], b' ' | b'\t') {
            const NAME: &[u8] = b"message-id:";
            dropping = line.len() >= NAME.len() && line[..NAME.len()].eq_ignore_ascii_case(NAME);
        }
        if !dropping {
            copy.extend_from_slice(line);
        }
        rest = after;
    }
    copy.extend_from_slice(rest);
    copy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_differs_only_in_its_message_id() {
        let copy = with_message_id(
            b"Subject: Plans\r\nmessage-id:\r\n <old@test.dev>\r\nTo: ann@mail.example\r\n\r\n\
              Message-ID: in the text\r\n",
            "new@test.dev",
        );
        assert_eq!(
            String::from_utf8(copy).unwrap(),
            "Message-ID: <new@test.dev>\r\nSubject: Plans\r\nTo: ann@mail.example\r\n\r\n\
             Message-ID: in the text\r\n"
        );
    }

    #[test]
    fn a_draft_is_the_same_only_with_all_of_its_parts() {
        let draft = |subject: &str, to: &str, text: &str, file: &str| {
            format!(
                "Subject: {subject}\r\nTo: {to}\r\nMIME-Version: 1.0\r\n\
                 Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
                 --b\r\nContent-Type: text/plain\r\n\r\n{text}\r\n\
                 --b\r\nContent-Type: text/csv; name=\"a.csv\"\r\n\
                 Content-Disposition: attachment; filename=\"a.csv\"\r\n\r\n{file}\r\n--b--\r\n"
            )
            .into_bytes()
        };
        let ours = draft("Plans", "ann@mail.example", "Lunch", "1,2");
        let mut dated = b"Date: Mon, 6 Oct 2025 10:00:00 +0000\r\n".to_vec();
        dated.extend_from_slice(&ours);
        assert!(same_draft(&ours, &dated).unwrap());
        for other in [
            draft("Plan", "ann@mail.example", "Lunch", "1,2"),
            draft("Plans", "bob@mail.example", "Lunch", "1,2"),
            draft("Plans", "ann@mail.example", "Dinner", "1,2"),
            draft("Plans", "ann@mail.example", "Lunch", "1,3"),
        ] {
            assert!(!same_draft(&ours, &other).unwrap());
        }
    }

    /// Each upload gives the picture a new Content-ID.
    #[test]
    fn a_draft_with_a_picture_is_the_same_in_the_next_upload() {
        let draft = |picture: &str| {
            let html =
                format!("<p>Lunch</p><img src=\"data:image/png;base64,{picture}\"><p>Bye</p>");
            let outgoing = crate::mime::OutgoingMessage {
                from: crate::models::Address {
                    name: None,
                    email: "me@test.dev".into(),
                },
                reply_to: None,
                to: &[],
                cc: &[],
                bcc: &[],
                subject: "Plans",
                body_text: "Lunch",
                body_html: Some(&html),
                in_reply_to: None,
                references: &[],
                message_id: Some("plans@test.dev"),
                message_id_domain: "test.dev",
                attachments: Vec::new(),
                receipt_to: &[],
                importance: Default::default(),
            };
            crate::mime::build_message_owned(outgoing).unwrap().1
        };
        let first = draft("AQID");
        assert!(String::from_utf8_lossy(&first).contains("cid:img1."));
        assert!(same_draft(&first, &draft("AQID")).unwrap());
        assert!(!same_draft(&first, &draft("AQIE")).unwrap());
    }
}
