//! Reading a mailbox over Exchange Web Services: its folders, the changes in
//! each, the properties of its messages and their MIME content (#809).
//!
//! Each request names exactly the properties it reads, as Microsoft
//! recommends for synchronization ("Mailbox synchronization and EWS in
//! Exchange"): folder and item changes come with their ids alone, or with
//! the one property a sync needs, and GetFolder and GetItem then read the
//! rest, ten at a time.

use super::Client;
use super::soap::Problem;
use super::xml::{self, Element};
use crate::error::{CoreError, Result};
use crate::mime::ParsedHeaders;
use crate::models::{Address, Importance};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use std::collections::HashMap;
use std::time::Duration;

/// Items or folders one GetItem or GetFolder request reads, as Microsoft
/// recommends ("We recommend that you include 10 items per batch").
pub(crate) const BATCH: usize = 10;

/// The most changes one SyncFolderItems request returns, the largest
/// MaxChangesReturned takes.
const MAX_CHANGES: usize = 512;

/// The most a message's MIME content may take. Larger messages don't
/// download, as JMAP's don't.
pub(crate) const MAX_MESSAGE_BYTES: usize = 128 * 1024 * 1024;

/// The most an answer of each kind may take. Folder ids, changes and
/// properties are small; a page of 512 changes with their receipt times
/// takes about 200 KB, and ten messages' headers rarely 1 MB.
const FOLDER_IDS_LIMIT: usize = 256 * 1024;
const HIERARCHY_LIMIT: usize = 32 * 1024 * 1024;
const FOLDERS_LIMIT: usize = 1024 * 1024;
const ITEM_CHANGES_LIMIT: usize = 8 * 1024 * 1024;
const ITEMS_LIMIT: usize = 16 * 1024 * 1024;
/// Base64 takes four bytes for three, and the envelope a little more.
const MIME_LIMIT: usize = MAX_MESSAGE_BYTES / 3 * 4 + 1024 * 1024;

/// PidTagAttributeHidden, which hides a folder from the user ([MS-OXPROPS]
/// 2.611). Requests name it by its decimal tag, as Microsoft's example does;
/// answers give it in hexadecimal.
const HIDDEN_TAG: u32 = 0x10F4;
/// PidTagLocalCommitTimeMax and PidTagDeletedCountTotal of a folder.
const CHANGED_TAG: u32 = 0x670A;
const DELETED_TAG: u32 = 0x670B;

/// PidTagTransportMessageHeaders, the header block a message was delivered
/// with ([MS-OXPROPS] 2.1062). Mail that never went through transport, as
/// in Sent Items and Drafts, has none.
const TRANSPORT_HEADERS_TAG: u32 = 0x007D;

/// PidTagMessageFlags ([MS-OXPROPS] 2.784), and two of its bits
/// ([MS-OXCMSG] 2.2.1.6): mfSubmitted, a message waiting to be sent, and
/// mfNotifyRead, the sender asked for a read receipt that no client sent or
/// took back yet.
const MESSAGE_FLAGS_TAG: u32 = 0x0E07;
const SUBMITTED: u32 = 0x0004;
const NOTIFY_READ: u32 = 0x0100;

/// The outcome of one response message: what it read, or the problem the
/// server reported for it.
pub(crate) type Outcome<T> = std::result::Result<T, Problem>;

/// A page of changes to the folder tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HierarchyPage {
    pub(crate) state: String,
    /// Whether this page has the last change, so the tree is up to date.
    pub(crate) last: bool,
    pub(crate) changes: Vec<FolderChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FolderChange {
    /// A folder was created or changed. `mail` is false for calendars,
    /// contacts, tasks and search folders, which this sync leaves out.
    Changed {
        id: String,
        mail: bool,
    },
    Deleted {
        id: String,
    },
}

/// What tells whether something changed in a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FolderValues {
    total: i64,
    unread: i64,
    /// "The most recent time that a top level object within a folder was
    /// changed" ([MS-OXCFOLD] 2.2.2.2.1.14), as the server writes it.
    changed: String,
    /// "The total number of messages that have been deleted from a folder"
    /// ([MS-OXCFOLD] 2.2.2.2.1.15). A server can leave it out, as Stalwart
    /// does: a deletion lowers `total` too, unless something came in, which
    /// moves `changed`.
    deleted: Option<i64>,
}

/// A folder's place and kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FolderInfo {
    pub(crate) id: String,
    pub(crate) parent_id: Option<String>,
    pub(crate) name: String,
    /// Whether it holds mail: a Folder whose class is IPF.Note, one of its
    /// subclasses, or none, as the system folders that hold mail have.
    pub(crate) mail: bool,
    pub(crate) hidden: bool,
}

pub(crate) enum Delta<T> {
    Page(T),
    Expired,
    Missing,
}

