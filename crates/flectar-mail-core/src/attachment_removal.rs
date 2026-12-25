//! Taking a file out of a message on an IMAP server, which can't change a
//! message: a copy without the file goes into the same folder, and once the
//! server has given that copy back, the original goes to Trash.

use std::ops::Range;

use mail_parser::{Message, MessageParser, MessagePart, MimeHeaders, PartType};
use rusqlite::OptionalExtension;

use crate::{
    Core,
    db::repo::{self, folders::Folder},
    error::{CoreError, Result},
    imap,
    mime::{self, new_message_id},
    models::{ActionKind, ActionTarget, MailProtocol, PerformActionArgs, roles},
    queue::uid_by_message_id,
    sync::engine::{SyncCmd, connect},
};

/// A file that can go out of its message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovableFile {
    pub bytes: u64,
    /// The message is signed, and its signature won't be good afterwards.
    pub signed: bool,
}

/// Where a file is on the server and in its message.
struct Found {
    message_id: i64,
    account_id: i64,
    folder: Folder,
    uid: u32,
    raw: Vec<u8>,
    part: Range<usize>,
    file: RemovableFile,
}

impl Core {
    /// `None` for a file that can't go out on its own: one inside another
    /// file, or of a message that is in Trash or on no IMAP server.
    pub async fn removable_file(&self, attachment_id: i64) -> Result<Option<RemovableFile>> {
        Ok(self.find_file(attachment_id).await?.map(|found| found.file))
    }

    /// Puts `note` in place of the file. A signed message is changed only
    /// with `even_signed`.
    pub async fn remove_file(
        &self,
        attachment_id: i64,
        note: &str,
        even_signed: bool,
    ) -> Result<()> {
        let found = self
            .find_file(attachment_id)
            .await?
            .ok_or_else(|| CoreError::NotFound("attachment".into()))?;
        if found.file.signed && !even_signed {
            return Err(CoreError::Other("the message is signed".into()));
        }
        let account_id = found.account_id;
        let account = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        let domain = account.email.rsplit_once('@').map(|(_, domain)| domain);
        let id = new_message_id(domain.unwrap_or("localhost"));
        let copy = copy_without(&found.raw, found.part.clone(), note, &id)?;

        let mut session = connect(&self.sync_ctx(), &account).await?;
        let put = put_copy(&mut session, &found, &id, &copy).await;
        imap::logout(session).await;
        put?;

        self.perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Messages(vec![found.message_id]),
            params: None,
        })
        .await?;
        self.nudge(Some(found.account_id), || SyncCmd::SyncNow {
            complete: None,
        })
        .await;
        Ok(())
    }

    async fn find_file(&self, attachment_id: i64) -> Result<Option<Found>> {
        let stored = self
            .db
            .read(move |conn| {
                type Row = (i64, Option<String>, Option<String>, i64, i64, i64);
                let row: Option<Row> = conn
                    .query_row(
                        "SELECT a.message_id, a.part_id, a.imap_section, m.account_id, m.folder_id,
                                m.uid
                         FROM attachments a
                         JOIN messages m ON m.id = a.message_id
                         JOIN accounts c ON c.id = m.account_id
                         WHERE a.id = ?1 AND a.parent_id IS NULL AND a.inside_message = 0
                           AND m.is_draft = 0 AND m.folder_id IS NOT NULL AND m.uid > 0
                           AND c.mail_protocol = ?2",
                        rusqlite::params![attachment_id, MailProtocol::Imap],
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((message_id, part_id, section, account_id, folder_id, uid)) = row else {
                    return Ok(None);
                };
                let folder = repo::folders::get(conn, folder_id)?
                    .filter(|folder| folder.role.as_deref() != Some(roles::TRASH));
                Ok(folder.map(|folder| (message_id, part_id, section, account_id, folder, uid)))
            })
            .await?;
        let Some((message_id, part_id, section, account_id, folder, uid)) = stored else {
            return Ok(None);
        };
        let uid = u32::try_from(uid).map_err(|_| CoreError::NotFound("the message".into()))?;
        let raw = self.message_original(message_id).await?;
        let message = MessageParser::default()
            .parse(&raw)
            .ok_or_else(|| CoreError::Mime("unparseable message".into()))?;
        let Some((part, file)) = locate(&message, part_id.as_deref(), section.as_deref()) else {
            return Ok(None);
        };
        drop(message);
        Ok(Some(Found {
            message_id,
            account_id,
            folder,
            uid,
            raw,
            part,
            file,
        }))
    }
}

