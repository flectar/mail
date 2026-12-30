//! Pending-action executor. Local mutations already happened optimistically
//! when the action was enqueued (see Core::perform_action); this module
//! replays the intent against the server, in order, when connected. For mail
//! that exists only on this device, the queued change is already the result,
//! and only deletions have work left to finish.

use crate::archive_by_date;
use crate::db::repo;
use crate::db::repo::sent_drafts::ServerDraft;
use crate::error::{CoreError, Result};
use crate::events::{ChangeFailure, CoreEvent};
use crate::imap::{self, Session};
use crate::models::*;
use crate::smtp;
use crate::sync::engine::SyncCtx;
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use tokio::time::{Duration, Instant};

pub(crate) mod arrived;
pub(crate) mod batch;
mod exchange_changes;
mod imap_changes;
mod why;

pub(crate) const MAX_ATTEMPTS: i64 = 8;
const MAX_ACTIONS_PER_SLICE: i64 = 20;
/// The wait before a send goes again whose connection opened and then failed.
const OFFLINE_SEND_RETRY_DELAY: Duration = Duration::from_secs(30);
pub(crate) const MAX_SLICE_DURATION: Duration = Duration::from_secs(2);
/// How long an action waits when the server asked to slow down without
/// saying for how long. The account's own backoff decides when it asks again.
const RATE_LIMITED_ACTION_DELAY: Duration = Duration::from_secs(60);
/// How long mail waits after Microsoft 365 stopped an account sending for
/// refused sends as a shared mailbox. Microsoft doesn't say for how long.
const SEND_AS_THROTTLE_WAIT: Duration = Duration::from_secs(15 * 60);

/// The server asked to wait before the actions `ids` could run, with `error`.
/// They keep their attempts and run once the wait is over, at the time
/// returned.
pub(crate) async fn defer_limited(ctx: &SyncCtx, ids: &[i64], error: &CoreError) -> Result<i64> {
    let wait = match error {
        CoreError::RateLimited {
            retry_after: Some(wait),
            ..
        } => (*wait).min(crate::sync::pacing::NAMED_MOST),
        _ => RATE_LIMITED_ACTION_DELAY,
    };
    let retry_at = now_ms().saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX));
    let message = error.to_string();
    let saved = message.clone();
    note_each(ctx, ids, move |conn, id| {
        // A limit can also come as a gateway's 5xx answer.
        repo::actions::note_may_have_run(conn, id)?;
        repo::actions::defer_offline(conn, id, retry_at, &saved)
    })
    .await?;
    // Nothing waits to hear of actions that go out together.
    if let [action_id] = *ids {
        ctx.bus.emit(CoreEvent::ActionState {
            action_id,
            state: "retrying".into(),
            error: Some(message),
        });
    }
    Ok(retry_at)
}

/// Run `note` on each of the actions `ids`, a transaction for some at a time.
pub(crate) async fn note_each(
    ctx: &SyncCtx,
    ids: &[i64],
    note: impl Fn(&rusqlite::Connection, i64) -> Result<()> + Clone + Send + 'static,
) -> Result<()> {
    for ids in ids.chunks(crate::CHANGES_AT_ONCE) {
        let (ids, note) = (ids.to_vec(), note.clone());
        ctx.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                for id in ids {
                    note(&tx, id)?;
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
    }
    Ok(())
}

/// Whether the server may have made a change whose try ended with `error`. It
/// can't have when no connection came about, nor when its answer says no to
/// this very change. Anything else can also be a change that went through and
/// lost its answer. `Offline` counts as that, as Gmail's timeouts read so too.
pub(crate) fn may_have_run(error: &CoreError) -> bool {
    !matches!(
        error,
        CoreError::NotConnected(_)
            | CoreError::NeedsReauth
            | CoreError::Auth(_)
            | CoreError::NotFound(_)
            | CoreError::NotAllowed(_)
            | CoreError::ScheduledElsewhere
            | CoreError::NotSent(_)
            | CoreError::RecipientsRefused(_)
            | CoreError::ImapRefused(_)
            | CoreError::JmapRefused(_)
            | CoreError::ExchangeRefused(_)
    )
}

/// Tell the UI why each Empty Trash in `ended` did not run (see
/// [`repo::actions::end_empty_trash_for_arrival`]).
pub(crate) fn tell_ended(bus: &crate::events::EventBus, ended: Vec<i64>) {
    for action_id in ended {
        bus.emit(CoreEvent::ActionState {
            action_id,
            state: "failed".into(),
            error: Some(repo::actions::TRASH_GREW.into()),
        });
        bus.emit(CoreEvent::ChangeFailed {
            action_id,
            why: ChangeFailure::TrashGrew,
        });
    }
}

/// Outcome of one fair pending-action execution slice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ActionSliceResult {
    /// Actions atomically claimed and attempted during this slice.
    pub processed: usize,
    /// More IMAP/SMTP actions are ready now; the caller should schedule another
    /// slice without waiting for the normal sync interval.
    pub due_remaining: bool,
}

/// Where queued actions are carried out.
enum ActionTarget<'a> {
    /// The account's IMAP mailbox.
    Imap(&'a AccountConfig, &'a mut Session),
    /// The account's Exchange mailbox, over its web services.
    Exchange(&'a AccountConfig, &'a crate::sync::exchange::Mailbox),
    /// The SMTP submission worker, which only sends.
    Submission(&'a AccountConfig),
    /// Mail that exists only on this device.
    Device,
}

pub async fn execute_due(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
) -> Result<ActionSliceResult> {
    imap_changes::execute(ctx, config, session).await
}

/// Whether [`execute_due`] has anything to do for the account by now.
pub(crate) fn any_due(conn: &rusqlite::Connection, account_id: i64) -> Result<bool> {
    Ok(archive_by_date::any_waits(conn, account_id)?
        || repo::actions::has_due_except_send(conn, account_id, now_ms())?)
}

/// Carry out the due actions of an Exchange account, but its sends, which
/// its submission worker makes.
///
/// `misplaced` is set, also when this fails, if mail wasn't where it was
/// looked for, so that only a sync of its folders shows where it is.
pub(crate) async fn execute_due_on_exchange(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &crate::sync::exchange::Mailbox,
    misplaced: &mut bool,
) -> Result<ActionSliceResult> {
    exchange_changes::execute(ctx, config, client, misplaced).await
}

/// Complete the due actions of an account whose mail exists only on this
/// device. Nothing here contacts a server.
pub async fn execute_due_on_device(ctx: &SyncCtx, account_id: i64) -> Result<ActionSliceResult> {
    let due = ctx
        .db
        .read(move |conn| {
            repo::actions::due_except_send(conn, account_id, now_ms(), MAX_ACTIONS_PER_SLICE)
        })
        .await?;
    let ends = Instant::now() + MAX_SLICE_DURATION;
    let ran = execute_actions(ctx, account_id, ActionTarget::Device, due, ends).await?;
    turn_over(ctx, account_id, ran.processed).await
}

/// What a turn did that `processed` so many of the account's actions.
async fn turn_over(ctx: &SyncCtx, account_id: i64, processed: usize) -> Result<ActionSliceResult> {
    let due_remaining = ctx
        .db
        .read(move |conn| repo::actions::has_due_except_send(conn, account_id, now_ms()))
        .await?;
    Ok(ActionSliceResult {
        processed,
        due_remaining,
    })
}

/// Execute SMTP, EWS and Graph submissions independently of mailbox sync.
/// IMAP filing is a separate action after SMTP accepts the message.
/// EWS and Graph file the sent copy on the server.
pub async fn execute_due_sends(ctx: &SyncCtx, config: &AccountConfig) -> Result<ActionSliceResult> {
    let account_id = config.id;
    let due = ctx
        .db
        .read(move |conn| {
            repo::actions::due_sends(conn, account_id, now_ms(), MAX_ACTIONS_PER_SLICE)
        })
        .await?;
    let ends = Instant::now() + MAX_SLICE_DURATION;
    let target = ActionTarget::Submission(config);
    let result = execute_actions(ctx, account_id, target, due, ends).await?;
    let due_remaining = ctx
        .db
        .read(move |conn| repo::actions::has_due_sends(conn, account_id, now_ms()))
        .await?;
    Ok(ActionSliceResult {
        due_remaining,
        ..result
    })
}

async fn execute_actions(
    ctx: &SyncCtx,
    account_id: i64,
    mut target: ActionTarget<'_>,
    due: Vec<repo::actions::PendingAction>,
    ends: Instant,
) -> Result<ActionSliceResult> {
    let mut processed = 0;

    for action in due {
        // This is a cooperative budget: never abandon an action midway through
        // an IMAP/SMTP command, but do not start another after the slice expires.
        if Instant::now() >= ends {
            break;
        }

        let action_id = action.id;
        // Atomic claim: if undo/cancel got here first, skip.
        let claimed = ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let claimed = repo::actions::claim(&tx, action_id)?;
                tx.commit()?;
                Ok(claimed)
            })
            .await?;
        let Some(ended) = claimed else {
            continue;
        };
        tell_ended(&ctx.bus, ended);
        processed += 1;

        let outcome = execute_one(ctx, &mut target, &action).await;
        if action.kind == "send" && !matches!(&outcome, Err(e) if e.never_connected()) {
            ctx.pace.account(account_id).forget_send(action_id);
        }
        match outcome {
            Ok(()) => {
                ctx.db
                    .write(move |conn| repo::actions::set_state(conn, action_id, "done", None))
                    .await?;
                ctx.bus.emit(CoreEvent::ActionState {
                    action_id,
                    state: "done".into(),
                    error: None,
                });
            }
            Err(e @ (CoreError::NeedsReauth | CoreError::Auth(_))) => {
                // Leave pending; the actor will pause on reauth. Log the real
                // cause: for SMTP this is usually the mail host rejecting auth
                // (e.g. Office365 tenants disable SMTP AUTH by default), which
                // was previously silent and looked like a stuck "Sending…".
                tracing::warn!(
                    account_id, action_id, kind = %action.kind, error = %e,
                    "action needs auth; pausing (check mail-host auth / SMTP AUTH enabled)",
                );
                // The optimistic local mutation remains visible while auth is
                // paused, so every action kind must tell the UI it has not yet
                // reached the server.
                ctx.bus.emit(CoreEvent::ActionState {
                    action_id,
                    state: "paused".into(),
                    error: Some(e.to_string()),
                });
                let msg = e.to_string();
                ctx.db
                    .write(move |conn| {
                        repo::actions::bump_attempt(conn, action_id, now_ms() + 60_000, &msg)
                    })
                    .await?;
                return Err(CoreError::NeedsReauth);
            }
            Err(CoreError::NeedsSendPermission(permission)) => {
                crate::graph_send::pause(ctx, account_id, action_id, permission).await?;
            }
            Err(e @ CoreError::RateLimited { .. }) => {
                // This slice stops so the account backs off as a whole.
                let until = defer_limited(ctx, &[action_id], &e).await?;
                // The SMTP worker goes on to the next due send by itself, so
                // the account's other sends wait as long, or each would meet
                // the limit in turn.
                if matches!(target, ActionTarget::Submission(_)) {
                    hold_due_sends(ctx, account_id, until, &e.to_string()).await?;
                }
                return Err(e);
            }
            Err(e @ CoreError::SendUncertain(_)) => {
                // The server may have the message: a retry could deliver it
                // twice, so the user checks Sent and decides.
                let message = e.to_string();
                tracing::warn!(account_id, action_id, error = %message, "send outcome unknown");
                let saved = message.clone();
                ctx.db
                    .write(move |conn| repo::actions::fail_uncertain(conn, action_id, &saved))
                    .await?;
                // A copy of it may have arrived before this.
                if arrived::end_sends(ctx, account_id)
                    .await
                    .contains(&action_id)
                {
                    continue;
                }
                ctx.bus.emit(CoreEvent::ActionState {
                    action_id,
                    state: "uncertain".into(),
                    error: Some(message),
                });
            }
            // The server saw nothing of it, so it keeps its tries (see
            // `batch::Turn::failed`).
            Err(e @ CoreError::NotConnected(_)) if matches!(target, ActionTarget::Exchange(..)) => {
                batch::wait_again(ctx, &[action_id]).await?;
                return Err(e);
            }
            Err(e) => {
                let msg = e.to_string();
                if action.kind == "send"
                    && !matches!(e, CoreError::ExchangeRefused(_))
                    && (e.never_connected() || is_connection_failure(&msg))
                {
                    // SMTP has no shared session whose successful connection
                    // can gate this independent worker. A refused/timed-out
                    // connection means the transport is unavailable, not that
                    // the durable send is invalid, so preserve its full retry
                    // budget while the device or relay is offline.
                    let wait = if e.never_connected() {
                        ctx.pace.account(account_id).send_unreached(action_id)
                    } else {
                        OFFLINE_SEND_RETRY_DELAY
                    };
                    let retry_at = now_ms()
                        .saturating_add(i64::try_from(wait.as_millis()).unwrap_or(i64::MAX));
                    let saved = msg.clone();
                    ctx.db
                        .write(move |conn| {
                            repo::actions::defer_offline(conn, action_id, retry_at, &saved)
                        })
                        .await?;
                    ctx.bus.emit(CoreEvent::ActionState {
                        action_id,
                        state: "retrying".into(),
                        error: Some(msg),
                    });
                    return Err(e);
                }
                let attempts = action.attempts + 1;
                tracing::warn!(
                    account_id, action_id, kind = %action.kind, attempts, error = %msg,
                    "action attempt failed",
                );
                if attempts >= MAX_ATTEMPTS || is_permanent(&e) {
                    let holds = action.kind == "send" && holds_other_sends(&target, &e);
                    fail_action(ctx, &action, &e).await?;
                    if holds {
                        let until = now_ms().saturating_add(
                            i64::try_from(crate::shared_mailboxes::SEND_AS_HOLD.as_millis())
                                .unwrap_or(i64::MAX),
                        );
                        hold_due_sends(ctx, account_id, until, &msg).await?;
                        break;
                    }
                } else {
                    let delay = retry_delay(attempts, action_id);
                    let m = msg.clone();
                    // An IMAP server may have moved the message, and only its
                    // answer got lost. Undo tells it then, though this waits.
                    let on_imap = matches!(target, ActionTarget::Imap(..));
                    let moved = action
                        .message_id
                        .filter(|_| on_imap && is_move_kind(&action.kind));
                    let unsure = may_have_run(&e);
                    ctx.db
                        .write(move |conn| {
                            if unsure {
                                repo::actions::note_may_have_run(conn, action_id)?;
                            }
                            if let Some(message_id) = moved {
                                repo::actions::note_server_moved(conn, message_id)?;
                            }
                            repo::actions::bump_attempt(conn, action_id, now_ms() + delay, &m)
                        })
                        .await?;
                    ctx.bus.emit(CoreEvent::ActionState {
                        action_id,
                        state: "retrying".into(),
                        error: Some(msg.clone()),
                    });
                    // Connection-level errors: bail out, actor reconnects.
                    let no_answer = matches!(target, ActionTarget::Exchange(..))
                        && matches!(e, CoreError::Network(_));
                    if no_answer || is_connection_failure(&msg) {
                        return Err(e);
                    }
                }
            }
        }
    }

    Ok(ActionSliceResult {
        processed,
        due_remaining: false,
    })
}

