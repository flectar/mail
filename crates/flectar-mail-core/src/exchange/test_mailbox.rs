//! A mailbox for the fake Exchange server, which answers what the sync asks
//! (#809): the well-known folders' ids, the folder tree's changes, folders'
//! properties and unread counts, each folder's item changes in pages, and
//! items' properties and MIME content. Sync states name how far the log of
//! changes was read, so a test changes the mailbox and the next sync reads
//! those changes.

use super::test_server::{Answer, Reply};
use super::xml::{self, Element};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// When the mailbox received something `days` ago, as EWS writes it.
pub(crate) fn ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// A folder of the mailbox.
#[derive(Clone, Debug)]
pub(crate) struct Folder {
    pub(crate) id: String,
    pub(crate) parent: String,
    pub(crate) name: String,
    /// The element it comes as: `Folder`, or `CalendarFolder` and the like.
    pub(crate) element: &'static str,
    pub(crate) class: &'static str,
    pub(crate) hidden: bool,
}

/// An item of the mailbox.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub(crate) id: String,
    pub(crate) folder: String,
    /// The element it comes as: `Message`, `PostItem`, `Item` or another.
    pub(crate) element: &'static str,
    /// The element its changes come as, when not `element`.
    pub(crate) listed_as: Option<&'static str>,
    pub(crate) subject: String,
    pub(crate) from: String,
    /// When the mailbox received it, as EWS writes it.
    pub(crate) received: String,
    pub(crate) is_read: bool,
    pub(crate) is_draft: bool,
    pub(crate) flagged: bool,
    pub(crate) message_id: String,
    pub(crate) mime: String,
}

impl Item {
    /// A message from Ana, read or not, received `received`.
    pub(crate) fn message(id: &str, folder: &str, subject: &str, received: &str) -> Self {
        let message_id = format!("<{id}@example.test>");
        Self {
            id: id.into(),
            folder: folder.into(),
            element: "Message",
            listed_as: None,
            subject: subject.into(),
            from: "ana@example.test".into(),
            received: received.into(),
            is_read: false,
            is_draft: false,
            flagged: false,
            mime: format!(
                "From: Ana <ana@example.test>\r\nTo: me@example.test\r\nSubject: {subject}\r\n\
                 Message-ID: {message_id}\r\nDate: Mon, 7 Dec 2026 10:00:00 +0000\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\r\nAbout {subject}.\r\n"
            ),
            message_id,
        }
    }

    pub(crate) fn size(&self) -> usize {
        self.mime.len()
    }

    /// The element its changes come as.
    fn listed(&self) -> &'static str {
        self.listed_as.unwrap_or(self.element)
    }
}

#[derive(Clone, Debug)]
enum Change {
    Created(String),
    Updated(String),
    Deleted(String),
    Read(String, bool),
}

#[derive(Debug, Default)]
struct State {
    folders: Vec<Folder>,
    items: Vec<Item>,
    /// The ids of the well-known folders, by name.
    distinguished: HashMap<String, String>,
    folder_log: Vec<Change>,
    item_logs: HashMap<String, Vec<Change>>,
    /// Sync states from before the last [`Mailbox::forget_states`] are
    /// turned down.
    epoch: u32,
    /// The most changes a page of item changes holds.
    page: usize,
    /// Each request's operation, as `SyncFolderItems`.
    operations: Vec<String>,
}

/// A mailbox the fake server answers from, shared with the test.
#[derive(Clone, Debug)]
pub(crate) struct Mailbox(Arc<Mutex<State>>);

/// The root of the folders the user sees.
pub(crate) const ROOT: &str = "root";

