//! Saving a draft on a JMAP server: the new version first, and then the one
//! before it goes (#1493). See [`draft_versions`] for what an interrupted save
//! leaves behind.

use super::*;
use crate::db::repo::draft_versions;

/// How often an import is tried that the server refuses because its mail
/// changed meanwhile.
const GUARDED_IMPORTS: usize = 3;

/// The Email that an import made.
pub(super) struct NewVersion {
    pub(super) id: String,
    pub(super) blob: Option<String>,
    pub(super) thread: Option<String>,
    /// The date of the draft here whose text it has, when it was made from
    /// that. No earlier save matters any more then.
    pub(super) made_from: Option<i64>,
}

impl NewVersion {
    /// One found on the server, by its id alone. It may be older than the draft.
    pub(super) fn found(id: String) -> Self {
        Self {
            id,
            blob: None,
            thread: None,
            made_from: None,
        }
    }
}

/// A message uploaded to become a version of a draft.
pub(super) struct Upload<'a> {
    pub(super) blob_id: String,
    pub(super) message_id: &'a str,
    pub(super) drafts: &'a str,
    pub(super) asks_receipt: bool,
    /// The state of the server's mail in which it may take the message, after
    /// an import that stopped and that the server may still work on.
    pub(super) if_in_state: Option<String>,
    /// The dates of the versions that such imports make.
    pub(super) earlier: Vec<i64>,
    /// The date of the draft here when the message was made from it.
    pub(super) made_from: i64,
}

/// What became of the version before the one just saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Before {
    Removed,
    /// The server had it no more.
    Gone,
    /// It went out, or waits to, from another of the user's devices, and stays.
    Sent,
}

/// Remove a version of a draft from the server, unless it was sent or another
/// app scheduled it.
pub(super) async fn remove_version(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    email_id: &str,
    drafts: &str,
) -> Result<Before> {
    let there = match super::super::held::standing(ctx, account_id, c, email_id, drafts).await? {
        // Sent from another of the user's devices meanwhile: what went out
        // stays.
        Standing::Sent => return Ok(Before::Sent),
        Standing::Gone => false,
        // Another app scheduled it, and the server sends it whether the Email
        // is there or not (RFC 8621 section 7): it stays, to be seen and
        // cancelled.
        Standing::Scheduled
            if super::super::held::live_submission(c, email_id)
                .await?
                .is_some() =>
        {
            return Ok(Before::Sent);
        }
        Standing::Scheduled => destroy_in_scheduled(c, email_id).await?,
        Standing::Draft => destroy_email(c, email_id).await?,
    };
    Ok(if there { Before::Removed } else { Before::Gone })
}

/// Read a draft's version that another of the user's devices sent or scheduled.
pub(super) async fn read_sent(c: &ConnectedClient, email_id: &str) -> Result<Vec<Email>> {
    let read = fetch_headers(c, &[email_id.to_owned()], &[]).await;
    Ok(read.map_err(client::map_error)?.0)
}

/// Store that version as a message of its own, once no draft here stands for
/// it. A sync that read it while one did left it out, and no later one would
/// read it again.
pub(super) async fn store_sent(
    ctx: &SyncCtx,
    config: &AccountConfig,
    emails: Vec<Email>,
) -> Result<()> {
    persist_emails(ctx, config, emails.into(), false, None, i64::MAX, None).await?;
    Ok(())
}