/// How many milliseconds action `id` waits after `attempts` tries: each time
/// twice as long, and a little apart from others.
pub(crate) fn retry_delay(attempts: i64, id: i64) -> i64 {
    (1 << attempts.min(8)) * 1000 + (id % 997)
}

/// Whether a send refused for its sender holds the account's other sends:
/// a shared mailbox's Send As refusal is the same for all its mail, and a
/// run of them stops its Outlook account sending, its own mail too.
fn holds_other_sends(target: &ActionTarget<'_>, error: &CoreError) -> bool {
    matches!(target, ActionTarget::Submission(config) if config.is_shared_mailbox())
        && matches!(error, CoreError::Smtp(message)
            if crate::sender_identities::is_sender_rejection(message))
}

/// Leave the account's sends that are due now until `until`, without
/// counting an attempt, and say why. The network's return doesn't hurry them.
async fn hold_due_sends(ctx: &SyncCtx, account_id: i64, until: i64, reason: &str) -> Result<()> {
    let now = now_ms();
    let saved = reason.to_owned();
    let held = ctx
        .db
        .write(move |conn| repo::actions::defer_due_sends(conn, account_id, now, until, &saved))
        .await?;
    for action_id in held {
        ctx.pace.account(account_id).forget_send(action_id);
        ctx.bus.emit(CoreEvent::ActionState {
            action_id,
            state: "retrying".into(),
            error: Some(reason.to_owned()),
        });
    }
    Ok(())
}

fn is_permanent(error: &CoreError) -> bool {
    match error {
        CoreError::NotFound(_) => true,
        // A tagged NO or BAD turns down the command itself, as an Exchange
        // refusal does the change, unless the server says it is only for now.
        CoreError::ImapRefused(reply) => !imap::refused_for_now(reply),
        CoreError::ExchangeRefused(_) => true,
        CoreError::Imap(message) => message
            .trim()
            .to_ascii_lowercase()
            .starts_with(&imap::NO_SAFE_DELETION.to_ascii_lowercase()),
        // All SMTP 5xx replies are permanent failures of the current request.
        CoreError::SmtpAuthPolicy { .. } => true,
        CoreError::Smtp(message) => has_permanent_smtp_reply(message),
        _ => false,
    }
}

/// Whether an SMTP error carries a 5xx reply code. A code stands alone, as in
/// lettre's `permanent error (550)` or a raw `550 5.7.1 ...` reply, which
/// keeps the `host:587:` prefix of every SMTP error from reading as one.
pub(crate) fn has_permanent_smtp_reply(message: &str) -> bool {
    let bytes = message.as_bytes();
    bytes.windows(3).enumerate().any(|(start, code)| {
        let before = start.checked_sub(1).map(|index| bytes[index]);
        let after = bytes.get(start + 3).copied();
        code[0] == b'5'
            && code.iter().all(u8::is_ascii_digit)
            && before.is_none_or(|byte| byte.is_ascii_whitespace() || byte == b'(')
            && after.is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b')' | b'-'))
    })
}

pub(crate) fn is_connection_failure(msg: &str) -> bool {
    let msg = msg.to_ascii_lowercase();
    msg.contains("connect")
        || msg.contains("broken")
        || msg.contains("closed")
        || msg.contains("timed out")
        || msg.contains("unexpected eof")
}

fn is_move_kind(kind: &str) -> bool {
    matches!(
        kind,
        "archive" | "unarchive" | "trash" | "spam" | "not_spam" | "move"
    )
}

/// Whether an action of this kind deletes a message for good.
fn deletes(kind: &str) -> bool {
    matches!(kind, "delete_permanently" | "remove_transferred")
}

/// Whether `action`, which deletes a message for good, still does so now that
/// the message is in the folder `id` with `role`. That is the folder it was
/// deleted from, and Trash, or Junk for a message that was named: a whole
/// conversation is deleted from Trash alone (#1793), which one that has waited
/// since an earlier version may not know. What somebody took out of there
/// since stays.
fn still_deletes(action: &repo::actions::PendingAction, id: i64, role: Option<&str>) -> bool {
    let named = action.payload["messageOnly"].as_bool() == Some(true);
    (role == Some(roles::TRASH) || named && role == Some(roles::SPAM))
        && action.payload["folderId"].as_i64() == Some(id)
}

/// Whether `action` still deletes its message for good, by the folder the
/// message is in here (see [`still_deletes`]). A move made here since counts,
/// though the server hears of it only after the deletion.
pub(crate) fn still_deletes_here(
    conn: &rusqlite::Connection,
    action: &repo::actions::PendingAction,
) -> Result<bool> {
    let Some(message_id) = action.message_id else {
        return Ok(false);
    };
    let folders = repo::messages::filed_in(conn, message_id)?;
    // Its home comes first: Trash or Junk, for mail that is in either.
    let home = folders.first();
    Ok(home.is_some_and(|(id, role)| still_deletes(action, *id, role.as_deref())))
}

/// Whether a message leaves its folder on the server with an action of this
/// kind.
fn takes_away(kind: &str) -> bool {
    is_move_kind(kind) || deletes(kind)
}

/// Whether `action` takes a move back.
fn undoes(action: &repo::actions::PendingAction) -> bool {
    action.payload["undoes"].as_bool() == Some(true)
}

/// Whether an action of this kind changes mail in a way the user sees at once,
/// unlike a send, which tells how it went itself, or a draft's upload.
fn changes_mail(kind: &str) -> bool {
    repo::actions::files_mail(kind)
        || repo::actions::marks_mail(kind)
        || deletes(kind)
        || matches!(kind, "mark_folder_read" | "empty_trash")
}

/// Say that `send`, which ended as [`repo::sent_drafts::end_waiting`] tells, may
/// have gone out.
pub(crate) fn tell_uncertain(ctx: &SyncCtx, send: i64) {
    let error = CoreError::SendUncertain(crate::error::SENT_ALREADY.into());
    ctx.bus.emit(CoreEvent::ActionState {
        action_id: send,
        state: "uncertain".into(),
        error: Some(error.to_string()),
    });
}

/// Mark an exhausted action failed and undo its optimistic move when it is
/// still the newest intent for that message. A later queued move owns the
/// visible location and must not be overwritten by an older failure. Should
/// that one fail too, the message goes back to where the first of them took
/// it from (see [`not_moved_from`]). A later mark on Exchange stays as well
/// (see [`put_mark_back`]). A move whose folder was deleted while it ran is
/// taken back already (see [`take_back_moves_into`]), and nothing is said.
pub(crate) async fn fail_action(
    ctx: &SyncCtx,
    action: &repo::actions::PendingAction,
    error: &CoreError,
) -> Result<()> {
    let message = error.to_string();
    let failed = action.clone();
    let saved_message = message.clone();
    let ended = ctx
        .db
        .write(move |conn| {
            if is_move_kind(&failed.kind)
                && repo::actions::get(conn, failed.id)?
                    .is_some_and(|action| action.state == "cancelled")
            {
                return Ok(None);
            }
            let newly_kept = failed.kind == "delete_permanently"
                && saved_message.contains(imap::NO_SAFE_DELETION)
                && !crate::cleanup::refused_before(conn, failed.account_id)?;
            let changed = mark_failed_and_rollback(conn, &failed, &saved_message)?;
            Ok(Some((changed, newly_kept)))
        })
        .await?;
    let Some((changed_thread, newly_kept)) = ended else {
        return Ok(());
    };

    if let Some(thread_id) = changed_thread {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![thread_id],
        });
    }
    ctx.bus.emit(CoreEvent::ActionState {
        action_id: action.id,
        state: "failed".into(),
        error: Some(message),
    });
    if newly_kept {
        ctx.bus.emit(CoreEvent::OldMailKept {
            account_id: action.account_id,
        });
    }
    let automatic = action.payload["automatic"].as_bool() == Some(true);
    if changes_mail(&action.kind) && !automatic {
        ctx.bus.emit(CoreEvent::ChangeFailed {
            action_id: action.id,
            why: why::failed(error, undoes(action)),
        });
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn rollback_failed_for_tests(
    conn: &mut rusqlite::Connection,
    failed: &repo::actions::PendingAction,
    message: &str,
) {
    mark_failed_and_rollback(conn, failed, message).unwrap();
}

fn mark_failed_and_rollback(
    conn: &mut rusqlite::Connection,
    failed: &repo::actions::PendingAction,
    message: &str,
) -> Result<Option<i64>> {
    let tx = conn.transaction()?;
    repo::actions::set_state(&tx, failed.id, "failed", Some(message))?;
    // A copy that failed leaves the mail where it was.
    if failed.kind == "copy" {
        let (Some(message_id), Some(target_folder)) =
            (failed.message_id, failed.payload["targetFolderId"].as_i64())
        else {
            tx.commit()?;
            return Ok(None);
        };
        let moved_there = repo::messages::get_row(&tx, message_id)?
            .is_some_and(|row| row.folder_id == Some(target_folder));
        if !moved_there {
            tx.execute(
                "DELETE FROM message_folders WHERE message_id=?1 AND folder_id=?2",
                rusqlite::params![message_id, target_folder],
            )?;
        }
        if let Some(thread_id) = failed.thread_id {
            repo::threads::recompute(&tx, thread_id)?;
        }
        tx.commit()?;
        return Ok(failed.thread_id);
    }
    if !is_move_kind(&failed.kind) {
        let changed = put_mark_back(&tx, failed)?;
        tx.commit()?;
        return Ok(changed);
    }

    let (Some(message_id), Some(source_folder), target_folder) = (
        failed.message_id,
        failed.payload["srcFolderId"].as_i64(),
        failed.payload["targetFolderId"].as_i64(),
    ) else {
        tx.commit()?;
        return Ok(None);
    };
    let has_newer_move: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM pending_actions
           WHERE message_id=?1 AND id>?2
             AND kind IN ('archive','unarchive','trash','spam','not_spam','move')
             AND state IN ('pending','inflight','done')
         )",
        rusqlite::params![message_id, failed.id],
        |row| row.get(0),
    )?;
    let row = repo::messages::get_row(&tx, message_id)?;
    if has_newer_move
        || row
            .as_ref()
            .is_none_or(|row| row.folder_id != target_folder)
    {
        tx.commit()?;
        return Ok(None);
    }

    let before = repo::messages::filed_before(&tx, message_id, &failed.payload)?;
    let home = before.first().copied().unwrap_or(source_folder);
    // It can have become known only when the move went out.
    let noted = tx.query_row(
        "SELECT json_extract(payload, '$.srcUid') FROM pending_actions WHERE id=?1",
        rusqlite::params![failed.id],
        |row| row.get::<_, Option<i64>>(0),
    )?;
    let source_uid = noted.or(failed.payload["srcUid"].as_i64());
    let protocol: crate::models::MailProtocol = tx.query_row(
        "SELECT mail_protocol FROM accounts WHERE id=?1",
        rusqlite::params![failed.account_id],
        |row| row.get(0),
    )?;
    let mut place = (home, source_uid);
    // JMAP and Gmail are asked where the mail is after a failure.
    if !protocol.has_multi_mailbox_messages()
        && let Some(first) = not_moved_from(&tx, message_id, failed.id, place)?
    {
        place = (first.folder, first.uid);
    }
    let (home, uid) = place;
    // The folder can be gone by now, here or only on the server. The next
    // sync tells where the mail is.
    if !repo::folders::is_listed(&tx, home)? {
        tx.commit()?;
        return Ok(None);
    }
    let listed = repo::messages::uid_is_anothers(&tx, message_id, home, uid)?;
    let uid = uid.filter(|_| !listed);
    repo::messages::set_uid_and_folder(&tx, message_id, home, uid)?;
    if protocol.has_multi_mailbox_messages() {
        repo::gmail::set_message_folders(&tx, message_id, &before)?;
    }
    if let Some(thread_id) = failed.thread_id {
        repo::threads::recompute(&tx, thread_id)?;
    }
    tx.commit()?;
    Ok(failed.thread_id)
}

