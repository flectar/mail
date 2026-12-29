//! Archiving a conversation together with the answer to it (#1862).
//!
//! The send carries the archive in its payload, so the two stay together when
//! the app closes in between. With time to undo, the conversation goes at once,
//! and without any it goes once the message is out. So does one that Archive
//! would end a snooze or a reminder of, as nothing brings those back. It comes
//! back when the message doesn't go out, and while the message waits for the
//! user. The server hears of the archive when the message is due, and not
//! before: while the computer sleeps, nothing here could take it back.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{ActionKind, ActionParams, ArchiveFrom, now_ms};
use crate::{Core, SyncCmd, by_itself};

/// How long after its time a message may still wait before its conversation
/// comes back. [`Core::wait_for_send`] gives up on it sooner, so this is for
/// one that nobody waits for, such as after a restart without a network.
const LATE_MS: i64 = crate::SEND_START_TIMEOUT.as_millis() as i64;

/// The conversation to archive with the answer to it, as it was when the
/// answer was begun.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveAnswered {
    /// The message that is answered or forwarded. Its conversation is looked up
    /// again when it goes, as conversations are joined.
    pub message_id: i64,
    /// The newest message the conversation had. With one from somebody else
    /// after it, nothing is archived.
    pub newest: i64,
    /// Only the message itself, as a list without conversations shows it.
    pub alone: bool,
    /// What Archive takes in the list where the answer was begun.
    pub from: ArchiveFrom,
}

/// Why the folders kept an answered conversation from being archived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotArchived {
    /// The account with this address has no archive folder.
    NoArchive(String),
    /// They don't let the user move it.
    NotAllowed,
}

/// What became of the conversation that was to be archived.
enum Outcome {
    /// It went, with these actions.
    Archived(i64, Vec<i64>),
    /// It stays. Without a reason there is nothing to tell of.
    Stays(Option<NotArchived>),
}

/// What a send's payload has in `archive`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Carried {
    #[serde(flatten)]
    archive: ArchiveAnswered,
    /// When the message was to go out.
    due: i64,
    /// The archive's actions, or none while it hasn't been made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    actions: Option<Vec<i64>>,
    /// It was to be made, but the conversation stays where it is.
    #[serde(default)]
    stays: bool,
    /// Why, if the user is to hear of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    why: Option<NotArchived>,
    /// The message went out or won't, so nothing is left to do.
    #[serde(default)]
    ended: bool,
}

/// The sends that carry an archive and haven't ended.
pub(crate) struct AnsweredArchives {
    open: tokio::sync::Mutex<BTreeSet<i64>>,
    /// When the app started. A message that was due before had no chance to
    /// go out until then.
    since: i64,
}

impl AnsweredArchives {
    pub(crate) fn new() -> Self {
        Self {
            open: Default::default(),
            since: now_ms(),
        }
    }
}

/// What is to happen to the archive of a send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The message is out.
    Finish,
    /// It won't go out.
    TakeBack,
    /// It waits longer than usual, for the user or for a server.
    TakeBackForNow,
    Wait,
}

/// SQL for what `path` in `archive` says, or NULL in a payload that can't be
/// read, over which a whole statement would fail otherwise.
fn archive_sql(path: &str) -> String {
    format!("CASE WHEN json_valid(payload) THEN json_extract(payload, '$.archive{path}') END")
}

fn carried(conn: &Connection, send: i64) -> Result<Option<Carried>> {
    let carried: Option<String> = conn
        .query_row(
            &format!(
                "SELECT {} FROM pending_actions WHERE id = ?1 AND kind = 'send'",
                archive_sql("")
            ),
            [send],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(carried.and_then(|carried| {
        serde_json::from_str(&carried)
            .inspect_err(|error| tracing::warn!(%error, "a send's archive can't be read"))
            .ok()
    }))
}

fn write_carried(conn: &Connection, send: i64, carried: &Carried) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions SET payload = json_set(payload, '$.archive', json(?2))
         WHERE id = ?1",
        params![send, serde_json::to_string(carried)?],
    )?;
    Ok(())
}

