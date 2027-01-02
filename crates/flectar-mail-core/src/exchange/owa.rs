//! The mail of a mailbox its organization opens only in Outlook on the web.
//!
//! The page talks to `/owa/service.svc`, which takes the operations of
//! Exchange Web Services as JSON: `SyncFolderItems`, `GetItem` and the like,
//! with the same ids, sync states and response codes. Microsoft doesn't
//! document it, so an answer that isn't understood is an error and never
//! read as an empty folder.
//!
//! Every request carries a token of the page the user signed in to (see
//! [`SignIn`]). The names of the requests' parts follow the notes of
//! outlook-mcp (MIT), <https://github.com/uukelele/outlook-mcp>.

use super::mail::{FlagStatus, Item, ItemChange, ItemKind, ItemPage, MAX_MESSAGE_BYTES, Outcome};
use super::soap::Problem;
use crate::db::repo::ews::TreeFolder;
use crate::error::{CoreError, LimitKind, Result};
use crate::http_body;
use crate::models::{Address, Importance};
use crate::net::proxy::{Owner, SharedClient};
use crate::net::timeouts;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use serde_json::{Value, json};
use settings::{Settings, Told};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub(crate) mod browser;
mod calendar;
mod changes;
pub(crate) mod settings;
#[cfg(test)]
mod tests;

/// The addresses Outlook on the web is served at. A token goes nowhere else.
const HOSTS: [&str; 3] = [
    "outlook.cloud.microsoft",
    "outlook.office.com",
    "outlook.office365.com",
];

const SERVICE: &str = "Outlook on the web";
const VERSION: &str = "V2018_01_08";
/// Folders one request reads, and how many pages of them at most.
const FOLDERS_PER_PAGE: usize = 500;
const FOLDER_PAGES: usize = 40;
/// The most changes one SyncFolderItems request returns, as over EWS.
const MAX_CHANGES: usize = 512;

const FOLDERS_LIMIT: usize = 8 * 1024 * 1024;
const ITEM_CHANGES_LIMIT: usize = 8 * 1024 * 1024;
const ITEMS_LIMIT: usize = 16 * 1024 * 1024;
const MIME_LIMIT: usize = MAX_MESSAGE_BYTES / 3 * 4 + 1024 * 1024;

/// The tags of PidTagAttributeHidden, PidTagTransportMessageHeaders and
/// PidTagMessageFlags, as this service writes them.
const HIDDEN: &str = "0x10f4";
const TRANSPORT_HEADERS: &str = "0x7d";
const MESSAGE_FLAGS: &str = "0xe07";

/// What the signed-in page uses for its own requests. It is kept in memory
/// only, and `Debug` leaves the token out.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Session {
    origin: String,
    token: String,
    /// Names the mailbox, so that Exchange answers from the right server.
    anchor: Option<String>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// `token` is without its "Bearer".
    pub(crate) fn new(origin: &str, token: String, anchor: Option<String>) -> Result<Self> {
        let trusted = url::Url::parse(origin).is_ok_and(|url| {
            url.scheme() == "https"
                && url.port_or_known_default() == Some(443)
                && url.username().is_empty()
                && url.password().is_none()
                && url.host_str().is_some_and(|host| HOSTS.contains(&host))
        });
        if !trusted {
            return Err(CoreError::Auth(format!(
                "the sign-in isn't for {SERVICE} at Microsoft"
            )));
        }
        let origin = url::Url::parse(origin)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default();
        Ok(Self {
            origin,
            token,
            anchor,
        })
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }
}

/// Where sessions come from: the browser page the user signs in to.
#[async_trait::async_trait]
pub(crate) trait SignIn: Send + Sync {
    /// A session for the next request, another one than `rejected`, whose
    /// token the server didn't take. [`CoreError::NeedsReauth`] when the user
    /// has to sign in.
    async fn session(&self, rejected: Option<&str>) -> Result<Session>;

