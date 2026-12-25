//! The changes of mail waiting for an Exchange server, many with a request
//! (#809).
//!
//! A request to Exchange Web Services changes a hundred messages as well as
//! one, and Microsoft Graph takes twenty requests at once. The server answers
//! for each message. So what waits goes out by what it does: first all marks,
//! then all moves to a folder, and so on. What can't go that way goes by
//! itself (see [`crate::sync::exchange_actions`]).
//!
//! EWS gives an item a new id when it moves, so a message's id here is
//! the one the server has it under as long as each move it makes records
//! the id that comes back. A message the server no longer has under that
//! id was deleted or moved elsewhere, as on another device: it's forgotten
//! here, and its folder's sync brings it back from wherever it is now.
//! Graph keeps the same id across moves, so a queued deletion must also
//! match the folder the user acted on.

use super::batch::{self, actions_of, in_parts, put_off, release};
use super::*;
use crate::db::repo::actions::{PendingAction, marks_mail};
use crate::db::repo::ews::Removed;
use crate::exchange::changes::{CHANGED_MOST, FolderRef, Marks};
use crate::exchange::{Client, Problem};
use crate::graph::mail::{BATCH_MOST, Mail};
use crate::sync::exchange::{Mailbox, publish};
use crate::sync::exchange_actions::{ITEM_NOT_FOUND, server_id};
use std::collections::{BTreeMap, HashMap};

/// The actions planned at once.
const PLANNED_MOST: i64 = 1_000;

/// What Exchange answers for the items of a request that it didn't get to.
const STOPPED: &str = "ErrorBatchProcessingStopped";

/// A message with the actions that a change to it carries out.
type Changed = batch::Changed<Ids>;

/// The ids of a message, here and on the server.
struct Ids {
    here: i64,
    there: String,
}

/// What a request does to the messages it names, in the order it goes out: a
/// message has another id once it moved.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Change {
    /// Marks each as its actions say.
    Mark,
    /// Moves them to the folder with this id on the server.
    Move(String),
    /// Deletes them for good. On Graph only what is still in the folder `from`
    /// goes, one of this device's.
    Delete {
        from: Option<i64>,
        transferred: bool,
    },
}

/// What became of a message.
enum Outcome {
    /// It is changed. Once moved, it has this id, if the server told.
    Done(Option<String>),
    /// The server doesn't have it under its id any more.
    Gone,
    /// It wasn't deleted, as another client had moved it to this folder.
    Elsewhere(String),
    /// The server didn't get to it, for this reason.
    Stopped(CoreError),
    Failed(CoreError),
}

/// What goes out next.
#[derive(Default)]
struct Plan {
    /// The server has nothing to do for these.
    nothing: Vec<PendingAction>,
    /// The server doesn't have the folder that these go to.
    nowhere: Vec<PendingAction>,
    /// The changes to mail sent here, by its id here. Where the server has it
    /// isn't known yet.
    sent: Vec<batch::Changed<i64>>,
    /// Mail that failed to change before has a place of its own, by how often,
    /// so that it doesn't make the others fail.
    changes: BTreeMap<(Change, i64), Vec<Changed>>,
    /// This one goes by itself.
    alone: Vec<PendingAction>,
}

/// Carries out what is due on the account's Exchange server, but its sends,
/// for as long as sync can wait.
pub(super) async fn execute(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &Mailbox,
) -> Result<ActionSliceResult> {
    let turn = batch::Turn::begin(ctx, config);
    let mut on_exchange = OnExchange { turn, client };
    on_exchange.run().await?;
    on_exchange.turn.end().await
}

/// The marks that `actions` give a message. The later one of two counts.
fn marks_of(actions: &[PendingAction]) -> Marks {
    let mut marks = Marks::default();
    for action in actions {
        match action.kind.as_str() {
            "mark_read" => marks.read = Some(true),
            "mark_unread" => marks.read = Some(false),
            "star" => marks.flagged = Some(true),
            "unstar" => marks.flagged = Some(false),
            _ => {}
        }
    }
    marks
}