impl Mailbox {
    /// A mailbox with the root, the Inbox, Sent Items, Drafts, Deleted
    /// Items and Junk Email, as Exchange makes them, and a calendar.
    pub(crate) fn new() -> Self {
        let mailbox = Self(Arc::new(Mutex::new(State {
            page: 512,
            ..State::default()
        })));
        for (name, id, display) in [
            ("inbox", "f-inbox", "Inbox"),
            ("sentitems", "f-sent", "Sent Items"),
            ("drafts", "f-drafts", "Drafts"),
            ("deleteditems", "f-deleted", "Deleted Items"),
            ("junkemail", "f-junk", "Junk Email"),
        ] {
            mailbox.add_folder(id, ROOT, display);
            mailbox.name(name, id);
        }
        mailbox.name("msgfolderroot", ROOT);
        mailbox.add_folder_as(
            "f-calendar",
            ROOT,
            "Calendar",
            "CalendarFolder",
            "IPF.Appointment",
        );
        mailbox
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// Gives the well-known folder `name` the id `id`.
    pub(crate) fn name(&self, name: &str, id: &str) {
        self.state().distinguished.insert(name.into(), id.into());
    }

    pub(crate) fn add_folder(&self, id: &str, parent: &str, name: &str) {
        self.add_folder_as(id, parent, name, "Folder", "IPF.Note");
    }

    pub(crate) fn add_folder_as(
        &self,
        id: &str,
        parent: &str,
        name: &str,
        element: &'static str,
        class: &'static str,
    ) {
        let mut state = self.state();
        state.folders.push(Folder {
            id: id.into(),
            parent: parent.into(),
            name: name.into(),
            element,
            class,
            hidden: false,
        });
        state.folder_log.push(Change::Created(id.into()));
    }

    /// Changes the folder `id` with `change`.
    pub(crate) fn change_folder(&self, id: &str, change: impl FnOnce(&mut Folder)) {
        let mut state = self.state();
        let folder = state
            .folders
            .iter_mut()
            .find(|folder| folder.id == id)
            .unwrap();
        change(folder);
        state.folder_log.push(Change::Updated(id.into()));
    }

    /// Deletes the folder `id`, with its items.
    pub(crate) fn delete_folder(&self, id: &str) {
        let mut state = self.state();
        state.folders.retain(|folder| folder.id != id);
        state.items.retain(|item| item.folder != id);
        state.item_logs.remove(id);
        state.folder_log.push(Change::Deleted(id.into()));
    }

    pub(crate) fn add_item(&self, item: Item) {
        let mut state = self.state();
        let (folder, id) = (item.folder.clone(), item.id.clone());
        state.items.push(item);
        state
            .item_logs
            .entry(folder)
            .or_default()
            .push(Change::Created(id));
    }

    /// Changes the item `id` with `change`, as an update.
    pub(crate) fn change_item(&self, id: &str, change: impl FnOnce(&mut Item)) {
        let mut state = self.state();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        change(item);
        let folder = item.folder.clone();
        state
            .item_logs
            .entry(folder)
            .or_default()
            .push(Change::Updated(id.into()));
    }

    /// Marks the item `id` read or unread.
    pub(crate) fn set_read(&self, id: &str, read: bool) {
        let mut state = self.state();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        item.is_read = read;
        let folder = item.folder.clone();
        state
            .item_logs
            .entry(folder)
            .or_default()
            .push(Change::Read(id.into(), read));
    }

    pub(crate) fn delete_item(&self, id: &str) {
        let mut state = self.state();
        let index = state.items.iter().position(|item| item.id == id).unwrap();
        let item = state.items.remove(index);
        state
            .item_logs
            .entry(item.folder)
            .or_default()
            .push(Change::Deleted(id.into()));
    }

    /// Moves the item `id` to `folder` keeping its id, which the folder it
    /// was in reads as an update.
    pub(crate) fn relocate_item(&self, id: &str, folder: &str) {
        let mut state = self.state();
        let item = state.items.iter_mut().find(|item| item.id == id).unwrap();
        let from = std::mem::replace(&mut item.folder, folder.into());
        state
            .item_logs
            .entry(from)
            .or_default()
            .push(Change::Updated(id.into()));
    }

    /// Moves the item `id` to `folder`, where it gets the id `new_id`, as
    /// Exchange gives a moved item a new id.
    pub(crate) fn move_item(&self, id: &str, folder: &str, new_id: &str) {
        let mut item = {
            let state = self.state();
            state
                .items
                .iter()
                .find(|item| item.id == id)
                .unwrap()
                .clone()
        };
        self.delete_item(id);
        item.id = new_id.into();
        item.folder = folder.into();
        self.add_item(item);
    }

    /// Turns down every sync state given out so far, as a server does
    /// after a mailbox moves.
    pub(crate) fn forget_states(&self) {
        self.state().epoch += 1;
    }

    /// Pages of item changes hold at most `page` changes.
    pub(crate) fn set_page(&self, page: usize) {
        self.state().page = page;
    }

    /// The operations asked for so far, as `GetItem`.
    pub(crate) fn operations(&self) -> Vec<String> {
        self.state().operations.clone()
    }

    /// The fake server's answer to a request.
    pub(crate) fn answer(&self) -> Answer {
        let mailbox = self.clone();
        Arc::new(move |body| mailbox.reply(body))
    }

    fn reply(&self, body: &str) -> Reply {
        let envelope = xml::parse(body).expect("a SOAP request");
        let operation = envelope
            .child("Body")
            .and_then(|body| body.children.first())
            .expect("an operation")
            .clone();
        let mut state = self.state();
        state.operations.push(operation.name.clone());
        let messages = match operation.name.as_str() {
            "GetFolder" => state.get_folder(&operation),
            "SyncFolderHierarchy" => vec![state.sync_hierarchy(&operation)],
            "SyncFolderItems" => vec![state.sync_items(&operation)],
            "GetItem" => state.get_item(&operation),
            other => panic!("the fake mailbox doesn't answer {other}"),
        };
        Reply::new(200, &envelope_of(&operation.name, &messages.concat()))
    }
}

impl State {
    fn get_folder(&self, operation: &Element) -> Vec<String> {
        let ids = operation.child("FolderIds").expect("folder ids");
        let counts = operation
            .child("FolderShape")
            .and_then(|shape| shape.child("AdditionalProperties"))
            .is_some_and(|properties| {
                properties
                    .children_named("FieldURI")
                    .any(|uri| uri.attribute("FieldURI") == Some("folder:UnreadCount"))
            });
        ids.children
            .iter()
            .map(|id| {
                let wanted = id.attribute("Id").unwrap();
                let folder_id = match id.name.as_str() {
                    "DistinguishedFolderId" => self.distinguished.get(wanted).cloned(),
                    _ => Some(wanted.to_owned()),
                };
                let folder = folder_id.as_deref().and_then(|folder_id| {
                    (folder_id == ROOT)
                        .then(|| Folder {
                            id: ROOT.into(),
                            parent: String::new(),
                            name: "Top of Information Store".into(),
                            element: "Folder",
                            class: "IPF.Note",
                            hidden: false,
                        })
                        .or_else(|| {
                            self.folders
                                .iter()
                                .find(|folder| folder.id == folder_id)
                                .cloned()
                        })
                });
                let Some(folder) = folder else {
                    return error("GetFolder", "ErrorFolderNotFound", "Folders");
                };
                let element = folder.element;
                let properties = if id.name == "DistinguishedFolderId" {
                    String::new()
                } else if counts {
                    let unread = self
                        .items
                        .iter()
                        .filter(|item| item.folder == folder.id && !item.is_read)
                        .count();
                    format!("<t:UnreadCount>{unread}</t:UnreadCount>")
                } else {
                    format!(
                        concat!(
                            r#"<t:ParentFolderId Id="{parent}" ChangeKey="c"/>"#,
                            "<t:FolderClass>{class}</t:FolderClass>",
                            "<t:DisplayName>{name}</t:DisplayName>",
                            "<t:ExtendedProperty>",
                            r#"<t:ExtendedFieldURI PropertyTag="0x10f4" PropertyType="Boolean"/>"#,
                            "<t:Value>{hidden}</t:Value></t:ExtendedProperty>",
                        ),
                        parent = xml::escape(&folder.parent),
                        class = folder.class,
                        name = xml::escape(&folder.name),
                        hidden = folder.hidden,
                    )
                };
                success(
                    "GetFolder",
                    &format!(
                        concat!(
                            "<m:Folders><t:{element}>",
                            r#"<t:FolderId Id="{id}" ChangeKey="c"/>{properties}"#,
                            "</t:{element}></m:Folders>",
                        ),
                        element = element,
                        id = xml::escape(&folder.id),
                        properties = properties,
                    ),
                )
            })
            .collect()
    }