    /// Whether the settings of its mailbox were read with the token of
    /// `session` and leave it open.
    fn admitted(&self, session: &Session) -> bool;

    /// Notes that they do.
    fn admit(&self, session: &Session);

    /// The file of a build for a trial (see [`settings::trial_file`]).
    fn trial(&self) -> Option<&Path>;
}

/// The folders under the root of those the user sees.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Tree {
    pub(crate) folders: Vec<TreeFolder>,
    /// The folders with a purpose, by their well-known names, such as
    /// `inbox`, and the root as `msgfolderroot`.
    pub(crate) known: HashMap<String, String>,
    /// How many unread messages each folder holds, by its id.
    pub(crate) unread: HashMap<String, i64>,
    /// The folders that are calendars, by their ids.
    pub(crate) calendars: HashSet<String>,
}

pub(crate) struct Client {
    sign_in: Arc<dyn SignIn>,
    owner: Owner,
    /// Whether the user allowed changes to this mailbox.
    changes: bool,
}

fn http(owner: Owner) -> Result<reqwest::Client> {
    static HTTP: SharedClient = SharedClient::new(|builder| {
        builder
            .user_agent("flectar-mail-owa/0.1")
            .connect_timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
    });
    HTTP.get(owner)
        .map_err(|error| CoreError::Network(format!("{SERVICE} HTTP client: {error}")))
}

fn unusable(what: &str) -> CoreError {
    CoreError::Exchange(format!("{SERVICE} answered without {what}"))
}

/// `members` as an object of the type `name` (see [`write`]).
fn typed(name: &str, mut members: Value) -> Value {
    members["__type"] = format!("{name}:#Exchange").into();
    members
}

/// Writes `value` as JSON with `__type` as the first member of each object.
/// The service reads it only there, and `serde_json` sorts the names.
fn write(value: &Value, out: &mut String) {
    match value {
        Value::Object(members) => {
            out.push('{');
            let kind = members.get_key_value("__type");
            let others = members.iter().filter(|(name, _)| *name != "__type");
            for (at, (name, member)) in kind.into_iter().chain(others).enumerate() {
                if at > 0 {
                    out.push(',');
                }
                out.push_str(&Value::from(name.as_str()).to_string());
                out.push(':');
                write(member, out);
            }
            out.push('}');
        }
        Value::Array(values) => {
            out.push('[');
            for (at, value) in values.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                write(value, out);
            }
            out.push(']');
        }
        plain => out.push_str(&plain.to_string()),
    }
}

fn property(name: &str) -> Value {
    typed("PropertyUri", json!({ "FieldURI": name }))
}

fn extended(tag: &str, kind: &str) -> Value {
    typed(
        "ExtendedPropertyUri",
        json!({ "PropertyTag": tag, "PropertyType": kind }),
    )
}

fn shape(kind: &str, properties: Vec<Value>) -> Value {
    typed(
        kind,
        json!({ "BaseShape": "IdOnly", "AdditionalProperties": properties }),
    )
}

fn item_ids(ids: &[String]) -> Vec<Value> {
    ids.iter()
        .map(|id| typed("ItemId", json!({ "Id": id })))
        .collect()
}

fn envelope(action: &str, body: Value) -> String {
    let zone = typed("TimeZoneDefinitionType", json!({ "Id": "UTC" }));
    let context = typed("TimeZoneContext", json!({ "TimeZoneDefinition": zone }));
    let header = typed(
        "JsonRequestHeaders",
        json!({ "RequestServerVersion": VERSION, "TimeZoneContext": context }),
    );
    let request = typed(
        &format!("{action}JsonRequest"),
        json!({ "Header": header, "Body": typed(&format!("{action}Request"), body) }),
    );
    let mut out = String::new();
    write(&request, &mut out);
    out
}

/// The requests to the service, through the proxy of this owner.
struct Requests(Owner);