/// When a message that still waits is late, for an app that started at `since`.
fn late_at(carried: &Carried, since: i64) -> i64 {
    carried.due.max(since) + LATE_MS
}

fn step(conn: &Connection, send: i64, carried: &Carried, now: i64, since: i64) -> Result<Step> {
    let (state, taken, asks) = conn.query_row(
        &format!(
            "SELECT state, {}, {} FROM pending_actions WHERE id = ?1",
            repo::actions::SEND_TAKEN,
            repo::graph_sends::WAITS_FOR_PERMISSION
        ),
        [send],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, bool>(2)?,
            ))
        },
    )?;
    Ok(match state.as_str() {
        _ if taken => Step::Finish,
        "done" => Step::Finish,
        "failed" | "cancelled" => Step::TakeBack,
        "pending" if carried.actions.is_none() => Step::Wait,
        "pending" if asks => Step::TakeBackForNow,
        "pending"
            if now >= late_at(carried, since)
                && !repo::actions::behind_another_send(conn, send)? =>
        {
            Step::TakeBackForNow
        }
        _ => Step::Wait,
    })
}

/// Archives what `carried` names, unless mail from somebody else came into the
/// conversation since. Returns the conversation, or none when it stays. That it
/// can't be archived keeps no message from going out.
fn make(tx: &Transaction, carried: &mut Carried) -> Result<Option<i64>> {
    let (thread, actions, why) = match archive(tx, &carried.archive)? {
        Outcome::Archived(thread, actions) => (Some(thread), actions, None),
        Outcome::Stays(why) => (None, Vec::new(), why),
    };
    carried.stays = thread.is_none();
    carried.why = why;
    carried.actions = Some(actions);
    Ok(thread)
}

/// The conversation the answered message is in now.
fn thread_of(conn: &Connection, archive: &ArchiveAnswered) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT thread_id FROM messages WHERE id = ?1",
            [archive.message_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

/// Whether the conversation is snoozed, or back because nobody replied.
/// Archive ends both for good.
fn ends_a_wait(conn: &Connection, archive: &ArchiveAnswered) -> Result<bool> {
    let Some(thread) = thread_of(conn, archive)? else {
        return Ok(false);
    };
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM snoozes WHERE thread_id = ?1)
             OR EXISTS (SELECT 1 FROM reply_reminders
                        WHERE thread_id = ?1 AND due_at IS NOT NULL)",
        [thread],
        |row| row.get(0),
    )?)
}

/// Whether Gmail would archive mail along that comes in before it hears of the
/// archive: it is asked for the whole conversation when some isn't here.
fn takes_new_mail(conn: &Connection, archive: &ArchiveAnswered) -> Result<bool> {
    let Some(thread) = thread_of(conn, archive)?.filter(|_| !archive.alone) else {
        return Ok(false);
    };
    let on_gmail: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM threads t JOIN accounts a ON a.id = t.account_id
                        WHERE t.id = ?1 AND a.mail_protocol = 'gmail')",
        [thread],
        |row| row.get(0),
    )?;
    Ok(on_gmail && !repo::gmail::conversation_is_here(conn, thread)?)
}

fn archive(tx: &Transaction, archive: &ArchiveAnswered) -> Result<Outcome> {
    let Some(thread) = thread_of(tx, archive)? else {
        return Ok(Outcome::Stays(None));
    };
    if !archive.alone && has_mail_after(tx, thread, archive.newest)? {
        return Ok(Outcome::Stays(None));
    }
    let only = archive.alone.then_some([archive.message_id]);
    let params = ActionParams {
        archive_from: archive.from,
        ..Default::default()
    };
    let applied = by_itself(tx, || {
        crate::apply_thread_action_in(
            tx,
            thread,
            only.as_ref().map(|only| only.as_slice()),
            ActionKind::Archive,
            Some(&params),
        )
    })?;
    Ok(match applied {
        Ok(applied) if applied.nothing_allowed() => Outcome::Stays(Some(NotArchived::NotAllowed)),
        Ok(applied) => Outcome::Archived(thread, applied.ids()),
        Err(CoreError::NoArchive(address)) => Outcome::Stays(Some(NotArchived::NoArchive(address))),
        Err(error) => {
            tracing::warn!(%error, "an answered conversation can't be archived");
            Outcome::Stays(None)
        }
    })
}

