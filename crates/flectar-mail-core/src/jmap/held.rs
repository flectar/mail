//! Scheduled mail a JMAP server holds and releases at its time (RFC 8621
//! §7, with FUTURERELEASE from RFC 4865), so it goes out with every device
//! off. As in Fastmail's own Scheduled Send, the message waits in the
//! account's Scheduled mailbox, goes to Sent once released, and back to
//! Drafts when cancelled. A server holds a message only into a Scheduled
//! mailbox the account already has, and only as long as its
//! `maxDelayedSend` allows; otherwise the user's devices send it, as for
//! other accounts.
//!
//! Every device of the account shows the message waiting: a pending
//! submission of a message in the Scheduled mailbox becomes a held send on
//! each of them, and any of them cancels it on the server.

use super::client::{self, ConnectedClient};
use super::refused::{self, Refusals};
use super::sync::{
    draft_sending_identity, ensure_role_mailbox, file_sent_email, filing_request,
    finish_sent_locally, map_submission_error, mark_submission_accepted, prepared_email,
    send_action,
};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{AccountConfig, Address as MailAddress, now_ms, roles};
use crate::sync::engine::SyncCtx;
use jmap_client::core::error::MethodErrorType;
use jmap_client::core::get::GetResponse;
use jmap_client::core::response::{
    EmailSetResponse, EmailSubmissionGetResponse, EmailSubmissionSetResponse,
};
use jmap_client::core::set::{SetErrorType, SetObject};
use jmap_client::email_submission::query::Filter;
use jmap_client::email_submission::{Address, UndoStatus};
use jmap_client::mailbox::Role;
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;

/// A wait shorter than this stays with the device: the server's hold is for
/// mail scheduled ahead, not for the seconds of undo send.
pub(crate) const MIN_HOLD_MS: i64 = 2 * 60 * 1000;

/// How much shorter than the server's longest hold a wait has to be.
const HOLD_MARGIN_SECS: i64 = 60;

/// A release time this far ahead says the server holds the message.
const HELD_SLACK_MS: i64 = 30 * 1000;

/// Whether a server that holds submissions up to `max_delayed_send` seconds
/// can hold a message until `send_at`.
pub(crate) fn can_hold(max_delayed_send: i64, send_at: i64, now: i64) -> bool {
    let wait = send_at - now;
    wait >= MIN_HOLD_MS && wait / 1000 + HOLD_MARGIN_SECS <= max_delayed_send
}

/// How a send action ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Finish {
    /// Sent.
    Done,
    /// It waits: held by the server, or for its time on this device.
    Waiting,
    /// The server's hold was cancelled: the message is a draft again.
    Cancelled,
}

/// How a hold ended that the server did not release, as far as it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// This device cancelled it.
    CancelledHere,
    /// Another device or app cancelled it, and may have sent the message
    /// since, as "Send now" does.
    Cancelled,
    /// The server no longer knows of it. A server may delete a submission
    /// once it went out or was cancelled (RFC 8621 section 7; Cyrus does),
    /// or in time (Stalwart does).
    Forgotten,
}

/// Run a send action: cancel the server's hold on it, hand it to the server
/// to hold, or send it now.
pub(super) async fn send(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<Finish> {
    if action.payload["unsend"].as_bool() == Some(true) {
        return unhold(ctx, config, c, action).await;
    }
    if action.payload["serverHold"].as_bool() == Some(true)
        && let Some(send_at) = action.payload["sendAt"].as_i64()
    {
        return hold(ctx, config, c, action, send_at).await;
    }
    send_action(ctx, config, c, action).await?;
    Ok(Finish::Done)
}

/// What the server says of a submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Submission {
    undo: UndoStatus,
    /// When it was or will be released, in ms.
    send_at: i64,
    email_id: Option<String>,
    pub(super) refused: Refusals,
}

impl Submission {
    /// Reads one with its id. Only its `undoStatus` has to be right: what
    /// becomes of the message depends on it.
    fn read(submission: &serde_json::Value) -> Result<Option<(String, Self)>> {
        let (Some(id), false) = (
            submission["id"].as_str(),
            submission["undoStatus"].is_null(),
        ) else {
            return Ok(None);
        };
        let undo = serde_json::from_value(submission["undoStatus"].clone())
            .map_err(|error| CoreError::Jmap(format!("unknown undoStatus: {error}")))?;
        let send_at = submission["sendAt"]
            .as_str()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map_or(0, |at| at.timestamp().saturating_mul(1000));
        Ok(Some((
            id.to_owned(),
            Self {
                undo,
                send_at,
                email_id: submission["emailId"].as_str().map(str::to_owned),
                refused: Refusals::read(submission),
            },
        )))
    }
}