impl Requests {
    /// The body of the answer to `action`, or none when the server doesn't
    /// take the token of `session`.
    async fn send(
        &self,
        session: &Session,
        action: &str,
        body: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>> {
        let wait = timeouts::for_size(timeouts::scaled(timeouts::STANDARD), body.len() as u64);
        let origin = session.origin.as_str();
        // Tests stand a server in for the one of this token.
        #[cfg(test)]
        let stand_in = crate::graph::test_server::endpoint(&session.token);
        #[cfg(test)]
        let origin = stand_in.as_deref().unwrap_or(origin);
        let mut request = http(self.0)?
            .post(format!("{origin}/owa/service.svc?action={action}&app=Mail"))
            .bearer_auth(&session.token)
            .header("Action", action)
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Accept", "application/json")
            // The same ids after a message moved, as with Graph.
            .header("Prefer", r#"IdType="ImmutableId""#)
            .header("X-Requested-With", "XMLHttpRequest")
            .header("Origin", &session.origin)
            .body(body.to_owned());
        if let Some(anchor) = &session.anchor {
            request = request.header("X-AnchorMailbox", anchor);
        }
        let response = match tokio::time::timeout(wait, request.send()).await {
            Err(_) => return Err(CoreError::Offline),
            // The server saw nothing of it.
            Ok(Err(error)) if error.is_connect() => {
                return Err(CoreError::NotConnected(Box::new(CoreError::Offline)));
            }
            Ok(Err(error)) if error.is_timeout() => return Err(CoreError::Offline),
            Ok(Err(error)) => {
                return Err(CoreError::Network(format!(
                    "{SERVICE} request failed: {}",
                    error.without_url()
                )));
            }
            Ok(Ok(response)) => response,
        };
        crate::sync::progress::moved();
        let status = response.status();
        // A redirect leads to the sign-in page. 440 is Exchange's own
        // status for a session that ended.
        if matches!(status.as_u16(), 401 | 440) || status.is_redirection() {
            return Ok(None);
        }
        let retry_after = crate::net::retry_after::of(response.headers());
        let limited = match status.as_u16() {
            429 => Some(LimitKind::Requests),
            503 if retry_after.is_some() => Some(LimitKind::Busy),
            _ => None,
        };
        if let Some(kind) = limited {
            return Err(CoreError::RateLimited {
                service: SERVICE.into(),
                kind,
                retry_after,
                detail: format!("HTTP {status}"),
            });
        }
        let bytes = http_body::bytes_within(response, limit, SERVICE, wait).await?;
        if status.is_success() {
            return Ok(Some(bytes));
        }
        // The server's words can quote the mailbox, so only its code is kept.
        let code = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|answer| {
                let body = &answer["Body"];
                let code = body["ExceptionName"].as_str();
                code.or(body["ResponseCode"].as_str()).map(str::to_owned)
            });
        Err(match code {
            Some(code) => {
                CoreError::Exchange(format!("{SERVICE} turned down {action} ({status}, {code})"))
            }
            None => CoreError::Network(format!("{SERVICE} answered {action} with {status}")),
        })
    }

    /// The settings of the mailbox, or none when the server doesn't take the
    /// token of `session`. The file of a `trial` gets what they tell of limits.
    async fn settings(&self, session: &Session, trial: Option<&Path>) -> Result<Option<Settings>> {
        let action = settings::ACTION;
        let body = envelope(action, settings::request());
        let answer = match self.send(session, action, &body, settings::LIMIT).await {
            Ok(Some(answer)) => answer,
            Ok(None) => return Ok(None),
            Err(error) => {
                if let Some(file) = trial {
                    settings::note(file, &Told::Failed(&error), &Told::NotAsked);
                }
                return Err(error);
            }
        };
        let found = Settings::read(&answer);
        if let Some(file) = trial {
            // There may be more of them where none are chosen.
            let body = envelope(action, json!({ "Owaconfigs": [] }));
            let all = self.send(session, action, &body, settings::LIMIT).await;
            let second = match &all {
                Ok(Some(all)) => Told::Answer(all),
                Ok(None) => Told::Refused,
                Err(error) => Told::Failed(error),
            };
            settings::note(file, &Told::Answer(&answer), &second);
            let mut found = found?;
            match all {
                Ok(Some(all)) => found.limits = found.limits.or(settings::limits_in(&all)),
                Ok(None) => return Ok(None),
                // Turned down, as it would be again.
                Err(CoreError::Exchange(_)) => found.partial = false,
                Err(error) => return Err(error),
            }
            return Ok(Some(found));
        }
        found.map(Some)
    }
}

impl Client {
    pub(crate) fn new(owner: Owner, sign_in: Arc<dyn SignIn>) -> Self {
        Self {
            sign_in,
            owner,
            changes: false,
        }
    }