    /// The epoch and position a sync state names, unless it's of an older
    /// epoch, or not one this mailbox gave out.
    fn position(&self, state: Option<&str>, prefix: &str) -> Result<Option<usize>, ()> {
        let Some(state) = state else {
            return Ok(None);
        };
        let (epoch, position) = state
            .strip_prefix(prefix)
            .and_then(|rest| rest.split_once(':'))
            .ok_or(())?;
        if epoch.parse::<u32>().map_err(drop)? != self.epoch {
            return Err(());
        }
        position.parse().map(Some).map_err(drop)
    }

    fn sync_hierarchy(&self, operation: &Element) -> String {
        let Ok(from) = self.position(operation.text_of("SyncState"), "H") else {
            return error(
                "SyncFolderHierarchy",
                "ErrorInvalidSyncStateData",
                "Changes",
            );
        };
        let changes = match from {
            // Every folder, as a first sync gets them.
            None => self
                .folders
                .iter()
                .map(|folder| create("Create", folder.element, "FolderId", &folder.id, ""))
                .collect::<String>(),
            Some(from) => self.folder_log[from..]
                .iter()
                .map(|change| match change {
                    Change::Created(id) | Change::Updated(id) => {
                        let element = self
                            .folders
                            .iter()
                            .find(|folder| &folder.id == id)
                            .map_or("Folder", |folder| folder.element);
                        let name = if matches!(change, Change::Created(_)) {
                            "Create"
                        } else {
                            "Update"
                        };
                        create(name, element, "FolderId", id, "")
                    }
                    Change::Deleted(id) => {
                        format!(
                            r#"<t:Delete><t:FolderId Id="{}"/></t:Delete>"#,
                            xml::escape(id)
                        )
                    }
                    Change::Read(..) => String::new(),
                })
                .collect(),
        };
        success(
            "SyncFolderHierarchy",
            &format!(
                concat!(
                    "<m:SyncState>H{epoch}:{position}</m:SyncState>",
                    "<m:IncludesLastFolderInRange>true</m:IncludesLastFolderInRange>",
                    "<m:Changes>{changes}</m:Changes>",
                ),
                epoch = self.epoch,
                position = self.folder_log.len(),
                changes = changes,
            ),
        )
    }