/// Where the server still has a message (see [`not_moved_from`]).
pub(crate) struct NotMoved {
    pub folder: i64,
    /// Its UID there.
    pub uid: Option<i64>,
    /// The payloads of the moves that failed, the last one first.
    pub moves: Vec<serde_json::Value>,
}

/// Where the server still has a message whose move `ended`, which failed or
/// is taken back, was to take it from `place`, a folder and its UID there:
/// where the first of the moves before took it from, if those failed while
/// the next one waited, and so never brought it to `place`. None when they
/// did, when that folder is gone, or when a sync has the message there
/// already as another one.
pub(crate) fn not_moved_from(
    conn: &rusqlite::Connection,
    message_id: i64,
    ended: i64,
    place: (i64, Option<i64>),
) -> Result<Option<NotMoved>> {
    let (mut later, mut first) = (ended, place);
    let mut moves = Vec::new();
    // A UID says that the server has it there.
    while first.1.is_none()
        && let Some((id, payload)) =
            repo::actions::failed_move_before(conn, message_id, later, first.0)?
        && let Some(folder) = payload["srcFolderId"].as_i64()
    {
        (later, first) = (id, (folder, payload["srcUid"].as_i64()));
        moves.push(payload);
    }
    if moves.is_empty()
        || !repo::folders::is_listed(conn, first.0)?
        || repo::messages::uid_is_anothers(conn, message_id, first.0, first.1)?
    {
        return Ok(None);
    }
    let (folder, uid) = first;
    Ok(Some(NotMoved { folder, uid, moves }))
}

/// The folder `gone` is no longer on the server, so the moves that wait to
/// put mail there can't go through. What of that mail is shown there goes
/// back to where the server has it (see [`not_moved_from`]) with its marks,
/// and a later move takes the rest from there. An Empty Trash that waited for
/// one of them ends. Returns the conversations of the mail that went back.
///
/// The server can have made a move that was tried, and then the mail went
/// with the folder. So the next sync looks where that mail is, and drops it if
/// it is nowhere. A JMAP server tells that by itself, as it names each Email
/// that changed or went since the last sync. Only what a sync read while the
/// move still waited isn't told again, until that Email changes once more.
pub(crate) fn take_back_moves_into(conn: &rusqlite::Connection, gone: i64) -> Result<Vec<i64>> {
    let mut threads = Vec::new();
    for message_id in repo::actions::messages_moving_into(conn, gone)? {
        let Some(row) = repo::messages::get_row(conn, message_id)? else {
            continue;
        };
        let moves = repo::actions::waiting_on(conn, message_id)?;
        let mut moves = moves
            .into_iter()
            .filter(|action| is_move_kind(&action.kind))
            .collect::<Vec<_>>();
        let into = |action: &repo::actions::PendingAction| {
            action.payload["targetFolderId"].as_i64() == Some(gone)
        };
        let Some(last) = moves.iter().rposition(into) else {
            continue;
        };
        let later = moves.split_off(last + 1);
        let mut from_trash = false;
        for action in &moves {
            from_trash |= repo::actions::began_in_trash(conn, action)?;
        }
        if from_trash {
            repo::actions::end_empty_trash_for_arrival(conn, row.account_id, None)?;
        }
        let first = &moves[0];
        let Some(source) = first.payload["srcFolderId"].as_i64() else {
            continue;
        };
        let mut place = (source, first.payload["srcUid"].as_i64());
        let mut tried = moves.iter().any(|action| {
            let noted = |mark: &str| action.payload[mark].as_bool() == Some(true);
            action.state == "inflight" || noted("serverMoved") || noted("lookFirst")
        });
        let mut sides = moves
            .iter()
            .flat_map(|action| repo::actions::move_sides(&action.payload))
            .flatten()
            .collect::<std::collections::BTreeSet<_>>();
        let mut failed = Vec::new();
        match not_moved_from(conn, message_id, first.id, place)? {
            Some(first) => {
                place = (first.folder, first.uid);
                failed = first.moves;
            }
            // The folder that a failed move left it in is gone too.
            None => {
                tried |= place.1.is_none()
                    && repo::actions::failed_move_before(conn, message_id, first.id, source)?
                        .is_some();
            }
        }
        let jmap = repo::accounts::protocol(conn, row.account_id)? == Some(MailProtocol::Jmap);
        let filed = if jmap {
            // The last one first.
            let waiting = moves.iter().chain(&later).rev();
            let payloads = waiting.map(|action| &action.payload).chain(&failed);
            let mut filed = filed_without(conn, message_id, payloads)?;
            filed.retain(|id| *id != gone);
            filed.sort_unstable_by_key(|id| (*id != place.0, *id));
            if let Some(&home) = filed.first() {
                place.0 = home;
            }
            Some(filed)
        } else {
            None
        };
        if place.0 == gone
            || !repo::folders::is_listed(conn, place.0)?
            || repo::messages::uid_is_anothers(conn, message_id, place.0, place.1)?
        {
            continue;
        }
        repo::actions::cancel_for_lost_folder(conn, message_id, moves[last].id, gone)?;
        if row.folder_id == Some(gone) {
            repo::messages::set_uid_and_folder(conn, message_id, place.0, place.1)?;
            if let Some(filed) = &filed {
                repo::gmail::set_message_folders(conn, message_id, filed)?;
            }
            if let Some(thread_id) = row.thread_id {
                repo::threads::recompute(conn, thread_id)?;
                threads.push(thread_id);
            }
            if tried || place.1.is_none() {
                repo::messages::await_relink_of(conn, message_id)?;
            }
        } else if let Some(next) = later.first() {
            let uid = place.1.filter(|_| !tried);
            repo::actions::take_from(conn, next.id, place.0, uid, filed.as_deref())?;
            if tried {
                // Should it find nothing there, so does the next sync.
                repo::messages::await_relink_of(conn, message_id)?;
            }
        }
        if tried {
            sides.insert(place.0);
            for folder in sides {
                repo::ews::list_again(conn, folder)?;
            }
        }
    }
    Ok(threads)
}

/// The folders on the server that a message is in once the moves with these
/// `payloads`, the last one first, are undone.
fn filed_without<'a>(
    conn: &rusqlite::Connection,
    message_id: i64,
    payloads: impl Iterator<Item = &'a serde_json::Value>,
) -> Result<Vec<i64>> {
    let filed = repo::messages::filed_in(conn, message_id)?;
    let mut filed = filed
        .into_iter()
        .map(|(id, _)| id)
        .collect::<std::collections::HashSet<_>>();
    for payload in payloads {
        let [left, joined] = repo::actions::move_sides(payload);
        filed.retain(|id| left.contains(id) || !joined.contains(id));
        filed.extend(&left - &joined);
    }
    let mut listed = Vec::new();
    for id in filed {
        if repo::folders::is_listed(conn, id)? {
            listed.push(id);
        }
    }
    Ok(listed)
}

/// Puts the mark that `failed` gave a message on Exchange back to what the
/// server has. Its sync reads only what changed there, so nothing else would.
/// Returns the conversation if that changed it. A later mark of the message
/// that still waits stays, and learns what the server has should it fail too.
fn put_mark_back(
    tx: &rusqlite::Transaction,
    failed: &repo::actions::PendingAction,
) -> Result<Option<i64>> {
    let (marked, both) = match failed.kind.as_str() {
        "mark_read" => (true, "('mark_read', 'mark_unread')"),
        "mark_unread" => (false, "('mark_read', 'mark_unread')"),
        "star" => (true, "('star', 'unstar')"),
        "unstar" => (false, "('star', 'unstar')"),
        _ => return Ok(None),
    };
    let (Some(message_id), Some(thread_id)) = (failed.message_id, failed.thread_id) else {
        return Ok(None);
    };
    if !matches!(
        repo::accounts::protocol(tx, failed.account_id)?,
        Some(MailProtocol::Exchange | MailProtocol::Graph)
    ) {
        return Ok(None);
    }
    let noted = tx.query_row(
        "SELECT json_extract(payload, '$.onServer') FROM pending_actions WHERE id = ?1",
        [failed.id],
        |row| row.get::<_, Option<bool>>(0),
    )?;
    let on_server = noted.unwrap_or(!marked);
    let later = tx
        .query_row(
            &format!(
                "SELECT id, state = 'done' FROM pending_actions
                 WHERE message_id = ?1 AND id > ?2 AND kind IN {both}
                   AND state IN ('pending', 'inflight', 'done')
                 ORDER BY id LIMIT 1"
            ),
            [message_id, failed.id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?;
    if let Some((later, done)) = later {
        if !done {
            tx.execute(
                "UPDATE pending_actions
                 SET payload = json_set(payload, '$.onServer', json(?2)) WHERE id = ?1",
                rusqlite::params![later, on_server.to_string()],
            )?;
        }
        return Ok(None);
    }
    if both.contains("star") {
        repo::messages::set_starred(tx, message_id, on_server)?;
    } else {
        repo::messages::set_read(tx, message_id, on_server)?;
    }
    repo::threads::recompute(tx, thread_id)?;
    Ok(Some(thread_id))
}

async fn execute_one(
    ctx: &SyncCtx,
    target: &mut ActionTarget<'_>,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    match target {
        ActionTarget::Submission(config) if action.kind == "send" => {
            send_action(ctx, config, action).await
        }
        ActionTarget::Submission(_) => Err(CoreError::Other(format!(
            "{} action was routed to the submission worker",
            action.kind
        ))),
        ActionTarget::Imap(config, session) => execute_on_imap(ctx, config, session, action).await,
        ActionTarget::Exchange(config, client) => {
            crate::sync::exchange_actions::execute(ctx, config, client, action).await
        }
        ActionTarget::Device => complete_on_device(ctx, action).await,
    }
}

/// Finish an action on mail that exists only on this device. Its change
/// was made when it was queued; deletions end with the same cleanup that
/// follows a server's confirmation.
async fn complete_on_device(ctx: &SyncCtx, action: &repo::actions::PendingAction) -> Result<()> {
    match action.kind.as_str() {
        "empty_trash" => {
            let snapshot_ids = crate::sync::snapshot_trash_ids(ctx, action.account_id).await?;
            crate::sync::finish_empty_trash(ctx, action.account_id, snapshot_ids).await
        }
        "delete_permanently" => crate::sync::finish_permanent_delete(ctx, action.message_id).await,
        // POP3 keeps no mark on the server; the answer is recorded here.
        "read_receipt" => {
            let account_id = action.account_id;
            match ctx
                .db
                .read(move |conn| repo::accounts::get_config(conn, account_id))
                .await?
            {
                Some(config) => send_read_receipt(ctx, &config, action).await,
                None => Ok(()),
            }
        }
        "archive" | "unarchive" | "trash" | "spam" | "not_spam" | "move" | "mark_read"
        | "mark_unread" | "mark_folder_read" | "star" | "unstar" | "add_label" | "remove_label"
        | "set_keyword" | "clear_keyword" | "snooze" | "unsnooze" | "show_in" => Ok(()),
        other => {
            tracing::warn!(
                kind = other,
                "an action of this kind has nothing to do on this device"
            );
            Ok(())
        }
    }
}

async fn execute_on_imap(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    match action.kind.as_str() {
        "empty_trash" => {
            let folder_id = action.payload["folderId"]
                .as_i64()
                .ok_or_else(|| CoreError::NotFound("Trash folder for queued purge".into()))?;
            let folder = ctx
                .db
                .read(move |conn| repo::folders::get(conn, folder_id))
                .await?
                .ok_or_else(|| CoreError::NotFound("Trash folder".into()))?;
            if folder.account_id != config.id
                || folder.role.as_deref() != Some(crate::models::roles::TRASH)
            {
                return Err(CoreError::Other(
                    "queued Trash folder does not match this account".into(),
                ));
            }
            let snapshot_ids = crate::sync::snapshot_trash_ids(ctx, config.id).await?;
            imap::select(session, &folder.path).await?;
            imap::empty_selected_trash(session).await?;
            crate::sync::finish_empty_trash(ctx, config.id, snapshot_ids).await
        }
        "delete_permanently" => {
            let Some(message_id) = action.message_id else {
                return Ok(());
            };
            if crate::sync::is_local_only_draft(ctx, message_id).await? {
                return crate::sync::finish_permanent_delete(ctx, Some(message_id)).await;
            }
            let row = ctx
                .db
                .read(move |conn| repo::messages::get_row(conn, message_id))
                .await?;
            let Some(row) = row else {
                return Ok(());
            };
            let folder = ctx
                .db
                .read(move |conn| match row.folder_id {
                    Some(folder_id) => repo::folders::get(conn, folder_id),
                    None => Ok(None),
                })
                .await?;
            let still = folder.filter(|folder| {
                folder.account_id == config.id
                    && still_deletes(action, folder.id, folder.role.as_deref())
            });
            // Either somebody took it out of there and sees where it is, or
            // the folder is no longer Trash or Junk and the mail stays in it.
            // Neither is told, as with JMAP.
            let Some(folder) = still else {
                return Ok(());
            };
            let uid = valid_uid(row.uid)
                .ok_or_else(|| CoreError::Other("message is waiting for its UID".into()))?;
            let selected = imap::select(session, &folder.path).await?;
            match (folder.uidvalidity, selected.uid_validity) {
                (Some(stored), Some(remote)) if stored == remote => {}
                _ => {
                    return Err(CoreError::Imap(
                        "UIDVALIDITY changed or is unavailable; waiting for mailbox sync".into(),
                    ));
                }
            }
            imap::uid_delete_permanently(session, uid).await?;
            crate::sync::finish_permanent_delete(ctx, action.message_id).await
        }
        "mark_read" => flag_action(ctx, session, action, "\\Seen", true).await,
        "mark_folder_read" => mark_folder_read_on_imap(ctx, config, session, action).await,
        "mark_unread" => flag_action(ctx, session, action, "\\Seen", false).await,
        "star" => flag_action(ctx, session, action, "\\Flagged", true).await,
        "unstar" => flag_action(ctx, session, action, "\\Flagged", false).await,
        "archive" | "unarchive" | "trash" | "spam" | "not_spam" | "move" => {
            move_action(ctx, config, session, action).await
        }
        "add_label" => keyword_action(ctx, session, action, true).await,
        "remove_label" => keyword_action(ctx, session, action, false).await,
        "set_keyword" => keyword_action(ctx, session, action, true).await,
        "clear_keyword" => keyword_action(ctx, session, action, false).await,
        "read_receipt" => read_receipt_on_imap(ctx, config, session, action).await,
        "append_sent" => append_sent_action(ctx, config, session, action).await,
        "delete_draft" => delete_sent_draft(ctx, config, session, action).await,
        "remove_transferred" => remove_transferred(ctx, config, session, action).await,
        // Local-only kinds recorded for undo history.
        // Tabs are this device's alone.
        "snooze" | "unsnooze" | "show_in" => Ok(()),
        other => {
            tracing::warn!(kind = other, "unknown action kind");
            Ok(())
        }
    }
}

/// Resolve where the server has the message now, for `action` on it, and
/// select that folder. Actions run in order, so a move queued after this one
/// hasn't run yet: the server still has the message where that move takes it
/// from, though the local row already shows it moved.
async fn resolve_remote_selected(
    ctx: &SyncCtx,
    session: &mut Session,
    action: &repo::actions::PendingAction,
    message_id: i64,
) -> Result<Option<(repo::folders::Folder, u32, imap::SelectedFolder)>> {
    let after = action.id;
    let (row, waiting_move) = ctx
        .db
        .read(move |conn| {
            Ok((
                repo::messages::get_row(conn, message_id)?,
                repo::actions::next_move_source(conn, message_id, after)?,
            ))
        })
        .await?;
    let Some(row) = row else { return Ok(None) };
    let (folder_id, known_uid) = match waiting_move {
        Some((folder_id, uid)) => (Some(folder_id), uid),
        None => (row.folder_id, row.uid),
    };
    let Some(folder_id) = folder_id else {
        return Ok(None);
    };
    let folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, folder_id))
        .await?;
    let Some(folder) = folder else {
        return Ok(None);
    };
    let selected = imap::select(session, &folder.path).await?;
    let uid = match valid_uid(known_uid).filter(|_| uids_hold(&folder, &selected)) {
        Some(uid) => Some(uid),
        None => {
            let there = (folder.id, &selected);
            uid_in_folder(&ctx.newest_mail, session, there, row.message_id.as_deref()).await?
        }
    };
    Ok(uid.map(|uid| (folder, uid, selected)))
}

