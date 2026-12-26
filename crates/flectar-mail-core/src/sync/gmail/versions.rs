//! What to do when Gmail has another version of a draft than the one this
//! device uploaded last, as another app changed it.
//!
//! Each edit of a draft gives it a new message on Gmail, so its id tells. An
//! ordinary save doesn't ask. A save after a send that was taken back, or
//! after one that failed for good, goes up beside the other version, and a
//! scheduled send puts that one aside first. So nobody's text is lost, and
//! two drafts never have one Message-ID: once one is sent, the other would
//! count as sent.

use super::*;
use sha2::{Digest, Sha256};

/// The message that Gmail has in a draft now, next to the one we uploaded.
enum Version {
    /// Ours, or none to compare.
    Known,
    /// Our own text in an upload whose answer was lost.
    Lost(Value),
    /// Another app's.
    Theirs { message_id: String, raw: Vec<u8> },
    /// The draft went out, or is another one by now.
    Left,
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
            return Ok(match sent {
                Some(_) => Version::Left,
                None => Version::Known,
            });
        }
        Err(error) => return Err(error),
    };
    let message_id = draft
        .pointer("/message/id")
        .and_then(Value::as_str)
        .ok_or_else(|| CoreError::Other("Gmail draft omitted message id".into()))?
        .to_owned();
    if message_id == known {
        return Ok(Version::Known);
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
        return Ok(Version::Lost(draft));
    }
    Ok(Version::Theirs { message_id, raw })
}

/// Whether two versions of a draft have the same subject, recipients, text
/// and files.
fn same_draft(one: &[u8], other: &[u8]) -> Result<bool> {
    let content = |raw: &[u8]| -> Result<_> {
        let parsed = crate::mime::parse_message(raw)?;
        let trimmed = |text: Option<String>| text.map(|text| text.trim().to_owned());
        let headers = parsed.headers;
        Ok((
            (headers.subject, headers.to, headers.cc, headers.bcc),
            (trimmed(parsed.text), trimmed(parsed.html)),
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

/// Before a save after a send that was taken back or failed: what it has to
/// do about another app's version.
pub(super) enum Save {
    /// Upload it.
    Upload,
    /// Prepare it again, as it is a draft of its own now.
    Apart,
    /// Gmail has it already.
    There(Value),
}

pub(super) async fn before_save(
    ctx: &SyncCtx,
    api: &GmailApi,
    draft_id: i64,
    ours: &PreparedDraft,
) -> Result<Save> {
    let found = match on_gmail(api, ours).await? {
        Version::Known => return Ok(Save::Upload),
        Version::Lost(draft) => return Ok(Save::There(draft)),
        found => found,
    };
    // The other devices find a scheduled message by its Message-ID.
    let named = ctx
        .db
        .read(move |conn| repo::actions::send_waits(conn, draft_id))
        .await?;
    if named {
        if let Version::Theirs { message_id, raw } = found {
            put_aside(api, ours, &message_id, &raw).await?;
        }
        return Ok(Save::Upload);
    }
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            // While this one waited, sync left the other version out.
            repo::gmail::read_again(&tx, draft_id)?;
            repo::messages::set_apart(&tx, draft_id)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(Save::Apart)
}

/// Before a scheduled send updates its draft: another app's version goes up
/// again as a draft of its own. When that fails, so does the send for now, and
/// nothing goes out.
pub(super) async fn before_scheduled_send(api: &GmailApi, ours: &PreparedDraft) -> Result<()> {
    if let Version::Theirs { message_id, raw } = on_gmail(api, ours).await? {
        put_aside(api, ours, &message_id, &raw).await?;
    }
    Ok(())
}

/// Upload `raw`, which Gmail has as `theirs` in the draft of `ours`, as a new
/// draft. Its Message-ID comes from what it is a copy of, so a second try
/// finds the first.
async fn put_aside(api: &GmailApi, ours: &PreparedDraft, theirs: &str, raw: &[u8]) -> Result<()> {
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
    api.upsert_draft(None, &copy, ours.provider_thread_id.as_deref())
        .await?;
    Ok(())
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
}