/// The file's part, by its place among the message's attachments (`part_id`,
/// see [`mime::extract_attachment`]) or by its IMAP section. `None` when a
/// note can't stand in its place.
fn locate(
    message: &Message<'_>,
    part_id: Option<&str>,
    section: Option<&str>,
) -> Option<(Range<usize>, RemovableFile)> {
    let at = match part_id {
        Some(index) => *message.attachments.get(index.parse::<usize>().ok()?)?,
        None => part_at(message, section?)?,
    };
    // The files of an encrypted message are listed from what is inside it, so
    // their places say nothing about the parts of the message as it arrived.
    if message
        .parts
        .iter()
        .any(|part| is_multipart(part, "encrypted"))
    {
        return None;
    }
    // A mail app shows the last version of an alternative that it can, which
    // would be the note, and the parts of a signed message each have their
    // role. The first part is the whole message.
    let holder = message.parts.iter().find(|part| match &part.body {
        PartType::Multipart(parts) => parts.contains(&at),
        _ => false,
    })?;
    if ["alternative", "signed"]
        .iter()
        .any(|kind| is_multipart(holder, kind))
    {
        return None;
    }
    let part = message.parts.get(usize::try_from(at).ok()?)?;
    let file = RemovableFile {
        bytes: part.contents().len() as u64,
        signed: message
            .parts
            .iter()
            .any(|part| is_multipart(part, "signed")),
    };
    Some((part.offset_header as usize..part.offset_end as usize, file))
}

/// The number of the part that `section`, such as `2.1`, names (RFC 9051,
/// section 6.4.5.1).
fn part_at(message: &Message<'_>, section: &str) -> Option<u32> {
    section.split('.').try_fold(0, |at: u32, number| {
        let PartType::Multipart(parts) = &message.parts.get(usize::try_from(at).ok()?)?.body else {
            return None;
        };
        let index = number.parse::<usize>().ok()?.checked_sub(1)?;
        parts.get(index).copied()
    })
}

fn is_multipart(part: &MessagePart<'_>, subtype: &str) -> bool {
    part.content_type().is_some_and(|kind| {
        kind.ctype().eq_ignore_ascii_case("multipart")
            && kind
                .subtype()
                .is_some_and(|found| found.eq_ignore_ascii_case(subtype))
    })
}

/// `raw` with `note` in place of its `part`, as a message of its own: `id` is
/// its Message-ID, and it answers the original, which keeps the two in one
/// conversation. With the same Message-ID, mail apps would take them for one
/// message.
fn copy_without(raw: &[u8], part: Range<usize>, note: &str, id: &str) -> Result<Vec<u8>> {
    let (Some(before), Some(after)) = (raw.get(..part.start), raw.get(part.end..)) else {
        return Err(CoreError::Mime("bad part".into()));
    };
    let headers = mime::parse_header_block(raw)?;
    let references: Vec<_> = headers
        .reference_chain
        .iter()
        .chain(&headers.message_id)
        .map(|id| format!("<{id}>"))
        .collect();
    let mut copy = format!("Message-ID: {id}\r\n");
    if !references.is_empty() {
        copy.push_str(&format!("References: {}\r\n", references.join("\r\n ")));
    }
    let mut copy = copy.into_bytes();
    let mut changed = before.to_vec();
    changed.extend_from_slice(
        b"Content-Type: text/plain; charset=utf-8\r\n\
          Content-Transfer-Encoding: base64\r\n\
          Content-Disposition: inline\r\n\r\n",
    );
    changed.extend_from_slice(mime::base64_lines(note.as_bytes()).as_bytes());
    changed.extend_from_slice(after);
    copy.extend(mime::without_fields(
        &changed,
        &["message-id", "references"],
    ));
    Ok(copy)
}

