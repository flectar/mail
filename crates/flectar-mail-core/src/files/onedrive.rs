//! OneDrive file storage via Microsoft Graph (`/me/drive`).
//!
//! Uses the account's incremental-consent Graph token (`Files.ReadWrite`),
//! never leaks Bearer credentials across download redirects, and maps Graph
//! DriveItems into the core's protocol-independent [`FileNode`] model.

use super::{CollisionPolicy, FileNode, MAX_TRANSFER, Rights, err, validate_name};
use crate::error::Result;
use crate::net::proxy::Owner;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use url::Url;

pub const API: &str = "https://graph.microsoft.com/v1.0/";

/// Chunk size for Graph upload sessions: multiples of 320 KiB, under 60 MiB.
const CHUNK_BYTES: u64 = 32 * 320 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const ITEM_SELECT: &str = "id,name,size,folder,file,remoteItem,createdDateTime,lastModifiedDateTime,eTag,cTag,parentReference,shared";
const DELTA_SELECT: &str = "id,name,size,folder,file,remoteItem,createdDateTime,lastModifiedDateTime,eTag,cTag,parentReference,shared,deleted,root";

pub struct Page {
    pub nodes: Vec<FileNode>,
    pub next_link: Option<String>,
}

pub struct DeltaPage {
    pub upserted: Vec<FileNode>,
    pub deleted: Vec<String>,
    pub next_link: Option<String>,
    pub delta_link: Option<String>,
}

pub struct OneDriveClient {
    http: reqwest::Client,
    api: Url,
    token: String,
    pub drive_id: String,
    pub drive_name: String,
    pub root_id: String,
    pub quota_used: Option<u64>,
    pub quota_total: Option<u64>,
    pub collision: CollisionPolicy,
}