/// Whether the UIDs known here still name the messages of `folder`. They do
/// until its UIDVALIDITY changes (RFC 9051 section 2.3.1.1).
fn uids_hold(folder: &repo::folders::Folder, selected: &imap::SelectedFolder) -> bool {
    folder.uidvalidity == selected.uid_validity
}

/// As [`resolve_remote_selected`], without what the SELECT reported.
async fn resolve_remote(
    ctx: &SyncCtx,
    session: &mut Session,
    action: &repo::actions::PendingAction,
    message_id: i64,
) -> Result<Option<(repo::folders::Folder, u32)>> {
    Ok(resolve_remote_selected(ctx, session, action, message_id)
        .await?
        .map(|(folder, uid, _)| (folder, uid)))
}

/// For moves the local row already points at the *target* folder; the remote
/// source location is stored in the payload. The folder has the UIDVALIDITY
/// that the returned UID is good for.
async fn resolve_source(
    ctx: &SyncCtx,
    session: &mut Session,
    action: &repo::actions::PendingAction,
    message_id: i64,
) -> Result<(repo::folders::Folder, u32)> {
    let fid = action.payload["srcFolderId"]
        .as_i64()
        .ok_or_else(|| CoreError::NotFound("source mailbox for queued move".into()))?;
    let folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, fid))
        .await?;
    let mut folder = folder.ok_or_else(|| CoreError::NotFound("source folder".into()))?;
    if folder.account_id != action.account_id {
        return Err(CoreError::Other(
            "queued move source belongs to another account".into(),
        ));
    }
    let selected = imap::select(session, &folder.path).await?;
    if let Some(uid) = valid_uid(action.payload["srcUid"].as_i64())
        && uids_hold(&folder, &selected)
    {
        return Ok((folder, uid));
    }
    let row = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, message_id))
        .await?;
    let name = row.and_then(|row| row.message_id);
    let there = (folder.id, &selected);
    let uid = uid_in_folder(&ctx.newest_mail, session, there, name.as_deref())
        .await?
        .ok_or_else(|| CoreError::NotFound(why::NOT_IN_SOURCE.into()))?;
    folder.uidvalidity = selected.uid_validity;
    Ok((folder, uid))
}

/// The server's copy of a draft that looks like it was only ever here. Only
/// one with a Message-ID can have one: a draft uploaded before its account
/// changed servers, and found there by it until a sync links it again. A
/// source mailbox the server doesn't list has no copy either, but one it
/// only refuses for now may.
async fn local_draft_copy(
    ctx: &SyncCtx,
    session: &mut Session,
    action: &repo::actions::PendingAction,
    message_id: i64,
) -> Result<Option<(repo::folders::Folder, u32)>> {
    let source = action.payload["srcFolderId"].as_i64();
    let (has_message_id, path) = ctx
        .db
        .read(move |conn| {
            let has_message_id = repo::messages::get_row(conn, message_id)?
                .is_some_and(|row| row.message_id.is_some_and(|id| !id.is_empty()));
            let path = match source {
                Some(folder) => repo::folders::get(conn, folder)?.map(|folder| folder.path),
                None => None,
            };
            Ok((has_message_id, path))
        })
        .await?;
    if !has_message_id {
        return Ok(None);
    }
    match resolve_source(ctx, session, action, message_id).await {
        Ok(source) => Ok(Some(source)),
        Err(CoreError::NotFound(_)) => Ok(None),
        Err(CoreError::ImapRefused(reply)) => {
            let listed = imap::list_folders(session).await?;
            // A LIST without folders can only be a server fault.
            if !listed.is_empty()
                && listed
                    .iter()
                    .all(|remote| Some(&remote.name) != path.as_ref())
            {
                Ok(None)
            } else {
                Err(CoreError::ImapRefused(reply))
            }
        }
        Err(error) => Err(error),
    }
}

fn valid_uid(uid: Option<i64>) -> Option<u32> {
    uid.and_then(|uid| u32::try_from(uid).ok())
        .filter(|uid| *uid > 0)
}

/// The Message-IDs of the newest mail of folders whose server didn't find a
/// message by its ID. They are read once, until new mail comes to the folder,
/// however many messages are looked for.
#[derive(Default)]
pub(crate) struct NewestMail(std::sync::Mutex<HashMap<i64, Newest>>);

struct Newest {
    /// The UIDVALIDITY and next UID that the folder had.
    state: (Option<i64>, i64),
    /// A hash of each Message-ID, with the message's UID.
    names: Vec<(u64, u32)>,
}

impl NewestMail {
    /// How many messages of a folder are looked through. A server that limits
    /// how many a command names shouldn't take fewer (RFC 9738).
    const MOST: u32 = 1_000;
    /// How many folders are kept.
    const FOLDERS: usize = 8;

    /// The messages of the folder `folder_id`, just `selected`, that may have
    /// the Message-ID `bare`. A server that doesn't say its next UID, which
    /// tells whether there is new mail, isn't asked.
    async fn named(
        &self,
        session: &mut Session,
        folder_id: i64,
        selected: &imap::SelectedFolder,
        bare: &str,
    ) -> Result<Vec<u32>> {
        let hash = |name: &str| {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hasher = DefaultHasher::new();
            name.hash(&mut hasher);
            hasher.finish()
        };
        let wanted = hash(bare);
        let among = |names: &[(u64, u32)]| {
            let named = names.iter().filter(|(name, _)| *name == wanted);
            named.map(|(_, uid)| *uid).collect::<Vec<_>>()
        };
        let Some(next) = selected.uid_next.filter(|_| selected.exists > 0) else {
            return Ok(Vec::new());
        };
        let state = (selected.uid_validity, next);
        {
            let folders = self.0.lock().unwrap_or_else(|lock| lock.into_inner());
            if let Some(kept) = folders.get(&folder_id).filter(|kept| kept.state == state) {
                return Ok(among(&kept.names));
            }
        }
        let mail = imap::uid_fetch_newest_message_ids(session, selected.exists, Self::MOST).await?;
        let names = mail.into_iter().filter_map(|message| {
            let name = message.message_id?;
            Some((hash(&name), message.uid))
        });
        let names = names.collect::<Vec<_>>();
        let found = among(&names);
        let mut folders = self.0.lock().unwrap_or_else(|lock| lock.into_inner());
        if folders.len() >= Self::FOLDERS {
            folders.clear();
        }
        folders.insert(folder_id, Newest { state, names });
        Ok(found)
    }
}

/// The newest copy of a message in the selected mailbox, by Message-ID. A
/// move that already ran leaves the message's UID unknown until its new
/// mailbox syncs, and an undo or a flag change can come first. SEARCH HEADER
/// matches substrings, or words on some servers, so each candidate's header
/// is compared whole, and copies awaiting expunge don't count.
pub(crate) async fn uid_by_message_id(
    session: &mut Session,
    message_id: Option<&str>,
) -> Result<Option<u32>> {
    let Some(bare) = bare_message_id(message_id) else {
        return Ok(None);
    };
    let candidates = search_message_id(session, bare).await?;
    newest_named(session, bare, &candidates).await
}

/// As [`uid_by_message_id`] in the folder `folder_id`, just `selected`, also on
/// a server whose search doesn't look at Message-IDs, as Stalwart's doesn't
/// unless it is set up to. If the search finds nothing, the folder's newest
/// mail is looked through.
pub(crate) async fn uid_in_folder(
    newest: &NewestMail,
    session: &mut Session,
    (folder_id, selected): (i64, &imap::SelectedFolder),
    message_id: Option<&str>,
) -> Result<Option<u32>> {
    let Some(bare) = bare_message_id(message_id) else {
        return Ok(None);
    };
    let mut candidates = search_message_id(session, bare).await?;
    if candidates.is_empty() {
        candidates = newest.named(session, folder_id, selected, bare).await?;
    }
    newest_named(session, bare, &candidates).await
}

fn bare_message_id(message_id: Option<&str>) -> Option<&str> {
    message_id
        .map(|id| id.trim_matches(['<', '>']))
        .filter(|id| !id.is_empty())
}

async fn search_message_id(session: &mut Session, bare: &str) -> Result<Vec<u32>> {
    imap::uid_search_header(session, "Message-ID", &format!("<{bare}>")).await
}

/// The newest of `candidates` in the selected mailbox that has the Message-ID
/// `bare` and doesn't await expunge.
async fn newest_named(
    session: &mut Session,
    bare: &str,
    candidates: &[u32],
) -> Result<Option<u32>> {
    let mut newest = None;
    for chunk in candidates.chunks(100) {
        let uids = chunk
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        for header in imap::fetch_headers(session, &uids).await? {
            if !header.flags.deleted
                && crate::mime::parse_header_block(&header.header_bytes)
                    .is_ok_and(|parsed| parsed.message_id.as_deref() == Some(bare))
            {
                newest = newest.max(Some(header.uid));
            }
        }
    }
    Ok(newest)
}

/// Mark a whole folder read on the server through the newest message the
/// check before the request knew of (#234). Its messages here were marked
/// when it was queued.
async fn mark_folder_read_on_imap(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let Some(folder_id) = action.payload["folderId"].as_i64() else {
        return Ok(());
    };
    let Some(through) = action.payload["throughUid"]
        .as_i64()
        .and_then(|uid| u32::try_from(uid).ok())
        .filter(|uid| *uid > 0)
    else {
        return Ok(());
    };
    let folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, folder_id))
        .await?;
    // The folder went away since: nothing of it is left to mark.
    let Some(folder) = folder.filter(|folder| folder.account_id == config.id) else {
        return Ok(());
    };
    let selected = imap::select(session, &folder.path).await?;
    // A new UIDVALIDITY means the UIDs now name other mail.
    if let Some(validity) = action.payload["uidValidity"].as_i64()
        && selected.uid_validity != Some(validity)
    {
        return Ok(());
    }
    imap::mark_seen_through(session, through).await
}

async fn flag_action(
    ctx: &SyncCtx,
    session: &mut Session,
    action: &repo::actions::PendingAction,
    flag: &str,
    add: bool,
) -> Result<()> {
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    match resolve_remote(ctx, session, action, message_id).await? {
        Some((_folder, uid)) => imap::store_flag(session, uid, flag, add).await,
        None => Ok(()), // deleted remotely; flag intent is moot
    }
}

