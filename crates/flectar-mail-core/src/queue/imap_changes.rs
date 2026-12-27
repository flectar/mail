//! The changes of mail waiting for an IMAP server, in as few commands as they
//! come to.
//!
//! An IMAP command names messages by their UIDs in the folder that is open,
//! and can mark, move or delete a thousand of them as well as one. So what
//! waits goes out by folder, which opens once: all messages to mark read, then
//! all to archive, and so on. What can't go that way, such as a message whose
//! UID isn't known here yet, goes by itself.

use super::batch::{self, actions_of, release};
use super::*;
use crate::db::repo::actions::{PendingAction, marks_mail};
use crate::db::repo::folders::Folder;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// The actions planned at once.
const PLANNED_MOST: i64 = 1_000;

/// The messages copied at once on a server without MOVE. It may not say where
/// the copies are, and then all that the other folder got since is looked at.
const COPIED_MOST: usize = 100;

/// A message by its UID, with the actions that a command on it carries out.
type Changed = batch::Changed<u32>;

/// What a command does to the messages it names, in the order it goes out: a
/// message is no longer where a flag would find it once it moved.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Change {
    /// Sets or clears a flag, or the keyword of a label.
    Flag { name: String, on: bool },
    /// Moves them to the folder `to`, whose name on the server is `path`.
    Move { to: i64, path: String },
    /// Deletes them for good.
    Delete,
}

/// What goes out next.
#[derive(Default)]
struct Plan {
    /// The server has nothing to do for these.
    nothing: Vec<PendingAction>,
    folders: Vec<InFolder>,
    /// These go one at a time.
    alone: Vec<PendingAction>,
}

/// The changes to mail that the server has in one folder.
struct InFolder {
    folder: Folder,
    /// Mail that failed to change before has a place of its own, by how often,
    /// so that it doesn't make the others fail.
    changes: BTreeMap<(Change, i64), Vec<Changed>>,
}

/// Carries out what is due on the account's IMAP server, for as long as sync
/// can wait.
pub(super) async fn execute(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    server: Option<imap::ServerCapabilities>,
    open: Option<Opened>,
) -> Result<ChangesMade> {
    let mut on_imap = OnImap {
        open,
        ..OnImap::new(ctx, config, session, server)
    };
    on_imap.run().await?;
    let OnImap {
        turn,
        settled,
        moves,
        ..
    } = on_imap;
    Ok(ChangesMade {
        slice: turn.end().await?,
        settled,
        moves,
    })
}

/// Moves the message `uid` of the open `folder` to `target` for `action`,
/// which goes by itself.
pub(super) async fn move_alone(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    server: Option<imap::ServerCapabilities>,
    action: &PendingAction,
    (folder, uid): (Folder, u32),
    target: &Folder,
) -> Result<()> {
    let mut on_imap = OnImap::new(ctx, config, session, server);
    let server = on_imap.server().await?;
    if !server.moves && on_imap.next_copy(&target.path).await?.is_some() {
        let mail = vec![Changed {
            id: uid,
            actions: vec![action.clone()],
        }];
        let moved = on_imap.copy_and_delete(&folder, mail, target.id, &target.path);
        return match moved.await? {
            (_, Some(error)) => Err(error),
            _ => Ok(()),
        };
    }
    imap::uid_move(on_imap.session, server, uid, &target.path).await?;
    // The message's new UID isn't known. The next sync of the folder finds it
    // by Message-ID, as actions that run before then do.
    let (moved, to) = (action.clone(), target.id);
    ctx.db
        .write(move |conn| repo::actions::note_moved(conn, &moved, to, None))
        .await
}

/// The flag or keyword that `action` changes, and whether it sets it.
fn flag_of(action: &PendingAction) -> Option<(String, bool)> {
    let keyword = || action.payload["keyword"].as_str().map(str::to_owned);
    Some(match action.kind.as_str() {
        "mark_read" => ("\\Seen".into(), true),
        "mark_unread" => ("\\Seen".into(), false),
        "star" => ("\\Flagged".into(), true),
        "unstar" => ("\\Flagged".into(), false),
        "add_label" | "set_keyword" => (keyword()?, true),
        "remove_label" | "clear_keyword" => (keyword()?, false),
        _ => return None,
    })
}

