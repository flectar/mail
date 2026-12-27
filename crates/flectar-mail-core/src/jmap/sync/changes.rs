//! The changes of mail waiting for a JMAP server, in as few requests as they
//! come to.
//!
//! One Email/set changes hundreds of Emails, each in its own way, and says of
//! each how it went (RFC 8620 section 5.3). So what waits goes out together:
//! the keywords in one call and the mailboxes in the next, as a server can
//! refuse the one and make the other. Mail to delete for good goes after that,
//! as many messages at once. What the server refuses, though perhaps only for
//! another message of the call, goes again at once in a call of its own.

use super::*;
use crate::db::repo::actions::{PendingAction, files_mail, marks_mail};
use crate::jmap::client::Answer;
use crate::queue::batch::{self, actions_of, claim, put_off};
use std::collections::BTreeMap;

/// The actions planned at once.
const PLANNED_MOST: i64 = 1_000;

/// An Email by its id, with the actions that change it.
type Changed = batch::Changed<String>;

/// What goes out next.
#[derive(Default)]
pub(super) struct Plan {
    /// Mail to mark and to file elsewhere. What failed before has a place of
    /// its own, by how often, so that it doesn't make the others fail.
    changed: BTreeMap<i64, Vec<Changed>>,
    /// Mail to delete for good, the same way.
    deleted: BTreeMap<i64, Vec<Changed>>,
    /// These go one at a time.
    pub(super) alone: Vec<PendingAction>,
    /// The ids of all of these actions.
    pub(super) actions: Vec<i64>,
}

/// Plans the changes at the front of the queue, up to an action of another
/// kind, which keeps its place among them. Sends go out beside them (see
/// [`super::sends`]).
pub(super) fn plan(conn: &Connection, account_id: i64) -> Result<Plan> {
    let mut plan = Plan::default();
    let (mut changed, mut deleted) = (Vec::<Changed>::new(), Vec::<Changed>::new());
    let mut place_of = HashMap::new();
    let due = repo::actions::due_except_send(conn, account_id, now_ms(), PLANNED_MOST)?;
    for action in crate::archive_by_date::without_waiting(due) {
        let deletes = action.kind == "delete_permanently";
        if !(deletes || marks_mail(&action.kind) || files_mail(&action.kind)) {
            if changed.is_empty() && deleted.is_empty() {
                plan.actions.push(action.id);
                plan.alone.push(action);
            }
            break;
        }
        plan.actions.push(action.id);
        // Without an Email there is nothing to ask for, or not yet.
        let Some(id) = email_of(conn, &action)? else {
            plan.alone.push(action);
            continue;
        };
        let mail = if deletes { &mut deleted } else { &mut changed };
        let place = *place_of
            .entry((deletes, action.message_id))
            .or_insert(mail.len());
        if place == mail.len() {
            mail.push(Changed {
                id,
                actions: Vec::new(),
            });
        }
        mail[place].actions.push(action);
    }
    for (mail, planned) in [(changed, &mut plan.changed), (deleted, &mut plan.deleted)] {
        for mail in mail {
            let tries = mail.actions.iter().map(|action| action.attempts).max();
            let planned = planned.entry(tries.unwrap_or_default());
            planned.or_default().push(mail);
        }
    }
    Ok(plan)
}

/// The Email that `action` changes, if it can go out with others.
fn email_of(conn: &Connection, action: &PendingAction) -> Result<Option<String>> {
    let Some(message_id) = action.message_id else {
        return Ok(None);
    };
    if marks_mail(&action.kind) && keyword_of(action).is_none() {
        return Ok(None);
    }
    Ok(repo::messages::get_row(conn, message_id)?.and_then(|row| row.jmap_id))
}

/// The keyword that `action` changes, and whether it sets it.
fn keyword_of(action: &PendingAction) -> Option<(&str, bool)> {
    Some(match action.kind.as_str() {
        "mark_read" => ("$seen", true),
        "mark_unread" => ("$seen", false),
        "star" => ("$flagged", true),
        "unstar" => ("$flagged", false),
        "add_label" | "set_keyword" => (action.payload["keyword"].as_str()?, true),
        "remove_label" | "clear_keyword" => (action.payload["keyword"].as_str()?, false),
        _ => return None,
    })
}

/// The most Emails that one request reads and changes.
pub(super) fn most_at_once(c: &ConnectedClient) -> usize {
    methods::set_limits(c).0.min(methods::page_size(c))
}