async fn submissions(c: &ConnectedClient, ids: &[String]) -> Result<HashMap<String, Submission>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut request = c.request();
    request
        .get_email_submission()
        .account_id(&c.account_id)
        .ids(ids.iter().map(String::as_str));
    let response = c
        .send_single::<GetResponse<serde_json::Value>>(request)
        .await
        .map_err(client::map_error)?;
    response
        .list()
        .iter()
        .filter_map(|submission| Submission::read(submission).transpose())
        .collect()
}

/// The submissions of an Email but the cancelled ones, which never went out.
#[derive(Debug, Default)]
pub(super) struct Submitted {
    /// Those that send or sent it.
    pub(super) live: HashMap<String, Submission>,
    /// Those that the server refused to everyone. The Email may be sent again.
    pub(super) refused: HashMap<String, Submission>,
}

pub(super) async fn submitted(c: &ConnectedClient, email_id: &str) -> Result<Submitted> {
    let ids = c
        .email_submission_query(Filter::email_ids([email_id.to_owned()]))
        .await
        .map_err(client::map_error)?
        .ids()
        .to_vec();
    let (refused, live) = submissions(c, &ids)
        .await?
        .into_iter()
        .filter(|(_, submission)| submission.undo != UndoStatus::Canceled)
        .partition(|(_, submission)| submission.refused.everyone);
    Ok(Submitted { live, refused })
}

/// A submission that sends or sent the Email.
pub(super) async fn live_submission(c: &ConnectedClient, email_id: &str) -> Result<Option<String>> {
    Ok(submitted(c, email_id).await?.live.into_keys().next())
}

/// Whether the Email went out though it is still in Scheduled. A final
/// submission can't be cancelled any more, and one may stay pending after its
/// message went out (RFC 8621 section 7).
async fn went_from_scheduled(c: &ConnectedClient, email_id: &str) -> Result<bool> {
    let now = now_ms();
    let live = submitted(c, email_id).await?.live;
    Ok(live
        .values()
        .any(|submission| submission.undo != UndoStatus::Pending || submission.send_at <= now))
}

/// The account's EmailSubmission state, for a submission that must fail if
/// another one was made since (RFC 8620 `ifInState`): two of the user's
/// devices then can't both submit the same Email, nor can a worker beside a
/// request of the one before it that the server still works on. `None` where
/// the server can't tell it.
pub(super) async fn submission_state(c: &ConnectedClient) -> Result<Option<String>> {
    let mut request = c.request();
    request
        .get_email_submission()
        .account_id(&c.account_id)
        .ids(std::iter::empty::<&str>());
    match c.send_single::<EmailSubmissionGetResponse>(request).await {
        Ok(response) => Ok(Some(response.state().to_owned())),
        Err(jmap_client::Error::Method(error))
            if matches!(
                error.error(),
                MethodErrorType::UnknownMethod | MethodErrorType::InvalidArguments
            ) =>
        {
            Ok(None)
        }
        // Unknown for now: the send waits rather than go out unguarded.
        Err(error) => Err(client::map_error(error)),
    }
}

/// Where the server keeps an Email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    /// The ids of its mailboxes.
    mailboxes: Vec<String>,
    /// It has the `$draft` keyword.
    draft: bool,
}

impl Place {
    fn in_mailbox(&self, mailbox: &str) -> bool {
        self.mailboxes.iter().any(|id| id == mailbox)
    }
}

/// Where the server keeps Email `email_id`, `None` once it has none.
pub(super) async fn place(c: &ConnectedClient, email_id: &str) -> Result<Option<Place>> {
    let mut request = c.request();
    request
        .get_email()
        .account_id(&c.account_id)
        .ids([email_id])
        .properties([
            jmap_client::email::Property::Keywords,
            jmap_client::email::Property::MailboxIds,
        ]);
    let mut response = c
        .send_single::<jmap_client::core::response::EmailGetResponse>(request)
        .await
        .map_err(client::map_error)?;
    Ok(response.take_list().first().map(|email| Place {
        mailboxes: email.mailbox_ids().into_iter().map(str::to_owned).collect(),
        draft: email.keywords().contains(&"$draft"),
    }))
}

