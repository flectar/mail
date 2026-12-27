//! OneDrive in Files, through Microsoft Graph (`/me/drive`).
//!
//! An item's id is Graph's own in the account's drive, and `drive:<drive>:<item>`
//! in someone else's, which a shortcut in the account's drive leads to. The
//! account's token goes to Graph alone: where a file comes from or goes to is an
//! address of its own that needs none.

use super::{CollisionPolicy, DriveContents, FileNode, MAX_TRANSFER, Rights, err, validate_name};
use crate::accounts::credentials;
use crate::error::{CoreError, Result};
use crate::links::onedrive::file_name;
use crate::net::{proxy::Owner, retry_after};
use crate::oauth::tokens::TokenProvider;
use reqwest::header::{IF_MATCH, LOCATION};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use url::Url;

const API: &str = "https://graph.microsoft.com/v1.0/";

/// Chunk size for Graph upload sessions: multiples of 320 KiB, under 60 MiB.
const CHUNK_BYTES: u64 = 32 * 320 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNK_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
/// The first wait before asking again, which doubles each time.
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 1000 });
/// How often a request that Graph puts off is sent.
const ATTEMPTS: u32 = 4;
/// The longest a request waits for Graph to take it. A longer one fails, and
/// nothing is asked until the time Graph gave has passed.
const LONGEST_WAIT: Duration = Duration::from_secs(20);
/// How often in a row an upload may get no further before it's given up.
const UPLOAD_STALLS: u32 = 6;
const LONGEST_UPLOAD_WAIT: Duration = Duration::from_secs(5 * 60);
/// How long a copy, which OneDrive makes on its own, is waited for.
const LONGEST_COPY: Duration = Duration::from_secs(10 * 60);
/// How many numbered names are tried to keep both files.
const NUMBERED_NAMES: u32 = 20;

const ITEM_SELECT: &str = "id,name,size,folder,file,package,remoteItem,createdDateTime,lastModifiedDateTime,eTag,cTag,parentReference,shared";
const DELTA_SELECT: &str = "id,name,size,folder,file,package,remoteItem,createdDateTime,lastModifiedDateTime,eTag,cTag,parentReference,shared,deleted,root";

/// The user has to allow OneDrive again, in the browser.
pub(super) const RECONNECT: &str =
    "Microsoft no longer lets this app reach your OneDrive. Connect OneDrive again.";
/// Consent is there, but a licence or a rule of the organization is in the way.
const NOT_ALLOWED: &str = "Your account or organization doesn't let this app open OneDrive.";
const UNREACHABLE: &str = "Could not reach OneDrive.";
const BUSY: &str = "OneDrive is busy. Try again in a few minutes.";

/// What Graph answered: the JSON, or its status with the error.
type Answer = std::result::Result<Value, (u16, Value)>;

/// Until when Graph asked an account to leave it alone. The view and the sync
/// worker have a client each, and both keep to it.
static QUIET: LazyLock<Mutex<HashMap<(Owner, String), Instant>>> = LazyLock::new(Mutex::default);

/// Where the client's tokens come from.
pub enum Access {
    /// The account's sign-in, which renews them.
    Account(TokenProvider, i64),
    /// This one.
    Token(String),
}

impl Access {
    async fn token(&self) -> Result<String> {
        match self {
            Self::Token(token) => Ok(token.clone()),
            Self::Account(tokens, account) => {
                tokens
                    .graph_files_token(*account)
                    .await
                    .map_err(|error| match error {
                        CoreError::NeedsReauth => err(RECONNECT),
                        CoreError::Offline | CoreError::Network(_) => err(UNREACHABLE),
                        error if credentials::is_missing(&error) => err(RECONNECT),
                        error => error,
                    })
            }
        }
    }

    /// Whether there may be another token after Graph refused `rejected`.
    async fn renew(&self, rejected: &str) -> bool {
        match self {
            Self::Token(_) => false,
            Self::Account(tokens, account) => {
                tokens.invalidate_rejected(*account, rejected).await;
                true
            }
        }
    }
}

pub struct Page {
    pub nodes: Vec<FileNode>,
    pub next_link: Option<String>,
}

/// One change of a drive, in the order Graph tells them.
pub enum Change {
    Here(Box<FileNode>),
    Gone(String),
}

pub struct DeltaPage {
    pub changes: Vec<Change>,
    /// The next page of these changes.
    pub next_link: Option<String>,
    /// After the last page, where the changes after these start.
    pub delta_link: Option<String>,
}

pub struct OneDriveClient {
    http: reqwest::Client,
    owner: Owner,
    api: Url,
    access: Access,
    pub drive_id: String,
    /// A drive of an Outlook.com account, rather than one for work or school.
    personal: bool,
    pub drive_name: String,
    pub root_id: String,
    pub quota_used: Option<u64>,
    pub quota_total: Option<u64>,
    quota_left: Option<u64>,
    /// What happens when a name is taken: `Rename` keeps both, and anything
    /// else fails. Nothing here replaces another file.
    pub collision: CollisionPolicy,
}

/// Where Graph is, which tests point at a server of their own.
pub(super) fn api(paths: &crate::config::Paths) -> String {
    #[cfg(test)]
    if let Some(api) = super::onedrive_tests::routed(paths) {
        return api;
    }
    let _ = paths;
    API.to_owned()
}

