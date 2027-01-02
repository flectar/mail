//! Protocol-independent file workspace, owned by the core. Native hosts only
//! choose paths, render previews and dispatch commands; no Slint dependency.
use super::{self as files, AttachmentFile, ConnectionSettings, FileClient, FileNode, PAGE_SIZE};
use crate::Core;
use serde_json::json;
use std::path::{Path, PathBuf};
type Result<T> = std::result::Result<T, String>;
/// How long a change asks for further pages of the list after it.
const LOADING_ON: std::time::Duration = std::time::Duration::from_secs(10);
pub enum Output {
    Operations(Vec<super::store::Operation>),
    Status(Status),
    Preview(Preview),
    /// OneDrive is still connected: this many waiting changes would be
    /// dropped, so the user is asked first.
    Waiting(u32),
}
/// What a finished action says. The host words it in the UI language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing, which clears what was said before.
    Quiet,
    /// How many mail attachments the list has.
    Attachments(usize),
    /// How many items a WebDAV folder has. Its search covers that folder
    /// alone.
    FolderItems(usize),
    /// How many items the list has.
    Items(usize),
    /// A change made offline waits as this operation, in Transfers.
    Queued(i64),
    /// How many cached text attachments search now covers.
    Indexed(usize),
    /// A file kept offline may leave the cache again.
    OfflineCopyReleased,
    AvailableOffline,
    Downloaded,
    FolderCreated,
    Uploaded,
    /// A file was copied to another storage space.
    CopiedToSpace,
    Updated,
    /// A change was made, but the list couldn't be read after it.
    ListNotRead,
    /// A link to the file, which opens it for anyone who has it.
    LinkCreated(String),
}
pub enum Preview {
    /// What the host writes out in its own language.
    Described(Description),
    /// A file's bytes, its declared media type and its name. The host decides
    /// from the type and name, never from the bytes alone, how to show it.
    Data {
        data: Vec<u8>,
        media: String,
        name: String,
    },
}
/// A preview the host writes out in its own language.
pub enum Description {
    /// What the storage says about a file or an attachment, and a WebDAV
    /// file's own properties as its server described them.
    Details {
        entry: Box<Entry>,
        properties: Option<String>,
    },
    /// Changes to who may use which files, as the server reported them.
    Notifications(Vec<SharingChange>),
    /// The file is too large to preview.
    TooLarge,
}
/// A change to who may use a file.
pub struct SharingChange {
    /// The file's name, where the server gives it.
    pub name: Option<String>,
    /// Who changed it.
    pub changed_by: String,
    /// When, as the server wrote it.
    pub created: String,
    /// Access was taken away rather than changed.
    pub access_removed: bool,
}
#[derive(Clone)]
pub enum Entry {
    Attachment(AttachmentFile),
    Remote(FileNode),
}
/// The row the user chose. An action goes to its file or, when another file
/// has taken the row's place, to none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub index: usize,
    /// What `FilesService::identity` says of the file.
    pub identity: String,
}
#[derive(Default)]
pub struct FilesService {
    pub browse: super::jmap::BrowseOptions,
    pub collision: super::CollisionPolicy,
    pub case_insensitive: bool,
    pub offline: bool,
    pub cached_space: Option<i64>,
    pub cached_spaces: Vec<(i64, String, String)>,
    pub accounts: Vec<(i64, String)>,
    pub account: usize,
    /// The account has a OneDrive that Files can open, connected or not.
    pub account_is_microsoft: bool,
    pub settings: ConnectionSettings,
    pub attachments: bool,
    pub server_attachments: bool,
    pub mail_search: Option<super::mail_search::MailSearch>,
    pub client: Option<FileClient>,
    pub history: Vec<FileNode>,
    pub entries: Vec<Entry>,
    pub query: String,
    pub next: Option<usize>,
    /// How many items the whole list has, where the storage says it.
    pub total: Option<usize>,
    pub next_link: Option<String>,
    pub before: Option<i64>,
    /// What the list was read from: a search's or a folder's state, or where
    /// the changes after it start in a OneDrive.
    pub query_state: Option<String>,
    pub can_create: bool,
    /// A note about the storage, such as working offline.
    pub quota: String,
    /// The storage's bytes in use and its size, when the server tells them.
    pub quota_used: Option<u64>,
    pub quota_total: Option<u64>,
    pub notification_ids: Vec<String>,
    pub notification_state: Option<String>,
    /// The file the last action moved, as it was before and as it is now, where
    /// the storage takes it for another one: WebDAV knows a file by its path.
    pub moved: Option<(String, String)>,
}
impl FilesService {
    pub fn account_id(&self) -> Option<i64> {
        self.account
            .checked_sub(1)
            .and_then(|i| self.accounts.get(i))
            .map(|a| a.0)
    }
    pub fn parent(&self) -> Option<String> {
        self.history.last().map(|n| n.place().to_owned())
    }
    /// What tells `entry` from every other file of every account and storage.
    pub fn identity(&self, entry: &Entry) -> String {
        match entry {
            Entry::Attachment(a) => match &a.remote {
                Some(remote) => format!(
                    "mail:{}:{}:{}:{}",
                    a.account_id, remote.account, remote.email, remote.blob
                ),
                None => format!("cached:{}:{}", a.account_id, a.id),
            },
            Entry::Remote(node) => format!(
                "storage:{}:{}:{}:{}",
                self.account_id().unwrap_or_default(),
                self.settings.endpoint,
                self.cached_space.unwrap_or_default(),
                node.id
            ),
        }
    }
    /// The row `index` as a choice.
    pub fn selection(&self, index: usize) -> Option<Selection> {
        let identity = self.identity(self.entries.get(index)?);
        Some(Selection { index, identity })
    }
    pub fn selected(&self, selection: Option<&Selection>) -> Result<Entry> {
        let selection = selection.ok_or("Select a file first.")?;
        self.entries
            .get(selection.index)
            .filter(|entry| self.identity(entry) == selection.identity)
            .cloned()
            .ok_or_else(|| "The list has changed. Select the file again.".into())
    }
    async fn init(&mut self, core: &Core) -> Result<()> {
        let configs = core
            .list_account_configs()
            .await
            .map_err(|e| e.to_string())?;
        let prior = self.account_id();
        self.account_is_microsoft = configs
            .iter()
            .any(|a| prior == Some(a.id) && files::offers_onedrive(a));
        self.accounts = configs.into_iter().map(|a| (a.id, a.email)).collect();
        self.account = prior
            .and_then(|id| self.accounts.iter().position(|a| a.0 == id))
            .map(|i| i + 1)
            .unwrap_or(0);
        let selected = self.account_id();
        self.cached_spaces = core
            .files_db
            .read(move |c| {
                let mut q = c.prepare(
                    "SELECT id,name,remote_id FROM spaces WHERE account_id=?1 ORDER BY remote_id",
                )?;
                Ok(
                    q.query_map([selected], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                )
            })
            .await
            .map_err(|e| e.to_string())?;
        if prior.is_some() && self.account == 0 {
            self.cached_space = None;
            self.offline = false;
            self.mail_search = None;
            self.client = None;
            self.history.clear();
            self.entries.clear();
        }
        Ok(())
    }
    /// Everything a waiting change needs before the server is asked for it, or
    /// why it can't be sent now.
    async fn prepare(
        &self,
        core: &Core,
        account: i64,
        id: i64,
        kind: &str,
        payload: &str,
        space: Option<i64>,
    ) -> Result<(Self, serde_json::Value, Option<PathBuf>)> {
        let payload: serde_json::Value =
            serde_json::from_str(payload).map_err(|e| e.to_string())?;
        // Earlier versions kept a copy's destination as its place in
        // the list, which can be another storage by now.
        if kind == "copy-space" && payload["storageById"] != true {
            return Err(CHANGED_SINCE.into());
        }
        // Every waiting change has the view's last choice with it.
        let (collision, case_insensitive) = name_choice(
            kind,
            serde_json::from_value(payload["collision"].clone()).unwrap_or_default(),
            payload["caseInsensitive"].as_bool().unwrap_or(false),
        );
        let mut pending = FilesService {
            accounts: self.accounts.clone(),
            account: self.account,
            settings: self.settings.clone(),
            collision,
            case_insensitive,
            attachments: false,
            ..Default::default()
        };
        pending.connect(core).await?;
        if let (Some(space), Some(FileClient::Jmap(client))) = (space, pending.client.as_mut()) {
            let remote = remote_id(core, space).await?;
            client.select_account(&remote).map_err(|e| e.to_string())?;
            let current = client
                .list(None, "", 0)
                .await
                .map_err(|e| e.to_string())?
                .state;
            // Without the state it was made in, only an upload is
            // safe, since it touches nothing that is there.
            if payload["state"]
                .as_str()
                .map_or(kind != "upload", |seen| seen != current)
            {
                return Err(CHANGED_SINCE.into());
            }
            // The storage a copy goes to is read afresh, so its
            // state can't tell that something newer went there.
            if kind == "copy-space"
                && matches!(
                    collision,
                    super::CollisionPolicy::Replace | super::CollisionPolicy::Newest
                )
                && let Some((target, _)) = payload["b"].as_str().and_then(|b| b.split_once('|'))
                && target != remote
                && super::store::changed_later(&core.files_db, account, id, target.into())
                    .await
                    .map_err(|e| e.to_string())?
            {
                return Err(CHANGED_SINCE.into());
            }
        }
        // The account can lead to another drive by now.
        if let (Some(space), Some(FileClient::OneDrive(client))) = (space, &pending.client)
            && remote_id(core, space).await? != client.drive_id
        {
            return Err(CHANGED_SINCE.into());
        }
        if let Some(FileClient::OneDrive(client)) = &pending.client
            && matches!(kind, "rename" | "move" | "delete")
        {
            let node =
                serde_json::from_value(payload["node"].clone()).map_err(|e| e.to_string())?;
            if !client
                .still_fits(kind, &node)
                .await
                .map_err(|e| e.to_string())?
            {
                return Err(CHANGED_SINCE.into());
            }
        }
        // The deletion of a WebDAV folder takes all that is in it.
        if let Some(FileClient::Dav(client)) = &pending.client
            && kind == "delete"
        {
            let node: FileNode =
                serde_json::from_value(payload["node"].clone()).map_err(|e| e.to_string())?;
            if node.is_directory() {
                // Earlier versions kept nothing of what was in it.
                let known =
                    serde_json::from_value::<super::dav::Contents>(payload["contents"].clone())
                        .map_err(|_| CANNOT_TELL)?;
                let look = client.still_holds(&node.id, &known);
                let unchanged = tokio::time::timeout(LISTING_LIMIT, look)
                    .await
                    .map_err(|_| CANNOT_TELL)?
                    .map_err(|e| e.to_string())?
                    .ok_or(CANNOT_TELL)?;
                if !unchanged {
                    // The next deletion goes by what is there now.
                    core.file_attention.want_everything(account);
                    return Err(CHANGED_SINCE.into());
                }
            }
        }
        pending.history =
            serde_json::from_value(payload["history"].clone()).map_err(|e| e.to_string())?;
        pending.cached_space = space;
        if !payload["node"].is_null() {
            pending.entries.push(Entry::Remote(
                serde_json::from_value(payload["node"].clone()).map_err(|e| e.to_string())?,
            ));
        }
        pending.can_create = true; // Current protocol permissions/preconditions are checked below.
        let path = payload["stagedName"]
            .as_str()
            .map(|name| {
                files::validate_name(name).map_err(|e| e.to_string())?;
                Ok::<_, String>(
                    core.paths
                        .files_staging_dir(account)
                        .join(id.to_string())
                        .join(name),
                )
            })
            .transpose()?;
        if matches!(kind, "upload" | "replace") && path.is_none() {
            return Err(super::store::NOT_COMPLETE.into());
        }
        if let Some(FileClient::Jmap(c)) = &mut pending.client {
            c.collision = collision;
            c.compare_case_insensitively = case_insensitive;
        } else if let Some(FileClient::OneDrive(c)) = &mut pending.client {
            c.collision = collision;
        }
        Ok((pending, payload, path))
    }

    /// How many items the whole list has. Nothing while there are more to load
    /// and the storage doesn't say how many.
    fn counted(&self) -> Status {
        let count = match self.next {
            None => self.entries.len(),
            Some(_) => match self.total {
                Some(total) => total,
                None => return Status::Quiet,
            },
        };
        if self.attachments {
            Status::Attachments(count)
        } else if self.settings.webdav {
            Status::FolderItems(count)
        } else {
            Status::Items(count)
        }
    }

    async fn listed(&self, core: &Core, account: i64) -> Result<Output> {
        super::store::operations(&core.files_db, account)
            .await
            .map(Output::Operations)
            .map_err(|e| e.to_string())
    }

    /// The changes that still wait were made for the storage as it was before
    /// `operation`. The list can fail to load after a change that went through,
    /// so this doesn't depend on the result.
    async fn waiting_follow(&mut self, core: &Core, account: i64, operation: i64) {
        if let Some(FileClient::Jmap(client)) = &mut self.client {
            let moves = std::mem::take(&mut client.moves);
            if let Err(error) =
                super::store::follow(&core.files_db, account, operation, moves).await
            {
                tracing::warn!(%error, "waiting file changes stay at the earlier state");
            }
        }
    }
    async fn settings(&mut self, core: &Core) -> Result<()> {
        if let Some(id) = self.account_id() {
            let configs = core
                .list_account_configs()
                .await
                .map_err(|e| e.to_string())?;
            self.account_is_microsoft = configs
                .iter()
                .any(|a| a.id == id && files::offers_onedrive(a));
            self.settings = core
                .file_connection_settings(id)
                .await
                .map_err(|e| e.to_string())?;
        } else {
            self.account_is_microsoft = false;
            self.settings = ConnectionSettings::default();
        }
        Ok(())
    }
    /// The account's storage is a OneDrive the user hasn't connected. Nothing
    /// is asked of it until then.
    fn awaits_onedrive(&self) -> bool {
        !self.attachments && self.account_is_microsoft && !self.settings.onedrive
    }
    async fn connect(&mut self, core: &Core) -> Result<()> {
        let id = self
            .account_id()
            .ok_or_else(|| "Select an account to browse server storage.".to_string())?;
        self.client = None;
        self.can_create = false;
        let mut client = core
            .connect_files(id, &self.settings)
            .await
            .map_err(|e| e.to_string())?;
        core.save_file_connection_settings(id, self.settings.clone())
            .await
            .map_err(|e| e.to_string())?;
        if let (Some(space), FileClient::Jmap(c)) = (
            super::store::selected_space(&core.files_db, id)
                .await
                .map_err(|e| e.to_string())?,
            &mut client,
        ) {
            let remote = core
                .files_db
                .read(move |db| {
                    Ok(
                        db.query_row("SELECT remote_id FROM spaces WHERE id=?1", [space], |r| {
                            r.get::<_, String>(0)
                        })?,
                    )
                })
                .await
                .map_err(|e| e.to_string())?;
            c.select_account(&remote).map_err(|e| e.to_string())?;
        }
        self.client = Some(client);
        self.offline = false;
        Ok(())
    }
    /// `local_name` is the name the user picked an upload by, which a host may
    /// store under a generated name; it defaults to the local file's name.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute(
        &mut self,
        core: &Core,
        action: &str,
        a: &str,
        b: &str,
        selected: Option<&Selection>,
        local_path: Option<PathBuf>,
        local_name: Option<&str>,
    ) -> Result<Output> {
        self.moved = None;
        // Mail metadata reads must remain responsive during a large remote
        // tree scan. They use Mail's own SQLite queue and do not touch file
        // content or remote mutations. Other commands share the lifecycle gate.
        let metadata_only = (self.attachments
            && b != "storage"
            && matches!(
                action,
                "load"
                    | "account"
                    | "account-id"
                    | "search"
                    | "refresh"
                    | "more"
                    | "attachment-source"
            ))
            || (matches!(action, "account" | "account-id") && b == "attachments");
        // The Files view loads and polls by itself.
        if !metadata_only && !matches!(action, "load" | "poll") {
            core.credentials.ask_again();
        }
        let _files_guard = if metadata_only {
            None
        } else {
            Some(core.file_work_lock.lock().await)
        };
        if !metadata_only {
            super::store::interrupted(&core.files_db)
                .await
                .map_err(|e| e.to_string())?;
        }
        if action == "refresh"
            && !self.attachments
            && let Some(account) = self.account_id()
        {
            core.file_attention.want_everything(account);
        }
        if matches!(
            action,
            "transfers" | "retry-operation" | "cancel-operation" | "resolve-operation"
        ) {
            let account = self.account_id().ok_or("Select an account.")?;
            if action != "transfers" {
                let id = a.parse::<i64>().map_err(|_| "Invalid operation.")?;
                let (kind,state,payload,space,error)=core.files_db.read(move |c|Ok(c.query_row("SELECT action,state,payload_json,space_id,error FROM operations WHERE id=?1 AND account_id=?2",rusqlite::params![id,account],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<i64>>(3)?,r.get::<_,Option<String>>(4)?)))?)).await.map_err(|e|e.to_string())?;
                if action == "retry-operation" {
                    if state != "queued" {
                        return Err("Only operations that have not contacted the server may be resumed. Inspect uncertain changes and mark them reviewed.".into());
                    }
                    let prepared = self
                        .prepare(core, account, id, &kind, &payload, space)
                        .await;
                    // The entry says why it still waits, also after a restart.
                    let (mut pending, payload, path) = match prepared {
                        Ok(prepared) => prepared,
                        Err(reason) => {
                            super::store::finish(&core.files_db, id, "queued", Some(reason))
                                .await
                                .map_err(|e| e.to_string())?;
                            return self.listed(core, account).await;
                        }
                    };
                    super::store::start(&core.files_db, id)
                        .await
                        .map_err(|e| e.to_string())?;
                    core.file_attention.note_change();
                    let node = pending.selection(0);
                    let result = perform(
                        &mut pending,
                        core,
                        &kind,
                        payload["a"].as_str().unwrap_or(""),
                        payload["b"].as_str().unwrap_or(""),
                        node.as_ref(),
                        path,
                    )
                    .await;
                    pending.waiting_follow(core, account, id).await;
                    super::store::finish(
                        &core.files_db,
                        id,
                        if result.is_ok() {
                            "completed"
                        } else {
                            "uncertain"
                        },
                        result.as_ref().err().cloned(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    // The entry has the reason, and keeps the upload.
                    if result.is_err() {
                        return self.listed(core, account).await;
                    }
                } else {
                    let (now, why) = match action {
                        "resolve-operation" => ("completed", None),
                        // It may have gone through, which the reason says.
                        _ if state == "uncertain" => ("cancelled", error),
                        _ => ("cancelled", None),
                    };
                    super::store::finish(&core.files_db, id, now, why)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                let _ = tokio::fs::remove_dir_all(
                    core.paths.files_staging_dir(account).join(id.to_string()),
                )
                .await;
            }
            return self.listed(core, account).await;
        }
        let (collision, case_insensitive) =
            name_choice(action, self.collision, self.case_insensitive);
        if let Some(FileClient::Jmap(c)) = &mut self.client {
            c.collision = collision;
            c.compare_case_insensitively = case_insensitive;
        } else if let Some(FileClient::OneDrive(c)) = &mut self.client {
            c.collision = collision;
        }
        let mutation = matches!(
            action,
            "upload"
                | "replace"
                | "folder"
                | "rename"
                | "move"
                | "copy"
                | "copy-space"
                | "delete"
                | "share"
                | "unshare"
                | "metadata"
                | "remove-property"
                | "lock"
                | "unlock"
        );
        if mutation {
            core.file_attention.note_change();
        }
        let mut local_path = local_path;
        let by_id;
        let b = if action == "copy-space" {
            by_id = self.storage_by_id(b)?;
            by_id.as_str()
        } else {
            b
        };
        let job = if mutation {
            self.init(core).await?;
            let account = self.account_id().ok_or("Select an account.")?;
            core.save_file_connection_settings(account, self.settings.clone())
                .await
                .map_err(|e| e.to_string())?;
            let node = if matches!(action, "upload" | "folder") {
                None
            } else {
                match self.selected(selected)? {
                    Entry::Remote(n) => Some(n),
                    Entry::Attachment(_) => None,
                }
            };
            let mut state = match &self.client {
                Some(FileClient::Jmap(c)) => c.state.clone(),
                _ => None,
            };
            if state.is_none()
                && !self.settings.webdav
                && !self.settings.onedrive
                && let Some(space) = self.cached_space
            {
                state = core
                    .files_db
                    .read(move |c| {
                        Ok(
                            c.query_row("SELECT state FROM spaces WHERE id=?1", [space], |r| {
                                r.get::<_, Option<String>>(0)
                            })?,
                        )
                    })
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let mut payload = json!({"a":a,"b":b,"node":node,"history":self.history,"state":state,"collision":self.collision,"caseInsensitive":self.case_insensitive});
            if action == "copy-space" {
                payload["storageById"] = json!(true);
            }
            if self.offline
                && self.settings.webdav
                && action == "delete"
                && let Some(space) = self.cached_space
                && let Some(folder) = payload["node"]["id"].as_str()
            {
                let contents = super::store::contents(&core.files_db, space, folder.into())
                    .await
                    .map_err(|e| e.to_string())?;
                payload["contents"] = json!(contents);
            }
            let id = super::store::begin(
                &core.files_db,
                account,
                self.cached_space,
                action.into(),
                payload.to_string(),
            )
            .await
            .map_err(|e| e.to_string())?;
            if matches!(action, "upload" | "replace") {
                super::store::finish(&core.files_db, id, "preparing", None)
                    .await
                    .map_err(|e| e.to_string())?;
                let staged: Result<PathBuf> = async {
                    let source = local_path.as_ref().ok_or("Choose an upload file.")?;
                    let directory = core.paths.files_staging_dir(account).join(id.to_string());
                    tokio::fs::create_dir_all(&directory)
                        .await
                        .map_err(|e| e.to_string())?;
                    let destination = directory.join(upload_name(source, local_name)?);
                    files::save_cached_file(source, &destination)
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(destination)
                }
                .await;
                let destination = match staged {
                    Ok(path) => path,
                    Err(error) => {
                        super::store::finish(&core.files_db, id, "failed", Some(error.clone()))
                            .await
                            .map_err(|e| e.to_string())?;
                        return Err(error);
                    }
                };
                local_path = Some(destination.clone());
                let mut payload = payload;
                payload["stagedName"] = json!(
                    destination
                        .file_name()
                        .and_then(|v| v.to_str())
                        .ok_or("File name must be valid Unicode.")?
                );
                core.files_db
                    .write(move |c| {
                        c.execute(
                            "UPDATE operations SET payload_json=?2,state='queued' WHERE id=?1",
                            rusqlite::params![id, payload.to_string()],
                        )?;
                        Ok(())
                    })
                    .await
                    .map_err(|e| e.to_string())?;
            }
            if self.offline {
                return Ok(Output::Status(Status::Queued(id)));
            }
            super::store::start(&core.files_db, id)
                .await
                .map_err(|e| e.to_string())?;
            Some(id)
        } else {
            None
        };
        let loaded = self.entries.len();
        let result = perform(self, core, action, a, b, selected, local_path).await;
        if let Some(account) = self.account_id() {
            // Without an operation this is what a cancelled one left behind.
            self.waiting_follow(core, account, job.unwrap_or(i64::MAX))
                .await;
        }
        if let Some(id) = job {
            super::store::finish(
                &core.files_db,
                id,
                if result.is_ok() {
                    "completed"
                } else {
                    "uncertain"
                },
                result.as_ref().err().cloned(),
            )
            .await
            .map_err(|e| e.to_string())?;
            if result.is_ok()
                && let Some(account) = self.account_id()
            {
                let _ = tokio::fs::remove_dir_all(
                    core.paths.files_staging_dir(account).join(id.to_string()),
                )
                .await;
            }
            if matches!(result, Ok(Output::Status(_))) && !self.offline {
                self.load_on(core, loaded).await;
            }
        }
        result
    }
    /// After a change is settled, the list goes on for as long as it did
    /// before, with `loaded` entries. Pages that fail or take too long come by
    /// scrolling, as always.
    async fn load_on(&mut self, core: &Core, loaded: usize) {
        let started = std::time::Instant::now();
        while self.next.is_some() && self.entries.len() < loaded && started.elapsed() < LOADING_ON {
            // OneDrive goes by the link alone. A page can come without a match.
            let page = (self.next, self.next_link.clone());
            if self.refresh_remote(core, true).await.is_err()
                || page == (self.next, self.next_link.clone())
            {
                break;
            }
        }
    }
    async fn refresh(&mut self, core: &Core, more: bool) -> Result<()> {
        let result = self.refresh_remote(core, more).await;
        if result.is_ok() {
            self.offline = false;
            return result;
        }
        if result
            .as_ref()
            .is_err_and(|e| e == files::onedrive::RECONNECT)
        {
            // The view offers to connect it again.
            self.client = None;
            self.cached_space = None;
            self.can_create = false;
        }
        let network_failure = result.as_ref().err().is_some_and(|e| {
            e.contains("Could not reach file storage")
                || e.contains("Could not discover file storage")
                || e.contains("Could not reach OneDrive")
                || e.contains("timed out")
        });
        if !self.attachments && network_failure {
            let account = self.account_id().ok_or("Select an account.")?;
            if let Some(space) = super::store::selected_space(&core.files_db, account)
                .await
                .map_err(|e| e.to_string())?
            {
                self.cached_space = Some(space);
                core.files_db.write(move |c|{c.execute("UPDATE connections SET selected_space=(SELECT remote_id FROM spaces WHERE id=?2) WHERE account_id=?1",rusqlite::params![account,space])?;Ok(())}).await.map_err(|e|e.to_string())?;
                let mut nodes =
                    super::store::cached(&core.files_db, space, self.parent(), self.query.clone())
                        .await
                        .map_err(|e| e.to_string())?;
                self.browse.apply_local(&mut nodes);
                self.entries = nodes.into_iter().map(Entry::Remote).collect();
                self.offline = true;
                self.next = None;
                self.can_create =
                    self.query.is_empty() && self.history.last().is_some_and(|n| n.my_rights.add());
                self.quota =
                    "Offline · cached metadata; permissions are rechecked before changes.".into();
                self.quota_used = None;
                self.quota_total = None;
                return Ok(());
            }
        }
        result
    }
    async fn refresh_remote(&mut self, core: &Core, more: bool) -> Result<()> {
        if !more {
            self.entries.clear();
            self.next = None;
            self.total = None;
            self.next_link = None;
            self.before = None;
            self.query_state = None;
        }
        if self.attachments && self.server_attachments {
            if self.mail_search.is_none() {
                self.mail_search = Some(
                    core.connect_attachment_search(
                        self.account_id()
                            .ok_or("Select one account to search server mail.")?,
                    )
                    .await
                    .map_err(|e| e.to_string())?,
                );
            }
            let page = self
                .mail_search
                .as_ref()
                .unwrap()
                .search(&self.query, if more { self.next.unwrap_or(0) } else { 0 })
                .await
                .map_err(|e| e.to_string())?;
            if more && self.query_state.as_ref().is_some_and(|s| s != &page.state) {
                return Err("Mail changed during search. Refresh before loading more.".into());
            }
            self.query_state = Some(page.state);
            self.next = page.next;
            self.entries
                .extend(page.files.into_iter().map(Entry::Attachment));
            self.can_create = false;
        } else if self.attachments {
            let mut rows = core
                .attachment_files(
                    self.account_id(),
                    self.query.clone(),
                    if more { self.before } else { None },
                )
                .await
                .map_err(|e| e.to_string())?;
            let has_more = rows.len() > PAGE_SIZE;
            rows.truncate(PAGE_SIZE);
            self.before = rows.last().map(|a| a.id);
            self.next = has_more.then_some(0);
            self.entries.extend(rows.into_iter().map(Entry::Attachment));
            self.can_create = false;
        } else {
            if self.awaits_onedrive() {
                self.can_create = false;
                self.quota = String::new();
                self.quota_used = None;
                self.quota_total = None;
                return Ok(());
            }
            if let Some(account) = self.account_id() {
                core.file_attention.looks(account);
            }
            if self.client.is_none() {
                self.connect(core).await?;
            }
            let parent = self.parent();
            let account = self.account_id().ok_or("Select an account.")?;
            let (remote, name, protocol) = match self.client.as_ref().unwrap() {
                FileClient::Jmap(c) => (
                    c.account_id.clone(),
                    c.accounts
                        .iter()
                        .find(|a| a.id == c.account_id)
                        .map(|a| a.name.clone())
                        .unwrap_or_default(),
                    "jmap",
                ),
                FileClient::Dav(c) => (c.root.clone(), c.root.clone(), "dav"),
                FileClient::OneDrive(c) => (c.drive_id.clone(), c.drive_name.clone(), "onedrive"),
            };
            let space = super::store::space(&core.files_db, account, remote, name, protocol)
                .await
                .map_err(|e| e.to_string())?;
            self.cached_space = Some(space);
            if super::store::selected_space(&core.files_db, account)
                .await
                .map_err(|e| e.to_string())?
                != Some(space)
            {
                core.files_db.write(move |c|{c.execute("UPDATE connections SET selected_space=(SELECT remote_id FROM spaces WHERE id=?2) WHERE account_id=?1",rusqlite::params![account,space])?;Ok(())}).await.map_err(|e|e.to_string())?;
            }
            match self.client.as_mut().unwrap() {
                FileClient::Jmap(client) => {
                    let state = client.state.clone();
                    let page = client
                        .list_options(
                            parent.as_deref(),
                            &self.query,
                            if more { self.next.unwrap_or(0) } else { 0 },
                            &self.browse,
                        )
                        .await;
                    // The rows from before are still on the screen, so a change
                    // to one of them has to be refused if they are out of date.
                    if more {
                        client.state = state;
                    }
                    let page = page.map_err(|e| e.to_string())?;
                    if more
                        && self
                            .query_state
                            .as_ref()
                            .is_some_and(|state| state != &page.query_state)
                    {
                        return Err(
                            "Storage changed during pagination. Refresh before loading more."
                                .into(),
                        );
                    }
                    self.query_state = Some(page.query_state.clone());
                    self.next = page.next_position;
                    self.total = page.total;
                    self.can_create = self.query.is_empty()
                        && !client.read_only()
                        && self
                            .history
                            .last()
                            .map_or(client.can_create_root(), |p| p.my_rights.add());
                    self.entries
                        .extend(page.nodes.into_iter().map(Entry::Remote));
                    if self.query.is_empty() && !self.browse.filtered() && self.next.is_none() {
                        let nodes = self
                            .entries
                            .iter()
                            .filter_map(|e| match e {
                                Entry::Remote(n) => Some(n.clone()),
                                _ => None,
                            })
                            .collect();
                        super::store::replace_collection(
                            &core.files_db,
                            space,
                            parent.clone(),
                            nodes,
                            Some(page.state),
                            Some(page.query_state),
                            None,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    }
                    if !more {
                        // A JMAP quota (RFC 9425) of bytes, as "octets".
                        let quota = client.quota().await.ok().and_then(|v| {
                            v["list"].as_array()?.iter().find_map(|q| {
                                if q["resourceType"].as_str().is_some_and(|t| t != "octets") {
                                    return None;
                                }
                                Some((q["used"].as_u64()?, q["hardLimit"].as_u64()?))
                            })
                        });
                        self.quota = String::new();
                        self.quota_used = quota.map(|(used, _)| used);
                        self.quota_total = quota.map(|(_, total)| total);
                    }
                }
                FileClient::Dav(client) => {
                    let url = parent.as_deref().unwrap_or(&client.root);
                    let mut listing = client.list(url).await.map_err(|e| e.to_string())?;
                    self.can_create = self.query.is_empty() && listing.current.my_rights.add();
                    let cache_parent = parent.clone();
                    let mut nodes = listing.nodes.clone();
                    for node in &mut nodes {
                        node.parent_id = cache_parent.clone();
                    }
                    let changed = super::store::replace_collection(
                        &core.files_db,
                        space,
                        cache_parent,
                        nodes,
                        None,
                        None,
                        listing.sync_token.clone(),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    if changed {
                        core.file_attention.note_change();
                    }
                    // WebDAV (RFC 4331) tells what's used and what's left.
                    self.quota = String::new();
                    (self.quota_used, self.quota_total) =
                        match (listing.quota_used, listing.quota_available) {
                            (Some(used), Some(available)) => {
                                (Some(used), Some(used.saturating_add(available)))
                            }
                            _ => (None, None),
                        };
                    self.browse.apply_local(&mut listing.nodes);
                    let tokens = self.query.to_lowercase();
                    // DAV has no standard full-text search implemented by
                    // Stalwart. Label this explicitly as current-folder search.
                    self.entries = listing
                        .nodes
                        .into_iter()
                        .filter(|n| {
                            tokens.split_whitespace().all(|s| {
                                format!("{} {}", n.name, n.media_type.as_deref().unwrap_or(""))
                                    .to_lowercase()
                                    .contains(s)
                            })
                        })
                        .map(Entry::Remote)
                        .collect();
                    self.next = None;
                }
                FileClient::OneDrive(client) => {
                    if more && self.next_link.is_none() {
                        self.next = None;
                        return Ok(());
                    }
                    if !more {
                        self.query_state = super::store::cursor(&core.files_db, space)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    let page = client
                        .list(parent.as_deref(), &self.query, self.next_link.as_deref())
                        .await
                        .map_err(|e| e.to_string())?;
                    self.next_link = page.next_link;
                    self.next = self.next_link.is_some().then_some(0);
                    self.can_create = self.query.is_empty();
                    let mut nodes = std::mem::take(&mut self.entries)
                        .into_iter()
                        .filter_map(|e| match e {
                            Entry::Remote(n) => Some(n),
                            _ => None,
                        })
                        .chain(page.nodes)
                        .collect::<Vec<_>>();
                    if self.query.is_empty() && !self.browse.filtered() && self.next_link.is_none()
                    {
                        for node in &mut nodes {
                            node.parent_id = parent.clone();
                        }
                        super::store::replace_collection(
                            &core.files_db,
                            space,
                            parent,
                            nodes.clone(),
                            None,
                            None,
                            None,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    }
                    // Every page together, so that the order goes through all.
                    self.browse.apply_local(&mut nodes);
                    self.entries = nodes.into_iter().map(Entry::Remote).collect();
                    if !more {
                        let _ = client.refresh_quota().await;
                        self.quota = String::new();
                        self.quota_used = client.quota_used;
                        self.quota_total = client.quota_total;
                    }
                }
            }
        }
        Ok(())
    }
    /// Names the storage of `place|path` by its id instead of its place in the
    /// list on the screen. Without a connection that list is the kept one, which
    /// can be shorter than the server's.
    fn storage_by_id(&self, target: &str) -> Result<String> {
        let (place, path) = target.split_once('|').ok_or("Invalid destination.")?;
        let place = place
            .parse::<usize>()
            .map_err(|_| "Invalid storage space.")?;
        let id = if self.offline {
            self.cached_spaces.get(place).map(|space| &space.2)
        } else {
            let Some(FileClient::Jmap(client)) = &self.client else {
                return Err("Copy between storage spaces requires JMAP.".into());
            };
            client.accounts.get(place).map(|account| &account.id)
        };
        let id = id.ok_or("Storage space is unavailable.")?;
        Ok(format!("{id}|{path}"))
    }
    async fn destination(&self, path: &str) -> Result<Option<String>> {
        if path.is_empty() {
            return Ok(self.parent());
        }
        if !path.starts_with('/') {
            return Err(
                "Use a folder path starting with /, or leave it empty for the current folder."
                    .into(),
            );
        }
        let segments = path
            .split('/')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        if segments.len() > 64 {
            return Err("Destination path is too deep.".into());
        }
        match self.client.as_ref().ok_or("Storage is disconnected.")? {
            FileClient::Dav(client) => {
                let mut url = client.root.clone();
                for segment in segments {
                    url = client
                        .child_url(&url, segment, true)
                        .map_err(|e| e.to_string())?;
                }
                let listing = client.list(&url).await.map_err(|e| e.to_string())?;
                if !listing.current.my_rights.add() {
                    return Err("You cannot add files in this folder.".into());
                }
                Ok(Some(url))
            }
            FileClient::Jmap(client) => {
                // Every list takes its client on to the newest state, and the
                // view's own has to stay at that of the list on the screen.
                let mut client = client.clone();
                let mut parent = None;
                for segment in segments {
                    let mut position = 0;
                    let mut found = None;
                    loop {
                        let page = client
                            .list(parent.as_deref(), "", position)
                            .await
                            .map_err(|e| e.to_string())?;
                        if let Some(node) = page
                            .nodes
                            .into_iter()
                            .find(|n| n.name == segment && n.is_directory())
                        {
                            found = Some(node);
                            break;
                        }
                        if let Some(next) = page.next_position {
                            position = next;
                        } else {
                            break;
                        }
                    }
                    let node = found
                        .ok_or_else(|| format!("Destination folder ‘{segment}’ was not found."))?;
                    if !node.my_rights.add() {
                        return Err("You cannot add files in this folder.".into());
                    }
                    parent = Some(node.id);
                }
                Ok(parent)
            }
            FileClient::OneDrive(client) => {
                let id = client
                    .resolve_folder_path(&segments)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(Some(id))
            }
        }
    }
}

/// What the entry of a change can say in the app's own words. Anything else
/// there comes from the server or the connection.
pub const REASONS: [&str; 5] = [
    CHANGED_SINCE,
    CANNOT_TELL,
    super::store::CANCELLED,
    super::store::CLOSED,
    super::store::NOT_COMPLETE,
];
/// Why a waiting change isn't sent any more.
const CHANGED_SINCE: &str =
    "The storage has changed in the meantime. Dismiss this and make the change again.";

/// Why the deletion of a folder isn't sent when nobody can say whether
/// something in it changed.
const CANNOT_TELL: &str = "Files couldn't check what is in this folder now. Dismiss this and delete the folder while connected.";

/// How long Resume may look at what is in a folder before it deletes it.
const LISTING_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// What the storage calls the space that is kept as `space`.
async fn remote_id(core: &Core, space: i64) -> Result<String> {
    core.files_db
        .read(move |c| {
            Ok(
                c.query_row("SELECT remote_id FROM spaces WHERE id=?1", [space], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .map_err(|e| e.to_string())
}

/// What the user chose for a name that exists, and whether its case counts.
/// Only the dialogs of these actions ask. For any other the choice is left over
/// from one of them, and a name that exists is refused.
fn name_choice(
    action: &str,
    collision: super::CollisionPolicy,
    case_insensitive: bool,
) -> (super::CollisionPolicy, bool) {
    if matches!(action, "folder" | "rename" | "move" | "copy" | "copy-space") {
        (collision, case_insensitive)
    } else {
        Default::default()
    }
}

async fn perform(
    dir: &mut FilesService,
    core: &Core,
    action: &str,
    a: &str,
    b: &str,
    selected: Option<&Selection>,
    local_path: Option<PathBuf>,
) -> Result<Output> {
    // Account removal invalidates an authenticated session before any action.
    let old_account = dir.account_id();
    dir.init(core).await?;
    if old_account.is_some()
        && dir.account_id().is_none()
        && !matches!(action, "account" | "account-id")
    {
        return Err("The selected account was removed. Select another account.".into());
    }
    let mut status = None;
    match action {
        "load" => {
            dir.init(core).await?;
            dir.settings(core).await?;
        }
        "account" | "account-id" => {
            dir.cached_space = None;
            dir.offline = false;
            let index = if action == "account-id" {
                let id = a.parse::<i64>().map_err(|_| "Invalid account.")?;
                dir.accounts
                    .iter()
                    .position(|account| account.0 == id)
                    .map(|index| index + 1)
                    .ok_or("Account no longer exists.")?
            } else {
                a.parse::<usize>().map_err(|_| "Invalid account.")?
            };
            if index > dir.accounts.len() {
                return Err("Account no longer exists.".into());
            }
            dir.account = index;
            if matches!(b, "attachments" | "storage") {
                dir.attachments = b == "attachments";
            }
            dir.client = None;
            dir.mail_search = None;
            dir.history.clear();
            dir.entries.clear();
            dir.can_create = false;
            dir.query.clear();
            dir.settings(core).await?;
        }
        "attachment-source" => {
            dir.server_attachments = a == "server";
            dir.query_state = None;
            dir.query.clear();
        }
        "scope" => {
            dir.attachments = a == "attachments";
            dir.query.clear();
        }
        "connect" => {
            dir.attachments = false;
            dir.history.clear();
            dir.entries.clear();
            dir.cached_space = None;
            dir.settings = ConnectionSettings {
                endpoint: if b == "onedrive" {
                    String::new()
                } else {
                    a.into()
                },
                webdav: b == "dav",
                onedrive: b == "onedrive",
            };
            if let Err(error) = dir.connect(core).await {
                if b == "onedrive" {
                    dir.settings(core).await?;
                }
                return Err(error);
            }
            core.save_file_connection_settings(
                dir.account_id().ok_or("Select an account.")?,
                dir.settings.clone(),
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        "disconnect" => {
            if !dir.settings.onedrive {
                return Err("Only OneDrive can be disconnected here.".into());
            }
            let account = dir.account_id().ok_or("Select an account.")?;
            if a != "anyway" {
                let waiting = super::store::waiting(&core.files_db, account)
                    .await
                    .map_err(|e| e.to_string())?;
                if waiting > 0 {
                    return Ok(Output::Waiting(waiting));
                }
            }
            core.disconnect_files(account)
                .await
                .map_err(|e| e.to_string())?;
            dir.client = None;
            dir.cached_space = None;
            dir.offline = false;
            dir.history.clear();
            dir.entries.clear();
            dir.query.clear();
            dir.settings(core).await?;
        }
        "space" if dir.offline => {
            let index = a.parse::<usize>().map_err(|_| "Invalid storage space.")?;
            let (id, _, remote) = dir
                .cached_spaces
                .get(index)
                .cloned()
                .ok_or("Storage space is unavailable offline.")?;
            let account = dir.account_id().ok_or("Select an account.")?;
            core.files_db
                .write(move |c| {
                    c.execute(
                        "UPDATE connections SET selected_space=?2 WHERE account_id=?1",
                        rusqlite::params![account, remote],
                    )?;
                    Ok(())
                })
                .await
                .map_err(|e| e.to_string())?;
            dir.cached_space = Some(id);
            dir.client = None;
            dir.history.clear();
            dir.query.clear();
        }
        "space" => {
            let FileClient::Jmap(client) = dir.client.as_mut().ok_or("Storage is disconnected.")?
            else {
                return Err("Shared WebDAV spaces use their own connection URL.".into());
            };
            let index = a.parse::<usize>().map_err(|_| "Invalid storage space.")?;
            let id = client
                .accounts
                .get(index)
                .ok_or("Storage space is unavailable.")?
                .id
                .clone();
            client.select_account(&id).map_err(|e| e.to_string())?;
            dir.history.clear();
            dir.query.clear();
        }
        "index-text" => {
            let count = core
                .index_cached_attachment_text(dir.account_id())
                .await
                .map_err(|e| e.to_string())?;
            status = Some(Status::Indexed(count));
        }
        "filter" => {
            let mut options: super::jmap::BrowseOptions =
                serde_json::from_str(a).map_err(|_| "Invalid file filters.")?;
            if !["name", "size", "nodeType"].contains(&options.sort.as_str()) {
                return Err("Unsupported file sorting.".into());
            }
            if options
                .node_type
                .as_deref()
                .is_some_and(|s| !["file", "directory"].contains(&s))
            {
                return Err("Unsupported file kind.".into());
            }
            if options
                .min_size
                .zip(options.max_size)
                .is_some_and(|(a, b)| a > b)
            {
                return Err("Minimum size exceeds maximum size.".into());
            }
            if options.node_type.as_deref() == Some("directory") {
                options.min_size = None;
                options.max_size = None;
            }
            dir.browse = options;
        }
        "search" => {
            if a.len() > 1024 {
                return Err("Search is too long.".into());
            }
            dir.query = a.into();
        }
        "up" => {
            dir.history.pop();
            dir.query.clear();
        }
        "enter" => {
            let Entry::Remote(node) = dir.selected(selected)? else {
                return Err("Select a folder.".into());
            };
            if !node.is_directory() {
                return Err("Select a folder.".into());
            }
            if dir.history.len() >= 64 {
                return Err("Folder path is too deep.".into());
            }
            dir.history.push(node);
            dir.query.clear();
        }
        "notifications" | "clear-notifications" => {
            let Some(FileClient::Jmap(client)) = dir.client.as_ref() else {
                return Err("Sharing notifications require JMAP storage.".into());
            };
            if action == "clear-notifications" && !dir.notification_ids.is_empty() {
                client
                    .dismiss_share_notifications(
                        &dir.notification_ids,
                        dir.notification_state
                            .as_deref()
                            .ok_or("Reload sharing activity before clearing it.")?,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            }
            let result = client
                .share_notifications()
                .await
                .map_err(|e| e.to_string())?;
            dir.notification_state = result["state"].as_str().map(str::to_owned);
            dir.notification_ids = result["list"]
                .as_array()
                .ok_or("Invalid sharing notifications.")?
                .iter()
                .filter_map(|n| n["id"].as_str().map(str::to_owned))
                .collect();
            let changes = result["list"]
                .as_array()
                .ok_or("Invalid sharing notifications.")?
                .iter()
                .map(|n| SharingChange {
                    name: n["name"].as_str().map(str::to_owned),
                    changed_by: n["changedBy"]["name"].as_str().unwrap_or("").to_owned(),
                    created: n["created"].as_str().unwrap_or("").to_owned(),
                    access_removed: n["newRights"].is_null(),
                })
                .collect();
            return Ok(Output::Preview(Preview::Described(
                Description::Notifications(changes),
            )));
        }
        "poll" => {
            if dir.attachments {
                return Ok(Output::Status(Status::Quiet));
            }
            if let Some(FileClient::Jmap(client)) = dir.client.as_ref()
                && let Some(state) = client.state.as_deref()
                && let Ok(changes) = client.changes(state).await
                && ["created", "updated", "destroyed"]
                    .iter()
                    .all(|k| changes[*k].as_array().is_some_and(Vec::is_empty))
            {
                return Ok(Output::Status(dir.counted()));
            }
            // The sync worker asks a OneDrive for its changes.
            if let (Some(FileClient::OneDrive(_)), Some(space)) = (&dir.client, dir.cached_space)
                && dir.query_state
                    == super::store::cursor(&core.files_db, space)
                        .await
                        .map_err(|e| e.to_string())?
            {
                return Ok(Output::Status(dir.counted()));
            }
        }
        "preview" | "download" | "details" | "keep-offline" | "release-offline" => {
            let entry = dir.selected(selected)?;
            if action == "details" {
                let mut properties = None;
                if let (Entry::Remote(node), Some(FileClient::Dav(c))) = (&entry, &dir.client)
                    && !dir.offline
                {
                    properties = Some(
                        c.properties(&node.id)
                            .await
                            .map_err(|e| e.to_string())?
                            .describe(),
                    );
                }
                return Ok(Output::Preview(Preview::Described(Description::Details {
                    entry: Box::new(entry),
                    properties,
                })));
            }
            if action == "release-offline" {
                let Entry::Remote(node) = &entry else {
                    return Err("Attachment caching is managed by Mail.".into());
                };
                super::cache::pin(
                    core,
                    dir.cached_space.ok_or("Refresh storage.")?,
                    node.id.clone(),
                    false,
                )
                .await
                .map_err(|e| e.to_string())?;
                return Ok(Output::Status(Status::OfflineCopyReleased));
            }
            if action == "keep-offline" {
                match &entry {
                    Entry::Attachment(a) => {
                        core.attachment_file_content(a)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    Entry::Remote(n) => {
                        super::cache::content(
                            core,
                            dir.account_id().ok_or("Select an account.")?,
                            dir.cached_space.ok_or("Refresh storage.")?,
                            n,
                            dir.client.as_ref(),
                            dir.offline,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    }
                }
                if let Entry::Remote(node) = &entry {
                    super::cache::pin(
                        core,
                        dir.cached_space.ok_or("Refresh storage.")?,
                        node.id.clone(),
                        true,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                }
                return Ok(Output::Status(Status::AvailableOffline));
            }
            let destination = if action == "download" {
                Some(local_path.ok_or("Choose a download destination.")?)
            } else {
                None
            };
            if let Some(path) = destination {
                match &entry {
                    Entry::Attachment(a) => {
                        let (source, _held) = core
                            .attachment_file_content(a)
                            .await
                            .map_err(|e| e.to_string())?;
                        files::save_cached_file(Path::new(&source), &path)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    Entry::Remote(n) => {
                        let source = super::cache::content(
                            core,
                            dir.account_id().ok_or("Select an account.")?,
                            dir.cached_space.ok_or("Refresh storage.")?,
                            n,
                            dir.client.as_ref(),
                            dir.offline,
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                        files::save_cached_file(&source, &path)
                            .await
                            .map_err(|e| e.to_string())?
                    }
                }
                return Ok(Output::Status(Status::Downloaded));
            }
            let data = match &entry {
                Entry::Attachment(a) => {
                    let (path, _held) = core
                        .attachment_file_content(a)
                        .await
                        .map_err(|e| e.to_string())?;
                    read_bounded(Path::new(&path), 16 * 1024 * 1024).await?
                }
                Entry::Remote(n) => {
                    if n.size.is_some_and(|n| n > 16 * 1024 * 1024) {
                        return Ok(Output::Preview(Preview::Described(Description::TooLarge)));
                    }
                    let path = super::cache::content(
                        core,
                        dir.account_id().ok_or("Select an account.")?,
                        dir.cached_space.ok_or("Refresh storage.")?,
                        n,
                        dir.client.as_ref(),
                        dir.offline,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    read_bounded(&path, 16 * 1024 * 1024).await?
                }
            };
            let (media, name) = match entry {
                Entry::Attachment(a) => (a.media_type, a.filename),
                Entry::Remote(n) => (n.media_type.unwrap_or_default(), n.name),
            };
            return Ok(Output::Preview(Preview::Data { data, media, name }));
        }
        "folder" => {
            if !dir.can_create {
                return Err("You cannot create files in this folder.".into());
            }
            let parent = dir.parent();
            match dir.client.as_mut().ok_or("Storage is disconnected.")? {
                FileClient::Jmap(c) => {
                    c.create_folder(parent.as_deref(), a)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                FileClient::Dav(c) => {
                    c.create_folder(parent.as_deref().unwrap_or(&c.root), a)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                FileClient::OneDrive(c) => {
                    c.create_folder(parent.as_deref(), a)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            status = Some(Status::FolderCreated);
        }
        "upload" | "replace" => {
            let node = if action == "replace" {
                match dir.selected(selected)? {
                    Entry::Remote(n) if n.my_rights.modify() && !n.is_directory() => Some(n),
                    _ => return Err("This file cannot be replaced.".into()),
                }
            } else {
                if !dir.can_create {
                    return Err("You cannot upload into this folder.".into());
                }
                None
            };
            let path = local_path.ok_or("Choose a file to upload.")?;
            let name = node.as_ref().map(|n| n.name.clone()).unwrap_or_else(|| {
                safe_name(&path.file_name().unwrap_or_default().to_string_lossy())
            });
            let parent = dir.parent();
            match dir.client.as_mut().ok_or("Storage is disconnected.")? {
                FileClient::Jmap(c) => {
                    c.upload(
                        parent.as_deref(),
                        &name,
                        &path,
                        node.as_ref().map(|n| n.id.as_str()),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                }
                FileClient::Dav(c) => c
                    .upload(
                        parent.as_deref().unwrap_or(&c.root),
                        &name,
                        &path,
                        node.as_ref(),
                    )
                    .await
                    .map_err(|e| e.to_string())?,
                FileClient::OneDrive(c) => {
                    c.upload(parent.as_deref(), &name, &path, node.as_ref())
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            status = Some(Status::Uploaded);
        }
        "copy-space" => {
            let Entry::Remote(node) = dir.selected(selected)? else {
                return Err("Select a storage file or folder.".into());
            };
            if !node.my_rights.may_read {
                return Err("You cannot read this file.".into());
            }
            let (target, path) = b.split_once('|').ok_or("Invalid destination.")?;
            let Some(FileClient::Jmap(source)) = dir.client.as_ref() else {
                return Err("Copy between storage spaces requires JMAP.".into());
            };
            if !source.accounts.iter().any(|account| account.id == target) {
                return Err("Storage space is unavailable.".into());
            }
            let source_id = source.account_id.clone();
            let source_state = source.state.clone().ok_or("Refresh before copying.")?;
            if target == source_id {
                let parent = dir.destination(path).await?;
                let Some(FileClient::Jmap(client)) = dir.client.as_mut() else {
                    unreachable!()
                };
                client
                    .copy(&node.id, parent.as_deref(), a)
                    .await
                    .map_err(|e| e.to_string())?;
            } else {
                let client = core
                    .connect_files(dir.account_id().ok_or("Select an account.")?, &dir.settings)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut destination = FilesService {
                    client: Some(client),
                    ..Default::default()
                };
                let Some(FileClient::Jmap(client)) = destination.client.as_mut() else {
                    return Err("JMAP connection required.".into());
                };
                client.select_account(target).map_err(|e| e.to_string())?;
                client.list(None, "", 0).await.map_err(|e| e.to_string())?;
                let parent = destination.destination(path).await?;
                let Some(FileClient::Jmap(client)) = destination.client.as_mut() else {
                    unreachable!()
                };
                client.collision = dir.collision;
                client.compare_case_insensitively = dir.case_insensitive;
                let copied = client
                    .copy_from_account(&source_id, &source_state, &node.id, parent.as_deref(), a)
                    .await;
                // A copy that stopped halfway has changed the storage too.
                if let Some(FileClient::Jmap(source)) = dir.client.as_mut() {
                    source.moves.append(&mut client.moves);
                }
                copied.map_err(|e| e.to_string())?;
            }
            status = Some(Status::CopiedToSpace);
        }
        "rename" | "move" | "copy" | "delete" | "share" | "unshare" | "lock" | "unlock"
        | "metadata" | "remove-property" => {
            let Entry::Remote(node) = dir.selected(selected)? else {
                return Err("Email attachments cannot be changed in storage.".into());
            };
            match action {
                "metadata" | "remove-property" if !node.my_rights.modify() => {
                    return Err("You cannot change this file’s properties.".into());
                }
                "rename" | "move" if !node.my_rights.rename() => {
                    return Err("You cannot move or rename this file.".into());
                }
                "delete" if !node.my_rights.delete() => {
                    return Err("You cannot delete this file.".into());
                }
                "share" | "unshare" if !node.my_rights.may_share => {
                    return Err("You cannot change sharing for this file.".into());
                }
                _ => {}
            }
            let parent = if matches!(action, "move" | "copy") {
                dir.destination(b).await?
            } else {
                dir.parent()
            };
            let mut place = None;
            match dir.client.as_mut().ok_or("Storage is disconnected.")? {
                FileClient::Jmap(c) => {
                    match action {
                        "metadata"=> {
                            let dates=a.split('|').collect::<Vec<_>>();
                            if dates.len()!=3 {return Err("Invalid dates.".into());}
                            let mut patch=json!({});
                            if !node.is_directory() {patch["executable"]=json!(b.contains('x'));}
                            for (key,date) in ["created","modified","accessed"].iter().zip(dates) {
                                if !date.is_empty() {
                                    let parsed=chrono::DateTime::parse_from_rfc3339(date).map_err(|_|format!("Enter a valid {key} date with its UTC offset."))?;
                                    patch[*key]=json!(parsed.with_timezone(&chrono::Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs,true));
                                }
                            }
                            c.update(&node.id,patch).await
                        }
                        "rename"=>{c.update(&node.id,json!({"name":a})).await},
                        "move"=>{c.update(&node.id,json!({"name":a,"parentId":parent})).await},
                        "copy"=>{c.copy(&node.id,parent.as_deref(),a).await},
                        "delete"=>{c.delete(&node.id,true).await},
                        "share"|"unshare"=> {
                            if a.is_empty() || a.len()>256 {return Err("Enter a recipient account ID.".into());}
                            let recipient=c.resolve_principal(a).await.map_err(|e|e.to_string())?;
                            let key=format!("shareWith/{}",recipient.replace('~',"~0").replace('/',"~1"));
                            let rights=if action=="unshare" {serde_json::Value::Null} else if c.modern() {json!({"mayRead":true,"mayAddChildren":b.contains('a'),"mayRename":b.contains('r'),"mayDelete":b.contains('d'),"mayModifyContent":b.contains('w'),"mayShare":b.contains('s')})} else {json!({"mayRead":true,"mayWrite":b.chars().any(|c|"ward".contains(c)),"mayShare":b.contains('s')})};
                            c.update(&node.id,json!({key:rights})).await
                        }
                        _=>return Err("Locks are available through WebDAV.".into())
                    }.map_err(|e|e.to_string())?;
                }
                FileClient::Dav(c) => match action {
                    "rename" | "move" | "copy" => c
                        .relocate_with_policy(
                            &node,
                            parent.as_deref().unwrap_or(&c.root),
                            a,
                            action == "copy",
                            dir.collision,
                        )
                        .await
                        .map(|now| place = (action != "copy").then_some(now)),
                    "delete" => c.delete(&node).await,
                    "metadata" | "remove-property" => {
                        let (namespace, name) = b
                            .split_once('|')
                            .unwrap_or(("urn:flectar:files", "description"));
                        c.patch_property(
                            &node,
                            namespace,
                            name,
                            if action == "remove-property" {
                                None
                            } else {
                                Some(a)
                            },
                        )
                        .await
                    }
                    "share" | "unshare" => {
                        let mut privileges = vec!["read"];
                        for (flag, right) in [
                            ('w', "write-content"),
                            ('p', "write-properties"),
                            ('a', "bind"),
                            ('d', "unbind"),
                            ('s', "write-acl"),
                        ] {
                            if b.contains(flag) {
                                privileges.push(right);
                            }
                        }
                        c.share_privileges(&node, a, &privileges, action == "unshare")
                            .await
                    }
                    "lock" => {
                        c.lock_with_options(
                            &node,
                            b.contains('s'),
                            b.contains('r'),
                            a.parse().unwrap_or(300),
                        )
                        .await
                    }
                    "unlock" => c.unlock(&node).await,
                    _ => unreachable!(),
                }
                .map_err(|e| e.to_string())?,
                FileClient::OneDrive(c) => match action {
                    "rename" => {
                        c.rename(&node, a).await.map_err(|e| e.to_string())?;
                    }
                    "move" => {
                        c.move_item(&node, parent.as_deref(), a)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    "copy" => {
                        c.copy(&node, parent.as_deref(), a)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    "delete" => {
                        c.delete(&node).await.map_err(|e| e.to_string())?;
                    }
                    "share" => {
                        if a.trim().is_empty() {
                            // Told at once: no later failure may lose it.
                            return c
                                .create_link(&node.id, b.contains('w'))
                                .await
                                .map(|link| Output::Status(Status::LinkCreated(link)))
                                .map_err(|e| e.to_string());
                        } else {
                            c.invite(&node.id, a, b.contains('w'))
                                .await
                                .map_err(|e| e.to_string())?;
                        }
                    }
                    "unshare" => {
                        c.unshare(&node.id, a).await.map_err(|e| e.to_string())?;
                    }
                    "metadata" | "remove-property" => {
                        return Err(
                            "Editing custom properties is not supported on OneDrive.".into()
                        );
                    }
                    "lock" | "unlock" => {
                        return Err("Locks are available through WebDAV.".into());
                    }
                    _ => unreachable!(),
                },
            }
            if let Some(now) = place {
                let was = dir.identity(&Entry::Remote(node.clone()));
                let now = dir.identity(&Entry::Remote(FileNode { id: now, ..node }));
                dir.moved = Some((was, now));
            }
            status = Some(Status::Updated);
        }
        "refresh" | "more" => {}
        _ => return Err("Unknown file action.".into()),
    }
    let shown = status.is_some().then(|| dir.entries.clone());
    if let Err(error) = dir.refresh(core, action == "more").await {
        let Some(shown) = shown else {
            return Err(error);
        };
        // The change itself is made, and must not be made again.
        if !dir.awaits_onedrive() {
            dir.entries = shown;
        }
        return Ok(Output::Status(Status::ListNotRead));
    }
    if dir.awaits_onedrive() {
        return Ok(Output::Status(Status::Quiet));
    }
    Ok(Output::Status(status.unwrap_or_else(|| dir.counted())))
}
async fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| e.to_string())?;
    let mut data = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut data)
        .await
        .map_err(|e| e.to_string())?;
    if data.len() > limit {
        return Err("File exceeds the transfer limit.".into());
    }
    Ok(data)
}
fn safe_name(name: &str) -> String {
    if files::validate_name(name).is_ok() {
        name.into()
    } else {
        "download".into()
    }
}
/// The name an upload is staged and sent under: the name the user picked the
/// file by, or the local file's own name.
fn upload_name<'a>(source: &'a Path, picked: Option<&'a str>) -> Result<&'a std::ffi::OsStr> {
    match picked {
        Some(name) => {
            files::validate_name(name).map_err(|error| error.to_string())?;
            Ok(std::ffi::OsStr::new(name))
        }
        None => source
            .file_name()
            .ok_or_else(|| "Invalid file name.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uploads_keep_the_picked_name() {
        let source = Path::new("/cache/imports/import-123.pdf");
        assert_eq!(
            upload_name(source, Some("Report 2026.pdf")).unwrap(),
            "Report 2026.pdf"
        );
        assert_eq!(upload_name(source, None).unwrap(), "import-123.pdf");
        assert!(upload_name(source, Some("../escape")).is_err());
        assert!(upload_name(source, Some("")).is_err());
    }
}