/// Whether the server has Email `email_id`, and not in Trash.
pub(super) async fn is_kept(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    email_id: &str,
) -> Result<bool> {
    let trash = ctx
        .db
        .read(move |conn| repo::folders::by_jmap_role(conn, account_id, roles::TRASH))
        .await?
        .and_then(|folder| folder.jmap_id);
    Ok(place(c, email_id)
        .await?
        .is_some_and(|place| !trash.is_some_and(|trash| place.in_mailbox(&trash))))
}

/// What the server's Email of a draft says of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// The server has no such Email.
    Gone,
    /// A draft still: in Drafts, or a `$draft` elsewhere. A draft another app
    /// saved without `$draft` is still in Drafts.
    Draft,
    /// It waits in Scheduled (RFC 9979). A server that sends it from there
    /// moves it out, as Cyrus does, or leaves it for [`reconcile`] to file in
    /// Sent, as Stalwart does. Until then its submission shows that it went
    /// out, and it counts as [`Self::Sent`].
    Scheduled,
    /// It left Drafts as no draft: it went out. A submission's
    /// `onSuccessUpdateEmail` moves it out of Drafts and takes its `$draft`
    /// keyword away, and a server may delete the submission itself once the
    /// message went out (RFC 8621 section 7; Cyrus does by default), so this
    /// is what shows that a sent Email was sent.
    Sent,
}

/// Where Email `email_id` stands, against Drafts, `drafts`, and the account's
/// Scheduled mailbox.
pub(super) async fn standing(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    email_id: &str,
    drafts: &str,
) -> Result<Standing> {
    let scheduled = scheduled_mailbox(ctx, account_id).await?;
    Ok(match place(c, email_id).await? {
        None => Standing::Gone,
        Some(place) if place.in_mailbox(drafts) => Standing::Draft,
        Some(place) if scheduled.as_deref().is_some_and(|id| place.in_mailbox(id)) => {
            if went_from_scheduled(c, email_id).await? {
                Standing::Sent
            } else {
                Standing::Scheduled
            }
        }
        Some(place) if place.draft => Standing::Draft,
        // Its submission moved it, and the server refused everyone.
        Some(_) if refused::never_went_out(ctx, account_id, c, email_id).await? => Standing::Draft,
        Some(_) => Standing::Sent,
    })
}

/// The account's Scheduled mailbox on the server, as the last sync found it.
async fn scheduled_mailbox(ctx: &SyncCtx, account_id: i64) -> Result<Option<String>> {
    Ok(ctx
        .db
        .read(move |conn| repo::folders::by_jmap_role(conn, account_id, roles::SCHEDULED))
        .await?
        .and_then(|folder| folder.jmap_id))
}