/// Graph returns message properties inline. EWS fills them in with GetItem
/// only after the worker applies the account's history setting.
pub(crate) struct MessagePage {
    pub(crate) page: ItemPage,
    pub(crate) items: HashMap<String, Item>,
    /// Messages of the page that the server gave no good answer for. A change
    /// to one of them is there only if the page also has an earlier state of it.
    pub(crate) left_out: Vec<String>,
}

/// A page of changes to the items of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemPage {
    pub(crate) state: String,
    /// Whether this page has the last change, so the folder is up to date.
    pub(crate) last: bool,
    pub(crate) changes: Vec<ItemChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ItemChange {
    /// An item new to this sync, or one changed since, with when the
    /// mailbox received it.
    Created {
        id: String,
        kind: ItemKind,
        received_ms: Option<i64>,
    },
    Updated {
        id: String,
        kind: ItemKind,
        received_ms: Option<i64>,
    },
    Deleted {
        id: String,
    },
    /// The item was marked read or unread.
    ReadChanged {
        id: String,
        read: bool,
    },
}

/// What kind of item a change is about, by the element that holds it. Each
/// kind is asked only for the properties it has: GetItem turns down an
/// item asked for one it lacks (ErrorInvalidPropertyRequest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ItemKind {
    /// A message, a meeting request, response or cancellation, or any item
    /// Exchange returns as a message, such as a report.
    Message,
    /// A post, as in a folder of posts, which has no recipients.
    Post,
    /// An item of a class Exchange has no type for, with only the
    /// properties every item has.
    Item,
    /// A calendar item, contact, distribution list or task: not mail.
    Other,
}

impl ItemKind {
    fn of(element: &str) -> Self {
        match element {
            "Message"
            | "MeetingMessage"
            | "MeetingRequest"
            | "MeetingResponse"
            | "MeetingCancellation" => Self::Message,
            "PostItem" => Self::Post,
            "Item" => Self::Item,
            _ => Self::Other,
        }
    }
}

/// How a message is flagged for follow-up (Exchange 2013 and later).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlagStatus {
    NotFlagged,
    Flagged,
    Complete,
}

/// The properties of a message the sync reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) folder_id: Option<String>,
    pub(crate) item_class: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) received_ms: Option<i64>,
    pub(crate) sent_ms: Option<i64>,
    pub(crate) size: Option<i64>,
    pub(crate) has_attachments: bool,
    pub(crate) importance: Option<Importance>,
    pub(crate) is_draft: bool,
    /// The version the server gives a draft: its change key, over Exchange Web
    /// Services as in Microsoft Graph.
    pub(crate) graph_draft_key: Option<String>,
    pub(crate) is_read: bool,
    pub(crate) flag: Option<FlagStatus>,
    pub(crate) from: Option<Address>,
    pub(crate) to: Vec<Address>,
    pub(crate) cc: Vec<Address>,
    pub(crate) bcc: Vec<Address>,
    pub(crate) reply_to: Vec<Address>,
    pub(crate) message_id: Option<String>,
    pub(crate) in_reply_to: Option<String>,
    pub(crate) references: Option<String>,
    /// The header block the message was delivered with.
    pub(crate) transport_headers: Option<String>,
    /// Its PidTagMessageFlags, when the server gave them.
    pub(crate) message_flags: Option<u32>,
}

impl Item {
    pub(crate) fn flagged(&self) -> bool {
        self.flag == Some(FlagStatus::Flagged)
    }

    /// Whether the read receipt the sender asked for was answered: sent or
    /// taken back by a client, as Outlook does once it asked the user, or
    /// never asked for. Unknown when the server didn't say, as an answer
    /// waits then.
    pub(crate) fn receipt_answered(&self) -> bool {
        self.message_flags
            .is_some_and(|flags| flags & NOTIFY_READ == 0)
    }

    /// Whether it's a message on its way out, which waits in Drafts or the
    /// Outbox until the server files it in Sent Items.
    pub(crate) fn submitted(&self) -> bool {
        self.message_flags
            .is_some_and(|flags| flags & SUBMITTED != 0)
    }

    /// The message's headers: those it was delivered with, which carry
    /// what only headers tell, such as the sender's authentication and how
    /// to unsubscribe, with what they lack taken from its properties. Mail
    /// that wasn't delivered, as in Sent Items and Drafts, has only its
    /// properties.
    pub(crate) fn headers(&self) -> ParsedHeaders {
        let mut headers = self
            .transport_headers
            .as_deref()
            .and_then(delivered_headers)
            .unwrap_or_default();
        let from_properties = self.property_headers();
        if headers.message_id.is_none() {
            headers.message_id = from_properties.message_id;
            headers.references = from_properties.references;
            headers.reference_chain = from_properties.reference_chain;
        }
        if headers.subject.is_empty() {
            headers.subject = from_properties.subject;
        }
        if headers.from.is_none() {
            headers.from = from_properties.from;
        }
        if headers.to.is_empty() && headers.cc.is_empty() {
            headers.to = from_properties.to;
            headers.cc = from_properties.cc;
        }
        if headers.bcc.is_empty() {
            headers.bcc = from_properties.bcc;
        }
        if headers.reply_to.is_empty() {
            headers.reply_to = from_properties.reply_to;
        }
        if headers.date_ms.is_none() {
            headers.date_ms = from_properties.date_ms;
        }
        if let Some(importance) = self.importance {
            headers.importance = importance;
        }
        // Read receipts that came back, which Exchange files as reports.
        headers.disposition_report |= from_properties.disposition_report;
        headers.is_automated |= from_properties.is_automated;
        headers
    }

