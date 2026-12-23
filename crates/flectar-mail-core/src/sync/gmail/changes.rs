//! The changes of mail waiting for Gmail, in as few requests as they come to.
//!
//! What the user does to mail here, such as reading, archiving or moving it,
//! changes its labels on Gmail. messages.batchModify makes one change to a
//! thousand messages for the quota of ten changed one by one. So the changes
//! that wait go out by what they change: all messages to archive together,
//! then all to mark read. messages.batchDelete does the same for those to
//! delete for good.

use super::*;
use crate::db::repo::actions::PendingAction;
use std::collections::hash_map::Entry;

/// From this many messages on, one messages.batchModify costs no more than a
/// messages.modify for each.
const WORTH_A_BATCH: usize = (cost::MESSAGES_BATCH_MODIFY / cost::MESSAGES_MODIFY) as usize;

/// [`WORTH_A_BATCH`], for messages.batchDelete and messages.delete.
const WORTH_A_BATCH_TO_DELETE: usize =
    (cost::MESSAGES_BATCH_DELETE / cost::MESSAGES_DELETE) as usize;

/// Labels by their ids on Gmail, on or off.
pub(super) type Labels = BTreeMap<String, bool>;

/// What a waiting change does on Gmail.
struct LabelChange {
    /// The id of its message.
    message: String,
    /// The id of the message's conversation.
    conversation: Option<String>,
    labels: Labels,
    reach: Reach,
}

/// The mail a change reaches.
enum Reach {
    /// Its message.
    Message,
    /// Its message, through Gmail's own requests for Trash (see
    /// [`change_apart`]).
    Apart,
    /// All of its conversation.
    Conversation,
    /// Its message, and what else of its conversation is in Trash or Spam,
    /// whose label this is (see [`leave_trash_or_spam`]).
    Return(String),
}

/// Something to ask of Gmail for changes that wait.
pub(super) struct Request {
    ask: Ask,
    /// What it changes: messages, or one conversation.
    on: Vec<Changed>,
}

enum Ask {
    /// Nothing, as the changes come to nothing there or, with an error, as one
    /// can't be told to Gmail.
    Nothing(Result<()>),
    /// The same change of labels on every message.
    Messages(Labels),
    /// To delete every message for good.
    Delete,
    /// See [`Reach::Apart`].
    Apart(Labels),
    /// A change of labels on all of a conversation.
    Conversation(Labels),
    /// See [`Reach::Return`].
    Return {
        labels: Labels,
        conversation: String,
        hidden_by: String,
    },
}

/// A message or a conversation on Gmail, with the actions that change it.
pub(super) struct Changed {
    id: String,
    actions: Vec<PendingAction>,
}

/// Turns labels on and off in `labels` as `changed` says.
pub(super) fn change_labels(labels: &mut BTreeSet<String>, changed: &Labels) {
    for (label, on) in changed {
        if *on {
            labels.insert(label.clone());
        } else {
            labels.remove(label);
        }
    }
}

