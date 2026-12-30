//! Changing a mailbox over Exchange Web Services (#809): marking messages
//! read or flagged, moving and deleting them, emptying a folder, sending
//! messages and saving them in a folder, and making, renaming and deleting
//! folders.
//!
//! Every change that marks a message read asks the server not to send the
//! read receipt its sender asked for (SuppressReadReceipts, Exchange 2013
//! SP1 and later): Flectar Mail asks the user first, and sends its own.
//! Deleting unread mail suppresses the receipt that says it was deleted
//! unread too.

use super::mail::{Outcome, item_ids};
use super::soap::Problem;
use super::xml::{self, Element};
use super::{BeforeSend, Client};
use crate::error::{CoreError, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

/// The most an answer to a change takes. Changes answer with ids alone.
const CHANGES_LIMIT: usize = 1024 * 1024;

/// The most a page of FindItem takes: ids alone.
const FIND_LIMIT: usize = 4 * 1024 * 1024;

/// What Exchange answers for an update that needs the item's current
/// change key, which reading it again gives ("ResponseCodeType", EWS
/// reference): the codes older and newer servers use for a key left out,
/// and those for one that's stale.
const CHANGE_KEY_WANTED: [&str; 4] = [
    "ErrorChangeKeyRequired",
    "ErrorChangeKeyRequiredForWriteOperations",
    "ErrorStaleObject",
    "ErrorIrresolvableConflict",
];

/// PidTagMessageFlags ([MS-OXPROPS] 2.784), whose mfRead bit marks a
/// message read and whose mfUnsent bit makes it a draft ([MS-OXCMSG]
/// 2.2.1.6). A message saved through EWS is a draft unless it's set when
/// the message is made ("Import items by using EWS in Exchange").
const MESSAGE_FLAGS_TAG: &str = "0x0E07";
/// mfRead.
const READ_FLAG: u32 = 0x0001;

/// PidTagFlagStatus ([MS-OXPROPS] 2.699), a message's follow-up flag.
const FLAG_STATUS_TAG: &str = "0x1090";

/// PidTagMessageDeliveryTime ([MS-OXPROPS] 2.791), when the mailbox
/// received a message, which Outlook sorts mail by.
const DELIVERY_TIME_TAG: &str = "0x0E06";

/// What a server answers for a property it doesn't let a client set.
const PROPERTY_REFUSED: [&str; 3] = [
    "ErrorInvalidPropertySet",
    "ErrorInvalidExtendedProperty",
    "ErrorInvalidExtendedPropertyValue",
];

/// The message class of a read receipt ([MS-OXOMSG] 2.2.2.1), which
/// Exchange wants named for one sent from its MIME, or it answers
/// ErrorObjectTypeChanged.
const READ_RECEIPT_CLASS: &str = "REPORT.IPM.Note.IPNRN";

/// How the server deletes mail for good: into the mailbox's Recoverable
/// Items, where Outlook's Recover Deleted Items finds it for as long as the
/// server keeps them, as Outlook deletes for good.
const DELETE_TYPE: &str = "SoftDelete";

/// How the server deletes a folder: for good, as folders can't go to
/// Recoverable Items ("Deleting items by using EWS in Exchange").
const FOLDER_DELETE_TYPE: &str = "HardDelete";

/// A folder a request names: one of the account's, by its id, or a
/// well-known one, by its name, such as `sentitems`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FolderRef<'a> {
    Id(&'a str),
    Distinguished(&'a str),
}

impl FolderRef<'_> {
    fn xml(self) -> String {
        match self {
            Self::Id(id) => format!(r#"<t:FolderId Id="{}"/>"#, xml::escape(id)),
            Self::Distinguished(name) => {
                format!(r#"<t:DistinguishedFolderId Id="{}"/>"#, xml::escape(name))
            }
        }
    }
}

/// An item's id and, when known, its change key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ItemRef {
    pub(crate) id: String,
    pub(crate) change_key: Option<String>,
}

impl ItemRef {
    fn xml(&self) -> String {
        match &self.change_key {
            Some(key) => format!(
                r#"<t:ItemId Id="{}" ChangeKey="{}"/>"#,
                xml::escape(&self.id),
                xml::escape(key)
            ),
            None => format!(r#"<t:ItemId Id="{}"/>"#, xml::escape(&self.id)),
        }
    }
}

/// The most items that a request changes. The server gives each request a
/// minute at most.
pub(crate) const CHANGED_MOST: usize = 100;

/// The marks that a change gives a message. One left out stays as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Marks {
    pub(crate) read: Option<bool>,
    /// Flagged for follow-up, or not flagged.
    pub(crate) flagged: Option<bool>,
}

impl Marks {
    pub(crate) const READ: Self = Self {
        read: Some(true),
        flagged: None,
    };

    /// What UpdateItem changes for them.
    fn xml(self) -> String {
        let mut updates = String::new();
        if let Some(read) = self.read {
            updates += &format!(
                concat!(
                    r#"<t:SetItemField><t:FieldURI FieldURI="message:IsRead"/>"#,
                    "<t:Message><t:IsRead>{read}</t:IsRead></t:Message></t:SetItemField>",
                ),
                read = read
            );
        }
        // The flag's status is set as its property too, as other clients found
        // that the flag alone may not change it on the server: 2 is
        // followupFlagged, and a message that isn't flagged has none
        // ([MS-OXOFLAG] 2.2.1.1, 3.1.4.1.3).
        if let Some(flagged) = self.flagged {
            updates += &format!(
                concat!(
                    r#"<t:SetItemField><t:FieldURI FieldURI="item:Flag"/>"#,
                    "<t:Message><t:Flag><t:FlagStatus>{status}</t:FlagStatus></t:Flag></t:Message>",
                    "</t:SetItemField>",
                ),
                status = if flagged { "Flagged" } else { "NotFlagged" }
            );
            let property = format!(
                r#"<t:ExtendedFieldURI PropertyTag="{FLAG_STATUS_TAG}" PropertyType="Integer"/>"#
            );
            updates += &if flagged {
                format!(
                    concat!(
                        "<t:SetItemField>{property}<t:Message><t:ExtendedProperty>{property}",
                        "<t:Value>2</t:Value></t:ExtendedProperty></t:Message></t:SetItemField>",
                    ),
                    property = property
                )
            } else {
                format!("<t:DeleteItemField>{property}</t:DeleteItemField>")
            };
        }
        updates
    }
}

/// The most messages [`Client::with_message_id`] returns.
pub(crate) const SAME_ID_MOST: usize = 16;

impl Client {
    /// Gives each of `items`, by its id, its marks, in that order. An item
    /// whose update needs its change key gets it read and is updated again.
    /// Returns what the answer names each one by from then on.
    pub(crate) async fn mark_items(
        &self,
        items: &[(String, Marks)],
    ) -> Result<Vec<Outcome<Option<ItemRef>>>> {
        let keyed = |(id, marks): &(String, Marks), change_key| {
            let id = id.clone();
            (ItemRef { id, change_key }, *marks)
        };
        let first = items.iter().map(|item| keyed(item, None));
        let mut outcomes = self.update(&first.collect::<Vec<_>>()).await?;
        let keyless = outcomes
            .iter()
            .enumerate()
            .filter(|(_, outcome)| {
                matches!(outcome, Err(problem) if CHANGE_KEY_WANTED.contains(&problem.code()))
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if keyless.is_empty() {
            return Ok(outcomes);
        }
        let keyless_ids = keyless
            .iter()
            .map(|&index| items[index].0.clone())
            .collect::<Vec<_>>();
        let mut again = Vec::new();
        let mut again_at = Vec::new();
        for (&index, key) in keyless.iter().zip(self.change_keys(&keyless_ids).await?) {
            match key {
                Ok(change_key) => {
                    again.push(keyed(&items[index], Some(change_key)));
                    again_at.push(index);
                }
                Err(problem) => outcomes[index] = Err(problem),
            }
        }
        if again.is_empty() {
            return Ok(outcomes);
        }
        for (index, outcome) in again_at.into_iter().zip(self.update(&again).await?) {
            outcomes[index] = outcome;
        }
        Ok(outcomes)
    }

    async fn update(&self, items: &[(ItemRef, Marks)]) -> Result<Vec<Outcome<Option<ItemRef>>>> {
        let changes = items
            .iter()
            .map(|(item, marks)| {
                format!(
                    "<t:ItemChange>{id}<t:Updates>{updates}</t:Updates></t:ItemChange>",
                    id = item.xml(),
                    updates = marks.xml()
                )
            })
            .collect::<String>();
        // Without change keys, only AlwaysOverwrite applies an update
        // whatever changed since; AutoResolve needs them.
        let operation = format!(
            concat!(
                r#"<m:UpdateItem MessageDisposition="SaveOnly" ConflictResolution="AlwaysOverwrite" SuppressReadReceipts="true">"#,
                "<m:ItemChanges>{changes}</m:ItemChanges>",
                "</m:UpdateItem>",
            ),
            changes = changes
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, items.len())?;
        Ok(messages.iter().map(changed_item).collect())
    }

    /// The change keys of the items `ids`, in that order.
    async fn change_keys(&self, ids: &[String]) -> Result<Vec<Outcome<String>>> {
        let operation = format!(
            concat!(
                "<m:GetItem>",
                "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape>",
                "<m:ItemIds>{ids}</m:ItemIds>",
                "</m:GetItem>",
            ),
            ids = item_ids(ids)
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages
            .iter()
            .map(|message| {
                super::mail::outcome(message)?;
                first_item(message)
                    .and_then(|item| item.child("ItemId"))
                    .and_then(|id| id.attribute("ChangeKey"))
                    .map(str::to_owned)
                    .ok_or_else(|| Problem::malformed("an item without a change key"))
            })
            .collect())
    }

    /// Moves the items `ids` to `folder`, in that order, and returns the id
    /// and version each has there, as Exchange gives a moved item new ones. A
    /// server may leave one out, as for a move to another mailbox.
    pub(crate) async fn move_items(
        &self,
        ids: &[String],
        folder: FolderRef<'_>,
    ) -> Result<Vec<Outcome<Option<ItemRef>>>> {
        // ReturnNewItemIds came with Exchange 2010 SP1.
        let operation = format!(
            concat!(
                "<m:MoveItem>",
                "<m:ToFolderId>{folder}</m:ToFolderId>",
                "<m:ItemIds>{ids}</m:ItemIds>",
                "<m:ReturnNewItemIds>true</m:ReturnNewItemIds>",
                "</m:MoveItem>",
            ),
            folder = folder.xml(),
            ids = item_ids(ids)
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages.iter().map(changed_item).collect())
    }

    /// Deletes the items `ids` for good, in that order. Unread mail goes
    /// without the receipt that says it was deleted unread.
    pub(crate) async fn delete_items(&self, ids: &[String]) -> Result<Vec<Outcome<()>>> {
        let operation = format!(
            concat!(
                r#"<m:DeleteItem DeleteType="{how}" SuppressReadReceipts="true">"#,
                "<m:ItemIds>{ids}</m:ItemIds>",
                "</m:DeleteItem>",
            ),
            how = DELETE_TYPE,
            ids = item_ids(ids)
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, ids.len())?;
        Ok(messages.iter().map(super::mail::outcome).collect())
    }

    /// Deletes the items in `folder` for good, leaving the folders in it.
    pub(crate) async fn empty_folder(&self, folder: FolderRef<'_>) -> Result<Outcome<()>> {
        let operation = format!(
            concat!(
                r#"<m:EmptyFolder DeleteType="{how}" DeleteSubFolders="false">"#,
                "<m:FolderIds>{folder}</m:FolderIds>",
                "</m:EmptyFolder>",
            ),
            how = DELETE_TYPE,
            folder = folder.xml()
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(super::mail::outcome(&messages[0]))
    }

    /// Up to `limit` unread messages of `folder` the mailbox received
    /// before `before_ms`, by their ids.
    pub(crate) async fn unread_before(
        &self,
        folder: FolderRef<'_>,
        before_ms: i64,
        limit: usize,
    ) -> Result<Outcome<Vec<String>>> {
        let before = chrono::DateTime::from_timestamp_millis(before_ms)
            .unwrap_or_default()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let restriction = format!(
            concat!(
                "<t:And>",
                r#"<t:IsEqualTo><t:FieldURI FieldURI="message:IsRead"/>"#,
                r#"<t:FieldURIOrConstant><t:Constant Value="false"/></t:FieldURIOrConstant></t:IsEqualTo>"#,
                r#"<t:IsLessThan><t:FieldURI FieldURI="item:DateTimeReceived"/>"#,
                r#"<t:FieldURIOrConstant><t:Constant Value="{before}"/></t:FieldURIOrConstant></t:IsLessThan>"#,
                "</t:And>",
            ),
            before = before
        );
        self.find(folder, &restriction, limit).await
    }

    /// The messages in `folder` whose Message-ID is `message_id`, given
    /// without angle brackets, by their ids.
    pub(crate) async fn with_message_id(
        &self,
        folder: FolderRef<'_>,
        message_id: &str,
    ) -> Result<Outcome<Vec<String>>> {
        let restriction = format!(
            concat!(
                r#"<t:IsEqualTo><t:FieldURI FieldURI="message:InternetMessageId"/>"#,
                r#"<t:FieldURIOrConstant><t:Constant Value="&lt;{id}&gt;"/></t:FieldURIOrConstant></t:IsEqualTo>"#,
            ),
            id = xml::escape(message_id)
        );
        self.find(folder, &restriction, SAME_ID_MOST).await
    }

    /// The first `limit` items of `folder` that `restriction` keeps, by
    /// their ids.
    async fn find(
        &self,
        folder: FolderRef<'_>,
        restriction: &str,
        limit: usize,
    ) -> Result<Outcome<Vec<String>>> {
        let operation = format!(
            concat!(
                r#"<m:FindItem Traversal="Shallow">"#,
                "<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape>",
                r#"<m:IndexedPageItemView MaxEntriesReturned="{limit}" Offset="0" BasePoint="Beginning"/>"#,
                "<m:Restriction>{restriction}</m:Restriction>",
                "<m:ParentFolderIds>{folder}</m:ParentFolderIds>",
                "</m:FindItem>",
            ),
            limit = limit,
            restriction = restriction,
            folder = folder.xml()
        );
        let answer = self.call(&operation, FIND_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        let message = &messages[0];
        Ok(super::mail::outcome(message).and_then(|()| {
            let items = message
                .child("RootFolder")
                .and_then(|root| root.child("Items"))
                .ok_or_else(|| Problem::malformed("no items found"))?;
            Ok(items
                .children
                .iter()
                .filter_map(|item| super::mail::id_of(item, "ItemId"))
                .collect())
        }))
    }

    /// Sends the message `mime`, without its Bcc field, to the addresses
    /// in it and to `bcc`, and files it in Sent Items. `before` notes that
    /// it may go out from here on (see [`Client::call_once`]).
    pub(crate) async fn send_message(
        &self,
        mime: &[u8],
        bcc: &[String],
        before: BeforeSend<'_>,
    ) -> Result<Outcome<()>> {
        let bcc = if bcc.is_empty() {
            String::new()
        } else {
            format!(
                "<t:BccRecipients>{}</t:BccRecipients>",
                bcc.iter()
                    .map(|address| format!(
                        "<t:Mailbox><t:EmailAddress>{}</t:EmailAddress></t:Mailbox>",
                        xml::escape(address)
                    ))
                    .collect::<String>()
            )
        };
        let operation = format!(
            concat!(
                r#"<m:CreateItem MessageDisposition="SendAndSaveCopy">"#,
                r#"<m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId>"#,
                "<m:Items><t:Message><t:MimeContent>{mime}</t:MimeContent>{bcc}</t:Message></m:Items>",
                "</m:CreateItem>",
            ),
            mime = BASE64.encode(mime),
            bcc = bcc
        );
        let answer = self.call_once(&operation, CHANGES_LIMIT, before).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(super::mail::outcome(&messages[0]))
    }

    /// Sends the read receipt `mime`, without keeping a copy, as other mail
    /// clients do. `before` notes that it may go out from here on.
    pub(crate) async fn send_read_receipt(
        &self,
        mime: &[u8],
        before: BeforeSend<'_>,
    ) -> Result<Outcome<()>> {
        let operation = format!(
            concat!(
                r#"<m:CreateItem MessageDisposition="SendOnly">"#,
                "<m:Items><t:Message><t:MimeContent>{mime}</t:MimeContent>",
                "<t:ItemClass>{class}</t:ItemClass></t:Message></m:Items>",
                "</m:CreateItem>",
            ),
            mime = BASE64.encode(mime),
            class = READ_RECEIPT_CLASS
        );
        let answer = self.call_once(&operation, CHANGES_LIMIT, before).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(super::mail::outcome(&messages[0]))
    }

    /// Saves the message `mime` in `folder` as mail that came in or went
    /// out, not as a draft, read or not and flagged or not, and returns its
    /// id there. It keeps `received_ms` as when the mailbox received it,
    /// unless the server won't let it, which then gives it the time it's
    /// saved.
    pub(crate) async fn save_mime(
        &self,
        folder: FolderRef<'_>,
        mime: &[u8],
        saved: Saved,
    ) -> Result<Outcome<String>> {
        let outcome = self.save(folder, mime, saved).await?;
        match outcome {
            Err(problem)
                if saved.received_ms.is_some() && PROPERTY_REFUSED.contains(&problem.code()) =>
            {
                let saved = Saved {
                    received_ms: None,
                    ..saved
                };
                self.save(folder, mime, saved).await
            }
            outcome => Ok(outcome),
        }
    }

    async fn save(
        &self,
        folder: FolderRef<'_>,
        mime: &[u8],
        saved: Saved,
    ) -> Result<Outcome<String>> {
        let flags = if saved.read { READ_FLAG } else { 0 };
        let received = saved
            .received_ms
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|time| {
                format!(
                    concat!(
                        "<t:ExtendedProperty>",
                        r#"<t:ExtendedFieldURI PropertyTag="{tag}" PropertyType="SystemTime"/>"#,
                        "<t:Value>{time}</t:Value>",
                        "</t:ExtendedProperty>",
                    ),
                    tag = DELIVERY_TIME_TAG,
                    time = time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                )
            })
            .unwrap_or_default();
        let flag = if saved.flagged {
            "<t:Flag><t:FlagStatus>Flagged</t:FlagStatus></t:Flag>"
        } else {
            ""
        };
        // The schema's order: the message's MIME, its properties, its flag.
        let operation = format!(
            concat!(
                r#"<m:CreateItem MessageDisposition="SaveOnly">"#,
                "<m:SavedItemFolderId>{folder}</m:SavedItemFolderId>",
                "<m:Items><t:Message><t:MimeContent>{mime}</t:MimeContent>",
                "{received}<t:ExtendedProperty>",
                r#"<t:ExtendedFieldURI PropertyTag="{tag}" PropertyType="Integer"/>"#,
                "<t:Value>{flags}</t:Value>",
                "</t:ExtendedProperty>{flag}</t:Message></m:Items>",
                "</m:CreateItem>",
            ),
            folder = folder.xml(),
            mime = BASE64.encode(mime),
            received = received,
            tag = MESSAGE_FLAGS_TAG,
            flags = flags,
            flag = flag
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        let message = &messages[0];
        Ok(super::mail::outcome(message).and_then(|()| {
            first_item(message)
                .and_then(|item| super::mail::id_of(item, "ItemId"))
                .ok_or_else(|| Problem::malformed("a saved message without an id"))
        }))
    }

    /// Takes back the read receipt the sender of the message `id` asked
    /// for, so no client sends one later. A message that waits for none
    /// answers ErrorReadReceiptNotPending. The request names the message's
    /// current version and no disposition, as the EWS Managed API's
    /// `EmailMessage.SuppressReadReceipt` asks.
    pub(crate) async fn suppress_read_receipt(&self, id: &str) -> Result<Outcome<()>> {
        let key = match first(self.change_keys(&[id.to_owned()]).await?) {
            Ok(key) => key,
            Err(problem) => return Ok(Err(problem)),
        };
        let operation = format!(
            concat!(
                "<m:CreateItem>",
                "<m:Items><t:SuppressReadReceipt>",
                r#"<t:ReferenceItemId Id="{id}" ChangeKey="{key}"/>"#,
                "</t:SuppressReadReceipt></m:Items>",
                "</m:CreateItem>",
            ),
            id = xml::escape(id),
            key = xml::escape(&key)
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(super::mail::outcome(&messages[0]))
    }

    /// Makes a folder of mail named `name` in `parent`, and returns its id.
    pub(crate) async fn create_folder(
        &self,
        parent: FolderRef<'_>,
        name: &str,
    ) -> Result<Outcome<String>> {
        let operation = format!(
            concat!(
                "<m:CreateFolder>",
                "<m:ParentFolderId>{parent}</m:ParentFolderId>",
                "<m:Folders><t:Folder>",
                "<t:FolderClass>IPF.Note</t:FolderClass>",
                "<t:DisplayName>{name}</t:DisplayName>",
                "</t:Folder></m:Folders>",
                "</m:CreateFolder>",
            ),
            parent = parent.xml(),
            name = xml::escape(name)
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        let message = &messages[0];
        if let Err(problem) = super::mail::outcome(message) {
            return Ok(Err(problem));
        }
        // A successful CreateFolder without an id is an incomplete reply.
        // Only a failure reported by the server can be treated as a refusal.
        let id = message
            .child("Folders")
            .and_then(|folders| folders.children.first())
            .and_then(|folder| super::mail::id_of(folder, "FolderId"))
            .ok_or_else(|| self.error(Problem::malformed("a new folder without an id")))?;
        Ok(Ok(id))
    }

    /// Renames the folder `id` to `name`. UpdateFolder needs the folder's
    /// current change key, which is read first.
    pub(crate) async fn rename_folder(&self, id: &str, name: &str) -> Result<Outcome<()>> {
        let key = match self.folder_change_key(id).await? {
            Ok(key) => key,
            Err(problem) => return Ok(Err(problem)),
        };
        let operation = format!(
            concat!(
                "<m:UpdateFolder><m:FolderChanges><t:FolderChange>",
                r#"<t:FolderId Id="{id}" ChangeKey="{key}"/>"#,
                "<t:Updates><t:SetFolderField>",
                r#"<t:FieldURI FieldURI="folder:DisplayName"/>"#,
                "<t:Folder><t:DisplayName>{name}</t:DisplayName></t:Folder>",
                "</t:SetFolderField></t:Updates>",
                "</t:FolderChange></m:FolderChanges></m:UpdateFolder>",
            ),
            id = xml::escape(id),
            key = xml::escape(&key),
            name = xml::escape(name)
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(super::mail::outcome(&messages[0]))
    }

    async fn folder_change_key(&self, id: &str) -> Result<Outcome<String>> {
        let operation = format!(
            concat!(
                "<m:GetFolder>",
                "<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>",
                "<m:FolderIds>{folder}</m:FolderIds>",
                "</m:GetFolder>",
            ),
            folder = FolderRef::Id(id).xml()
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        let message = &messages[0];
        Ok(super::mail::outcome(message).and_then(|()| {
            message
                .child("Folders")
                .and_then(|folders| folders.children.first())
                .and_then(|folder| folder.child("FolderId"))
                .and_then(|id| id.attribute("ChangeKey"))
                .map(str::to_owned)
                .ok_or_else(|| Problem::malformed("a folder without a change key"))
        }))
    }

    /// Deletes the folder `id` for good, with the folders and mail in it.
    pub(crate) async fn delete_folder(&self, id: &str) -> Result<Outcome<()>> {
        let operation = format!(
            concat!(
                r#"<m:DeleteFolder DeleteType="{how}">"#,
                r#"<m:FolderIds><t:FolderId Id="{id}"/></m:FolderIds>"#,
                "</m:DeleteFolder>",
            ),
            how = FOLDER_DELETE_TYPE,
            id = xml::escape(id)
        );
        let answer = self.call(&operation, CHANGES_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        Ok(super::mail::outcome(&messages[0]))
    }

    /// What a change the server turned down with `problem` tells the app:
    /// to wait, as a busy server asks, to try again, for a failure that
    /// passes, or that asking again gets the same answer.
    pub(crate) fn refusal(&self, problem: Problem) -> CoreError {
        let passes = TRANSIENT.contains(&problem.code());
        match self.error(problem) {
            CoreError::Exchange(message) if passes => CoreError::Network(message),
            CoreError::Exchange(message) => CoreError::ExchangeRefused(message),
            other => other,
        }
    }

    /// What a send the server answered with `problem` tells the app. Only
    /// what surely turned the message down before it went is a failure;
    /// anything else may have come after the server took it.
    pub(crate) fn send_failure(&self, problem: Problem) -> CoreError {
        let code = problem.code();
        if SEND_REFUSED.contains(&code) || NOT_SENT.contains(&code) {
            return self.refusal(problem);
        }
        CoreError::SendUncertain(format!(
            "{} may have sent the message: {}",
            self.server.authority,
            self.error(problem)
        ))
    }
}

/// Problems that pass, as the server says: its mailbox database or the
/// mailbox itself out of reach for now, or its resources taken.
const TRANSIENT: [&str; 9] = [
    "ErrorMailboxStoreUnavailable",
    "ErrorMailboxMoveInProgress",
    "ErrorConnectionFailed",
    "ErrorInternalServerTransientError",
    "ErrorInternalServerError",
    "ErrorTimeoutExpired",
    "ErrorBatchProcessingStopped",
    "ErrorTooManyObjectsOpened",
    "ErrorInsufficientResources",
];

/// Problems that turn down a message before it goes, as the server's
/// response codes describe them ("ResponseCodeType", EWS reference): its
/// recipients, size, sender or content, the mailbox's quotas, or the
/// request itself.
const SEND_REFUSED: [&str; 20] = [
    "ErrorInvalidRecipients",
    "ErrorMessageSizeExceeded",
    "ErrorQuotaExceeded",
    "ErrorSubmissionQuotaExceeded",
    "ErrorSendAsDenied",
    "ErrorMimeContentConversionFailed",
    "ErrorMimeContentInvalid",
    "ErrorMimeContentInvalidBase64String",
    "ErrorUnsupportedMimeConversion",
    "ErrorInvalidRequest",
    "ErrorSchemaValidation",
    "ErrorInvalidPropertySet",
    "ErrorInvalidExtendedPropertyValue",
    "ErrorObjectTypeChanged",
    "ErrorAccessDenied",
    "ErrorCreateItemAccessDenied",
    "ErrorFolderNotFound",
    "ErrorNonExistentMailbox",
    "ErrorMessageDispositionRequired",
    "ErrorItemSave",
];

/// Problems that keep the server from taking a message for now: those that
/// pass but for an internal error, which may come after it took it, and
/// those of a busy server.
const NOT_SENT: [&str; 8] = [
    "ErrorMailboxStoreUnavailable",
    "ErrorMailboxMoveInProgress",
    "ErrorConnectionFailed",
    "ErrorTooManyObjectsOpened",
    "ErrorInsufficientResources",
    "ErrorServerBusy",
    "ErrorExceededConnectionCount",
    "ErrorBatchProcessingStopped",
];

/// What saving a message keeps of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Saved {
    pub(crate) read: bool,
    pub(crate) flagged: bool,
    pub(crate) received_ms: Option<i64>,
}

/// What the answer to a change names the item by, if it does.
fn changed_item(message: &Element) -> Outcome<Option<ItemRef>> {
    super::mail::outcome(message)?;
    let id = first_item(message).and_then(|item| item.child("ItemId"));
    Ok(id.and_then(|id| {
        Some(ItemRef {
            id: id.attribute("Id")?.to_owned(),
            change_key: id.attribute("ChangeKey").map(str::to_owned),
        })
    }))
}

/// The first item a response message holds.
fn first_item(message: &Element) -> Option<&Element> {
    message.child("Items")?.children.first()
}

/// The one outcome of a request about one thing.
fn first<T>(outcomes: Vec<Outcome<T>>) -> Outcome<T> {
    outcomes
        .into_iter()
        .next()
        .unwrap_or_else(|| Err(Problem::malformed("no response message")))
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
