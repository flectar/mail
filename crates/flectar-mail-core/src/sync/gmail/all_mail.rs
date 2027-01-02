//! What a first sync reads of many messages comes from Gmail's IMAP server,
//! which counts bytes and no units, out of the folder that holds all mail but
//! Spam and Trash. The API names the messages, and stays the source of all
//! that changes. What doesn't come this way comes from the API.

use super::day::{self, Day};
use super::prefetch::Walk;
use super::{
    HydratedBody, PartSpec, Parts, SyncCtx, collect_part_specs, hydrate_parts, is_text_body_type,
    read_original, shows_messages,
};
use crate::db::repo::{self, messages::GmailQueued, text_readings::ServerText};
use crate::error::{CoreError, LimitKind, Result};
use crate::imap::{self, Session, gmail as gimap};
use crate::mime::{PartLocation, as_gmail::PART_NAME};
use crate::models::{AccountConfig, now_ms};
use crate::sync::engine::reserve_background_body_bytes;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, SemaphorePermit, watch};
use tokio::time::Instant;

/// Messages asked for at a time.
pub(super) const GROUP: usize = 100;
/// About how many bytes of texts one answer brings, or of whole messages.
const TEXTS: u64 = 1024 * 1024;
const WHOLE: u64 = 4 * 1024 * 1024;

/// The first wait before the server is asked again after a connection broke,
/// and the longest.
const AGAIN_FIRST: Duration = Duration::from_secs(60);
const AGAIN_MOST: Duration = Duration::from_secs(30 * 60);
/// Two connections at a time, besides those that wait for new mail. Gmail
/// allows an account 15, which all its mail apps share.
static PLACES: Semaphore = Semaphore::const_new(2);

/// How many opened conversations are on their way from Gmail, and the
/// longest that the texts for later wait for them.
static OPENED: LazyLock<watch::Sender<usize>> = LazyLock::new(|| watch::Sender::new(0));
const OPENED_MOST: Duration = Duration::from_secs(10);

/// Held while a conversation that someone opened is on its way.
pub(super) struct Opened(());

impl Opened {
    pub(super) fn new() -> Self {
        OPENED.send_modify(|count| *count += 1);
        Self(())
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        OPENED.send_modify(|count| *count -= 1);
    }
}

/// Waits until what someone opened is here.
async fn give_way() {
    let mut opened = OPENED.subscribe();
    let none = opened.wait_for(|count| *count == 0);
    let _ = tokio::time::timeout(OPENED_MOST, none).await;
}

/// When the server is asked again after it went wrong.
#[derive(Default)]
pub(super) struct Again {
    at: Option<Instant>,
    failures: u32,
    never: bool,
}

impl Again {
    pub(super) fn is_due(&self) -> bool {
        !self.never && self.at.is_none_or(|at| at <= Instant::now())
    }

    pub(super) fn worked(&mut self) {
        *self = Self::default();
    }

    /// What is missing doesn't come this way.
    pub(super) fn has_no_more(&mut self) {
        self.at = Some(Instant::now() + AGAIN_MOST);
    }

    /// The API goes on for now. What the server refuses or this app's own
    /// limit of a day isn't asked for again soon.
    pub(super) fn failed(&mut self, error: &CoreError) {
        if matches!(error, CoreError::Other(text) if text == OPEN_ALREADY) {
            self.at = Some(Instant::now() + Duration::from_secs(5));
            return;
        }
        if matches!(error, CoreError::Other(text) if text == STEPPED_OVER || text == ENDED) {
            self.at = None;
            return;
        }
        tracing::info!(%error, "Gmail's IMAP isn't there, the API goes on");
        self.failures += 1;
        let wait = match error {
            // The account is close to being locked, or is it.
            error if asks_to_slow_down(error) => {
                self.never = true;
                return;
            }
            _ if day::is_used_up(error) => Duration::from_secs(60 * 60),
            CoreError::ImapRefused(_) => AGAIN_MOST,
            _ => AGAIN_MOST.min(AGAIN_FIRST * 2u32.pow((self.failures - 1).min(8))),
        };
        self.at = Some(Instant::now() + wait);
    }
}