impl OneDriveClient {
    /// Connect to OneDrive using a Microsoft Graph Bearer token.
    pub async fn connect_as(owner: Owner, api: &str, token: String) -> Result<Self> {
        let api = Url::parse(api).map_err(|_| err("Could not reach OneDrive."))?;
        let http = crate::net::proxy::http_builder(owner)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| err("Could not reach OneDrive."))?;
        let mut client = Self {
            http,
            api,
            token,
            drive_id: String::new(),
            drive_name: "OneDrive".to_owned(),
            root_id: String::new(),
            quota_used: None,
            quota_total: None,
            collision: CollisionPolicy::Reject,
        };
        client.load_drive_info().await?;
        client.load_root_id().await?;
        Ok(client)
    }

    /// Build `me/drive/<segments>` under `self.api`.
    fn drive_url(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self
            .api
            .join("me/drive/")
            .map_err(|_| err("Could not reach OneDrive."))?;
        url.path_segments_mut()
            .map_err(|_| err("Could not reach OneDrive."))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    /// Build an item URL, supporting both own-drive items and `remoteItem`
    /// shared items encoded as `drive:<drive_id>:<item_id>`.
    fn item_url(&self, item_id: &str, suffix: &[&str]) -> Result<Url> {
        if let Some(rest) = item_id.strip_prefix("drive:")
            && let Some((drive_id, remote_id)) = rest.split_once(':')
        {
            let mut url = self
                .api
                .join("drives/")
                .map_err(|_| err("Could not reach OneDrive."))?;
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| err("Could not reach OneDrive."))?;
            segs.pop_if_empty()
                .push(drive_id)
                .push("items")
                .push(remote_id)
                .extend(suffix);
            drop(segs);
            return Ok(url);
        }
        let mut segs = Vec::with_capacity(2 + suffix.len());
        segs.push("items");
        segs.push(item_id);
        segs.extend_from_slice(suffix);
        self.drive_url(&segs)
    }

    /// Validate that a pagination/delta link stays on the configured Graph API origin.
    fn same_origin_url(&self, raw: &str) -> Result<Url> {
        let url = Url::parse(raw).map_err(|_| err("OneDrive returned an invalid link."))?;
        if url.origin() != self.api.origin() {
            return Err(err("OneDrive returned a link outside its API origin."));
        }
        Ok(url)
    }

    async fn call(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<std::result::Result<Value, (u16, Value)>> {
        let response = request
            .bearer_auth(&self.token)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|_| err("Could not reach OneDrive."))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            Ok(Ok(body))
        } else {
            tracing::warn!(status = status.as_u16(), error = %body["error"], "OneDrive Graph API error");
            Ok(Err((status.as_u16(), body)))
        }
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
            Err((status, body)) => return Err(graph_error(status, &body)),
        };
        self.drive_id = drive["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| err("OneDrive did not return a drive identifier."))?
            .to_owned();
        if let Some(name) = drive["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            self.drive_name = name.to_owned();
        }
        self.quota_used = drive["quota"]["used"].as_u64();
        self.quota_total = drive["quota"]["total"].as_u64();
        Ok(())
    }

    async fn load_root_id(&mut self) -> Result<()> {
        let mut url = self.drive_url(&["root"])?;
        url.query_pairs_mut().append_pair("$select", "id");
        let root = self.json(self.http.get(url)).await?;
        self.root_id = root["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| err("OneDrive did not return a root folder identifier."))?
            .to_owned();
        Ok(())
    }

    /// Refresh drive quota from Graph.
    pub async fn refresh_quota(&mut self) -> Result<()> {
        let mut url = self.drive_url(&[])?;
        url.query_pairs_mut().append_pair("$select", "quota");
        let drive = self.json(self.http.get(url)).await?;
        self.quota_used = drive["quota"]["used"].as_u64();
        self.quota_total = drive["quota"]["total"].as_u64();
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
        } else if !query.trim().is_empty() {
            let escaped = query.trim().replace('\'', "''");
            let search_seg = format!("search(q='{escaped}')");
            let mut url = match parent_id {
                Some(id) => self.item_url(id, &[&search_seg])?,
                None => self.drive_url(&["root", &search_seg])?,
            };
            url.query_pairs_mut()
                .append_pair("$top", &super::PAGE_SIZE.to_string())
                .append_pair("$select", ITEM_SELECT);
            url
        } else {
            let mut url = match parent_id {
                Some(id) => self.item_url(id, &["children"])?,
                None => self.drive_url(&["root", "children"])?,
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
            .filter_map(|item| self.drive_item_to_node(item))
            .collect();
        let next_link = body["@odata.nextLink"].as_str().map(str::to_owned);
        Ok(Page { nodes, next_link })
    }

    /// Fetch one page of `/me/drive/root/delta` (or follow a `next_link` / `delta_link`).
    /// Returns `Err` with `"delta_expired"` marker when Graph responds `410 Gone`.
    pub async fn delta_page(
        &self,
        cursor_url: Option<&str>,
    ) -> Result<std::result::Result<DeltaPage, ()>> {
        let url = if let Some(raw) = cursor_url {
            self.same_origin_url(raw)?
        } else {
            let mut url = self.drive_url(&["root", "delta"])?;
            url.query_pairs_mut().append_pair("$select", DELTA_SELECT);
            url
        };
        let body = match self.call(self.http.get(url)).await? {
            Ok(body) => body,
            Err((410, _)) => return Ok(Err(())),
            Err((status, body)) => return Err(graph_error(status, &body)),
        };
        let mut upserted = Vec::new();
        let mut deleted = Vec::new();
        for item in body["value"].as_array().into_iter().flatten() {
            let Some(id) = item["id"].as_str() else {
                continue;
            };
            if id == self.root_id || item["root"].is_object() {
                continue;
            }
            if item["deleted"].is_object() {
                deleted.push(id.to_owned());
            } else if let Some(node) = self.drive_item_to_node(item) {
                upserted.push(node);
            }
        }
        Ok(Ok(DeltaPage {
            upserted,
            deleted,
            next_link: body["@odata.nextLink"].as_str().map(str::to_owned),
            delta_link: body["@odata.deltaLink"].as_str().map(str::to_owned),
        }))
    }

    /// Resolve a slash-separated folder path (e.g. `["Documents", "Reports"]`) to its item ID.
    pub async fn resolve_folder_path(&self, segments: &[&str]) -> Result<String> {
        if segments.is_empty() {
            return Ok(self.root_id.clone());
        }
        for segment in segments {
            validate_name(segment)?;
        }
        let mut url = self
            .api
            .join("me/drive/root:")
            .map_err(|_| err("Could not reach OneDrive."))?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| err("Could not reach OneDrive."))?;
            for segment in segments {
                path.push(segment);
            }
        }
        url.query_pairs_mut().append_pair("$select", "id,folder");
        let item = match self.call(self.http.get(url)).await? {
            Ok(item) => item,
            Err((404, _)) => {
                let leaf = segments.last().copied().unwrap_or("/");
                return Err(err(format!("Destination folder ‘{leaf}’ was not found.")));
            }
            Err((status, body)) => return Err(graph_error(status, &body)),
        };
        if !item["folder"].is_object() {
            return Err(err("Destination path is not a folder."));
        }
        item["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| err("OneDrive did not return the destination folder ID."))
    }

    /// Create a subfolder under `parent_id` (or root when `None`).
    pub async fn create_folder(&self, parent_id: Option<&str>, name: &str) -> Result<FileNode> {
        validate_name(name)?;
        let url = match parent_id {
            Some(id) => self.item_url(id, &["children"])?,
            None => self.drive_url(&["root", "children"])?,
        };
        let item = self
            .json(self.http.post(url).json(&json!({
                "name": name,
                "folder": {},
                "@microsoft.graph.conflictBehavior": conflict_behavior(self.collision),
            })))
            .await?;
        self.drive_item_to_node(&item)
            .ok_or_else(|| err("OneDrive did not return the created folder."))
    }

    /// Upload a local file to OneDrive, either creating a new item in `parent_id`
    /// or replacing the existing item `replace_id`.
    pub async fn upload(
        &self,
        parent_id: Option<&str>,
        name: &str,
        local: &Path,
        replace_id: Option<&str>,
    ) -> Result<FileNode> {
        if replace_id.is_none() {
            validate_name(name)?;
        }
        let metadata = tokio::fs::metadata(local).await?;
        if !metadata.is_file() || metadata.len() > MAX_TRANSFER as u64 {
            return Err(err(
                "Select a regular file within the storage upload limit.",
            ));
        }
        let size = metadata.len();
        let item = if size == 0 {
            // Graph upload sessions reject 0-byte files; upload empty content directly.
            let url = match replace_id {
                Some(id) => self.item_url(id, &["content"])?,
                None => self.child_action_url(parent_id, name, "content")?,
            };
            self.json(self.http.put(url).body(Vec::new())).await?
        } else {
            let (url, behavior) = match replace_id {
                Some(id) => (self.item_url(id, &["createUploadSession"])?, "replace"),
                None => (
                    self.child_action_url(parent_id, name, "createUploadSession")?,
                    conflict_behavior(self.collision),
                ),
            };
            let session = self
                .json(
                    self.http
                        .post(url)
                        .json(&json!({"item": {"@microsoft.graph.conflictBehavior": behavior}})),
                )
                .await?;
            let upload_url = session["uploadUrl"]
                .as_str()
                .and_then(|value| Url::parse(value).ok())
                .filter(|url| url.scheme() == "https" || self.api.scheme() == "http")
                .ok_or_else(|| err("OneDrive did not start the upload session."))?;
            match self.send_chunks(local, size, &upload_url).await {
                Ok(item) => item,
                Err(error) => {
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
        self.drive_item_to_node(&item)
            .ok_or_else(|| err("OneDrive did not return the uploaded file."))
    }

    fn child_action_url(&self, parent_id: Option<&str>, name: &str, action: &str) -> Result<Url> {
        let name_seg = format!("{}:", sanitize_name(name));
        match parent_id {
            Some(id) => {
                let parent_seg = format!("{id}:");
                self.drive_url(&["items", &parent_seg, &name_seg, action])
            }
            None => self.drive_url(&["root:", &name_seg, action]),
        }
    }

    async fn send_chunks(&self, local: &Path, size: u64, upload_url: &Url) -> Result<Value> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let mut file = tokio::fs::File::open(local).await?;
        let progress = super::progress::begin(1, size);
        let mut start = 0u64;
        loop {
            let length = CHUNK_BYTES.min(size - start);
            let mut chunk = vec![0u8; usize::try_from(length).unwrap_or(usize::MAX)];
            file.read_exact(&mut chunk).await?;
            // Pre-authenticated upload session URLs must NOT receive the Bearer header.
            let response = self
                .http
                .put(upload_url.clone())
                .timeout(UPLOAD_TIMEOUT)
                .header(
                    "Content-Range",
                    format!("bytes {start}-{}/{size}", start + length - 1),
                )
                .body(chunk)
                .send()
                .await
                .map_err(|_| err("The OneDrive upload was interrupted. Try again."))?;
            let status = response.status().as_u16();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            match status {
                202 => {
                    let next = body["nextExpectedRanges"][0]
                        .as_str()
                        .and_then(|range| range.split('-').next())
                        .and_then(|first| first.parse::<u64>().ok())
                        .unwrap_or(start + length);
                    if next <= start || next >= size {
                        return Err(err("OneDrive rejected the upload range. Try again."));
                    }
                    if let Some(p) = &progress {
                        p.advance(next - start);
                    }
                    if next != start + length {
                        file.seek(std::io::SeekFrom::Start(next)).await?;
                    }
                    start = next;
                }
                200 | 201 => {
                    if let Some(p) = &progress {
                        p.advance(size - start);
                    }
                    return Ok(body);
                }
                status => return Err(graph_error(status, &body)),
            }
        }
    }

    /// Download `node` to `destination` without leaking the Bearer token on redirect.
    pub async fn download_to(&self, node: &FileNode, destination: &Path) -> Result<()> {
        let url = self.item_url(&node.id, &["content"])?;
        let response = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .timeout(UPLOAD_TIMEOUT)
            .send()
            .await
            .map_err(|_| err("Could not reach OneDrive."))?;
        let status = response.status();
        if status.is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| Url::parse(v).ok())
                .filter(|u| u.scheme() == "https" || self.api.scheme() == "http")
                .ok_or_else(|| err("OneDrive returned an invalid download redirect."))?;
            let redirected = self
                .http
                .get(location)
                .timeout(UPLOAD_TIMEOUT)
                .send()
                .await
                .map_err(|_| err("Could not download file from OneDrive."))?;
            if !redirected.status().is_success() {
                let code = redirected.status().as_u16();
                let body: Value = redirected.json().await.unwrap_or(Value::Null);
                return Err(graph_error(code, &body));
            }
            return super::save_response(destination, redirected).await;
        }
        if !status.is_success() {
            let code = status.as_u16();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            return Err(graph_error(code, &body));
        }
        super::save_response(destination, response).await
    }

    /// Rename an item in place.
    pub async fn rename(&self, item_id: &str, new_name: &str) -> Result<FileNode> {
        validate_name(new_name)?;
        let url = self.item_url(item_id, &[])?;
        let item = self
            .json(self.http.patch(url).json(&json!({
                "name": new_name,
                "@microsoft.graph.conflictBehavior": conflict_behavior(self.collision),
            })))
            .await?;
        self.drive_item_to_node(&item)
            .ok_or_else(|| err("OneDrive did not return the renamed item."))
    }

    /// Move (and optionally rename) an item into `parent_id` (or root when `None`).
    pub async fn move_item(
        &self,
        item_id: &str,
        parent_id: Option<&str>,
        new_name: &str,
    ) -> Result<FileNode> {
        validate_name(new_name)?;
        let url = self.item_url(item_id, &[])?;
        let target_parent = parent_id.unwrap_or(&self.root_id);
        let item = self
            .json(self.http.patch(url).json(&json!({
                "name": new_name,
                "parentReference": { "id": target_parent },
                "@microsoft.graph.conflictBehavior": conflict_behavior(self.collision),
            })))
            .await?;
        self.drive_item_to_node(&item)
            .ok_or_else(|| err("OneDrive did not return the moved item."))
    }

    /// Copy an item into `parent_id` (or root when `None`) as `new_name`.
    /// Polls Graph's async copy monitor briefly so small copies finish before refresh.
    pub async fn copy(&self, item_id: &str, parent_id: Option<&str>, new_name: &str) -> Result<()> {
        validate_name(new_name)?;
        let mut url = self.item_url(item_id, &["copy"])?;
        url.query_pairs_mut().append_pair(
            "@microsoft.graph.conflictBehavior",
            conflict_behavior(self.collision),
        );
        let target_parent = parent_id.unwrap_or(&self.root_id);
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.token)
            .timeout(REQUEST_TIMEOUT)
            .json(&json!({
                "name": new_name,
                "parentReference": {
                    "driveId": self.drive_id,
                    "id": target_parent,
                }
            }))
            .send()
            .await
            .map_err(|_| err("Could not reach OneDrive."))?;
        let status = response.status();
        let monitor = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| Url::parse(v).ok())
            .filter(|u| u.scheme() == "https" || self.api.scheme() == "http");
        if !status.is_success() {
            let body: Value = response.json().await.unwrap_or(Value::Null);
            return Err(graph_error(status.as_u16(), &body));
        }
        // Poll the async copy monitor for up to ~5s so the copied file appears immediately.
        if status.as_u16() == 202
            && let Some(monitor_url) = monitor
        {
            for _ in 0..10 {
                let poll = self
                    .http
                    .get(monitor_url.clone())
                    .timeout(REQUEST_TIMEOUT)
                    .send()
                    .await;
                let Ok(resp) = poll else { break };
                if !resp.status().is_success() {
                    break;
                }
                let body: Value = resp.json().await.unwrap_or(Value::Null);
                match body["status"].as_str() {
                    Some("completed") => return Ok(()),
                    Some("failed") => {
                        let msg = body["error"]["message"]
                            .as_str()
                            .unwrap_or("OneDrive could not complete the copy.");
                        return Err(err(msg));
                    }
                    _ => tokio::time::sleep(Duration::from_millis(500)).await,
                }
            }
        }
        Ok(())
    }

    /// Delete an item (moves it to the OneDrive recycle bin).
    pub async fn delete(&self, item_id: &str) -> Result<()> {
        let url = self.item_url(item_id, &[])?;
        let response = self
            .http
            .delete(url)
            .bearer_auth(&self.token)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|_| err("Could not reach OneDrive."))?;
        match response.status().as_u16() {
            200..=299 | 404 => Ok(()),
            status => {
                let body: Value = response.json().await.unwrap_or(Value::Null);
                Err(graph_error(status, &body))
            }
        }
    }

    /// Invite a recipient by email to view or edit an item.
    pub async fn invite(&self, item_id: &str, email: &str, allow_write: bool) -> Result<()> {
        let email = email.trim();
        if email.is_empty() || email.len() > 256 {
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

    /// Remove a recipient's permissions from an item by matching their email.
    pub async fn unshare(&self, item_id: &str, email: &str) -> Result<()> {
        let email = email.trim();
        if email.is_empty() {
            return Err(err("Enter a recipient email address."));
        }
        let url = self.item_url(item_id, &["permissions"])?;
        let body = self.json(self.http.get(url)).await?;
        let mut removed = 0usize;
        for perm in body["value"].as_array().into_iter().flatten() {
            let matches_email = perm["grantedToV2"]["user"]["email"]
                .as_str()
                .or_else(|| perm["grantedTo"]["user"]["email"].as_str())
                .or_else(|| perm["invitation"]["email"].as_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(email));
            if matches_email && let Some(perm_id) = perm["id"].as_str() {
                let del_url = self.item_url(item_id, &["permissions", perm_id])?;
                let resp = self
                    .http
                    .delete(del_url)
                    .bearer_auth(&self.token)
                    .timeout(REQUEST_TIMEOUT)
                    .send()
                    .await
                    .map_err(|_| err("Could not reach OneDrive."))?;
                if !resp.status().is_success() && resp.status().as_u16() != 404 {
                    let code = resp.status().as_u16();
                    let err_body: Value = resp.json().await.unwrap_or(Value::Null);
                    return Err(graph_error(code, &err_body));
                }
                removed += 1;
            }
        }
        if removed == 0 {
            return Err(err(
                "No matching sharing permission found for that recipient.",
            ));
        }
        Ok(())
    }

    fn drive_item_to_node(&self, item: &Value) -> Option<FileNode> {
        let remote = item["remoteItem"].as_object();
        let (id, is_folder, file_obj) = if let Some(remote_obj) = remote
            && let Some(remote_id) = remote_obj.get("id").and_then(Value::as_str)
            && let Some(remote_drive) = remote_obj
                .get("parentReference")
                .and_then(|r| r.get("driveId"))
                .and_then(Value::as_str)
        {
            (
                format!("drive:{remote_drive}:{remote_id}"),
                remote_obj.get("folder").is_some_and(Value::is_object),
                remote_obj.get("file"),
            )
        } else {
            (
                item["id"].as_str()?.to_owned(),
                item["folder"].is_object(),
                item.get("file"),
            )
        };
        let name = item["name"].as_str()?.to_owned();
        let parent_id = item["parentReference"]["id"]
            .as_str()
            .filter(|pid| !pid.is_empty() && *pid != self.root_id)
            .map(str::to_owned);
        let etag = item["eTag"].as_str().map(str::to_owned);
        let blob_id = item["cTag"]
            .as_str()
            .or_else(|| item["eTag"].as_str())
            .map(str::to_owned);
        let media_type = if is_folder {
            None
        } else {
            file_obj
                .and_then(|f| f.get("mimeType"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let size = if is_folder {
            None
        } else {
            item["size"].as_u64()
        };
        let share_with = if item["shared"].is_object() {
            Some(item["shared"].clone())
        } else {
            None
        };
        Some(FileNode {
            id,
            name,
            parent_id,
            blob_id,
            size,
            media_type,
            node_type: Some(if is_folder { "directory" } else { "file" }.to_owned()),
            modified: item["lastModifiedDateTime"].as_str().map(str::to_owned),
            created: item["createdDateTime"].as_str().map(str::to_owned),
            accessed: None,
            executable: false,
            is_subscribed: None,
            role: None,
            my_rights: Rights {
                may_read: true,
                may_add_children: is_folder,
                may_rename: true,
                may_delete: true,
                may_modify_content: true,
                may_share: true,
                may_write: true,
            },
            share_with,
            etag,
            locked: false,
        })
    }
}

fn conflict_behavior(policy: CollisionPolicy) -> &'static str {
    match policy {
        CollisionPolicy::Reject => "fail",
        CollisionPolicy::Rename => "rename",
        CollisionPolicy::Replace | CollisionPolicy::Newest => "replace",
    }
}

fn sanitize_name(name: &str) -> String {
    let name = name
        .chars()
        .map(|character| match character {
            '"' | '*' | ':' | '<' | '>' | '?' | '/' | '\\' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect::<String>();
    let kept = name.trim_end_matches(['.', ' ']).trim_start();
    if kept.is_empty() {
        "file".to_owned()
    } else {
        kept.to_owned()
    }
}

fn graph_error(status: u16, body: &Value) -> crate::error::CoreError {
    let code = body["error"]["code"].as_str().unwrap_or_default();
    match (status, code) {
        (401, _) => err("Microsoft signed this app out of OneDrive. Reconnect OneDrive in Files."),
        (403, "accessDenied") => err(
            "Microsoft did not allow OneDrive access. Reconnect OneDrive in Files and grant permission.",
        ),
        (409, "nameAlreadyExists") => err("A file or folder with that name already exists."),
        (507, _) | (_, "quotaLimitReached") => {
            err("There is no room left in your OneDrive for this file.")
        }
        _ => match body["error"]["message"].as_str().map(str::trim) {
            Some(message) if !message.is_empty() => err(message),
            _ => err("OneDrive refused the request."),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn mock_server(
        replies: Vec<(u16, String, Vec<u8>)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0; 4096];
                loop {
                    let count = stream.read(&mut chunk).await.unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&chunk[..count]);
                    if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..pos]);
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|s| s.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= pos + 4 + length {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8_lossy(&bytes).into_owned());
                let head = format!(
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
            requests
        });
        (url, task)
    }

    fn json_reply(status: u16, value: Value) -> (u16, String, Vec<u8>) {
        (
            status,
            "Content-Type: application/json\r\n".into(),
            value.to_string().into_bytes(),
        )
    }

    fn connect_replies() -> Vec<(u16, String, Vec<u8>)> {
        vec![
            json_reply(
                200,
                json!({
                    "id": "drive-123",
                    "name": "OneDrive",
                    "quota": { "used": 2048, "total": 10240 }
                }),
            ),
            json_reply(200, json!({ "id": "root-id" })),
        ]
    }

    #[tokio::test]
    async fn connect_list_paginate_and_search() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let next_url = format!("{base}me/drive/root/children?$skiptoken=page2");
        let replies = vec![
            json_reply(
                200,
                json!({
                    "id": "drive-123",
                    "name": "OneDrive",
                    "quota": { "used": 2048, "total": 10240 }
                }),
            ),
            json_reply(200, json!({ "id": "root-id" })),
            json_reply(
                200,
                json!({
                    "value": [
                        {
                            "id": "folder-1",
                            "name": "Documents",
                            "folder": { "childCount": 2 },
                            "parentReference": { "id": "root-id" },
                            "lastModifiedDateTime": "2026-10-01T10:00:00Z"
                        },
                        {
                            "id": "file-1",
                            "name": "Budget.pdf",
                            "size": 4096,
                            "file": { "mimeType": "application/pdf" },
                            "cTag": "ctag-1",
                            "eTag": "etag-1",
                            "parentReference": { "id": "root-id" },
                            "lastModifiedDateTime": "2026-10-02T12:00:00Z"
                        }
                    ],
                    "@odata.nextLink": next_url
                }),
            ),
            json_reply(
                200,
                json!({
                    "value": [
                        {
                            "id": "file-2",
                            "name": "Notes.txt",
                            "size": 120,
                            "file": { "mimeType": "text/plain" },
                            "parentReference": { "id": "root-id" }
                        }
                    ]
                }),
            ),
            json_reply(
                200,
                json!({
                    "value": [
                        {
                            "id": "file-1",
                            "name": "Budget.pdf",
                            "size": 4096,
                            "file": { "mimeType": "application/pdf" },
                            "parentReference": { "id": "folder-1" }
                        }
                    ]
                }),
            ),
        ];
        let server_task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0; 4096];
                loop {
                    let count = stream.read(&mut chunk).await.unwrap();
                    bytes.extend_from_slice(&chunk[..count]);
                    if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                requests.push(String::from_utf8_lossy(&bytes).into_owned());
                let head = format!(
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
            requests
        });

        let client = OneDriveClient::connect_as(Owner::App, &base, "tok-1".into())
            .await
            .unwrap();
        assert_eq!(client.drive_id, "drive-123");
        assert_eq!(client.root_id, "root-id");
        assert_eq!(client.quota_used, Some(2048));
        assert_eq!(client.quota_total, Some(10240));

        let page1 = client.list(None, "", None).await.unwrap();
        assert_eq!(page1.nodes.len(), 2);
        assert!(page1.nodes[0].is_directory());
        assert_eq!(page1.nodes[0].parent_id, None);
        assert_eq!(page1.nodes[0].size, None);
        assert!(!page1.nodes[1].is_directory());
        assert_eq!(page1.nodes[1].blob_id.as_deref(), Some("ctag-1"));
        assert_eq!(
            page1.nodes[1].media_type.as_deref(),
            Some("application/pdf")
        );
        assert!(page1.next_link.is_some());

        let page2 = client
            .list(None, "", page1.next_link.as_deref())
            .await
            .unwrap();
        assert_eq!(page2.nodes.len(), 1);
        assert_eq!(page2.nodes[0].name, "Notes.txt");
        assert!(page2.next_link.is_none());

        let found = client.list(None, "o'reilly", None).await.unwrap();
        assert_eq!(found.nodes.len(), 1);
        assert_eq!(found.nodes[0].parent_id.as_deref(), Some("folder-1"));

        let reqs = server_task.await.unwrap();
        assert!(reqs[4].contains("search(q='o''reilly')"));
    }

    #[tokio::test]
    async fn rejects_cross_origin_next_and_delta_links() {
        let (base, reqs) = mock_server(connect_replies()).await;
        let client = OneDriveClient::connect_as(Owner::App, &base, "secret-token".into())
            .await
            .unwrap();
        assert!(
            client
                .list(None, "", Some("https://evil.example/steal"))
                .await
                .is_err()
        );
        assert!(
            client
                .delta_page(Some("https://evil.example/steal"))
                .await
                .is_err()
        );
        reqs.await.unwrap();
    }

    #[tokio::test]
    async fn download_follows_redirect_without_leaking_bearer_token() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let preauth = format!("{base}preauth-blob");
        let mut replies = connect_replies();
        replies.push((302, format!("Location: {preauth}\r\n"), Vec::new()));
        replies.push((
            200,
            "Content-Type: text/plain\r\n".into(),
            b"hello onedrive".to_vec(),
        ));
        let server_task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0; 4096];
                loop {
                    let count = stream.read(&mut chunk).await.unwrap();
                    bytes.extend_from_slice(&chunk[..count]);
                    if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                requests.push(String::from_utf8_lossy(&bytes).into_owned());
                let head = format!(
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
            requests
        });

        let client = OneDriveClient::connect_as(Owner::App, &base, "top-secret".into())
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.txt");
        let node = FileNode {
            id: "file-99".into(),
            name: "out.txt".into(),
            node_type: Some("file".into()),
            ..Default::default()
        };
        client.download_to(&node, &dest).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello onedrive");

        let reqs = server_task.await.unwrap();
        assert!(
            reqs[2]
                .to_lowercase()
                .contains("authorization: bearer top-secret")
        );
        assert!(!reqs[3].to_lowercase().contains("authorization:"));
    }

    #[tokio::test]
    async fn upload_crud_share_and_delta() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let upload_url = format!("{base}upload-session");
        let monitor_url = format!("{base}copy-monitor");
        let mut replies = connect_replies();
        // create_folder
        replies.push(json_reply(
            201,
            json!({ "id": "dir-1", "name": "Projects", "folder": {} }),
        ));
        // upload non-empty: createUploadSession + chunk PUT
        replies.push(json_reply(200, json!({ "uploadUrl": upload_url })));
        replies.push(json_reply(
            201,
            json!({ "id": "f-1", "name": "hello.txt", "size": 5, "file": { "mimeType": "text/plain" } }),
        ));
        // rename
        replies.push(json_reply(
            200,
            json!({ "id": "f-1", "name": "renamed.txt", "size": 5, "file": {} }),
        ));
        // copy (202 + monitor completed)
        replies.push((202, format!("Location: {monitor_url}\r\n"), Vec::new()));
        replies.push(json_reply(200, json!({ "status": "completed" })));
        // create_link
        replies.push(json_reply(
            201,
            json!({ "link": { "webUrl": "https://1drv.ms/u/s!abc" } }),
        ));
        // invite
        replies.push(json_reply(200, json!({ "value": [] })));
        // unshare: list permissions + delete permission
        replies.push(json_reply(
            200,
            json!({
                "value": [
                    { "id": "perm-1", "grantedToV2": { "user": { "email": "alice@example.com" } } }
                ]
            }),
        ));
        replies.push((204, String::new(), Vec::new()));
        // delta page + 410 expired
        replies.push(json_reply(
            200,
            json!({
                "value": [
                    { "id": "root-id", "name": "root", "root": {} },
                    { "id": "f-2", "name": "new.txt", "size": 10, "file": {}, "parentReference": { "id": "root-id" } },
                    { "id": "f-old", "deleted": { "state": "deleted" } }
                ],
                "@odata.deltaLink": format!("{base}me/drive/root/delta?token=t1")
            }),
        ));
        replies.push(json_reply(
            410,
            json!({ "error": { "code": "resyncRequired" } }),
        ));
        // delete
        replies.push((204, String::new(), Vec::new()));

        let server_task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0; 4096];
                loop {
                    let count = stream.read(&mut chunk).await.unwrap();
                    bytes.extend_from_slice(&chunk[..count]);
                    if let Some(pos) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&bytes[..pos]);
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|s| s.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= pos + 4 + length {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8_lossy(&bytes).into_owned());
                let head = format!(
                    "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
            requests
        });

        let client = OneDriveClient::connect_as(Owner::App, &base, "tok".into())
            .await
            .unwrap();
        let folder = client.create_folder(None, "Projects").await.unwrap();
        assert_eq!(folder.id, "dir-1");

        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("hello.txt");
        std::fs::write(&local, b"hello").unwrap();
        let uploaded = client
            .upload(Some("dir-1"), "hello.txt", &local, None)
            .await
            .unwrap();
        assert_eq!(uploaded.id, "f-1");

        let renamed = client.rename("f-1", "renamed.txt").await.unwrap();
        assert_eq!(renamed.name, "renamed.txt");

        client.copy("f-1", None, "copied.txt").await.unwrap();

        let link = client.create_link("f-1", false).await.unwrap();
        assert_eq!(link, "https://1drv.ms/u/s!abc");

        client
            .invite("f-1", "alice@example.com", true)
            .await
            .unwrap();
        client.unshare("f-1", "ALICE@EXAMPLE.COM").await.unwrap();

        let delta = client.delta_page(None).await.unwrap().unwrap();
        assert_eq!(delta.upserted.len(), 1);
        assert_eq!(delta.upserted[0].id, "f-2");
        assert_eq!(delta.deleted, vec!["f-old".to_string()]);
        assert!(delta.delta_link.is_some());

        let expired = client
            .delta_page(delta.delta_link.as_deref())
            .await
            .unwrap();
        assert!(expired.is_err());

        client.delete("f-1").await.unwrap();
        let reqs = server_task.await.unwrap();
        assert!(reqs[4].contains("bytes 0-4/5"));
        assert!(!reqs[4].to_lowercase().contains("authorization:"));
    }
}