    pub(crate) fn with_changes(self, changes: bool) -> Self {
        Self { changes, ..self }
    }

    /// The settings of the mailbox that `session` opens. None when it opens
    /// none here, as one that is for another service.
    pub(crate) async fn settings(
        owner: Owner,
        session: &Session,
        trial: Option<&Path>,
    ) -> Result<Option<Settings>> {
        match Requests(owner).settings(session, trial).await {
            Err(CoreError::Exchange(_)) => Ok(None),
            settings => settings,
        }
    }

    /// The body of the answer to `action`. A refused token gets one new
    /// session, as the server didn't run the request. With each new token the
    /// mailbox's settings are read before anything else, as its organization
    /// may have limited it since.
    async fn call(&self, action: &str, body: Value, limit: usize) -> Result<Vec<u8>> {
        let body = envelope(action, body);
        let requests = Requests(self.owner);
        let mut rejected: Option<Session> = None;
        loop {
            let session = self
                .sign_in
                .session(rejected.as_ref().map(Session::token))
                .await?;
            let admitted =
                self.sign_in.admitted(&session) || self.admit(&requests, &session).await?;
            let answer = match admitted {
                true => requests.send(&session, action, &body, limit).await?,
                false => None,
            };
            match answer {
                Some(answer) => return Ok(answer),
                None if rejected.is_some() => return Err(CoreError::NeedsReauth),
                None => rejected = Some(session),
            }
        }
    }

    /// Reads the settings with the token of `session`, and fails unless they
    /// leave the mailbox open. False when the token is refused.
    async fn admit(&self, requests: &Requests, session: &Session) -> Result<bool> {
        let trial = self.sign_in.trial();
        let Some(settings) = requests.settings(session, trial).await? else {
            return Ok(false);
        };
        settings.admit(trial.is_some())?;
        self.sign_in.admit(session);
        Ok(true)
    }

    /// The response messages of an answer, one for each of the `expected`
    /// folders or items asked for.
    async fn messages(
        &self,
        action: &str,
        body: Value,
        limit: usize,
        expected: usize,
    ) -> Result<Vec<Value>> {
        let answer = self.call(action, body, limit).await?;
        let mut answer: Value =
            serde_json::from_slice(&answer).map_err(|_| unusable("a JSON answer"))?;
        let messages = match answer["Body"]["ResponseMessages"]["Items"].take() {
            Value::Array(messages) => messages,
            _ => return Err(unusable("response messages")),
        };
        if messages.len() != expected {
            return Err(CoreError::Exchange(format!(
                "{SERVICE} answered {} of {expected} requests",
                messages.len()
            )));
        }
        Ok(messages)
    }

