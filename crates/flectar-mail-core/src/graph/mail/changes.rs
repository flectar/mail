//! Changes to the signed-in mailbox. Use folder-scoped requests for bulk
//! actions so an item moved elsewhere isn't deleted by its immutable ID.
//!
//! Exchange can send the read receipt a sender asked for once a message is
//! marked read. The app asks the user first, so it takes the request back
//! with the mark. A personal account refuses that (#1739). There a message
//! that asks for a receipt isn't marked read, and the others are marked
//! without it.

use super::batch::{Answer, Request};
use super::delta::{folder, id_of};
use super::{BATCH_MOST, Mail, decode, invalid, refused};
use crate::db::repo::ews::TreeFolder;
use crate::error::{CoreError, Result};
use crate::exchange::changes::{ItemRef, Marks};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::sync::atomic::Ordering::Relaxed;
use url::Url;

/// What became of the marks of a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Marked {
    Done,
    /// It stays unread on the server, which could send a read receipt. Its
    /// other marks are made.
    LeftUnread,
}

/// The change that marks a message this way.
fn marked(marks: Marks) -> Value {
    let mut change = marked_without_receipt(marks);
    if marks.read == Some(true) {
        // The app handles receipts separately, with the user's consent.
        change["isReadReceiptRequested"] = json!(false);
    }
    change
}

/// Same as [`marked`], but it leaves the request for a receipt as it is.
fn marked_without_receipt(marks: Marks) -> Value {
    let mut change = json!({});
    if let Some(read) = marks.read {
        change["isRead"] = json!(read);
    }
    if let Some(flagged) = marks.flagged {
        let status = if flagged { "flagged" } else { "notFlagged" };
        change["flag"] = json!({"flagStatus": status});
    }
    change
}

fn done(answer: Answer) -> Result<Marked> {
    answer.success().map(|_| Marked::Done)
}

/// Whether marking the message `id` read could send a read receipt: it isn't
/// read yet, and asks for one, or Graph doesn't say (null).
fn asks_for_receipt(answer: Answer, id: &str) -> Result<bool> {
    let item = answer.success()?;
    if id_of(&item)? != id {
        return Err(invalid("message ID"));
    }
    match item.get("isReadReceiptRequested") {
        Some(Value::Bool(false)) => Ok(false),
        Some(Value::Bool(true) | Value::Null) => Ok(item["isRead"] != true),
        _ => Err(invalid("message property")),
    }
}