    /// Headers made of the message's properties.
    fn property_headers(&self) -> ParsedHeaders {
        // The message ids are read as a header block would have them, so
        // they're normalized as those of downloaded messages are.
        let mut block = String::new();
        for (name, value) in [
            ("Message-ID", &self.message_id),
            ("In-Reply-To", &self.in_reply_to),
            ("References", &self.references),
        ] {
            if let Some(value) = value {
                let value = value.replace(['\r', '\n'], " ");
                block.push_str(&format!("{name}: {value}\r\n"));
            }
        }
        block.push_str("\r\n");
        let ids = crate::mime::parse_header_block(block.as_bytes()).unwrap_or_default();
        let class = self.item_class.as_deref().unwrap_or_default();
        // REPORT.IPM.Note.IPNRN and IPNNRN are read and not-read receipts
        // ([MS-OXOMSG] 2.2.3.1); every REPORT class is a report.
        let report = starts_with_ignore_case(class, "REPORT.");
        let read_receipt = report
            && (class.to_ascii_uppercase().ends_with(".IPNRN")
                || class.to_ascii_uppercase().ends_with(".IPNNRN"));
        ParsedHeaders {
            message_id: ids.message_id,
            references: ids.references,
            reference_chain: ids.reference_chain,
            subject: self.subject.clone().unwrap_or_default(),
            from: self.from.clone(),
            to: self.to.clone(),
            cc: self.cc.clone(),
            bcc: self.bcc.clone(),
            reply_to: self.reply_to.clone(),
            date_ms: self.sent_ms.or(self.received_ms),
            is_automated: report
                || self
                    .from
                    .as_ref()
                    .is_some_and(|from| crate::mime::robot_sender(&from.email)),
            disposition_report: read_receipt,
            importance: self.importance.unwrap_or_default(),
            ..ParsedHeaders::default()
        }
    }
}