/// The labels of message `message_id` that the user changed here, when Gmail
/// hasn't heard of it yet.
pub(super) fn waiting_on(
    conn: &rusqlite::Connection,
    account_id: i64,
    message_id: i64,
) -> Result<Labels> {
    let mut labels = Labels::new();
    for action in repo::actions::waiting_on(conn, message_id)? {
        match label_change(conn, account_id, &action) {
            Ok(Some(change)) => labels.extend(change.labels),
            // It fails once its turn comes.
            Ok(None) | Err(CoreError::Other(_) | CoreError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(labels)
}

/// What `action` changes on Gmail, or None when Gmail doesn't have its
/// message.
fn label_change(
    conn: &rusqlite::Connection,
    account_id: i64,
    action: &PendingAction,
) -> Result<Option<LabelChange>> {
    let target = conn
        .prepare_cached(
            "SELECT m.gm_msgid, t.gm_thrid, m.is_draft
             FROM messages m LEFT JOIN threads t ON t.id = m.thread_id
             WHERE m.id = ?1 AND m.account_id = ?2",
        )?
        .query_row(params![action.message_id, account_id], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })
        .optional()?;
    let Some((Some(message), conversation, is_draft)) = target else {
        // A local draft-save action earlier in the ordered queue will assign
        // its id. Other local-only messages have no remote intent to replay.
        return Ok(None);
    };
    let from = match action.payload["srcFolderId"].as_i64() {
        Some(folder_id) => label_of_folder(conn, account_id, folder_id)?,
        None => None,
    };
    let from = from.as_deref();
    // An action on one message, made where mail lists do not group
    // conversations or where all of the conversation is here, must not reach
    // the rest of it.
    let message_only = action.payload["messageOnly"].as_bool() == Some(true);
    let mut reach = if message_only || conversation.is_none() {
        Reach::Message
    } else {
        Reach::Conversation
    };
    let labels = match action.kind.as_str() {
        "mark_read" => on_and_off(&[], &["UNREAD"]),
        "mark_unread" => on_and_off(&["UNREAD"], &[]),
        "star" | "unstar" => {
            reach = Reach::Message;
            Labels::from([("STARRED".into(), action.kind == "star")])
        }
        "archive" => on_and_off(&[], &["INBOX"]),
        "unarchive" => on_and_off(&["INBOX"], &[]),
        "trash" => {
            if from == Some("SPAM") && matches!(reach, Reach::Message) {
                reach = Reach::Apart;
            }
            into_trash(from)
        }
        "spam" => on_and_off(&["SPAM"], &["INBOX", "TRASH"]),
        "not_spam" => on_and_off(&["INBOX"], &["SPAM"]),
        "add_label" | "remove_label" => {
            let local_label_id = action.payload["labelId"]
                .as_i64()
                .ok_or_else(|| CoreError::Other("label action omitted labelId".into()))?;
            let label = linked_label(conn, account_id, local_label_id)?;
            Labels::from([(label, action.kind == "add_label")])
        }
        "move" => {
            let to = action.payload["targetFolderId"]
                .as_i64()
                .ok_or_else(|| CoreError::Other("move omitted targetFolderId".into()))?;
            let role = conn
                .prepare_cached("SELECT role FROM folders WHERE id = ?1")?
                .query_row(params![to], |row| row.get::<_, Option<String>>(0))
                .optional()?
                .flatten();
            let role = role.as_deref();
            let mut labels = match role {
                Some(roles::ARCHIVE) => on_and_off(&[], &["INBOX"]),
                Some(roles::INBOX) => on_and_off(&["INBOX"], &[]),
                Some(roles::SPAM) => on_and_off(&["SPAM"], &["INBOX"]),
                Some(roles::TRASH) => into_trash(from),
                _ => {
                    let to = label_of_folder(conn, account_id, to)?;
                    let mut labels = on_and_off(to.as_deref().as_slice(), from.as_slice());
                    // Google's labels guide says that a client can't apply
                    // these, and Gmail refuses the whole request that tries.
                    // A message keeps its own wherever it moves, as when Undo
                    // takes one out of Trash.
                    labels.retain(|label, _| !matches!(label.as_str(), "SENT" | "DRAFT"));
                    labels
                }
            };
            match (role, from) {
                // Undo of "spam" puts back only what was in Trash before.
                (Some(roles::TRASH), Some("SPAM")) => reach = Reach::Message,
                (Some(roles::TRASH), _) => {}
                (_, Some(hidden_by @ ("TRASH" | "SPAM"))) if !is_draft => {
                    // Mail deleted from Spam can have both labels.
                    labels.entry("TRASH".into()).or_insert(false);
                    labels.entry("SPAM".into()).or_insert(false);
                    // Mail deleted from the Inbox can still have its label,
                    // and would be back there. Only Undo takes mail back to
                    // Sent, so there it keeps the label: Gmail puts mail sent
                    // to oneself in the Inbox too, maybe unknown here yet.
                    if !matches!(role, Some(roles::SENT | roles::DRAFTS)) {
                        labels.entry("INBOX".into()).or_insert(false);
                    }
                    if matches!(reach, Reach::Conversation) {
                        reach = Reach::Return(hidden_by.into());
                    }
                }
                _ => {}
            }
            labels
        }
        _ => Labels::new(),
    };
    if is_draft {
        reach = Reach::Apart;
    } else if labels.is_empty() {
        // As when Undo takes sent mail out of the archive.
        reach = Reach::Message;
    }
    Ok(Some(LabelChange {
        message,
        conversation,
        labels,
        reach,
    }))
}

fn on_and_off(on: &[&str], off: &[&str]) -> Labels {
    let off = off.iter().map(|label| ((*label).to_owned(), false));
    let on = on.iter().map(|label| ((*label).to_owned(), true));
    off.chain(on).collect()
}

/// Mail goes to Trash from the folder that has the label `from`. It leaves the
/// Inbox if it was deleted there. Gmail can have it in the Inbox as well when
/// this device doesn't know, and that is left for Undo to find.
fn into_trash(from: Option<&str>) -> Labels {
    let mut labels = on_and_off(&["TRASH"], &[]);
    if let Some(from @ ("INBOX" | "SPAM")) = from {
        labels.insert(from.into(), false);
    }
    labels
}

fn label_of_folder(
    conn: &rusqlite::Connection,
    account_id: i64,
    folder_id: i64,
) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached(
            "SELECT provider_id FROM gmail_labels WHERE account_id = ?1 AND folder_id = ?2",
        )?
        .query_row(params![account_id, folder_id], |row| row.get(0))
        .optional()?)
}