/// How long a connection lives at least before a new one may follow its end
/// at once. Gmail ends one when its token is no longer good, after an hour at
/// most, and a token that is used is good for five minutes or more.
const LASTED: Duration = Duration::from_secs(4 * 60);
const ENDED: &str = "the connection ended after a while";
const OPEN_ALREADY: &str = "no place for another connection";
/// The connection ended at an answer that can't be read. The next one goes
/// on without that message, which the API brings.
const STEPPED_OVER: &str = "an answer about a message couldn't be read";
/// How many times a new connection follows such an answer at once. After
/// that it waits as after any other failure.
const STEPS: usize = 20;

/// Whether the server turned a command down, or closed the connection, as the
/// account asked for too much.
fn asks_to_slow_down(error: &CoreError) -> bool {
    match error {
        CoreError::RateLimited { .. } => true,
        CoreError::Imap(text) => LimitKind::in_text(text).is_some(),
        _ => false,
    }
}

/// What the caller learns of `error`, which ended a connection that lived for
/// `lived`.
fn ended_after(lived: Duration, error: CoreError) -> CoreError {
    let lost = matches!(error, CoreError::Imap(_)) && !asks_to_slow_down(&error);
    if lost && lived >= LASTED {
        tracing::debug!(%error, "all mail is opened again");
        return CoreError::Other(ENDED.into());
    }
    error
}

/// The UID of each message, by its id.
type Ids = Arc<Vec<(u64, u32)>>;

/// What is known of each account's folder, so that the texts don't ask for
/// what the headers had. A message that is gone meanwhile comes from the
/// API, as whatever the server doesn't answer.
static KNOWN: Mutex<BTreeMap<i64, Folder>> = Mutex::new(BTreeMap::new());

#[derive(Default)]
struct Folder {
    /// The folder's UIDVALIDITY. Under another one the UIDs mean nothing.
    validity: u32,
    ids: Ids,
    /// Those whose answers can't be read.
    unreadable: HashSet<u32>,
    /// How many connections ended at such an answer.
    steps: usize,
}

fn known_folders() -> MutexGuard<'static, BTreeMap<i64, Folder>> {
    KNOWN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The ids known of the account's folder, which has `validity` now.
fn ids_known(account_id: i64, validity: u32) -> Ids {
    let mut folders = known_folders();
    let folder = folders.entry(account_id).or_default();
    // Without a UIDVALIDITY nothing says that UIDs stay.
    if folder.validity != validity || validity == 0 {
        *folder = Folder {
            validity,
            ..Folder::default()
        };
    }
    folder.ids.clone()
}

/// The UID after the last one of `ids`.
fn next_uid(ids: &[(u64, u32)]) -> u32 {
    let last = ids.iter().map(|(_, uid)| *uid).max();
    last.map_or(1, |last| last.saturating_add(1))
}

/// Lets go of what is known of the account's folder, as nothing is left to
/// bring.
pub(super) fn forget(account_id: i64) {
    known_folders().remove(&account_id);
}

/// Notes that the answers about `uids` can't be read, which ended a
/// connection with `error`, and returns the error for the caller.
fn step_over(
    (account_id, validity): (i64, u32),
    uids: impl IntoIterator<Item = u32>,
    error: CoreError,
) -> CoreError {
    if !matches!(error, CoreError::ImapParse(_)) || validity == 0 {
        return error;
    }
    let mut folders = known_folders();
    // The texts' walk lets go of it while none is missing.
    let folder = folders.entry(account_id).or_insert_with(|| Folder {
        validity,
        ..Folder::default()
    });
    if folder.validity != validity {
        return error;
    }
    let before = folder.unreadable.len();
    folder.unreadable.extend(uids);
    let more = folder.unreadable.len() - before;
    folder.steps += 1;
    if more == 0 || folder.steps > STEPS {
        return error;
    }
    CoreError::Other(STEPPED_OVER.into())
}