/// The folder the message `id` is in, or `None` once it's gone. Only an
/// explicit item-not-found response confirms that.
fn parent_of(answer: Answer, id: &str) -> Result<Option<String>> {
    let item = answer.body;
    match answer.status {
        StatusCode::OK => {
            if id_of(&item)? != id {
                return Err(invalid("message ID"));
            }
            let parent = item["parentFolderId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid("message folder"))?;
            Ok(Some(parent.to_owned()))
        }
        StatusCode::NOT_FOUND if item["error"]["code"] == "ErrorItemNotFound" => Ok(None),
        status => Err(refused(status)),
    }
}

impl Mail {
    pub(crate) async fn create_folder(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<TreeFolder> {
        let url = match parent {
            Some(id) => self.endpoint(&["mailFolders", id, "childFolders"])?,
            None => self.endpoint(&["mailFolders"])?,
        };
        let body = super::Payload::Json(json!({"displayName":name}));
        let response = self
            .response(Method::POST, url, Some(body), None)
            .await
            .map_err(|error| match error {
                // A timeout waiting for the POST response is ambiguous.
                // A failed connection has its own NotConnected error.
                CoreError::Offline => CoreError::Network("No reply to the folder request".into()),
                other => other,
            })?;
        let status = response.status();
        if matches!(status, StatusCode::CONFLICT | StatusCode::BAD_REQUEST) {
            // A conflict alone doesn't tell us that a folder exists.
            if let Ok(body) = decode::<Value>(response).await
                && body["error"]["code"] == "ErrorFolderExists"
            {
                return Err(crate::folder_exists());
            }
            return Err(CoreError::ExchangeRefused(format!(
                "Microsoft Graph refused the folder ({status})"
            )));
        }
        if !status.is_success() {
            return Err(refused(status));
        }
        folder(&decode(response).await?)
    }

    pub(crate) async fn rename_folder(&self, id: &str, name: &str) -> Result<()> {
        self.request(
            Method::PATCH,
            self.endpoint(&["mailFolders", id])?,
            Some(json!({"displayName":name})),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn delete_folder(&self, id: &str) -> Result<()> {
        self.delete(&["mailFolders", id]).await
    }

    async fn delete(&self, path: &[&str]) -> Result<()> {
        match self
            .request(Method::DELETE, self.endpoint(path)?, None)
            .await
        {
            Ok(_) | Err(CoreError::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Marks messages, at most [`BATCH_MOST`], each in its own way.
    pub(crate) async fn mark(&self, messages: &[(String, Marks)]) -> Result<Vec<Result<Marked>>> {
        self.mark_in(None, messages).await
    }

    /// Marks messages, at most [`BATCH_MOST`], only in `folder` if there is
    /// one.
    async fn mark_in(
        &self,
        folder: Option<&str>,
        messages: &[(String, Marks)],
    ) -> Result<Vec<Result<Marked>>> {
        let reads = |at: usize| messages[at].1.read == Some(true);
        let without = |at: usize| (at, marked_without_receipt(messages[at].1));
        let keeps_receipts = self.keeps_receipts.load(Relaxed);
        let (mut refused, at_once): (Vec<_>, Vec<_>) =
            (0..messages.len()).partition(|&at| keeps_receipts && reads(at));
        let mut results = Vec::from_iter(messages.iter().map(|_| Ok(Marked::Done)));

        let changes = at_once.into_iter().map(|at| (at, marked(messages[at].1)));
        for (at, answer) in self.change(folder, messages, changes.collect()).await? {
            match answer {
                Ok(answer) if answer.status == StatusCode::BAD_REQUEST && reads(at) => {
                    refused.push(at);
                }
                answer => results[at] = answer.and_then(done),
            }
        }
        if refused.is_empty() {
            return Ok(results);
        }

        let mut requests = Vec::with_capacity(refused.len());
        for &at in &refused {
            let mut url = self.message_url(folder, &messages[at].0)?;
            url.set_query(Some("$select=id,isRead,isReadReceiptRequested"));
            requests.push(Request::new(Method::GET, url));
        }
        let (mut asking, mut others) = (Vec::new(), Vec::new());
        for (at, answer) in refused.into_iter().zip(self.together(requests).await?) {
            match answer.and_then(|answer| asks_for_receipt(answer, &messages[at].0)) {
                Ok(true) => asking.push(at),
                Ok(false) => others.push(without(at)),
                Err(error) => results[at] = Err(error),
            }
        }
        for (at, answer) in self.change(folder, messages, others).await? {
            results[at] = answer.and_then(done);
            if results[at].is_ok() {
                // It was the request for a receipt that the server refused.
                self.keeps_receipts.store(true, Relaxed);
            }
        }

        // Marking one of these read could send its receipt, so the server is
        // asked to take back only that first.
        let mut last = Vec::new();
        let request = json!({"isReadReceiptRequested": false});
        let changes = asking.iter().map(|&at| (at, request.clone()));
        let answers = self.change(folder, messages, changes.collect()).await?;
        asking.clear();
        for (at, answer) in answers {
            match answer {
                Ok(answer) if answer.status == StatusCode::BAD_REQUEST => asking.push(at),
                answer => match answer.and_then(done) {
                    Ok(_) => last.push(without(at)),
                    Err(error) => results[at] = Err(error),
                },
            }
        }
        for &at in &asking {
            results[at] = Ok(Marked::LeftUnread);
            let rest = Marks {
                read: None,
                ..messages[at].1
            };
            if rest != Marks::default() {
                last.push((at, marked_without_receipt(rest)));
            }
        }
        for (at, answer) in self.change(folder, messages, last).await? {
            if let Err(error) = answer.and_then(done) {
                results[at] = Err(error);
            }
        }
        if !asking.is_empty() {
            tracing::info!(
                count = asking.len(),
                "Microsoft Graph: left mail unread on the server that asks for a read receipt"
            );
        }
        Ok(results)
    }

    fn message_url(&self, folder: Option<&str>, id: &str) -> Result<Url> {
        match folder {
            Some(folder) => self.endpoint(&["mailFolders", folder, "messages", id]),
            None => self.endpoint(&["messages", id]),
        }
    }

    /// Makes the `changes`, each to the message at its place in `messages`,
    /// and returns how each went.
    async fn change(
        &self,
        folder: Option<&str>,
        messages: &[(String, Marks)],
        changes: Vec<(usize, Value)>,
    ) -> Result<Vec<(usize, Result<Answer>)>> {
        let mut places = Vec::with_capacity(changes.len());
        let mut requests = Vec::with_capacity(changes.len());
        for (at, change) in changes {
            let url = self.message_url(folder, &messages[at].0)?;
            places.push(at);
            requests.push(Request::change(Method::PATCH, url, change));
        }
        let answers = self.together(requests).await?;
        Ok(places.into_iter().zip(answers).collect())
    }

    /// Takes back the receipt that the server would send. An account that
    /// refuses that keeps the request, and its message stays unread there
    /// (see [`Marked::LeftUnread`]).
    pub(crate) async fn decline_receipt(&self, id: &str) -> Result<()> {
        let url = self.endpoint(&["messages", id])?;
        let change = json!({"isReadReceiptRequested": false});
        let request = Request::change(Method::PATCH, url, change);
        for answer in self.together(vec![request]).await? {
            let answer = answer?;
            if answer.status != StatusCode::BAD_REQUEST {
                answer.success()?;
            }
        }
        Ok(())
    }

    /// Moves messages, at most [`BATCH_MOST`], and returns the ID each has
    /// from then on.
    pub(crate) async fn move_messages(
        &self,
        ids: &[String],
        destination: &str,
    ) -> Result<Vec<Result<String>>> {
        let mut requests = Vec::with_capacity(ids.len());
        for id in ids {
            let url = self.endpoint(&["messages", id, "move"])?;
            let change = json!({"destinationId": destination});
            requests.push(Request::change(Method::POST, url, change));
        }
        let answers = self.together(requests).await?;
        let moved = answers.into_iter().zip(ids).map(|(answer, id)| {
            let message = answer?.success()?;
            // An immutable ID stays the same, should the answer not have it.
            Ok(id_of(&message).unwrap_or(id).to_owned())
        });
        Ok(moved.collect())
    }

    /// Marks the draft `id`, and returns the version it has from then on. The
    /// user can want a receipt for it, so a request for one stays.
    pub(crate) async fn mark_draft(&self, id: &str, marks: Marks) -> Result<ItemRef> {
        let url = self.endpoint(&["messages", id])?;
        self.change_draft(Method::PATCH, url, marked_without_receipt(marks), id)
            .await
    }

    /// Moves the draft `id`, and returns the version it has from then on.
    pub(crate) async fn move_draft(&self, id: &str, destination: &str) -> Result<ItemRef> {
        let url = self.endpoint(&["messages", id, "move"])?;
        let change = json!({"destinationId": destination});
        self.change_draft(Method::POST, url, change, id).await
    }

    /// Unlike other changes, this asks for the whole message, as only that
    /// names the version.
    async fn change_draft(
        &self,
        method: Method,
        url: Url,
        change: Value,
        id: &str,
    ) -> Result<ItemRef> {
        let response = self.request(method, url, Some(change)).await?;
        // It is changed, even if the answer can't be read.
        let message: Value = decode(response).await.unwrap_or_default();
        Ok(ItemRef {
            id: id_of(&message).unwrap_or(id).to_owned(),
            change_key: message["changeKey"].as_str().map(str::to_owned),
        })
    }

    /// Another client might have sent the draft, keeping its immutable ID. So
    /// it goes only from `folder`.
    pub(crate) async fn delete_draft(&self, folder: &str, id: &str) -> Result<()> {
        self.delete(&["mailFolders", folder, "messages", id]).await
    }

    /// The folder each message is in. A mailbox-wide lookup distinguishes a
    /// move from a deletion.
    pub(crate) async fn message_parents(
        &self,
        ids: &[String],
    ) -> Result<Vec<Result<Option<String>>>> {
        let mut requests = Vec::with_capacity(ids.len());
        for id in ids {
            let mut url = self.endpoint(&["messages", id])?;
            url.set_query(Some("$select=id,parentFolderId"));
            requests.push(Request::new(Method::GET, url));
        }
        let answers = self.together(requests).await?;
        let parents = answers.into_iter().zip(ids);
        Ok(parents.map(|(answer, id)| parent_of(answer?, id)).collect())
    }

    /// Deletes messages, at most [`BATCH_MOST`], only in the queued source
    /// folder. Returns the new parent of each that another client moved, or
    /// `None` once it's gone.
    pub(crate) async fn delete_permanently(
        &self,
        folder: &str,
        ids: &[String],
    ) -> Result<Vec<Result<Option<String>>>> {
        let still_there =
            |parent: &Result<Option<String>>| matches!(parent, Ok(Some(id)) if id == folder);
        let mut parents = self.message_parents(ids).await?;
        let mut asked = Vec::new();
        let mut requests = Vec::new();
        for (at, id) in ids.iter().enumerate() {
            if still_there(&parents[at]) {
                // Scope the write too. A restore can race the lookup above.
                let path = ["mailFolders", folder, "messages", id, "permanentDelete"];
                requests.push(Request::new(Method::POST, self.endpoint(&path)?));
                asked.push(at);
            }
        }
        let mut missing = Vec::new();
        for (at, answer) in asked.into_iter().zip(self.together(requests).await?) {
            parents[at] = answer.and_then(|answer| match answer.status {
                StatusCode::NO_CONTENT => Ok(None),
                status => {
                    if status == StatusCode::NOT_FOUND {
                        missing.push(at);
                    }
                    Err(refused(status))
                }
            });
        }
        // A 404 here only says the message isn't in that folder, so check
        // again.
        let again = missing.iter().map(|at| ids[*at].clone());
        let found = self.message_parents(&again.collect::<Vec<_>>()).await?;
        for (at, parent) in missing.into_iter().zip(found) {
            if !still_there(&parent) {
                parents[at] = parent;
            }
        }
        Ok(parents)
    }

    /// The first page of a shrinking set. Never skip forward after a write:
    /// the change removes the affected IDs from the result.
    async fn first_ids(&self, folder: &str, filter: Option<&str>) -> Result<Vec<String>> {
        self.ids_from(folder, filter, 0).await
    }

    /// The page of such a set behind its first `skip` messages.
    async fn ids_from(
        &self,
        folder: &str,
        filter: Option<&str>,
        skip: usize,
    ) -> Result<Vec<String>> {
        let mut url = self.endpoint(&["mailFolders", folder, "messages"])?;
        url.query_pairs_mut()
            .append_pair("$select", "id")
            .append_pair("$top", "50");
        if let Some(filter) = filter {
            url.query_pairs_mut().append_pair("$filter", filter);
        }
        if skip > 0 {
            url.query_pairs_mut()
                .append_pair("$skip", &skip.to_string());
        }
        let response: Value = self.get(url).await?;
        let values = response["value"]
            .as_array()
            .ok_or_else(|| invalid("message list"))?;
        if values.is_empty() && response.get("@odata.nextLink").is_some() {
            return Err(invalid("empty message page"));
        }
        values
            .iter()
            .map(|value| id_of(value).map(str::to_owned))
            .collect()
    }

    pub(crate) async fn sent_ids(&self, rfc_id: &str) -> Result<Vec<String>> {
        let id = rfc_id.trim_matches(['<', '>']).replace('\'', "''");
        self.first_ids("sentitems", Some(&format!("internetMessageId eq '<{id}>'")))
            .await
    }

    /// Marks read what `folder` received before the time `before`. The IDs of
    /// what stays unread there (see [`Marked::LeftUnread`]) go into `left`,
    /// even if this breaks off.
    pub(crate) async fn mark_folder_read(
        &self,
        folder: &str,
        before: i64,
        left: &mut Vec<String>,
    ) -> Result<()> {
        let date = chrono::DateTime::from_timestamp_millis(before)
            .ok_or_else(|| invalid("mark-read date"))?
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let filter = format!("isRead eq false and receivedDateTime lt {date}");
        let mut previous = Vec::new();
        loop {
            // What was left unread comes again, and can fill whole pages.
            let mut skip = 0;
            let ids = loop {
                let mut ids = match self.ids_from(folder, Some(&filter), skip).await {
                    Err(CoreError::NotFound(_)) => return Ok(()),
                    result => result?,
                };
                if ids.is_empty() {
                    return Ok(());
                }
                skip += ids.len();
                ids.retain(|id| !left.contains(id));
                if !ids.is_empty() {
                    break ids;
                }
            };
            if ids == previous {
                return Err(invalid("repeated message list"));
            }
            previous.clear();
            let messages = Vec::from_iter(ids.into_iter().map(|id| (id, Marks::READ)));
            for part in messages.chunks(BATCH_MOST) {
                let results = self.mark_in(Some(folder), part).await?;
                let mut went = Ok(());
                for ((id, _), result) in part.iter().zip(results) {
                    match result {
                        Ok(Marked::LeftUnread) => left.push(id.clone()),
                        Ok(Marked::Done) | Err(CoreError::NotFound(_)) => previous.push(id.clone()),
                        Err(error) => went = went.and(Err(error)),
                    }
                }
                went?;
            }
        }
    }

    pub(crate) async fn empty_trash(&self) -> Result<()> {
        let folder = "deleteditems";
        let mut previous = Vec::new();
        loop {
            let ids = match self.first_ids(folder, None).await {
                Err(CoreError::NotFound(_)) => return Ok(()),
                result => result?,
            };
            if ids.is_empty() {
                return Ok(());
            }
            if ids == previous {
                return Err(invalid("repeated message list"));
            }
            for part in ids.chunks(BATCH_MOST) {
                let mut requests = Vec::with_capacity(part.len());
                for id in part {
                    let url = self.message_url(Some(folder), id)?;
                    requests.push(Request::new(Method::DELETE, url));
                }
                for answer in self.together(requests).await? {
                    match answer?.success() {
                        Ok(_) | Err(CoreError::NotFound(_)) => (),
                        Err(error) => return Err(error),
                    }
                }
            }
            previous = ids;
        }
    }
}