/// The headers of a transport header block, when it reads as one: it names
/// the message's id, as DavMail also checks before trusting it.
fn delivered_headers(block: &str) -> Option<ParsedHeaders> {
    // Some servers begin the block with a line that isn't a header.
    let block = match block.split_once('\n') {
        Some((first, rest)) if !first.contains(':') => rest,
        _ => block,
    };
    let mut block = block.trim_start().to_owned();
    if !block.ends_with("\n\n") && !block.ends_with("\r\n\r\n") {
        block.push_str("\r\n\r\n");
    }
    let headers = crate::mime::parse_header_block(block.as_bytes()).ok()?;
    headers.message_id.is_some().then_some(headers)
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

/// The well-known folders whose ids a sync reads first: the root of the
/// folders the user sees, and those with a purpose. Each was in Exchange
/// 2007's schema already, so none can make the request invalid.
pub(crate) const WELL_KNOWN: [&str; 6] = [
    "msgfolderroot",
    "inbox",
    "sentitems",
    "drafts",
    "deleteditems",
    "junkemail",
];

/// Sync Issues, which Outlook fills with its own reports: not mail, and
/// optional, so it's asked for on its own.
pub(crate) const SYNC_ISSUES: &str = "syncissues";

impl Client {
    /// The ids of the well-known folders `names`, as their DistinguishedFolderId
    /// values name them, in that order.
    pub(crate) async fn distinguished_folders(
        &self,
        names: &[&str],
    ) -> Result<Vec<Outcome<String>>> {
        let ids = names
            .iter()
            .map(|name| format!(r#"<t:DistinguishedFolderId Id="{}"/>"#, xml::escape(name)))
            .collect::<String>();
        let operation = format!(
            concat!(
                "<m:GetFolder>",
                "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>",
                "<m:FolderIds>{ids}</m:FolderIds>",
                "</m:GetFolder>",
            ),
            ids = ids
        );
        let answer = self.call(&operation, FOLDER_IDS_LIMIT).await?;
        let messages = self.response_messages(&answer, names.len())?;
        Ok(messages
            .iter()
            .map(|message| {
                outcome(message)?;
                folder_element(message)
                    .and_then(|folder| id_of(folder, "FolderId"))
                    .ok_or_else(|| Problem::malformed("a folder without an id"))
            })
            .collect())
    }

    /// The changes to the folders under the root of those the user sees
    /// since `state`, or all of them without one.
    pub(crate) async fn folder_changes(
        &self,
        state: Option<&str>,
    ) -> Result<Outcome<HierarchyPage>> {
        let operation = format!(
            concat!(
                "<m:SyncFolderHierarchy>",
                "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>",
                r#"<m:SyncFolderId><t:DistinguishedFolderId Id="msgfolderroot"/></m:SyncFolderId>"#,
                "{state}",
                "</m:SyncFolderHierarchy>",
            ),
            state = sync_state(state)
        );
        let answer = self.call(&operation, HIERARCHY_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(hierarchy_page(&messages[0]))
    }

    /// Where the folders `ids` are, what they're called, and whether they
    /// hold mail, in that order.
    pub(crate) async fn folders(&self, ids: &[String]) -> Result<Vec<Outcome<FolderInfo>>> {
        let operation = format!(
            concat!(
                "<m:GetFolder>",
                "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>",
                r#"<t:FieldURI FieldURI="folder:ParentFolderId"/>"#,
                r#"<t:FieldURI FieldURI="folder:DisplayName"/>"#,
                r#"<t:FieldURI FieldURI="folder:FolderClass"/>"#,
                r#"<t:ExtendedFieldURI PropertyTag="4340" PropertyType="Boolean"/>"#,
                "</t:AdditionalProperties></m:FolderShape>",
                "<m:FolderIds>{ids}</m:FolderIds>",
                "</m:GetFolder>",
            ),
            ids = folder_ids(ids)
        );
        let answer = self.call(&operation, FOLDERS_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages.iter().map(folder_info).collect())
    }

    /// How many unread messages each of the folders `ids` holds, in that
    /// order.
    pub(crate) async fn unread_counts(&self, ids: &[String]) -> Result<Vec<Outcome<i64>>> {
        let operation = format!(
            concat!(
                "<m:GetFolder>",
                "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>",
                r#"<t:FieldURI FieldURI="folder:UnreadCount"/>"#,
                "</t:AdditionalProperties></m:FolderShape>",
                "<m:FolderIds>{ids}</m:FolderIds>",
                "</m:GetFolder>",
            ),
            ids = folder_ids(ids)
        );
        let answer = self.call(&operation, FOLDERS_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages
            .iter()
            .map(|message| {
                outcome(message)?;
                folder_element(message)
                    .and_then(|folder| folder.text_of("UnreadCount"))
                    .and_then(|count| count.parse().ok())
                    .ok_or_else(|| Problem::malformed("no unread count"))
            })
            .collect())
    }

    /// What tells whether something changed in each of the folders `ids`, in
    /// that order. None for one without its counts or its time.
    pub(crate) async fn folder_values(
        &self,
        ids: &[String],
    ) -> Result<Vec<Outcome<Option<FolderValues>>>> {
        let operation = format!(
            concat!(
                "<m:GetFolder>",
                "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>",
                r#"<t:FieldURI FieldURI="folder:TotalCount"/>"#,
                r#"<t:FieldURI FieldURI="folder:UnreadCount"/>"#,
                r#"<t:ExtendedFieldURI PropertyTag="{changed}" PropertyType="SystemTime"/>"#,
                r#"<t:ExtendedFieldURI PropertyTag="{deleted}" PropertyType="Integer"/>"#,
                "</t:AdditionalProperties></m:FolderShape>",
                "<m:FolderIds>{ids}</m:FolderIds>",
                "</m:GetFolder>",
            ),
            changed = CHANGED_TAG,
            deleted = DELETED_TAG,
            ids = folder_ids(ids)
        );
        let answer = self.call(&operation, FOLDERS_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages
            .iter()
            .map(|message| {
                outcome(message)?;
                let folder =
                    folder_element(message).ok_or_else(|| Problem::malformed("no folder"))?;
                Ok(folder_values(folder))
            })
            .collect())
    }

    /// The changes to the items of the folder `folder_id` since `state`, or
    /// every item in it without one, newest first, each with when the
    /// mailbox received it.
    pub(crate) async fn item_changes(
        &self,
        folder_id: &str,
        state: Option<&str>,
    ) -> Result<Outcome<ItemPage>> {
        let operation = format!(
            concat!(
                "<m:SyncFolderItems>",
                "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>",
                r#"<t:FieldURI FieldURI="item:DateTimeReceived"/>"#,
                "</t:AdditionalProperties></m:ItemShape>",
                "<m:SyncFolderId>{folder}</m:SyncFolderId>",
                "{state}",
                "<m:MaxChangesReturned>{max}</m:MaxChangesReturned>",
                "<m:SyncScope>NormalItems</m:SyncScope>",
                "</m:SyncFolderItems>",
            ),
            folder = folder_ids(&[folder_id.to_owned()]),
            state = sync_state(state),
            max = MAX_CHANGES,
        );
        let answer = self.call(&operation, ITEM_CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(item_page(&messages[0]))
    }

    /// The properties of the items `ids`, all of kind `kind`, in that
    /// order.
    pub(crate) async fn items(&self, kind: ItemKind, ids: &[String]) -> Result<Vec<Outcome<Item>>> {
        let mut properties = String::from(concat!(
            r#"<t:FieldURI FieldURI="item:ParentFolderId"/>"#,
            r#"<t:FieldURI FieldURI="item:ItemClass"/>"#,
            r#"<t:FieldURI FieldURI="item:Subject"/>"#,
            r#"<t:FieldURI FieldURI="item:DateTimeReceived"/>"#,
            r#"<t:FieldURI FieldURI="item:DateTimeSent"/>"#,
            r#"<t:FieldURI FieldURI="item:Size"/>"#,
            r#"<t:FieldURI FieldURI="item:HasAttachments"/>"#,
            r#"<t:FieldURI FieldURI="item:Importance"/>"#,
            r#"<t:FieldURI FieldURI="item:IsDraft"/>"#,
            r#"<t:FieldURI FieldURI="item:InReplyTo"/>"#,
            r#"<t:FieldURI FieldURI="item:Flag"/>"#,
        ));
        if kind != ItemKind::Item {
            properties.push_str(concat!(
                r#"<t:FieldURI FieldURI="message:IsRead"/>"#,
                r#"<t:FieldURI FieldURI="message:From"/>"#,
                r#"<t:FieldURI FieldURI="message:InternetMessageId"/>"#,
                r#"<t:FieldURI FieldURI="message:References"/>"#,
            ));
        }
        // Posts have no recipients.
        if kind == ItemKind::Message {
            properties.push_str(concat!(
                r#"<t:FieldURI FieldURI="message:ToRecipients"/>"#,
                r#"<t:FieldURI FieldURI="message:CcRecipients"/>"#,
                r#"<t:FieldURI FieldURI="message:BccRecipients"/>"#,
                r#"<t:FieldURI FieldURI="message:ReplyTo"/>"#,
            ));
        }
        properties.push_str(concat!(
            r#"<t:ExtendedFieldURI PropertyTag="0x007D" PropertyType="String"/>"#,
            r#"<t:ExtendedFieldURI PropertyTag="0x0E07" PropertyType="Integer"/>"#,
        ));
        let operation = format!(
            concat!(
                "<m:GetItem>",
                "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape>",
                "<t:AdditionalProperties>{properties}</t:AdditionalProperties></m:ItemShape>",
                "<m:ItemIds>{ids}</m:ItemIds>",
                "</m:GetItem>",
            ),
            properties = properties,
            ids = item_ids(ids),
        );
        let answer = self.call(&operation, ITEMS_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages.iter().map(item).collect())
    }

    /// The MIME content of the item `id`, as Exchange writes it out.
    pub(crate) async fn mime(&self, id: &str) -> Result<Outcome<Vec<u8>>> {
        let operation = format!(
            concat!(
                "<m:GetItem>",
                "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape>",
                "<t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape>",
                "<m:ItemIds>{ids}</m:ItemIds>",
                "</m:GetItem>",
            ),
            ids = item_ids(&[id.to_owned()]),
        );
        let answer = self.call(&operation, MIME_LIMIT).await?;
        mime_content(&answer).ok_or_else(|| self.not_exchange())
    }

    /// The error for the app that `problem` stands for.
    pub(crate) fn error(&self, problem: Problem) -> CoreError {
        problem.into_error(&self.server.authority)
    }

    /// The response messages of an answer, which has one for each of the
    /// `expected` folders or items asked for.
    pub(super) fn response_messages(&self, answer: &str, expected: usize) -> Result<Vec<Element>> {
        let messages = xml::parse(answer)
            .and_then(|envelope| {
                let body = envelope.child("Body")?;
                let response = body.children.first()?;
                Some(response.child("ResponseMessages")?.children.clone())
            })
            .ok_or_else(|| self.not_exchange())?;
        if messages.len() != expected {
            return Err(CoreError::Exchange(format!(
                "{} answered {} of {expected} requests",
                self.server.authority,
                messages.len()
            )));
        }
        Ok(messages)
    }
}

/// `Ok` for a response message whose class is Success, or the problem it
/// reports. A Warning means the request wasn't run either.
pub(super) fn outcome(message: &Element) -> Outcome<()> {
    let details = message
        .child("MessageXml")
        .into_iter()
        .flat_map(|details| details.children.iter())
        .map(|value| {
            let name = match value.name.as_str() {
                "Value" => value.attribute("Name").unwrap_or_default(),
                // Servers that write a detail as an element of its own.
                other => other,
            };
            (name, value.text())
        });
    reported(
        message.attribute("ResponseClass"),
        message.text_of("ResponseCode"),
        message.text_of("MessageText"),
        details,
    )
}

/// What a response message of class `class` reports, with its code, its
/// words, and the details its MessageXml holds as (name, value).
fn reported<'a>(
    class: Option<&str>,
    code: Option<&str>,
    text: Option<&str>,
    details: impl Iterator<Item = (&'a str, &'a str)>,
) -> Outcome<()> {
    if class == Some("Success") {
        return Ok(());
    }
    let mut problem = Problem {
        code: Some(code.unwrap_or("ErrorUnknown").to_owned()),
        text: text.map(str::to_owned),
        ..Problem::default()
    };
    for (name, value) in details {
        if value.is_empty() {
            continue;
        }
        match name {
            "BackOffMilliseconds" => {
                problem.back_off = value.parse().ok().map(Duration::from_millis);
            }
            "InnerErrorResponseCode" => problem.inner_code = Some(value.to_owned()),
            "InnerErrorMessageText" => problem.inner_text = Some(value.to_owned()),
            _ => {}
        }
    }
    Err(problem)
}

/// The folder a GetFolder response message holds.
fn folder_element(message: &Element) -> Option<&Element> {
    message.child("Folders")?.children.first()
}

pub(super) fn id_of(element: &Element, name: &str) -> Option<String> {
    element
        .child(name)?
        .attribute("Id")
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn folder_values(folder: &Element) -> Option<FolderValues> {
    let count = |text: Option<&str>| text?.trim().parse::<i64>().ok();
    Some(FolderValues {
        total: count(folder.text_of("TotalCount"))?,
        unread: count(folder.text_of("UnreadCount"))?,
        changed: extended(folder, CHANGED_TAG)
            .map(str::trim)
            .filter(|time| !time.is_empty())?
            .to_owned(),
        deleted: count(extended(folder, DELETED_TAG)),
    })
}

fn folder_info(message: &Element) -> Outcome<FolderInfo> {
    outcome(message)?;
    let folder = folder_element(message).ok_or_else(|| Problem::malformed("no folder"))?;
    let id =
        id_of(folder, "FolderId").ok_or_else(|| Problem::malformed("a folder without an id"))?;
    let class = folder.text_of("FolderClass");
    let mail = folder.name == "Folder"
        && class.is_none_or(|class| {
            class.eq_ignore_ascii_case("IPF.Note") || starts_with_ignore_case(class, "IPF.Note.")
        });
    Ok(FolderInfo {
        parent_id: id_of(folder, "ParentFolderId"),
        name: folder.text_of("DisplayName").unwrap_or_default().to_owned(),
        mail,
        hidden: extended(folder, HIDDEN_TAG)
            .is_some_and(|value| value.eq_ignore_ascii_case("true")),
        id,
    })
}

/// The value of the extended property tagged `tag`, which answers give in
/// hexadecimal or decimal.
fn extended(element: &Element, tag: u32) -> Option<&str> {
    element
        .children_named("ExtendedProperty")
        .find_map(|property| {
            let uri = property.child("ExtendedFieldURI")?;
            let named = uri.attribute("PropertyTag").and_then(property_tag)?;
            (named == tag).then(|| property.child("Value").map(Element::text))?
        })
}

fn property_tag(text: &str) -> Option<u32> {
    let text = text.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

fn hierarchy_page(message: &Element) -> Outcome<HierarchyPage> {
    outcome(message)?;
    let state = message
        .text_of("SyncState")
        .ok_or_else(|| Problem::malformed("no sync state"))?
        .to_owned();
    let mut changes = Vec::new();
    for change in message
        .child("Changes")
        .into_iter()
        .flat_map(|c| c.children.iter())
    {
        match change.name.as_str() {
            "Create" | "Update" => {
                let Some(folder) = change.children.first() else {
                    continue;
                };
                if let Some(id) = id_of(folder, "FolderId") {
                    changes.push(FolderChange::Changed {
                        id,
                        mail: folder.name == "Folder",
                    });
                }
            }
            "Delete" => {
                if let Some(id) = id_of(change, "FolderId") {
                    changes.push(FolderChange::Deleted { id });
                }
            }
            _ => {}
        }
    }
    Ok(HierarchyPage {
        state,
        // Folders come in one page; one that says otherwise is asked again.
        last: message
            .text_of("IncludesLastFolderInRange")
            .is_none_or(|last| last == "true"),
        changes,
    })
}

fn item_page(message: &Element) -> Outcome<ItemPage> {
    outcome(message)?;
    let state = message
        .text_of("SyncState")
        .ok_or_else(|| Problem::malformed("no sync state"))?
        .to_owned();
    let mut changes = Vec::new();
    for change in message
        .child("Changes")
        .into_iter()
        .flat_map(|c| c.children.iter())
    {
        match change.name.as_str() {
            name @ ("Create" | "Update") => {
                let Some(item) = change.children.first() else {
                    continue;
                };
                let Some(id) = id_of(item, "ItemId") else {
                    continue;
                };
                let kind = ItemKind::of(&item.name);
                let received_ms = item.text_of("DateTimeReceived").and_then(date_ms);
                changes.push(if name == "Create" {
                    ItemChange::Created {
                        id,
                        kind,
                        received_ms,
                    }
                } else {
                    ItemChange::Updated {
                        id,
                        kind,
                        received_ms,
                    }
                });
            }
            "Delete" => {
                if let Some(id) = id_of(change, "ItemId") {
                    changes.push(ItemChange::Deleted { id });
                }
            }
            "ReadFlagChange" => {
                if let Some(id) = id_of(change, "ItemId") {
                    changes.push(ItemChange::ReadChanged {
                        id,
                        read: change.text_of("IsRead") == Some("true"),
                    });
                }
            }
            _ => {}
        }
    }
    Ok(ItemPage {
        state,
        // A page that doesn't say is taken as the last, as the change loop
        // would otherwise ask without end.
        last: message
            .text_of("IncludesLastItemInRange")
            .is_none_or(|last| last == "true"),
        changes,
    })
}

fn item(message: &Element) -> Outcome<Item> {
    outcome(message)?;
    let item = message
        .child("Items")
        .and_then(|items| items.children.first())
        .ok_or_else(|| Problem::malformed("no item"))?;
    let id = id_of(item, "ItemId").ok_or_else(|| Problem::malformed("an item without an id"))?;
    let flag = |text: &str| text == "true";
    let is_draft = item.text_of("IsDraft").is_some_and(flag);
    let version = item
        .child("ItemId")
        .and_then(|id| id.attribute("ChangeKey"));
    Ok(Item {
        folder_id: id_of(item, "ParentFolderId"),
        item_class: item.text_of("ItemClass").map(str::to_owned),
        subject: item.text_of("Subject").map(str::to_owned),
        received_ms: item.text_of("DateTimeReceived").and_then(date_ms),
        sent_ms: item.text_of("DateTimeSent").and_then(date_ms),
        size: item.text_of("Size").and_then(|size| size.parse().ok()),
        has_attachments: item.text_of("HasAttachments").is_some_and(flag),
        importance: item.text_of("Importance").and_then(|value| match value {
            "Low" => Some(Importance::Low),
            "Normal" => Some(Importance::Normal),
            "High" => Some(Importance::High),
            _ => None,
        }),
        is_draft,
        graph_draft_key: version.filter(|_| is_draft).map(str::to_owned),
        is_read: item.text_of("IsRead").is_some_and(flag),
        flag: item
            .grandchild("Flag", "FlagStatus")
            .and_then(|status| match status.text() {
                "NotFlagged" => Some(FlagStatus::NotFlagged),
                "Flagged" => Some(FlagStatus::Flagged),
                "Complete" => Some(FlagStatus::Complete),
                _ => None,
            }),
        from: item
            .child("From")
            .and_then(|from| from.child("Mailbox"))
            .and_then(mailbox),
        to: mailboxes(item, "ToRecipients"),
        cc: mailboxes(item, "CcRecipients"),
        bcc: mailboxes(item, "BccRecipients"),
        reply_to: mailboxes(item, "ReplyTo"),
        message_id: item.text_of("InternetMessageId").map(str::to_owned),
        in_reply_to: item.text_of("InReplyTo").map(str::to_owned),
        references: item.text_of("References").map(str::to_owned),
        transport_headers: extended(item, TRANSPORT_HEADERS_TAG)
            .filter(|headers| !headers.is_empty())
            .map(str::to_owned),
        // A PT_LONG, which EWS writes signed.
        message_flags: extended(item, MESSAGE_FLAGS_TAG)
            .and_then(|flags| flags.parse::<i32>().ok())
            .map(|flags| flags as u32),
        id,
    })
}

/// An address of a Mailbox element. Those without an internet address,
/// such as an Exchange address of someone who left, are left out, as the
/// MIME parser leaves out addresses without one.
pub(super) fn mailbox(mailbox: &Element) -> Option<Address> {
    let email = mailbox.text_of("EmailAddress")?;
    let routing = mailbox.text_of("RoutingType").unwrap_or("SMTP");
    if !routing.eq_ignore_ascii_case("SMTP") || !email.contains('@') {
        return None;
    }
    Some(Address {
        name: mailbox.text_of("Name").and_then(crate::mime::display_name),
        email: email.to_owned(),
    })
}

fn mailboxes(item: &Element, name: &str) -> Vec<Address> {
    item.child(name)
        .into_iter()
        .flat_map(|list| list.children_named("Mailbox"))
        .filter_map(mailbox)
        .collect()
}

/// A time as EWS writes it (xs:dateTime), in milliseconds since 1970. One
/// without a zone is in UTC.
pub(crate) fn date_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(time.timestamp_millis());
    }
    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|time| time.and_utc().timestamp_millis())
}

pub(super) fn sync_state(state: Option<&str>) -> String {
    state
        .map(|state| format!("<m:SyncState>{}</m:SyncState>", xml::escape(state)))
        .unwrap_or_default()
}

pub(super) fn folder_ids(ids: &[String]) -> String {
    ids.iter()
        .map(|id| format!(r#"<t:FolderId Id="{}"/>"#, xml::escape(id)))
        .collect()
}

pub(super) fn item_ids(ids: &[String]) -> String {
    ids.iter()
        .map(|id| format!(r#"<t:ItemId Id="{}"/>"#, xml::escape(id)))
        .collect()
}

/// The MIME content of a GetItem answer for one item, or the problem the
/// server reported for it. `None` when the answer isn't one.
///
/// The content is decoded as the answer is read, rather than read into a
/// tree first, so a large message takes its answer and itself in memory
/// and no more.
fn mime_content(answer: &str) -> Option<Outcome<Vec<u8>>> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let mut reader = Reader::from_str(answer);
    let mut depth = 0usize;
    // The response message's class and what it says.
    let mut class: Option<String> = None;
    let mut code: Option<String> = None;
    let mut words: Option<String> = None;
    let mut details: Vec<(String, String)> = Vec::new();
    // The element whose text is being read, the Name of a detail, and the
    // text.
    let mut reading: Option<String> = None;
    let mut value_name: Option<String> = None;
    let mut text = String::new();
    let mut mime: Option<Vec<u8>> = None;
    let mut decoder: Option<Base64Decoder> = None;
    loop {
        match reader.read_event().ok()? {
            Event::Start(start) => {
                depth += 1;
                if depth > xml::MAX_DEPTH || decoder.is_some() {
                    return None;
                }
                let name = start.local_name().into_inner().to_owned();
                let attribute = |wanted: &str| {
                    start
                        .attributes()
                        .flatten()
                        .find(|attribute| attribute.key.local_name().into_inner() == wanted)
                        .and_then(|attribute| {
                            attribute
                                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                                .ok()
                                .map(|value| value.into_owned())
                        })
                };
                if name.ends_with("ResponseMessage") && class.is_none() {
                    class = attribute("ResponseClass");
                }
                match name.as_str() {
                    "MimeContent" => decoder = Some(Base64Decoder::default()),
                    "ResponseCode" | "MessageText" => reading = Some(name),
                    "Value" => {
                        value_name = attribute("Name");
                        reading = Some(name);
                    }
                    _ => {}
                }
                text.clear();
            }
            Event::Text(content) => match decoder.as_mut() {
                Some(decoder) => decoder.push(&content)?,
                None if reading.is_some() => text.push_str(&content.xml10_content()),
                None => {}
            },
            // Base64 needs no references, so one inside it is malformed.
            Event::GeneralRef(_) | Event::CData(_) if decoder.is_some() => return None,
            Event::GeneralRef(reference) if reading.is_some() => {
                match reference.resolve_char_ref().ok()? {
                    Some(character) => text.push(character),
                    None => {
                        text.push_str(quick_xml::escape::resolve_predefined_entity(&reference)?)
                    }
                }
            }
            Event::End(_) => {
                depth = depth.checked_sub(1)?;
                if let Some(decoder) = decoder.take() {
                    mime = Some(decoder.finish()?);
                } else if let Some(name) = reading.take() {
                    let value = text.trim().to_owned();
                    match name.as_str() {
                        "ResponseCode" => code = Some(value),
                        "MessageText" => words = Some(value),
                        _ => details.push((value_name.take().unwrap_or_default(), value)),
                    }
                }
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let class = class?;
    let details = details
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()));
    Some(
        reported(Some(&class), code.as_deref(), words.as_deref(), details)
            .and_then(|()| mime.ok_or_else(|| Problem::malformed("no MIME content"))),
    )
}

/// Base64 decoded as it comes, skipping the white space it may be wrapped
/// with.
#[derive(Default)]
struct Base64Decoder {
    decoded: Vec<u8>,
    /// Characters waiting to make up a whole group of four.
    pending: Vec<u8>,
}

impl Base64Decoder {
    /// Decode the next part of the text. `None` when it isn't base64.
    fn push(&mut self, text: &str) -> Option<()> {
        // A chunk of whole groups at a time keeps the copy small.
        const CHUNK: usize = 64 * 1024;
        if self.decoded.capacity() == 0 {
            self.decoded.reserve(text.len() / 4 * 3);
        }
        for byte in text.bytes() {
            if byte.is_ascii_whitespace() {
                continue;
            }
            self.pending.push(byte);
            if self.pending.len() == CHUNK {
                BASE64.decode_vec(&self.pending, &mut self.decoded).ok()?;
                self.pending.clear();
            }
        }
        Some(())
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        if !self.pending.is_empty() {
            BASE64.decode_vec(&self.pending, &mut self.decoded).ok()?;
        }
        Some(self.decoded)
    }
}

#[cfg(test)]
#[path = "mail_tests.rs"]
mod tests;