/// A connection with the folder open, to read only.
pub(super) struct AllMail {
    session: Session,
    account_id: i64,
    validity: u32,
    ids: Ids,
    day: Day,
    opened: Instant,
    _place: SemaphorePermit<'static>,
}

struct Asked {
    uid: u32,
    message: GmailQueued,
    known: ServerText,
    resource: Value,
}

impl AllMail {
    pub(super) async fn open(ctx: &SyncCtx, config: &AccountConfig) -> Result<Self> {
        // Tests name the server that they mean, never Gmail's.
        if cfg!(test) {
            return Err(CoreError::Network("no server in tests".into()));
        }
        Self::open_at(ctx, config, super::idle::GMAIL).await
    }

    pub(super) async fn open_at(
        ctx: &SyncCtx,
        config: &AccountConfig,
        server: super::idle::Endpoint,
    ) -> Result<Self> {
        let place = PLACES
            .try_acquire()
            .map_err(|_| CoreError::Other(OPEN_ALREADY.into()))?;
        let day = Day::of(ctx, config.id);
        // The answers to the sign-in and the list of folders.
        let greeting = day.take(32 * 1024).await?;
        let mut session = super::idle::sign_in(ctx, config, server).await?;
        let opened = async {
            let folders = imap::list_folders(&mut session).await?;
            let all = folders
                .iter()
                .find(|folder| folder.attributes.iter().any(|kind| is_all(kind)))
                .ok_or_else(|| CoreError::NotFound("the folder of all mail".into()))?;
            greeting.came(8 * 1024).await?;
            let folder = gimap::examine(&mut session, &all.name).await?;
            let validity = folder.uid_validity.unwrap_or(0);
            let mut ids = ids_known(config.id, validity);
            let first = next_uid(&ids);
            if folder.uid_next.is_none_or(|next| first < next) {
                let most = (folder.exists as usize).saturating_sub(ids.len()).max(1);
                let taken = day.take(64 * most as u64).await?;
                let new = gimap::message_ids(&mut session, first).await?;
                taken.came(55 * new.len() as u64).await?;
                let mut all = ids.to_vec();
                all.extend(new);
                all.sort_unstable();
                all.dedup();
                ids = Arc::new(all);
                if let Some(folder) = known_folders().get_mut(&config.id) {
                    folder.ids = ids.clone();
                }
            }
            Ok((validity, ids))
        }
        .await;
        match opened {
            Ok((validity, ids)) => {
                tracing::info!(
                    account_id = config.id,
                    messages = ids.len(),
                    "all mail open"
                );
                Ok(Self {
                    session,
                    account_id: config.id,
                    validity,
                    ids,
                    day,
                    opened: Instant::now(),
                    _place: place,
                })
            }
            Err(error) => {
                imap::hang_up(&mut session).await;
                Err(error)
            }
        }
    }

    pub(super) async fn close(self) {
        tracing::info!("all mail closed");
        imap::logout(self.session).await;
    }

    /// Ends a connection that went wrong with `error`, and returns the error
    /// for [`Again::failed`].
    pub(super) async fn hang_up(mut self, error: CoreError) -> CoreError {
        imap::hang_up(&mut self.session).await;
        ended_after(self.opened.elapsed(), error)
    }

    /// Notes that reading the answers about `asked` ended with `error` after
    /// those about `answered`. The server answers in the order of the UIDs,
    /// so the first one it didn't get to is the one that can't be read. If
    /// it's another one, the API brings a message more.
    fn ended(&self, asked: &[u32], answered: &HashSet<u32>, error: CoreError) -> CoreError {
        let left = asked.iter().copied().filter(|uid| !answered.contains(uid));
        step_over((self.account_id, self.validity), left.min(), error)
    }

    fn uid(&self, id: &str) -> Option<u32> {
        let id = u64::from_str_radix(id, 16).ok()?;
        let at = self.ids.binary_search_by_key(&id, |(id, _)| *id).ok()?;
        let uid = self.ids[at].1;
        let folders = known_folders();
        let unreadable = folders
            .get(&self.account_id)
            .is_some_and(|folder| folder.unreadable.contains(&uid));
        (!unreadable).then_some(uid)
    }