    /// All folders under the root of those the user sees.
    /// SyncFolderHierarchy fails here, so there is no state to go on from.
    pub(crate) async fn folders(&self) -> Result<Tree> {
        let properties = [
            "folder:DisplayName",
            "folder:ParentFolderId",
            "folder:FolderClass",
            "folder:DistinguishedFolderId",
            "folder:UnreadCount",
        ];
        let mut values = Vec::new();
        for _ in 0..FOLDER_PAGES {
            let mut wanted: Vec<_> = properties.into_iter().map(property).collect();
            wanted.push(extended(HIDDEN, "Boolean"));
            let body = json!({
                "FolderShape": shape("FolderResponseShape", wanted),
                "ParentFolderIds": [typed("DistinguishedFolderId", json!({ "Id": "msgfolderroot" }))],
                "Traversal": "Deep",
                "Paging": typed("IndexedPageView", json!({
                    "BasePoint": "Beginning",
                    "Offset": values.len(),
                    "MaxEntriesReturned": FOLDERS_PER_PAGE,
                })),
            });
            let mut messages = self.messages("FindFolder", body, FOLDERS_LIMIT, 1).await?;
            outcome(&messages[0]).map_err(error)?;
            let root = messages[0]["RootFolder"].take();
            let Some(page) = root["Folders"].as_array() else {
                return Err(unusable("folders"));
            };
            values.extend(page.iter().cloned());
            if is_last(&root) {
                return tree(&values);
            }
            // Folders missing from the list would be taken as deleted.
            if page.is_empty() {
                return Err(unusable("the end of the folders"));
            }
        }
        Err(unusable("the end of the folders"))
    }

    /// The changes to the items of the folder `folder_id` since `state`, or
    /// every item in it without one.
    pub(crate) async fn item_changes(
        &self,
        folder_id: &str,
        state: Option<&str>,
    ) -> Result<Outcome<ItemPage>> {
        let folder = typed("FolderId", json!({ "Id": folder_id }));
        let mut body = json!({
            "ItemShape": shape("ItemResponseShape", vec![property("item:DateTimeReceived")]),
            "SyncFolderId": typed("TargetFolderId", json!({ "BaseFolderId": folder })),
            "MaxChangesReturned": MAX_CHANGES,
            "SyncScope": "NormalItems",
        });
        if let Some(state) = state {
            body["SyncState"] = state.into();
        }
        let messages = self
            .messages("SyncFolderItems", body, ITEM_CHANGES_LIMIT, 1)
            .await?;
        if let Err(problem) = outcome(&messages[0]) {
            return Ok(Err(problem));
        }
        item_page(&messages[0], state).map(Ok)
    }

    /// The properties of the items `ids`, all of kind `kind`, in that order.
    pub(crate) async fn items(&self, kind: ItemKind, ids: &[String]) -> Result<Vec<Outcome<Item>>> {
        let mut names = vec![
            "item:ParentFolderId",
            "item:ItemClass",
            "item:Subject",
            "item:DateTimeReceived",
            "item:DateTimeSent",
            "item:Size",
            "item:HasAttachments",
            "item:Importance",
            "item:IsDraft",
            "item:InReplyTo",
            "item:Flag",
        ];
        if kind != ItemKind::Item {
            names.extend([
                "message:IsRead",
                "message:From",
                "message:InternetMessageId",
                "message:References",
            ]);
        }
        if kind == ItemKind::Message {
            names.extend([
                "message:ToRecipients",
                "message:CcRecipients",
                "message:BccRecipients",
                "message:ReplyTo",
            ]);
        }
        let mut wanted: Vec<_> = names.into_iter().map(property).collect();
        wanted.push(extended(TRANSPORT_HEADERS, "String"));
        wanted.push(extended(MESSAGE_FLAGS, "Integer"));
        let body = json!({
            "ItemShape": shape("ItemResponseShape", wanted),
            "ItemIds": item_ids(ids),
        });
        let messages = self
            .messages("GetItem", body, ITEMS_LIMIT, ids.len())
            .await?;
        Ok(messages.iter().map(item).collect())
    }