impl OneDriveClient {
    /// Opens the drive of the account `access` signs in.
    pub async fn connect_as(owner: Owner, api: &str, access: Access) -> Result<Self> {
        let api = Url::parse(api).map_err(|_| err(UNREACHABLE))?;
        let http = crate::net::proxy::http_builder(owner)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| err(UNREACHABLE))?;
        let mut client = Self {
            http,
            owner,
            api,
            access,
            drive_id: String::new(),
            personal: false,
            drive_name: "OneDrive".to_owned(),
            root_id: String::new(),
            quota_used: None,
            quota_total: None,
            quota_left: None,
            collision: CollisionPolicy::Reject,
        };
        client.load_drive_info().await?;
        client.load_root_id().await?;
        Ok(client)
    }

    /// Build `me/drive/<segments>` under `self.api`.
    fn drive_url(&self, segments: &[&str]) -> Result<Url> {
        self.url("me/drive/", segments)
    }

    fn url(&self, base: &str, segments: &[&str]) -> Result<Url> {
        let mut url = self.api.join(base).map_err(|_| err(UNREACHABLE))?;
        url.path_segments_mut()
            .map_err(|_| err(UNREACHABLE))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    /// The address of the item with id `item`, followed by `suffix`.
    fn item_url(&self, item: &str, suffix: &[&str]) -> Result<Url> {
        let (drive, id) = split_id(item);
        self.in_drive(drive, id, suffix)
    }

    fn in_drive(&self, drive: Option<&str>, id: &str, suffix: &[&str]) -> Result<Url> {
        let mut segments = Vec::with_capacity(3 + suffix.len());
        segments.extend(drive);
        segments.extend(["items", id]);
        segments.extend(suffix);
        match drive {
            Some(_) => self.url("drives/", &segments),
            None => self.drive_url(&segments),
        }
    }

    /// The address of `name` in the folder with id `parent`, or at the top.
    fn child_url(&self, parent: Option<&str>, name: &str, action: &str) -> Result<Url> {
        let name = format!("{name}:");
        let (drive, id) = split_id(parent.unwrap_or(&self.root_id));
        self.in_drive(drive, &format!("{id}:"), &[&name, action])
    }

    /// Validate that a pagination/delta link stays on the configured Graph API origin.
    fn same_origin_url(&self, raw: &str) -> Result<Url> {
        let url = Url::parse(raw).map_err(|_| err("OneDrive returned an invalid link."))?;
        if url.origin() != self.api.origin() {
            return Err(err("OneDrive returned a link outside its API origin."));
        }
        Ok(url)
    }

    /// An address that needs no token, such as an upload's.
    fn open_url(&self, raw: Option<&str>) -> Option<Url> {
        raw.and_then(|raw| Url::parse(raw).ok())
            .filter(|url| url.scheme() == "https" || self.api.scheme() == "http")
    }

    fn location(&self, response: &reqwest::Response) -> Option<Url> {
        self.open_url(
            response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok()),
        )
    }

    fn quiet_key(&self) -> (Owner, String) {
        (self.owner, self.api.origin().ascii_serialization())
    }

    /// Sends a request to Graph with the account's token, again after the wait
    /// Graph asks for, and once more with a new token when it refuses this one.
    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        let mut renewed = false;
        let mut waited = Duration::ZERO;
        let mut attempt = 1;
        loop {
            let quiet = QUIET.lock().unwrap().get(&self.quiet_key()).copied();
            if let Some(left) = quiet.and_then(|until| until.checked_duration_since(Instant::now()))
            {
                if waited + left > LONGEST_WAIT {
                    return Err(err(BUSY));
                }
                waited += left;
                tokio::time::sleep(left).await;
            }
            let token = self.access.token().await?;
            let response = request
                .try_clone()
                .ok_or_else(|| err(UNREACHABLE))?
                .bearer_auth(&token)
                .timeout(timeout)
                .send()
                .await
                .map_err(|_| err(UNREACHABLE))?;
            let status = response.status().as_u16();
            if status == 401 && !renewed && self.access.renew(&token).await {
                renewed = true;
                continue;
            }
            // 503 without a wait may have done the work, so only a wait Graph
            // names means that the request can go again.
            let wait = match (status, retry_after::of(response.headers())) {
                (429 | 503, Some(wait)) => wait,
                (429, None) => PAUSE * 2_u32.pow(attempt),
                _ => return Ok(response),
            };
            let until = Instant::now().checked_add(wait.min(Duration::from_secs(60 * 60)));
            if let Some(until) = until {
                QUIET.lock().unwrap().insert(self.quiet_key(), until);
            }
            if attempt == ATTEMPTS {
                return Err(err(BUSY));
            }
            attempt += 1;
        }
    }

    async fn call(&self, request: reqwest::RequestBuilder) -> Result<Answer> {
        answer(self.send(request, REQUEST_TIMEOUT).await?).await
    }

    async fn json(&self, request: reqwest::RequestBuilder) -> Result<Value> {
        self.call(request)
            .await?
            .map_err(|(status, body)| graph_error(status, &body))
    }

    async fn load_drive_info(&mut self) -> Result<()> {
        let mut url = self.drive_url(&[])?;
        url.query_pairs_mut()
            .append_pair("$select", "id,name,driveType,quota");
        let drive = match self.call(self.http.get(url)).await? {
            Ok(body) => body,
            Err((404, _)) => return Err(err("This Microsoft account has no OneDrive.")),
            Err((403, _)) => return Err(err(NOT_ALLOWED)),
            Err((status, body)) => return Err(graph_error(status, &body)),
        };
        self.drive_id = drive["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(drive_id)
            .ok_or_else(|| err("OneDrive did not return a drive identifier."))?;
        self.personal = drive["driveType"] == "personal";
        if let Some(name) = drive["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            self.drive_name = name.to_owned();
        }
        self.read_quota(&drive);
        Ok(())
    }

    async fn load_root_id(&mut self) -> Result<()> {
        let mut url = self.drive_url(&["root"])?;
        url.query_pairs_mut().append_pair("$select", "id");
        let root = self.json(self.http.get(url)).await?;
        self.root_id = root["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(one_case)
            .ok_or_else(|| err("OneDrive did not return a root folder identifier."))?;
        Ok(())
    }

    fn read_quota(&mut self, drive: &Value) {
        let quota = &drive["quota"];
        self.quota_used = quota["used"].as_u64();
        self.quota_total = quota["total"].as_u64();
        // A drive without a limit has a total of 0.
        self.quota_left = quota["remaining"]
            .as_u64()
            .filter(|_| self.quota_total.is_some_and(|total| total > 0));
    }

    /// Refresh drive quota from Graph.
    pub async fn refresh_quota(&mut self) -> Result<()> {
        let mut url = self.drive_url(&[])?;
        url.query_pairs_mut().append_pair("$select", "quota");
        let drive = self.json(self.http.get(url)).await?;
        self.read_quota(&drive);
        Ok(())
    }

    /// List children of `parent_id` (or root when `None`), or search when `query` is non-empty.
    /// When `next_link` is provided, fetches that next page instead.
    pub async fn list(
        &self,
        parent_id: Option<&str>,
        query: &str,
        next_link: Option<&str>,
    ) -> Result<Page> {
        let url = if let Some(next) = next_link {
            self.same_origin_url(next)?
        } else {
            let what = if query.trim().is_empty() {
                "children".to_owned()
            } else {
                format!("search(q='{}')", query.trim().replace('\'', "''"))
            };
            let mut url = match parent_id {
                Some(id) => self.item_url(id, &[&what])?,
                None => self.drive_url(&["root", &what])?,
            };
            url.query_pairs_mut()
                .append_pair("$top", &super::PAGE_SIZE.to_string())
                .append_pair("$select", ITEM_SELECT);
            url
        };
        let body = self.json(self.http.get(url)).await?;
        let nodes = body["value"]
            .as_array()
            .ok_or_else(|| err("OneDrive returned an invalid folder listing."))?
            .iter()
            .filter_map(|item| self.node(item))
            .collect();
        let next_link = body["@odata.nextLink"].as_str().map(str::to_owned);
        Ok(Page { nodes, next_link })
    }

    /// Fetch one page of `/me/drive/root/delta` (or follow a `next_link` / `delta_link`).
    /// There is none when Graph can't go on from `cursor`, and everything has to be
    /// read again.
    pub async fn delta_page(&self, cursor: Option<&str>) -> Result<Option<DeltaPage>> {
        let url = if let Some(raw) = cursor {
            self.same_origin_url(raw)?
        } else {
            let mut url = self.drive_url(&["root", "delta"])?;
            url.query_pairs_mut().append_pair("$select", DELTA_SELECT);
            url
        };
        let body = match self.call(self.http.get(url)).await? {
            Ok(body) => body,
            Err((400 | 404 | 410, _)) if cursor.is_some() => return Ok(None),
            Err((status, body)) => return Err(graph_error(status, &body)),
        };
        let mut changes = Vec::new();
        for item in body["value"]
            .as_array()
            .ok_or_else(|| err("OneDrive returned invalid changes."))?
        {
            let Some(id) = item["id"].as_str().map(one_case) else {
                continue;
            };
            if same_id(&id, &self.root_id) || item["root"].is_object() {
                continue;
            }
            if item["deleted"].is_object() {
                changes.push(Change::Gone(id));
            } else if let Some(node) = self.node(item) {
                changes.push(Change::Here(Box::new(node)));
            }
        }
        Ok(Some(DeltaPage {
            changes,
            next_link: body["@odata.nextLink"].as_str().map(str::to_owned),
            delta_link: body["@odata.deltaLink"].as_str().map(str::to_owned),
        }))
    }

    /// The id of the folder that `segments` lead to from the top, such as
    /// `["Documents", "Reports"]`.
    pub async fn resolve_folder_path(&self, segments: &[&str]) -> Result<String> {
        if segments.is_empty() {
            return Ok(self.root_id.clone());
        }
        let mut path = vec!["root:"];
        for segment in segments {
            validate_name(segment)?;
            path.push(segment);
        }
        let mut url = self.drive_url(&path)?;
        url.query_pairs_mut().append_pair("$select", ITEM_SELECT);
        let item = match self.call(self.http.get(url)).await? {
            Ok(item) => item,
            Err((404, _)) => {
                let leaf = segments.last().copied().unwrap_or("/");
                return Err(err(format!("Destination folder ‘{leaf}’ was not found.")));
            }
            Err((status, body)) => return Err(graph_error(status, &body)),
        };
        let folder = self
            .node(&item)
            .ok_or_else(|| err("OneDrive did not return the destination folder ID."))?;
        if !folder.is_directory() {
            return Err(err("Destination path is not a folder."));
        }
        Ok(folder.place().to_owned())
    }

    /// Create a subfolder under `parent_id` (or root when `None`).
    pub async fn create_folder(&self, parent_id: Option<&str>, name: &str) -> Result<FileNode> {
        check_name(name)?;
        let url = match parent_id {
            Some(id) => self.item_url(id, &["children"])?,
            None => self.drive_url(&["root", "children"])?,
        };
        let behavior = if matches!(self.collision, CollisionPolicy::Rename) {
            "rename"
        } else {
            "fail"
        };
        let item = self
            .json(self.http.post(url).json(&json!({
                "name": name,
                "folder": {},
                "@microsoft.graph.conflictBehavior": behavior,
            })))
            .await?;
        self.node(&item)
            .ok_or_else(|| err("OneDrive did not return the created folder."))
    }

    /// Uploads the file at `local` as the new file `name` in `parent_id`, which
    /// fails when there is one, or as the content of `replace`, which fails when
    /// that changed since it was listed.
    pub async fn upload(
        &mut self,
        parent_id: Option<&str>,
        name: &str,
        local: &Path,
        replace: Option<&FileNode>,
    ) -> Result<FileNode> {
        let metadata = tokio::fs::metadata(local).await?;
        if !metadata.is_file() || metadata.len() > MAX_TRANSFER as u64 {
            return Err(err(
                "Select a regular file within the storage upload limit.",
            ));
        }
        let size = metadata.len();
        let name = file_name(name);
        let place = replace.map(|node| node.id.as_str()).or(parent_id);
        if size > CHUNK_BYTES && place.is_none_or(|id| split_id(id).0.is_none()) {
            // Told now rather than after all of it has gone up.
            self.refresh_quota().await?;
            if self.quota_left.is_some_and(|left| left < size) {
                return Err(err(NO_ROOM));
            }
        }
        let replace = match replace {
            Some(node) => Some((node, self.seen_tag(node).await?)),
            None => None,
        };
        let replace = replace.as_ref().map(|(node, tag)| (*node, tag.as_str()));
        let item = if size == 0 {
            // An upload session takes no empty file: it goes in one request.
            self.upload_empty(parent_id, &name, replace).await?
        } else {
            let (url, behavior) = match replace {
                Some((node, _)) => (
                    self.item_url(&node.id, &["createUploadSession"])?,
                    "replace",
                ),
                None => (
                    self.child_url(parent_id, &name, "createUploadSession")?,
                    "fail",
                ),
            };
            let request = self
                .http
                .post(url)
                .json(&json!({"item": {"@microsoft.graph.conflictBehavior": behavior}}));
            let session = self
                .json(unchanged(request, replace.map(|(_, tag)| tag)))
                .await?;
            let upload_url = self
                .open_url(session["uploadUrl"].as_str())
                .ok_or_else(|| err("OneDrive did not start the upload session."))?;
            match self.send_chunks(local, size, &upload_url, replace).await {
                Ok(item) => item,
                Err(error) => {
                    // What went up of it goes, rather than waiting for the session to end.
                    let _ = self
                        .http
                        .delete(upload_url)
                        .timeout(REQUEST_TIMEOUT)
                        .send()
                        .await;
                    return Err(error);
                }
            }
        };
        let made = self
            .node(&item)
            .ok_or_else(|| err("OneDrive did not return the uploaded file."))?;
        // Graph has answered with success for a file it put elsewhere. The size
        // counts in a personal drive only: the others write properties into
        // Office files.
        let right_place = match replace {
            Some((node, _)) => same_id(split_id(&made.id).1, split_id(&node.id).1),
            None => made.name == name,
        };
        let own = place.is_none_or(|id| split_id(id).0.is_none());
        let right_size = !(self.personal && own) || made.size.is_none_or(|made| made == size);
        if !(right_place && right_size) {
            return Err(err(format!(
                "OneDrive didn't keep “{name}” as it was sent. Refresh and look for it before trying again."
            )));
        }
        Ok(made)
    }

    async fn upload_empty(
        &self,
        parent_id: Option<&str>,
        name: &str,
        replace: Option<(&FileNode, &str)>,
    ) -> Result<Value> {
        let url = if let Some((node, tag)) = replace {
            if !self.has_tag(node, tag).await? {
                return Err(err(CHANGED));
            }
            self.item_url(&node.id, &["content"])?
        } else {
            let mut url = self.child_url(parent_id, name, "content")?;
            // Without this a PUT replaces the file that has the name.
            url.query_pairs_mut()
                .append_pair("@microsoft.graph.conflictBehavior", "fail");
            url
        };
        let request = self
            .http
            .put(url)
            .header(reqwest::header::CONTENT_TYPE, "text/plain")
            .body(Vec::new());
        self.json(unchanged(request, replace.map(|(_, tag)| tag)))
            .await
    }

    async fn read(&self, node: &FileNode) -> Result<Value> {
        self.look(node)
            .await?
            .map_err(|(status, body)| graph_error(status, &body))
    }

    async fn look(&self, node: &FileNode) -> Result<Answer> {
        let mut url = self.item_url(&node.id, &[])?;
        url.query_pairs_mut().append_pair("$select", ITEM_SELECT);
        self.call(self.http.get(url)).await
    }

    /// `node` with the tags it has now, or nothing when Graph doesn't give it.
    /// A token that is refused says nothing of the file.
    pub(super) async fn tagged(&self, node: &FileNode) -> Result<Option<FileNode>> {
        match self.look(node).await? {
            Ok(now) => Ok(self.node(&now)),
            Err((status @ (401 | 500..), body)) => Err(graph_error(status, &body)),
            Err(_) => Ok(None),
        }
    }

    /// Whether `action`, which waited, can still be done to `node` as it was
    /// kept. The tag a file is changed with is that of its content, so Graph
    /// itself doesn't mind that the file has another name or place by now. Nor
    /// does it mind what has come into a folder, which a deletion would take.
    pub(super) async fn still_fits(&self, action: &str, node: &FileNode) -> Result<bool> {
        match self.look(node).await? {
            Ok(now) => Ok(self.node(&now).is_some_and(|now| {
                let takes_more = action == "delete" && node.is_directory() && node.target.is_none();
                same_place(&now, node) && (!takes_more || same_contents(&now, node))
            })),
            // Then a deletion has nothing left to do. In someone else's folder
            // this can also mean that access ended.
            Err((404, _)) => Ok(action == "delete" && !node.is_foreign()),
            Err((status, body)) => Err(graph_error(status, &body)),
        }
    }

    /// `node` as it is now.
    async fn item(&self, node: &FileNode) -> Result<FileNode> {
        let now = self.read(node).await?;
        self.node(&now).ok_or_else(|| err(CHANGED))
    }

    /// Whether `node` still has `tag`.
    async fn has_tag(&self, node: &FileNode, tag: &str) -> Result<bool> {
        let now = self.read(node).await?;
        Ok(now["cTag"] == tag || now["eTag"] == tag)
    }

    /// The tag `node` was listed with. Without one the item is read, and only
    /// has one when it looks as it was listed. Nothing is changed blindly.
    async fn seen_tag(&self, node: &FileNode) -> Result<String> {
        if let Some(tag) = tag(node) {
            return Ok(tag.to_owned());
        }
        let now = self.item(node).await?;
        if (&now.name, now.size, &now.modified) != (&node.name, node.size, &node.modified) {
            return Err(err(CHANGED));
        }
        tag(&now).map(str::to_owned).ok_or_else(|| {
            err("OneDrive didn't say which version this is, so nothing was changed.")
        })
    }

    /// Sends the `size` bytes of the file at `local` to an upload session, and
    /// returns the item they made. When a piece doesn't arrive, the session is
    /// asked where to go on.
    async fn send_chunks(
        &self,
        local: &Path,
        size: u64,
        upload_url: &Url,
        replace: Option<(&FileNode, &str)>,
    ) -> Result<Value> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut file = tokio::fs::File::open(local).await?;
        let progress = super::progress::begin(1, size);
        let mut start = 0_u64;
        let mut stalls = 0;
        // The last piece went out, and no answer came to it.
        let mut maybe_done = false;
        loop {
            let length = CHUNK_BYTES.min(size - start);
            let last = start + length == size;
            let mut chunk = vec![0_u8; usize::try_from(length).unwrap_or(usize::MAX)];
            file.seek(std::io::SeekFrom::Start(start)).await?;
            file.read_exact(&mut chunk).await?;
            // Graph checks the tag as the session starts, which can be long ago,
            // and the last piece makes the file. A change while that piece is
            // on its way still goes unnoticed.
            if last && let Some((node, tag)) = replace {
                match self.has_tag(node, tag).await {
                    Ok(true) => {}
                    // It may be this upload that changed the file.
                    _ if maybe_done => return Err(err(UNCONFIRMED)),
                    Ok(false) => return Err(err(CHANGED)),
                    Err(error) => return Err(error),
                }
            }
            // The address authorizes the pieces, which must not carry the token.
            let sent = self
                .http
                .put(upload_url.clone())
                .timeout(CHUNK_TIMEOUT)
                .header(
                    "Content-Range",
                    format!("bytes {start}-{}/{size}", start + length - 1),
                )
                .body(chunk)
                .send()
                .await;
            let mut wait = None;
            let mut next = None;
            match sent {
                Err(_) => maybe_done |= last,
                Ok(response) => {
                    let status = response.status().as_u16();
                    wait = retry_after::of(response.headers());
                    let body: Value = response.json().await.unwrap_or(Value::Null);
                    match status {
                        200 | 201 if body["id"].is_string() => {
                            if let Some(progress) = &progress {
                                progress.advance(size - start);
                            }
                            return Ok(body);
                        }
                        200 | 201 => maybe_done = true,
                        202 => next = expected(&body),
                        // It has this piece already, or is not ready for it.
                        416 | 429 => {}
                        404 | 410 => return Err(session_ended(maybe_done)),
                        500..=599 if status != 507 => maybe_done |= last,
                        status => return Err(graph_error(status, &body)),
                    }
                }
            }
            if next.is_none_or(|next| next <= start) {
                stalls += 1;
                let wait = wait.unwrap_or(PAUSE * 2_u32.pow(stalls - 1));
                if stalls > UPLOAD_STALLS || wait > LONGEST_UPLOAD_WAIT {
                    return Err(if maybe_done {
                        err(UNCONFIRMED)
                    } else {
                        err("The OneDrive upload was interrupted. Try again.")
                    });
                }
                tokio::time::sleep(wait).await;
                next = match self
                    .http
                    .get(upload_url.clone())
                    .timeout(REQUEST_TIMEOUT)
                    .send()
                    .await
                {
                    Ok(response) => match answer(response).await? {
                        Ok(session) => expected(&session),
                        Err((404 | 410, _)) => return Err(session_ended(maybe_done)),
                        Err(_) => None,
                    },
                    Err(_) => None,
                };
            }
            if next.is_some_and(|next| next < size) {
                maybe_done = false;
            }
            if let Some(next) = next.filter(|next| *next < size) {
                if next > start {
                    stalls = 0;
                    if let Some(progress) = &progress {
                        progress.advance(next - start);
                    }
                }
                start = next;
            }
        }
    }

    /// Download `node` to `destination` without leaking the Bearer token on redirect.
    pub async fn download_to(&self, node: &FileNode, destination: &Path) -> Result<()> {
        let url = self.item_url(node.place(), &["content"])?;
        let mut response = self.send(self.http.get(url), DOWNLOAD_TIMEOUT).await?;
        if response.status().is_redirection() {
            let location = self
                .location(&response)
                .ok_or_else(|| err("OneDrive returned an invalid download redirect."))?;
            response = self
                .http
                .get(location)
                .timeout(DOWNLOAD_TIMEOUT)
                .send()
                .await
                .map_err(|_| err(UNREACHABLE))?;
        }
        if !response.status().is_success() {
            return match answer(response).await? {
                Err((status, body)) => Err(graph_error(status, &body)),
                Ok(_) => Err(graph_error(0, &Value::Null)),
            };
        }
        super::save_response(destination, response).await
    }

    /// Rename an item in place.
    pub async fn rename(&self, node: &FileNode, new_name: &str) -> Result<FileNode> {
        check_name(new_name)?;
        self.patch(node, new_name, None).await
    }

    /// Move (and optionally rename) an item into `parent_id` (or root when `None`).
    pub async fn move_item(
        &self,
        node: &FileNode,
        parent_id: Option<&str>,
        new_name: &str,
    ) -> Result<FileNode> {
        if new_name != node.name {
            check_name(new_name)?;
        }
        let (drive, id) = split_id(parent_id.unwrap_or(&self.root_id));
        if drive != split_id(&node.id).0 {
            return Err(err(
                "OneDrive can't move files between your own folders and a shared one. Copy them instead.",
            ));
        }
        self.patch(node, new_name, Some(id)).await
    }

    /// Sends a change of `node` that Graph refuses when it isn't as listed.
    async fn change(
        &self,
        node: &FileNode,
        request: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<Answer> {
        let seen = self.seen_tag(node).await?;
        let first = self.call(unchanged(request(), Some(&seen))).await?;
        if !matches!(first, Err((412, _))) || !node.is_directory() {
            return Ok(first);
        }
        // Graph gives a new folder another tag by itself, with nothing changed.
        // One that still has its name and place gets the change after all.
        let now = self.item(node).await?;
        match tag(&now) {
            Some(tag) if same_place(&now, node) => self.call(unchanged(request(), Some(tag))).await,
            _ => Ok(first),
        }
    }

    async fn patch(&self, node: &FileNode, name: &str, parent: Option<&str>) -> Result<FileNode> {
        let url = self.item_url(&node.id, &[])?;
        let mut taken = None;
        for name in self.names(node, name) {
            let mut change = json!({ "name": name });
            if let Some(parent) = parent {
                change["parentReference"] = json!({ "id": parent });
            }
            let request = || self.http.patch(url.clone()).json(&change);
            match self.change(node, request).await? {
                Ok(item) => {
                    return self
                        .node(&item)
                        .ok_or_else(|| err("OneDrive did not return the changed item."));
                }
                Err((status, body)) if name_taken(&body) => {
                    taken = Some(graph_error(status, &body));
                }
                Err((status, body)) => return Err(graph_error(status, &body)),
            }
        }
        Err(taken.unwrap_or_else(|| graph_error(409, &Value::Null)))
    }

    /// The names to give `node`: `name`, then numbered ones when both files are
    /// kept. Graph can choose one itself only for some actions, and only in
    /// OneDrive for work or school.
    fn names(&self, node: &FileNode, name: &str) -> Vec<String> {
        let mut names = vec![name.to_owned()];
        if matches!(self.collision, CollisionPolicy::Rename) {
            let (stem, extension) = match name.rfind('.') {
                Some(at) if at > 0 && !node.is_directory() => name.split_at(at),
                _ => (name, ""),
            };
            names.extend((1..=NUMBERED_NAMES).map(|n| format!("{stem} {n}{extension}")));
        }
        names
    }

    /// Copy an item into `parent_id` (or root when `None`) as `new_name`, and
    /// wait until OneDrive has made the copy.
    pub async fn copy(
        &self,
        node: &FileNode,
        parent_id: Option<&str>,
        new_name: &str,
    ) -> Result<()> {
        if new_name != node.name {
            check_name(new_name)?;
        }
        let url = self.item_url(node.place(), &["copy"])?;
        let (drive, id) = split_id(parent_id.unwrap_or(&self.root_id));
        let mut taken = None;
        for name in self.names(node, new_name) {
            let request = self.http.post(url.clone()).json(&json!({
                "name": name,
                "parentReference": {
                    "driveId": drive.unwrap_or(&self.drive_id),
                    "id": id,
                }
            }));
            let response = self.send(request, REQUEST_TIMEOUT).await?;
            let made = if response.status().as_u16() == 202 {
                let monitor = self
                    .location(&response)
                    .ok_or_else(|| err(UNCONFIRMED_COPY))?;
                self.copied(&monitor).await?
            } else {
                answer(response).await?
            };
            match made {
                Ok(_) => return Ok(()),
                Err((status, body)) if name_taken(&body) => {
                    taken = Some(graph_error(status, &body));
                }
                Err((status, body)) => return Err(graph_error(status, &body)),
            }
        }
        Err(taken.unwrap_or_else(|| graph_error(409, &Value::Null)))
    }

    /// Asks `monitor`, which needs no token, until a copy is made or failed.
    async fn copied(&self, monitor: &Url) -> Result<Answer> {
        let started = Instant::now();
        let mut pause = PAUSE / 2;
        let mut silent = 0;
        while started.elapsed() < LONGEST_COPY && silent < 5 {
            let polled = self
                .http
                .get(monitor.clone())
                .timeout(REQUEST_TIMEOUT)
                .send()
                .await;
            let mut wait = None;
            if let Ok(response) = polled {
                if response.status().is_redirection() {
                    return Ok(Ok(Value::Null));
                }
                wait = retry_after::of(response.headers());
                let status = response.status().as_u16();
                let (Ok(body) | Err((_, body))) = answer(response).await?;
                match body["status"].as_str() {
                    Some("completed") => return Ok(Ok(body)),
                    Some("failed") => return Ok(Err((status, body))),
                    Some(_) => silent = 0,
                    // It can answer with the copy itself.
                    None if body["id"].is_string() => return Ok(Ok(body)),
                    None => silent += 1,
                }
            } else {
                silent += 1;
            }
            tokio::time::sleep(wait.unwrap_or(pause).min(LONGEST_WAIT)).await;
            pause = (pause * 2).min(PAUSE * 5);
        }
        Err(err(UNCONFIRMED_COPY))
    }

    /// Delete an item (moves it to the OneDrive recycle bin).
    pub async fn delete(&self, node: &FileNode) -> Result<()> {
        let url = self.item_url(&node.id, &[])?;
        match self.change(node, || self.http.delete(url.clone())).await? {
            Ok(_) => Ok(()),
            // In someone else's folder this can also mean that access ended.
            Err((404, _)) if node.is_foreign() => {
                Err(err("This is gone, or no longer shared with you. Refresh."))
            }
            Err((404, _)) => Ok(()),
            Err((status, body)) => Err(graph_error(status, &body)),
        }
    }

    /// Invite a recipient by email to view or edit an item.
    pub async fn invite(&self, item_id: &str, email: &str, allow_write: bool) -> Result<()> {
        let email = email.trim();
        if !email.contains('@') || email.len() > 256 {
            return Err(err("Enter a recipient email address."));
        }
        let url = self.item_url(item_id, &["invite"])?;
        let role = if allow_write { "write" } else { "read" };
        self.json(self.http.post(url).json(&json!({
            "recipients": [{ "email": email }],
            "roles": [role],
            "requireSignIn": true,
            "sendInvitation": true,
        })))
        .await?;
        Ok(())
    }

    /// Create an anonymous sharing link for an item and return its `webUrl`.
    pub async fn create_link(&self, item_id: &str, allow_write: bool) -> Result<String> {
        let url = self.item_url(item_id, &["createLink"])?;
        let link_type = if allow_write { "edit" } else { "view" };
        let created = self
            .call(self.http.post(url).json(&json!({
                "type": link_type,
                "scope": "anonymous",
            })))
            .await?
            .map_err(|(status, body)| match body["error"]["code"].as_str() {
                Some("accessDenied" | "notAllowed") => {
                    err("Your organization does not allow links that anyone can open.")
                }
                _ => graph_error(status, &body),
            })?;
        created["link"]["webUrl"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| err("OneDrive did not return a sharing link."))
    }

    /// Takes away the access `email` has to an item, or, without one, the links
    /// that anyone can open.
    pub async fn unshare(&self, item_id: &str, email: &str) -> Result<()> {
        let email = email.trim();
        let mut next = Some(self.item_url(item_id, &["permissions"])?);
        let mut permissions = Vec::new();
        while let Some(url) = next.take() {
            let mut body = self.json(self.http.get(url)).await?;
            if let Some(link) = body["@odata.nextLink"].as_str() {
                next = Some(self.same_origin_url(link)?);
            }
            if let Some(page) = body["value"].as_array_mut() {
                permissions.append(page);
            }
        }
        let mut removed = false;
        let mut inherited = false;
        for permission in &permissions {
            let Some(id) = permission["id"].as_str() else {
                continue;
            };
            let owner = permission["roles"]
                .as_array()
                .is_some_and(|roles| roles.iter().any(|role| role == "owner"));
            let whose = holders(permission);
            let matches = if email.is_empty() {
                permission["link"]["scope"] == "anonymous"
            } else {
                whose
                    .iter()
                    .any(|holder| holder.eq_ignore_ascii_case(email))
            };
            if owner || !matches {
                continue;
            }
            if permission["inheritedFrom"].is_object() {
                inherited = true;
                continue;
            }
            // A link for several people stays for the others.
            let shared = permission["link"].is_object()
                && whose
                    .iter()
                    .any(|holder| !holder.eq_ignore_ascii_case(email));
            let request = if !email.is_empty() && shared {
                self.http
                    .post(self.item_url(item_id, &["permissions", id, "revokeGrants"])?)
                    .json(&json!({ "grantees": [{ "email": email }] }))
            } else {
                self.http
                    .delete(self.item_url(item_id, &["permissions", id])?)
            };
            match self.call(request).await? {
                Ok(_) | Err((404, _)) => removed = true,
                Err((status, body)) => return Err(graph_error(status, &body)),
            }
        }
        match (removed, inherited, email.is_empty()) {
            (_, true, _) => Err(err(
                "This is shared by the folder it's in. Change the sharing of that folder.",
            )),
            (true, ..) => Ok(()),
            (false, _, true) => Err(err("No link that anyone can open was found.")),
            (false, _, false) => Err(err(
                "No matching sharing permission found for that recipient.",
            )),
        }
    }

    /// The id for the item `id` in `drive`, the account's own when there is none.
    fn qualified(&self, drive: Option<&str>, id: &str) -> String {
        let id = one_case(id);
        match drive.map(drive_id) {
            Some(drive) if !drive.eq_ignore_ascii_case(&self.drive_id) => {
                format!("drive:{drive}:{id}")
            }
            _ => id,
        }
    }

    fn node(&self, item: &Value) -> Option<FileNode> {
        let parent = &item["parentReference"];
        let drive = parent["driveId"].as_str();
        let id = self.qualified(drive, item["id"].as_str()?);
        let foreign = split_id(&id).0.is_some();
        // A shortcut is an item of its own, for something in another drive.
        // Renaming, moving and deleting are for the shortcut; what is in it is
        // where it leads.
        let remote = &item["remoteItem"];
        let shortcut = remote.is_object();
        let target = remote["id"].as_str().and_then(|id| {
            let drive = remote["parentReference"]["driveId"].as_str()?;
            Some(self.qualified(Some(drive), id))
        });
        let content = if shortcut { remote } else { item };
        let is_folder = content["folder"].is_object();
        // A notebook is neither a file nor a folder, and has no content to read.
        let package = content["package"].is_object();
        let is_file = !is_folder && !package;
        let text = |value: &Value| value.as_str().map(str::to_owned);
        Some(FileNode {
            name: item["name"].as_str()?.to_owned(),
            parent_id: parent["id"]
                .as_str()
                .filter(|parent| !parent.is_empty() && !same_id(&one_case(parent), &self.root_id))
                .map(|parent| self.qualified(drive, parent)),
            blob_id: if is_folder {
                None
            } else {
                text(&item["cTag"]).or_else(|| text(&item["eTag"]))
            },
            size: if is_folder {
                None
            } else {
                content["size"].as_u64()
            },
            media_type: text(&content["file"]["mimeType"]).filter(|_| is_file),
            node_type: Some(if is_folder { "directory" } else { "file" }.to_owned()),
            modified: text(&item["lastModifiedDateTime"]),
            created: text(&item["createdDateTime"]),
            my_rights: Rights {
                may_read: !package && (!shortcut || target.is_some()),
                may_add_children: is_folder,
                may_rename: true,
                may_delete: true,
                may_modify_content: is_file && !shortcut,
                may_share: !shortcut && !foreign,
                may_write: false,
            },
            share_with: item["shared"].is_object().then(|| item["shared"].clone()),
            etag: text(&item["eTag"]),
            drive_contents: (is_folder && !shortcut).then(|| DriveContents {
                tag: text(&item["cTag"]),
                size: item["size"].as_u64(),
                children: item["folder"]["childCount"].as_u64(),
            }),
            id,
            target,
            ..Default::default()
        })
    }
}

const NO_ROOM: &str = "There is no room left in your OneDrive for this file.";
const CHANGED: &str = "This changed in OneDrive in the meantime. Refresh and try again.";
const UNCONFIRMED: &str = "The whole file went up, but OneDrive didn't say whether it kept it. Refresh and look for it before trying again.";
const UNCONFIRMED_COPY: &str = "OneDrive didn't say whether the copy is finished. Refresh and look for it before trying again.";

/// The drive and the id Graph gave that make up a node's id. An item of the
/// account's own drive has no drive in it.
fn split_id(id: &str) -> (Option<&str>, &str) {
    match id
        .strip_prefix("drive:")
        .and_then(|rest| rest.split_once(':'))
    {
        Some((drive, id)) => (Some(drive), id),
        None => (None, id),
    }
}

/// `id` in the case OneDrive documents. The ids of a personal drive, and of
/// what is in it, start with the owner's number, which Graph writes with small
/// or capital letters from one answer to the next.
fn one_case(id: &str) -> String {
    let (owner, rest) = id.split_at(id.find('!').unwrap_or(id.len()));
    // An id for work can start with a "b!", and its case counts.
    if owner.len() > 1 && owner.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        owner.to_ascii_uppercase() + rest
    } else {
        id.to_owned()
    }
}

