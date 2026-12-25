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
    /// It is the draft as it is here now, so no earlier save matters any more.
    pub(super) current: bool,
}

impl NewVersion {
    /// One found on the server, by its id alone. It may be older than the draft.
    pub(super) fn found(id: String) -> Self {
        Self {
            id,
            blob: None,
            thread: None,
            current: false,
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
}

/// What became of the version before the one just saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Before {
    Removed,
    /// The server had it no more.
    Gone,
    /// It went out, from another of the user's devices, and stays.
    Sent,
}

/// Remove a version of a draft from the server, unless it was sent.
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
        Standing::Scheduled => destroy_in_scheduled(c, email_id).await?,
        Standing::Draft => destroy_email(c, email_id).await?,
    };
    Ok(if there { Before::Removed } else { Before::Gone })
}

/// Delete a draft from the server, with the version that an interrupted save
/// of it may have left there.
pub(super) async fn delete(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let known = action.payload["jmapEmailId"].as_str();
    let message_id = action.payload["messageId"].as_str();
    if known.is_none() && message_id.is_none() {
        return Err(CoreError::Jmap(
            "draft deletion has no JMAP Email id".into(),
        ));
    }
    let drafts =
        ensure_role_mailbox(ctx, account_id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
    if let Some(known) = known {
        remove_version(ctx, account_id, c, known, &drafts).await?;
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
async fn in_drafts_with(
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
/// added takes the place of all of them.
pub(super) async fn same_drafts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: i64,
    raw: &[u8],
) -> Result<Vec<draft_versions::Copy>> {
    let found = ctx
        .db
        .read(move |conn| draft_versions::copies_of(conn, draft_id));
    let mut same = Vec::new();
    for copy in found.await? {
        if ctx.open_drafts.is_open(copy.id) {
            continue;
        }
        let theirs = match written(ctx, config, c, &copy).await {
            Ok(theirs) => theirs,
            // Such as when a file of it is gone.
            Err(error) => {
                tracing::warn!(account_id = config.id, %error, "a copy of a draft can't be compared, and stays");
                None
            }
        };
        if let Some(theirs) = theirs
            && Content::of(raw)? == Content::of(&theirs)?
        {
            same.push(copy);
        }
    }
    Ok(same)
}

/// The whole message of a copy of a draft: made from what is here when it was
/// saved here, and as the server had it otherwise. None when that isn't on
/// this device, or isn't what shows here.
async fn written(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    copy: &draft_versions::Copy,
) -> Result<Option<Vec<u8>>> {
    let id = copy.id;
    if copy.written_here {
        let (_, raw) = build_draft_message(ctx, config, c, id).await?;
        return Ok(Some(raw));
    }
    let shown = ctx.db.read(move |conn| {
        let row = repo::messages::get_row(conn, id)?;
        let detail = repo::messages::detail(conn, id)?;
        Ok((row.and_then(|row| row.raw_path), detail))
    });
    let (Some(path), shown) = shown.await? else {
        return Ok(None);
    };
    let raw = crate::file_io::read(
        std::path::PathBuf::from(path),
        MAX_JMAP_MESSAGE_BYTES,
        "JMAP message cache",
    )
    .await?;
    let parsed = crate::mime::parse_message(&raw)?;
    let as_shown = parsed.text == shown.text_body
        && parsed.html == shown.html_body
        && parsed.headers.subject == shown.subject
        && parsed.headers.to == shown.to
        && parsed.headers.cc == shown.cc;
    Ok(as_shown.then_some(raw))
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
    text: Option<String>,
    html: Option<String>,
    files: Vec<File>,
}

#[derive(PartialEq)]
struct File {
    name: Option<String>,
    mime_type: Option<String>,
    inline: bool,
    bytes: Vec<u8>,
}

impl Content {
    fn of(raw: &[u8]) -> Result<Self> {
        let parsed = crate::mime::parse_message(raw)?;
        let files = parsed.attachments.into_iter().map(|file| {
            let (bytes, _) = crate::mime::extract_attachment(raw, &file.part_id)?;
            Ok(File {
                name: file.filename,
                mime_type: file.mime_type,
                inline: file.is_inline,
                bytes,
            })
        });
        let files = files.collect::<Result<Vec<_>>>()?;
        let headers = parsed.headers;
        Ok(Self {
            subject: headers.subject,
            from: headers.from,
            reply_to: headers.reply_to,
            recipients: [headers.to, headers.cc, headers.bcc],
            receipt_to: headers.receipt_to,
            importance: headers.importance,
            answers: headers.reference_chain,
            text: parsed.text,
            html: parsed.html,
            files,
        })
    }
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
) -> Result<Vec<String>> {
    let interrupted = !noted.is_empty();
    // An ordinary save doesn't go through all of Drafts.
    let found = if interrupted {
        let listed = listed_in_drafts(c, drafts, message_id).await?;
        match any {
            true => listed.into_iter().map(|(id, _)| id).collect(),
            false => made_at(noted, listed),
        }
    } else {
        in_drafts_with(c, drafts, message_id).await?
    };
    // The save replaces the version it knows, so it adds none.
    if !interrupted && known.is_some_and(|known| found.iter().any(|id| id == known)) {
        return Ok(Vec::new());
    }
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
    Ok(unknown)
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
        current: true,
    })
}

/// Make the uploaded message a version of the draft on the server. `replaces`
/// is the version there to remove, if it's one. `None` when the save `action`
/// was cancelled.
pub(super) async fn add_version(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    (action_id, draft_id): (i64, i64),
    upload: &Upload<'_>,
    replaces: Option<&str>,
) -> Result<Option<NewVersion>> {
    let date = now_ms() / 1000;
    let noted = ctx
        .db
        .write_durable(move |tx| draft_versions::note_import(tx, action_id, date));
    if !noted.await? {
        return Ok(None);
    }
    let mut state = upload.if_in_state.clone();
    let mut tries = 0;
    let refused = loop {
        match import(c, upload, date, state.as_deref()).await {
            Ok(new) => return Ok(Some(new)),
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
        ctx.db
            .write(move |conn| draft_versions::forget_import(conn, draft_id))
            .await?;
        return Err(client::map_error(jmap_client::Error::Set(refused)));
    };
    // A server may allow only one Email with a Message-ID (RFC 8621 section
    // 4.8). For this draft the version before has to go first, then. The
    // draft is only here until the server takes the new one, and stays: a
    // sync that finds the old Email gone has nothing to delete.
    if remove_version(ctx, account_id, c, before, upload.drafts).await? == Before::Sent {
        return Err(client::map_error(jmap_client::Error::Set(refused)));
    }
    ctx.db
        .write(move |conn| repo::messages::forget_jmap_remote(conn, draft_id))
        .await?;
    // Refused again, the note stays with the draft for the next try.
    let new = import(c, upload, date, None).await;
    new.map(Some).map_err(client::map_error)
}

/// An Email that the version just added takes the place of.
pub(super) struct Replaced {
    pub(super) email: String,
    /// The action that removes it.
    pub(super) removal: i64,
    /// It was that of a copy of the draft, not the draft's own.
    pub(super) copy: bool,
}

/// What became of the Emails that a new version took the place of.
pub(super) struct Removal {
    /// The one the draft was linked to, if there was one, or why one of them
    /// is still there: its removal stays queued then.
    pub(super) before: Result<Option<Before>>,
    /// A copy had been sent from another of the user's devices.
    pub(super) copy_went_out: bool,
}

/// Link the draft to the version just added, and remove the one before it and
/// those of the `copies` that it takes the place of too.
pub(super) async fn replace_version(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    draft_id: i64,
    new: NewVersion,
    copies: Vec<draft_versions::Copy>,
    drafts: &str,
) -> Result<Removal> {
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
    let mut removal = Removal {
        before: Ok(None),
        copy_went_out: false,
    };
    for one in replaced {
        match remove_version(ctx, account_id, c, &one.email, drafts).await {
            Ok(removed) => {
                let action = one.removal;
                ctx.db
                    .write(move |conn| repo::actions::set_state(conn, action, "done", None))
                    .await?;
                if one.copy {
                    removal.copy_went_out |= removed == Before::Sent;
                } else if removal.before.is_ok() {
                    removal.before = Ok(Some(removed));
                }
            }
            Err(error) => removal.before = Err(error),
        }
    }
    Ok(removal)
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