    /// Item changes come in pages. A first sync lists the items there, newest
    /// first, in pages of their own (`L` states), then goes on from the end
    /// of the folder's log as it was when the listing started.
    fn sync_items(&self, operation: &Element) -> String {
        let folder = operation
            .child("SyncFolderId")
            .and_then(|id| id.child("FolderId"))
            .and_then(|id| id.attribute("Id"))
            .expect("a folder id")
            .to_owned();
        if !self.folders.iter().any(|known| known.id == folder) {
            return error("SyncFolderItems", "ErrorSyncFolderNotFound", "Changes");
        }
        let empty = Vec::new();
        let log = self.item_logs.get(&folder).unwrap_or(&empty);
        let state = operation.text_of("SyncState");
        let listing = state.and_then(|state| state.strip_prefix('L'));
        let invalid = || error("SyncFolderItems", "ErrorInvalidSyncStateData", "Changes");
        let (changes, next, last) = match listing {
            // A listing: `L{epoch}:{offset}@{log length}`.
            Some(rest) => {
                let Some((head, end)) = rest.split_once('@') else {
                    return invalid();
                };
                let Ok(Some(offset)) = self.position(Some(head), "") else {
                    return invalid();
                };
                self.listing_page(&folder, offset, end.parse().unwrap())
            }
            None => match self.position(state, "I") {
                Err(()) => return invalid(),
                Ok(None) => self.listing_page(&folder, 0, log.len()),
                Ok(Some(from)) => {
                    let to = log.len().min(from + self.page);
                    let changes = log[from..to]
                        .iter()
                        .map(|change| self.item_change(change))
                        .collect::<String>();
                    (changes, format!("I{}:{to}", self.epoch), to == log.len())
                }
            },
        };
        success(
            "SyncFolderItems",
            &format!(
                concat!(
                    "<m:SyncState>{next}</m:SyncState>",
                    "<m:IncludesLastItemInRange>{last}</m:IncludesLastItemInRange>",
                    "<m:Changes>{changes}</m:Changes>",
                ),
                next = next,
                last = last,
                changes = changes,
            ),
        )
    }