/// Push a label as a custom IMAP keyword on the message's current remote copy.
/// Record a read receipt's answer where the mailbox keeps $MDNSent, then
/// send the receipt if one was agreed. RFC 3503: no receipt goes when the
/// server refused the mark, so another device can't send a second one.
async fn read_receipt_on_imap(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    if let Some((_folder, uid, selected)) =
        resolve_remote_selected(ctx, session, action, message_id).await?
        && selected.keeps_keyword(imap::MDN_SENT)
    {
        imap::store_flag(session, uid, imap::MDN_SENT, true).await?;
    }
    send_read_receipt(ctx, config, action).await
}

/// Send the read receipt `action` agreed to, by SMTP.
async fn send_read_receipt(
    ctx: &SyncCtx,
    config: &AccountConfig,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    if !action.payload["send"].as_bool().unwrap_or(false) {
        return Ok(());
    }
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    // An account that stopped sending after the answer sends no receipt.
    if !config.sends_mail() {
        tracing::info!(
            account_id = config.id,
            message_id,
            "read receipt not sent: the account only receives mail"
        );
        return Ok(());
    }
    let user_agreed = action.payload["userAgreed"].as_bool().unwrap_or(false);
    match crate::read_receipts::prepare(ctx, config.id, message_id, user_agreed).await? {
        Some(receipt) => crate::read_receipts::send_by_smtp(ctx, config, &receipt).await,
        None => Ok(()),
    }
}

async fn keyword_action(
    ctx: &SyncCtx,
    session: &mut Session,
    action: &repo::actions::PendingAction,
    add: bool,
) -> Result<()> {
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    let Some(keyword) = action.payload["keyword"].as_str() else {
        return Ok(());
    };
    match resolve_remote_selected(ctx, session, action, message_id).await? {
        Some((_, _, selected)) if !imap_changes::takes_keyword(&selected, keyword) => Ok(()),
        Some((_, uid, _)) => imap::store_flag(session, uid, keyword, add).await,
        None => Ok(()), // deleted remotely; label intent is moot
    }
}

async fn move_action(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let message_id = action
        .message_id
        .ok_or_else(|| CoreError::NotFound("message for queued move".into()))?;
    // The server has no copy of a draft written here, nor always its mailbox:
    // the local move is all.
    let draft = if crate::sync::is_local_only_draft(ctx, message_id).await? {
        match local_draft_copy(ctx, session, action, message_id).await? {
            Some(source) => Some(source),
            None => return Ok(()),
        }
    } else {
        None
    };
    let tfid = action.payload["targetFolderId"]
        .as_i64()
        .ok_or_else(|| CoreError::NotFound("target mailbox for queued move".into()))?;
    let target = ctx
        .db
        .read(move |conn| repo::folders::get(conn, tfid))
        .await?
        .ok_or_else(|| CoreError::NotFound("target folder".into()))?;
    if target.account_id != action.account_id || target.account_id != config.id {
        return Err(CoreError::Other(
            "queued move target belongs to another account".into(),
        ));
    }

    let source = match draft {
        Some(source) => Ok(source),
        None => resolve_source(ctx, session, action, message_id).await,
    };
    let (uid, uid_validity) = match source {
        Ok((folder, uid)) => {
            let (from, uid_validity) = (folder.id, folder.uidvalidity);
            let source = (folder, uid);
            let moved = imap_changes::move_alone(ctx, config, session, action, source, &target);
            let moved = moved.await;
            if let Err(CoreError::ImapRefused(_)) = &moved {
                let id = action.id;
                ctx.db
                    .write(move |conn| {
                        repo::actions::note_source_uid(conn, id, from, uid_validity, uid)
                    })
                    .await?;
            }
            return moved;
        }
        // It can be there already, as when the server didn't get to a move
        // that is taken back.
        Err(error @ CoreError::NotFound(_)) => {
            let selected = imap::select(session, &target.path).await?;
            let row = ctx
                .db
                .read(move |conn| repo::messages::get_row(conn, message_id))
                .await?;
            let message_id = row.and_then(|row| row.message_id);
            let there = (target.id, &selected);
            let found = uid_in_folder(&ctx.newest_mail, session, there, message_id.as_deref());
            match found.await? {
                Some(uid) => (i64::from(uid), selected.uid_validity),
                None => return Err(error),
            }
        }
        Err(error) => return Err(error),
    };
    let moved = action.clone();
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let known = repo::folders::takes_uids_of(&tx, tfid, uid_validity)?;
            repo::actions::note_moved(&tx, &moved, tfid, known.then_some(uid))?;
            tx.commit()?;
            Ok(())
        })
        .await
}

/// Removes the original of a message moved to another account, whose copy
/// is in place there: flagged deleted and expunged, as Thunderbird and
/// Evolution remove it. A server that can't expunge one message (no
/// UIDPLUS) gets it moved to Trash instead, so no other deleted mail goes.
async fn remove_transferred(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let Some(message_id) = action.message_id else {
        return Ok(());
    };
    let row = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, message_id))
        .await?;
    let Some(folder_id) = row.as_ref().and_then(|row| row.folder_id) else {
        // Gone already.
        return Ok(());
    };
    let mut folder = ctx
        .db
        .read(move |conn| repo::folders::get(conn, folder_id))
        .await?
        .ok_or_else(|| CoreError::NotFound("the message's folder".into()))?;
    if folder.account_id != config.id {
        return Err(CoreError::Other(
            "the moved message belongs to another account".into(),
        ));
    }
    let selected = imap::select(session, &folder.path).await?;
    let known = row
        .as_ref()
        .and_then(|row| row.uid)
        .filter(|_| folder.uidvalidity.is_some() && uids_hold(&folder, &selected));
    let uid = match valid_uid(known) {
        Some(uid) => Some(uid),
        None => {
            let name = row.and_then(|row| row.message_id);
            let there = (folder.id, &selected);
            uid_in_folder(&ctx.newest_mail, session, there, name.as_deref()).await?
        }
    };
    if let Some(uid) = uid {
        let uidplus = session
            .capabilities()
            .await
            .map_err(imap::command_error)?
            .has_str("UIDPLUS");
        let trash = ctx
            .db
            .read({
                let account_id = config.id;
                move |conn| repo::folders::by_role(conn, account_id, roles::TRASH)
            })
            .await?
            .filter(|trash| trash.id != folder_id);
        match (uidplus, trash) {
            (true, _) => imap::uid_delete_permanently(session, uid).await?,
            (false, Some(trash)) => {
                folder.uidvalidity = selected.uid_validity;
                let source = (folder, uid);
                imap_changes::move_alone(ctx, config, session, action, source, &trash).await?;
            }
            // Flagged deleted, as Thunderbird leaves it until a client
            // expunges the folder.
            (false, None) => imap::store_flag(session, uid, "\\Deleted", true).await?,
        }
    }
    crate::sync::finish_permanent_delete(ctx, Some(message_id)).await
}

/// Where the IMAP server may have a copy of the draft about to be sent, for
/// [`delete_sent_draft`]. None for a draft that was only ever here, or that
/// stands for its copy in Sent since an earlier try. The copy keeps its
/// Message-ID when the text here gets one of its own, as the send notes.
fn draft_on_imap(
    conn: &rusqlite::Connection,
    draft_id: i64,
    action_id: i64,
) -> Result<Option<serde_json::Value>> {
    let Some(row) = repo::messages::get_row(conn, draft_id)? else {
        return Ok(None);
    };
    if repo::messages::is_in_sent(conn, draft_id)? {
        return Ok(None);
    }
    // Until a move is over, the server has the draft where it was.
    let moving = repo::actions::next_move_source(conn, draft_id, 0)?;
    let known = moving.map_or(row.uid, |(_, uid)| uid);
    if known.is_none() && row.size.is_none() {
        return Ok(None);
    }
    let here = row.folder_id.map(|folder| (folder, row.uid));
    let mut places = Vec::new();
    for (folder_id, uid) in moving.into_iter().chain(here) {
        if let Some(folder) = repo::folders::get(conn, folder_id)? {
            places.push(serde_json::json!({
                "folderId": folder_id,
                "uid": uid,
                "uidValidity": folder.uidvalidity,
            }));
        }
    }
    let message_id = repo::sent_drafts::imap_version_id(conn, action_id)?.or(row.message_id);
    Ok(Some(serde_json::json!({
        "places": places,
        "messageId": message_id,
        "size": row.size,
    })))
}

/// Remove the server's copy of a draft that was sent from here, which it would
/// list as one still to be sent. A UID stands for one text for good (RFC 9051
/// section 2.3.1.1), so a version that another device saved since has another
/// one, and stays. Where the UID isn't known, as after a move, the copy has the
/// draft's Message-ID and size. A draft whose send may have gone out can stand
/// for the copy in Sent by now, which stays when it is sent again.
async fn delete_sent_draft(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let places = action.payload["places"].as_array();
    for place in places.into_iter().flatten() {
        let Some(folder_id) = place["folderId"].as_i64() else {
            continue;
        };
        let folder = ctx
            .db
            .read(move |conn| repo::folders::get(conn, folder_id))
            .await?;
        let Some(folder) = folder.filter(|folder| folder.account_id == config.id) else {
            continue;
        };
        let selected = imap::select(session, &folder.path).await?;
        let validity = place["uidValidity"].as_i64();
        let known = valid_uid(place["uid"].as_i64())
            .filter(|_| validity.is_some() && validity == selected.uid_validity);
        let uid = match known {
            Some(uid) => Some(uid),
            None => {
                let name = action.payload["messageId"].as_str();
                let there = (folder.id, &selected);
                uid_in_folder(&ctx.newest_mail, session, there, name).await?
            }
        };
        let Some(uid) = uid else {
            continue;
        };
        let size = action.payload["size"].as_i64();
        let in_drafts = folder.role.as_deref() == Some(roles::DRAFTS);
        let is_there = imap::fetch_headers(session, &uid.to_string())
            .await?
            .iter()
            .any(|copy| {
                copy.uid == uid
                    && !copy.flags.deleted
                    && (copy.flags.draft || in_drafts)
                    && (known.is_some() || size.is_some() && copy.size.map(i64::from) == size)
            });
        if !is_there {
            continue;
        }
        let uidplus = session
            .capabilities()
            .await
            .map_err(imap::command_error)?
            .has_str("UIDPLUS");
        // Without UIDPLUS, only a mailbox-wide EXPUNGE could remove it, and that
        // takes along what other apps marked. Marked itself, no app sends it.
        return if uidplus {
            imap::uid_delete_permanently(session, uid).await
        } else {
            imap::store_flag(session, uid, "\\Deleted", true).await
        };
    }
    Ok(())
}

async fn append_sent_action(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let message_id = action
        .message_id
        .ok_or_else(|| CoreError::NotFound("message for Sent filing".into()))?;
    let (row, asks_receipt) = ctx
        .db
        .read(move |conn| {
            let row = repo::messages::get_row(conn, message_id)?
                .ok_or_else(|| CoreError::NotFound(format!("message {message_id}")))?;
            Ok((
                row,
                !repo::messages::receipt_to(conn, message_id)?.is_empty(),
            ))
        })
        .await?;
    if row.account_id != config.id || action.account_id != config.id {
        return Err(CoreError::Other("Sent filing account mismatch".into()));
    }
    let sent = ctx
        .db
        .read({
            let account_id = config.id;
            move |conn| repo::folders::by_role(conn, account_id, roles::SENT)
        })
        .await?
        .ok_or_else(|| CoreError::Imap("Sent mailbox has not been discovered yet".into()))?;
    let selected = imap::select(session, &sent.path).await?;
    let existing_uid = if row.folder_id == Some(sent.id)
        && sent.uidvalidity.is_some()
        && sent.uidvalidity == selected.uid_validity
    {
        row.uid
            .and_then(|uid| u32::try_from(uid).ok())
            .filter(|uid| *uid > 0)
    } else {
        None
    };
    let rfc_message_id = row
        .message_id
        .as_deref()
        .ok_or_else(|| CoreError::NotFound("outgoing Message-ID".into()))?;
    let sent_uid = match existing_uid {
        Some(uid) => Some(uid),
        None => match find_sent_uid(session, rfc_message_id).await {
            Ok(uid) => uid,
            // A server that won't search its Sent folder can't show a copy is
            // there: a first APPEND goes ahead, and one interrupted before
            // stays held back below.
            Err(CoreError::ImapRefused(reply)) => {
                tracing::warn!(account_id = config.id, %reply, "Sent copy search refused");
                None
            }
            Err(error) => return Err(error),
        },
    };
    if let Some(uid) = sent_uid {
        return finish_sent_filing(ctx, action, sent.id, selected.uid_validity, Some(uid)).await;
    }
    // Persisted *before* the command. A timeout, disconnect, or process crash
    // cannot prove APPEND failed. Reconcile by identity on subsequent attempts,
    // and leave the local outgoing snapshot intact if the result stays unknown.
    if action.payload["sentAppendStarted"].as_bool() == Some(true) {
        return Err(CoreError::Other(
            "Sent copy could not be confirmed after an interrupted APPEND; automatic append suppressed to avoid duplicates".into(),
        ));
    }
    let raw_path = row
        .raw_path
        .ok_or_else(|| CoreError::NotFound("outgoing MIME snapshot".into()))?;
    let mail_root = tokio::fs::canonicalize(ctx.paths.mail_dir(config.id)).await?;
    let canonical = tokio::fs::canonicalize(&raw_path).await?;
    if !canonical.starts_with(&mail_root) {
        return Err(CoreError::Other(
            "refusing to file a Sent copy from outside the mail store".into(),
        ));
    }
    let raw = crate::file_io::read(
        &canonical,
        crate::MAX_CACHED_MESSAGE_BYTES,
        "outgoing MIME snapshot",
    )
    .await?;
    let action_id = action.id;
    let mut payload = action.payload.clone();
    payload["sentAppendStarted"] = true.into();
    ctx.db
        .write(move |conn| repo::actions::set_payload(conn, action_id, &payload))
        .await?;
    // A saved copy of a message that asks for a read receipt is marked as
    // answered, so no client sends one for it (RFC 3503 section 3.3).
    let options = imap::AppendOptions {
        seen: true,
        mdn_sent: asks_receipt && selected.keeps_keyword(imap::MDN_SENT),
        ..Default::default()
    };
    let receipt = imap::append_message(session, &sent.path, &raw, options).await?;
    // Tagged OK is enough to complete filing even without UIDPLUS. Header sync
    // will attach the UID later; no fallible post-APPEND SELECT/search is needed.
    let (validity, uid) = receipt
        .map(|r| (Some(i64::from(r.uid_validity)), Some(r.uid)))
        .unwrap_or((selected.uid_validity, None));
    finish_sent_filing(ctx, action, sent.id, validity, uid).await
}

