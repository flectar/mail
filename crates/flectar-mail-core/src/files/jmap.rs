//! RFC 8620 method envelopes with Stalwart's FileNode extension. The extension
//! is a draft: preserve unknown metadata and negotiate both permission shapes.
use super::{
    CollisionPolicy, FileNode, MAX_TRANSFER, PAGE_SIZE, err,
    transport::{Transport, expand, ordered_records},
    validate_name,
};
use crate::error::Result;
use crate::net::proxy::Owner;
use serde_json::{Value, json};
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

pub const CAPABILITY: &str = "urn:ietf:params:jmap:filenode";
const CORE: &str = "urn:ietf:params:jmap:core";
const SHARING: &str = "urn:ietf:params:jmap:principals";
const QUOTA: &str = "urn:ietf:params:jmap:quota";

#[derive(Clone, Debug)]
pub struct StorageAccount {
    pub id: String,
    pub name: String,
    pub read_only: bool,
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BrowseOptions {
    pub node_type: Option<String>,
    pub min_size: Option<u32>,
    pub max_size: Option<u32>,
    pub sort: String,
    pub descending: bool,
}
impl BrowseOptions {
    pub fn filtered(&self) -> bool {
        self.node_type.is_some() || self.min_size.is_some() || self.max_size.is_some()
    }
    pub fn apply_local(&self, nodes: &mut Vec<FileNode>) {
        nodes.retain(|n| {
            self.node_type
                .as_deref()
                .is_none_or(|t| (t == "directory") == n.is_directory())
                && self
                    .min_size
                    .is_none_or(|v| n.size.is_some_and(|s| s >= v as u64))
                && self
                    .max_size
                    .is_none_or(|v| n.size.is_some_and(|s| s <= v as u64))
        });
        nodes.sort_by(|a, b| {
            let order = match self.sort.as_str() {
                "size" => a.size.cmp(&b.size),
                "nodeType" => b.is_directory().cmp(&a.is_directory()),
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            }
            .then_with(|| a.id.cmp(&b.id));
            if self.descending {
                order.reverse()
            } else {
                order
            }
        });
    }
}
/// Finds `text` in a name. Some servers take brackets literally and others
/// don't, and there is no way to write a star, so `?` stands for all of these.
fn filename_pattern(text: &str) -> String {
    let text = text.nfc().collect::<String>();
    format!("*{}*", text.replace(['*', '?', '[', ']'], "?"))
}

/// Which names a server has for the properties of a node. Version 15 of the
/// draft changed them, and the capability tells since then which types of nodes
/// a server takes. The rest of the app knows only the names from before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    /// `nodeType`, which may be left out, and `type`.
    Early,
    /// `@type`, which may not, and `mediaType`.
    Typed,
}
const NODE_TYPES: [(&str, &str); 3] = [
    ("file", "File"),
    ("directory", "Directory"),
    ("symlink", "SymLink"),
];
impl Form {
    fn of(capability: &Value) -> Self {
        match capability["supportedNodeTypes"] {
            Value::Array(_) => Self::Typed,
            _ => Self::Early,
        }
    }
    fn node_type(self, ours: &str) -> &str {
        match NODE_TYPES.iter().find(|(early, _)| *early == ours) {
            Some((_, typed)) if self == Self::Typed => typed,
            _ => ours,
        }
    }
    /// Whether the node can be shared by itself. Since the types only a folder
    /// can, and what is in it goes along.
    fn shares(self, node: &FileNode) -> bool {
        self == Self::Early || node.is_directory()
    }
    /// A new node as the server wants it.
    fn created(self, node: &mut Value) {
        let kind = match node["nodeType"].take() {
            Value::String(kind) => kind,
            _ if node["blobId"].is_null() => "directory".into(),
            _ => "file".into(),
        };
        let Some(fields) = node.as_object_mut() else {
            return;
        };
        fields.remove("nodeType");
        match self {
            // The first servers knew no types: only a link has to name its own.
            Self::Early if kind != "symlink" => {}
            Self::Early => {
                fields.insert("nodeType".into(), json!(kind));
            }
            Self::Typed => {
                fields.insert("@type".into(), json!(self.node_type(&kind)));
                if kind != "file" {
                    fields.remove("blobId");
                }
            }
        }
        self.changed(node);
    }
    /// The changed properties of a node as the server wants them.
    fn changed(self, patch: &mut Value) {
        let Some(fields) = patch.as_object_mut() else {
            return;
        };
        if let Some(Value::String(name)) = fields.get_mut("name") {
            *name = name.nfc().collect();
        }
        if self == Self::Typed
            && let Some(media_type) = fields.remove("type")
        {
            fields.insert("mediaType".into(), media_type);
        }
    }
    /// A node of the server with the names the app knows.
    fn read(self, node: &mut Value) {
        let Some(fields) = node.as_object_mut() else {
            return;
        };
        if let Some(target) = fields.remove("target") {
            fields.insert("linkTarget".into(), target);
        }
        if self == Self::Early {
            return;
        }
        if let Some(Value::String(kind)) = fields.remove("@type") {
            let known = NODE_TYPES.iter().find(|(_, typed)| *typed == kind);
            let kind = known.map_or(kind.as_str(), |(early, _)| early);
            fields.insert("nodeType".into(), json!(kind));
        }
        if let Some(media_type) = fields.remove("mediaType") {
            fields.insert("type".into(), media_type);
        }
        // A file has the rights of its folder. Only the owner of the storage
        // sees one that is in no folder, and may do everything with it.
        if !fields.contains_key("myRights") && fields.get("parentId").is_none_or(Value::is_null) {
            fields.insert(
                "myRights".into(),
                json!({"mayRead":true,"mayRename":true,"mayDelete":true,"mayModifyContent":true}),
            );
        }
    }
}
pub struct FilePage {
    pub nodes: Vec<FileNode>,
    pub state: String,
    pub query_state: String,
    pub next_position: Option<usize>,
    /// How many items there are on all pages. Not known where some of what the
    /// server found is left out here.
    pub total: Option<usize>,
}
/// A change of this client found a storage in one state and left it in another,
/// as the server says (RFC 8620, section 5.3). It doesn't promise that nobody
/// else changed something in the moment between the two.
#[derive(Clone)]
pub struct StateMove {
    pub storage: String,
    pub from: String,
    pub to: String,
}
#[derive(Clone)]
pub struct FileClient {
    transport: Transport,
    session: Value,
    pub accounts: Vec<StorageAccount>,
    pub account_id: String,
    pub state: Option<String>,
    pub collision: CollisionPolicy,
    pub compare_case_insensitively: bool,
    /// What the changes made so far did to the state, oldest first.
    pub moves: Vec<StateMove>,
}
impl FileClient {
    /// Connect through the app's proxy.
    pub async fn connect(
        base: &str,
        user: &str,
        secret: &str,
        preferred: Option<&str>,
    ) -> Result<Self> {
        Self::connect_as(Owner::App, base, user, secret, preferred).await
    }

