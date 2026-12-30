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
//!
//! When the answer to a move never comes, nobody knows whether the server
//! made it (#1365). So before that move is tried again or taken back, the
//! server is asked where the message is. EWS gave it a new id if it moved.
//! It is found by its Message-ID, its sender, date and subject then, and only
//! if one message alone has them all. Otherwise nothing moves.
//!
//! A change from here gives a draft a new version, as an edit in Outlook
//! does. So a draft goes by itself, with its version read just before: only
//! if that is the one known here is the new one noted. Otherwise somebody
//! edited it, which the next sync then sees. After a change whose answer never
//! came the version differs too. Then the draft's text tells.

use super::batch::{self, actions_of, in_parts, put_off, release};
use super::*;
use crate::db::repo::actions::{PendingAction, marks_mail};
use crate::db::repo::ews::{KeptMessage, Removed};
use crate::exchange::changes::{CHANGED_MOST, FolderRef, ItemRef, Marks, SAME_ID_MOST};
use crate::exchange::mail::{BATCH, ItemKind};
use crate::exchange::owa;
use crate::exchange::{Client, Problem};
use crate::graph::mail::{BATCH_MOST, Mail, Marked};
use crate::sync::exchange::{Mailbox, content_changed, item_now, publish, read_items, same_draft};
use crate::sync::exchange_actions::{FOLDER_NOT_FOUND, ITEM_NOT_FOUND, server_id};
use std::collections::{BTreeMap, HashMap, HashSet};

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

/// A message that a move may have taken elsewhere without an answer.
struct Lost {
    ids: Ids,
    /// The move that waits: that one, to be tried again, or the one that takes
    /// it back.
    next: PendingAction,
}