/// Delete a draft from the server, with the version that an interrupted save
/// of it may have left there. One that went out, or waits to, shows here
/// instead.
pub(super) async fn delete(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let account_id = config.id;
    let known = action.payload["jmapEmailId"].as_str();
    let message_id = action.payload["messageId"].as_str();
    if known.is_none() && message_id.is_none() {
        return Err(CoreError::Jmap(
            "draft deletion has no JMAP Email id".into(),
        ));
    }
    let drafts =
        ensure_role_mailbox(ctx, account_id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
    if let Some(known) = known
        && remove_version(ctx, account_id, c, known, &drafts).await? == Before::Sent
    {
        store_sent(ctx, config, read_sent(c, known).await?).await?;
    }
    if let Some(message_id) = message_id {
        let imported = action.payload["imported"].as_array();
        let imported = imported.into_iter().flatten().filter_map(Value::as_i64);
        let imported = imported.collect::<Vec<_>>();
        for version in made_at(&imported, listed_in_drafts(c, &drafts, message_id).await?) {
            let id = version.clone();
            let shown = ctx
                .db
                .read(move |conn| repo::messages::by_jmap_id(conn, account_id, &id));
            if shown.await?.is_none() {
                remove_version(ctx, account_id, c, &version, &drafts).await?;
            }
        }
    }
    Ok(())
}

/// Those of the Emails that saves here made, by their `dates`.
fn made_at(dates: &[i64], emails: Vec<(String, Option<i64>)>) -> Vec<String> {
    let made = |date: Option<i64>| date.is_some_and(|date| dates.contains(&date));
    let ours = emails.into_iter().filter(|(_, date)| made(*date));
    ours.map(|(id, _)| id).collect()
}

/// The Emails in Drafts with this Message-ID and when each was received, from
/// what each says itself: a server's search may not know a new Email yet.
async fn listed_in_drafts(
    c: &ConnectedClient,
    drafts: &str,
    message_id: &str,
) -> Result<Vec<(String, Option<i64>)>> {
    let limit = max_objects_in_get(c);
    let mut found = Vec::new();
    let mut position = 0;
    loop {
        let at = i32::try_from(position)
            .map_err(|_| CoreError::Jmap("Drafts holds too many messages".into()))?;
        let mut request = c.request();
        request
            .query_email()
            .account_id(&c.account_id)
            .filter(jmap_client::email::query::Filter::in_mailbox(drafts))
            .sort([jmap_client::email::query::Comparator::received_at().descending()])
            .position(at)
            .limit(limit);
        let mut page: QueryResponse = c.send_single(request).await.map_err(client::map_error)?;
        // A server whose most is fewer gives that many and says so.
        let most = page.limit().map_or(limit, |most| most.min(limit));
        let ids = page.take_ids();
        if ids.is_empty() {
            break;
        }
        let ended = ids.len() < most;
        position += ids.len();
        let mut request = c.request();
        request
            .get_email()
            .account_id(&c.account_id)
            .ids(ids)
            .properties([
                EmailProperty::Id,
                EmailProperty::MessageId,
                EmailProperty::ReceivedAt,
            ]);
        let mut emails: EmailGetResponse =
            c.send_single(request).await.map_err(client::map_error)?;
        for email in emails.take_list() {
            let ids = email.message_id().unwrap_or_default();
            let of_the_draft = ids.iter().any(|id| id == message_id);
            // Mail that arrives between two pages shows an Email on both.
            if let Some(id) = email.id().filter(|_| of_the_draft)
                && !found.iter().any(|(known, _)| known == id)
            {
                found.push((id.to_owned(), email.received_at()));
            }
        }
        if ended {
            break;
        }
    }
    Ok(found)
}

/// The Emails in Drafts with this Message-ID, as the server's search knows
/// them.
pub(super) async fn in_drafts_with(
    c: &ConnectedClient,
    drafts: &str,
    message_id: &str,
) -> Result<Vec<String>> {
    let filter = jmap_client::core::query::Filter::and([
        jmap_client::email::query::Filter::in_mailbox(drafts),
        jmap_client::email::query::Filter::header("Message-ID", Some(format!("<{message_id}>"))),
    ]);
    let found = c.email_query(filter).await.map_err(client::map_error)?;
    Ok(found.ids().to_vec())
}

/// The other drafts here that are the same as this one: uploads whose answer
/// was lost left them, and nobody changed any since. The version about to be
/// added takes the place of all of them. When one went out already, from
/// another of the user's devices, a send ends here, and a save leaves it.
pub(super) async fn same_drafts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
    raw: &[u8],
    (drafts, saving): (&str, bool),
) -> Result<Vec<draft_versions::Copy>> {
    let found = ctx
        .db
        .read(move |conn| draft_versions::copies_of(conn, draft_id));
    let mut same = Vec::new();
    for copy in found.await? {
        if ctx.open_drafts.is_open(copy.id) {
            continue;
        }
        match is_same(ctx, config, c, raw, &copy).await {
            Ok(true) => {}
            Ok(false) => continue,
            // Such as when a file of it is gone. It must not stop the save.
            Err(error) => {
                tracing::warn!(account_id = config.id, %error, "a copy of a draft can't be compared, and stays");
                continue;
            }
        }
        if let Some(email) = &copy.email {
            match super::super::held::standing(ctx, config.id, c, email, drafts).await? {
                Standing::Sent if !saving => return Err(second_send(ctx, draft_id, false).await?),
                Standing::Sent | Standing::Scheduled => continue,
                Standing::Draft | Standing::Gone => {}
            }
        }
        same.push(copy);
    }
    Ok(same)
}