    /// The messages `ids` as the API's metadata has them, without previews.
    /// `names` are the fields of the header to bring, and `labels` the ids
    /// of the account's labels by their names. Those that aren't here are
    /// missing.
    pub(super) async fn metadata(
        &mut self,
        ids: &[String],
        names: &[String],
        labels: &HashMap<String, String>,
    ) -> Result<HashMap<String, Value>> {
        let uids: Vec<u32> = ids.iter().filter_map(|id| self.uid(id)).collect();
        let mut found = HashMap::new();
        let taken = self.day.take(4 * 1024 * uids.len() as u64).await?;
        let mut answered = HashSet::new();
        let messages = gimap::metadata(&mut self.session, &uids, names, &mut answered).await;
        let messages = messages.map_err(|error| self.ended(&uids, &answered, error))?;
        let sizes = messages.iter().map(|(_, one)| one.to_string().len() as u64);
        taken.came(sizes.sum()).await?;
        for (_, mut message) in messages {
            let mut label_ids = Vec::new();
            let mut unknown = false;
            for name in message["labels"].as_array().into_iter().flatten() {
                match label_id(name.as_str().unwrap_or_default(), labels) {
                    Some(id) => label_ids.push(id),
                    None => unknown = true,
                }
            }
            if message["seen"] != json!(true) {
                label_ids.push("UNREAD".into());
            }
            // The API has the label's id.
            if unknown || message["threadId"] == "" {
                continue;
            }
            message["labelIds"] = json!(label_ids);
            if let Some(id) = message["id"].as_str() {
                found.insert(id.to_owned(), message);
            }
        }
        Ok(found)
    }