/// A drive's id, with the zeros that Graph sometimes leaves out in front of a
/// personal one, which has 16 digits.
fn drive_id(id: &str) -> String {
    let id = one_case(id);
    if id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        format!("{id:0>16}")
    } else {
        id
    }
}

/// Whether two items' ids are the same but for zeros in front of the owner's
/// number.
fn same_id(one: &str, other: &str) -> bool {
    let bare = |id: &str| match id.contains('!') {
        true => id.trim_start_matches('0').to_owned(),
        false => id.to_owned(),
    };
    let ((drive, one), (other_drive, other)) = (split_id(one), split_id(other));
    drive == other_drive && bare(one) == bare(other)
}

fn same_place(one: &FileNode, other: &FileNode) -> bool {
    one.name == other.name
        && match (&one.parent_id, &other.parent_id) {
            (Some(one), Some(other)) => same_id(one, other),
            (one, other) => one == other,
        }
}

/// Whether nothing in the folder `seen` has changed until `now`, as far as Graph
/// tells. A folder's cTag changes with everything in it, at any depth.
pub(super) fn same_contents(now: &FileNode, seen: &FileNode) -> bool {
    let (Some(new), Some(old)) = (&now.drive_contents, &seen.drive_contents) else {
        return false;
    };
    if new.tag.is_some() && old.tag.is_some() {
        return new.tag == old.tag;
    }
    old.size.is_some()
        && old.children.is_some()
        && seen.modified.is_some()
        && (new.size, new.children, &now.modified) == (old.size, old.children, &seen.modified)
}