/// Sends the changes of mail in `plan`, as many at once as the server takes: a
/// first part, and more until `ends`. Returns whether it got to any.
pub(super) async fn send(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    plan: &mut Plan,
    ends: Instant,
) -> Result<bool> {
    let most = most_at_once(c);
    let parts = |mail: BTreeMap<i64, Vec<Changed>>| {
        mail.into_iter().flat_map(move |(tries, mail)| {
            // What failed before, as when the server took too long, goes out
            // in ever smaller parts.
            in_parts(mail, (most >> (2 * tries.clamp(0, 5))).max(1))
        })
    };
    let mut went_on = false;
    for mail in parts(std::mem::take(&mut plan.changed)) {
        let mail = linked_now(ctx, claim(ctx, mail).await?).await?;
        went_on |= !mail.is_empty();
        change(ctx, account_id, c, mail, ends).await?;
        if Instant::now() >= ends {
            return Ok(went_on);
        }
    }
    for mail in parts(std::mem::take(&mut plan.deleted)) {
        let planned = mail.len();
        let mail = put_off(ctx, mail).await?;
        // Deletions put off make room for what comes next, as those that ran
        // do.
        went_on |= mail.len() < planned;
        let mail = linked_now(ctx, claim(ctx, mail).await?).await?;
        went_on |= !mail.is_empty();
        delete(ctx, account_id, c, mail, ends).await?;
        if Instant::now() >= ends {
            return Ok(went_on);
        }
    }
    Ok(went_on)
}

