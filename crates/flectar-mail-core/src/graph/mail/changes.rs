//! Changes to the signed-in mailbox. Use folder-scoped requests for bulk
//! actions so an item moved elsewhere isn't deleted by its immutable ID.

use super::delta::{folder, id_of};
use super::{Mail, decode, invalid};
use crate::db::repo::ews::TreeFolder;
use crate::error::{CoreError, Result};
use crate::exchange::changes::ItemUpdate;
use reqwest::Method;
use serde_json::{Value, json};

enum FolderAction {
    MarkReadBefore(i64),
    EmptyTrash,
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

    pub(crate) async fn update(&self, id: &str, update: ItemUpdate) -> Result<()> {
        let body = match update {
            // The app handles receipts separately, with the user's consent.
            ItemUpdate::Read(true) => json!({"isReadReceiptRequested": false, "isRead": true}),
            ItemUpdate::Read(false) => json!({"isRead": false}),
            ItemUpdate::Flagged(flagged) => {
                json!({"flag": {"flagStatus": if flagged { "flagged" } else { "notFlagged" }}})
            }
        };
        self.request(Method::PATCH, self.endpoint(&["messages", id])?, Some(body))
            .await?;
        Ok(())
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

    pub(crate) async fn move_message(&self, id: &str, destination: &str) -> Result<String> {
        let response = self
            .request(
                Method::POST,
                self.endpoint(&["messages", id, "move"])?,
                Some(json!({"destinationId":destination})),
            )
            .await?;
        let moved: Value = decode(response).await?;
        Ok(id_of(&moved)?.to_owned())
    }

    pub(crate) async fn delete_message(&self, id: &str, draft: bool) -> Result<()> {
        // Only a draft in Drafts should be removed after a submission.
        // Another client might have sent it, keeping the same immutable ID.
        if draft {
            return self
                .delete(&["mailFolders", "drafts", "messages", id])
                .await;
        }
        let url = self.endpoint(&["messages", id, "permanentDelete"])?;
        match self.request(Method::POST, url, None).await {
            Ok(_) | Err(CoreError::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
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
            for id in &ids {
                let path = &["mailFolders", folder, "messages", id];
                if matches!(action, FolderAction::MarkReadBefore(_)) {
                    let body = json!({"isReadReceiptRequested":false,"isRead":true});
                    match self
                        .request(Method::PATCH, self.endpoint(path)?, Some(body))
                        .await
                    {
                        Ok(_) | Err(CoreError::NotFound(_)) => (),
                        Err(error) => return Err(error),
                    }
                } else {
                    self.delete(path).await?;
                }
            }
            previous = ids;
        }
    }
}
