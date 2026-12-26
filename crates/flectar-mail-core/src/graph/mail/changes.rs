//! Changes to the signed-in mailbox. Use folder-scoped requests for bulk
//! actions so an item moved elsewhere isn't deleted by its immutable ID.

use super::batch::{Answer, Request};
use super::delta::{folder, id_of};
use super::{BATCH_MOST, Mail, decode, invalid, refused};
use crate::db::repo::ews::TreeFolder;
use crate::error::{CoreError, Result};
use crate::exchange::changes::Marks;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

enum FolderAction {
    MarkReadBefore(i64),
    EmptyTrash,
}

/// The change that marks a message this way.
fn marked(marks: Marks) -> Value {
    let mut change = json!({});
    if let Some(read) = marks.read {
        change["isRead"] = json!(read);
        if read {
            // The app handles receipts separately, with the user's consent.
            change["isReadReceiptRequested"] = json!(false);
        }
    }
    if let Some(flagged) = marks.flagged {
        let status = if flagged { "flagged" } else { "notFlagged" };
        change["flag"] = json!({"flagStatus": status});
    }
    change
}

/// Same as [`marked`] without `isReadReceiptRequested`, used as a fallback
/// when consumer Outlook.com/Hotmail rejects updating that property on
/// received messages with HTTP 400.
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
        let response = self
            .request(Method::POST, url, Some(json!({"displayName":name})))
            .await?;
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
    pub(crate) async fn mark(&self, messages: &[(String, Marks)]) -> Result<Vec<Result<()>>> {
        let mut requests = Vec::with_capacity(messages.len());
        for (id, marks) in messages {
            let url = self.endpoint(&["messages", id])?;
            requests.push(Request::change(Method::PATCH, url, marked(*marks)));
        }
        let answers = self.together(requests).await?;
        let mut results: Vec<Result<()>> = Vec::with_capacity(answers.len());
        let mut retry_indices = Vec::new();
        let mut retry_requests = Vec::new();
        for (idx, (answer, (id, marks))) in answers.into_iter().zip(messages).enumerate() {
            match answer {
                Ok(ans) if ans.status == StatusCode::BAD_REQUEST && marks.read == Some(true) => {
                    let url = self.endpoint(&["messages", id])?;
                    retry_indices.push(idx);
                    retry_requests.push(Request::change(
                        Method::PATCH,
                        url,
                        marked_without_receipt(*marks),
                    ));
                    results.push(Err(refused(ans.status)));
                }
                Ok(ans) => results.push(ans.success().map(|_| ())),
                Err(err) => results.push(Err(err)),
            }
        }
        if !retry_requests.is_empty() {
            let retry_answers = self.together(retry_requests).await?;
            for (idx, answer) in retry_indices.into_iter().zip(retry_answers) {
                results[idx] = answer.and_then(|ans| ans.success().map(|_| ()));
            }
        }
        Ok(results)
    }

    pub(crate) async fn decline_receipt(&self, id: &str) -> Result<()> {
        self.request(
            Method::PATCH,
            self.endpoint(&["messages", id])?,
            Some(json!({"isReadReceiptRequested":false})),
        )
        .await?;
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

    /// Another client might have sent the draft, keeping its immutable ID.
    pub(crate) async fn delete_draft(&self, id: &str) -> Result<()> {
        self.delete(&["mailFolders", "drafts", "messages", id])
            .await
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
        let mut url = self.endpoint(&["mailFolders", folder, "messages"])?;
        url.query_pairs_mut()
            .append_pair("$select", "id")
            .append_pair("$top", "50");
        if let Some(filter) = filter {
            url.query_pairs_mut().append_pair("$filter", filter);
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

    pub(crate) async fn mark_folder_read(&self, folder: &str, before: i64) -> Result<()> {
        self.change_folder_messages(folder, FolderAction::MarkReadBefore(before))
            .await
    }

    pub(crate) async fn empty_trash(&self) -> Result<()> {
        self.change_folder_messages("deleteditems", FolderAction::EmptyTrash)
            .await
    }

    async fn change_folder_messages(&self, folder: &str, action: FolderAction) -> Result<()> {
        let filter = match action {
            FolderAction::EmptyTrash => None,
            FolderAction::MarkReadBefore(ms) => {
                let date = chrono::DateTime::from_timestamp_millis(ms)
                    .ok_or_else(|| invalid("mark-read date"))?
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                Some(format!("isRead eq false and receivedDateTime lt {date}"))
            }
        };
        let mut previous = Vec::new();
        loop {
            let ids = match self.first_ids(folder, filter.as_deref()).await {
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
                    let url = self.endpoint(&["mailFolders", folder, "messages", id])?;
                    requests.push(match action {
                        FolderAction::MarkReadBefore(_) => {
                            Request::change(Method::PATCH, url, marked(Marks::READ))
                        }
                        FolderAction::EmptyTrash => Request::new(Method::DELETE, url),
                    });
                }
                let mut retry_requests = Vec::new();
                for (id, answer) in part.iter().zip(self.together(requests).await?) {
                    let ans = answer?;
                    if matches!(action, FolderAction::MarkReadBefore(_))
                        && ans.status == StatusCode::BAD_REQUEST
                    {
                        let url = self.endpoint(&["messages", id])?;
                        retry_requests.push(Request::change(
                            Method::PATCH,
                            url,
                            marked_without_receipt(Marks::READ),
                        ));
                        continue;
                    }
                    match ans.success() {
                        Ok(_) | Err(CoreError::NotFound(_)) => (),
                        Err(error) => return Err(error),
                    }
                }
                if !retry_requests.is_empty() {
                    for answer in self.together(retry_requests).await? {
                        match answer?.success() {
                            Ok(_) | Err(CoreError::NotFound(_)) => (),
                            Err(error) => return Err(error),
                        }
                    }
                }
            }
            previous = ids;
        }
    }
}