    /// Stores the texts of `queue` as they come. Returns those that the API
    /// has to bring.
    pub(super) async fn texts(
        &mut self,
        ctx: &SyncCtx,
        config: &AccountConfig,
        queue: Vec<GmailQueued>,
        walk: &mut Walk,
    ) -> Result<Vec<GmailQueued>> {
        let mut left = Vec::new();
        let mut asked = HashMap::new();
        let ids: Vec<i64> = queue.iter().map(|message| message.message_id).collect();
        let mut known = ctx.db.read(move |conn| known(conn, &ids)).await?;
        for message in queue {
            let read = known.remove(&message.message_id);
            match (self.uid(&message.gm_msgid), read) {
                (Some(uid), Some(read)) => drop(asked.insert(uid, (message, read))),
                _ => left.push(message),
            }
        }
        give_way().await;
        let uids: Vec<u32> = asked.keys().copied().collect();
        let mut whole = Vec::new();
        let mut groups = BTreeMap::<Vec<PartLocation>, Vec<Asked>>::new();
        let taken = self.day.take(2 * 1024 * uids.len() as u64).await?;
        let mut answered = HashSet::new();
        let resources = gimap::parts(&mut self.session, &uids, &mut answered).await;
        let resources = resources.map_err(|error| self.ended(&uids, &answered, error))?;
        let sizes = resources
            .iter()
            .map(|(_, one)| one.to_string().len() as u64);
        taken.came(sizes.sum()).await?;
        for (uid, resource) in resources {
            let Some((message, known)) = asked.remove(&uid) else {
                continue;
            };
            let payload = &resource["payload"];
            let original = known.repaired || known.broken_header || shows_messages(payload);
            let mut specs = Vec::new();
            collect_part_specs(payload, &mut specs)?;
            let parts = text_parts(&specs);
            let one = Asked {
                uid,
                message,
                known,
                resource,
            };
            if original {
                whole.push(one);
            } else {
                groups.entry(parts).or_default().push(one);
            }
        }
        left.extend(asked.into_values().map(|(message, _)| message));

        for (parts, messages) in groups {
            for batch in batches(messages, TEXTS, |one| encoded(&one.resource, &parts)) {
                let bytes: u64 = batch.iter().map(|one| encoded(&one.resource, &parts)).sum();
                give_way().await;
                let _memory = reserve_background_body_bytes(bytes).await;
                let uids: Vec<u32> = batch.iter().map(|one| one.uid).collect();
                // Each part comes with its own header.
                let headers = (1024 * uids.len() * (parts.len() + 1)) as u64;
                let taken = self.day.take(bytes + headers).await?;
                let messages =
                    imap::fetch_content_sections_batch(&mut self.session, &uids, &parts).await;
                // Which one it was isn't known here, so the API brings all.
                let folder = (self.account_id, self.validity);
                let messages =
                    messages.map_err(|error| step_over(folder, uids.iter().copied(), error))?;
                let sections = messages.iter().flat_map(|message| &message.sections);
                let came: usize = sections
                    .map(|section| section.mime_header.len() + section.body.len() + 100)
                    .sum();
                taken.came(came as u64).await?;
                let mut fetched: HashMap<u32, _> = messages
                    .into_iter()
                    .map(|message| (message.uid, message.sections))
                    .collect();
                let mut came = Vec::with_capacity(batch.len());
                for one in batch {
                    let sections = fetched.remove(&one.uid).unwrap_or_default();
                    match read_parts(&one.resource, sections, parts.len()).await {
                        Ok(body) => came.push((one.message.gm_msgid, body)),
                        Err(error) => {
                            tracing::debug!(%error, "a text comes from the API");
                            left.push(one.message);
                        }
                    }
                }
                walk.store(ctx, config, came).await;
            }
        }
        for batch in batches(whole, WHOLE, |one| one.message.size.max(0) as u64) {
            let bytes: u64 = batch.iter().map(|one| one.message.size.max(0) as u64).sum();
            give_way().await;
            let _memory = reserve_background_body_bytes(bytes).await;
            let uids: Vec<u32> = batch.iter().map(|one| one.uid).collect();
            let set = imap::normalized_uid_set(&uids)?;
            let taken = self.day.take(bytes + 1024 * uids.len() as u64).await?;
            let mut fetched: HashMap<u32, Vec<u8>> =
                imap::fetch_full_batch(&mut self.session, &set)
                    .await?
                    .into_iter()
                    .collect();
            let sizes = fetched.values().map(|raw| raw.len() as u64 + 100);
            taken.came(sizes.sum()).await?;
            let mut came = Vec::with_capacity(batch.len());
            for one in batch {
                let Some(raw) = fetched.remove(&one.uid) else {
                    left.push(one.message);
                    continue;
                };
                let id = &one.message.gm_msgid;
                let body = read_original(ctx, config, id, &raw, one.known).await?;
                came.push((one.message.gm_msgid, body));
            }
            walk.store(ctx, config, came).await;
        }
        Ok(left)
    }
}

/// How the text of each of `ids` was read, without drafts: a save looks for
/// their files by Gmail's names.
fn known(conn: &rusqlite::Connection, ids: &[i64]) -> Result<HashMap<i64, ServerText>> {
    let since = now_ms() - crate::sync::ingest::CHIME_RECENT_MS;
    let mut known = HashMap::new();
    let mut draft = conn.prepare_cached("SELECT is_draft FROM messages WHERE id = ?1")?;
    for id in ids {
        if !draft.query_row([id], |row| row.get::<_, bool>(0))? {
            known.insert(*id, repo::text_readings::server_text(conn, *id, since)?);
        }
    }
    Ok(known)
}

/// `messages` in order, as many together as fit in `most` bytes.
fn batches(messages: Vec<Asked>, most: u64, size: impl Fn(&Asked) -> u64) -> Vec<Vec<Asked>> {
    let mut batches = Vec::<Vec<Asked>>::new();
    let mut bytes = 0;
    for one in messages {
        let next = size(&one);
        match batches.last_mut() {
            Some(batch) if bytes + next <= most => batch.push(one),
            _ => {
                bytes = 0;
                batches.push(vec![one]);
            }
        }
        bytes += next;
    }
    batches
}