/// Plans the changes at the front of the queue, up to an action of another
/// kind, which keeps its place among them.
fn plan(conn: &rusqlite::Connection, account_id: i64, on_graph: bool) -> Result<Plan> {
    let due = repo::actions::due_except_send(conn, account_id, now_ms(), PLANNED_MOST)?;
    let mut plan = Plan::default();
    // The actions on each message, in order.
    let mut messages = Vec::<(i64, Vec<PendingAction>)>::new();
    let mut place_of = HashMap::new();
    for action in due {
        // Exchange has no labels of an account's own, as Gmail and JMAP
        // keywords are: they stay this device's, as on IMAP servers that keep
        // no keywords. Tabs are this device's alone.
        let here = matches!(
            action.kind.as_str(),
            "add_label" | "remove_label" | "snooze" | "unsnooze" | "show_in"
        );
        let changes = marks_mail(&action.kind) || takes_away(&action.kind);
        // The message is gone since. A sent draft's copy in Drafts has none
        // here either, and is named by its id there.
        let gone = action.message_id.is_none() && action.payload["ewsId"].is_null();
        if here || (changes && gone) {
            plan.nothing.push(action);
        } else if let Some(message_id) = action.message_id
            && changes
        {
            let place = *place_of.entry(message_id).or_insert(messages.len());
            if place == messages.len() {
                messages.push((message_id, Vec::new()));
            }
            let actions = &mut messages[place].1;
            // What comes after a move waits for the next plan: only then is
            // the message's new id known.
            if actions.last().is_none_or(|last| !takes_away(&last.kind)) {
                actions.push(action);
            }
        } else {
            if messages.is_empty() && plan.nothing.is_empty() {
                plan.alone.push(action);
            }
            break;
        }
    }

    for (here, mut actions) in messages {
        let mut last = None;
        if let Some(action) = actions.pop_if(|last| takes_away(&last.kind)) {
            if deletes(&action.kind) {
                let from = action.payload["folderId"].as_i64().filter(|_| on_graph);
                let transferred = on_graph && action.kind == "remove_transferred";
                last = Some((Change::Delete { from, transferred }, action));
            } else {
                let to = action.payload["targetFolderId"].as_i64();
                let to = to.map(|to| repo::ews::folder_ews_id(conn, account_id, to));
                match to.transpose()?.flatten() {
                    Some(to) => last = Some((Change::Move(to), action)),
                    None => plan.nowhere.push(action),
                }
            }
        }
        let message = repo::ews::server_message(conn, here)?;
        let Some(there) = message.as_ref().and_then(|message| message.ews_id.clone()) else {
            actions.extend(last.map(|(_, action)| action));
            let sent = |message: repo::ews::ServerMessage| {
                message.is_outgoing && message.message_id.is_some()
            };
            if !message.is_some_and(sent) {
                plan.nothing.extend(actions);
            } else if !actions.is_empty() {
                plan.sent.push(batch::Changed { id: here, actions });
            }
            continue;
        };
        let marks = (!actions.is_empty()).then_some((Change::Mark, actions));
        let last = last.map(|(change, action)| (change, vec![action]));
        for (change, actions) in marks.into_iter().chain(last) {
            let tries = actions.iter().map(|action| action.attempts).max();
            let there = there.clone();
            let place = (change, tries.unwrap_or_default());
            let mail = plan.changes.entry(place).or_default();
            mail.push(Changed {
                id: Ids { here, there },
                actions,
            });
        }
    }
    Ok(plan)
}

struct OnExchange<'a> {
    turn: batch::Turn<'a>,
    client: &'a Mailbox,
}