async fn find_sent_uid(session: &mut Session, message_id: &str) -> Result<Option<u32>> {
    let found = sent_uids(session, message_id).await?;
    if found.len() > 1 {
        return Err(CoreError::Other(
            "multiple Sent copies match this submission; automatic append suppressed".into(),
        ));
    }
    Ok(found.first().copied())
}

/// The copies of a submission in the selected mailbox, by its Message-ID or
/// by the submission id that stays when a provider replaces the Message-ID.
/// A copy either search finds is one. A search the server turned down may
/// have missed one, so with none found, that refusal is the answer.
async fn sent_uids(session: &mut Session, message_id: &str) -> Result<Vec<u32>> {
    let bare = message_id.trim_matches(['<', '>']);
    if bare.is_empty() {
        return Err(CoreError::NotFound("outgoing Message-ID".into()));
    }
    let mut candidates = Vec::new();
    let mut refused = None;
    for (header, value) in [
        ("Message-ID", format!("<{bare}>")),
        (crate::mime::SUBMISSION_ID_HEADER, bare.to_owned()),
    ] {
        match imap::uid_search_header(session, header, &value).await {
            Ok(uids) => candidates.extend(uids),
            Err(CoreError::ImapRefused(reply)) => refused = Some(reply),
            Err(error) => return Err(error),
        }
    }
    candidates.sort_unstable();
    candidates.dedup();
    let mut found = Vec::new();
    // SEARCH HEADER is a substring search: verify complete header identities
    // before assigning a UID. Chunk to keep the FETCH command bounded.
    for chunk in candidates.chunks(100) {
        let uids = chunk
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        for header in imap::fetch_headers(session, &uids).await? {
            let parsed = crate::mime::parse_header_block(&header.header_bytes)?;
            if parsed.message_id.as_deref() == Some(bare)
                || parsed.submission_id.as_deref() == Some(bare)
            {
                found.push(header.uid);
            }
        }
    }
    match refused {
        Some(reply) if found.is_empty() => Err(CoreError::ImapRefused(reply)),
        _ => Ok(found),
    }
}