/// Where the server has a message now.
enum Place {
    /// In the folder with this id. A message that moved has a new id, too.
    In {
        folder: String,
        new_id: Option<String>,
    },
    /// It isn't where it was, and either nothing or more than one message is
    /// where it could have gone.
    Unknown,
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
    /// It is changed. The server has it under this id from then on, if it
    /// told, and a draft in this version, unless it was edited there.
    Done(Option<ItemRef>),
    /// Its marks are made, but it stays unread on the server.
    LeftUnread,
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
    /// These delete mail that somebody took out of there here since.
    stays: Vec<PendingAction>,
    /// The server doesn't have the folder that these go to.
    nowhere: Vec<PendingAction>,
    /// The changes to mail sent here, by its id here. Where the server has it
    /// isn't known yet.
    sent: Vec<batch::Changed<i64>>,
    /// The changes to mail that has to be looked for first.
    lost: Vec<batch::Changed<Lost>>,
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
    misplaced: &mut bool,
) -> Result<ActionSliceResult> {
    let mut on_exchange = OnExchange {
        turn: batch::Turn::begin(ctx, config),
        client,
        misplaced: false,
    };
    let ran = on_exchange.run().await;
    *misplaced |= on_exchange.misplaced;
    ran?;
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
    let due = archive_by_date::without_waiting(due);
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
        let message = repo::ews::server_message(conn, here)?;
        // Even what comes before that move needs the message's id. Only the
        // first move counts: one behind it, such as an Undo made while it was
        // tried, looks once that has gone out.
        let mut waiting = repo::actions::waiting_on(conn, here)?.into_iter();
        let next = waiting.find(|action| is_move_kind(&action.kind));
        if let Some(there) = message.as_ref().and_then(|message| message.ews_id.clone())
            && let Some(next) = next.filter(looks_first)
        {
            let ids = Ids { here, there };
            let id = Lost { ids, next };
            plan.lost.push(batch::Changed { id, actions });
            continue;
        }
        let mut last = None;
        if let Some(action) = actions.pop_if(|last| takes_away(&last.kind)) {
            // Graph looks as it deletes, and at the server's folder too.
            let looks_here = !on_graph && action.kind == "delete_permanently";
            if looks_here && !still_deletes_here(conn, &action)? {
                plan.stays.push(action);
            } else if deletes(&action.kind) {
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
    /// Some mail wasn't where it was looked for.
    misplaced: bool,
}

impl OnExchange<'_> {
    async fn run(&mut self) -> Result<()> {
        let (db, account_id) = (&self.turn.ctx.db, self.turn.config.id);
        let (on_graph, most) = match self.client {
            Mailbox::Ews(_) | Mailbox::Owa(_) => (false, CHANGED_MOST),
            Mailbox::Graph(_) => (true, BATCH_MOST),
        };
        loop {
            let before = self.turn.processed;
            let server = archive_by_date::Server::Exchange(self.client);
            archive_by_date::make_folders(self.turn.ctx, self.turn.config, server, self.turn.ends)
                .await?;
            let plan = db.read(move |conn| plan(conn, account_id, on_graph));
            let plan = plan.await?;
            let nothing = self.turn.claim_each(plan.nothing).await?;
            self.turn.done(nothing).await?;
            let stays = self.turn.claim_each(plan.stays).await?;
            self.turn.ended(stays).await?;
            let nowhere = self.turn.claim_each(plan.nowhere).await?;
            let error = CoreError::NotFound("the folder to move the message to".into());
            self.failed(nowhere, error).await?;
            for mut some in in_parts(plan.lost, BATCH) {
                if self.turn.is_over() {
                    return Ok(());
                }
                if on_graph {
                    // A deletion waits for the move's next try, as below.
                    some = put_off(self.turn.ctx, some).await?;
                }
                self.find_lost(some).await?;
            }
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
            Err(error) => self.failed(actions_of(mail), error).await,
        }
    }

    /// Looks where the server has mail whose move may have gone through. Once
    /// that is known, its changes go out with the next plan.
    async fn find_lost(&mut self, mail: Vec<batch::Changed<Lost>>) -> Result<()> {
        let mail = self.turn.claim(mail).await?;
        if mail.is_empty() {
            return Ok(());
        }
        let ids = mail.iter().map(|mail| mail.id.ids.there.clone());
        let ids = ids.collect::<Vec<_>>();
        let known = match self.client {
            Mailbox::Ews(client) => {
                let items = client.items(ItemKind::Item, &ids).await;
                items.map(|items| {
                    let folders = items.into_iter().map(|item| match item {
                        Ok(item) => item.folder_id.map(Some).ok_or_else(|| {
                            CoreError::Exchange("the server named no folder for a message".into())
                        }),
                        Err(problem) if problem.code() == ITEM_NOT_FOUND => Ok(None),
                        Err(problem) => Err(client.refusal(problem)),
                    });
                    folders.collect()
                })
            }
            Mailbox::Graph(graph) => graph.message_parents(&ids).await,
            // Its ids stay the same, so the message is where it says, or gone.
            Mailbox::Owa(client) => {
                let items = client.items(ItemKind::Item, &ids).await;
                items.map(|items| {
                    let folders = items.into_iter().map(|item| match item {
                        Ok(item) => item.folder_id.map(Some).ok_or_else(|| {
                            CoreError::Exchange("the server named no folder for a message".into())
                        }),
                        Err(problem) if problem.code() == ITEM_NOT_FOUND => Ok(None),
                        Err(problem) => Err(owa::Client::refusal(problem)),
                    });
                    folders.collect()
                })
            }
        };
        let known: Vec<Result<Option<String>>> = match known {
            Ok(known) => known,
            Err(error) => return self.failed(actions_of(mail), error).await,
        };
        let mut rest = mail.into_iter().zip(known);
        while let Some((mail, folder)) = rest.next() {
            let place = match folder {
                Ok(Some(folder)) => Ok(Place::In {
                    folder,
                    new_id: None,
                }),
                Ok(None) => self.search(&mail.id).await,
                Err(error) => Err(error),
            };
            let place = match place {
                Ok(place) => {
                    let version = self.version_there(&mail.id.ids, &place).await;
                    version.map(|version| (place, version))
                }
                Err(error) => Err(error),
            };
            let went = match place {
                Ok((place, version)) => self.settle_lost(mail, place, version).await,
                Err(error) => self.failed(mail.actions, error).await,
            };
            if went.is_err() {
                // The rest would meet the same error.
                release(self.turn.ctx, rest.map(|(mail, _)| mail).collect()).await?;
                return went;
            }
        }
        Ok(())
    }

    /// Looks for a message that the server no longer has under its id. A move
    /// that takes one back can have lost its answer as well, so the message
    /// can be on either side of it.
    async fn search(&self, lost: &Lost) -> Result<Place> {
        // Graph's ids stay the same, so there it is gone.
        let Mailbox::Ews(client) = self.client else {
            return Ok(Place::Unknown);
        };
        let (here, account_id) = (lost.ids.here, self.turn.config.id);
        let mut sides = vec![lost.next.payload["targetFolderId"].as_i64()];
        if undoes(&lost.next) {
            sides.push(lost.next.payload["srcFolderId"].as_i64());
        }
        let there = lost.ids.there.clone();
        let known = self.turn.ctx.db.read(move |conn| {
            let folders = sides.into_iter().flatten();
            let folders = folders.map(|id| repo::ews::folder_ews_id(conn, account_id, id));
            let folders = folders.collect::<Result<Vec<_>>>()?;
            // One written on here has another subject and date by now.
            let edited = repo::ews::message(conn, account_id, &there)?;
            let edited = edited.filter(|kept| kept.edited_here);
            Ok((repo::ews::identity(conn, here)?, folders, edited))
        });
        let (Some(sought), folders, edited) = known.await? else {
            return Ok(Place::Unknown);
        };
        let mut found = Vec::new();
        for folder in folders.into_iter().flatten() {
            let place = FolderRef::Id(&folder);
            let ids = match client.with_message_id(place, &sought.message_id).await? {
                Ok(ids) => ids,
                Err(problem) if problem.code() == FOLDER_NOT_FOUND => continue,
                Err(problem) => return Err(client.refusal(problem)),
            };
            let wanted = ids.into_iter().map(|id| (id, ItemKind::Message));
            let wanted = wanted.collect::<Vec<_>>();
            let items = read_items(client.as_ref(), &wanted).await?;
            // It can be one of those that didn't fit or can't be read.
            if wanted.len() >= SAME_ID_MOST || items.len() < wanted.len() {
                return Ok(Place::Unknown);
            }
            for (id, item) in items {
                let same = match &edited {
                    Some(kept) => item.is_draft && same_draft(self.client, kept, &item).await?,
                    None => is(&item, &sought),
                };
                if same {
                    found.push((folder.clone(), id));
                }
            }
        }
        let twins = lost.next.payload["twins"].as_array();
        let twins = twins.into_iter().flatten().filter_map(|id| id.as_i64());
        let twins = twins.collect::<HashSet<_>>();
        let found = self.turn.ctx.db.read(move |conn| {
            let mut others = Vec::new();
            for (folder, id) in found {
                let known = repo::ews::message(conn, account_id, &id)?;
                if !known.is_some_and(|known| twins.contains(&known.id)) {
                    others.push((folder, id));
                }
            }
            Ok(others)
        });
        Ok(match <[_; 1]>::try_from(found.await?) {
            Ok([(folder, id)]) => Place::In {
                folder,
                new_id: Some(id),
            },
            Err(_) => Place::Unknown,
        })
    }

    /// The version that a draft has where it was found, unless it was edited
    /// in another app.
    async fn version_there(&self, ids: &Ids, place: &Place) -> Result<Option<String>> {
        let Place::In { new_id, .. } = place else {
            return Ok(None);
        };
        let (account_id, there) = (self.turn.config.id, ids.there.clone());
        let kept = self
            .turn
            .ctx
            .db
            .read(move |conn| repo::ews::message(conn, account_id, &there));
        let Some(kept) = kept.await?.filter(|kept| kept.is_draft) else {
            return Ok(None);
        };
        let id = new_id.as_ref().unwrap_or(&ids.there);
        let Some(item) = item_now(self.client, id).await? else {
            return Ok(None);
        };
        let same = !content_changed(&kept, &item) || same_draft(self.client, &kept, &item).await?;
        Ok(item.graph_draft_key.filter(|_| same))
    }

    /// Notes where the server has the claimed `mail`, and in which `version` if
    /// that is a draft.
    async fn settle_lost(
        &mut self,
        mail: batch::Changed<Lost>,
        place: Place,
        version: Option<String>,
    ) -> Result<()> {
        let batch::Changed { id, actions } = mail;
        let Lost { ids, next } = id;
        let (here, account_id) = (ids.here, self.turn.config.id);
        let found = match place {
            Place::In { folder, new_id } => Some((folder, new_id)),
            Place::Unknown => None,
        };
        let undos = if found.is_none() {
            self.misplaced = true;
            self.not_taken_back(vec![here]).await?
        } else {
            HashSet::new()
        };
        let removed = self.turn.ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let mut removed = Removed::default();
            let there = if let Some((folder, new_id)) = &found {
                if let Some(new_id) = new_id {
                    removed.extend(repo::ews::found_again(&tx, account_id, here, new_id)?);
                }
                if let Some(version) = version {
                    repo::ews::set_draft_version(&tx, here, &version)?;
                }
                repo::actions::forget_unsure(&tx, next.id)?;
                let to = next.payload["targetFolderId"].as_i64();
                let to = to.map(|to| repo::ews::folder_ews_id(&tx, account_id, to));
                to.transpose()?.flatten().as_ref() == Some(folder)
            } else {
                removed.extend(repo::ews::forget(&tx, here)?);
                false
            };
            // They go out with the next plan, if there is something to change.
            let state = if found.is_some() { "pending" } else { "done" };
            for action in actions.iter().filter(|action| !undos.contains(&action.id)) {
                repo::actions::set_state(&tx, action.id, state, None)?;
            }
            if there {
                repo::actions::set_state(&tx, next.id, "done", None)?;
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

    /// The server doesn't have `messages` where they were, or they can't be
    /// told from others. So what takes back their moves fails, and an Empty
    /// Trash that waited for it. Returns the ids of those actions.
    async fn not_taken_back(&mut self, messages: Vec<i64>) -> Result<HashSet<i64>> {
        let undos = self.turn.ctx.db.read(move |conn| {
            let mut undos = Vec::new();
            for message_id in messages {
                let waiting = repo::actions::waiting_on(conn, message_id)?;
                undos.extend(waiting.into_iter().filter(undoes));
            }
            Ok(undos)
        });
        let undos = undos.await?;
        self.misplaced |= !undos.is_empty();
        let error = CoreError::NotFound(repo::actions::MOVED_ON.into());
        for undo in &undos {
            fail_action(self.turn.ctx, undo, &error).await?;
        }
        Ok(undos.into_iter().map(|undo| undo.id).collect())
    }

    /// Notes that the claimed `actions` failed together with `error` (see
    /// [`batch::Turn::failed`]). Where the server has mail whose move is given
    /// up without an answer, only listing both folders again tells.
    async fn failed(&mut self, actions: Vec<PendingAction>, error: CoreError) -> Result<()> {
        let unsure = may_have_run(&error);
        let moves = actions
            .iter()
            .filter(|action| is_move_kind(&action.kind) && (unsure || looks_first(action)));
        let moves = moves.map(|action| (action.id, repo::actions::move_sides(&action.payload)));
        let moves = moves.collect::<Vec<_>>();
        let went = self.turn.failed(actions, error).await;
        if !moves.is_empty() {
            let listed = self.turn.ctx.db.write(move |conn| {
                let tx = conn.transaction()?;
                let mut folders = std::collections::BTreeSet::new();
                for (id, sides) in moves {
                    if repo::actions::get(&tx, id)?.is_some_and(|it| it.state == "failed") {
                        folders.extend(sides.into_iter().flatten());
                    }
                }
                for folder in &folders {
                    repo::ews::list_again(&tx, *folder)?;
                }
                tx.commit()?;
                Ok(!folders.is_empty())
            });
            self.misplaced |= listed.await?;
        }
        went
    }

    /// Makes `change` to the claimed `mail`, and notes what became of it.
    async fn send(&mut self, change: &Change, mail: Vec<Changed>) -> Result<()> {
        if mail.is_empty() {
            return Ok(());
        }
        match self.outcomes(change, &mail).await {
            Ok(outcomes) => self.settle(change, mail, outcomes).await,
            Err(error) => self.failed(actions_of(mail), error).await,
        }
    }

    async fn outcomes(&self, change: &Change, mail: &[Changed]) -> Result<Vec<Outcome>> {
        let drafts = match change {
            Change::Mark | Change::Move(_) => self.drafts_in(mail).await?,
            Change::Delete { .. } => HashMap::new(),
        };
        if drafts.is_empty() {
            return self.together(change, mail).await;
        }
        let mut outcomes = Vec::with_capacity(mail.len());
        let alone = |mail: &Changed| drafts.contains_key(&mail.id.here);
        for part in mail.chunk_by(|one, next| !alone(one) && !alone(next)) {
            let made = match drafts.get(&part[0].id.here) {
                Some(kept) => self.to_draft(change, &part[0], kept).await,
                None => self.together(change, part).await,
            };
            match made {
                Ok(made) => outcomes.extend(made),
                // The rest wasn't tried, and goes out with the next plan.
                Err(error) => {
                    let reason = error.to_string();
                    let tried = outcomes.len() + part.len();
                    outcomes.push(Outcome::Failed(error));
                    outcomes
                        .resize_with(tried, || Outcome::Failed(CoreError::Other(reason.clone())));
                    outcomes.resize_with(mail.len(), || {
                        Outcome::Stopped(CoreError::Other(reason.clone()))
                    });
                    break;
                }
            }
        }
        Ok(outcomes)
    }

    async fn together(&self, change: &Change, mail: &[Changed]) -> Result<Vec<Outcome>> {
        match self.client {
            Mailbox::Ews(client) => over_ews(client, change, mail).await,
            Mailbox::Graph(graph) => self.over_graph(graph, change, mail).await,
            Mailbox::Owa(client) => over_owa(client, self.turn.config, change, mail).await,
        }
    }

    /// The drafts among `mail`, by their ids here.
    async fn drafts_in(&self, mail: &[Changed]) -> Result<HashMap<i64, KeptMessage>> {
        let account_id = self.turn.config.id;
        let ids = ids(mail);
        let drafts = self.turn.ctx.db.read(move |conn| {
            let mut drafts = HashMap::new();
            for id in ids {
                let kept = repo::ews::message(conn, account_id, &id)?;
                drafts.extend(kept.filter(|it| it.is_draft).map(|it| (it.id, it)));
            }
            Ok(drafts)
        });
        drafts.await
    }

    /// Makes `change` to a draft, kept here as `kept`.
    async fn to_draft(
        &self,
        change: &Change,
        draft: &Changed,
        kept: &KeptMessage,
    ) -> Result<Vec<Outcome>> {
        let id = &draft.id.there;
        let now = match item_now(self.client, id).await {
            Err(error @ CoreError::ExchangeRefused(_)) => return Ok(vec![Outcome::Failed(error)]),
            now => now?,
        };
        let unsure = draft
            .actions
            .iter()
            .any(|action| action.payload["serverMarked"].as_bool() == Some(true));
        let edited_there = match now {
            Some(item) if !content_changed(kept, &item) => false,
            Some(item) if unsure => !same_draft(self.client, kept, &item).await?,
            _ => true,
        };
        let answer = match (self.client, change) {
            (Mailbox::Graph(graph), Change::Mark) => {
                graph.mark_draft(id, marks_of(&draft.actions)).await
            }
            (Mailbox::Graph(graph), Change::Move(to)) => graph.move_draft(id, to).await,
            _ => {
                let mut made = self.together(change, std::slice::from_ref(draft)).await?;
                if let [Outcome::Done(Some(item))] = made.as_mut_slice()
                    && edited_there
                {
                    item.change_key = None;
                }
                return Ok(made);
            }
        };
        Ok(vec![match answer {
            Ok(mut item) => {
                item.change_key = item.change_key.filter(|_| !edited_there);
                Outcome::Done(Some(item))
            }
            Err(CoreError::NotFound(_)) if *change == Change::Mark => Outcome::Gone,
            Err(error) => Outcome::Failed(error),
        }])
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
                    Ok(Marked::Done) => Outcome::Done(None),
                    Ok(Marked::LeftUnread) => Outcome::LeftUnread,
                    Err(CoreError::NotFound(_)) => Outcome::Gone,
                    Err(error) => Outcome::Failed(error),
                });
                outcomes.collect()
            }
            Change::Move(to) => {
                let answers = graph.move_messages(&ids(mail), to).await?.into_iter();
                let outcomes = answers.map(|answer| match answer {
                    Ok(id) => Outcome::Done(Some(ItemRef {
                        id,
                        change_key: None,
                    })),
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
        &mut self,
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
            match self.failed(actions, error).await {
                Err(CoreError::Network(_)) if is_there => {}
                outcome => ended = ended.and(outcome),
            }
        }
        ended
    }

    /// Notes where the server has mail once `change` is done.
    async fn note(&mut self, change: &Change, mail: Vec<(Changed, Outcome)>) -> Result<()> {
        if mail.is_empty() {
            return Ok(());
        }
        // Someone else moved or deleted the message meanwhile, so nothing was
        // taken back.
        let gone = mail
            .iter()
            .filter(|(_, outcome)| matches!(outcome, Outcome::Gone));
        let gone = gone.map(|(mail, _)| mail.id.here).collect::<Vec<_>>();
        let undos = self.not_taken_back(gone).await?;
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
                    (Outcome::Done(item), _) => {
                        if moves {
                            let new = item.as_ref().map(|item| item.id.as_str());
                            removed.extend(repo::ews::moved(&tx, account_id, here, &there, new)?);
                        }
                        if let Some(version) = item.and_then(|item| item.change_key) {
                            repo::ews::set_draft_version(&tx, here, &version)?;
                        }
                        if marks_of(&actions).read.is_some() {
                            repo::ews::forget_read_only_here(&tx, here)?;
                        }
                    }
                    (Outcome::LeftUnread, _) => repo::ews::note_read_only_here(&tx, here)?,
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
                    if !undos.contains(&action.id) {
                        repo::actions::set_state(&tx, action.id, "done", None)?;
                    }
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

/// Whether the server has to be asked where the message is before the move
/// `action` goes out.
fn looks_first(action: &PendingAction) -> bool {
    action.payload["lookFirst"].as_bool() == Some(true)
}

/// Whether `item` is the message `sought`. Exchange writes times to the second.
fn is(item: &crate::exchange::mail::Item, sought: &repo::ews::Identity) -> bool {
    let headers = item.headers();
    let from = headers.from.map(|from| from.email).unwrap_or_default();
    let date = headers.date_ms.or(item.received_ms);
    let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    headers.message_id.as_deref() == Some(sought.message_id.as_str())
        && from.eq_ignore_ascii_case(&sought.from)
        && words(&headers.subject) == words(&sought.subject)
        && date.is_some_and(|date| date.div_euclid(1000) == sought.date.div_euclid(1000))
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

/// Makes `change` through Outlook on the web. While the user hasn't allowed
/// changes there, mail that is read here stays so here alone, and any other
/// change fails for good.
async fn over_owa(
    client: &owa::Client,
    config: &AccountConfig,
    change: &Change,
    mail: &[Changed],
) -> Result<Vec<Outcome>> {
    if !config.settings.web_changes {
        let outcomes = mail.iter().map(|mail| {
            if *change == Change::Mark && marks_of(&mail.actions) == Marks::READ {
                Outcome::LeftUnread
            } else {
                Outcome::Failed(owa::read_only())
            }
        });
        return Ok(outcomes.collect());
    }
    let answers = match change {
        Change::Mark => client.mark_items(&marks(mail)).await?,
        Change::Move(to) => client.move_items(&ids(mail), to).await?,
        Change::Delete { .. } => {
            let outcomes = mail.iter().map(|_| Outcome::Failed(owa::not_yet()));
            return Ok(outcomes.collect());
        }
    };
    let outcomes = answers.into_iter().map(|answer| match answer {
        Ok(item) => Outcome::Done(item),
        Err(problem) if problem.code() == ITEM_NOT_FOUND => Outcome::Gone,
        Err(problem) => Outcome::Failed(owa::Client::refusal(problem)),
    });
    Ok(outcomes.collect())
}

async fn over_ews(client: &Client, change: &Change, mail: &[Changed]) -> Result<Vec<Outcome>> {
    let no_id = |answers: Vec<std::result::Result<(), Problem>>| {
        let answers = answers.into_iter().map(|answer| answer.map(|()| None));
        answers.collect::<Vec<_>>()
    };
    let answers = match change {
        Change::Mark => client.mark_items(&marks(mail)).await?,
        Change::Move(to) => client.move_items(&ids(mail), FolderRef::Id(to)).await?,
        Change::Delete { .. } => no_id(client.delete_items(&ids(mail)).await?),
    };
    let outcomes = answers.into_iter().map(|answer| match answer {
        Ok(item) => Outcome::Done(item),
        Err(problem) if problem.code() == ITEM_NOT_FOUND => Outcome::Gone,
        Err(problem) if problem.code() == STOPPED => Outcome::Stopped(client.refusal(problem)),
        Err(problem) => Outcome::Failed(client.refusal(problem)),
    });
    Ok(outcomes.collect())
}