/// Hand a scheduled message to the server to hold until `send_at`.
async fn hold(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
    send_at: i64,
) -> Result<Finish> {
    let account_id = config.id;
    let action_id = action.id;
    let draft_id = action.payload["draftId"]
        .as_i64()
        .ok_or_else(|| CoreError::Jmap("send action has no draftId".into()))?;
    // It went out at once on an earlier try, and a server may have deleted
    // that submission since (RFC 8621 section 7): what is left files it.
    if action.payload["jmapSubmissionAccepted"].as_bool() == Some(true) {
        let remote_email = prepared_email(ctx, config, c, action, draft_id, true).await?;
        return sent(ctx, config, c, Some(draft_id), &remote_email).await;
    }
    // As the last session said.
    let (scheduled, max_delayed_send) = ctx
        .db
        .read(move |conn| {
            let scheduled = repo::folders::by_jmap_role(conn, account_id, roles::SCHEDULED)?
                .and_then(|folder| folder.jmap_id.map(|remote| (folder.id, remote)));
            let max_delayed_send: i64 = conn.query_row(
                "SELECT jmap_max_delayed_send FROM accounts WHERE id = ?1",
                [account_id],
                |row| row.get(0),
            )?;
            Ok((scheduled, max_delayed_send))
        })
        .await?;
    let Some((scheduled_folder, scheduled)) =
        scheduled.filter(|_| can_hold(max_delayed_send, send_at, now_ms()))
    else {
        return on_device(ctx, action_id, send_at).await;
    };
    let remote_email = prepared_email(ctx, config, c, action, draft_id, false).await?;

    // A lost response must not hand it over twice. The state comes first, so
    // a submission made after this check makes the server refuse this one.
    let state = submission_state(c).await?;
    let before = submitted(c, &remote_email).await?;
    let submission_id = match before.live.into_keys().next() {
        Some(id) => id,
        None => {
            if let Some(refused) = refused::of_earlier_try(action, &before.refused) {
                return Err(refused::nobody(
                    ctx,
                    config,
                    c,
                    (action_id, Some(draft_id)),
                    &remote_email,
                    &refused,
                )
                .await?);
            }
            let (sender, identity_id) = draft_sending_identity(ctx, c, draft_id).await?;
            let recipients = recipients(ctx, draft_id).await?;
            if recipients.is_empty() {
                return Err(CoreError::Jmap(
                    "the scheduled message has no recipients".into(),
                ));
            }
            let known = before.refused.into_keys().collect();
            refused::note_handing_over(ctx, action, &remote_email, known).await?;
            let hold_for = ((send_at - now_ms()) / 1000).max(1);
            let mut request = c.request();
            let set = request.set_email_submission().account_id(&c.account_id);
            if let Some(state) = &state {
                set.if_in_state(state);
            }
            let create_id = set
                .create()
                .email_id(&remote_email)
                .identity_id(identity_id)
                .envelope(
                    Address::new(sender).parameter("HOLDFOR", Some(hold_for.to_string())),
                    recipients,
                )
                .create_id()
                .unwrap_or_else(|| "c0".into());
            // It waits in the Scheduled mailbox, no longer a draft, as in
            // Fastmail's own Scheduled Send: a cancel makes it one again.
            set.arguments()
                .on_success_update_email(&create_id)
                .mailbox_ids([scheduled.clone()])
                .keyword("$draft", false);
            let mut response = c
                .send_single::<EmailSubmissionSetResponse>(request)
                .await
                .map_err(map_submission_error)?;
            match response.created(&create_id) {
                Ok(created) => created
                    .id()
                    .map(str::to_owned)
                    .ok_or_else(|| CoreError::Jmap("EmailSubmission/set returned no id".into()))?,
                // The server would not hold it: this device sends it.
                Err(jmap_client::Error::Set(error))
                    if error.type_ == SetErrorType::InvalidProperties =>
                {
                    tracing::info!(account_id, %error, "the JMAP server would not hold a scheduled message");
                    return on_device(ctx, action_id, send_at).await;
                }
                Err(error) => return Err(map_submission_error(error)),
            }
        }
    };

    // RFC 8621 makes sendAt the release time when the hold took.
    let status = submissions(c, std::slice::from_ref(&submission_id))
        .await?
        .remove(&submission_id);
    let refused = status
        .as_ref()
        .map(|status| status.refused.clone())
        .unwrap_or_default();
    match status {
        // A server checks the recipients when it takes the message, not only
        // when it lets it go.
        Some(status) if status.undo != UndoStatus::Canceled && refused.everyone => {
            Err(refused::nobody(
                ctx,
                config,
                c,
                (action_id, Some(draft_id)),
                &remote_email,
                &refused,
            )
            .await?)
        }
        Some(status)
            if status.undo == UndoStatus::Pending && status.send_at > now_ms() + HELD_SLACK_MS =>
        {
            let thread = ctx
                .db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    repo::actions::hold_on_server(&tx, action_id, &submission_id, &remote_email)?;
                    let thread = move_locally(&tx, draft_id, scheduled_folder)?;
                    tx.commit()?;
                    Ok(thread)
                })
                .await?;
            changed(ctx, action_id, "pending", thread);
            refused::note_some(ctx, action_id, Some(draft_id), refused).await;
            Ok(Finish::Waiting)
        }
        Some(status) if status.undo == UndoStatus::Canceled => Ok(Finish::Cancelled),
        // It went out now: from here no one takes it back or sends it again.
        _ => {
            refused::note_some(ctx, action_id, Some(draft_id), refused).await;
            mark_submission_accepted(ctx, action).await?;
            sent(ctx, config, c, Some(draft_id), &remote_email).await
        }
    }
}

