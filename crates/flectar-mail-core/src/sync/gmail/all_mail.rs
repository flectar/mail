//! A trial (item 257): what a first sync reads of many messages comes from
//! Gmail's IMAP server, which counts bytes and no units, out of the folder
//! that holds all mail but Spam and Trash. The API names the messages,
//! and stays the source of all that changes. What doesn't come this way
//! comes from the API as before.

use super::day::Day;
use super::prefetch::Walk;
use super::{
    HydratedBody, PartSpec, Parts, SyncCtx, collect_part_specs, hydrate_parts, is_text_body_type,
    read_original, shows_messages,
};
use crate::db::repo::{self, messages::GmailQueued, text_readings::ServerText};
use crate::error::{CoreError, Result};
use crate::imap::{self, Session, gmail as gimap};
use crate::mime::{PartLocation, as_gmail::PART_NAME};
use crate::models::{AccountConfig, now_ms};
use crate::sync::engine::reserve_background_body_bytes;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

/// Messages asked for at a time.
pub(super) const GROUP: usize = 100;
/// About how many bytes of texts one answer brings, or of whole messages.
const TEXTS: u64 = 1024 * 1024;
const WHOLE: u64 = 4 * 1024 * 1024;

/// Which of it the trial does, by `FLECTAR_TRIAL_GMAIL_IMAP`: `texts`,
/// `all` for the headers too, or nothing.
pub(super) fn trial() -> (bool, bool) {
    match std::env::var("FLECTAR_TRIAL_GMAIL_IMAP").as_deref() {
        Ok("texts") => (true, false),
        Ok("all") => (true, true),
        _ => (false, false),
    }
}

/// A connection with the folder open, to read only.
pub(super) struct AllMail {
    session: Session,
    /// The UID of each message, by its id.
    uids: Vec<(u64, u32)>,
    day: Day,
}

struct Asked {
    uid: u32,
    message: GmailQueued,
    known: ServerText,
    resource: Value,
}

impl AllMail {
    pub(super) async fn open(ctx: &SyncCtx, config: &AccountConfig) -> Result<Self> {
        let day = Day::of(ctx, config.id);
        // The answers to the sign-in and the list of folders.
        let _greeting = day.take(32 * 1024).await?;
        let mut session = super::idle::sign_in(ctx, config, super::idle::GMAIL).await?;
        let uids = async {
            let folders = imap::list_folders(&mut session).await?;
            let all = folders
                .iter()
                .find(|folder| folder.attributes.iter().any(|kind| is_all(kind)))
                .ok_or_else(|| CoreError::NotFound("the folder of all mail".into()))?;
            let messages = gimap::examine(&mut session, &all.name).await?;
            let taken = day.take(64 * u64::from(messages)).await?;
            let uids = gimap::message_ids(&mut session).await?;
            taken.came(55 * uids.len() as u64).await?;
            Ok(uids)
        }
        .await;
        match uids {
            Ok(uids) => {
                tracing::info!(
                    account_id = config.id,
                    messages = uids.len(),
                    "all mail open"
                );
                Ok(Self { session, uids, day })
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

    fn uid(&self, id: &str) -> Option<u32> {
        let id = u64::from_str_radix(id, 16).ok()?;
        let at = self.uids.binary_search_by_key(&id, |(id, _)| *id).ok()?;
        Some(self.uids[at].1)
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
        let messages = gimap::metadata(&mut self.session, &uids, names).await?;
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

    /// Stores the texts of `queue` as they come. Returns those
    /// that the API has to bring.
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
        let uids: Vec<u32> = asked.keys().copied().collect();
        let mut whole = Vec::new();
        let mut groups = BTreeMap::<Vec<PartLocation>, Vec<Asked>>::new();
        let taken = self.day.take(2 * 1024 * uids.len() as u64).await?;
        let resources = gimap::parts(&mut self.session, &uids).await?;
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
                let _memory = reserve_background_body_bytes(bytes).await;
                let uids: Vec<u32> = batch.iter().map(|one| one.uid).collect();
                // Each part comes with its own header.
                let headers = (1024 * uids.len() * (parts.len() + 1)) as u64;
                let taken = self.day.take(bytes + headers).await?;
                let messages =
                    imap::fetch_content_sections_batch(&mut self.session, &uids, &parts).await?;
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
