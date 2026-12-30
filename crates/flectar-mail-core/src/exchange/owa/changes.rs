//! Changes to a mailbox through Outlook on the web: marking messages read or
//! flagged, and moving them, which deleting starts with. They are made only
//! where the user allowed them for the account. As over Exchange Web Services,
//! no change sends the read receipt a sender asked for.

use super::{
    Client, ITEMS_LIMIT, date_ms, id_of, is_last, item_ids, outcome, property, read_only, shape,
    text, typed, unusable,
};
use crate::error::{CoreError, Result};
use crate::exchange::changes::{ItemRef, Marks};
use crate::exchange::mail::Outcome;
use crate::exchange::soap::Problem;
use serde_json::{Value, json};

/// Changes answer with ids alone.
const CHANGES_LIMIT: usize = 1024 * 1024;
/// Unread messages one request lists.
const UNREAD_PER_PAGE: usize = 200;
/// Pages of them that may all be newer than what is looked for.
const UNREAD_PAGES: usize = 50;

fn set(field: &str, message: Value) -> Value {
    typed(
        "SetItemField",
        json!({ "Path": property(field), "Item": typed("Message", message) }),
    )
}

fn updates(marks: Marks) -> Vec<Value> {
    let read = marks
        .read
        .map(|read| set("message:IsRead", json!({ "IsRead": read })));
    let flagged = marks.flagged.map(|flagged| {
        let status = if flagged { "Flagged" } else { "NotFlagged" };
        let flag = typed("FlagType", json!({ "FlagStatus": status }));
        set("item:Flag", json!({ "Flag": flag }))
    });
    read.into_iter().chain(flagged).collect()
}

/// What a change made of an item: its id and version from then on.
fn changed(message: &Value) -> Outcome<Option<ItemRef>> {
    outcome(message)?;
    let item = &message["Items"][0]["ItemId"];
    Ok(id_of(item).map(|id| ItemRef {
        id,
        change_key: text(&item["ChangeKey"]).map(str::to_owned),
    }))
}

impl Client {
    /// Why a change that was turned down can't be made. Asking again gets the
    /// same answer, unless the server is busy.
    pub(crate) fn refusal(problem: Problem) -> CoreError {
        match super::error(problem) {
            CoreError::Exchange(reason) => CoreError::ExchangeRefused(reason),
            other => other,
        }
    }

    fn may_change(&self) -> Result<()> {
        if self.changes {
            Ok(())
        } else {
            Err(read_only())
        }
    }

    /// Gives each of `items`, by its id, its marks, in that order.
    pub(crate) async fn mark_items(
        &self,
        items: &[(String, Marks)],
    ) -> Result<Vec<Outcome<Option<ItemRef>>>> {
        self.may_change()?;
        let changes: Vec<_> = items
            .iter()
            .map(|(id, marks)| {
                let id = typed("ItemId", json!({ "Id": id }));
                typed(
                    "ItemChange",
                    json!({ "ItemId": id, "Updates": updates(*marks) }),
                )
            })
            .collect();
        let body = json!({
            "ConflictResolution": "AlwaysOverwrite",
            "MessageDisposition": "SaveOnly",
            "SuppressReadReceipts": true,
            "ItemChanges": changes,
        });
        let messages = self
            .messages("UpdateItem", body, CHANGES_LIMIT, items.len())
            .await?;
        Ok(messages.iter().map(changed).collect())
    }

    /// Moves the items `ids` to the folder `folder_id`, in that order. They
    /// keep their ids.
    pub(crate) async fn move_items(
        &self,
        ids: &[String],
        folder_id: &str,
    ) -> Result<Vec<Outcome<Option<ItemRef>>>> {
        self.may_change()?;
        let folder = typed("FolderId", json!({ "Id": folder_id }));
        let body = json!({
            "ToFolderId": typed("TargetFolderId", json!({ "BaseFolderId": folder })),
            "ItemIds": item_ids(ids),
            "ReturnNewItemIds": true,
        });
        let messages = self
            .messages("MoveItem", body, CHANGES_LIMIT, ids.len())
            .await?;
        Ok(messages.iter().map(changed).collect())
    }

    /// Up to `limit` unread messages of the folder that the mailbox received
    /// before `before_ms`, by their ids. The service turns down conditions on
    /// dates, so the unread ones are listed, newest first.
    pub(crate) async fn unread_before(
        &self,
        folder_id: &str,
        before_ms: i64,
        limit: usize,
    ) -> Result<Outcome<Vec<String>>> {
        let mut found = Vec::new();
        for page in 0..UNREAD_PAGES {
            let sort = typed(
                "SortResults",
                json!({ "Order": "Descending", "Path": property("item:DateTimeReceived") }),
            );
            let body = json!({
                "ItemShape": shape("ItemResponseShape", vec![property("item:DateTimeReceived")]),
                "ParentFolderIds": [typed("FolderId", json!({ "Id": folder_id }))],
                "Traversal": "Shallow",
                "ViewFilter": "Unread",
                "Paging": typed("IndexedPageView", json!({
                    "BasePoint": "Beginning",
                    "Offset": page * UNREAD_PER_PAGE,
                    "MaxEntriesReturned": UNREAD_PER_PAGE,
                })),
                "SortOrder": [sort],
            });
            let messages = self.messages("FindItem", body, ITEMS_LIMIT, 1).await?;
            if let Err(problem) = outcome(&messages[0]) {
                return Ok(Err(problem));
            }
            let root = &messages[0]["RootFolder"];
            let items = root["Items"]
                .as_array()
                .ok_or_else(|| unusable("a list of messages"))?;
            let old = items
                .iter()
                .filter(|item| date_ms(&item["DateTimeReceived"]).is_some_and(|at| at < before_ms));
            found.extend(old.filter_map(|item| id_of(&item["ItemId"])));
            if found.len() >= limit || items.is_empty() || is_last(root) {
                break;
            }
        }
        found.truncate(limit);
        Ok(Ok(found))
    }
}