/// The claimed `mail` with the Emails that its messages are by now: a draft
/// that went out since the plan was made is another one (#1704). They stay
/// so, as no send of the message starts while a change to it is claimed.
async fn linked_now(ctx: &SyncCtx, mail: Vec<Changed>) -> Result<Vec<Changed>> {
    ctx.db
        .read(move |conn| {
            let mut linked = conn.prepare_cached("SELECT jmap_id FROM messages WHERE id = ?1")?;
            let mut now = Vec::with_capacity(mail.len());
            for Changed { id, actions } in mail {
                let message_id = actions.first().and_then(|action| action.message_id);
                let email = linked
                    .query_row(params![message_id], |row| row.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten();
                let id = email.unwrap_or(id);
                now.push(Changed { id, actions });
            }
            Ok(now)
        })
        .await
}

/// How what was sent to the server went.
#[derive(Default)]
struct Outcome {
    done: Vec<PendingAction>,
    /// Where the server has mail that it filed, as far as it says.
    there: Vec<Filed>,
    /// The Emails of these aren't on the server any more.
    gone: Vec<PendingAction>,
    /// What the server didn't do, by whether it refused it and its reason.
    failed: BTreeMap<(bool, String), (CoreError, Vec<PendingAction>)>,
    /// What the server refused, though perhaps only for another Email of the
    /// call (see [`Unchanged::Unclear`]).
    unclear: Vec<(Changed, CoreError)>,
}

impl Outcome {
    /// Notes what `answer` says of the changes made to `mail` by an Email/set.
    /// Returns the Emails that the server changed. Mail refused for what can
    /// be one of its changes goes to `in_parts`, where there is one.
    fn note(
        &mut self,
        answer: Answer,
        mail: Vec<Changed>,
        mut in_parts: Option<&mut Vec<Changed>>,
    ) -> HashSet<String> {
        let set = methods::done(answer, "Email/set");
        let set = set.and_then(|set| Ok(serde_json::from_value::<EmailSetResponse>(set)?));
        let mut changed = HashSet::new();
        let mut set = match set {
            Ok(set) => set,
            Err(error) => {
                self.fail(actions_of(mail), error);
                return changed;
            }
        };
        let alone = mail.len() == 1;
        for Changed { id, actions } in mail {
            match set.updated(&id) {
                Ok(_) => {
                    self.done.extend(actions);
                    changed.insert(id);
                }
                Err(jmap_client::Error::Set(error)) if error.type_ == SetErrorType::NotFound => {
                    self.gone.extend(actions);
                }
                Err(error)
                    if let Some(in_parts) = &mut in_parts
                        && may_be_one_part(&error)
                        && keywords_of(&actions).len() > 1 =>
                {
                    in_parts.push(Changed { id, actions });
                }
                Err(error) => match Unchanged::read(error, alone) {
                    Unchanged::Itself(error) => self.fail(actions, error),
                    Unchanged::Unclear(error) => {
                        self.unclear.push((Changed { id, actions }, error));
                    }
                },
            }
        }
        changed
    }

    /// Notes where the server has the mail it `moved`, as its Email/get says.
    fn filed(&mut self, answer: Answer, moved: &HashSet<String>) {
        let there = methods::objects(answer, "Email/get").unwrap_or_default();
        self.there.extend(there.iter().filter_map(|email| {
            let id = email["id"].as_str().filter(|id| moved.contains(*id))?;
            let mailboxes = email["mailboxIds"].as_object()?;
            Some((id.to_owned(), mailboxes.keys().cloned().collect()))
        }));
    }

    fn fail(&mut self, actions: Vec<PendingAction>, error: CoreError) {
        if !actions.is_empty() {
            let refused = matches!(error, CoreError::JmapRefused(_));
            let failed = self.failed.entry((refused, error.to_string()));
            let (_, failed) = failed.or_insert_with(|| (error, Vec::new()));
            failed.extend(actions);
        }
    }

    /// Whether something failed that the server didn't refuse, as when it is
    /// busy. It is asked for no more then until the next try.
    fn has_trouble(&self) -> bool {
        self.failed.keys().any(|(refused, _)| !refused)
    }

    /// Ends the actions as they went, and shows the mail that way. Returns an
    /// error that ends the pass.
    async fn settle(mut self, ctx: &SyncCtx, account_id: i64, c: &ConnectedClient) -> Result<()> {
        for (mail, error) in std::mem::take(&mut self.unclear) {
            self.fail(mail.actions, Unchanged::Unclear(error).into_error());
        }
        let ended = self.done.iter().chain(&self.gone).map(|action| action.id);
        note_each(ctx, &ended.collect::<Vec<_>>(), |conn, id| {
            repo::actions::set_state(conn, id, "done", None)
        })
        .await?;
        refile(ctx, account_id, self.there).await?;
        let (deleted, gone): (Vec<_>, Vec<_>) = self
            .gone
            .iter()
            .partition(|action| action.kind == "delete_permanently");
        let mail = |actions: Vec<&PendingAction>| {
            let mail = actions.into_iter().filter_map(|action| action.message_id);
            mail.collect::<Vec<_>>()
        };
        crate::sync::finish_permanent_deletes(ctx, mail(deleted)).await?;
        // Another device deleted these, or replaced a draft that says
        // something else here by now (#1639).
        let open_drafts = ctx.open_drafts.clone();
        crate::sync::remove_but(ctx, mail(gone), move |tx, id| {
            Ok(repo::actions::has_pending_remote_creation(tx, id)?
                || kept_as_draft(tx, &open_drafts, id)?)
        })
        .await?;
        let mut outcome = Ok(());
        for (error, actions) in self.failed.into_values() {
            outcome = outcome.and(failed(ctx, account_id, c, &actions, error).await);
        }
        outcome
    }
}

/// Marks and files the claimed `mail` on the server.
async fn change(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    mail: Vec<Changed>,
    ends: Instant,
) -> Result<()> {
    let (mut marks, mut moves) = (Vec::new(), Vec::new());
    for Changed { id, actions } in mail {
        let (moving, marking) = actions
            .into_iter()
            .partition::<Vec<_>, _>(|action| files_mail(&action.kind));
        for (actions, mail) in [(marking, &mut marks), (moving, &mut moves)] {
            if !actions.is_empty() {
                let id = id.clone();
                mail.push(Changed { id, actions });
            }
        }
    }
    let mut outcome = Outcome::default();
    let places = places_of(ctx, c, &moves).await;
    let mut updates = serde_json::Map::new();
    match places {
        Ok(places) => {
            for (mail, places) in std::mem::take(&mut moves).into_iter().zip(places) {
                match places {
                    Some(places) => {
                        updates.insert(mail.id.clone(), places);
                        moves.push(mail);
                    }
                    None => {
                        let error = CoreError::Jmap("move has no JMAP target mailbox".into());
                        outcome.fail(mail.actions, error);
                    }
                }
            }
        }
        Err(error) => outcome.fail(actions_of(std::mem::take(&mut moves)), error),
    }

    let mut calls = Vec::new();
    if !marks.is_empty() {
        let keywords = marks
            .iter()
            .map(|mail| (&*mail.id, keywords(&mail.actions)));
        calls.push(set(c, keywords.collect()));
    }
    if !moves.is_empty() {
        let ids = moves.iter().map(|mail| &*mail.id).collect::<Vec<_>>();
        calls.extend([set(c, json!(updates)), mailboxes_of(c, &ids)]);
    }
    if calls.is_empty() {
        return outcome.settle(ctx, account_id, c).await;
    }
    let using = [client::CORE_CAPABILITY, client::MAIL_CAPABILITY];
    let mut refused = Vec::new();
    match c.calls(&using, calls).await {
        Ok(answers) => {
            let mut answers = answers.into_iter();
            let mut answer = || answers.next().expect("calls answers every call");
            if !marks.is_empty() {
                outcome.note(answer(), marks, Some(&mut refused));
            }
            if !moves.is_empty() {
                let moved = outcome.note(answer(), moves, None);
                // They went through, whether or not the server says more.
                outcome.filed(answer(), &moved);
            }
        }
        Err(error) => {
            marks.append(&mut moves);
            outcome.fail(actions_of(marks), client::map_error(error));
        }
    }
    mark_in_parts(c, refused, &mut outcome).await;
    change_one_by_one(c, &updates, ends, &mut outcome).await;
    outcome.settle(ctx, account_id, c).await
}

/// The call that makes the changes `update`, each under its Email's id.
fn set(c: &ConnectedClient, update: Value) -> (&'static str, Value) {
    let set = json!({"accountId": c.account_id, "update": update});
    ("Email/set", set)
}

/// The call that asks where the Emails `ids` are.
fn mailboxes_of(c: &ConnectedClient, ids: &[&str]) -> (&'static str, Value) {
    let get = json!({"accountId": c.account_id, "ids": ids, "properties": ["mailboxIds"]});
    ("Email/get", get)
}

/// Whether an Email that the server didn't change can be refused for one of
/// several changes, such as a label it doesn't take. The others then go
/// through by themselves: a server makes all changes to an Email or none (RFC
/// 8620 section 5.3).
fn may_be_one_part(error: &jmap_client::Error) -> bool {
    matches!(
        error,
        jmap_client::Error::Set(error)
            if !matches!(
                error.type_,
                SetErrorType::NotFound | SetErrorType::RateLimit | SetErrorType::WillDestroy
            )
    )
}

/// The actions on each keyword that `actions` change, in the order they come.
fn keywords_of(actions: &[PendingAction]) -> Vec<(&str, Vec<&PendingAction>)> {
    let mut keywords = Vec::<(&str, Vec<&PendingAction>)>::new();
    for action in actions {
        let Some((keyword, _)) = keyword_of(action) else {
            continue;
        };
        match keywords.iter_mut().find(|(known, _)| *known == keyword) {
            Some((_, actions)) => actions.push(action),
            None => keywords.push((keyword, vec![action])),
        }
    }
    keywords
}

/// Marks the `refused` mail again, one keyword at a time, so that only what
/// the server refuses then is undone (#1514). This is one more request however
/// much was refused: its first call has the first keyword of each message, the
/// next one the second, up to the calls that a request takes. The last call
/// has what is left.
async fn mark_in_parts(c: &ConnectedClient, refused: Vec<Changed>, outcome: &mut Outcome) {
    let most = c.calls_per_request().max(1);
    let mut parts = Vec::<Vec<Changed>>::new();
    for mail in &refused {
        for (at, (_, actions)) in keywords_of(&mail.actions).into_iter().enumerate() {
            let at = at.min(most - 1);
            if parts.len() <= at {
                parts.resize_with(at + 1, Vec::new);
            }
            let actions = actions.into_iter().cloned();
            match parts[at].last_mut().filter(|last| last.id == mail.id) {
                Some(last) => last.actions.extend(actions),
                None => parts[at].push(Changed {
                    id: mail.id.clone(),
                    actions: actions.collect(),
                }),
            }
        }
    }
    if parts.is_empty() {
        return;
    }
    let calls = parts.iter().map(|part| {
        let update = part.iter().map(|mail| (&*mail.id, keywords(&mail.actions)));
        set(c, update.collect())
    });
    let using = [client::CORE_CAPABILITY, client::MAIL_CAPABILITY];
    match c.calls(&using, calls.collect()).await {
        Ok(answers) => {
            for (answer, part) in answers.into_iter().zip(parts) {
                outcome.note(answer, part, None);
            }
        }
        Err(error) => outcome.fail(actions_of(refused), client::map_error(error)),
    }
}

/// Sends the changes of `outcome` that are unclear again at once, each in a
/// call of its own, so that the server tells of each what is wrong with it
/// (#1601). One request has as many of these calls as the server takes. There
/// are more requests until `ends`, or until something other than a refusal
/// comes back, as from a server that is busy. What is left goes again later.
///
/// The server made none of these changes, and each says how the mail is to be,
/// not what to do to it, so making one twice comes to the same. `moves` has
/// the new mailboxes of the mail that is filed elsewhere.
async fn change_one_by_one(
    c: &ConnectedClient,
    moves: &serde_json::Map<String, Value>,
    ends: Instant,
    outcome: &mut Outcome,
) {
    // A request that moves mail also asks where it is then.
    let most = c.calls_per_request().saturating_sub(1).max(1);
    let using = [client::CORE_CAPABILITY, client::MAIL_CAPABILITY];
    let mut unclear = std::mem::take(&mut outcome.unclear);
    let mut went_out = false;
    while !unclear.is_empty() && !outcome.has_trouble() && !(went_out && Instant::now() >= ends) {
        let rest = unclear.split_off(most.min(unclear.len()));
        let some = std::mem::replace(&mut unclear, rest);
        let some = some.into_iter().map(|(mail, _)| mail).collect::<Vec<_>>();
        let is_move = |mail: &Changed| files_mail(&mail.actions[0].kind);
        let mut calls = some
            .iter()
            .map(|mail| {
                let change = if is_move(mail) {
                    moves[&mail.id].clone()
                } else {
                    keywords(&mail.actions)
                };
                set(c, json!({ &*mail.id: change }))
            })
            .collect::<Vec<_>>();
        let moving = some.iter().filter(|mail| is_move(mail));
        let moving = moving.map(|mail| &*mail.id).collect::<Vec<_>>();
        if !moving.is_empty() {
            calls.push(mailboxes_of(c, &moving));
        }
        match c.calls(&using, calls).await {
            Ok(answers) => {
                let mut answers = answers.into_iter();
                let mut moved = HashSet::new();
                for mut mail in some {
                    let answer = answers.next().expect("calls answers every call");
                    count_again(&mut mail.actions);
                    let moves = is_move(&mail);
                    let changed = outcome.note(answer, vec![mail], None);
                    if moves {
                        moved.extend(changed);
                    }
                }
                if let Some(answer) = answers.next() {
                    outcome.filed(answer, &moved);
                }
            }
            Err(error) => outcome.fail(actions_of(some), client::map_error(error)),
        }
        went_out = true;
    }
    outcome.unclear = unclear;
}

/// Counts that `actions` went out a second time in this try, so that what the
/// server keeps refusing ends sooner.
fn count_again(actions: &mut [PendingAction]) {
    for action in actions {
        action.attempts += 1;
    }
}

/// The change to an Email's keywords that `actions` come to.
fn keywords(actions: &[PendingAction]) -> Value {
    let keywords = actions.iter().filter_map(keyword_of);
    // Null takes one away (RFC 8620 section 5.3). The last one counts.
    keywords
        .map(|(keyword, set)| (format!("keywords/{keyword}"), set.then_some(true)))
        .collect()
}

/// The change to the mailboxes of each of `moves` that all its queued moves
/// and copies come to. Only those that they are about change, so what another
/// device did to the others stays. Mail thrown away leaves every other one.
/// None for mail that would be in no mailbox.
async fn places_of(
    ctx: &SyncCtx,
    c: &ConnectedClient,
    moves: &[Changed],
) -> Result<Vec<Option<Value>>> {
    let messages = moves.iter().map(|mail| mail.actions[0].message_id);
    let messages = messages.collect::<Vec<_>>();
    let mut places = Vec::with_capacity(moves.len());
    for some in messages.chunks(crate::CHANGES_AT_ONCE) {
        let some = some.to_vec();
        let some = ctx.db.write(move |conn| {
            let tx = conn.transaction()?;
            let some = some.into_iter().flatten().map(|id| queued_places(&tx, id));
            let some = some.collect::<Result<Vec<_>>>()?;
            tx.commit()?;
            Ok(some)
        });
        places.extend(some.await?);
    }
    if c.shared {
        let mail = moves.iter().map(|mail| &*mail.id).zip(&mut places);
        let mail = mail.filter(|(_, places)| places.thrown_away);
        let mail = mail.map(|(id, places)| (id, &mut places.mailboxes));
        shares::leave_the_rest(c, mail.collect()).await?;
    }
    let changes = places.into_iter().map(|places| {
        let mailboxes = places.mailboxes.into_iter();
        if !mailboxes.clone().any(|(_, is_in)| is_in) {
            return None;
        }
        Some(if places.thrown_away && !c.shared {
            json!({"mailboxIds": mailboxes.collect::<Value>()})
        } else {
            // Null takes it out of one (RFC 8620 section 5.3).
            mailboxes
                .map(|(id, is_in)| (format!("mailboxIds/{id}"), is_in.then_some(true)))
                .collect()
        })
    });
    Ok(changes.collect())
}

/// Where a message is to be on the server.
struct Places {
    /// Mailboxes by their ids there, each with whether it is in it then.
    mailboxes: Vec<(String, bool)>,
    /// It is in no others.
    thrown_away: bool,
}

/// Where the queued moves and copies of message `message_id` put it. The
/// server may know of all of them from here on.
fn queued_places(conn: &Connection, message_id: i64) -> Result<Places> {
    repo::actions::note_server_moved(conn, message_id)?;
    let filed = repo::messages::filed_in(conn, message_id)?;
    let thrown_away = is_thrown_away(&filed);
    let here: Vec<_> = filed.into_iter().map(|(id, _)| id).collect();
    let mut concerned = if thrown_away {
        here.iter().copied().collect()
    } else {
        repo::actions::jmap_moved_between(conn, message_id)?
    };
    // A later move went first. Naming its home too never takes the message out
    // of its last mailbox.
    if !here.iter().any(|id| concerned.contains(id)) {
        concerned.extend(here.first());
    }
    let mut mailboxes = Vec::with_capacity(concerned.len());
    for id in concerned {
        let folder = repo::folders::get(conn, id)?;
        if let Some(mailbox) = folder.and_then(|folder| folder.jmap_id) {
            mailboxes.push((mailbox, here.contains(&id)));
        }
    }
    Ok(Places {
        mailboxes,
        thrown_away,
    })
}

/// Deletes the claimed `mail` for good, but for what is elsewhere too or was
/// filed elsewhere since.
async fn delete(
    ctx: &SyncCtx,
    account_id: i64,
    c: &ConnectedClient,
    mail: Vec<Changed>,
    ends: Instant,
) -> Result<()> {
    if mail.is_empty() {
        return Ok(());
    }
    let ids = mail.iter().map(|mail| mail.id.clone()).collect::<Vec<_>>();
    let deletions = mail.iter().flat_map(|mail| mail.actions.iter().cloned());
    let deletions = deletions.collect::<Vec<_>>();
    let emptied = thrown_away_mailboxes(ctx, account_id).await?;
    let (mut kept, mut refused) = match purge_emails(ctx, c, &deletions, &ids, &emptied).await {
        Ok(purged) => purged,
        Err(error) => return failed(ctx, account_id, c, &deletions, error).await,
    };
    // As in `change_one_by_one`.
    let unclear = ids.into_iter();
    let unclear = unclear.filter(|id| matches!(refused.get(id), Some(Unchanged::Unclear(_))));
    let unclear = unclear.collect::<Vec<_>>();
    let mut again = HashSet::new();
    for some in unclear.chunks(c.calls_per_request()) {
        let trouble = refused.values().any(Unchanged::is_trouble);
        if trouble || (!again.is_empty() && Instant::now() >= ends) {
            break;
        }
        match purge_one_by_one(ctx, c, &deletions, some, &emptied).await {
            Ok((elsewhere, unchanged)) => {
                refused.retain(|id, _| !some.contains(id));
                refused.extend(unchanged);
                kept.extend(elsewhere);
                again.extend(some);
            }
            // The rest goes again later as well.
            Err(error) => {
                refused.insert(some[0].clone(), Unchanged::Itself(error));
                break;
            }
        }
    }
    let kept = refile(ctx, account_id, kept).await?;
    let filed = filed_since(ctx, &deletions).await?;
    let mut outcome = Outcome::default();
    for Changed { id, mut actions } in mail {
        let message = actions[0].message_id.unwrap_or_default();
        if let Some(unchanged) = refused.remove(&id) {
            if again.contains(&id) {
                count_again(&mut actions);
            }
            outcome.fail(actions, unchanged.into_error());
        } else if kept.contains(&message) || filed.contains_key(&message) {
            outcome.done.extend(actions);
        } else {
            outcome.gone.extend(actions);
        }
    }
    outcome.settle(ctx, account_id, c).await
}