    /// Connect through the proxy of `owner`.
    pub async fn connect_as(
        owner: Owner,
        base: &str,
        user: &str,
        secret: &str,
        preferred: Option<&str>,
    ) -> Result<Self> {
        let transport = Transport::new(owner, base, user, secret)?;
        let session = transport
            .discover(&format!("{}/.well-known/jmap", base.trim_end_matches('/')))
            .await?;
        if session["capabilities"].get(CAPABILITY).is_none() {
            return Err(err(
                "This server does not advertise JMAP file storage. You can configure its WebDAV URL instead.",
            ));
        }
        let accounts = session["accounts"]
            .as_object()
            .ok_or_else(|| err("Invalid JMAP accounts."))?
            .iter()
            .filter(|(_, a)| a["accountCapabilities"].get(CAPABILITY).is_some())
            .map(|(id, a)| StorageAccount {
                id: id.clone(),
                name: a["name"].as_str().unwrap_or(id).into(),
                read_only: a["isReadOnly"].as_bool().unwrap_or(true),
            })
            .collect::<Vec<_>>();
        let selected = preferred
            .filter(|id| accounts.iter().any(|a| a.id == *id))
            .or_else(|| {
                session["primaryAccounts"][CAPABILITY]
                    .as_str()
                    .filter(|id| accounts.iter().any(|a| a.id == *id))
            })
            .or_else(|| accounts.first().map(|a| a.id.as_str()))
            .ok_or_else(|| err("No accessible file storage account."))?
            .to_owned();
        for key in ["apiUrl", "uploadUrl", "downloadUrl"] {
            let template = session[key]
                .as_str()
                .ok_or_else(|| err("Incomplete JMAP session."))?;
            let url = expand(
                template,
                &[
                    ("accountId", &selected),
                    ("blobId", "probe"),
                    ("name", "probe"),
                    ("type", "application/octet-stream"),
                ],
            )?;
            let _ = transport.request("GET", &url)?;
        }
        Ok(Self {
            transport,
            session,
            accounts,
            account_id: selected,
            state: None,
            collision: CollisionPolicy::Reject,
            compare_case_insensitively: false,
            moves: Vec::new(),
        })
    }
    pub fn capabilities(&self) -> &Value {
        &self.session["accounts"][&self.account_id]["accountCapabilities"][CAPABILITY]
    }
    pub fn can_create_root(&self) -> bool {
        self.capabilities()["mayCreateTopLevelFileNode"].as_bool() == Some(true)
            && !self.read_only()
    }
    pub fn read_only(&self) -> bool {
        self.accounts
            .iter()
            .find(|a| a.id == self.account_id)
            .is_none_or(|a| a.read_only)
    }
    pub fn modern(&self) -> bool {
        self.capabilities().get("forbiddenNameChars").is_some()
            || self.capabilities()["fileNodeQuerySortOptions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "nodeType"))
    }
    fn form(&self) -> Form {
        Form::of(self.capabilities())
    }
    pub fn select_account(&mut self, id: &str) -> Result<()> {
        if !self.accounts.iter().any(|a| a.id == id) {
            return Err(err("File account is no longer available."));
        }
        self.account_id = id.into();
        self.state = None;
        Ok(())
    }
    fn name(&self, name: &str) -> Result<()> {
        // In the form it is sent in, which can be shorter.
        let name = name.nfc().collect::<String>();
        let name = name.as_str();
        validate_name(name)?;
        let cap = self.capabilities();
        if name.len() as u64 > cap["maxSizeFileNodeName"].as_u64().unwrap_or(255)
            || cap["forbiddenNameChars"]
                .as_str()
                .is_some_and(|chars| name.chars().any(|c| chars.contains(c)))
            || cap["forbiddenNodeNames"].as_array().is_some_and(|names| {
                names
                    .iter()
                    .any(|n| n.as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)))
            })
        {
            return Err(err("The server does not allow this file name."));
        }
        Ok(())
    }
    /// Standard get/query/changes/queryChanges/set/copy envelopes share strict
    /// response correlation and per-object error handling, including HTTP 200 errors.
    async fn call(&self, method: &str, capability: &str, mut args: Value) -> Result<Value> {
        if self.session["capabilities"].get(capability).is_none() {
            return Err(err("The server does not advertise this capability."));
        }
        let account = if capability == SHARING {
            self.session["primaryAccounts"][SHARING]
                .as_str()
                .ok_or_else(|| err("No personal sharing account is available."))?
        } else if self.session["accounts"][&self.account_id]["accountCapabilities"]
            .get(capability)
            .is_some()
        {
            self.account_id.as_str()
        } else if capability == CAPABILITY {
            return Err(err("File storage account is no longer available."));
        } else {
            self.session["primaryAccounts"][capability]
                .as_str()
                .or_else(|| {
                    self.session["accounts"].as_object().and_then(|accounts| {
                        accounts
                            .iter()
                            .find(|(_, a)| a["accountCapabilities"].get(capability).is_some())
                            .map(|(id, _)| id.as_str())
                    })
                })
                .ok_or_else(|| err("No account advertises this capability."))?
        };
        args["accountId"] = json!(account);
        let api = self.session["apiUrl"]
            .as_str()
            .ok_or_else(|| err("Missing JMAP API URL."))?;
        let response =
            self.transport
                .json(self.transport.request("POST", api)?.json(
                    &json!({"using":[CORE,capability],"methodCalls":[[method,args,"files"]]}),
                ))
                .await?;
        method_result(&response, method, account)
    }
    pub async fn get(&self, ids: &[String]) -> Result<Value> {
        let mut result = self
            .call("FileNode/get", CAPABILITY, json!({"ids":ids}))
            .await?;
        for node in result["list"].as_array_mut().into_iter().flatten() {
            self.form().read(node);
        }
        Ok(result)
    }
    pub async fn query(&self, filter: Value, position: usize, sort: Value) -> Result<Value> {
        self.call("FileNode/query",CAPABILITY,json!({"filter":filter,"position":position,"limit":PAGE_SIZE,"sort":sort,"calculateTotal":true})).await
    }
    pub async fn list(
        &mut self,
        parent: Option<&str>,
        text: &str,
        position: usize,
    ) -> Result<FilePage> {
        self.list_filtered(parent, text, position, None, &BrowseOptions::default())
            .await
    }
    pub async fn list_all(&mut self, position: usize) -> Result<FilePage> {
        self.list_filtered(
            None,
            "",
            position,
            Some(json!({})),
            &BrowseOptions::default(),
        )
        .await
    }
    pub async fn list_options(
        &mut self,
        parent: Option<&str>,
        text: &str,
        position: usize,
        options: &BrowseOptions,
    ) -> Result<FilePage> {
        self.list_filtered(parent, text, position, None, options)
            .await
    }
    async fn list_filtered(
        &mut self,
        parent: Option<&str>,
        text: &str,
        position: usize,
        override_filter: Option<Value>,
        options: &BrowseOptions,
    ) -> Result<FilePage> {
        let mut filter = if text.is_empty() {
            match parent {
                Some(id) => json!({"parentId":id}),
                None => {
                    if self.modern() {
                        json!({"isTopLevel":true})
                    } else {
                        json!({"hasParentId":false})
                    }
                }
            }
        } else {
            json!({"nameMatch":filename_pattern(text)})
        };
        if !text.is_empty()
            && let Some(id) = parent
        {
            filter["ancestorId"] = json!(id);
        }
        if let Some(kind) = &options.node_type {
            filter["nodeType"] = json!(self.form().node_type(kind));
        }
        if let Some(min) = options.min_size {
            filter["minSize"] = json!(min);
        }
        if let Some(max) = options.max_size {
            // A file of just this size is wanted too, which the draft leaves
            // out and some servers count in.
            filter["maxSize"] = json!(u64::from(max) + 1);
        }
        if let Some(value) = override_filter {
            filter = value;
        }
        let supported = self.capabilities()["fileNodeQuerySortOptions"].as_array();
        let property = if options.sort.is_empty() {
            "name"
        } else {
            &options.sort
        };
        let sort = if supported.is_some_and(|a| a.iter().any(|v| v == property)) {
            json!([{"property":property,"isAscending":!options.descending}])
        } else {
            json!([])
        };
        let query = self.query(filter, position, sort).await?;
        let ids: Vec<String> = serde_json::from_value(query["ids"].clone())?;
        if ids.len() > PAGE_SIZE {
            return Err(err("File server exceeded the requested page limit."));
        }
        let max_get = self.session["capabilities"][CORE]["maxObjectsInGet"]
            .as_u64()
            .unwrap_or(100)
            .clamp(1, 100) as usize;
        let mut nodes = Vec::new();
        let mut state = None;
        // Read a state even for an empty folder so create uses a fresh precondition.
        let chunks = if ids.is_empty() {
            vec![&ids[..]]
        } else {
            ids.chunks(max_get).collect()
        };
        for ids in chunks {
            let result = self.get(ids).await?;
            let current = result["state"]
                .as_str()
                .ok_or_else(|| err("Missing FileNode state."))?
                .to_owned();
            if state.as_ref().is_some_and(|s| s != &current) {
                return Err(err("Storage changed while loading. Refresh to try again."));
            }
            state = Some(current);
            nodes.extend(ordered_records(
                ids,
                serde_json::from_value::<Vec<FileNode>>(result["list"].clone())?,
                |node| &node.id,
            )?);
        }
        // What was asked for was wider than this.
        let by_pattern = text.contains(['*', '?', '[', ']']);
        if let Some(max) = options.max_size {
            nodes.retain(|node| node.size.is_none_or(|size| size <= u64::from(max)));
        }
        if by_pattern {
            let text = text.nfc().collect::<String>().to_lowercase();
            nodes.retain(|node| node.name.to_lowercase().contains(&text));
        }
        let mut ancestors = std::collections::HashMap::<String, FileNode>::new();
        for node in &nodes {
            ancestors.insert(node.id.clone(), node.clone());
        }
        for node in &mut nodes {
            let mut parent = node.parent_id.clone();
            let mut seen = std::collections::HashSet::new();
            while let Some(id) = parent {
                if !seen.insert(id.clone()) || seen.len() > 64 {
                    return Err(err("Invalid FileNode ancestor hierarchy."));
                }
                if !ancestors.contains_key(&id) {
                    let result = self.get(std::slice::from_ref(&id)).await?;
                    if result["state"].as_str() != state.as_deref() {
                        return Err(err("Storage changed while resolving permissions. Refresh."));
                    }
                    let Some(value) = result["list"].as_array().and_then(|a| a.first()) else {
                        break;
                    };
                    ancestors.insert(id.clone(), serde_json::from_value(value.clone())?);
                }
                let ancestor = &ancestors[&id];
                node.my_rights.inherit(&ancestor.my_rights);
                parent = ancestor.parent_id.clone();
            }
            node.my_rights.may_share &= self.form().shares(node);
        }
        self.state = state;
        let total = query["total"].as_u64().map(|n| n as usize);
        let next = position + ids.len();
        Ok(FilePage {
            nodes,
            state: self.state.clone().unwrap_or_default(),
            query_state: query["queryState"].as_str().unwrap_or_default().into(),
            next_position: (!ids.is_empty() && total.map_or(ids.len() == PAGE_SIZE, |n| next < n))
                .then_some(next),
            total: total.filter(|_| options.max_size.is_none() && !by_pattern),
        })
    }
    /// RFC 8620 EventSource is a wake-up hint. Durable /changes and periodic
    /// reconciliation remain authoritative after disconnects or missed events.
    pub async fn wait_for_change(&self) -> Result<()> {
        use futures::StreamExt;
        let template = self.session["eventSourceUrl"]
            .as_str()
            .ok_or_else(|| err("File push is not advertised."))?;
        let url = expand(
            template,
            &[
                ("types", "FileNode"),
                ("closeafter", "state"),
                ("ping", "30"),
            ],
        )?;
        let response = self
            .transport
            .send(
                self.transport
                    .request("GET", &url)?
                    .header("Accept", "text/event-stream"),
            )
            .await?;
        if !response
            .headers()
            .get("Content-Type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"))
        {
            return Err(err("Invalid file push response."));
        }
        let mut stream = response.bytes_stream();
        let mut line = Vec::new();
        while let Some(chunk) = stream.next().await {
            for byte in chunk.map_err(|_| err("File push disconnected."))? {
                if byte == b'\n' {
                    let text = String::from_utf8_lossy(&line);
                    if let Some(data) = text.trim_end().strip_prefix("data:")
                        && let Ok(event) = serde_json::from_str::<Value>(data.trim())
                        && event["@type"] == "StateChange"
                        && event["changed"]
                            .as_object()
                            .is_some_and(|a| a.values().any(|v| v.get("FileNode").is_some()))
                    {
                        return Ok(());
                    }
                    line.clear();
                } else {
                    if line.len() >= 64 * 1024 {
                        return Err(err("File push event exceeds the metadata limit."));
                    }
                    line.push(byte);
                }
            }
        }
        Err(err("File push disconnected."))
    }
    pub async fn changes(&self, since: &str) -> Result<Value> {
        self.call(
            "FileNode/changes",
            CAPABILITY,
            json!({"sinceState":since,"maxChanges":1000}),
        )
        .await
    }
    pub async fn query_changes(&self, since: &str, filter: Value, sort: Value) -> Result<Value> {
        self.call(
            "FileNode/queryChanges",
            CAPABILITY,
            json!({"sinceQueryState":since,"filter":filter,"sort":sort,"maxChanges":1000}),
        )
        .await
    }
    pub(crate) async fn rights(&self, id: &str) -> Result<super::Rights> {
        let mut rights = super::Rights::default();
        let mut shares = true;
        let mut next = Some(id.to_owned());
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = next {
            if !seen.insert(id.clone()) || seen.len() > 64 {
                return Err(err("Invalid file hierarchy."));
            }
            let result = self.get(&[id]).await?;
            if result["state"].as_str() != self.state.as_deref() {
                return Err(err("Storage changed. Refresh before editing files."));
            }
            let Some(value) = result["list"].as_array().and_then(|a| a.first()) else {
                if seen.len() > 1 {
                    break;
                } // A shared node need not expose its ancestors.
                return Err(err("File no longer exists."));
            };
            let node: FileNode = serde_json::from_value(value.clone())?;
            rights.inherit(&node.my_rights);
            if seen.len() == 1 {
                shares = self.form().shares(&node);
            }
            next = node.parent_id;
        }
        rights.may_share &= shares;
        Ok(rights)
    }
    async fn require_destination(&self, parent: Option<&str>) -> Result<()> {
        let allowed = match parent {
            Some(parent) => self.rights(parent).await?.add(),
            None => self.can_create_root(),
        };
        if !allowed {
            return Err(err("You cannot create files in this folder."));
        }
        Ok(())
    }
    async fn validate_set_rights(&self, args: &Value) -> Result<()> {
        if let Some(create) = args["create"].as_object() {
            for node in create.values() {
                self.name(
                    node["name"]
                        .as_str()
                        .ok_or_else(|| err("File name is required."))?,
                )?;
                let parent = node["parentId"].as_str();
                if let Some(reference) = parent.and_then(|s| s.strip_prefix('#')) {
                    if !create.contains_key(reference) {
                        return Err(err("Unknown parent creation reference."));
                    }
                } else {
                    self.require_destination(parent).await?;
                }
            }
        }
        if let Some(update) = args["update"].as_object() {
            for (id, patch) in update {
                let rights = self.rights(id).await?;
                for (key, _) in patch
                    .as_object()
                    .ok_or_else(|| err("Invalid file patch."))?
                {
                    let allowed = match key.split('/').next().unwrap_or("") {
                        "shareWith" => rights.may_share,
                        "name" | "parentId" => rights.rename(),
                        "isSubscribed" => rights.may_read,
                        _ => rights.modify(),
                    };
                    if !allowed {
                        return Err(err("You do not have permission to change this file."));
                    }
                }
                if patch.get("parentId").is_some() {
                    self.require_destination(patch["parentId"].as_str()).await?;
                }
            }
        }
        if let Some(destroy) = args["destroy"].as_array() {
            for id in destroy {
                if !self
                    .rights(id.as_str().ok_or_else(|| err("Invalid file ID."))?)
                    .await?
                    .delete()
                {
                    return Err(err("You cannot delete this file."));
                }
            }
        }
        Ok(())
    }
    pub async fn set(&mut self, mut args: Value) -> Result<Value> {
        if self.read_only() {
            return Err(err("This storage account is read-only."));
        }
        self.validate_set_rights(&args).await?;
        let state = self
            .state
            .as_ref()
            .ok_or_else(|| err("Refresh storage before changing files."))?;
        args["ifInState"] = json!(state);
        let policy = self.on_exists(&args).await?;
        if !policy.is_null() {
            args["onExists"] = policy;
        }
        let form = self.form();
        for node in args["create"].as_object_mut().into_iter().flatten() {
            form.created(node.1);
        }
        for patch in args["update"].as_object_mut().into_iter().flatten() {
            form.changed(patch.1);
        }
        args["compareCaseInsensitively"] = json!(self.compare_case_insensitively);
        let result = self.call("FileNode/set", CAPABILITY, args).await?;
        self.moved(&result);
        Ok(result)
    }
    /// What the server shall do when a name is taken. Version 19 of the draft
    /// took "newest" out, along with the list of forbidden names, so a server
    /// without that list is told to replace a file only if an older one was
    /// found. It can take two names for the same that the app doesn't, and then
    /// it refuses the change.
    async fn on_exists(&self, args: &Value) -> Result<Value> {
        if matches!(self.collision, CollisionPolicy::Reject) {
            return Ok(Value::Null);
        }
        if !matches!(self.collision, CollisionPolicy::Newest)
            || self.form() == Form::Early
            || self.capabilities().get("forbiddenNodeNames").is_some()
        {
            return Ok(json!(self.collision));
        }
        let mut policy = Value::Null;
        let created = args["create"].as_object().into_iter().flatten();
        let updated = args["update"].as_object().into_iter().flatten();
        for (id, new, exists) in created
            .map(|(id, new)| (id, new, false))
            .chain(updated.map(|(id, new)| (id, new, true)))
        {
            let mut new = new.clone();
            if exists {
                if new.get("name").is_none() && new.get("parentId").is_none() {
                    continue;
                }
                let result = self.get(std::slice::from_ref(id)).await?;
                for key in ["name", "parentId", "modified"] {
                    if new.get(key).is_none() {
                        new[key] = result["list"][0][key].clone();
                    }
                }
            }
            // Nothing can be in a folder that is only being made.
            let parent = new["parentId"].as_str();
            if parent.is_some_and(|parent| parent.starts_with('#')) {
                continue;
            }
            let name = new["name"].as_str().unwrap_or_default();
            let name = name.nfc().collect::<String>();
            let pattern = name.replace(['*', '?', '[', ']'], "?");
            let filter = match parent {
                Some(parent) => json!({"parentId":parent,"nameMatch":pattern}),
                None => json!({"isTopLevel":true,"nameMatch":pattern}),
            };
            let found = self.query(filter, 0, json!([])).await?;
            let ids: Vec<String> = serde_json::from_value(found["ids"].clone())?;
            let any_case = self.compare_case_insensitively
                || self.capabilities()["caseInsensitiveNames"] == true;
            let date = |node: &Value| {
                let date = node["modified"].as_str()?;
                chrono::DateTime::parse_from_rfc3339(date).ok()
            };
            // Without a date the server gives it the time of this change.
            let ours = date(&new).unwrap_or_else(|| chrono::Utc::now().into());
            for node in self.get(&ids).await?["list"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let taken = node["name"].as_str().unwrap_or_default();
                let same = taken == name || any_case && taken.to_lowercase() == name.to_lowercase();
                if !same || exists && node["id"] == **id {
                    continue;
                }
                if date(node).is_none_or(|theirs| theirs >= ours) {
                    return Ok(Value::Null);
                }
                policy = json!(CollisionPolicy::Replace);
            }
        }
        Ok(policy)
    }
    /// Goes on from the state a change left the storage in.
    fn moved(&mut self, result: &Value) {
        self.state = result["newState"].as_str().map(str::to_owned);
        if let (Some(from), Some(to)) = (result["oldState"].as_str(), &self.state) {
            self.moves.push(StateMove {
                storage: self.account_id.clone(),
                from: from.into(),
                to: to.clone(),
            });
        }
    }
    pub async fn create_folder(&mut self, parent: Option<&str>, name: &str) -> Result<Value> {
        self.name(name)?;
        self.set(json!({"create":{"new":{"name":name,"parentId":parent,"blobId":null}}}))
            .await
    }
    pub async fn update(&mut self, id: &str, patch: Value) -> Result<Value> {
        if let Some(name) = patch.get("name").and_then(Value::as_str) {
            self.name(name)?;
        }
        self.set(json!({"update":{id:patch}})).await
    }
    pub async fn delete(&mut self, id: &str, recursive: bool) -> Result<Value> {
        self.set(json!({"destroy":[id],"onDestroyRemoveChildren":recursive}))
            .await
    }
    /// RFC 8620 /copy is cross-account. Within one account, create nodes
    /// referencing existing blobs; creation references preserve the hierarchy.
    pub async fn copy(&mut self, id: &str, parent: Option<&str>, name: &str) -> Result<Value> {
        self.name(name)?;
        let state = self
            .state
            .clone()
            .ok_or_else(|| err("Refresh before copying files."))?;
        let source = self.get(&[id.to_owned()]).await?;
        if source["state"] != state {
            return Err(err("Storage changed. Refresh before copying."));
        }
        let root: FileNode = serde_json::from_value(
            source["list"]
                .as_array()
                .and_then(|a| a.first())
                .ok_or_else(|| err("Source file no longer exists."))?
                .clone(),
        )?;
        let limit = self.session["capabilities"][CORE]["maxObjectsInSet"]
            .as_u64()
            .unwrap_or(100)
            .min(10000) as usize;
        let mut nodes = vec![root];
        let mut index = 0;
        while index < nodes.len() {
            if nodes[index].is_directory() {
                let mut position = 0;
                loop {
                    let page = self.list(Some(&nodes[index].id), "", position).await?;
                    if page.state != state {
                        self.state = Some(state);
                        return Err(err("Storage changed. Refresh before copying."));
                    }
                    if nodes.len() + page.nodes.len() > limit {
                        return Err(err(
                            "This folder exceeds the server's batch copy limit. Copy smaller subfolders.",
                        ));
                    }
                    nodes.extend(page.nodes);
                    if let Some(next) = page.next_position {
                        position = next;
                    } else {
                        break;
                    }
                }
            }
            index += 1;
        }
        if parent.is_some_and(|parent| nodes.iter().any(|n| n.id == parent)) {
            return Err(err("A folder cannot be copied into itself."));
        }
        let ids = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id.clone(), format!("copy{i}")))
            .collect::<std::collections::HashMap<_, _>>();
        let mut create = serde_json::Map::new();
        for (index, node) in nodes.iter().enumerate() {
            let parent_id = if index == 0 {
                parent.map(str::to_owned)
            } else {
                node.parent_id
                    .as_ref()
                    .and_then(|id| ids.get(id))
                    .map(|id| format!("#{id}"))
            };
            let mut value = json!({"name":if index==0 {name} else {&node.name},"parentId":parent_id,"blobId":node.blob_id});
            value["nodeType"] = json!(node.node_type);
            if let Some(target) = &node.link_target {
                value["target"] = json!(target);
            } else if !node.is_directory() {
                value["type"] = json!(node.media_type);
                value["executable"] = json!(node.executable);
            }
            // Same-account copies use /set, so preserve source timestamps
            // explicitly. Otherwise Keep newest would compare a fresh default
            // timestamp and could replace a newer destination with older data.
            for (property, date) in [
                ("created", &node.created),
                ("modified", &node.modified),
                ("accessed", &node.accessed),
            ] {
                if let Some(date) = date {
                    value[property] = json!(date);
                }
            }
            if matches!(self.collision, CollisionPolicy::Newest) && node.modified.is_none() {
                return Err(err(
                    "Source modification time is unavailable for Keep newest.",
                ));
            }
            create.insert(format!("copy{index}"), value);
        }
        self.state = Some(state);
        self.set(json!({"create":create})).await
    }
    pub async fn copy_from_account(
        &mut self,
        from_account: &str,
        from_state: &str,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<Value> {
        self.name(name)?;
        self.require_destination(parent).await?;
        if from_account == self.account_id {
            return self.copy(id, parent, name).await;
        }
        if self.read_only() {
            return Err(err("This storage account is read-only."));
        }
        let mut source = self.clone();
        source.select_account(from_account)?;
        source.state = Some(from_state.into());
        let root = source.get(&[id.into()]).await?;
        if root["state"].as_str() != Some(from_state) {
            return Err(err("Source storage changed. Refresh before copying."));
        }
        let node: FileNode = serde_json::from_value(
            root["list"]
                .as_array()
                .and_then(|a| a.first())
                .ok_or_else(|| err("Source file was not found."))?
                .clone(),
        )?;
        let mut nodes = vec![node];
        let mut seen = std::collections::HashSet::from([id.to_owned()]);
        let mut index = 0;
        // Gather and validate the source before changing the destination.
        while index < nodes.len() {
            self.name(&nodes[index].name)?;
            if matches!(self.collision, CollisionPolicy::Newest) && nodes[index].modified.is_none()
            {
                return Err(err(
                    "Source modification time is unavailable for Keep newest.",
                ));
            }
            if nodes[index].is_directory() {
                let mut position = 0;
                loop {
                    let page = source.list(Some(&nodes[index].id), "", position).await?;
                    if page.state != from_state {
                        return Err(err("Source storage changed. Refresh before copying."));
                    }
                    if nodes.len() + page.nodes.len() > 1000 {
                        return Err(err(
                            "Copy at most 1,000 nodes between storage spaces at once.",
                        ));
                    }
                    for node in page.nodes {
                        if !seen.insert(node.id.clone()) {
                            return Err(err("Invalid source file hierarchy."));
                        }
                        nodes.push(node);
                    }
                    match page.next_position {
                        Some(next) => position = next,
                        None => break,
                    }
                }
            }
            index += 1;
        }
        let mut created = serde_json::Map::new();
        let initial_state = self
            .state
            .clone()
            .ok_or_else(|| err("Refresh before copying files."))?;
        for (index, node) in nodes.iter().enumerate() {
            let destination_parent = if index == 0 {
                parent.map(str::to_owned)
            } else {
                Some(
                    created
                        .get(node.parent_id.as_deref().unwrap_or(""))
                        .and_then(|v: &Value| v["id"].as_str())
                        .ok_or_else(|| err("Copied parent folder is missing."))?
                        .to_owned(),
                )
            };
            let name = if index == 0 { name } else { &node.name };
            let mut new = json!({"name":name,"parentId":destination_parent});
            // Some servers copy all that is in a folder along with it, and
            // others the folder alone. So the folders are made here, and only
            // what is in them is copied.
            let (key, result) = if node.is_directory() {
                for (property, date) in [("created", &node.created), ("modified", &node.modified)] {
                    if let Some(date) = date {
                        new[property] = json!(date);
                    }
                }
                ("new", self.set(json!({"create":{"new":new}})).await)
            } else {
                // The early servers know the file by the entry's key alone.
                if self.form() == Form::Typed {
                    new["id"] = json!(node.id);
                }
                (
                    node.id.as_str(),
                    self.copy_file(from_account, from_state, node, new).await,
                )
            };
            let result = result.map_err(|e| {
                err(format!(
                    "Copy stopped after {} items: {e}. Refresh the destination before retrying.",
                    created.len()
                ))
            })?;
            let value = result["created"][key].clone();
            if value["id"].as_str().is_none() {
                return Err(err(
                    "Copy response omitted the new file ID. Refresh before retrying.",
                ));
            }
            created.insert(node.id.clone(), value);
        }
        Ok(
            json!({"accountId":self.account_id,"fromAccountId":from_account,"oldState":initial_state,"newState":self.state,"created":created}),
        )
    }
    /// Copies one file from another storage, as `new` says.
    async fn copy_file(
        &mut self,
        from_account: &str,
        from_state: &str,
        node: &FileNode,
        mut new: Value,
    ) -> Result<Value> {
        let mut dated = new.clone();
        dated["modified"] = json!(node.modified);
        let policy = self.on_exists(&json!({"create":{"new":dated}})).await?;
        self.form().changed(&mut new);
        // Stalwart indexes the create map by source ID.
        let args = json!({
            "fromAccountId": from_account, "ifFromInState": from_state, "ifInState": self.state,
            "create": {&node.id: new}, "onSuccessDestroyOriginal": false, "onExists": policy,
            "compareCaseInsensitively": self.compare_case_insensitively,
        });
        let result = self.call("FileNode/copy", CAPABILITY, args).await?;
        self.moved(&result);
        Ok(result)
    }

    pub async fn upload(
        &mut self,
        parent: Option<&str>,
        name: &str,
        path: &Path,
        replace: Option<&str>,
    ) -> Result<Value> {
        self.name(name)?;
        let limit = self.session["capabilities"][CORE]["maxSizeUpload"]
            .as_u64()
            .unwrap_or(MAX_TRANSFER as u64)
            .min(MAX_TRANSFER as u64) as usize;
        let (data, length) = super::upload_body(path, limit).await?;
        let url = expand(
            self.session["uploadUrl"]
                .as_str()
                .ok_or_else(|| err("Missing upload URL."))?,
            &[("accountId", &self.account_id)],
        )?;
        let uploaded = self
            .transport
            .json(
                self.transport
                    .request("POST", &url)?
                    .header("Content-Length", length)
                    .header("Content-Type", crate::queue::mime_guess_from_name(name))
                    .body(data),
            )
            .await?;
        if uploaded["accountId"] != self.account_id {
            return Err(err("Upload account mismatch."));
        }
        let blob = uploaded["blobId"]
            .as_str()
            .ok_or_else(|| err("Upload did not return a blob."))?;
        let mut value = json!({"blobId":blob,"type":uploaded["type"].as_str().unwrap_or("application/octet-stream"),"modified":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs,true)});
        if let Some(id) = replace {
            self.update(id, value).await
        } else {
            value["name"] = json!(name);
            value["parentId"] = json!(parent);
            self.set(json!({"create":{"new":value}})).await
        }
    }
    async fn download_response(&self, node: &FileNode) -> Result<reqwest::Response> {
        let blob = node
            .blob_id
            .as_deref()
            .ok_or_else(|| err("Folders cannot be downloaded as individual files."))?;
        let url = expand(
            self.session["downloadUrl"]
                .as_str()
                .ok_or_else(|| err("Missing download URL."))?,
            &[
                ("accountId", &self.account_id),
                ("blobId", blob),
                ("name", &node.name),
                (
                    "type",
                    node.media_type
                        .as_deref()
                        .unwrap_or("application/octet-stream"),
                ),
            ],
        )?;
        self.transport
            .send(self.transport.request("GET", &url)?)
            .await
    }
    pub async fn download(&self, node: &FileNode) -> Result<Vec<u8>> {
        crate::http_body::bytes(
            self.download_response(node).await?,
            MAX_TRANSFER,
            "File download",
        )
        .await
    }
    pub async fn preview(&self, node: &FileNode) -> Result<Vec<u8>> {
        crate::http_body::bytes(
            self.download_response(node).await?,
            16 * 1024 * 1024,
            "File preview",
        )
        .await
    }
    pub async fn download_to(&self, node: &FileNode, destination: &Path) -> Result<()> {
        super::save_response(destination, self.download_response(node).await?).await
    }
    pub async fn quota(&self) -> Result<Value> {
        self.call("Quota/get", QUOTA, json!({"ids":null})).await
    }
    pub async fn principals(&self, text: &str) -> Result<Value> {
        self.call(
            "Principal/query",
            SHARING,
            json!({"filter":{"text":text},"limit":100}),
        )
        .await
    }
    pub async fn resolve_principal(&self, recipient: &str) -> Result<String> {
        if !recipient.contains('@') {
            return Ok(recipient.into());
        }
        let result = self.principals(recipient).await?;
        let ids = result["ids"]
            .as_array()
            .ok_or_else(|| err("Invalid principal lookup."))?;
        let result = self
            .call("Principal/get", SHARING, json!({"ids":ids}))
            .await?;
        let matches = result["list"]
            .as_array()
            .ok_or_else(|| err("Invalid principal lookup."))?
            .iter()
            .filter(|p| {
                p["email"]
                    .as_str()
                    .is_some_and(|email| email.eq_ignore_ascii_case(recipient))
            })
            .filter_map(|p| p["id"].as_str())
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(err(
                "The recipient could not be uniquely identified. Use their principal ID if directory lookup is disabled.",
            ));
        }
        Ok(matches[0].into())
    }
    pub async fn dismiss_share_notifications(&self, ids: &[String], state: &str) -> Result<Value> {
        if ids.len() > 100 {
            return Err(err("Too many sharing notifications."));
        }
        self.call(
            "ShareNotification/set",
            SHARING,
            json!({"ifInState":state,"destroy":ids}),
        )
        .await
    }
    pub async fn share_notifications(&self) -> Result<Value> {
        {
            let query = self.call("ShareNotification/query", SHARING, json!({"filter":{"objectType":"FileNode"},"sort":[{"property":"created","isAscending":false}],"limit":100})).await?;
            self.call(
                "ShareNotification/get",
                SHARING,
                json!({"ids":query["ids"]}),
            )
            .await
        }
    }
}
fn method_result(response: &Value, method: &str, account: &str) -> Result<Value> {
    let calls = response["methodResponses"]
        .as_array()
        .ok_or_else(|| err("Invalid JMAP response."))?;
    let call = calls
        .iter()
        .find(|c| c[2] == "files")
        .ok_or_else(|| err("Missing JMAP method response."))?;
    if call[0] == "error" {
        return Err(err(format!(
            "File operation failed: {}",
            call[1]["type"].as_str().unwrap_or("unknown error")
        )));
    }
    if call[0] != method || call[1]["accountId"] != account {
        return Err(err("JMAP response did not match the request."));
    }
    for key in ["notCreated", "notUpdated", "notDestroyed"] {
        if let Some(errors) = call[1][key].as_object().filter(|e| !e.is_empty()) {
            let kinds = errors
                .values()
                .filter_map(|v| v["type"].as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(err(format!(
                "Some file operations failed ({kinds}). Refresh to inspect completed changes before retrying."
            )));
        }
    }
    Ok(call[1].clone())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_success_status_with_method_or_object_errors() {
        for value in [
            json!({"methodResponses":[["error",{"type":"stateMismatch"},"files"]]}),
            json!({"methodResponses":[["FileNode/set",{"accountId":"a","notUpdated":{"x":{"type":"forbidden"}}},"files"]]}),
            json!({"methodResponses":[["FileNode/set",{"accountId":"other"},"files"]]}),
        ] {
            assert!(method_result(&value, "FileNode/set", "a").is_err());
        }
    }
    #[test]
    fn opaque_template_values_are_encoded() {
        let url = expand(
            "https://example.org/{accountId}/{blobId}/{name}?type={type}",
            &[
                ("accountId", "a/b"),
                ("blobId", "#?"),
                ("name", "a b.pdf"),
                ("type", "text/plain"),
            ],
        )
        .unwrap();
        assert_eq!(
            url,
            "https://example.org/a%2Fb/%23%3F/a%20b.pdf?type=text%2Fplain"
        );
    }
}