/// Puts `copy` beside the original, with its flags and date, and reads it
/// back.
async fn put_copy(
    session: &mut imap::Session,
    original: &Found,
    id: &str,
    copy: &[u8],
) -> Result<()> {
    let folder = &original.folder;
    let gone = || CoreError::NotFound("the message on the server".into());
    let selected = imap::select(session, &folder.path).await?;
    if folder.uidvalidity.is_none() || selected.uid_validity != folder.uidvalidity {
        return Err(gone());
    }
    let uid = original.uid.to_string();
    let flags = imap::fetch_flags(session, &uid).await?;
    let (_, flags) = flags.into_iter().next().ok_or_else(gone)?;
    let dates = imap::fetch_internal_dates(session, &uid).await?;
    let options = imap::AppendOptions {
        seen: flags.seen,
        flagged: flags.flagged,
        mdn_sent: flags.mdn_sent,
        internal_date: dates
            .first()
            .and_then(|(_, date)| chrono::DateTime::from_timestamp_millis((*date)?)),
    };
    imap::append_message(session, &folder.path, copy, options).await?;

    // Opened again, as a server may not show the copy in the folder before.
    imap::select(session, &folder.path).await?;
    let lost = || CoreError::Imap("the server doesn't have the changed message".into());
    let uid = uid_by_message_id(session, Some(id))
        .await?
        .ok_or_else(lost)?;
    let kept = imap::fetch_full(session, uid).await?.ok_or_else(lost)?;
    if kept.trim_ascii_end() != copy.trim_ascii_end() {
        return Err(CoreError::Imap(
            "the server changed the message it was given".into(),
        ));
    }
    for keyword in &flags.keywords {
        if let Err(error) = imap::store_flag(session, uid, keyword, true).await {
            tracing::warn!(%error, "a label didn't go to the changed message");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    use super::*;
    use crate::{
        accounts::credentials::{self, DevelopmentFileCredentialStore, Slot},
        config::Paths,
        db::testutil,
        models::ConnectionSecurity,
    };

    const NOTE: &str = "Pièce jointe supprimée : contract.pdf, 12 B";
    const MESSAGE: &str = "Received: from client.example\r\n\
        Message-ID: <1@client.example>\r\n\
        References: <0@client.example>\r\n\
        From: Ana <ana@client.example>\r\n\
        Subject: Contract\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=b\r\n\r\n\
        --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nIt is attached.\r\n\
        --b\r\nContent-Type: application/pdf; name=contract.pdf\r\n\
        Content-Disposition: attachment; filename=contract.pdf\r\n\r\nPDF-CONTRACT\r\n\
        --b\r\nContent-Type: application/pdf; name=prices.pdf\r\n\
        Content-Disposition: attachment; filename=prices.pdf\r\n\r\nPDF-PRICES\r\n\
        --b--\r\n";

    fn parsed(raw: &str) -> Message<'_> {
        MessageParser::default().parse(raw).unwrap()
    }

    fn copy_of(raw: &str) -> String {
        let (part, _) = locate(&parsed(raw), Some("0"), None).unwrap();
        String::from_utf8(copy_without(raw.as_bytes(), part, NOTE, "<2@company.example>").unwrap())
            .unwrap()
    }

    #[test]
    fn the_text_and_other_files_stay() {
        let copy = copy_of(MESSAGE);
        let message = parsed(&copy);
        let texts: Vec<_> = (0..message.text_body_count())
            .filter_map(|index| message.body_text(index))
            .map(|text| text.trim_end().to_owned())
            .collect();
        assert_eq!(texts, ["It is attached.", NOTE]);
        assert!(!copy.contains("PDF-CONTRACT"));

        let files = mime::parse_message(copy.as_bytes()).unwrap().attachments;
        let file = files.iter().find(|file| file.filename.is_some()).unwrap();
        assert_eq!(file.filename.as_deref(), Some("prices.pdf"));
        let (bytes, _) = mime::extract_attachment(copy.as_bytes(), &file.part_id).unwrap();
        assert_eq!(bytes, b"PDF-PRICES");
    }

    #[test]
    fn the_copy_stays_in_the_conversation() {
        let headers = mime::parse_header_block(copy_of(MESSAGE).as_bytes()).unwrap();
        assert_eq!(headers.message_id.as_deref(), Some("2@company.example"));
        assert_eq!(
            headers.reference_chain,
            ["0@client.example", "1@client.example"]
        );
        assert_eq!(headers.subject, "Contract");
    }

    #[test]
    fn a_file_is_found_by_its_section() {
        let message = parsed(MESSAGE);
        let by_index = locate(&message, Some("1"), None).unwrap();
        assert_eq!(locate(&message, None, Some("3")).unwrap(), by_index);
        assert!(MESSAGE[by_index.0].contains("PDF-PRICES"));
        assert_eq!(locate(&message, None, Some("4")), None);
        assert_eq!(locate(&message, None, Some("2.1")), None);
    }

    #[test]
    fn the_note_never_replaces_the_text() {
        let invitation = MESSAGE.replace("multipart/mixed", "multipart/alternative");
        assert_eq!(locate(&parsed(&invitation), Some("0"), None), None);
        let only_a_file = "Content-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename=a.pdf\r\n\r\nPDF";
        assert_eq!(locate(&parsed(only_a_file), Some("0"), None), None);
    }

    #[test]
    fn the_parts_of_an_encrypted_message_stay() {
        let encrypted = format!(
            "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=o\r\n\r\n--o\r\n\
             Content-Type: multipart/encrypted; boundary=e\r\n\r\n--e\r\n\
             Content-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n--e\r\n\
             Content-Type: application/octet-stream\r\n\r\nSECRET\r\n--e--\r\n--o\r\n{}--o--\r\n",
            "Content-Type: application/pdf\r\n\
             Content-Disposition: attachment; filename=list.pdf\r\n\r\nPDF\r\n"
        );
        for index in ["0", "1", "2"] {
            assert_eq!(locate(&parsed(&encrypted), Some(index), None), None);
        }
    }

    /// What the server does with a message it is given.
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        Keeps,
        Refuses,
        Changes,
    }

    /// An IMAP server with MESSAGE as UID 1 of the inbox. Gives the APPEND
    /// commands it got.
    async fn serve(kind: Server) -> (u16, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let appends = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&appends);
        tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(tcp);
            let mut copy = String::new();
            stream.write_all(b"* OK ready\r\n").await.unwrap();
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap() == 0 {
                    return;
                }
                let (tag, command) = line.trim_end().split_once(' ').unwrap();
                let mut done = "OK done";
                let reply = match command {
                    "CAPABILITY" => "* CAPABILITY IMAP4rev1 UIDPLUS\r\n".to_owned(),
                    "UID FETCH 1 (UID FLAGS)" => {
                        "* 1 FETCH (UID 1 FLAGS (\\Seen important))\r\n".to_owned()
                    }
                    "UID FETCH 1 (UID INTERNALDATE)" => {
                        "* 1 FETCH (UID 1 INTERNALDATE \"22-Dec-2026 10:00:00 +0000\")\r\n"
                            .to_owned()
                    }
                    "UID FETCH 2 (UID BODY.PEEK[])" => {
                        format!("* 2 FETCH (UID 2 BODY[] {{{}}}\r\n{copy})\r\n", copy.len())
                    }
                    _ if command.starts_with("UID FETCH 2 ") => {
                        let header = copy.lines().next().unwrap();
                        let length = header.len() + 4;
                        format!(
                            "* 2 FETCH (UID 2 FLAGS () BODY[HEADER.FIELDS (MESSAGE-ID)] \
                             {{{length}}}\r\n{header}\r\n\r\n)\r\n"
                        )
                    }
                    _ if command.starts_with("SELECT ") => {
                        "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n".to_owned()
                    }
                    _ if command.starts_with("UID SEARCH ") => "* SEARCH 2\r\n".to_owned(),
                    _ if command.starts_with("APPEND ") => {
                        seen.lock().unwrap().push(command.to_owned());
                        if kind == Server::Refuses {
                            done = "NO [OVERQUOTA] full";
                        } else {
                            let size = command.rsplit_once('{').unwrap().1;
                            let size: usize = size.trim_end_matches('}').parse().unwrap();
                            stream.write_all(b"+ go ahead\r\n").await.unwrap();
                            let mut literal = vec![0; size + 2];
                            stream.read_exact(&mut literal).await.unwrap();
                            copy = String::from_utf8(literal[..size].to_vec()).unwrap();
                            if kind == Server::Changes {
                                copy = copy.replace("PDF-PRICES", "");
                            }
                        }
                        String::new()
                    }
                    "LOGOUT" => "* BYE\r\n".to_owned(),
                    _ => String::new(),
                };
                let answer = format!("{reply}{tag} {done}\r\n");
                stream.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        (port, appends)
    }

    /// A core with `raw` in the inbox of an account on the server at `port`,
    /// and its message and first file.
    async fn core_with(raw: String, port: u16) -> (tempfile::TempDir, Core, i64, i64) {
        let folder = tempfile::tempdir().unwrap();
        let store = DevelopmentFileCredentialStore::new(folder.path().join("c.json"));
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(folder.path()), Arc::new(store))
                .await
                .unwrap();
        let path = folder.path().join("contract.eml");
        std::fs::write(&path, raw).unwrap();
        let (message_id, file_id) = core
            .db
            .write(move |conn| {
                testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET incoming_host = '127.0.0.1', incoming_port = ?1",
                    [port],
                )?;
                let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
                settings.connection.incoming_security = ConnectionSecurity::None;
                repo::accounts::set_settings(conn, 1, &settings)?;
                conn.execute("UPDATE folders SET uidvalidity = 7", [])?;
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Trash', 'trash')",
                    [],
                )?;
                let (_, id) = testutil::seed_message(conn, "ana@client.example", "Contract", false);
                conn.execute(
                    "UPDATE messages SET uid = 1, raw_path = ?1 WHERE id = ?2",
                    rusqlite::params![path.to_string_lossy(), id],
                )?;
                conn.execute(
                    "INSERT INTO attachments (message_id, part_id, filename)
                     VALUES (?1, '0', 'contract.pdf')",
                    [id],
                )?;
                Ok((id, conn.last_insert_rowid()))
            })
            .await
            .unwrap();
        credentials::store_async(core.credentials.clone(), 1, Slot::Password, "secret".into())
            .await
            .unwrap();
        (folder, core, message_id, file_id)
    }

    async fn folder_of(core: &Core, message_id: i64) -> Option<i64> {
        let row = core
            .db
            .read(move |conn| repo::messages::get_row(conn, message_id));
        row.await.unwrap().unwrap().folder_id
    }

    #[tokio::test]
    async fn the_original_goes_to_trash_once_the_copy_is_there() {
        let (port, appends) = serve(Server::Keeps).await;
        let (_folder, core, message_id, file_id) = core_with(MESSAGE.into(), port).await;
        assert_eq!(
            core.removable_file(file_id).await.unwrap(),
            Some(RemovableFile {
                bytes: 12,
                signed: false
            })
        );
        core.remove_file(file_id, NOTE, false).await.unwrap();
        assert_eq!(folder_of(&core, message_id).await, Some(2));
        let appends = appends.lock().unwrap();
        assert!(
            appends[0].starts_with("APPEND \"INBOX\" (\\Seen) \"22-Dec-2026 10:00:00 +0000\" {"),
            "{appends:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_upload_leaves_the_original() {
        for kind in [Server::Refuses, Server::Changes] {
            let (port, appends) = serve(kind).await;
            let (_folder, core, message_id, file_id) = core_with(MESSAGE.into(), port).await;
            assert!(core.remove_file(file_id, NOTE, false).await.is_err());
            assert_eq!(appends.lock().unwrap().len(), 1);
            assert_eq!(folder_of(&core, message_id).await, Some(1));
        }
    }

    #[tokio::test]
    async fn a_signed_message_asks_first() {
        let signed = format!(
            "Message-ID: <1@client.example>\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/signed; boundary=s\r\n\r\n--s\r\n{}--s\r\n\
             Content-Type: application/pgp-signature\r\n\r\nSIGNATURE\r\n--s--\r\n",
            &MESSAGE[MESSAGE.find("Content-Type").unwrap()..]
        );
        let (port, appends) = serve(Server::Keeps).await;
        let (_folder, core, message_id, file_id) = core_with(signed, port).await;
        assert!(core.removable_file(file_id).await.unwrap().unwrap().signed);
        assert!(core.remove_file(file_id, NOTE, false).await.is_err());
        assert!(appends.lock().unwrap().is_empty());
        core.remove_file(file_id, NOTE, true).await.unwrap();
        assert_eq!(folder_of(&core, message_id).await, Some(2));
    }
}