/// What tells whether `node` is as it was listed: a file's content, or a
/// folder's own facts, since not every OneDrive gives a folder a tag for its
/// content.
fn tag(node: &FileNode) -> Option<&str> {
    node.blob_id.as_deref().or(node.etag.as_deref())
}

/// Has Graph refuse `request` for an item that no longer has `tag`.
fn unchanged(request: reqwest::RequestBuilder, tag: Option<&str>) -> reqwest::RequestBuilder {
    match tag {
        Some(tag) => request.header(IF_MATCH, tag),
        None => request,
    }
}

async fn answer(response: reqwest::Response) -> Result<Answer> {
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(Ok(body));
    }
    tracing::warn!(
        status = status.as_u16(),
        code = error_code(&body),
        "OneDrive refused a request"
    );
    Ok(Err((status.as_u16(), body)))
}

/// The first byte an upload session still needs.
fn expected(session: &Value) -> Option<u64> {
    session["nextExpectedRanges"][0]
        .as_str()?
        .split('-')
        .next()?
        .parse()
        .ok()
}

fn session_ended(maybe_done: bool) -> CoreError {
    err(if maybe_done {
        UNCONFIRMED
    } else {
        "OneDrive ended the upload. Try again."
    })
}

/// The addresses that `permission` gives access to.
fn holders(permission: &Value) -> Vec<&str> {
    let direct = [&permission["grantedToV2"], &permission["grantedTo"]];
    let mut found = direct
        .into_iter()
        .chain(
            permission["grantedToIdentitiesV2"]
                .as_array()
                .into_iter()
                .flatten(),
        )
        .chain(
            permission["grantedToIdentities"]
                .as_array()
                .into_iter()
                .flatten(),
        )
        .flat_map(|identity| [&identity["user"], &identity["siteUser"]])
        .chain([&permission["invitation"]])
        .filter_map(|who| who["email"].as_str())
        .collect::<Vec<_>>();
    found.sort_unstable();
    found.dedup();
    found
}