    fn listing_page(&self, folder: &str, offset: usize, end: usize) -> (String, String, bool) {
        let mut items = self
            .items
            .iter()
            .filter(|item| item.folder == folder)
            .collect::<Vec<_>>();
        items.sort_by(|a, b| b.received.cmp(&a.received));
        let to = items.len().min(offset + self.page);
        let changes = items[offset.min(to)..to]
            .iter()
            .map(|item| {
                let received =
                    format!("<t:DateTimeReceived>{}</t:DateTimeReceived>", item.received);
                create("Create", item.listed(), "ItemId", &item.id, &received)
            })
            .collect::<String>();
        if to == items.len() {
            (
                changes,
                format!("I{}:{end}", self.epoch),
                end == self.log_len(folder),
            )
        } else {
            (changes, format!("L{}:{to}@{end}", self.epoch), false)
        }
    }

    fn log_len(&self, folder: &str) -> usize {
        self.item_logs.get(folder).map_or(0, Vec::len)
    }

    fn item_change(&self, change: &Change) -> String {
        match change {
            Change::Created(id) | Change::Updated(id) => {
                let name = if matches!(change, Change::Created(_)) {
                    "Create"
                } else {
                    "Update"
                };
                match self.items.iter().find(|item| &item.id == id) {
                    Some(item) => {
                        let received =
                            format!("<t:DateTimeReceived>{}</t:DateTimeReceived>", item.received);
                        create(name, item.listed(), "ItemId", id, &received)
                    }
                    // Gone since, as the server's log keeps only the last
                    // change of each item.
                    None => String::new(),
                }
            }
            Change::Deleted(id) => {
                format!(
                    r#"<t:Delete><t:ItemId Id="{}"/></t:Delete>"#,
                    xml::escape(id)
                )
            }
            Change::Read(id, read) => format!(
                r#"<t:ReadFlagChange><t:ItemId Id="{}"/><t:IsRead>{read}</t:IsRead></t:ReadFlagChange>"#,
                xml::escape(id)
            ),
        }
    }