/// The parts that reading a text needs, as [`hydrate_parts`] picks them.
fn text_parts(specs: &[PartSpec]) -> Vec<PartLocation> {
    let mut report = false;
    let mut parts = Vec::new();
    for spec in specs {
        let is_report = !report && crate::mime::is_disposition_report_part(&spec.mime_type);
        report |= is_report;
        let calendar = crate::mime::calendar_part(&spec.mime_type, spec.filename.as_deref())
            .is_some_and(|part| {
                !spec.in_message && part.reads(u64::try_from(spec.size).unwrap_or(0))
            });
        let text = !spec.is_attachment && is_text_body_type(&spec.mime_type);
        if spec.provider_attachment_id.is_some() && (text || is_report || calendar) {
            parts.push(location(&spec.part_id));
        }
    }
    parts
}

/// Where IMAP has the part that the API numbers `id`, from 0 on.
fn location(id: &str) -> PartLocation {
    if id.is_empty() {
        return PartLocation {
            section: "1".into(),
            whole_body: true,
        };
    }
    let numbers = id
        .split('.')
        .map(|number| (number.parse::<u32>().unwrap_or(0) + 1).to_string());
    PartLocation {
        section: numbers.collect::<Vec<_>>().join("."),
        whole_body: false,
    }
}

/// The API's number of the part at `location`.
fn part_id(section: &imap::FetchedSection, whole: bool) -> String {
    if whole {
        return String::new();
    }
    let numbers = section
        .section
        .split('.')
        .map(|number| (number.parse::<u32>().unwrap_or(1).saturating_sub(1)).to_string());
    numbers.collect::<Vec<_>>().join(".")
}

/// How many bytes `parts` of a message are on the way.
fn encoded(resource: &Value, parts: &[PartLocation]) -> u64 {
    fn sum(part: &Value, wanted: &[PartLocation]) -> u64 {
        let here = part["partId"].as_str().map(location);
        let own = match here.is_some_and(|here| wanted.contains(&here)) {
            true => part["body"]["encoded"].as_u64().unwrap_or(0),
            false => 0,
        };
        let inside = part["parts"].as_array().into_iter().flatten();
        own + inside.map(|part| sum(part, wanted)).sum::<u64>()
    }
    sum(&resource["payload"], parts)
}

async fn read_parts(
    resource: &Value,
    sections: Vec<imap::FetchedSection>,
    wanted: usize,
) -> Result<HydratedBody> {
    if sections.len() != wanted {
        return Err(CoreError::Mime("Gmail left out a part".into()));
    }
    let whole = resource["payload"]["parts"].is_null();
    let mut here = HashMap::new();
    for section in sections {
        let bytes = crate::mime::as_gmail::content(&section.mime_header, &section.body)
            .ok_or_else(|| CoreError::Mime("a part isn't Base64".into()))?;
        here.insert(part_id(&section, whole), bytes);
    }
    hydrate_parts(Parts::Here(&here), resource).await
}

fn is_all(kind: &str) -> bool {
    kind.trim_matches(|letter: char| !letter.is_ascii_alphabetic()) == "all"
        || kind.contains("\\all\"")
}

/// The id of the label that IMAP names `name`. Gmail's own have a backslash.
fn label_id(name: &str, labels: &HashMap<String, String>) -> Option<String> {
    let own = match name.trim_start_matches('\\') {
        _ if !name.starts_with('\\') => None,
        "Inbox" => Some("INBOX"),
        "Sent" => Some("SENT"),
        "Draft" | "Drafts" => Some("DRAFT"),
        "Starred" => Some("STARRED"),
        "Important" => Some("IMPORTANT"),
        _ => None,
    };
    own.map(str::to_owned)
        .or_else(|| labels.get(&imap::decode_mailbox_name(name)).cloned())
}