/// Whether the copy is the same as the draft, whose message is `raw`: read
/// from what is here when it was saved here, and as the server has it
/// otherwise. What shows here of that one is compared first, so that a copy
/// that differs isn't downloaded at each save.
async fn is_same(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    raw: &[u8],
    copy: &draft_versions::Copy,
) -> Result<bool> {
    let ours = Content::of(raw)?;
    let id = copy.id;
    let theirs = if copy.written_here {
        build_draft_message(ctx, config, c, id).await?.1
    } else {
        let shown = ctx.db.read(move |conn| {
            let row = repo::messages::get_row(conn, id)?;
            let blob = row.and_then(|row| row.jmap_blob_id);
            // The files only once the server listed those of this version.
            let (bcc, files): (String, Option<i64>) = conn.query_row(
                "SELECT bcc_json, IIF(jmap_attachments_blob_id IS jmap_blob_id,
                                      (SELECT COUNT(*) FROM attachments
                                       WHERE message_id = ?1 AND parent_id IS NULL), NULL)
                 FROM messages WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let bcc = serde_json::from_str::<Vec<Address>>(&bcc)?;
            Ok((blob, repo::messages::detail(conn, id)?, bcc, files))
        });
        let (Some(blob), shown, bcc, files) = shown.await? else {
            return Ok(false);
        };
        if !ours.shows_as(&shown)
            || ours.recipients[2] != bcc
            || files.is_some_and(|files| usize::try_from(files) != Ok(ours.files.len()))
        {
            return Ok(false);
        }
        download_message_bounded(c, &blob).await?
    };
    Ok(ours == Content::of(&theirs)?)
}

/// All that someone writes in a message, read the same way from either copy.
#[derive(PartialEq)]
struct Content {
    subject: String,
    from: Option<Address>,
    reply_to: Vec<Address>,
    recipients: [Vec<Address>; 3],
    receipt_to: Vec<Address>,
    importance: Importance,
    answers: Vec<String>,
    text: String,
    html: String,
    files: Vec<File>,
}

#[derive(PartialEq)]
struct File {
    name: Option<String>,
    mime_type: Option<String>,
    inline: bool,
    bytes: Vec<u8>,
}

/// A text with the line ends that servers may change made alike.
fn lines(text: Option<&str>) -> String {
    let text = text.unwrap_or_default().replace("\r\n", "\n");
    text.trim_end().to_owned()
}