    fn get_item(&self, operation: &Element) -> Vec<String> {
        let shape = operation.child("ItemShape").expect("an item shape");
        let mime = shape.text_of("IncludeMimeContent") == Some("true");
        let asked = shape
            .child("AdditionalProperties")
            .into_iter()
            .flat_map(|properties| properties.children_named("FieldURI"))
            .filter_map(|uri| uri.attribute("FieldURI"))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        operation
            .child("ItemIds")
            .expect("item ids")
            .children_named("ItemId")
            .map(|id| {
                let id = id.attribute("Id").unwrap();
                let Some(item) = self.items.iter().find(|item| item.id == id) else {
                    return error("GetItem", "ErrorItemNotFound", "Items");
                };
                // Properties an item of its kind lacks turn the request down.
                let lacks = |property: &str| match item.element {
                    "Item" => property.starts_with("message:"),
                    "PostItem" => property.ends_with("Recipients"),
                    _ => false,
                };
                if asked.iter().any(|property| lacks(property)) {
                    return error("GetItem", "ErrorInvalidPropertyRequest", "Items");
                }
                let body = if mime {
                    format!(
                        r#"<t:MimeContent CharacterSet="UTF-8">{}</t:MimeContent><t:ItemId Id="{}"/>"#,
                        BASE64.encode(&item.mime),
                        xml::escape(&item.id)
                    )
                } else {
                    item_properties(item, &asked)
                };
                success(
                    "GetItem",
                    &format!(
                        "<m:Items><t:{element}>{body}</t:{element}></m:Items>",
                        element = item.element
                    ),
                )
            })
            .collect()
    }
}

fn item_properties(item: &Item, asked: &[String]) -> String {
    let wants = |property: &str| asked.iter().any(|asked| asked == property);
    let mut properties = format!(
        concat!(
            r#"<t:ItemId Id="{id}" ChangeKey="c"/><t:ParentFolderId Id="{folder}" ChangeKey="c"/>"#,
            "<t:ItemClass>{class}</t:ItemClass><t:Subject>{subject}</t:Subject>",
            "<t:DateTimeReceived>{received}</t:DateTimeReceived>",
            "<t:DateTimeSent>{received}</t:DateTimeSent><t:Size>{size}</t:Size>",
            "<t:HasAttachments>false</t:HasAttachments><t:Importance>Normal</t:Importance>",
            "<t:IsDraft>{draft}</t:IsDraft>",
            "<t:Flag><t:FlagStatus>{flag}</t:FlagStatus></t:Flag>",
        ),
        id = xml::escape(&item.id),
        folder = xml::escape(&item.folder),
        class = match item.element {
            "PostItem" => "IPM.Post",
            "Item" => "IPM.Note.Custom",
            _ => "IPM.Note",
        },
        subject = xml::escape(&item.subject),
        received = item.received,
        size = item.size(),
        draft = item.is_draft,
        flag = if item.flagged {
            "Flagged"
        } else {
            "NotFlagged"
        },
    );
    if wants("message:IsRead") {
        properties.push_str(&format!(
            concat!(
                "<t:IsRead>{read}</t:IsRead>",
                "<t:From><t:Mailbox><t:Name>Ana</t:Name><t:EmailAddress>{from}</t:EmailAddress>",
                "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:From>",
                "<t:InternetMessageId>{message_id}</t:InternetMessageId>",
            ),
            read = item.is_read,
            from = xml::escape(&item.from),
            message_id = xml::escape(&item.message_id),
        ));
    }
    if wants("message:ToRecipients") {
        properties.push_str(concat!(
            "<t:ToRecipients><t:Mailbox><t:EmailAddress>me@example.test</t:EmailAddress>",
            "<t:RoutingType>SMTP</t:RoutingType></t:Mailbox></t:ToRecipients>",
        ));
    }
    properties
}

/// A change of a folder or item: `<t:Create><t:Message><t:ItemId/>…`.
fn create(change: &str, element: &str, id_element: &str, id: &str, more: &str) -> String {
    format!(
        r#"<t:{change}><t:{element}><t:{id_element} Id="{id}" ChangeKey="c"/>{more}</t:{element}></t:{change}>"#,
        id = xml::escape(id),
    )
}

fn success(operation: &str, content: &str) -> String {
    format!(
        concat!(
            r#"<m:{operation}ResponseMessage ResponseClass="Success">"#,
            "<m:ResponseCode>NoError</m:ResponseCode>{content}",
            "</m:{operation}ResponseMessage>",
        ),
        operation = operation,
        content = content,
    )
}

fn error(operation: &str, code: &str, empty: &str) -> String {
    format!(
        concat!(
            r#"<m:{operation}ResponseMessage ResponseClass="Error">"#,
            "<m:MessageText>{code}</m:MessageText><m:ResponseCode>{code}</m:ResponseCode>",
            "<m:DescriptiveLinkKey>0</m:DescriptiveLinkKey><m:{empty}/>",
            "</m:{operation}ResponseMessage>",
        ),
        operation = operation,
        code = code,
        empty = empty,
    )
}

fn envelope_of(operation: &str, messages: &str) -> String {
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>"#,
            r#"<m:{operation}Response xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" "#,
            r#"xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">"#,
            "<m:ResponseMessages>{messages}</m:ResponseMessages>",
            "</m:{operation}Response></s:Body></s:Envelope>",
        ),
        operation = operation,
        messages = messages,
    )
}