/// The server cannot hold it: this device sends it at its time.
async fn on_device(ctx: &SyncCtx, action_id: i64, send_at: i64) -> Result<Finish> {
    ctx.db
        .write(move |conn| repo::actions::hold_on_device(conn, action_id, send_at))
        .await?;
    Ok(Finish::Waiting)
}

/// Everyone the draft goes to, once each.
async fn recipients(ctx: &SyncCtx, draft_id: i64) -> Result<Vec<String>> {
    ctx.db
        .read(move |conn| {
            let detail = repo::messages::detail(conn, draft_id)?;
            let bcc: String = conn.query_row(
                "SELECT bcc_json FROM messages WHERE id = ?1",
                [draft_id],
                |row| row.get(0),
            )?;
            let bcc = serde_json::from_str::<Vec<MailAddress>>(&bcc)?;
            let mut seen = std::collections::HashSet::new();
            Ok(detail
                .to
                .into_iter()
                .chain(detail.cc)
                .chain(bcc)
                .map(|address| address.email)
                .filter(|email| !email.is_empty() && seen.insert(email.to_lowercase()))
                .collect())
        })
        .await
}

/// Cancel the server's hold: the message is a draft again, in Drafts.
async fn unhold(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    action: &repo::actions::PendingAction,
) -> Result<Finish> {
    let held = &action.payload["jmapHeld"];
    let (Some(submission_id), Some(email_id)) =
        (held["submissionId"].as_str(), held["emailId"].as_str())
    else {
        return Ok(Finish::Cancelled);
    };
    let drafts =
        ensure_role_mailbox(ctx, config.id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
    let mut request = c.request();
    let set = request.set_email_submission().account_id(&c.account_id);
    set.update(submission_id).undo_status(UndoStatus::Canceled);
    // The cancel itself takes it out of Scheduled, as Cyrus lets only a
    // submission do.
    set.arguments()
        .on_success_update_email_id(submission_id)
        .mailbox_ids([drafts])
        .keyword("$draft", true);
    let mut response = c
        .send_single::<EmailSubmissionSetResponse>(request)
        .await
        .map_err(client::map_error)?;
    let ended = match response.updated(submission_id) {
        Ok(_) => Ended::CancelledHere,
        Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => {
            Ended::Forgotten
        }
        // Cancelled already, or too late: the server says which.
        Err(jmap_client::Error::Set(error)) => {
            let status = submissions(c, &[submission_id.to_owned()])
                .await?
                .remove(submission_id);
            let refused = status
                .as_ref()
                .map(|status| status.refused.clone())
                .unwrap_or_default();
            match status.map(|status| status.undo) {
                Some(UndoStatus::Canceled) => Ended::Cancelled,
                None => Ended::Forgotten,
                // Nobody got it, so it is cancelled all the same.
                Some(UndoStatus::Final) if refused.everyone => {
                    refused::nobody(
                        ctx,
                        config,
                        c,
                        (action.id, action.message_id),
                        email_id,
                        &refused,
                    )
                    .await?;
                    return Ok(Finish::Cancelled);
                }
                Some(UndoStatus::Final) => {
                    refused::note_some(ctx, action.id, action.message_id, refused).await;
                    return sent(ctx, config, c, action.message_id, email_id).await;
                }
                Some(UndoStatus::Pending) => {
                    return Err(CoreError::Jmap(format!(
                        "the server would not cancel the scheduled message: {error}"
                    )));
                }
            }
        }
        Err(error) => return Err(client::map_error(error)),
    };
    let send_at = action.payload["sendAt"].as_i64().unwrap_or_default();
    settle(ctx, config, c, action.message_id, email_id, send_at, ended).await
}

/// The server released it: in Sent, no longer a draft.
async fn sent(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: Option<i64>,
    email_id: &str,
) -> Result<Finish> {
    let sent_mailbox =
        ensure_role_mailbox(ctx, config.id, c, roles::SENT, "Sent", Role::Sent).await?;
    file_sent_email(c, email_id, &sent_mailbox).await;
    sent_here(ctx, config, draft_id).await
}

/// Show the draft of a released message as sent.
async fn sent_here(ctx: &SyncCtx, config: &AccountConfig, draft_id: Option<i64>) -> Result<Finish> {
    if let Some(draft_id) = draft_id {
        finish_sent_locally(ctx, config, draft_id).await?;
    }
    Ok(Finish::Done)
}

/// File a held message the server forgot in Sent, once its time came, and
/// say whether that showed it went out. A server that leaves what it sent
/// in Scheduled, as Stalwart does, lets it be filed. One that keeps clients
/// from taking mail out of Scheduled, as Cyrus does, moves what it sends out
/// itself, so what it keeps there and refuses to let go never went out.
async fn released(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    email_id: &str,
) -> Result<bool> {
    let sent_mailbox =
        ensure_role_mailbox(ctx, config.id, c, roles::SENT, "Sent", Role::Sent).await?;
    let request = filing_request(c, email_id, &sent_mailbox);
    let mut response = c
        .send_single::<EmailSetResponse>(request)
        .await
        .map_err(client::map_error)?;
    match response.updated(email_id) {
        Ok(_) => Ok(true),
        Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => Ok(true),
        Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::Forbidden => Ok(false),
        Err(error) => Err(client::map_error(error)),
    }
}

/// Settle a hold the server did not release, by where its message is now.
/// In Drafts, it stays a draft. Still in Scheduled, it went out only if the
/// server forgot the hold, its time came, and the server lets it be filed
/// in Sent (see [`released`]). Anywhere else, it went out, as when another
/// device sent it now instead, unless it is a draft again. Gone, it went out
/// if the server forgot the hold and its time came. One this device
/// cancelled stays a draft.
async fn settle(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: Option<i64>,
    email_id: &str,
    send_at: i64,
    ended: Ended,
) -> Result<Finish> {
    let scheduled = scheduled_mailbox(ctx, config.id).await?;
    let drafts =
        ensure_role_mailbox(ctx, config.id, c, roles::DRAFTS, "Drafts", Role::Drafts).await?;
    let place = match place(c, email_id).await {
        Ok(place) => place,
        // The server has cancelled it, whatever becomes of this question.
        // The cancel itself put the message in Drafts.
        Err(error) if ended == Ended::CancelledHere => {
            tracing::info!(account_id = config.id, %error, "the JMAP server didn't say where a cancelled message is");
            None
        }
        Err(error) => return Err(error),
    };
    let due = ended == Ended::Forgotten && now_ms() >= send_at;
    let went_out = match &place {
        _ if ended == Ended::CancelledHere => false,
        Some(place) if place.in_mailbox(&drafts) => false,
        Some(place) if scheduled.as_deref().is_some_and(|id| place.in_mailbox(id)) => {
            if due && released(ctx, config, c, email_id).await? {
                return sent_here(ctx, config, draft_id).await;
            }
            false
        }
        Some(place) => !place.draft,
        None => due,
    };
    if went_out {
        return sent(ctx, config, c, draft_id, email_id).await;
    }
    back_to_drafts(ctx, config, c, draft_id, email_id, drafts, place).await?;
    Ok(Finish::Cancelled)
}

/// The message is a draft again, in Drafts: where its cancel put it, or
/// where this moves it from `place`. Where the server refuses the move, as
/// Cyrus does for mail in Scheduled once no submission takes it out, the
/// message stays where the server keeps it, here too.
///
/// Returns whether it is one there, or gone.
pub(super) async fn back_to_drafts(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    draft_id: Option<i64>,
    email_id: &str,
    drafts: String,
    place: Option<Place>,
) -> Result<bool> {
    let in_drafts = match place {
        // Gone, so the next sync takes it away here too, or its cancel put it
        // there and the server didn't say more.
        None => true,
        Some(place) if place.draft && place.in_mailbox(&drafts) => true,
        Some(_) => {
            let mut request = c.request();
            request
                .set_email()
                .account_id(&c.account_id)
                .update(email_id)
                .mailbox_ids([drafts])
                .keyword("$draft", true);
            let mut response = c
                .send_single::<EmailSetResponse>(request)
                .await
                .map_err(client::map_error)?;
            match response.updated(email_id) {
                Ok(_) => true,
                Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => {
                    true
                }
                Err(jmap_client::Error::Set(error)) => {
                    tracing::info!(account_id = config.id, %error, "the JMAP server would not move a message whose hold ended to Drafts");
                    false
                }
                Err(error) => return Err(client::map_error(error)),
            }
        }
    };
    let account_id = config.id;
    if in_drafts && let Some(draft_id) = draft_id {
        let thread = ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let thread = show_in_drafts(&tx, account_id, draft_id)?;
                tx.commit()?;
                Ok(thread)
            })
            .await?;
        if let Some(thread) = thread {
            ctx.bus.emit(CoreEvent::MailUpdated {
                thread_ids: vec![thread],
            });
        }
    }
    Ok(in_drafts)
}