impl Content {
    fn of(raw: &[u8]) -> Result<Self> {
        let parsed = crate::mime::parse_message(raw)?;
        let mut html = lines(parsed.html.as_deref());
        let mut files = Vec::new();
        for (place, file) in parsed.attachments.into_iter().enumerate() {
            // Each upload names the pictures in the text anew.
            if let Some(name) = &file.content_id {
                html = html.replace(&format!("cid:{name}"), &format!("cid:{place}"));
            }
            let (bytes, _) = crate::mime::extract_attachment(raw, &file.part_id)?;
            files.push(File {
                name: file.filename,
                mime_type: file.mime_type,
                inline: file.is_inline,
                bytes,
            });
        }
        let headers = parsed.headers;
        Ok(Self {
            subject: headers.subject,
            from: headers.from,
            reply_to: headers.reply_to,
            recipients: [headers.to, headers.cc, headers.bcc],
            receipt_to: headers.receipt_to,
            importance: headers.importance,
            answers: headers.reference_chain,
            text: lines(parsed.text.as_deref()),
            html,
            files,
        })
    }

    /// Whether a copy shows the same here, as far as that is stored: its text
    /// came on its own, and names the pictures as that upload did.
    fn shows_as(&self, shown: &crate::models::MessageDetail) -> bool {
        let without_names = |html: &str| {
            let mut parts = html.split("cid:");
            let mut kept = parts.next().unwrap_or_default().to_owned();
            for part in parts {
                kept.push_str(part.trim_start_matches(|c| c != '"' && c != '\''));
            }
            kept
        };
        self.subject == shown.subject
            && self.recipients[..2] == [shown.to.clone(), shown.cc.clone()]
            && self.text == lines(shown.text_body.as_deref())
            && without_names(&self.html) == without_names(&lines(shown.html_body.as_deref()))
    }
}

/// Drop the save of an agent whose draft the user changed, sent or threw away
/// in another app, and store the draft as the server has it: as the version
/// `found` there, which may replace the one before it, or as its Email is now.
/// A sync leaves a draft with a queued save as it is, so it may have used up
/// that change already, and no later one would read it (#1127). The server is
/// asked before anything changes here, so a failure to read leaves the save for
/// its next try. False, with nothing changed, when the draft isn't an agent's,
/// as after a save of the user here.
pub(super) async fn take_users(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
    found: Option<(String, bool)>,
) -> Result<bool> {
    let known = ctx.db.read(move |conn| {
        Ok(conn
            .query_row(
                "SELECT m.jmap_id FROM agent_drafts d JOIN messages m ON m.id = d.draft_id
                 WHERE d.draft_id = ?1",
                params![draft_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?)
    });
    let Some(known) = known.await? else {
        return Ok(false);
    };
    let version = found.as_ref().map(|(id, _)| id.clone()).or(known);
    let (emails, _) = match &version {
        Some(id) => fetch_headers(c, std::slice::from_ref(id), &[])
            .await
            .map_err(client::map_error)?,
        None => Default::default(),
    };
    // The next try looks for what replaced it.
    if found.is_some() && emails.is_empty() {
        return Err(CoreError::Jmap(
            "the draft changed on the server while it was read".into(),
        ));
    }
    if !crate::sync::drop_agent_save(ctx, draft_id).await? {
        return Ok(false);
    }
    // The save is dropped now: an error must not bring it back for another
    // try, which would upload what is left of the agent's draft here.
    let stored = async {
        if let Some((id, replaces)) = found {
            let theirs = NewVersion::found(id);
            persist_remote_draft(ctx, draft_id, theirs, replaces, Vec::new()).await?;
        }
        if !emails.is_empty() {
            persist_emails(ctx, config, emails.into(), false, None, i64::MAX, None).await?;
            return Ok::<(), CoreError>(());
        }
        let account_id = config.id;
        let open_drafts = ctx.open_drafts.clone();
        let gone = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let (mut threads, mut originals) = (HashSet::new(), Vec::new());
            match version {
                Some(id) => {
                    let gone = vec![id];
                    let (threads, originals) = (&mut threads, &mut originals);
                    delete_destroyed(&tx, &open_drafts, account_id, gone, threads, originals)?;
                }
                // Another message here has what the server has of it.
                None if !repo::actions::has_pending_remote_creation(&tx, draft_id)? => {
                    let row = repo::messages::get_row(&tx, draft_id)?;
                    threads.extend(row.and_then(|row| row.thread_id));
                    if !kept_as_draft(&tx, &open_drafts, draft_id)? {
                        repo::messages::delete(&tx, draft_id)?;
                    }
                }
                // Saved here since: that save goes up.
                None => {}
            }
            for &thread_id in &threads {
                repo::threads::recompute(&tx, thread_id)?;
            }
            tx.commit()?;
            Ok((threads.into_iter().collect::<Vec<_>>(), originals))
        });
        let (threads, originals) = gone.await?;
        publish_changes(ctx, threads, originals).await;
        Ok(())
    };
    if let Err(error) = stored.await {
        tracing::warn!(account_id = config.id, draft_id, %error, "could not store a draft as the server has it");
    }
    Ok(true)
}