/// The id on Gmail of the label `local_label_id`. A change to one that Gmail
/// is still to make waits for its next try, and any other without an id fails.
fn linked_label(
    conn: &rusqlite::Connection,
    account_id: i64,
    local_label_id: i64,
) -> Result<String> {
    if let Some(id) = repo::gmail::provider_label_for_local(conn, account_id, local_label_id)? {
        return Ok(id);
    }
    let label = repo::labels::get(conn, local_label_id)?
        .ok_or_else(|| CoreError::NotFound(format!("label {local_label_id}")))?;
    let name = format!("label '{}' on Gmail", label.name);
    if repo::gmail::label_is_to_come(conn, account_id, local_label_id)? {
        return Err(CoreError::Other(format!("{name} is still to be made")));
    }
    Err(CoreError::NotFound(name))
}

/// The id on Gmail of the message that `action` deletes for good. A draft can
/// have only the id of the draft.
fn message_to_delete(
    conn: &rusqlite::Connection,
    action: &PendingAction,
) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT gm_msgid FROM messages WHERE id = ?1")?
        .query_row(params![action.message_id], |row| row.get(0))
        .optional()?
        .flatten())
}

/// The requests for the changes at the front of `waiting`, which it takes from
/// there: those of labels, and messages to delete for good. It stops at an
/// action of another kind, which keeps its place among them. A change to a
/// whole conversation keeps its place among those to messages of that
/// conversation too, so it stops between them.
pub(super) fn plan(
    conn: &rusqlite::Connection,
    account_id: i64,
    waiting: &mut VecDeque<PendingAction>,
) -> Result<Vec<Request>> {
    struct Message {
        on: Changed,
        labels: Labels,
        apart: bool,
    }
    let mut requests = Vec::<Request>::new();
    let mut messages = Vec::<Message>::new();
    let mut message_at = HashMap::<String, usize>::new();
    // Each conversation's last request, if it changes as a whole.
    let mut conversations = HashMap::<String, Option<usize>>::new();
    let mut to_delete = Vec::<Changed>::new();
    let taken = |action: &mut PendingAction| changes_labels(&action.kind) || deletes(&action.kind);
    while let Some(action) = waiting.pop_front_if(taken) {
        if deletes(&action.kind) {
            let Some(id) = message_to_delete(conn, &action)? else {
                waiting.push_front(action);
                break;
            };
            to_delete.push(Changed {
                id,
                actions: vec![action],
            });
            continue;
        }
        let alone = |action| Changed {
            id: String::new(),
            actions: vec![action],
        };
        let change = match label_change(conn, account_id, &action) {
            Ok(Some(change)) => change,
            Ok(None) => {
                messages.push(Message {
                    on: alone(action),
                    labels: Labels::new(),
                    apart: false,
                });
                continue;
            }
            Err(error @ (CoreError::Other(_) | CoreError::NotFound(_))) => {
                requests.push(Request {
                    ask: Ask::Nothing(Err(error)),
                    on: vec![alone(action)],
                });
                continue;
            }
            Err(error) => return Err(error),
        };
        let as_a_whole = matches!(change.reach, Reach::Conversation | Reach::Return(_));
        let conversation = change.conversation.unwrap_or_default();
        let last = conversations.get(&conversation).copied();
        if last.is_some_and(|last| last.is_some() != as_a_whole) && !conversation.is_empty() {
            waiting.push_front(action);
            break;
        }
        let request = match change.reach {
            Reach::Message | Reach::Apart => {
                let at = *message_at.entry(change.message.clone()).or_insert_with(|| {
                    messages.push(Message {
                        on: Changed {
                            id: change.message,
                            actions: Vec::new(),
                        },
                        labels: Labels::new(),
                        apart: false,
                    });
                    messages.len() - 1
                });
                let message = &mut messages[at];
                // Of two changes to a label, the later one counts.
                message.labels.extend(change.labels);
                message.apart |= matches!(change.reach, Reach::Apart);
                message.on.actions.push(action);
                conversations.insert(conversation, None);
                continue;
            }
            Reach::Conversation => {
                let mut labels = change.labels;
                if labels.get("TRASH") == Some(&true) {
                    labels = on_and_off(&["TRASH"], &[]);
                }
                // One request does for all its messages.
                if let Some(at) = last.flatten()
                    && let Ask::Conversation(asked) = &requests[at].ask
                    && *asked == labels
                {
                    requests[at].on[0].actions.push(action);
                    continue;
                }
                Request {
                    ask: Ask::Conversation(labels),
                    on: vec![Changed {
                        id: conversation.clone(),
                        actions: vec![action],
                    }],
                }
            }
            Reach::Return(hidden_by) => Request {
                ask: Ask::Return {
                    labels: change.labels,
                    conversation: conversation.clone(),
                    hidden_by,
                },
                on: vec![Changed {
                    id: change.message,
                    actions: vec![action],
                }],
            },
        };
        conversations.insert(conversation, Some(requests.len()));
        requests.push(request);
    }
    let mut same_change = HashMap::<Labels, usize>::new();
    for Message { on, labels, apart } in messages {
        if apart {
            requests.push(Request {
                ask: Ask::Apart(labels),
                on: vec![on],
            });
            continue;
        }
        // Gmail refuses a request that changes no label.
        let ask = if labels.is_empty() {
            Ask::Nothing(Ok(()))
        } else {
            Ask::Messages(labels.clone())
        };
        match same_change.entry(labels) {
            Entry::Occupied(at) => requests[*at.get()].on.push(on),
            Entry::Vacant(at) => {
                at.insert(requests.len());
                requests.push(Request { ask, on: vec![on] });
            }
        }
    }
    // Last, as what else waits for such a message came before.
    if !to_delete.is_empty() {
        requests.push(Request {
            ask: Ask::Delete,
            on: to_delete,
        });
    }
    Ok(requests)
}