/// Whether the conversation has mail from somebody else that came after the
/// message `newest`. Mail in Trash and Spam doesn't count.
fn has_mail_after(conn: &Connection, thread: i64, newest: i64) -> Result<bool> {
    let thrown_away = repo::folders::trash_and_spam(conn)?;
    let mut later = conn.prepare_cached(
        "SELECT folder_id FROM messages
         WHERE thread_id = ?1 AND id > ?2 AND is_draft = 0 AND is_outgoing = 0",
    )?;
    let folders = later
        .query_map([thread, newest], |row| row.get::<_, Option<i64>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(folders
        .into_iter()
        .any(|folder| folder.is_none_or(|folder| !thrown_away.contains(&folder))))
}

/// Takes back those of `actions` whose mail nobody moved since. Returns the
/// conversations that came back.
fn bring_back(tx: &Transaction, actions: &[i64]) -> Result<Vec<i64>> {
    let mut last = Vec::with_capacity(actions.len());
    for &action in actions {
        let moved_since: bool = tx.query_row(
            "SELECT EXISTS (
               SELECT 1 FROM pending_actions archive
               JOIN pending_actions later ON later.message_id = archive.message_id
               WHERE archive.id = ?1 AND later.id > ?1
                 AND later.kind IN ('archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
                 AND later.state IN ('pending', 'inflight', 'done'))",
            [action],
            |row| row.get(0),
        )?;
        if !moved_since {
            last.push(action);
        }
    }
    let reverted = crate::revert_actions_in(tx, &last)?;
    if let Some(error) = reverted.failed {
        tracing::warn!(%error, "an answered conversation couldn't be brought back");
    }
    if reverted.kept {
        // Mail may leave the Inbox of a shared mailbox and not go back.
        tracing::warn!("an answered conversation may not go back to where it was");
    }
    Ok(reverted.threads)
}

/// Has the send `send`, which is due at `due`, carry `wish`. With `at_once` the
/// conversation goes now, unless that would end a snooze or a reminder, or
/// take new mail along. Returns that conversation.
pub(crate) fn carry(
    tx: &Transaction,
    send: i64,
    wish: ArchiveAnswered,
    due: i64,
    at_once: bool,
) -> Result<Option<i64>> {
    let mut carried = Carried {
        archive: wish,
        due,
        actions: None,
        stays: false,
        why: None,
        ended: false,
    };
    let later = ends_a_wait(tx, &carried.archive)? || takes_new_mail(tx, &carried.archive)?;
    let thread = if at_once && !later {
        let thread = make(tx, &mut carried)?;
        due_at(tx, &carried, due)?;
        thread
    } else {
        None
    };
    write_carried(tx, send, &carried)?;
    Ok(thread)
}

/// Has the archive's actions wait until `at`.
fn due_at(tx: &Connection, carried: &Carried, at: i64) -> Result<()> {
    for action in carried.actions.iter().flatten() {
        tx.execute(
            "UPDATE pending_actions SET not_before = ?2 WHERE id = ?1 AND state = 'pending'",
            [*action, at],
        )?;
    }
    Ok(())
}

/// The send `send` goes out now rather than at its time, as when the app ends,
/// and what it archives goes with it.
pub(crate) fn hurry(tx: &Connection, send: i64) -> Result<()> {
    match carried(tx, send)? {
        Some(carried) => due_at(tx, &carried, now_ms()),
        None => Ok(()),
    }
}

/// Brings back what a send of the draft `draft` that hasn't gone out archived,
/// before the draft is queued again.
pub(crate) fn drop_for_draft(tx: &Transaction, draft: i64) -> Result<Vec<i64>> {
    let sends = tx
        .prepare_cached(&format!(
            "SELECT id FROM pending_actions
             WHERE message_id = ?1 AND kind = 'send' AND state <> 'done' AND {} IS NOT NULL",
            archive_sql("")
        ))?
        .query_map([draft], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    let mut threads = Vec::new();
    for send in sends {
        if let Some(carried) = carried(tx, send)?.filter(|carried| !carried.ended)
            && step(tx, send, &carried, 0, 0)? != Step::Finish
        {
            threads.extend(end(tx, send, carried, Step::TakeBack)?);
        }
    }
    Ok(threads)
}

/// Does `step` for a send. Returns the conversations that changed.
fn end(tx: &Transaction, send: i64, mut carried: Carried, step: Step) -> Result<Vec<i64>> {
    let threads = match step {
        Step::Wait => return Ok(Vec::new()),
        Step::Finish => {
            carried.ended = true;
            match carried.actions {
                Some(_) => Vec::new(),
                None => make(tx, &mut carried)?.into_iter().collect(),
            }
        }
        Step::TakeBack | Step::TakeBackForNow => {
            carried.ended = step == Step::TakeBack;
            bring_back(tx, &carried.actions.take().unwrap_or_default())?
        }
    };
    write_carried(tx, send, &carried)?;
    Ok(threads)
}

/// The sends that carry an archive and haven't ended.
fn unfinished(conn: &Connection) -> Result<BTreeSet<i64>> {
    Ok(conn
        .prepare(&format!(
            "SELECT id FROM pending_actions WHERE kind = 'send' AND {} IS 0",
            archive_sql(".ended")
        ))?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// What a look at the open sends found.
#[derive(Default)]
struct Look {
    /// Those with something to do now.
    due: Vec<(i64, Carried, Step)>,
    /// Those that go on.
    open: BTreeSet<i64>,
    /// When the first of them is late. Of all else an event tells, also of the
    /// end of another send that holds up a late one.
    next: Option<i64>,
}

fn look(conn: &Connection, sends: &BTreeSet<i64>, now: i64, since: i64) -> Result<Look> {
    let mut look = Look::default();
    for &send in sends {
        let Some(carried) = carried(conn, send)?.filter(|carried| !carried.ended) else {
            continue;
        };
        let step = step(conn, send, &carried, now, since)?;
        if matches!(step, Step::Wait | Step::TakeBackForNow) {
            look.open.insert(send);
        }
        if step != Step::Wait {
            look.due.push((send, carried, step));
        } else if carried.actions.is_some() {
            let late = Some(late_at(&carried, since)).filter(|&late| late > now);
            look.next = look.next.into_iter().chain(late).min();
        }
    }
    Ok(look)
}

impl Core {
    /// The conversation `thread_id` as it is now, to archive it with an answer
    /// that is begun (see [`Core::queue_send_and_archive`]), or with `alone`
    /// only its message `message_id`. Without one it is the newest that is
    /// answered. None when the conversation has no such message.
    pub async fn archive_answered(
        &self,
        thread_id: i64,
        message_id: Option<i64>,
        alone: bool,
        from: ArchiveFrom,
    ) -> Result<Option<ArchiveAnswered>> {
        let (answered, newest) = self
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT MAX(id) FILTER (WHERE id = COALESCE(?2, id)), MAX(id) FROM messages
                     WHERE thread_id = ?1 AND is_draft = 0",
                    params![thread_id, message_id],
                    |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
                )?)
            })
            .await?;
        Ok(answered
            .zip(newest)
            .map(|(message_id, newest)| ArchiveAnswered {
                message_id,
                newest,
                alone,
                from,
            }))
    }

    /// The actions that archived the conversation with the send `send`, which
    /// Undo takes back. None when it carries no archive, as long as the archive
    /// waits for the message to go out, and when the conversation stays or came
    /// back.
    pub async fn archived_with(&self, send: i64) -> Result<Option<Vec<i64>>> {
        self.db
            .read(move |conn| {
                Ok(carried(conn, send)?
                    .filter(|carried| !carried.stays)
                    .and_then(|carried| carried.actions))
            })
            .await
    }

    /// Why the conversation that was to be archived with the send `send` stays,
    /// if the folders are the reason.
    pub async fn not_archived_with(&self, send: i64) -> Result<Option<NotArchived>> {
        self.db
            .read(move |conn| Ok(carried(conn, send)?.and_then(|carried| carried.why)))
            .await
    }

    /// Finds the sends an earlier run of the app left.
    async fn find_answered_archives(&self) {
        match self.db.read(|conn| unfinished(conn)).await {
            Ok(found) => self.answered_archives.open.lock().await.extend(found),
            Err(error) => {
                tracing::warn!(%error, "the conversations to archive can't be looked up");
            }
        }
    }

    /// Tells of the conversations that changed when `send` began to carry an
    /// archive, and has the archive follow the send from now on.
    pub(crate) async fn follow_answered_archive(&self, send: i64, threads: Vec<i64>) {
        self.answered_archives.open.lock().await.insert(send);
        self.tell_answered(threads).await;
    }

    pub(crate) async fn tell_answered(&self, mut thread_ids: Vec<i64>) {
        if thread_ids.is_empty() {
            return;
        }
        thread_ids.sort_unstable();
        thread_ids.dedup();
        self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        self.nudge(None, || SyncCmd::RunActions).await;
    }

    /// Archives or brings back the conversations of the sends that ended or
    /// that wait for the user. Returns when to look again, if no event tells of
    /// it.
    pub(crate) async fn settle_answered_archives(&self) -> Option<i64> {
        let mut open = self.answered_archives.open.lock().await;
        if open.is_empty() {
            return None;
        }
        match self.settle_these(open.clone()).await {
            Ok((found, threads)) => {
                *open = found.open;
                drop(open);
                self.tell_answered(threads).await;
                found.next
            }
            Err(error) => {
                tracing::warn!(%error, "archiving answered conversations failed");
                Some(now_ms() + LATE_MS)
            }
        }
    }

    async fn settle_these(&self, sends: BTreeSet<i64>) -> Result<(Look, Vec<i64>)> {
        let since = self.answered_archives.since;
        let all = sends.clone();
        let found = self
            .db
            .read(move |conn| look(conn, &all, now_ms(), since))
            .await?;
        if found.due.is_empty() {
            return Ok((found, Vec::new()));
        }
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut found = look(&tx, &sends, now_ms(), since)?;
                let mut threads = Vec::new();
                for (send, carried, step) in std::mem::take(&mut found.due) {
                    threads.extend(end(&tx, send, carried, step)?);
                }
                tx.commit()?;
                Ok((found, threads))
            })
            .await
    }

    /// Long-lived loop: has the archives follow their sends.
    pub(crate) async fn answered_archive_loop(&self) {
        use tokio::sync::broadcast::error::RecvError;
        let mut events = self.bus.subscribe();
        self.find_answered_archives().await;
        loop {
            let next = self.settle_answered_archives().await;
            let late = async {
                match next {
                    Some(at) => crate::wall_clock::until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::pin!(late);
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Ok(
                            CoreEvent::ActionState { .. }
                            | CoreEvent::SendPermissionsChanged
                            | CoreEvent::MailUpdated { .. },
                        )
                        | Err(RecvError::Lagged(_)) => break,
                        Ok(_) => {}
                        Err(RecvError::Closed) => return,
                    },
                    () = &mut late => break,
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "answered_archive_tests.rs"]
mod tests;
