//! Graph tracks each folder independently. Only send query options with
//! the first request. Save the complete, opaque continuation URL with the
//! page's changes. See https://learn.microsoft.com/graph/delta-query-messages

use super::batch::{Answer, Request};
use super::{
    Mail, PREFER, PREFER_LARGE, decode, invalid, is_answer, only_this_failed, refused,
    validated_graph_url,
};
use crate::db::repo::ews::TreeFolder;
use crate::error::{CoreError, Result};
use crate::exchange::mail::{Delta, FlagStatus, Item, ItemChange, ItemKind, ItemPage, MessagePage};
use crate::graph::resource_key;
use crate::models::{Address, Importance};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use url::Url;

const FOLDER_FIELDS: &str = "id,parentFolderId,displayName,isHidden";
pub(super) const MESSAGE_FIELDS: &str = "id,changeKey,parentFolderId,receivedDateTime,sentDateTime,subject,from,sender,toRecipients,ccRecipients,bccRecipients,replyTo,internetMessageId,internetMessageHeaders,isRead,isDraft,hasAttachments,importance,flag";

pub(crate) struct FolderPage {
    pub state: String,
    pub last: bool,
    pub changes: Vec<(String, Option<TreeFolder>)>,
}

/// How many messages [`Mail::newest`] asks for at once, as many as a page of
/// changes has.
const NEWEST: &str = "50";

/// How often a message is asked for that the server has a fault with, and how
/// long to wait in between.
const TRIES: usize = 3;
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 1_000 });

/// What reading messages one at a time brought.
#[derive(Default)]
pub(crate) struct ReadEach {
    pub items: HashMap<String, Item>,
    pub gone: HashSet<String>,
    /// Those the server gave no good answer for.
    pub left_out: Vec<String>,
}

/// Messages of a folder as they are now, newest first.
pub(crate) struct Newest {
    pub items: Vec<Item>,
    /// Where the older ones are.
    pub next: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct MessageList {
    pub(super) value: Vec<Value>,
    #[serde(rename = "@odata.nextLink")]
    pub(super) next: Option<String>,
}

#[derive(Deserialize)]
struct Page {
    value: Vec<Value>,
    #[serde(rename = "@odata.nextLink")]
    next: Option<String>,
    #[serde(rename = "@odata.deltaLink")]
    delta: Option<String>,
}

impl Page {
    fn cursor(
        &self,
        mail: &Mail,
        folder_id: Option<&str>,
        previous: Option<&str>,
    ) -> Result<(String, bool)> {
        let (url, last) = match (&self.next, &self.delta) {
            (Some(link), None) if Some(link.as_str()) != previous => (link, false),
            (None, Some(link)) => (link, true),
            _ => return Err(invalid("delta cursor")),
        };
        // Validate before committing a page, including its *last* link.
        mail.delta_url(url, folder_id)?;
        Ok((url.clone(), last))
    }
}

pub(super) fn id_of(value: &Value) -> Result<&str> {
    value["id"]
        .as_str()
        .filter(|id| {
            !matches!(*id, "" | "." | "..") && id.len() <= 4096 && !id.contains(char::is_control)
        })
        .ok_or_else(|| invalid("resource ID"))
}

pub(super) fn folder(value: &Value) -> Result<TreeFolder> {
    Ok(TreeFolder {
        ews_id: id_of(value)?.to_owned(),
        parent_id: Some(
            value["parentFolderId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("folder parent"))?
                .to_owned(),
        ),
        name: value["displayName"]
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| invalid("folder name"))?
            .to_owned(),
        mail: value["@odata.type"] != "#microsoft.graph.mailSearchFolder",
        hidden: value["isHidden"].as_bool().unwrap_or(false),
    })
}

fn address(recipient: &Value) -> Option<Address> {
    let entry = &recipient["emailAddress"];
    let email = entry["address"].as_str()?.trim();
    if email.is_empty() || email.contains(['\n', '\r']) {
        return None;
    }
    Some(Address {
        name: entry["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| s.replace(['\n', '\r'], " ")),
        email: email.to_owned(),
    })
}

fn addresses(value: &Value) -> Vec<Address> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(address)
        .collect()
}

fn date(value: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|d| d.timestamp_millis())
}

/// Reconstruct the header block for threading, rules and sender validation.
/// An unfolded value must never be able to inject another header field.
fn headers(value: &Value) -> Option<String> {
    let mut block = String::new();
    for field in value.as_array()? {
        let (Some(name), Some(value)) = (field["name"].as_str(), field["value"].as_str()) else {
            continue;
        };
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_graphic() && c != b':') {
            continue;
        }
        if block.len() + name.len() + value.len() > 256 * 1024 {
            return None;
        }
        block.push_str(name);
        block.push_str(": ");
        block.push_str(&value.replace(['\r', '\n'], " "));
        block.push_str("\r\n");
    }
    block.push_str("\r\n");
    Some(block)
}