/// Whether Gmail's name of a file is only the number of its part.
pub(super) fn part_of(name: &str) -> Option<&str> {
    name.strip_prefix(PART_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::gmail::idle::tests::{Server, with_token};

    /// What is known of the folders is shared. Each test has accounts of its
    /// own.
    #[test]
    fn ids_are_kept_for_the_same_account_and_folder() {
        assert!(ids_known(70, 3).is_empty());
        let ids = Arc::new(vec![(10, 4), (11, 9), (12, 2)]);
        known_folders().get_mut(&70).unwrap().ids = ids;
        assert!(ids_known(71, 3).is_empty(), "another account");
        // A second connection has them as well.
        assert_eq!(ids_known(70, 3).len(), 3);
        // Only what came after them is asked for.
        assert_eq!(next_uid(&ids_known(70, 3)), 10);
        assert_eq!(next_uid(&[]), 1);
        assert!(ids_known(70, 4).is_empty(), "the folder numbers anew");
        assert!(ids_known(70, 3).is_empty());
        forget(70);
        assert!(!known_folders().contains_key(&70));
        forget(71);
    }

    #[tokio::test]
    async fn only_so_many_connections_follow_unreadable_answers_at_once() {
        let unread = || CoreError::ImapParse("no".into());
        ids_known(72, 3);
        let mut again = Again::default();
        for uid in 1..=STEPS as u32 {
            again.failed(&step_over((72, 3), [uid], unread()));
            assert!(again.is_due());
        }
        again.failed(&step_over((72, 3), [500], unread()));
        assert!(!again.is_due());
        // The API brings that one too.
        assert!(known_folders()[&72].unreadable.contains(&500));

        // Nothing was learned, or nothing is kept: no new connection at once.
        for (validity, uid) in [(4, None), (0, Some(1))] {
            ids_known(72, validity);
            let mut again = Again::default();
            again.failed(&step_over((72, validity), uid, unread()));
            assert!(!again.is_due());
        }
        forget(72);
    }

    #[tokio::test]
    async fn a_new_connection_follows_one_that_ended_after_a_while() {
        let expired = || imap::closed_during_fetch("BYE Session expired, please login again.");
        let due = |error: &CoreError| {
            let mut again = Again::default();
            again.failed(error);
            again.is_due()
        };
        assert!(due(&ended_after(LASTED, expired())));
        // One that ends sooner waits, or they would follow each other.
        assert!(!due(&ended_after(LASTED / 2, expired())));
        // So does what the server refuses, however long it served.
        let refused = CoreError::ImapRefused("NO not now".into());
        assert!(!due(&ended_after(LASTED, refused)));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_asked_again_once_the_account_had_too_much() {
        let words = "BYE [OVERQUOTA] Account exceeded command or bandwidth limits.";
        let error = ended_after(LASTED, imap::closed_during_fetch(words));
        let mut again = Again::default();
        again.failed(&error);
        tokio::time::advance(AGAIN_MOST * 48).await;
        assert!(!again.is_due());
    }

    #[tokio::test]
    async fn the_end_of_a_session_reads_as_one() {
        let server = Server::start(false).await;
        server.answer_with(|command| match command.starts_with("UID FETCH 1,3 ") {
            true => Some("* BYE Session expired, please login again.\r\n".into()),
            false => answer(command),
        });
        let (_dir, ctx, config) = account(74).await;
        let mut all = AllMail::open_at(&ctx, &config, server.endpoint())
            .await
            .unwrap();
        let ids = ["10".to_owned(), "12".to_owned()];
        let names = ["Subject".to_owned()];
        let found = all.metadata(&ids, &names, &HashMap::new()).await;
        let error = ended_after(LASTED, found.unwrap_err());
        assert!(
            matches!(&error, CoreError::Other(text) if text == ENDED),
            "{error}"
        );
        all.close().await;
        forget(config.id);
    }

    #[tokio::test(start_paused = true)]
    async fn texts_for_later_wait_for_what_someone_opened() {
        let opened = Opened::new();
        let began = Instant::now();
        let waits = tokio::spawn(give_way());
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!waits.is_finished());
        drop(opened);
        waits.await.unwrap();
        // Other tests can open conversations meanwhile, but none for long.
        assert!(began.elapsed() <= OPENED_MOST);
        let _opened = Opened::new();
        let began = Instant::now();
        give_way().await;
        assert_eq!(began.elapsed().as_secs(), OPENED_MOST.as_secs());
    }

    /// Message 2 of three has a BODYSTRUCTURE that can't be read. The parser
    /// passes over one without brackets inside, and fails at this one.
    fn answer(command: &str) -> Option<Vec<u8>> {
        let folder = "* LIST (\\All \\HasNoChildren) \"/\" \"[Gmail]/All Mail\"\r\n";
        if command.starts_with("LIST") {
            return Some(folder.into());
        }
        let (set, query) = command.strip_prefix("UID FETCH ")?.split_once(' ')?;
        let mut lines = String::new();
        for uid in 1..=3u32 {
            let asked = set.split(',').any(|range| {
                let (first, last) = range.split_once(':').unwrap_or((range, range));
                let last = last.parse().unwrap_or(u32::MAX);
                (first.parse().unwrap()..=last).contains(&uid)
            });
            if !asked {
                continue;
            }
            lines += &format!("* {uid} FETCH (UID {uid} X-GM-MSGID {}", 15 + uid);
            if query.contains("BODYSTRUCTURE") {
                let size = if uid == 2 { "many" } else { "5" };
                let fields = query.split_once("HEADER.FIELDS (").unwrap().1;
                let fields = fields.split_once(')').unwrap().0;
                lines += &format!(
                    " X-GM-THRID 16 X-GM-LABELS () FLAGS (\\Seen) RFC822.SIZE 90 \
                     BODYSTRUCTURE (\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" {size} 1 NIL NIL NIL) \
                     BODY[HEADER.FIELDS ({fields})] {{16}}\r\nSubject: One\r\n\r\n"
                );
            }
            lines += ")\r\n";
        }
        Some(lines.into_bytes())
    }

    /// An account with the number `id` that has a token.
    async fn account(id: i64) -> (tempfile::TempDir, SyncCtx, AccountConfig) {
        let (dir, ctx, mut config) = with_token().await;
        config.id = id;
        ctx.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO accounts (
                        id, email, provider, auth_kind, mail_protocol, username, incoming_host,
                        incoming_port, smtp_host, smtp_port, created_at, settings_json
                     ) VALUES (?1, 'other@gmail.example', 'gmail', 'oauth2', 'gmail', 'other',
                        '', 0, '', 0, 0, '{}')",
                    [id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        ctx.tokens
            .store_initial(
                id,
                "access".into(),
                Some(3600),
                Some("refresh".into()),
                "client".into(),
                None,
            )
            .await
            .unwrap();
        (dir, ctx, config)
    }

    #[tokio::test]
    async fn a_message_that_cannot_be_read_is_left_to_the_api() {
        let server = Server::start(false).await;
        server.answer_with(answer);
        let (_dir, ctx, config) = account(73).await;
        let ids: Vec<String> = ["10", "11", "12"].map(str::to_owned).into();
        let names = ["Subject".to_owned()];
        let labels = HashMap::new();
        let mut again = Again::default();

        let mut all = AllMail::open_at(&ctx, &config, server.endpoint())
            .await
            .unwrap();
        let error = all.metadata(&ids, &names, &labels).await.unwrap_err();
        assert!(
            matches!(&error, CoreError::Other(text) if text == STEPPED_OVER),
            "{error}"
        );
        again.failed(&all.hang_up(error).await);
        assert!(again.is_due());

        let mut all = AllMail::open_at(&ctx, &config, server.endpoint())
            .await
            .unwrap();
        let found = all.metadata(&ids, &names, &labels).await.unwrap();
        let mut found: Vec<&str> = found.keys().map(String::as_str).collect();
        found.sort_unstable();
        assert_eq!(found, ["10", "12"]);
        all.close().await;
        forget(config.id);

        let fetches: Vec<String> = server
            .commands()
            .into_iter()
            .filter(|command| command.starts_with("UID FETCH"))
            .collect();
        // The ids came once.
        assert_eq!(fetches.len(), 3, "{fetches:?}");
        assert!(fetches[0].starts_with("UID FETCH 1:* "));
        assert!(fetches[1].starts_with("UID FETCH 1:3 "));
        assert!(fetches[2].starts_with("UID FETCH 1,3 "));
    }
}