/// What Drafts has of a draft besides the version that this device knows.
#[derive(Default)]
pub(super) struct Found {
    pub(super) unknown: Vec<String>,
    /// A version may be missing that a save made whose answer was lost.
    pub(super) missing: bool,
    /// Another app's version is there that `unknown` doesn't have.
    pub(super) anothers: bool,
}

/// The versions of the draft on the server that this device doesn't know:
/// those that saves made whose answer was lost, by the dates that they
/// `noted`, and for the draft of an agent (`any`) also one that another app
/// saved. `known` is the one the draft is linked to. While the server has
/// that, another one is only of interest after an interrupted save.
pub(super) async fn unknown_versions(
    ctx: &SyncCtx,
    (account_id, draft_id): (i64, i64),
    c: &ConnectedClient,
    drafts: &str,
    message_id: &str,
    known: Option<&str>,
    (noted, any): (&[i64], bool),
) -> Result<Found> {
    let interrupted = !noted.is_empty();
    // An ordinary save doesn't go through all of Drafts.
    let listed = if interrupted {
        listed_in_drafts(c, drafts, message_id).await?
    } else {
        let found = in_drafts_with(c, drafts, message_id).await?;
        found.into_iter().map(|id| (id, None)).collect()
    };
    // The save replaces the version it knows, so it adds none.
    if !interrupted && known.is_some_and(|known| listed.iter().any(|(id, _)| id == known)) {
        return Ok(Found::default());
    }
    let there = |date: &i64| listed.iter().any(|(_, received)| received == &Some(*date));
    let missing = !noted.iter().all(there);
    let found = listed.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
    let ours = made_at(noted, listed);
    // Earlier versions that are still to go aren't news.
    let mut unknown = ctx
        .db
        .read(move |conn| {
            let mut unknown = Vec::new();
            for id in found {
                // Nor is one that is another draft here.
                if !draft_versions::is_leaving(conn, account_id, &id, None)?
                    && !draft_versions::is_anothers(conn, account_id, draft_id, &id)?
                {
                    unknown.push(id);
                }
            }
            Ok(unknown)
        })
        .await?;
    unknown.retain(|id| Some(id.as_str()) != known);
    let all = unknown.len();
    unknown.retain(|id| any || ours.contains(id));
    Ok(Found {
        anothers: unknown.len() < all,
        unknown,
        missing,
    })
}