/// Show the message as a draft in Drafts, of which nobody was refused any more.
/// Returns its conversation.
pub(super) fn show_in_drafts(
    conn: &rusqlite::Connection,
    account_id: i64,
    draft_id: i64,
) -> Result<Option<i64>> {
    let Some(folder) = repo::folders::by_jmap_role(conn, account_id, roles::DRAFTS)? else {
        return Ok(None);
    };
    conn.execute("UPDATE messages SET is_draft = 1 WHERE id = ?1", [draft_id])?;
    repo::refused_recipients::forget(conn, draft_id)?;
    move_locally(conn, draft_id, folder.id)
}

/// Show the message in `folder` until the next sync says so too. Returns
/// its conversation.
fn move_locally(conn: &rusqlite::Connection, message: i64, folder: i64) -> Result<Option<i64>> {
    let Some(row) = repo::messages::get_row(conn, message)? else {
        return Ok(None);
    };
    conn.execute(
        "UPDATE messages SET folder_id = ?2 WHERE id = ?1",
        params![message, folder],
    )?;
    repo::gmail::set_message_folders(conn, message, &[folder])?;
    if let Some(thread) = row.thread_id {
        repo::threads::recompute(conn, thread)?;
    }
    Ok(row.thread_id)
}

fn changed(ctx: &SyncCtx, action_id: i64, state: &str, thread: Option<i64>) {
    ctx.bus.emit(CoreEvent::ActionState {
        action_id,
        state: state.into(),
        error: None,
    });
    if let Some(thread) = thread {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![thread],
        });
    }
}