impl OnExchange<'_> {
    async fn run(&mut self) -> Result<()> {
        let (db, account_id) = (&self.turn.ctx.db, self.turn.config.id);
        let (on_graph, most) = match self.client {
            Mailbox::Ews(_) => (false, CHANGED_MOST),
            Mailbox::Graph(_) => (true, BATCH_MOST),
        };
        loop {
            let before = self.turn.processed;
            let plan = db.read(move |conn| plan(conn, account_id, on_graph));
            let plan = plan.await?;
            let nothing = self.turn.claim_each(plan.nothing).await?;
            self.turn.done(nothing).await?;
            let nowhere = self.turn.claim_each(plan.nowhere).await?;
            let error = CoreError::NotFound("the folder to move the message to".into());
            self.turn.failed(nowhere, error).await?;
            for mail in plan.sent {
                if self.turn.is_over() {
                    return Ok(());
                }
                self.find_sent(mail).await?;
            }
            for ((change, tries), mail) in plan.changes {
                // What failed before goes out in ever smaller parts. Should it
                // be over one message, only that one runs out of tries.
                let most = (most >> (2 * tries.clamp(0, 5))).max(1);
                for mut part in in_parts(mail, most) {
                    if self.turn.is_over() {
                        return Ok(());
                    }
                    if on_graph && matches!(change, Change::Delete { .. }) {
                        // Graph has a message elsewhere until its move ran.
                        part = put_off(self.turn.ctx, part).await?;
                    }
                    let part = self.turn.claim(part).await?;
                    self.send(&change, part).await?;
                }
            }
            let target = ActionTarget::Exchange(self.turn.config, self.client);
            self.turn.one_by_one(target, plan.alone).await?;
            // Undo can have taken back all that was planned.
            if self.turn.is_over() || self.turn.processed == before {
                return Ok(());
            }
        }
    }

    /// Looks for the server's copy of a message sent here. Once found, its
    /// changes go out with the next plan.
    async fn find_sent(&mut self, mail: batch::Changed<i64>) -> Result<()> {
        let message_id = mail.id;
        let mail = self.turn.claim(vec![mail]).await?;
        if mail.is_empty() {
            return Ok(());
        }
        match server_id(self.turn.ctx, self.client, message_id).await {
            Ok(Some(_)) => release(self.turn.ctx, mail).await,
            Ok(None) => self.turn.done(actions_of(mail)).await,
            Err(error) => self.turn.failed(actions_of(mail), error).await,
        }
    }

    /// Makes `change` to the claimed `mail`, and notes what became of it.
    async fn send(&self, change: &Change, mail: Vec<Changed>) -> Result<()> {
        if mail.is_empty() {
            return Ok(());
        }
        let outcomes = match self.client {
            Mailbox::Ews(client) => over_ews(client, change, &mail).await,
            Mailbox::Graph(graph) => self.over_graph(graph, change, &mail).await,
        };
        match outcomes {
            Ok(outcomes) => self.settle(change, mail, outcomes).await,
            Err(error) => self.turn.failed(actions_of(mail), error).await,
        }
    }

    async fn over_graph(
        &self,
        graph: &Mail,
        change: &Change,
        mail: &[Changed],
    ) -> Result<Vec<Outcome>> {
        Ok(match change {
            Change::Mark => {
                let answers = graph.mark(&marks(mail)).await?.into_iter();
                let outcomes = answers.map(|answer| match answer {
                    Ok(()) => Outcome::Done(None),
                    Err(CoreError::NotFound(_)) => Outcome::Gone,
                    Err(error) => Outcome::Failed(error),
                });
                outcomes.collect()
            }
            Change::Move(to) => {
                let answers = graph.move_messages(&ids(mail), to).await?.into_iter();
                let outcomes = answers.map(|answer| match answer {
                    Ok(id) => Outcome::Done(Some(id)),
                    // A missing destination can also give 404. Keep the local
                    // message until delta sync establishes what happened.
                    Err(error) => Outcome::Failed(error),
                });
                outcomes.collect()
            }
            Change::Delete { from, transferred } => {
                self.delete_over_graph(graph, *from, *transferred, mail)
                    .await?
            }
        })
    }

    /// Graph keeps the same id across moves, so a message must still be in the
    /// folder that the user deleted it from, here and there.
    async fn delete_over_graph(
        &self,
        graph: &Mail,
        from: Option<i64>,
        transferred: bool,
        mail: &[Changed],
    ) -> Result<Vec<Outcome>> {
        let account_id = self.turn.config.id;
        let messages = mail.iter().map(|mail| mail.id.here).collect::<Vec<_>>();
        let folders = self.turn.ctx.db.read(move |conn| {
            let folder = |id| match from {
                Some(from) => {
                    repo::ews::graph_delete_source(conn, account_id, id, from, transferred)
                }
                None => Ok(None),
            };
            messages.into_iter().map(folder).collect::<Result<Vec<_>>>()
        });
        let folders = folders.await?;
        let mut parents = Vec::new().into_iter();
        if let Some(folder) = folders.iter().flatten().next() {
            let still = mail
                .iter()
                .zip(&folders)
                .filter(|(_, folder)| folder.is_some());
            let still = still.map(|(mail, _)| mail.id.there.clone());
            let still = still.collect::<Vec<_>>();
            parents = graph.delete_permanently(folder, &still).await?.into_iter();
        }
        let outcomes =
            folders.iter().map(
                |folder| match folder.as_ref().and_then(|_| parents.next()) {
                    Some(Ok(None)) => Outcome::Done(None),
                    Some(Ok(Some(parent))) => Outcome::Elsewhere(parent),
                    Some(Err(error)) => Outcome::Failed(error),
                    None => Outcome::Failed(CoreError::NotFound(
                        "message in the original folder".into(),
                    )),
                },
            );
        Ok(outcomes.collect())
    }

    /// Notes what became of `mail` with `change`.
    async fn settle(
        &self,
        change: &Change,
        mail: Vec<Changed>,
        outcomes: Vec<Outcome>,
    ) -> Result<()> {
        let got_to_none = outcomes.iter().all(|it| matches!(it, Outcome::Stopped(_)));
        let (mut deleted, mut changed, mut stopped) = (Vec::new(), Vec::new(), Vec::new());
        let mut failed = BTreeMap::<String, (CoreError, Vec<PendingAction>)>::new();
        for (mail, outcome) in mail.into_iter().zip(outcomes) {
            let error = match outcome {
                Outcome::Done(_) | Outcome::Gone if matches!(change, Change::Delete { .. }) => {
                    deleted.push(mail);
                    continue;
                }
                Outcome::Stopped(_) if !got_to_none => {
                    stopped.push(mail);
                    continue;
                }
                Outcome::Stopped(error) | Outcome::Failed(error) => error,
                outcome => {
                    changed.push((mail, outcome));
                    continue;
                }
            };
            let same = failed.entry(error.to_string());
            let (_, actions) = same.or_insert_with(|| (error, Vec::new()));
            actions.extend(mail.actions);
        }
        // One that made a change is there, whatever keeps it from another.
        let is_there = !(deleted.is_empty() && changed.is_empty());
        self.turn.done(actions_of(deleted)).await?;
        self.note(change, changed).await?;
        // They go out again with the next plan.
        release(self.turn.ctx, stopped).await?;
        let mut ended = Ok(());
        for (error, actions) in failed.into_values() {
            match self.turn.failed(actions, error).await {
                Err(CoreError::Network(_)) if is_there => {}
                outcome => ended = ended.and(outcome),
            }
        }
        ended
    }

    /// Notes where the server has mail once `change` is done.
    async fn note(&self, change: &Change, mail: Vec<(Changed, Outcome)>) -> Result<()> {
        if mail.is_empty() {
            return Ok(());
        }
        let account_id = self.turn.config.id;
        let (moves, from) = match change {
            Change::Mark => (false, None),
            Change::Move(_) => (true, None),
            Change::Delete { from, .. } => (false, *from),
        };
        let removed = self.turn.ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let mut removed = Removed::default();
            for (Changed { id, actions }, outcome) in mail {
                let Ids { here, there } = id;
                match (outcome, from) {
                    (Outcome::Done(new), _) if moves => {
                        let new = new.as_deref();
                        removed.extend(repo::ews::moved(&tx, account_id, here, &there, new)?);
                    }
                    (Outcome::Gone, _) => {
                        tracing::info!(
                            message_id = here,
                            "Exchange: the message is gone from the server; forgetting it"
                        );
                        removed.extend(repo::ews::forget(&tx, here)?);
                    }
                    (Outcome::Elsewhere(folder), Some(from)) => {
                        let thread = repo::ews::reconcile_graph_move(
                            &tx, account_id, here, from, &there, &folder,
                        )?;
                        removed.extend(Removed {
                            thread_ids: Vec::from_iter(thread),
                            paths: Vec::new(),
                        });
                    }
                    _ => {}
                }
                for action in actions {
                    repo::actions::set_state(&tx, action.id, "done", None)?;
                }
            }
            for thread_id in &removed.thread_ids {
                repo::threads::recompute(&tx, *thread_id)?;
            }
            tx.commit()?;
            Ok(removed)
        });
        let removed = removed.await?;
        publish(self.turn.ctx, removed.thread_ids, removed.paths).await;
        Ok(())
    }
}