/// Add the uploaded message to Drafts as received at `date`, only in the state
/// `if_in_state` of the server's mail if there is one.
async fn import(
    c: &ConnectedClient,
    upload: &Upload<'_>,
    date: i64,
    if_in_state: Option<&str>,
) -> jmap_client::Result<NewVersion> {
    let mut request = c.request();
    let imports = request.import_email().account_id(&c.account_id);
    if let Some(state) = if_in_state {
        imports.if_in_state(state);
    }
    let import = imports
        .email(upload.blob_id.as_str())
        .mailbox_ids([upload.drafts])
        // A message that asks for a read receipt is marked as answered, so
        // no client sends one for its draft or its sent copy (RFC 3503
        // sections 3.3 and 3.4, RFC 9007).
        .keywords(if upload.asks_receipt {
            vec!["$draft", "$seen", MDN_SENT]
        } else {
            vec!["$draft", "$seen"]
        })
        .received_at(date);
    let create_id = import.create_id();
    let email = c
        .send_single::<EmailImportResponse>(request)
        .await?
        .created(&create_id)?;
    Ok(NewVersion {
        id: email
            .id()
            .ok_or_else(|| jmap_client::Error::Internal("Email/import returned no id".to_owned()))?
            .to_owned(),
        blob: email.blob_id().map(str::to_owned),
        thread: email.thread_id().map(str::to_owned),
        made_from: Some(upload.made_from),
    })
}

/// What became of an uploaded version of a draft.
pub(super) enum Added {
    Version(NewVersion),
    /// The save was cancelled.
    Cancelled,
    /// The server takes no second Email with the Message-ID of the message that
    /// went out. The draft has another one now, and has to be saved with that.
    Apart,
}

/// Make the uploaded message a version of the draft on the server. `replaces`
/// is the version there to remove, if it's one.
pub(super) async fn add_version(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    (action_id, draft_id): (i64, i64),
    upload: &Upload<'_>,
    replaces: Option<&str>,
) -> Result<Added> {
    let date = now_ms() / 1000;
    let noted = ctx
        .db
        .write_durable(move |tx| draft_versions::note_import(tx, action_id, date));
    if !noted.await? {
        return Ok(Added::Cancelled);
    }
    let mut state = upload.if_in_state.clone();
    let mut tries = 0;
    let refused = loop {
        match import(c, upload, date, state.as_deref()).await {
            Ok(new) => return Ok(Added::Version(new)),
            Err(jmap_client::Error::Set(refused)) => break refused,
            // Mail changed since the look at Drafts, maybe by the import that
            // stopped: what that added is older than the draft is now.
            Err(jmap_client::Error::Method(error))
                if state.is_some() && error.p_type == MethodErrorType::StateMismatch =>
            {
                tries += 1;
                state = if tries < GUARDED_IMPORTS {
                    current_email_state(c).await.ok()
                } else {
                    None
                };
                let listed = listed_in_drafts(c, upload.drafts, upload.message_id).await?;
                for late in made_at(&upload.earlier, listed) {
                    let id = late.clone();
                    let anothers = ctx.db.read(move |conn| {
                        draft_versions::is_anothers(conn, account_id, draft_id, &id)
                    });
                    if Some(late.as_str()) != replaces && !anothers.await? {
                        remove_version(ctx, account_id, c, &late, upload.drafts).await?;
                    }
                }
            }
            // The server may have it.
            Err(error) => return Err(client::map_error(error)),
        }
    };
    // Another Email may be the one in the way, such as a copy filed
    // elsewhere. The version before then stays, as its removal helps nothing.
    let in_the_way = |before: &&str| {
        refused.type_ == SetErrorType::AlreadyExists
            && refused.existing_id().is_none_or(|id| id == *before)
    };
    let Some(before) = replaces.filter(in_the_way) else {
        let exists = refused.type_ == SetErrorType::AlreadyExists;
        let apart = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let apart = exists && draft_versions::part_from_sent(&tx, draft_id)?;
            draft_versions::forget_import(&tx, draft_id)?;
            tx.commit()?;
            Ok(apart)
        });
        if apart.await? {
            return Ok(Added::Apart);
        }
        return Err(client::map_error(jmap_client::Error::Set(refused)));
    };
    // A server may allow only one Email with a Message-ID (RFC 8621 section
    // 4.8). For this draft the version before has to go first, then. The
    // draft is only here until the server takes the new one, and stays: a
    // sync that finds the old Email gone has nothing to delete.
    let removed = remove_version(ctx, account_id, c, before, upload.drafts).await?;
    if removed == Before::Sent {
        return Err(client::map_error(jmap_client::Error::Set(refused)));
    }
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            if removed == Before::Gone {
                repo::actions::note_made_anew(&tx, draft_id)?;
            }
            repo::messages::forget_jmap_remote(&tx, draft_id)?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    // Refused again, the note stays with the draft for the next try.
    let new = import(c, upload, date, None).await;
    new.map(Added::Version).map_err(client::map_error)
}