/// Follow what the server did with the messages it holds: released,
/// cancelled elsewhere, or new from another device or app. Asks the server
/// only while this device knows of a held message, or the Scheduled mailbox
/// has one.
pub(super) async fn reconcile(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
) -> Result<()> {
    let account_id = config.id;
    let (held, scheduled) = ctx
        .db
        .read(move |conn| {
            let held = repo::actions::held_submissions(conn, account_id)?;
            Ok((held, scheduled(conn, account_id)?))
        })
        .await?;
    if held.is_empty() && scheduled.is_none() {
        return Ok(());
    }
    let mut ids: Vec<String> = held.iter().map(|held| held.submission_id.clone()).collect();
    if scheduled.is_some() {
        let pending = c
            .email_submission_query(Filter::undo_status(UndoStatus::Pending))
            .await
            .map_err(client::map_error)?;
        for id in pending.ids() {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    let statuses = submissions(c, &ids).await?;

    for held in &held {
        // Being cancelled from here.
        if held.unsend {
            continue;
        }
        let status = statuses.get(&held.submission_id);
        let refused = status
            .map(|status| status.refused.clone())
            .unwrap_or_default();
        let ended = match status.map(|status| status.undo) {
            Some(UndoStatus::Pending) if !refused.everyone => continue,
            // Nobody is left whom it could still go to.
            Some(UndoStatus::Pending) => None,
            Some(UndoStatus::Final) => None,
            Some(UndoStatus::Canceled) => Some(Ended::Cancelled),
            None => Some(Ended::Forgotten),
        };
        let end = match ended {
            None if refused.everyone => {
                if let Err(error) = nobody_took(ctx, config, c, held, &refused).await {
                    tracing::warn!(account_id, %error, "could not follow a held JMAP send");
                }
                continue;
            }
            None => {
                refused::note_some(ctx, held.action_id, held.draft_id, refused).await;
                sent(ctx, config, c, held.draft_id, &held.email_id).await
            }
            Some(ended) => {
                settle(
                    ctx,
                    config,
                    c,
                    held.draft_id,
                    &held.email_id,
                    held.send_at,
                    ended,
                )
                .await
            }
        };
        let state = match end {
            Ok(Finish::Done) => "done",
            Ok(_) => "cancelled",
            Err(error) => {
                tracing::warn!(account_id, %error, "could not follow a held JMAP send");
                continue;
            }
        };
        let action_id = held.action_id;
        ctx.db
            .write(move |conn| repo::actions::set_state(conn, action_id, state, None))
            .await?;
        changed(ctx, action_id, state, None);
    }

    // Another device's or app's: the message waits here too.
    let Some(scheduled) = scheduled else {
        return Ok(());
    };
    for (submission_id, status) in statuses {
        if status.undo != UndoStatus::Pending
            || held.iter().any(|held| held.submission_id == submission_id)
        {
            continue;
        }
        let Some(email_id) = status.email_id else {
            continue;
        };
        let send_at = status.send_at;
        let mirrored = ctx
            .db
            .write(move |conn| {
                let Some((message, thread)) = message_in(conn, account_id, &email_id, scheduled)?
                else {
                    return Ok(None);
                };
                let action = repo::actions::mirror_held(
                    conn,
                    account_id,
                    message,
                    thread,
                    send_at,
                    &submission_id,
                    &email_id,
                )?;
                Ok(action.map(|action| (action, thread)))
            })
            .await?;
        if let Some((action, thread)) = mirrored {
            changed(ctx, action, "pending", thread);
        }
    }
    Ok(())
}

/// The server let the message go and refused everyone: its send failed.
async fn nobody_took(
    ctx: &SyncCtx,
    config: &AccountConfig,
    c: &ConnectedClient,
    held: &repo::actions::HeldSubmission,
    refused: &Refusals,
) -> Result<()> {
    let action_id = held.action_id;
    let error = refused::nobody(
        ctx,
        config,
        c,
        (action_id, held.draft_id),
        &held.email_id,
        refused,
    )
    .await?;
    let action = ctx
        .db
        .read(move |conn| repo::actions::get(conn, action_id))
        .await?
        .ok_or_else(|| CoreError::NotFound(format!("action {action_id}")))?;
    crate::queue::fail_action(ctx, &action, &error).await
}

/// The account's folder of scheduled mail, when any is in it.
fn scheduled(conn: &rusqlite::Connection, account_id: i64) -> Result<Option<i64>> {
    Ok(
        repo::folders::by_jmap_role(conn, account_id, roles::SCHEDULED)?
            .map(|folder| folder.id)
            .filter(|folder| holds_mail(conn, *folder).unwrap_or(false)),
    )
}

/// Whether [`reconcile`] has anything to follow.
pub(super) fn follows_any(conn: &rusqlite::Connection, account_id: i64) -> Result<bool> {
    Ok(
        !repo::actions::held_submissions(conn, account_id)?.is_empty()
            || scheduled(conn, account_id)?.is_some(),
    )
}

fn holds_mail(conn: &rusqlite::Connection, folder: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE folder_id = ?1)
             OR EXISTS (SELECT 1 FROM message_folders WHERE folder_id = ?1)",
        params![folder],
        |row| row.get(0),
    )?)
}