/// Whether the open folder `selected` keeps `flag`, where that is a keyword of
/// ours to set. Without a place there `$muted` stays this device's.
pub(super) fn takes_keyword(selected: &imap::SelectedFolder, flag: &str) -> bool {
    !crate::ignored_mail::KEYWORDS.contains(&flag) || selected.keeps_keyword(flag)
}

/// Plans the changes at the front of the queue, up to an action of another
/// kind, which keeps its place among them.
fn plan(conn: &rusqlite::Connection, account_id: i64) -> Result<Plan> {
    let due = repo::actions::due_except_send(conn, account_id, now_ms(), PLANNED_MOST)?;
    let due = archive_by_date::without_waiting(due);
    let mut plan = Plan::default();
    // The actions on each message, in order.
    let mut messages = Vec::<(i64, Vec<PendingAction>)>::new();
    let mut place_of = HashMap::new();
    for action in due {
        let marks = marks_mail(&action.kind);
        if matches!(action.kind.as_str(), "snooze" | "unsnooze" | "show_in")
            || (marks && (action.message_id.is_none() || flag_of(&action).is_none()))
        {
            plan.nothing.push(action);
        } else if let Some(message_id) = action.message_id
            && (marks || takes_away(&action.kind))
        {
            let place = *place_of.entry(message_id).or_insert(messages.len());
            if place == messages.len() {
                messages.push((message_id, Vec::new()));
            }
            let actions = &mut messages[place].1;
            // What comes after a move waits for the next plan: only then is
            // it known where the server has the message.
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

    let folders = repo::folders::list(conn, Some(account_id))?;
    let folders = folders.iter().map(|folder| (folder.id, folder));
    let folders = folders.collect::<HashMap<_, _>>();
    let mut place_of = HashMap::new();
    for (message_id, actions) in messages {
        let Some((folder, uid)) = on_server(conn, message_id, &actions)?
            .and_then(|(folder_id, uid)| Some((*folders.get(&folder_id)?, uid)))
        else {
            plan.alone.extend(actions);
            continue;
        };
        let place = *place_of.entry(folder.id).or_insert(plan.folders.len());
        if place == plan.folders.len() {
            plan.folders.push(InFolder {
                folder: folder.clone(),
                changes: BTreeMap::new(),
            });
        }
        // By the flag they change. The later one of two counts.
        let mut changes = BTreeMap::<String, (bool, Vec<PendingAction>)>::new();
        let mut last = None;
        for action in actions {
            if let Some((name, on)) = flag_of(&action) {
                let change = changes.entry(name).or_default();
                change.0 = on;
                change.1.push(action);
                continue;
            }
            let change = match action.payload["targetFolderId"].as_i64() {
                _ if action.kind == "remove_transferred" => Some(Change::Delete),
                _ if action.kind == "delete_permanently" => {
                    still_deletes(&action, folder.id, folder.role.as_deref())
                        .then_some(Change::Delete)
                }
                target => target
                    .and_then(|target| folders.get(&target))
                    .map(|target| Change::Move {
                        to: target.id,
                        path: target.path.clone(),
                    }),
            };
            match change {
                Some(change) => last = Some((change, vec![action])),
                None => plan.alone.push(action),
            }
        }
        let changes = changes
            .into_iter()
            .map(|(name, (on, actions))| (Change::Flag { name, on }, actions));
        for (change, actions) in changes.chain(last) {
            let tries = actions.iter().map(|action| action.attempts).max();
            plan.folders[place]
                .changes
                .entry((change, tries.unwrap_or_default()))
                .or_default()
                .push(Changed { id: uid, actions });
        }
    }
    Ok(plan)
}

/// The folder and UID that the server has message `message_id` under before
/// `actions`, if known here.
fn on_server(
    conn: &rusqlite::Connection,
    message_id: i64,
    actions: &[PendingAction],
) -> Result<Option<(i64, u32)>> {
    let here = || -> Result<_> {
        let row = repo::messages::get_row(conn, message_id)?;
        Ok(row.map(|row| (row.folder_id, row.uid)))
    };
    let place = match actions.last() {
        // The message is shown where this one takes it already.
        Some(last) if is_move_kind(&last.kind) => Some((
            last.payload["srcFolderId"].as_i64(),
            last.payload["srcUid"].as_i64(),
        )),
        Some(last) if marks_mail(&last.kind) => {
            match repo::actions::next_move_source(conn, message_id, last.id)? {
                Some((folder_id, uid)) => Some((Some(folder_id), uid)),
                None => here()?,
            }
        }
        _ => here()?,
    };
    Ok(place.and_then(|(folder_id, uid)| Some((folder_id?, valid_uid(uid)?))))
}

struct OnImap<'a> {
    turn: batch::Turn<'a>,
    session: &'a mut Session,
    /// What the server offers, once known.
    server: Option<imap::ServerCapabilities>,
    /// The folder that is changed isn't open since a look into another.
    away: bool,
    /// The folder that is open, if it can be changed as it is.
    open: Option<Opened>,
    /// See [`ChangesMade`].
    settled: bool,
    moves: Vec<MadeMove>,
}

impl<'a> OnImap<'a> {
    fn new(
        ctx: &'a SyncCtx,
        config: &'a AccountConfig,
        session: &'a mut Session,
        server: Option<imap::ServerCapabilities>,
    ) -> Self {
        Self {
            turn: batch::Turn::begin(ctx, config),
            session,
            server,
            away: false,
            open: None,
            settled: true,
            moves: Vec::new(),
        }
    }
}

impl OnImap<'_> {
    async fn run(&mut self) -> Result<()> {
        let (db, account_id) = (&self.turn.ctx.db, self.turn.config.id);
        loop {
            let before = self.turn.processed;
            let server = archive_by_date::Server::Imap(self.session);
            let (ctx, config, ends) = (self.turn.ctx, self.turn.config, self.turn.ends);
            if archive_by_date::make_folders(ctx, config, server, ends).await? {
                self.settled = false;
            }
            let plan = db.read(move |conn| plan(conn, account_id)).await?;
            let nothing = self.turn.claim_each(plan.nothing).await?;
            self.turn.done(nothing).await?;
            for folder in plan.folders {
                if self.turn.is_over() {
                    return Ok(());
                }
                self.change_folder(folder).await?;
            }
            self.one_by_one(plan.alone).await?;
            // Undo can have taken back all that was planned.
            if self.turn.is_over() || self.turn.processed == before {
                return Ok(());
            }
        }
    }

    async fn one_by_one(&mut self, actions: Vec<PendingAction>) -> Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        // They open what they need, and may add and delete mail.
        (self.open, self.settled) = (None, false);
        let target = ActionTarget::Imap(self.turn.config, self.session, self.server);
        self.turn.one_by_one(target, actions).await
    }

    async fn server(&mut self) -> Result<imap::ServerCapabilities> {
        Ok(match self.server {
            Some(server) => server,
            None => *self.server.insert(imap::capabilities(self.session).await?),
        })
    }

    /// Opens a folder and changes its mail.
    async fn change_folder(&mut self, InFolder { folder, changes }: InFolder) -> Result<()> {
        let open = self.open.take().filter(|(path, _)| *path == folder.path);
        let selected = match open {
            Some((_, selected)) => Ok(selected),
            None => imap::select(self.session, &folder.path).await,
        };
        let selected = match selected {
            Ok(selected) => selected,
            Err(error) => {
                self.settled = false;
                let mail = changes.into_values().flatten().collect();
                let mail = self.turn.claim(mail).await?;
                return self.turn.failed(actions_of(mail), error).await;
            }
        };
        self.away = false;
        // Otherwise each message is looked for.
        let numbered = folder.uidvalidity.is_some() && uids_hold(&folder, &selected);
        let mut alone = Vec::new();
        for ((change, tries), mail) in changes {
            if self.turn.is_over() {
                return Ok(());
            }
            if let Change::Flag { name, .. } = &change
                && !takes_keyword(&selected, name)
            {
                let mail = self.turn.claim(mail).await?;
                self.turn.done(actions_of(mail)).await?;
                continue;
            }
            if numbered && self.takes_many(&change).await? {
                self.change(&folder, &change, tries, mail).await?;
            } else if numbered && change == Change::Delete {
                // Without UIDPLUS each of them would be turned down by itself.
                // What went to another account goes to Trash there.
                let (refused, transferred) = mail.into_iter().partition::<Vec<_>, _>(|mail| {
                    let mut actions = mail.actions.iter();
                    actions.all(|action| action.kind == "delete_permanently")
                });
                let refused = actions_of(self.turn.claim(refused).await?);
                self.turn.failed(refused, imap::no_safe_deletion()).await?;
                alone.extend(actions_of(transferred));
            } else {
                alone.extend(actions_of(mail));
            }
        }
        // It opens again if anything went wrong.
        if self.settled {
            self.open = Some((folder.path, selected));
        }
        self.one_by_one(alone).await
    }

    /// Whether the server can make `change` to many messages at once.
    async fn takes_many(&mut self, change: &Change) -> Result<bool> {
        Ok(match change {
            Change::Flag { .. } => true,
            Change::Move { path, .. } => {
                self.server().await?.moves || self.next_copy(path).await?.is_some()
            }
            Change::Delete => self.server().await?.uidplus,
        })
    }

    /// Makes `change` to `mail` of the open `folder`, as much with a command
    /// as it can name.
    async fn change(
        &mut self,
        folder: &Folder,
        change: &Change,
        tries: i64,
        mut mail: Vec<Changed>,
    ) -> Result<()> {
        mail.sort_unstable_by_key(|mail| mail.id);
        // One message needs no limits, so the server isn't asked for them.
        let limits = match mail.len() {
            1 => imap::CommandLimits::default(),
            _ => self.server().await?.limits,
        };
        let mut most = limits.messages;
        let argument = match change {
            Change::Flag { name, .. } => name.len(),
            Change::Move { path, .. } => {
                if !self.server().await?.moves {
                    most = most.min(COPIED_MOST);
                }
                path.len()
            }
            Change::Delete => 0,
        };
        // What failed before, as when the server was gone, goes out in ever
        // smaller parts. Should it be over one message, only that one runs out
        // of tries.
        let most = (most >> (2 * tries.clamp(0, 5))).max(1);
        while !mail.is_empty() && !self.turn.is_over() {
            let uids = mail.iter().take(most).map(|mail| mail.id);
            let uids = uids.collect::<Vec<_>>();
            let rest = mail.split_off(limits.fit(&uids, argument));
            let part = self.turn.claim(std::mem::replace(&mut mail, rest)).await?;
            self.send(folder, change, part).await?;
        }
        Ok(())
    }

    /// Makes `change` to the claimed `mail` of `folder`.
    ///
    /// The server can turn all of it down over one message. So it is halved
    /// then until that message is by itself, and the others still change. It
    /// may have changed some already, which is no harm: a flag can be set
    /// twice, and mail that is gone from the folder is passed over.
    async fn send(&mut self, folder: &Folder, change: &Change, mail: Vec<Changed>) -> Result<()> {
        let mut parts = vec![mail];
        // Whether it got anywhere since the last halving. A turn that is over
        // goes on until then, or a slow server would have the next turn begin
        // with all of it again, and so on.
        let mut settled = false;
        while let Some(part) = parts.pop() {
            if part.is_empty() {
                continue;
            }
            if settled && self.turn.is_over() {
                parts.push(part);
                return release(self.turn.ctx, parts.into_iter().flatten().collect()).await;
            }
            let (mut left, error) = self.command(folder, change, part).await?;
            let Some(error) = error else {
                parts.push(left);
                settled = true;
                continue;
            };
            self.settled = false;
            settled = left.len() < 2 || !is_over_some(&error);
            if !settled {
                let rest = left.split_off(left.len() / 2);
                parts.extend([rest, left]);
            } else if let Err(error) = self.turn.failed(actions_of(left), error).await {
                // The next command would meet it too.
                release(self.turn.ctx, parts.into_iter().flatten().collect()).await?;
                return Err(error);
            }
        }
        Ok(())
    }

    /// Makes `change` to `mail` of `folder` at once. Returns what the server
    /// left as it was, and why. Without a reason, it is to be asked again.
    async fn command(
        &mut self,
        folder: &Folder,
        change: &Change,
        mail: Vec<Changed>,
    ) -> Result<(Vec<Changed>, Option<CoreError>)> {
        if let Err(error) = self.go_back(folder).await {
            return Ok((mail, Some(error)));
        }
        let uids = mail.iter().map(|mail| mail.id).collect::<Vec<_>>();
        let result = match change {
            Change::Flag { name, on } => {
                imap::store_flag_of_many(self.session, &uids, name, *on).await
            }
            Change::Delete => {
                self.settled = false;
                return self.delete(mail, &uids).await;
            }
            Change::Move { to, path } => {
                return if self.server().await?.moves {
                    match imap::uid_move_many(self.session, &uids, path).await {
                        Ok(moved) => self.note_moved(mail, (folder.id, *to), moved).await,
                        Err(error) => Ok((mail, Some(error))),
                    }
                } else {
                    self.settled = false;
                    self.copy_and_delete(folder, mail, *to, path).await
                };
            }
        };
        match result {
            Ok(others) => self.settled &= !others,
            Err(error) => return Ok((mail, Some(error))),
        }
        self.turn.done(actions_of(mail)).await?;
        Ok((Vec::new(), None))
    }

    async fn mark_deleted(&mut self, uids: &[u32]) -> Result<()> {
        imap::store_flag_of_many(self.session, uids, "\\Deleted", true).await?;
        Ok(())
    }

    /// Deletes `mail`, which has `uids` in the open folder, for good.
    async fn delete(
        &mut self,
        mail: Vec<Changed>,
        uids: &[u32],
    ) -> Result<(Vec<Changed>, Option<CoreError>)> {
        let deleted = match self.mark_deleted(uids).await {
            Ok(()) => imap::uid_expunge_many(self.session, uids).await,
            error => error,
        };
        if let Err(error) = deleted {
            return Ok((mail, Some(error)));
        }
        // Some servers say OK to what they didn't do. One with MOVE is taken at
        // its word, as it is when it moves mail.
        let kept = match self.server().await?.moves {
            true => HashMap::new(),
            false => match imap::uid_fetch_kept(self.session, uids).await {
                Ok(kept) => kept,
                Err(error) => return Ok((mail, Some(error))),
            },
        };
        let (left, gone) = mail
            .into_iter()
            .partition::<Vec<_>, _>(|mail| kept.contains_key(&mail.id));
        self.turn.done(actions_of(gone)).await?;
        let error = (!left.is_empty()).then(|| CoreError::ImapRefused(imap::KEPT.into()));
        Ok((left, error))
    }

    /// Moves `mail` from `folder` to the folder `to` on a server without MOVE:
    /// copies it, and deletes what has a copy then. What the server keeps all
    /// the same hasn't moved. Its copy stays, as another app can have deleted
    /// the original by now.
    async fn copy_and_delete(
        &mut self,
        folder: &Folder,
        mut mail: Vec<Changed>,
        to: i64,
        path: &str,
    ) -> Result<(Vec<Changed>, Option<CoreError>)> {
        let mut copied = match self.copy(folder, &mut mail, path).await {
            Ok(copied) => copied,
            Err(error) => return Ok((mail, Some(error))),
        };
        let mut uids = copied.uids.keys().copied().collect::<Vec<_>>();
        uids.sort_unstable();
        if !uids.is_empty() {
            if let Err(error) = self.mark_deleted(&uids).await {
                return Ok((mail, Some(error)));
            }
            // Without UIDPLUS an EXPUNGE would take what another app marked
            // too, so they stay marked until some app does that.
            if self.server().await?.uidplus {
                match imap::uid_expunge_many(self.session, &uids).await {
                    Err(error @ (CoreError::ImapRefused(_) | CoreError::RateLimited { .. })) => {
                        tracing::warn!(%error, "move left the originals marked deleted");
                    }
                    Err(error) => return Ok((mail, Some(error))),
                    Ok(()) => {}
                }
            }
            let kept = match imap::uid_fetch_kept(self.session, &uids).await {
                Ok(kept) => kept,
                Err(error) => return Ok((mail, Some(error))),
            };
            let stays = |uid: &u32| kept.get(uid) == Some(&false);
            if uids.iter().any(stays) {
                copied.uids.retain(|uid, _| !stays(uid));
                let error = CoreError::ImapRefused(imap::KEPT.into());
                if copied.refused.is_none() {
                    copied.refused = Some(error);
                } else {
                    // The others go out again in parts, and these would be
                    // copied again with them.
                    let (stay, others) = mail
                        .into_iter()
                        .partition::<Vec<_>, _>(|mail| stays(&mail.id));
                    mail = others;
                    self.turn.failed(actions_of(stay), error).await?;
                }
            }
        }
        self.note_moved(mail, (folder.id, to), copied).await
    }

    /// Sees to it that the folder at `path` has a copy of each of `mail`, and
    /// returns where.
    ///
    /// Where the copies start is noted before the server makes them. Should it
    /// be gone before it answers, the next try finds them there, and doesn't
    /// make them twice.
    async fn copy(
        &mut self,
        folder: &Folder,
        mail: &mut [Changed],
        path: &str,
    ) -> Result<imap::Moved> {
        let mut copied = imap::Moved::default();
        if let Some(start) = mail.iter().filter_map(copies_start).min() {
            self.find_copies(folder, mail, path, start, false, &mut copied)
                .await?;
        }
        let without = |copied: &imap::Moved, mail: &[Changed]| {
            let uids = mail.iter().map(|mail| mail.id);
            uids.filter(|uid| !copied.uids.contains_key(uid))
                .collect::<Vec<_>>()
        };
        let uids = without(&copied, mail);
        if uids.is_empty() {
            return Ok(copied);
        }
        let Some(start) = self.next_copy(path).await? else {
            return Err(CoreError::Imap(format!("{path} doesn't tell its next UID")));
        };
        let mut ids = Vec::new();
        let actions = mail
            .iter_mut()
            .filter(|mail| !copied.uids.contains_key(&mail.id));
        for action in actions.flat_map(|mail| &mut mail.actions) {
            action.payload[COPIES_START] = serde_json::json!([start.0, start.1]);
            ids.push(action.id);
        }
        note_each(self.turn.ctx, &ids, move |conn, id| {
            repo::actions::note_copies_start(conn, id, Some(start))
        })
        .await?;
        let answer = imap::uid_copy_many(self.session, &uids, path).await?;
        if answer.refused.is_some() {
            // There are none to look for.
            let actions = mail.iter_mut().flat_map(|mail| &mut mail.actions);
            for action in actions.filter(|action| ids.contains(&action.id)) {
                action.payload[COPIES_START] = serde_json::Value::Null;
            }
            note_each(self.turn.ctx, &ids, |conn, id| {
                repo::actions::note_copies_start(conn, id, None)
            })
            .await?;
            copied.refused = answer.refused;
            return Ok(copied);
        }
        copied.uids.extend(answer.uids);
        copied.uid_validity = answer.uid_validity.or(copied.uid_validity);
        if !without(&copied, mail).is_empty() {
            self.find_copies(folder, mail, path, start, true, &mut copied)
                .await?;
        }
        // Some servers say OK to what they didn't do.
        let without = without(&copied, mail);
        if !without.is_empty()
            && !imap::uid_search_among(self.session, &without)
                .await?
                .is_empty()
        {
            copied.refused = Some(CoreError::ImapRefused(
                "UID COPY was accepted, but the other mailbox has no copy".into(),
            ));
        }
        Ok(copied)
    }

    /// The UIDVALIDITY and next UID of the folder at `path`, if the server
    /// tells. It may keep a folder that takes mail closed otherwise.
    async fn next_copy(&mut self, path: &str) -> Result<Option<(i64, u32)>> {
        match imap::status(self.session, path, false).await {
            Ok(status) => Ok(status.uid_validity.map(i64::from).zip(status.uid_next)),
            Err(CoreError::ImapRefused(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Adds to `copied` where the copies of the rest of `mail` are in the
    /// folder at `path`, by their Message-IDs. They are among the mail that it
    /// got since `start`, its UIDVALIDITY and next UID then.
    ///
    /// Mail without a Message-ID looks like any other such mail that came
    /// there. So it counts only if the server said that it `made` the copies,
    /// or the one original could be deleted for the wrong one.
    ///
    /// Other mail can have the same Message-ID too, such as what a mailing
    /// list sends on. So if it isn't known that the copies were made, one must
    /// also have the size of its original, unless that is gone already. In
    /// doubt the message is copied again, and there are two at worst. Two that
    /// share the Message-ID and the size can't be told apart here.
    async fn find_copies(
        &mut self,
        folder: &Folder,
        mail: &[Changed],
        path: &str,
        start: (i64, u32),
        made: bool,
        copied: &mut imap::Moved,
    ) -> Result<()> {
        let (uid_validity, next) = start;
        let rest = mail
            .iter()
            .filter(|mail| !copied.uids.contains_key(&mail.id))
            // Mail that came before the copies of a message is none of them.
            .filter_map(|mail| Some((mail, copies_start(mail)?)))
            .filter(|(_, (validity, _))| *validity == uid_validity)
            .filter_map(|(mail, (_, next))| {
                Some((mail.id, next, mail.actions.first()?.message_id?))
            })
            .collect::<Vec<_>>();
        if rest.is_empty() {
            return Ok(());
        }
        let originals = if made {
            HashMap::new()
        } else {
            let uids = rest.iter().map(|(uid, ..)| *uid).collect::<Vec<_>>();
            imap::uid_fetch_sizes(self.session, &uids).await?
        };
        self.away = true;
        let found = match imap::select(self.session, path).await {
            Ok(there) if there.uid_validity == Some(uid_validity) && there.exists > 0 => {
                imap::uid_fetch_message_ids(self.session, next).await
            }
            Ok(_) => Ok(Vec::new()),
            Err(error) => Err(error),
        };
        self.go_back(folder).await?;
        // Two messages can have one Message-ID, or none, and each has a copy.
        let mut copies = HashMap::<_, VecDeque<(u32, Option<u32>)>>::new();
        let known = copied.uids.values().copied().collect::<HashSet<_>>();
        for copy in found? {
            if !known.contains(&copy.uid) {
                let copies = copies.entry(copy.message_id).or_default();
                copies.push_back((copy.uid, copy.size));
            }
        }
        let rest = self
            .turn
            .ctx
            .db
            .read(move |conn| {
                let mut named = Vec::with_capacity(rest.len());
                for (uid, next, id) in rest {
                    let row = repo::messages::get_row(conn, id)?;
                    let message_id = row.and_then(|row| row.message_id);
                    let bare = message_id.map(|id| id.trim_matches(['<', '>']).to_owned());
                    named.push((uid, next, bare.filter(|id| !id.is_empty())));
                }
                Ok(named)
            })
            .await?;
        for (uid, next, message_id) in rest {
            if !made && message_id.is_none() {
                continue;
            }
            let Some(copies) = copies.get_mut(&message_id) else {
                continue;
            };
            let original = originals.get(&uid);
            let copy = copies.iter().position(|(copy, size)| {
                *copy >= next && original.is_none_or(|original| size.is_some() && original == size)
            });
            let copy = copy.and_then(|copy| copies.remove(copy));
            copied.uids.extend(copy.map(|(copy, _)| (uid, copy)));
        }
        copied.uid_validity = Some(uid_validity);
        Ok(())
    }

    /// Opens `folder` again after a look into another.
    async fn go_back(&mut self, folder: &Folder) -> Result<()> {
        if self.away {
            let selected = imap::select(self.session, &folder.path).await?;
            if !uids_hold(folder, &selected) {
                return Err(CoreError::Imap(format!("{} was renumbered", folder.path)));
            }
            self.away = false;
        }
        Ok(())
    }

    /// Notes what the server `moved` of `mail` from one folder to the other,
    /// and returns the rest, with why it stopped if it did.
    ///
    /// Mail that is gone from the folder, moved or deleted elsewhere, is done
    /// too. The server passes over it, and names it no more than it names any
    /// mail if it doesn't tell UIDs at all. So what it leaves out goes once
    /// more, until it names none.
    async fn note_moved(
        &mut self,
        mail: Vec<Changed>,
        (from, to): (i64, i64),
        moved: imap::Moved,
    ) -> Result<(Vec<Changed>, Option<CoreError>)> {
        let imap::Moved {
            uids,
            uid_validity,
            refused,
            others,
        } = moved;
        self.settled &= !others;
        let tells = !uids.is_empty() || refused.is_some();
        let (done, left) = mail
            .into_iter()
            .partition::<Vec<_>, _>(|mail| !tells || uids.contains_key(&mail.id));
        for some in batch::in_parts(done, crate::CHANGES_AT_ONCE) {
            let new = some
                .iter()
                .map(|mail| uids.get(&mail.id).copied())
                .collect::<Vec<_>>();
            let messages = u32::try_from(new.len()).unwrap_or(u32::MAX);
            let ctx = self.turn.ctx;
            let followed = ctx
                .db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    // Gone here since, if there is none.
                    let there = repo::folders::get(&tx, to)?.is_some();
                    let known = there
                        && new.iter().any(Option::is_some)
                        && repo::folders::takes_uids_of(&tx, to, uid_validity)?;
                    let mut known_as = Vec::with_capacity(new.len());
                    for (action, uid) in actions_of(some).iter().zip(new) {
                        repo::actions::set_state(&tx, action.id, "done", None)?;
                        if there {
                            let uid = uid.filter(|_| known).map(i64::from);
                            repo::actions::note_moved(&tx, action, to, uid)?;
                            known_as.extend(action.message_id.zip(uid));
                        }
                    }
                    let all = known_as.len() == messages as usize;
                    let followed = all
                        .then(|| repo::folders::follow_move(&tx, from, to, &known_as))
                        .transpose()?;
                    tx.commit()?;
                    Ok(followed)
                })
                .await?;
            let Some(followed) = followed else {
                self.settled = false;
                continue;
            };
            if followed.counted {
                let account_id = self.turn.config.id;
                ctx.bus
                    .emit(CoreEvent::ServerOnlyUnreadChanged { account_id });
            }
            self.moves.push(MadeMove {
                from,
                to,
                messages,
                followed: followed.into,
            });
        }
        Ok((left, refused))
    }
}

/// Where a move notes since when the copies of its message may be there.
const COPIES_START: &str = "copiesStart";

/// From where on the folder that `mail` goes to has the copies which a try
/// before may have made: its UIDVALIDITY and next UID then.
fn copies_start(mail: &Changed) -> Option<(i64, u32)> {
    let start = &mail.actions.first()?.payload[COPIES_START];
    Some((start[0].as_i64()?, valid_uid(start[1].as_i64())?))
}

/// Whether the server may have turned down a command over some of the
/// messages it names, rather than all of them alike. What it kept is known
/// message by message, and moving that again would copy it again.
fn is_over_some(error: &CoreError) -> bool {
    matches!(error, CoreError::ImapRefused(reply)
        if !imap::refused_for_now(reply) && !imap::refused_mailbox(reply) && reply != imap::KEPT)
}

#[cfg(test)]
#[path = "imap_changes_tests.rs"]
mod imap_changes_tests;
