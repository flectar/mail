//! Graph tracks each folder independently. Only send query options with
//! the first request. Save the complete, opaque continuation URL with the
//! page's changes. See https://learn.microsoft.com/graph/delta-query-messages

use super::{Mail, decode, invalid, refused, validated_graph_url};
use crate::db::repo::ews::TreeFolder;
use crate::error::{CoreError, Result};
use crate::exchange::mail::{Delta, FlagStatus, Item, ItemChange, ItemKind, ItemPage, MessagePage};
use crate::graph::resource_key;
use crate::models::{Address, Importance};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use url::Url;

const FOLDER_FIELDS: &str = "id,parentFolderId,displayName,isHidden";
const MESSAGE_FIELDS: &str = "id,changeKey,parentFolderId,receivedDateTime,sentDateTime,subject,from,sender,toRecipients,ccRecipients,bccRecipients,replyTo,internetMessageId,internetMessageHeaders,isRead,isDraft,hasAttachments,importance,flag";

pub(crate) struct FolderPage {
    pub state: String,
    pub last: bool,
    pub changes: Vec<(String, Option<TreeFolder>)>,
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

fn message(value: &Value) -> Result<Item> {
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

impl Mail {
    /// Validate both returned and persisted cursors against the collection
    /// being synced. Following a different folder's cursor during a full
    /// listing could make all the original folder's messages look deleted.
    fn delta_url(&self, link: &str, folder_id: Option<&str>) -> Result<Url> {
        let url = validated_graph_url(link)?;
        let bad = || invalid("mail delta URL");
        let path = url.path().strip_prefix("/v1.0/").ok_or_else(bad)?;
        let segments: Vec<_> = path.split('/').collect();
        let collection = match segments.as_slice() {
            [me, rest @ ..] if me.eq_ignore_ascii_case("me") && self.shared.is_none() => rest,
            _ => {
                let (user, rest) = resource_key(&segments, "users").ok_or_else(bad)?;
                // Graph can canonicalize a mailbox address to a directory ID.
                if user.is_empty()
                    || self.shared.as_ref().is_some_and(|address| {
                        user.contains('@') && !user.eq_ignore_ascii_case(address)
                    })
                {
                    return Err(bad());
                }
                rest
            }
        };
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
        if !matches!(resource, [name, delta] if name.eq_ignore_ascii_case(expected) && delta.eq_ignore_ascii_case("delta"))
        {
            return Err(bad());
        }
        Ok(url)
    }

    async fn delta(
        &self,
        initial: Url,
        folder_id: Option<&str>,
        previous: Option<&str>,
    ) -> Result<Delta<Page>> {
        let url = match previous {
            Some(link) => self.delta_url(link, folder_id)?,
            None => initial,
        };
        let response = self.response(Method::GET, url, None, None).await?;
        let status = response.status();
        if status.is_success() {
            return Ok(Delta::Page(decode(response).await?));
        }
        if previous.is_some() {
            if status == StatusCode::GONE {
                return Ok(Delta::Expired);
            }
            if matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
                && let Ok(error) = decode::<Value>(response).await
                && error["error"]["code"].as_str().is_some_and(|code| {
                    code.eq_ignore_ascii_case("SyncStateNotFound")
                        || code.eq_ignore_ascii_case("ErrorInvalidSyncStateData")
                })
            {
                return Ok(Delta::Expired);
            }
        }
        if status == StatusCode::NOT_FOUND {
            return Ok(Delta::Missing);
        }
        Err(refused(status))
    }

    pub(crate) async fn folder_id(&self, name: &str) -> Result<String> {
        let mut url = self.endpoint(&["mailFolders", name])?;
        url.query_pairs_mut().append_pair("$select", "id");
        Ok(id_of(&self.get(url).await?)?.to_owned())
    }

    pub(crate) async fn unread_count(&self, id: &str) -> Result<i64> {
        let mut url = self.endpoint(&["mailFolders", id])?;
        url.query_pairs_mut()
            .append_pair("$select", "unreadItemCount");
        let value: Value = self.get(url).await?;
        value["unreadItemCount"]
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| invalid("unread count"))
    }

    pub(crate) async fn folders(&self, previous: Option<&str>) -> Result<Delta<FolderPage>> {
        let mut url = self.endpoint(&["mailFolders", "delta"])?;
        url.query_pairs_mut().append_pair("$select", FOLDER_FIELDS);
        let page = match self.delta(url, None, previous).await? {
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

    pub(crate) async fn messages(
        &self,
        folder_id: &str,
        previous: Option<&str>,
    ) -> Result<Delta<MessagePage>> {
        let mut url = self.endpoint(&["mailFolders", folder_id, "messages", "delta"])?;
        // A date filter on a message delta silently caps a folder at 5,000
        // messages. Apply the account's history cutoff in the worker.
        url.query_pairs_mut()
            .append_pair("$select", MESSAGE_FIELDS)
            .append_pair("$orderby", "receivedDateTime desc");
        let result = match self.delta(url, Some(folder_id), previous).await? {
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
        for (id, row) in latest.into_iter().rev() {
            if row.get("@removed").is_some() {
                changes.push(ItemChange::Deleted { id });
                continue;
            }
            // A partial delta must not overwrite previously stored fields
            // with defaults. Read the current resource when necessary.
            let item = match message(row) {
                Ok(item) => item,
                Err(_) => match self.item(&id).await {
                    Ok(item) => item,
                    Err(CoreError::NotFound(_)) => {
                        changes.push(ItemChange::Deleted { id });
                        continue;
                    }
                    Err(CoreError::ExchangeRefused(reason)) => {
                        tracing::warn!(%reason, "Microsoft Graph: skipping unreadable delta message");
                        continue;
                    }
                    Err(error) => return Err(error),
                },
            };
            changes.push(ItemChange::Created {
                id: id.clone(),
                kind: ItemKind::Message,
                received_ms: item.received_ms,
            });
            items.insert(id, item);
        }
        Ok(Delta::Page(MessagePage {
            page: ItemPage {
                state,
                last,
                changes,
            },
            items,
        }))
    }

    /// Fetch the newest messages in `folder_id` without touching its delta
    /// cursor. Used to deliver newly arriving Inbox mail immediately while a
    /// long initial delta listing is still paginating older history.
    pub(crate) async fn recent_messages(&self, folder_id: &str, top: usize) -> Result<MessagePage> {
        let mut url = self.endpoint(&["mailFolders", folder_id, "messages"])?;
        url.query_pairs_mut()
            .append_pair("$select", MESSAGE_FIELDS)
            .append_pair("$orderby", "receivedDateTime desc")
            .append_pair("$top", &top.clamp(1, 100).to_string());
        let response: Value = self.get(url).await?;
        let rows = response["value"]
            .as_array()
            .ok_or_else(|| invalid("recent message list"))?;
        let mut changes = Vec::new();
        let mut items = HashMap::new();
        for row in rows {
            let Ok(item) = message(row) else {
                continue;
            };
            let id = item.id.clone();
            changes.push(ItemChange::Created {
                id: id.clone(),
                kind: ItemKind::Message,
                received_ms: item.received_ms,
            });
            items.insert(id, item);
        }
        Ok(MessagePage {
            page: ItemPage {
                state: String::new(),
                last: false,
                changes,
            },
            items,
        })
    }
}