/// Refuses a name the user gave that OneDrive would.
fn check_name(name: &str) -> Result<()> {
    validate_name(name)?;
    if file_name(name) != name {
        return Err(err(
            "OneDrive names can't have \" * : < > ? / \\ | in them, or start or end with a space or end with a dot.",
        ));
    }
    Ok(())
}

fn name_taken(body: &Value) -> bool {
    body["error"]["code"] == "nameAlreadyExists"
}

/// Graph's word for an error. Its message isn't for users, and can hold file
/// names and addresses, so it is neither shown nor logged.
fn error_code(body: &Value) -> &str {
    body["error"]["code"]
        .as_str()
        .filter(|code| code.len() <= 64 && code.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .unwrap_or_default()
}

fn graph_error(status: u16, body: &Value) -> CoreError {
    let code = error_code(body);
    match (status, code) {
        (401, _) => err(RECONNECT),
        (403, _) | (_, "accessDenied") => err("OneDrive doesn't let you do this here."),
        (_, "nameAlreadyExists") => err("A file or folder with that name already exists."),
        (404, _) | (_, "itemNotFound") => err("This is no longer in OneDrive. Refresh."),
        (412, _) => err(CHANGED),
        (423, _) => err("Someone has this file open or locked. Try again later."),
        (507, _) | (_, "quotaLimitReached") => err(NO_ROOM),
        (429 | 503, _) => err(BUSY),
        (_, "") => err("OneDrive refused the request."),
        _ => err(format!("OneDrive refused the request ({code}).")),
    }
}