/// Whether the account's mail server shows a message went out, or `None`
/// where it can't tell. A copy in Sent says it did. Only a server that files
/// every message sent through it in Sent can say one didn't (Gmail and
/// Microsoft 365 document that they do); elsewhere a missing copy proves
/// nothing, and POP3 keeps no Sent on the server.
async fn went_out(ctx: &SyncCtx, config: &AccountConfig, message_id: &str) -> Result<Option<bool>> {
    if config.mail_protocol != MailProtocol::Imap {
        return Ok(None);
    }
    let account_id = config.id;
    let Some(sent) = ctx
        .db
        .read(move |conn| repo::folders::by_role(conn, account_id, roles::SENT))
        .await?
    else {
        return Ok(None);
    };
    let mut session = crate::sync::engine::connect(ctx, config).await?;
    imap::select(&mut session, &sent.path).await?;
    let copies = sent_uids(&mut session, message_id).await;
    let _ = session.logout().await;
    let copies = match copies {
        Ok(copies) => copies,
        // A server that won't search its Sent folder can't show whether it
        // went out.
        Err(CoreError::ImapRefused(reply)) => {
            tracing::warn!(account_id, %reply, "Sent search refused");
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let files_sent_mail = !config.appends_sent_copies();
    Ok(match copies.is_empty() {
        false => Some(true),
        true if files_sent_mail => Some(false),
        true => None,
    })
}

/// When a shared send must have gone out by: the end of this device's claim
/// on it. Past it another device may take the send over.
async fn send_deadline(ctx: &SyncCtx, action_id: i64) -> Result<Option<i64>> {
    ctx.db
        .read(move |conn| {
            Ok(repo::synced_sends::by_action(conn, action_id)?
                .and_then(|send| send.may_send_until)
                .filter(|until| *until != repo::actions::HELD))
        })
        .await
}

async fn finish_sent_filing(
    ctx: &SyncCtx,
    action: &repo::actions::PendingAction,
    folder_id: i64,
    uid_validity: Option<i64>,
    uid: Option<u32>,
) -> Result<()> {
    let action = action.clone();
    ctx.db
        .write(move |conn| finish_sent_filing_in_db(conn, &action, folder_id, uid_validity, uid))
        .await
}

fn finish_sent_filing_in_db(
    conn: &mut rusqlite::Connection,
    action: &repo::actions::PendingAction,
    folder_id: i64,
    uid_validity: Option<i64>,
    uid: Option<u32>,
) -> Result<()> {
    let tx = conn.transaction()?;
    // A user may have moved the local row while filing was in flight. Never
    // undo that newer intent or bind a UID from another mailbox generation.
    if let (Some(message_id), Some(validity), Some(uid)) = (action.message_id, uid_validity, uid) {
        tx.execute(
            "UPDATE messages SET uid=?3 WHERE id=?1 AND folder_id=?2 AND uid IS NULL
             AND account_id=?4 AND EXISTS(SELECT 1 FROM folders WHERE id=?2 AND uidvalidity=?5)",
            rusqlite::params![
                message_id,
                folder_id,
                i64::from(uid),
                action.account_id,
                validity
            ],
        )?;
    }
    repo::actions::set_state(&tx, action.id, "done", None)?;
    tx.commit()?;
    Ok(())
}

/// A draft's message as it goes out: its Message-ID, the message with its
/// Bcc header, which delivery strips, and its envelope.
pub(crate) struct Outgoing {
    /// With angle brackets.
    pub message_id: String,
    pub raw: Vec<u8>,
    pub from: String,
    pub recipients: Vec<String>,
    /// Whom mail security encrypts for.
    pub security_recipients: Vec<Address>,
    graph_upload: Option<crate::graph::mail::Upload>,
    attachment_count: usize,
}

/// Build a draft's message as it goes out, before its mail security.
pub(crate) async fn build_outgoing(
    db: &crate::db::Db,
    paths: &crate::config::Paths,
    account_id: i64,
    draft_id: i64,
) -> Result<Outgoing> {
    let (detail, references, graph) = db
        .read(move |conn| {
            let detail = repo::messages::detail(conn, draft_id)?;
            let graph = repo::accounts::get_config(conn, account_id)?.is_some_and(|config| {
                config.mail_protocol == MailProtocol::Graph || crate::graph_send::applies(&config)
            });
            Ok((
                detail,
                repo::messages::draft_reply_headers(conn, draft_id)?,
                graph,
            ))
        })
        .await?;

    let (refs, in_reply_to) = references;
    let identity = db
        .read({
            let requested = detail.from.email.clone();
            move |conn| {
                repo::sender_identities::get_verified(conn, account_id, &requested)?.ok_or_else(
                    || {
                        CoreError::Other(format!(
                            "{requested} is not an authorized sender identity for this account"
                        ))
                    },
                )
            }
        })
        .await?;
    let from = identity.address();
    let domain = from
        .email
        .split('@')
        .nth(1)
        .unwrap_or("localhost")
        .to_string();

    let (bcc, stored_message_id) = db
        .read(move |conn| {
            let (json, message_id): (String, Option<String>) = conn.query_row(
                "SELECT bcc_json, message_id FROM messages WHERE id = ?1",
                rusqlite::params![draft_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((serde_json::from_str::<Vec<Address>>(&json)?, message_id))
        })
        .await?;

    let att_rows: Vec<(String, String, Option<String>)> = db
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT file_path, filename, mime_type FROM draft_attachments WHERE draft_id = ?1",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![draft_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await?;
    // Defense in depth: only ever read files inside our own staging root, so a
    // stale/crafted `draft_attachments` row can't turn dispatch into an
    // arbitrary local-file read. `save_draft` copies picked files in here.
    let staging_root = tokio::fs::canonicalize(paths.draft_attachments_dir())
        .await
        .ok();
    let mut attachments = Vec::new();
    let mut attachment_bytes = 0usize;
    for (path, filename, mime_type) in att_rows {
        let canon = tokio::fs::canonicalize(&path)
            .await
            .map_err(|e| CoreError::Other(format!("attachment {filename}: {e}")))?;
        let within = staging_root
            .as_ref()
            .is_some_and(|root| canon.starts_with(root));
        if !within {
            return Err(CoreError::Other(format!(
                "attachment {filename}: refusing to read file outside the staging area"
            )));
        }
        let remaining = crate::MAX_DRAFT_ATTACHMENT_BYTES.saturating_sub(attachment_bytes);
        let bytes = crate::file_io::read(&canon, remaining, "draft attachment").await?;
        attachment_bytes += bytes.len();
        let mime_type = mime_type.unwrap_or_else(|| mime_guess_from_name(&filename));
        attachments.push(crate::mime::OutgoingAttachment {
            filename,
            mime_type,
            bytes,
        });
    }

    let (receipt_to, importance) = db
        .read(move |conn| {
            Ok((
                repo::messages::receipt_to(conn, draft_id)?,
                repo::messages::importance(conn, draft_id)?,
            ))
        })
        .await?;
    let out = crate::mime::OutgoingMessage {
        from: from.clone(),
        reply_to: identity.reply_to(),
        to: &detail.to,
        cc: &detail.cc,
        bcc: &bcc,
        subject: &detail.subject,
        body_text: detail.text_body.as_deref().unwrap_or(""),
        body_html: detail.html_body.as_deref(),
        in_reply_to: in_reply_to.as_deref(),
        references: &refs,
        message_id: stored_message_id.as_deref(),
        message_id_domain: &domain,
        attachments,
        receipt_to: &receipt_to,
        importance,
    };
    let attachment_count = out.attachments.len();
    let security_recipients = out
        .to
        .iter()
        .chain(out.cc)
        .chain(out.bcc)
        .cloned()
        .collect();
    let (message_id, raw, graph_upload) = if graph {
        crate::graph::mail::prepare(out)?
    } else {
        let (id, raw) = crate::mime::build_message_owned(out)?;
        (id, raw, None)
    };
    let recipients = detail
        .to
        .iter()
        .chain(detail.cc.iter())
        .chain(bcc.iter())
        .map(|address| address.email.clone())
        .collect();
    Ok(Outgoing {
        message_id,
        raw,
        from: from.email,
        recipients,
        security_recipients,
        graph_upload,
        attachment_count,
    })
}

/// Another device's IMAP or POP3 message, as its shared record carries it,
/// dated now: it goes out from this device as it would have from that one.
async fn shared_outgoing(db: &crate::db::Db, account_id: i64, sync_id: &str) -> Result<Outgoing> {
    let sync_id = sync_id.to_owned();
    let mime = db
        .read(move |conn| repo::synced_sends::mime(conn, &sync_id))
        .await?
        .ok_or_else(|| CoreError::NotFound("the scheduled message from another device".into()))?;
    let raw = crate::mime::with_date(&mime, &chrono::Local::now().to_rfc2822());
    let parsed = crate::mime::parse_message(&raw)?;
    let headers = parsed.headers;
    let from = headers
        .from
        .map(|address| address.email)
        .ok_or_else(|| CoreError::Other("the scheduled message has no sender".into()))?;
    let requested = from.clone();
    db.read(move |conn| {
        repo::sender_identities::get_verified(conn, account_id, &requested)?.ok_or_else(|| {
            CoreError::Other(format!(
                "{requested} is not an authorized sender identity for this account"
            ))
        })
    })
    .await?;
    let message_id = headers
        .message_id
        .map(|id| format!("<{id}>"))
        .ok_or_else(|| CoreError::Other("the scheduled message has no Message-ID".into()))?;
    let attachment_count = parsed
        .attachments
        .iter()
        .filter(|file| file.is_file())
        .count();
    let recipients = headers
        .to
        .iter()
        .chain(headers.cc.iter())
        .chain(headers.bcc.iter())
        .map(|address| address.email.clone())
        .collect();
    Ok(Outgoing {
        message_id,
        raw,
        from,
        recipients,
        security_recipients: Vec::new(),
        graph_upload: None,
        attachment_count,
    })
}

async fn send_action(
    ctx: &SyncCtx,
    config: &AccountConfig,
    action: &repo::actions::PendingAction,
) -> Result<()> {
    let Some(draft_id) = action.payload["draftId"].as_i64() else {
        return Err(CoreError::Other("send action without draftId".into()));
    };
    // An earlier try reached the end of its message and still didn't send
    // it, as the server refused it there: this one starts afresh.
    if action.payload["smtpEndOfData"].as_bool() == Some(true) {
        let action_id = action.id;
        ctx.db
            .write(move |conn| repo::actions::forget_end_of_data(conn, action_id))
            .await?;
    }
    // A send queued before the account stopped sending fails for good.
    if !config.sends_mail() {
        return Err(CoreError::NotFound(format!(
            "an SMTP server for {}",
            config.email
        )));
    }
    let account_id = config.id;
    let transport = match config.mail_protocol {
        MailProtocol::Exchange => "ews",
        MailProtocol::Graph => "graph",
        _ => "smtp",
    };
    tracing::info!(account_id, draft_id, transport, "send: starting");
    // Another device's message, kept here as a draft: it goes out as that
    // device built it, protected there if at all.
    let shared = action.payload["asIs"].as_bool() == Some(true);
    let outgoing = match action.payload["syncedSend"].as_str().filter(|_| shared) {
        Some(sync_id) => shared_outgoing(&ctx.db, account_id, sync_id).await?,
        None => build_outgoing(&ctx.db, &ctx.paths, account_id, draft_id).await?,
    };
    let Outgoing {
        message_id: msg_id,
        raw,
        from,
        recipients,
        security_recipients,
        graph_upload,
        attachment_count,
    } = outgoing;
    let raw = if shared {
        raw
    } else {
        crate::mail_security::protect_draft(&ctx.db, config.id, draft_id, raw, security_recipients)
            .await?
    };
    // Persist the exact protected MIME before submission. It gives retries a stable
    // Message-ID and lets Sent filing run independently after delivery without
    // retaining composer attachments or rebuilding encrypted content.
    let msg_id_bare = msg_id.trim_matches(['<', '>']).to_string();
    let raw_path = crate::mail_files::write(
        &ctx.paths,
        config.id,
        &format!("{draft_id}.outgoing.eml"),
        &raw,
        "outgoing MIME snapshot",
    )
    .await?;
    let raw_path_string = raw_path.to_string_lossy().into_owned();
    let stable_id = msg_id_bare.clone();
    let snapshot_path = raw_path_string.clone();
    let action_id = action.id;
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET message_id = ?2, raw_path = ?3 WHERE id = ?1",
                rusqlite::params![draft_id, stable_id, snapshot_path],
            )?;
            repo::sent_drafts::note_handed(conn, action_id, &stable_id)
        })
        .await?;
    tracing::debug!(
        account_id = config.id,
        draft_id,
        transport,
        bytes = raw.len(),
        attachments = attachment_count,
        recipients = recipients.len(),
        "send: message built",
    );

    // Both Exchange transports file messages in Sent Items on the server.
    let exchange = matches!(
        config.mail_protocol,
        MailProtocol::Exchange | MailProtocol::Graph
    );
    // A draft the Exchange server has, as one written in Outlook, is a
    // message of its own there, which goes once this one is sent.
    let server_draft = if exchange {
        ctx.db
            .read(move |conn| repo::sent_drafts::server_draft(conn, action_id, draft_id))
            .await?
    } else {
        ServerDraft::default()
    };
    // So is a draft that the IMAP server has, as one another device wrote.
    let imap_draft = if config.mail_protocol == MailProtocol::Imap {
        ctx.db
            .write(move |conn| {
                let draft = draft_on_imap(conn, draft_id, action_id)?;
                repo::sent_drafts::note_imap_draft(conn, action_id, draft)
            })
            .await?
    } else {
        None
    };

    if recipients.is_empty() {
        return Err(CoreError::Smtp("no recipients".into()));
    }

    // Another of the user's devices may have handed this message over
    // already: it goes out only if the mail server shows it didn't.
    let already_sent = if action.payload["checkFirst"].as_bool() == Some(true) {
        match went_out(ctx, config, &msg_id).await? {
            Some(sent) => sent,
            None => {
                return Err(CoreError::SendUncertain(
                    "another of your devices may have sent this message already, and its mail server can't show whether it did".into(),
                ));
            }
        }
    } else {
        false
    };
    let deadline = send_deadline(ctx, action.id).await?;
    // From the end of its message on, the server may take it: a note of
    // that is saved first, to stable storage, so a send that stops before
    // the server's reply comes, as when the app stops, is never sent again
    // by itself (see `repo::actions::recover_inflight`).
    let end_of_data = || -> smtp::BeforeEnd {
        let db = ctx.db.clone();
        let action_id = action.id;
        Box::pin(async move {
            db.write_durable(move |tx| repo::actions::note_end_of_data(tx, action_id))
                .await
        })
    };
    tracing::info!(
        account_id = config.id,
        transport,
        recipients = recipients.len(),
        already_sent,
        "send: dispatching",
    );
    let message = crate::graph_send::Message {
        from: &from,
        recipients: &recipients,
        raw: &raw,
        deadline,
        action,
        upload: graph_upload.as_ref(),
    };
    let mut uploaded = None;
    let mut through_graph = config.mail_protocol == MailProtocol::Graph;
    let submitted = if already_sent {
        Ok(())
    } else if !exchange {
        match crate::graph_send::submit(ctx, config, &message, &end_of_data).await? {
            crate::graph_send::Submission::Smtp(result) => result,
            crate::graph_send::Submission::Graph => {
                through_graph = true;
                Ok(())
            }
        }
    } else if through_graph {
        let mail = crate::sync::exchange::graph_mail(ctx, config).await?;
        uploaded = message.graph(ctx, mail, &end_of_data).await?;
        Ok(())
    } else {
        // A sender the server refused shows next to the identity, as over
        // SMTP. What else it turns down fails the send as it is.
        match crate::sync::exchange_actions::submit(ctx, config, &raw, &recipients, &end_of_data)
            .await?
        {
            crate::sync::exchange_actions::Submitted::Accepted => Ok(()),
            crate::sync::exchange_actions::Submitted::SenderRefused(message) => {
                Err(CoreError::ExchangeRefused(message))
            }
        }
    };
    // Plain SMTP cannot list permitted From addresses, so the submission
    // outcome is the evidence shown next to the identity in settings.
    let (delivery, error) = match submitted {
        Ok(()) => (SenderDeliveryStatus::Confirmed, None),
        // Exchange turned down the sender, as it does an address the
        // account may not send as.
        Err(CoreError::ExchangeRefused(message)) => {
            let error = CoreError::ExchangeRefused(format!(
                "the server refused to send as {from}; ask your administrator to allow this address or choose another sender ({message})"
            ));
            (SenderDeliveryStatus::Rejected, Some((message, error)))
        }
        // Microsoft stopped the signed-in account sending for a while, its
        // own mail too: no sender is refused, and the mail goes later.
        Err(CoreError::Smtp(message)) if crate::shared_mailboxes::send_as_throttled(&message) => {
            return Err(CoreError::RateLimited {
                service: config.smtp_host.clone(),
                kind: crate::error::LimitKind::Requests,
                retry_after: Some(SEND_AS_THROTTLE_WAIT),
                detail: message,
            });
        }
        // A temporary refusal (4xx) is retried and says nothing lasting about
        // whether the server accepts this sender.
        Err(CoreError::Smtp(message))
            if crate::sender_identities::is_sender_rejection(&message)
                && has_permanent_smtp_reply(&message) =>
        {
            let error = CoreError::Smtp(match config.shared_mailbox_owner() {
                Some(owner) => format!(
                    "Microsoft didn't let {owner} send as {from}: {owner} needs Send As on it. Its other mail waits an hour, as new permissions can take that long to apply ({message})"
                ),
                None => format!(
                    "the server refused to send as {from}; ask your provider to allow this address or choose another sender ({message})"
                ),
            });
            (SenderDeliveryStatus::Rejected, Some((message, error)))
        }
        Err(error) => return Err(error),
    };
    let sender_email = from.clone();
    let server_reply = error.as_ref().map(|(message, _)| message.clone());
    // Best effort: after an accepted submission, failing here must not make
    // the durable action retry and deliver the message twice.
    if let Err(record_error) = ctx
        .db
        .write(move |conn| {
            repo::sender_identities::record_delivery(
                conn,
                account_id,
                &sender_email,
                delivery,
                server_reply.as_deref(),
            )
        })
        .await
    {
        tracing::warn!(account_id, error = %record_error, "could not record sender delivery outcome");
    }
    if let Some((_, error)) = error {
        return Err(error);
    }
    let transport = if through_graph { "graph" } else { transport };
    tracing::info!(account_id, transport, "send: accepted by server");

    let taken = Taken {
        action_id: action.id,
        draft_id,
        message_id: msg_id_bare,
        raw,
        raw_path: raw_path_string,
        appends_copy: !already_sent && !through_graph,
        server_draft,
        imap_draft,
        uploaded,
        transport,
        sent_at: now_ms(),
    };
    file_taken(ctx, account_id, taken).await
}

/// A message its mail server took, with what the send knows of it.
struct Taken {
    action_id: i64,
    draft_id: i64,
    /// Without its angle brackets.
    message_id: String,
    raw: Vec<u8>,
    raw_path: String,
    /// Whether this device files the copy in Sent where the server doesn't.
    appends_copy: bool,
    /// The draft the Exchange server has, which goes.
    server_draft: ServerDraft,
    /// Where the IMAP server has the draft, which goes too.
    imap_draft: Option<serde_json::Value>,
    /// The draft Graph sent, which is the copy in Sent Items.
    uploaded: Option<String>,
    transport: &'static str,
    sent_at: i64,
}

/// Makes the draft of a message its mail server took a sent message, and ends
/// the send.
async fn file_taken(ctx: &SyncCtx, account_id: i64, taken: Taken) -> Result<()> {
    let Taken {
        action_id: send_action_id,
        draft_id,
        message_id: msg_id_bare,
        raw,
        raw_path: raw_path_string,
        appends_copy,
        server_draft,
        imap_draft,
        uploaded,
        transport,
        sent_at,
    } = taken;
    // Once the server has the message, a failure here must never send it again.
    let filing_error = |error: CoreError| {
        tracing::warn!(account_id, transport, %error, "could not file the accepted message");
        CoreError::SendUncertain("the mail server accepted this message but the local copy could not be saved; check Sent before sending again".into())
    };
    // mail-parser strips angle brackets from Message-IDs; store the same form
    // so the Sent-folder sync dedupes against this row instead of duplicating.
    // The files of what was sent, and its body as mail that comes in shows
    // it when it carries a message: that message below what was written
    // (#257).
    let (sent_attachments, sent_body) = match crate::mime::parse_message(&raw) {
        Ok(parsed) => {
            let shown = parsed
                .written
                .map(|written| (parsed.text, parsed.html, parsed.snippet, written));
            (parsed.attachments, shown)
        }
        Err(error) => {
            tracing::warn!(
                account_id,
                draft_id,
                transport,
                %error,
                "send: could not parse sent MIME attachments"
            );
            (Vec::new(), None)
        }
    };
    // The rule the list paperclip follows everywhere else (store_body, the
    // BODYSTRUCTURE plan), so the server's copy can't light it differently.
    let has_attachments = sent_attachments
        .iter()
        .any(crate::mime::ParsedAttachment::is_file);
    let (thread_id, staged_paths) = ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let sent_folder_id =
                repo::folders::by_role(&tx, account_id, roles::SENT)?.map(|f| f.id);
            // The dedicated SMTP worker outlives settings edits. Read the
            // latest policy at completion instead of its startup snapshot.
            let current = repo::accounts::get_config(&tx, account_id)?
                .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))?;
            let should_append_sent = match current.mail_protocol {
                MailProtocol::Imap => appends_copy && current.appends_sent_copies(),
                // The local Sent folder is the only one a POP3 account has.
                MailProtocol::Pop3 => false,
                // Mail kept on this device is never sent.
                MailProtocol::Local => false,
                // These submit through their own APIs, which file sent mail.
                MailProtocol::Gmail
                | MailProtocol::Jmap
                | MailProtocol::Exchange
                | MailProtocol::Graph => false,
            };

            tx.execute(
                "UPDATE messages SET is_draft = 0, graph_draft_key = NULL, is_outgoing = 1, is_read = 1,
                        message_id = ?2, raw_path = ?3,
                        folder_id = COALESCE(?4, folder_id),
                        uid = CASE WHEN folder_id = ?4 THEN uid ELSE NULL END,
                        date = ?5, has_attachments = ?6
                 WHERE id = ?1",
                rusqlite::params![
                    draft_id,
                    msg_id_bare,
                    raw_path_string,
                    sent_folder_id,
                    sent_at,
                    has_attachments as i64
                ],
            )?;
            let attachments: Vec<_> = sent_attachments
                .iter()
                .map(|attachment| repo::messages::NewAttachment {
                    message_id: draft_id,
                    part_id: Some(&attachment.part_id),
                    filename: attachment.filename.as_deref(),
                    mime_type: attachment.mime_type.as_deref(),
                    size: Some(attachment.size),
                    content_id: attachment.content_id.as_deref(),
                    is_inline: attachment.is_inline,
                    inside_message: attachment.inside_message,
                })
                .collect();
            repo::messages::replace_attachments(&tx, draft_id, &attachments)?;
            // It has left the folders that a move still waiting is between.
            tx.execute(
                "UPDATE pending_actions SET state = 'cancelled', finished_at = ?2
                 WHERE message_id = ?1 AND state = 'pending'
                   AND kind IN ('archive','unarchive','trash','spam','not_spam','move')",
                rusqlite::params![draft_id, sent_at],
            )?;
            if let Some((text, html, snippet, written)) = &sent_body {
                repo::messages::store_body(
                    &tx,
                    draft_id,
                    text.as_deref(),
                    html.as_deref(),
                    None,
                    has_attachments,
                    Some(snippet),
                )?;
                repo::messages::store_written_body(&tx, draft_id, written)?;
            }
            tx.execute(
                "DELETE FROM drafts_meta WHERE message_id = ?1",
                rusqlite::params![draft_id],
            )?;
            let staged_paths = repo::messages::take_draft_attachment_paths(&tx, draft_id)?;
            let tid: Option<i64> =
                repo::messages::get_row(&tx, draft_id)?.and_then(|r| r.thread_id);
            if let Some(tid) = tid {
                repo::threads::recompute(&tx, tid)?;
            }
            repo::search::index_message(&tx, draft_id)?;
            repo::contacts::record_sent_recipients(&tx, account_id, draft_id, sent_at)?;
            // SMTP acceptance is the user-visible completion boundary. Remote
            // Sent filing is its own durable, retryable IMAP action and may
            // safely finish after the composer closes.
            if should_append_sent {
                repo::actions::enqueue(
                    &tx,
                    account_id,
                    "append_sent",
                    Some(draft_id),
                    tid,
                    &serde_json::json!({}),
                    None,
                )?;
            }
            // The Exchange server's draft goes, and its sync then meets the
            // copy it filed in Sent Items as this message, if it hasn't yet.
            if let Some(ews_id) = &server_draft.id {
                tx.execute(
                    "UPDATE messages SET ews_id = NULL WHERE id = ?1 AND ews_id = ?2",
                    rusqlite::params![draft_id, ews_id],
                )?;
                repo::actions::enqueue(
                    &tx,
                    account_id,
                    "delete_permanently",
                    None,
                    None,
                    &serde_json::json!({
                        "ewsId": ews_id,
                        "version": server_draft.version,
                        "size": server_draft.size,
                    }),
                    None,
                )?;
            }
            if let Some(draft) = &imap_draft
                && current.mail_protocol == MailProtocol::Imap
            {
                repo::actions::enqueue(&tx, account_id, "delete_draft", None, None, draft, None)?;
            }
            // A Graph upload draft keeps its immutable ID in Sent Items,
            // even if Exchange rewrites the Internet Message-ID.
            if let Some(id) = uploaded
                && repo::ews::message(&tx, account_id, &id)?.is_none()
            {
                repo::ews::set_message_id(&tx, draft_id, &id)?;
            }
            // Commit delivery and its follow-up atomically. This narrows the
            // unavoidable SMTP/SQLite crash window and prevents a restart from
            // resubmitting a message after local completion was recorded.
            repo::actions::set_state(&tx, send_action_id, "done", None)?;
            tx.commit()?;
            Ok((tid, staged_paths))
        })
        .await
        .map_err(filing_error)?;

    for path in staged_paths {
        crate::remove_staged_attachment(&ctx.paths.draft_attachments_dir(), &path).await;
    }

    if let Some(tid) = thread_id {
        ctx.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![tid],
        });
    }
    tracing::info!(
        account_id,
        draft_id,
        thread_id = ?thread_id,
        transport,
        "send: complete",
    );
    Ok(())
}