fn deletes(kind: &str) -> bool {
    kind == "delete_permanently"
}

/// Makes `request` of the mailbox API at `base`, and notes how it went on the
/// actions it is for. It returns an error that ends the pass, as when Gmail
/// asks to wait. `left` is how many requests may go out before sync gets a
/// turn.
pub(super) async fn send(
    api: &GmailApi,
    base: &str,
    request: Request,
    left: &mut usize,
) -> Result<()> {
    let on = claim(api, request.on).await?;
    let Some(id) = on.first().map(|changed| changed.id.clone()) else {
        return Ok(());
    };
    let result = match request.ask {
        Ask::Messages(labels) => {
            return change_messages(api, base, on, Some(&labels), left).await;
        }
        Ask::Delete => return change_messages(api, base, on, None, left).await,
        Ask::Nothing(result) => return settle(api, actions_of(on), result).await,
        Ask::Apart(labels) => change_apart(api, base, &id, labels).await,
        Ask::Conversation(labels) if labels.get("TRASH") == Some(&true) => {
            api.trash_thread(base, &id).await
        }
        Ask::Conversation(labels) => api.modify_thread(base, &id, &labels).await,
        Ask::Return {
            labels,
            conversation,
            hidden_by,
        } => leave_trash_or_spam(api, base, &id, &labels, &conversation, &hidden_by).await,
    };
    *left = left.saturating_sub(1);
    settle(api, actions_of(on), result).await
}