/// The local copy of `email_id` in the `folder` mailbox, and its
/// conversation.
fn message_in(
    conn: &rusqlite::Connection,
    account_id: i64,
    email_id: &str,
    folder: i64,
) -> Result<Option<(i64, Option<i64>)>> {
    Ok(conn
        .query_row(
            "SELECT m.id, m.thread_id FROM messages m
             WHERE m.account_id = ?1 AND m.jmap_id = ?2
               AND (m.folder_id = ?3
                    OR EXISTS (SELECT 1 FROM message_folders mf
                               WHERE mf.message_id = m.id AND mf.folder_id = ?3))",
            params![account_id, email_id, folder],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_holds_what_its_longest_hold_covers() {
        let now = 1_000_000_000;
        let day = 86_400_000;
        // Fastmail's Cyrus says 512 days; Stalwart 30 by default.
        assert!(can_hold(512 * 86_400, now + 30 * day, now));
        assert!(can_hold(30 * 86_400, now + 29 * day, now));
        assert!(!can_hold(30 * 86_400, now + 30 * day, now));
        // None, or the seconds of undo send.
        assert!(!can_hold(0, now + day, now));
        assert!(!can_hold(512 * 86_400, now + 20_000, now));
        assert!(can_hold(512 * 86_400, now + MIN_HOLD_MS, now));
    }
}
