//! Changes to a mailbox through Outlook on the web: marking messages read or
//! flagged, moving them, which deleting starts with, and sending. They are made
//! only where the user allowed them for the account. As over Exchange Web Services,
//! no change sends the read receipt a sender asked for.

use super::{
    Client, ITEMS_LIMIT, date_ms, id_of, is_last, item_ids, outcome, property, read_only, shape,
    text, typed, unusable,
};
use crate::error::{CoreError, Result};
use crate::exchange::BeforeSend;
use crate::exchange::changes::{ItemRef, Marks, NOT_SENT, SEND_REFUSED, TRANSIENT};
use crate::exchange::mail::Outcome;
use crate::exchange::soap::Problem;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use std::collections::HashSet;

/// The account may not send as the message's sender.
const SEND_AS_DENIED: &str = "ErrorSendAsDenied";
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

/// `raw` with a Bcc field that names those of `recipients` its other fields
/// leave out. Exchange keeps it from the others.
fn with_bcc(raw: &[u8], recipients: &HashSet<String>) -> Result<Vec<u8>> {
    let headers = crate::mime::parse_header_block(raw)?;
    let shown: HashSet<_> = headers
        .to
        .iter()
        .chain(&headers.cc)
        .map(|address| address.email.to_ascii_lowercase())
        .collect();
    let mut hidden: Vec<_> = recipients.difference(&shown).map(String::as_str).collect();
    hidden.sort_unstable();
    let odd =
        |address: &&str| address.contains(|c: char| c.is_whitespace() || ",;<>\"".contains(c));
    if hidden.iter().any(odd) {
        return Err(CoreError::NotSent(
            "One of the Bcc addresses can't be sent to, so nothing was sent.",
        ));
    }
    let mime = crate::mail_security::without_bcc_for_delivery(raw)?;
    let mut out = Vec::with_capacity(mime.len() + 64 * hidden.len());
    if !hidden.is_empty() {
        out.extend_from_slice(format!("Bcc: {}\r\n", hidden.join(",\r\n ")).as_bytes());
    }
    out.extend_from_slice(&mime);
    Ok(out)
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
        let passes = TRANSIENT.contains(&problem.code());
        match super::error(problem) {
            CoreError::Exchange(reason) if passes => CoreError::Network(reason),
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

    /// Sends the message `raw` to `recipients`, the addresses in it and those it
    /// leaves out, and returns the id of its copy in Sent Items, or what the
    /// server says when the account may not send as the message's sender.
    ///
    /// The service takes the recipients from the message. It's saved as a draft
    /// first, to see that it understood all of them, and the draft is sent and
    /// becomes the copy, keeping its id. `before` notes that the message may go
    /// out from here on. After that, only an answer that surely turned it down
    /// is a failure.
    pub(crate) async fn send(
        &self,
        raw: &[u8],
        recipients: &[String],
        before: BeforeSend<'_>,
    ) -> Result<std::result::Result<String, String>> {
        self.may_change()?;
        let wanted: HashSet<_> = recipients
            .iter()
            .map(|to| to.to_ascii_lowercase())
            .collect();
        let draft = self.create_draft(&with_bcc(raw, &wanted)?).await?;
        let (subject, understood) = match self.draft(&draft).await {
            Ok(saved) => saved,
            Err(error) => {
                self.discard_quietly(&draft).await;
                return Err(error);
            }
        };
        if understood != wanted.len() {
            tracing::warn!(
                wanted = wanted.len(),
                understood,
                "Outlook on the web took over another number of recipients"
            );
            self.discard_quietly(&draft).await;
            return Err(CoreError::NotSent(
                "Outlook on the web didn't take over every recipient, so nothing was sent.",
            ));
        }
        // There is no operation that sends. A draft goes out with an update,
        // for which its own subject does.
        let id = typed("ItemId", json!({ "Id": draft }));
        let updates = [set("item:Subject", json!({ "Subject": subject }))];
        let body = json!({
            "ConflictResolution": "AlwaysOverwrite",
            "MessageDisposition": "SendAndSaveCopy",
            "SendMeetingInvitations": "SendToNone",
            "SuppressReadReceipts": true,
            "ItemChanges": [typed("ItemChange", json!({ "ItemId": id, "Updates": updates }))],
        });
        before().await?;
        let uncertain = |error: CoreError| {
            CoreError::SendUncertain(format!(
                "Outlook on the web may have sent the message: {error}"
            ))
        };
        let answer = self.messages("UpdateItem", body, CHANGES_LIMIT, 1).await;
        let problem = match answer {
            Ok(messages) => match outcome(&messages[0]) {
                Ok(()) => return Ok(Ok(draft)),
                Err(problem) => problem,
            },
            // It didn't reach the server, or the server didn't let it in.
            Err(
                error @ (CoreError::NotConnected(_)
                | CoreError::NeedsReauth
                | CoreError::RateLimited { .. }),
            ) => {
                self.discard_quietly(&draft).await;
                return Err(error);
            }
            Err(error) => return Err(uncertain(error)),
        };
        if SEND_REFUSED.contains(&problem.code()) || NOT_SENT.contains(&problem.code()) {
            self.discard_quietly(&draft).await;
            if problem.code() == SEND_AS_DENIED {
                return Ok(Err(super::error(problem).to_string()));
            }
            return Err(Self::refusal(problem));
        }
        Err(uncertain(super::error(problem)))
    }

    async fn create_draft(&self, mime: &[u8]) -> Result<String> {
        let drafts = typed("DistinguishedFolderId", json!({ "Id": "drafts" }));
        let content = json!({ "CharacterSet": "UTF-8", "Value": BASE64.encode(mime) });
        let message = json!({ "MimeContent": typed("MimeContentType", content) });
        let body = json!({
            "MessageDisposition": "SaveOnly",
            "SavedItemFolderId": typed("TargetFolderId", json!({ "BaseFolderId": drafts })),
            "Items": [typed("Message", message)],
        });
        let messages = self.messages("CreateItem", body, CHANGES_LIMIT, 1).await?;
        outcome(&messages[0]).map_err(Self::refusal)?;
        id_of(&messages[0]["Items"][0]["ItemId"]).ok_or_else(|| unusable("the draft it saved"))
    }

    /// The subject of the draft `id`, and how many addresses it goes to.
    async fn draft(&self, id: &str) -> Result<(String, usize)> {
        let fields = [
            "item:Subject",
            "message:ToRecipients",
            "message:CcRecipients",
            "message:BccRecipients",
        ];
        let body = json!({
            "ItemShape": shape("ItemResponseShape", fields.into_iter().map(property).collect()),
            "ItemIds": item_ids(&[id.to_owned()]),
        });
        let messages = self.messages("GetItem", body, ITEMS_LIMIT, 1).await?;
        outcome(&messages[0]).map_err(Self::refusal)?;
        let item = &messages[0]["Items"][0];
        let lists = ["ToRecipients", "CcRecipients", "BccRecipients"];
        let recipients = lists
            .iter()
            .flat_map(|list| item[*list].as_array().into_iter().flatten());
        let addresses: HashSet<_> = recipients
            .filter_map(|to| text(&to["SmtpEmailAddress"]).or(text(&to["EmailAddress"])))
            .map(str::to_ascii_lowercase)
            .collect();
        let subject = text(&item["Subject"]).unwrap_or_default().to_owned();
        Ok((subject, addresses.len()))
    }

    /// Moves the draft `id` to Deleted Items.
    pub(crate) async fn discard_draft(&self, id: &str) -> Result<Outcome<()>> {
        self.may_change()?;
        let body = json!({
            "ItemIds": item_ids(&[id.to_owned()]),
            "DeleteType": "MoveToDeletedItems",
            "SendMeetingCancellations": "SendToNone",
            "SuppressReadReceipts": true,
        });
        let messages = self.messages("DeleteItem", body, CHANGES_LIMIT, 1).await?;
        Ok(outcome(&messages[0]))
    }

    /// For a draft of a message that wasn't sent. One that stays is only in
    /// the way.
    async fn discard_quietly(&self, id: &str) {
        if !matches!(self.discard_draft(id).await, Ok(Ok(()))) {
            tracing::warn!("a draft of an unsent message stays in Outlook on the web");
        }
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