/// Tiny extension-based MIME guess for outgoing attachments.
pub(crate) fn mime_guess_from_name(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" | "log" | "md" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "eml" => "message/rfc822",
        "ics" => "text/calendar",
        _ => "application/octet-stream",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn paragraph_direction_survives_local_drafts_sanitizers_and_mime() {
        use crate::{Core, config::Paths, db::testutil, models::SaveDraftArgs};

        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let text = "می\u{200c}روم\nשלום 👩\u{200d}💻\nAda موعد";
        let draft = concat!(
            "<div dir=\"auto\">می\u{200c}روم</div>",
            "<div dir=\"ltr\">שלום 👩\u{200d}💻</div>",
            "<div dir=\"rtl\">Ada موعد</div>"
        );
        let sent = draft.replace("dir=\"auto\"", "dir=\"rtl\"");
        let mut id = None;
        // A saved draft, its send revision, and the same message in plain-only mode.
        for html in [Some(draft), Some(sent.as_str()), None] {
            let saved = core
                .save_draft(SaveDraftArgs {
                    draft_id: id,
                    account_id: 1,
                    from: None,
                    to: vec![Address {
                        name: None,
                        email: "alice@test.dev".into(),
                    }],
                    cc: vec![],
                    bcc: vec![],
                    subject: "Paragraph direction".into(),
                    body_text: text.into(),
                    body_html: html.map(str::to_owned),
                    mode: "new".into(),
                    in_reply_to_message_id: None,
                    in_reply_to_header: None,
                    attachments: vec![],
                    request_read_receipt: false,
                    importance: Default::default(),
                })
                .await
                .unwrap();
            id = Some(saved);
            let reopened = core.get_draft(saved).await.unwrap();
            assert_eq!(reopened.body_text, text);
            assert_eq!(reopened.body_html.as_deref(), html);
            let outgoing = build_outgoing(&core.db, &core.paths, 1, saved)
                .await
                .unwrap();
            let message = mail_parser::MessageParser::default()
                .parse(&outgoing.raw)
                .unwrap();
            let decoded = crate::mime::parse_message(&outgoing.raw).unwrap();
            let logical = decoded.text.unwrap().replace("\r\n", "\n");
            assert_eq!(logical.trim_end_matches('\n'), text);
            let rich = message.parts.iter().find_map(|part| match &part.body {
                mail_parser::PartType::Html(body) => Some(body.trim_end_matches(['\r', '\n'])),
                _ => None,
            });
            assert_eq!(rich, html);
            if let Some(expected) = html {
                assert!(decoded.html.unwrap().contains(expected));
                assert_eq!(crate::signatures::sanitize_html(expected), expected);
            }
        }
    }

    #[test]
    fn timed_out_action_forces_a_fresh_session() {
        assert!(is_connection_failure("UID MOVE timed out after 30s"));
        assert!(is_connection_failure("connection closed"));
        assert!(!is_connection_failure("temporary mailbox quota"));
    }

    #[test]
    fn command_rejections_are_permanent_but_transport_errors_retry() {
        assert!(is_permanent(&CoreError::ImapRefused(
            "NO [NOPERM] permission denied".into()
        )));
        assert!(is_permanent(&CoreError::ImapRefused(
            "BAD invalid command".into()
        )));
        for busy in [
            "NO [UNAVAILABLE] Storage is down",
            "NO [INUSE] Mailbox is locked",
        ] {
            assert!(!is_permanent(&CoreError::ImapRefused(busy.into())));
        }
        // Only the server's own NO or BAD says so, not words of ours.
        assert!(!is_permanent(&CoreError::Imap("no IMAP session".into())));
        assert!(is_permanent(&CoreError::Smtp(
            "554 transaction failed".into()
        )));
        assert!(is_permanent(&CoreError::NotFound("source mailbox".into())));
        assert!(!is_permanent(&CoreError::Imap(
            "connection timed out".into()
        )));
        assert!(!is_permanent(&CoreError::Smtp(
            "451 temporary failure".into()
        )));
    }

    #[test]
    fn smtp_permanence_reads_reply_codes_not_ports() {
        for permanent in [
            "smtp.example.com:587: permanent error (553): 5.7.1 sender rejected",
            "SMTP STARTTLS failed: 554 5.7.0 TLS not available",
            "the server refused to send as a@example.com (smtp.example.com:465: permanent error (550): denied)",
            "550-5.7.1 multi-line rejection",
        ] {
            assert!(
                is_permanent(&CoreError::Smtp(permanent.into())),
                "{permanent}"
            );
        }
        for transient in [
            "smtp.example.com:587: Connection error: timed out",
            "smtp.example.com:587: transient error (451): 4.7.1 try again later",
            "smtp.example.com:587: transient error (450): 4.1.8 Sender address rejected: Domain not found",
            "smtp.example.com:5587: network error",
        ] {
            assert!(
                !is_permanent(&CoreError::Smtp(transient.into())),
                "{transient}"
            );
        }
    }

    fn optimistic_move(
        conn: &rusqlite::Connection,
        message_id: i64,
        thread_id: i64,
        target_folder: i64,
    ) -> repo::actions::PendingAction {
        let source_uid = repo::messages::get_row(conn, message_id)
            .unwrap()
            .unwrap()
            .uid;
        let action_id = repo::actions::enqueue(
            conn,
            1,
            "move",
            Some(message_id),
            Some(thread_id),
            &serde_json::json!({
                "srcFolderId": 1,
                "srcUid": source_uid,
                "targetFolderId": target_folder,
            }),
            None,
        )
        .unwrap();
        repo::messages::set_uid_and_folder(conn, message_id, target_folder, None).unwrap();
        repo::actions::get(conn, action_id).unwrap().unwrap()
    }

    #[test]
    fn terminal_move_failure_restores_the_remote_source_mapping() {
        let mut conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 1, 'Archive', 'archive')",
            [],
        )
        .unwrap();
        let (thread_id, message_id) =
            crate::db::testutil::seed_message(&conn, "sender@test.dev", "move", false);
        let source_uid = repo::messages::get_row(&conn, message_id)
            .unwrap()
            .unwrap()
            .uid;
        let action = optimistic_move(&conn, message_id, thread_id, 2);

        assert_eq!(
            mark_failed_and_rollback(&mut conn, &action, "server rejected move").unwrap(),
            Some(thread_id)
        );
        let restored = repo::messages::get_row(&conn, message_id).unwrap().unwrap();
        assert_eq!(restored.folder_id, Some(1));
        assert_eq!(restored.uid, source_uid);
        assert_eq!(
            repo::actions::get(&conn, action.id).unwrap().unwrap().state,
            "failed"
        );
    }

    /// Three moves in a row fail, each while the next one waits. The mail is
    /// still where the first took it from, if that folder is here.
    #[test]
    fn moves_that_failed_in_a_row_go_back_to_the_first() {
        // The folders that are gone by then, whether the first two failed
        // while the next one waited, and where the mail is shown.
        for (gone, waited, shown) in [
            ("0", true, (1, Some(1))),
            ("1", true, (3, None)),
            ("3", true, (1, Some(1))),
            ("1, 3", true, (4, None)),
            ("0", false, (3, None)),
        ] {
            let mut conn = crate::db::testutil::conn();
            crate::db::testutil::seed_account(&conn);
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path)
                   VALUES (2, 1, 'Trips'), (3, 1, 'Projects'), (4, 1, 'Later');",
            )
            .unwrap();
            let (thread, message) =
                crate::db::testutil::seed_message(&conn, "sender@test.dev", "Plans", false);
            let moves = [(1, 2), (2, 3), (3, 4)].map(|(from, to)| {
                let row = repo::messages::get_row(&conn, message).unwrap().unwrap();
                let payload = serde_json::json!({
                    "srcFolderId": from, "srcUid": row.uid, "targetFolderId": to,
                });
                repo::messages::set_uid_and_folder(&conn, message, to, None).unwrap();
                let (message, thread) = (Some(message), Some(thread));
                repo::actions::enqueue(&conn, 1, "move", message, thread, &payload, None).unwrap()
            });
            conn.execute_batch(&format!("DELETE FROM folders WHERE id IN ({gone})"))
                .unwrap();
            for id in moves {
                let action = repo::actions::get(&conn, id).unwrap().unwrap();
                mark_failed_and_rollback(&mut conn, &action, "refused").unwrap();
                if !waited {
                    conn.execute("UPDATE pending_actions SET finished_at = 0", [])
                        .unwrap();
                }
            }
            let row = repo::messages::get_row(&conn, message).unwrap().unwrap();
            let (folder, uid) = shown;
            assert_eq!(
                (row.folder_id, row.uid),
                (Some(folder), uid),
                "without {gone}"
            );
        }
    }

    #[test]
    fn older_failure_does_not_overwrite_a_completed_newer_move() {
        let mut conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2, 1, 'Archive', 'archive');
             INSERT INTO folders (id, account_id, path, role)
             VALUES (3, 1, 'Later', '');",
        )
        .unwrap();
        let (thread_id, message_id) =
            crate::db::testutil::seed_message(&conn, "sender@test.dev", "move race", false);
        let first = optimistic_move(&conn, message_id, thread_id, 2);
        let newer = repo::actions::enqueue(
            &conn,
            1,
            "move",
            Some(message_id),
            Some(thread_id),
            &serde_json::json!({
                "srcFolderId": 2,
                "srcUid": 84,
                "targetFolderId": 3,
            }),
            None,
        )
        .unwrap();
        repo::actions::set_state(&conn, newer, "done", None).unwrap();
        let newest = repo::actions::enqueue(
            &conn,
            1,
            "move",
            Some(message_id),
            Some(thread_id),
            &serde_json::json!({
                "srcFolderId": 3,
                "srcUid": 126,
                "targetFolderId": 2,
            }),
            None,
        )
        .unwrap();
        repo::actions::set_state(&conn, newest, "done", None).unwrap();

        assert_eq!(
            mark_failed_and_rollback(&mut conn, &first, "server rejected move").unwrap(),
            None
        );
        assert_eq!(
            repo::messages::get_row(&conn, message_id)
                .unwrap()
                .unwrap()
                .folder_id,
            Some(2)
        );
    }
}

#[cfg(test)]
pub(crate) mod sent_tests;

#[cfg(test)]
mod archive_folder_tests;

#[cfg(test)]
mod move_tests;

#[cfg(test)]
mod stand_in;

#[cfg(test)]
mod mark_folder_read_tests;
#[cfg(test)]
mod read_receipt_tests;