/// Claims the actions of `on`, and returns what it got all of. Until then,
/// Undo can take one back. What lost one that way keeps its others waiting,
/// and they go out with the next plan.
async fn claim(api: &GmailApi, on: Vec<Changed>) -> Result<Vec<Changed>> {
    let mut claimed = Vec::with_capacity(on.len());
    for some in in_parts(on, crate::CHANGES_AT_ONCE) {
        let (got, ended) = api
            .ctx
            .db
            .write(move |conn| {
                let mut tx = conn.transaction()?;
                let (mut got, mut ended) = (Vec::new(), Vec::new());
                for changed in some {
                    let step = tx.savepoint()?;
                    let claims = changed
                        .actions
                        .iter()
                        .map(|action| repo::actions::claim(&step, action.id))
                        .collect::<Result<Option<Vec<_>>>>()?;
                    if let Some(claims) = claims {
                        step.commit()?;
                        ended.extend(claims.into_iter().flatten());
                        got.push(changed);
                    }
                }
                tx.commit()?;
                Ok((got, ended))
            })
            .await?;
        crate::queue::tell_ended(&api.ctx.bus, ended);
        claimed.extend(got);
    }
    Ok(claimed)
}

/// Lets the claimed actions of `on` wait again, as they did.
async fn release(api: &GmailApi, on: Vec<Changed>) -> Result<()> {
    let ids = actions_of(on).into_iter().map(|action| action.id);
    crate::queue::note_each(&api.ctx, &ids.collect::<Vec<_>>(), |conn, id| {
        repo::actions::set_state(conn, id, "pending", None)
    })
    .await
}

fn actions_of(on: Vec<Changed>) -> Vec<PendingAction> {
    on.into_iter().flat_map(|changed| changed.actions).collect()
}