/// An Email that the version just added takes the place of.
pub(super) struct Replaced {
    pub(super) email: String,
    /// The action that removes it.
    pub(super) removal: i64,
    /// It was that of a copy of the draft, not the draft's own.
    pub(super) copy: bool,
}

/// Link the draft to the version just added, and remove the one before it and
/// those of the `copies` that it takes the place of too. Returns what became
/// of the one before, or why it is still there: its removal stays queued then,
/// as that of a copy does. A copy that went out, or waits to, is stored here as
/// a message of its own, and so is the one before if the draft `stays` beside
/// it.
pub(super) async fn replace_version(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
    new: NewVersion,
    copies: Vec<draft_versions::Copy>,
    (drafts, stays): (&str, bool),
) -> Result<Result<Option<Before>>> {
    let account_id = config.id;
    let id = new.id.clone();
    let replaced = match persist_remote_draft(ctx, draft_id, new, true, copies).await {
        Ok(replaced) => replaced,
        Err(error) => {
            // The local draft may have been deleted in the narrow interval
            // after the cancellation check. Do not strand the Email we just
            // created. A draft that is still here finds it on the next try.
            let kept = ctx
                .db
                .read(move |conn| repo::messages::get_row(conn, draft_id));
            if matches!(kept.await, Ok(None)) {
                destroy_email_if_present(c, &id).await?;
            }
            return Err(error);
        }
    };
    let mut before = Ok(None);
    for one in replaced {
        let removed = async {
            let removed = remove_version(ctx, account_id, c, &one.email, drafts).await?;
            if removed == Before::Sent && (one.copy || stays) {
                store_sent(ctx, config, read_sent(c, &one.email).await?).await?;
            }
            Ok::<_, CoreError>(removed)
        };
        let removed = removed.await;
        if removed.is_ok() {
            let action = one.removal;
            ctx.db
                .write(move |conn| repo::actions::set_state(conn, action, "done", None))
                .await?;
        }
        if !one.copy {
            before = removed.map(Some);
        } else if let Err(error) = removed {
            tracing::warn!(account_id, %error, "a copy of a draft stays on the server for now");
        }
    }
    Ok(before)
}

/// Take back the version just added, as the one before it, `before`, is what
/// counts: it went out, or the user took it away in another app.
pub(super) async fn take_back(
    ctx: &SyncCtx,
    c: &ConnectedClient,
    draft_id: i64,
    new: &str,
    before: String,
) -> Result<()> {
    ctx.db
        .write(move |conn| {
            // The text here isn't on the server any more. An agent's gives way.
            conn.execute(
                "UPDATE messages SET internal_date=NULL
                 WHERE id=?1 AND NOT EXISTS (SELECT 1 FROM agent_drafts WHERE draft_id=?1)",
                params![draft_id],
            )?;
            let row = repo::messages::get_row(conn, draft_id)?;
            // A sync since may have added it as a message of its own, which
            // stays. A send finds that it went out on its next try.
            match row {
                Some(row)
                    if draft_versions::is_anothers(conn, row.account_id, draft_id, &before)? =>
                {
                    repo::messages::forget_jmap_remote(conn, draft_id)
                }
                _ => repo::messages::set_jmap_remote(conn, draft_id, &before, None),
            }
        })
        .await?;
    destroy_email_if_present(c, new).await
}