fn ids(mail: &[Changed]) -> Vec<String> {
    mail.iter().map(|mail| mail.id.there.clone()).collect()
}

fn marks(mail: &[Changed]) -> Vec<(String, Marks)> {
    let marks = mail
        .iter()
        .map(|mail| (mail.id.there.clone(), marks_of(&mail.actions)));
    marks.collect()
}

async fn over_ews(client: &Client, change: &Change, mail: &[Changed]) -> Result<Vec<Outcome>> {
    let no_id = |answers: Vec<std::result::Result<(), Problem>>| {
        let answers = answers.into_iter().map(|answer| answer.map(|()| None));
        answers.collect::<Vec<_>>()
    };
    let answers = match change {
        Change::Mark => no_id(client.mark_items(&marks(mail)).await?),
        Change::Move(to) => client.move_items(&ids(mail), FolderRef::Id(to)).await?,
        Change::Delete { .. } => no_id(client.delete_items(&ids(mail)).await?),
    };
    let outcomes = answers.into_iter().map(|answer| match answer {
        Ok(new_id) => Outcome::Done(new_id),
        Err(problem) if problem.code() == ITEM_NOT_FOUND => Outcome::Gone,
        Err(problem) if problem.code() == STOPPED => Outcome::Stopped(client.refusal(problem)),
        Err(problem) => Outcome::Failed(client.refusal(problem)),
    });
    Ok(outcomes.collect())
}