    /// The MIME content of the item `id`, as Exchange writes it out.
    pub(crate) async fn mime(&self, id: &str) -> Result<Outcome<Vec<u8>>> {
        let body = json!({
            "ItemShape": typed("ItemResponseShape", json!({
                "BaseShape": "IdOnly",
                "IncludeMimeContent": true,
            })),
            "ItemIds": item_ids(&[id.to_owned()]),
        });
        let answer = self.call("GetItem", body, MIME_LIMIT).await?;
        mime_content(&answer)
    }
}

/// Why a change isn't made on the server.
pub(crate) fn read_only() -> CoreError {
    CoreError::ExchangeRefused(
        "Flectar Mail only reads this mailbox. Allow changes in the account's settings to make them in Outlook on the web too."
            .into(),
    )
}

/// Why a change isn't made even where changes are allowed.
pub(crate) fn not_yet() -> CoreError {
    CoreError::ExchangeRefused(
        "Flectar Mail can't make this change in Outlook on the web yet. Make it there.".into(),
    )
}

/// The error for the app that `problem` stands for.
pub(crate) fn error(problem: Problem) -> CoreError {
    problem.into_error(SERVICE)
}

/// `Ok` for a response message whose class is Success, or its problem.
fn outcome(message: &Value) -> Outcome<()> {
    if message["ResponseClass"] == "Success" {
        return Ok(());
    }
    let text = |name: &str| message[name].as_str().map(str::to_owned);
    Err(Problem {
        code: Some(text("ResponseCode").unwrap_or_else(|| "ErrorUnknown".into())),
        text: text("MessageText"),
        ..Problem::default()
    })
}

/// Whether a page is the last one. The service names that only when it is, and
/// leaves the member out of the pages before.
fn is_last(page: &Value) -> bool {
    page["IncludesLastItemInRange"].as_bool() == Some(true)
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn id_of(value: &Value) -> Option<String> {
    text(&value["Id"]).map(str::to_owned)
}

/// The value of the extended property tagged `tag`.
fn extended_value<'a>(value: &'a Value, tag: &str) -> Option<&'a str> {
    value["ExtendedProperty"].as_array()?.iter().find_map(|p| {
        let named = p["ExtendedFieldURI"]["PropertyTag"].as_str()?;
        named.eq_ignore_ascii_case(tag).then(|| text(&p["Value"]))?
    })
}

fn tree(values: &[Value]) -> Result<Tree> {
    let mut tree = Tree::default();
    for value in values {
        let id = id_of(&value["FolderId"]).ok_or_else(|| unusable("a folder's id"))?;
        let class = text(&value["FolderClass"]);
        let plain = value["__type"]
            .as_str()
            .is_none_or(|kind| kind == "Folder:#Exchange");
        let mail = plain
            && class.is_none_or(|class| {
                let class = class.to_ascii_lowercase();
                class == "ipf.note" || class.starts_with("ipf.note.")
            });
        if let Some(name) = text(&value["DistinguishedFolderId"]) {
            tree.known.insert(name.to_ascii_lowercase(), id.clone());
        }
        let calendar = class.is_some_and(|class| {
            let class = class.to_ascii_lowercase();
            class == "ipf.appointment" || class.starts_with("ipf.appointment.")
        });
        if calendar {
            tree.calendars.insert(id.clone());
        }
        if let Some(unread) = value["UnreadCount"].as_i64() {
            tree.unread.insert(id.clone(), unread);
        }
        tree.folders.push(TreeFolder {
            ews_id: id,
            parent_id: id_of(&value["ParentFolderId"]),
            name: text(&value["DisplayName"])
                .ok_or_else(|| unusable("a folder's name"))?
                .to_owned(),
            mail,
            hidden: extended_value(value, HIDDEN)
                .is_some_and(|hidden| hidden.eq_ignore_ascii_case("true")),
        });
    }
    // The root isn't in its own list. It's the one parent that isn't.
    let listed: HashSet<_> = tree.folders.iter().map(|f| f.ews_id.as_str()).collect();
    let outside: HashSet<_> = tree
        .folders
        .iter()
        .filter_map(|f| f.parent_id.as_deref())
        .filter(|parent| !listed.contains(parent))
        .collect();
    let mut outside = outside.into_iter();
    let (Some(root), None) = (outside.next(), outside.next()) else {
        return Err(unusable("one root of the folders"));
    };
    let root = root.to_owned();
    tree.known.insert("msgfolderroot".into(), root);
    Ok(tree)
}