pub(super) fn message(value: &Value) -> Result<Item> {
    let boolean = |name: &str| {
        value[name]
            .as_bool()
            .ok_or_else(|| invalid("message property"))
    };
    let is_draft = boolean("isDraft")?;
    let graph_draft_key = if is_draft {
        Some(
            value["changeKey"]
                .as_str()
                .filter(|key| !key.is_empty())
                .ok_or_else(|| invalid("draft version"))?
                .to_owned(),
        )
    } else {
        None
    };
    Ok(Item {
        id: id_of(value)?.to_owned(),
        folder_id: Some(
            value["parentFolderId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| invalid("message folder"))?
                .to_owned(),
        ),
        subject: value["subject"].as_str().map(str::to_owned),
        received_ms: date(&value["receivedDateTime"]),
        sent_ms: date(&value["sentDateTime"]),
        has_attachments: boolean("hasAttachments")?,
        is_draft,
        graph_draft_key,
        is_read: boolean("isRead")?,
        flag: match value["flag"]["flagStatus"].as_str() {
            Some("flagged") => Some(FlagStatus::Flagged),
            Some("complete") => Some(FlagStatus::Complete),
            Some("notFlagged") => Some(FlagStatus::NotFlagged),
            _ => None,
        },
        importance: match value["importance"].as_str() {
            Some("high") => Some(Importance::High),
            Some("normal") => Some(Importance::Normal),
            Some("low") => Some(Importance::Low),
            _ => None,
        },
        from: address(&value["from"]).or_else(|| address(&value["sender"])),
        to: addresses(&value["toRecipients"]),
        cc: addresses(&value["ccRecipients"]),
        bcc: addresses(&value["bccRecipients"]),
        reply_to: addresses(&value["replyTo"]),
        message_id: value["internetMessageId"].as_str().map(str::to_owned),
        transport_headers: headers(&value["internetMessageHeaders"]),
        ..Item::default()
    })
}

/// What an answer that isn't a page says, with the `error` in it. It can be that
/// the state the request went on from, if it did, is no longer known.
fn no_page<T>(status: StatusCode, goes_on: bool, error: &Value) -> Result<Delta<T>> {
    let unknown = matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
        && error["error"]["code"].as_str().is_some_and(|code| {
            code.eq_ignore_ascii_case("SyncStateNotFound")
                || code.eq_ignore_ascii_case("ErrorInvalidSyncStateData")
        });
    if goes_on && (unknown || status == StatusCode::GONE) {
        return Ok(Delta::Expired);
    }
    if status == StatusCode::NOT_FOUND {
        return Ok(Delta::Missing);
    }
    Err(refused(status))
}

impl Mail {
    /// What a path that Graph gave names in this mailbox, or None when it
    /// names another one.
    pub(super) fn in_mailbox<'a>(&self, segments: &'a [&'a str]) -> Option<&'a [&'a str]> {
        if let [me, rest @ ..] = segments
            && me.eq_ignore_ascii_case("me")
            && self.shared.is_none()
        {
            return Some(rest);
        }
        let (user, rest) = resource_key(segments, "users")?;
        // Graph can canonicalize a mailbox address to a directory ID.
        let another = user.is_empty()
            || self
                .shared
                .as_ref()
                .is_some_and(|address| user.contains('@') && !user.eq_ignore_ascii_case(address));
        (!another).then_some(rest)
    }

    /// Validate both returned and persisted cursors against the collection
    /// being synced. Following a different folder's cursor during a full
    /// listing could make all the original folder's messages look deleted.
    fn delta_url(&self, link: &str, folder_id: Option<&str>) -> Result<Url> {
        self.page_url(link, folder_id, true)
    }

    /// [`Self::delta_url`], or without `delta`, a link that goes on with the
    /// list itself.
    pub(super) fn page_url(&self, link: &str, folder_id: Option<&str>, delta: bool) -> Result<Url> {
        let url = validated_graph_url(link)?;
        let bad = || invalid("mail page URL");
        let path = url.path().strip_prefix("/v1.0/").ok_or_else(bad)?;
        let segments: Vec<_> = path.split('/').collect();
        let collection = self.in_mailbox(&segments).ok_or_else(bad)?;
        let (resource, expected) = match folder_id {
            None => (collection, "mailFolders"),
            Some(id) => {
                let (key, rest) = resource_key(collection, "mailFolders").ok_or_else(bad)?;
                if key != id {
                    return Err(bad());
                }
                (rest, "messages")
            }
        };
        let fits = match resource {
            [name] if !delta => name.eq_ignore_ascii_case(expected),
            [name, last] if delta => {
                name.eq_ignore_ascii_case(expected) && last.eq_ignore_ascii_case("delta")
            }
            _ => false,
        };
        if !fits {
            return Err(bad());
        }
        Ok(url)
    }

    async fn delta(
        &self,
        initial: Url,
        folder_id: Option<&str>,
        previous: Option<&str>,
        prefer: &str,
    ) -> Result<Delta<Page>> {
        let url = match previous {
            Some(link) => self.delta_url(link, folder_id)?,
            None => initial,
        };
        let response = self
            .response_as(prefer, Method::GET, url, None, None)
            .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(Delta::Page(decode(response).await?));
        }
        let error = match status {
            StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND if previous.is_some() => {
                decode(response).await.unwrap_or_default()
            }
            _ => Value::Null,
        };
        no_page(status, previous.is_some(), &error)
    }

    /// The ids of folders by their well-known `names`, asked for together.
    pub(crate) async fn folder_ids(&self, names: &[&str]) -> Result<Vec<Result<String>>> {
        let urls = names.iter().map(|name| {
            let mut url = self.endpoint(&["mailFolders", name])?;
            url.query_pairs_mut().append_pair("$select", "id");
            Ok(url)
        });
        let ids = self.read_together(urls.collect::<Result<_>>()?).await?;
        let ids = ids.into_iter().map(|id| Ok(id_of(&id?)?.to_owned()));
        Ok(ids.collect())
    }

    pub(crate) async fn folder_id(&self, name: &str) -> Result<String> {
        let mut url = self.endpoint(&["mailFolders", name])?;
        url.query_pairs_mut().append_pair("$select", "id");
        Ok(id_of(&self.get(url).await?)?.to_owned())
    }

    /// How many unread messages folders have, asked for together. After a limit
    /// the rest may be left out.
    pub(crate) async fn unread_counts(&self, ids: &[&str]) -> Result<Vec<Result<i64>>> {
        let urls = ids.iter().map(|id| {
            let mut url = self.endpoint(&["mailFolders", id])?;
            url.query_pairs_mut()
                .append_pair("$select", "unreadItemCount");
            Ok(url)
        });
        let counts = self.read_together(urls.collect::<Result<_>>()?).await?;
        let counts = counts.into_iter().map(|count| {
            count?["unreadItemCount"]
                .as_i64()
                .filter(|n| *n >= 0)
                .ok_or_else(|| invalid("unread count"))
        });
        Ok(counts.collect())
    }

    pub(crate) async fn folders(&self, previous: Option<&str>) -> Result<Delta<FolderPage>> {
        let mut url = self.endpoint(&["mailFolders", "delta"])?;
        url.query_pairs_mut().append_pair("$select", FOLDER_FIELDS);
        let page = match self.delta(url, None, previous, PREFER).await? {
            Delta::Page(page) => page,
            Delta::Missing => return Ok(Delta::Missing),
            Delta::Expired => return Ok(Delta::Expired),
        };
        let (state, last) = page.cursor(self, None, previous)?;
        let mut changes = Vec::new();
        for row in page.value {
            let id = id_of(&row)?.to_owned();
            let info = if row.get("@removed").is_some() {
                None
            } else if let Ok(info) = folder(&row) {
                Some(info)
            } else {
                // A rename can arrive without a parent. Resolve partial
                // updates before committing the hierarchy and its cursor.
                let mut url = self.endpoint(&["mailFolders", &id])?;
                url.query_pairs_mut().append_pair("$select", FOLDER_FIELDS);
                match self.get::<Value>(url).await {
                    Ok(current) => {
                        let info = folder(&current)?;
                        if info.ews_id != id {
                            return Err(invalid("folder ID"));
                        }
                        Some(info)
                    }
                    Err(CoreError::NotFound(_)) => None,
                    Err(error) => return Err(error),
                }
            };
            changes.push((id, info));
        }
        Ok(Delta::Page(FolderPage {
            state,
            last,
            changes,
        }))
    }

    pub(crate) async fn item(&self, id: &str) -> Result<Item> {
        let mut url = self.endpoint(&["messages", id])?;
        url.query_pairs_mut().append_pair("$select", MESSAGE_FIELDS);
        let item = message(&self.get(url).await?)?;
        if item.id != id {
            return Err(invalid("message ID"));
        }
        Ok(item)
    }

    /// Reads messages one at a time. One that the server refuses, or can't
    /// answer for after some tries, is left out, as it would hold up all the
    /// others at every check. What isn't about a message alone is an error.
    pub(crate) async fn read_each(&self, mut ids: Vec<String>) -> Result<ReadEach> {
        let mut read = ReadEach::default();
        let mut problems = HashMap::<_, usize>::new();
        for tries_left in (0..TRIES).rev() {
            let mut again = Vec::new();
            for id in ids {
                let error = match self.item(&id).await {
                    Ok(item) => {
                        read.items.insert(id, item);
                        continue;
                    }
                    Err(error) => error,
                };
                match &error {
                    CoreError::NotFound(_) => {
                        read.gone.insert(id);
                    }
                    CoreError::Network(reason) if tries_left > 0 && is_answer(reason) => {
                        again.push(id);
                    }
                    _ => {
                        let Some(problem) = only_this_failed(&error) else {
                            return Err(error);
                        };
                        *problems.entry(problem).or_default() += 1;
                        read.left_out.push(id);
                    }
                }
            }
            if again.is_empty() {
                break;
            }
            tokio::time::sleep(PAUSE).await;
            ids = again;
        }
        for (problem, messages) in problems {
            tracing::warn!(
                account_id = self.owner,
                problem,
                messages,
                "Microsoft Graph gave no good answer for messages; going on without them"
            );
        }
        Ok(read)
    }

    /// Messages, at most [`BATCH_MOST`], wherever each is now, or None once
    /// it's gone.
    pub(crate) async fn items(&self, ids: &[String]) -> Result<Vec<Result<Option<Item>>>> {
        let mut requests = Vec::with_capacity(ids.len());
        for id in ids {
            let mut url = self.endpoint(&["messages", id])?;
            url.query_pairs_mut().append_pair("$select", MESSAGE_FIELDS);
            requests.push(Request::new(Method::GET, url));
        }
        let answers = self.together(requests).await?.into_iter().zip(ids);
        let items = answers.map(|(answer, id)| {
            let answer = answer?;
            // Only an explicit item-not-found response confirms that.
            if answer.status == StatusCode::NOT_FOUND
                && answer.body["error"]["code"] == "ErrorItemNotFound"
            {
                return Ok(None);
            }
            let item = message(&answer.success()?)?;
            if item.id != *id {
                return Err(invalid("message ID"));
            }
            Ok(Some(item))
        });
        Ok(items.collect())
    }

    /// The newest messages of a folder, or with `next`, those that follow.
    /// None when the folder is gone. Unlike a round of changes this always
    /// starts with the newest. See
    /// https://learn.microsoft.com/graph/api/user-list-messages
    pub(crate) async fn newest(
        &self,
        folder_id: &str,
        next: Option<&str>,
    ) -> Result<Option<Newest>> {
        let url = match next {
            Some(link) => self.page_url(link, Some(folder_id), false)?,
            None => {
                let mut url = self.endpoint(&["mailFolders", folder_id, "messages"])?;
                url.query_pairs_mut()
                    .append_pair("$select", MESSAGE_FIELDS)
                    .append_pair("$orderby", "receivedDateTime desc")
                    .append_pair("$top", NEWEST);
                url
            }
        };
        let response = self.response(Method::GET, url, None, None).await?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(refused(status));
        }
        let list: MessageList = decode(response).await?;
        let mut rows = Vec::new();
        let mut partial = Vec::new();
        for row in &list.value {
            match message(row) {
                Ok(item) => rows.push(Ok(item)),
                Err(_) => {
                    let id = id_of(row)?;
                    partial.push(id.to_owned());
                    rows.push(Err(id));
                }
            }
        }
        let mut read = self.read_each(partial).await?;
        let items = rows.into_iter().filter_map(|row| match row {
            Ok(item) => Some(item),
            Err(id) => read.items.remove(id),
        });
        Ok(Some(Newest {
            items: items.collect(),
            next: list.next,
        }))
    }

    /// Asks for the changes of folders, at most [`BATCH_MOST`], together. Each
    /// comes with its id and its state. None for one that has to be asked about
    /// alone, by [`Self::messages`].
    ///
    /// [`BATCH_MOST`]: super::BATCH_MOST
    pub(crate) async fn changes_together(
        &self,
        folders: &[(&str, &str)],
    ) -> Result<Vec<Result<Option<Answer>>>> {
        let requests = folders.iter().map(|(id, state)| {
            let url = self.delta_url(state, Some(id))?;
            Ok(Request::new(Method::GET, url))
        });
        let answers = self.together(requests.collect::<Result<_>>()?).await?;
        let answers = answers.into_iter().map(|answer| match answer {
            Ok(answer)
                if answer.status.is_success()
                    || matches!(
                        answer.status,
                        StatusCode::GONE | StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND
                    ) =>
            {
                Ok(Some(answer))
            }
            Err(error @ CoreError::RateLimited { .. }) => Err(error),
            _ => Ok(None),
        });
        Ok(answers.collect())
    }

    /// The state after what [`Self::changes_together`] brought for a folder, if
    /// that is all of its changes and there are none.
    pub(crate) fn without_news(&self, answer: &Answer, folder_id: &str) -> Option<String> {
        let none = answer.body["value"].as_array().is_some_and(Vec::is_empty);
        if !answer.status.is_success() || !none || !answer.is_whole() {
            return None;
        }
        let state = answer.body["@odata.deltaLink"].as_str()?;
        self.delta_url(state, Some(folder_id)).ok()?;
        Some(state.to_owned())
    }

    /// The page in what [`Self::changes_together`] brought for a folder.
    pub(crate) async fn messages_in(
        &self,
        answer: Answer,
        folder_id: &str,
        previous: &str,
    ) -> Result<Delta<MessagePage>> {
        let page = if answer.status.is_success() {
            let page = serde_json::from_value(answer.body);
            Delta::Page(page.map_err(|_| invalid("mail response"))?)
        } else {
            no_page(answer.status, true, &answer.body)?
        };
        self.message_page(page, folder_id, Some(previous)).await
    }

    /// A page of a folder's changes, or of its listing. A `large` one has four
    /// times as many messages.
    pub(crate) async fn messages(
        &self,
        folder_id: &str,
        previous: Option<&str>,
        large: bool,
    ) -> Result<Delta<MessagePage>> {
        let mut url = self.endpoint(&["mailFolders", folder_id, "messages", "delta"])?;
        // A date filter on a message delta silently caps a folder at 5,000
        // messages. Apply the account's history cutoff in the worker.
        url.query_pairs_mut()
            .append_pair("$select", MESSAGE_FIELDS)
            .append_pair("$orderby", "receivedDateTime desc");
        let prefer = if large { PREFER_LARGE } else { PREFER };
        let page = self.delta(url, Some(folder_id), previous, prefer).await?;
        self.message_page(page, folder_id, previous).await
    }

    async fn message_page(
        &self,
        page: Delta<Page>,
        folder_id: &str,
        previous: Option<&str>,
    ) -> Result<Delta<MessagePage>> {
        let result = match page {
            Delta::Page(page) => page,
            Delta::Missing => return Ok(Delta::Missing),
            Delta::Expired => return Ok(Delta::Expired),
        };
        let (state, last) = result.cursor(self, Some(folder_id), previous)?;
        let mut changes = Vec::new();
        let mut items = HashMap::new();
        // The same ID can appear more than once in a delta round. Apply
        // its last occurrence on this page so replay cannot delete a row
        // just before recreating it with a different local ID.
        let mut seen = HashSet::new();
        let mut latest = Vec::new();
        for row in result.value.iter().rev() {
            let id = id_of(row)?;
            if seen.insert(id) {
                latest.push((id.to_owned(), row));
            }
        }
        latest.reverse();
        // A partial delta must not overwrite previously stored fields
        // with defaults. Read the current resource when necessary.
        let mut partial = Vec::new();
        for (id, row) in &latest {
            if row.get("@removed").is_some() {
                continue;
            }
            match message(row) {
                Ok(item) => {
                    items.insert(id.clone(), item);
                }
                Err(_) => partial.push(id.clone()),
            }
        }
        let read = self.read_each(partial).await?;
        items.extend(read.items);
        // New mail can come whole and then again with only what changed since.
        // Without a good answer the whole row does until the next question.
        for id in &read.left_out {
            let rows = result.value.iter().rev();
            let mut rows = rows.filter(|row| row["id"] == id.as_str());
            if let Some(item) = rows.find_map(|row| message(row).ok()) {
                items.insert(id.clone(), item);
            }
        }
        for (id, row) in latest {
            if row.get("@removed").is_some() || read.gone.contains(&id) {
                changes.push(ItemChange::Deleted { id });
            } else if let Some(item) = items.get(&id) {
                changes.push(ItemChange::Created {
                    kind: ItemKind::Message,
                    received_ms: item.received_ms,
                    id,
                });
            }
        }
        Ok(Delta::Page(MessagePage {
            page: ItemPage {
                state,
                last,
                changes,
            },
            items,
            left_out: read.left_out,
        }))
    }
}