/// Changes the `labels` of `messages`, or deletes them for good without any,
/// one by one or, when that costs no more, at once.
///
/// Gmail can refuse a whole batch over one message, and Google doesn't say
/// when it does, as for one deleted for good elsewhere. Such a batch is halved
/// until that message is by itself, so the others still change.
async fn change_messages(
    api: &GmailApi,
    base: &str,
    messages: Vec<Changed>,
    labels: Option<&Labels>,
    left: &mut usize,
) -> Result<()> {
    let (most, worth_a_batch) = match labels {
        Some(_) => (MODIFY_BATCH_SIZE, WORTH_A_BATCH),
        None => (DELETE_BATCH_SIZE, WORTH_A_BATCH_TO_DELETE),
    };
    // What failed before, as with a server error, goes out in ever smaller
    // batches. Should it be over one message, only that one runs out of tries.
    let tried = messages.iter().flat_map(|message| &message.actions);
    let tried = tried.map(|action| action.attempts).max().unwrap_or(0);
    let mut parts = in_parts(messages, most >> (2 * tried.clamp(0, 4)));
    parts.reverse();
    while let Some(mut part) = parts.pop() {
        if *left == 0 {
            parts.push(part);
            return release(api, parts.into_iter().flatten().collect()).await;
        }
        if (2..worth_a_batch).contains(&part.len()) {
            parts.extend(in_parts(part, 1).into_iter().rev());
            continue;
        }
        *left -= 1;
        let ids = part.iter().map(|message| message.id.as_str());
        let result = match (labels, ids.collect::<Vec<_>>().as_slice()) {
            (Some(labels), [id]) => api.modify_message(base, id, labels).await,
            (Some(labels), ids) => api.modify_messages(base, ids, labels).await,
            (None, [id]) => api.delete_message(base, id).await,
            (None, ids) => api.delete_messages(base, ids).await,
        };
        if part.len() > 1 && result.as_ref().is_err_and(refused) {
            let rest = part.split_off(part.len() / 2);
            parts.extend([rest, part]);
            continue;
        }
        let actions = actions_of(part);
        let result = match (labels, result) {
            (None, Ok(())) => {
                let gone = actions.iter().filter_map(|action| action.message_id);
                crate::sync::finish_permanent_deletes(&api.ctx, gone.collect()).await
            }
            (_, result) => result,
        };
        if let Err(error) = settle(api, actions, result).await {
            // The next request would meet it too.
            release(api, parts.into_iter().flatten().collect()).await?;
            return Err(error);
        }
    }
    Ok(())
}

/// Changes the labels of message `id` where Gmail has requests of its own for
/// Trash.
///
/// A draft takes no other label changes, Google's labels guide says. And only
/// that request knows what becomes of the SPAM label of mail that the user
/// deletes: to take it off could tell Gmail that the mail isn't spam.
async fn change_apart(api: &GmailApi, base: &str, id: &str, mut labels: Labels) -> Result<()> {
    match labels.remove("TRASH") {
        Some(true) => {
            labels.remove("SPAM");
            api.trash_message(base, id).await?;
        }
        Some(false) => api.untrash_message(base, id).await?,
        None => {}
    }
    if labels.is_empty() {
        return Ok(());
    }
    api.modify_message(base, id, &labels).await
}

/// Takes message `id` out of Trash or Spam, whose label is `hidden_by`, with
/// its other `labels`, and then the rest of its conversation.
///
/// Gmail deletes what stays there after 30 days, and Google documents no other
/// label that takes mail out. TRASH and SPAM are labels a client may change, so
/// messages.modify does it all in one request, for the quota of
/// messages.untrash, which would need that request too.
///
/// Each message of a conversation has its own move, as each goes back to its
/// own folder: one to the Inbox, another only to Sent. So its labels change on
/// it alone. But deleting the conversation took all of it on Gmail, with
/// messages whose own move Undo cancelled before it ran, and others that this
/// device didn't have. The second request takes those out as well. From Trash
/// that is threads.untrash, which Google documents for all messages of the
/// thread, while no label can be applied to a draft among them. Spam has no
/// such method. The request comes last, so if it fails the message is where
/// the user put it, and both can run again.
async fn leave_trash_or_spam(
    api: &GmailApi,
    base: &str,
    id: &str,
    labels: &Labels,
    conversation: &str,
    hidden_by: &str,
) -> Result<()> {
    api.modify_message(base, id, labels).await?;
    if hidden_by == "TRASH" {
        api.untrash_thread(base, conversation).await
    } else {
        let rest = on_and_off(&[], &[hidden_by]);
        api.modify_thread(base, conversation, &rest).await
    }
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod changes_tests;