/// The kind of an item, by its type, such as `Message:#Exchange`.
fn kind_of(value: &Value) -> ItemKind {
    let kind = value["__type"].as_str().unwrap_or_default();
    let kind = kind.split(':').next().unwrap_or_default();
    if kind.starts_with("Message") || kind.starts_with("Meeting") {
        ItemKind::Message
    } else if kind.starts_with("PostItem") {
        ItemKind::Post
    } else if ["Calendar", "Contact", "DistributionList", "Task"]
        .iter()
        .any(|other| kind.starts_with(other))
    {
        ItemKind::Other
    } else {
        ItemKind::Item
    }
}

fn date_ms(value: &Value) -> Option<i64> {
    super::mail::date_ms(value.as_str()?)
}

/// An unknown kind of change is an error: with the state behind it saved, it
/// would never be seen again.
fn item_page(message: &Value, from: Option<&str>) -> Result<ItemPage> {
    let state = text(&message["SyncState"]).ok_or_else(|| unusable("a sync state"))?;
    let last = is_last(message);
    let values: &[Value] = match &message["Changes"] {
        Value::Null => &[],
        Value::Object(changes) => match changes.get("Changes") {
            None | Some(Value::Null) => &[],
            Some(Value::Array(values)) => values,
            Some(_) => return Err(unusable("a list of changes")),
        },
        _ => return Err(unusable("a list of changes")),
    };
    let mut changes = Vec::with_capacity(values.len());
    for value in values {
        let item = &value["Item"];
        let id = id_of(&value["ItemId"])
            .or_else(|| id_of(&item["ItemId"]))
            .ok_or_else(|| unusable("a changed item's id"))?;
        let kind = kind_of(item);
        let received_ms = date_ms(&item["DateTimeReceived"]);
        changes.push(match value["ChangeType"].as_str().unwrap_or_default() {
            "Create" => ItemChange::Created {
                id,
                kind,
                received_ms,
            },
            "Update" => ItemChange::Updated {
                id,
                kind,
                received_ms,
            },
            "Delete" => ItemChange::Deleted { id },
            "ReadFlagChange" => ItemChange::ReadChanged {
                id,
                // Left out when it is false.
                read: value["IsRead"].as_bool().unwrap_or(false),
            },
            _ => return Err(unusable("a kind of change this app knows")),
        });
    }
    // Asked again with the same state, it would give the same answer.
    if !last && changes.is_empty() && from == Some(state) {
        return Err(unusable("the end of the changes"));
    }
    Ok(ItemPage {
        state: state.to_owned(),
        last,
        changes,
    })
}

/// Mail recipients are given plain, a sender inside a `Mailbox`. An address
/// of the organization's own kind can name its internet address beside it.
fn address(value: &Value) -> Option<Address> {
    let value = value.get("Mailbox").unwrap_or(value);
    let internet = value["RoutingType"]
        .as_str()
        .is_none_or(|kind| kind.eq_ignore_ascii_case("SMTP"));
    let email = text(&value["SmtpEmailAddress"])
        .or_else(|| text(&value["EmailAddress"]).filter(|_| internet))?
        .trim();
    if !email.contains('@') || email.contains(['\r', '\n']) {
        return None;
    }
    Some(Address {
        name: text(&value["Name"]).and_then(crate::mime::display_name),
        email: email.to_owned(),
    })
}

fn addresses(value: &Value) -> Vec<Address> {
    let list = value.as_array().into_iter().flatten();
    list.filter_map(address).collect()
}

fn item(message: &Value) -> Outcome<Item> {
    outcome(message)?;
    let item = &message["Items"][0];
    let id = id_of(&item["ItemId"]).ok_or_else(|| Problem::malformed("an item without an id"))?;
    let own = |name: &str| text(&item[name]).map(str::to_owned);
    let flag = |name: &str| item[name].as_bool().unwrap_or(false);
    let is_draft = flag("IsDraft");
    Ok(Item {
        id,
        folder_id: id_of(&item["ParentFolderId"]),
        item_class: own("ItemClass"),
        subject: own("Subject"),
        received_ms: date_ms(&item["DateTimeReceived"]),
        sent_ms: date_ms(&item["DateTimeSent"]),
        size: item["Size"].as_i64(),
        has_attachments: flag("HasAttachments"),
        importance: match item["Importance"].as_str() {
            Some("Low") => Some(Importance::Low),
            Some("Normal") => Some(Importance::Normal),
            Some("High") => Some(Importance::High),
            _ => None,
        },
        is_draft,
        graph_draft_key: text(&item["ItemId"]["ChangeKey"])
            .filter(|_| is_draft)
            .map(str::to_owned),
        is_read: flag("IsRead"),
        flag: match item["Flag"]["FlagStatus"].as_str() {
            Some("NotFlagged") => Some(FlagStatus::NotFlagged),
            Some("Flagged") => Some(FlagStatus::Flagged),
            Some("Complete") => Some(FlagStatus::Complete),
            _ => None,
        },
        from: address(&item["From"]),
        to: addresses(&item["ToRecipients"]),
        cc: addresses(&item["CcRecipients"]),
        bcc: addresses(&item["BccRecipients"]),
        reply_to: addresses(&item["ReplyTo"]),
        message_id: own("InternetMessageId"),
        in_reply_to: own("InReplyTo"),
        references: own("References"),
        transport_headers: extended_value(item, TRANSPORT_HEADERS).map(str::to_owned),
        message_flags: extended_value(item, MESSAGE_FLAGS)
            .and_then(|flags| flags.parse::<i32>().ok())
            .map(|flags| flags as u32),
    })
}

/// Reads the content straight out of the answer, so that a large message
/// isn't in memory once more as a tree.
fn mime_content(answer: &[u8]) -> Result<Outcome<Vec<u8>>> {
    #[derive(Deserialize)]
    struct Answer<'a> {
        #[serde(rename = "Body", borrow)]
        body: Body<'a>,
    }
    #[derive(Deserialize)]
    struct Body<'a> {
        #[serde(rename = "ResponseMessages", borrow)]
        messages: Messages<'a>,
    }
    #[derive(Deserialize)]
    struct Messages<'a> {
        #[serde(rename = "Items", borrow)]
        items: Vec<Message<'a>>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Message<'a> {
        response_class: Option<String>,
        response_code: Option<String>,
        message_text: Option<String>,
        #[serde(borrow, default)]
        items: Option<Vec<Option<Content<'a>>>>,
    }
    #[derive(Deserialize)]
    struct Content<'a> {
        #[serde(rename = "MimeContent", borrow)]
        mime: Option<Mime<'a>>,
    }
    #[derive(Deserialize)]
    struct Mime<'a> {
        #[serde(rename = "Value", borrow)]
        value: Cow<'a, str>,
    }
    let answer: Answer<'_> =
        serde_json::from_slice(answer).map_err(|_| unusable("a message it understands"))?;
    let mut messages = answer.body.messages.items;
    if messages.len() != 1 {
        return Err(unusable("one message"));
    }
    let message = messages.remove(0);
    if message.response_class.as_deref() != Some("Success") {
        return Ok(Err(Problem {
            code: Some(message.response_code.unwrap_or("ErrorUnknown".into())),
            text: message.message_text,
            ..Problem::default()
        }));
    }
    let content = message.items.into_iter().flatten().flatten().next();
    let Some(mime) = content.and_then(|content| content.mime) else {
        return Ok(Err(Problem::malformed("no MIME content")));
    };
    match BASE64.decode(mime.value.as_bytes()) {
        Ok(bytes) if bytes.len() > MAX_MESSAGE_BYTES => Ok(Err(Problem::too_large())),
        Ok(bytes) => Ok(Ok(bytes)),
        Err(_) => Ok(Err(Problem::malformed("unreadable MIME content"))),
    }
}
