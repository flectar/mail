//! File storage and a paged, account-scoped attachment library.
//! Remote credentials stay in the core and are bound to the configured origin.
pub mod cache;
pub mod dav;
pub(crate) mod dav_check;
#[cfg(test)]
mod dav_check_tests;
pub mod jmap;
#[cfg(test)]
mod jmap_tests;
pub mod mail_search;
pub mod onedrive;
#[cfg(test)]
mod onedrive_tests;
pub mod progress;
#[cfg(test)]
#[path = "tests.rs"]
mod protocol_tests;
#[cfg(test)]
mod resume_tests;
pub mod service;
#[cfg(test)]
mod storage_tests;
pub mod store;
pub mod sync;
mod text_index;
pub(crate) mod transport;
#[cfg(test)]
mod webdav_tests;

use crate::{
    Core,
    error::{CoreError, Result},
    models::{AccountConfig, AuthKind, Provider},
    net::proxy::Owner,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use unicode_normalization::char::is_combining_mark;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CollisionPolicy {
    #[default]
    Reject,
    Rename,
    Replace,
    Newest,
}

pub const PAGE_SIZE: usize = 100;
pub const MAX_TRANSFER: usize = 512 * 1024 * 1024;

pub(crate) fn err(message: impl Into<String>) -> CoreError {
    CoreError::Other(message.into())
}

/// Only a leaf name: never allow remote names to become local paths.
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 255
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
    {
        return Err(err(
            "Enter a file name of 1–255 bytes without slashes or control characters.",
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rights {
    #[serde(default)]
    pub may_read: bool,
    #[serde(default)]
    pub may_add_children: bool,
    #[serde(default)]
    pub may_rename: bool,
    #[serde(default)]
    pub may_delete: bool,
    #[serde(default)]
    pub may_modify_content: bool,
    #[serde(default)]
    pub may_share: bool,
    // Older Stalwart FileNode drafts use one write right.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_write: bool,
}
impl Rights {
    /// FileNode ACLs are additive and inherited by descendants.
    pub(crate) fn inherit(&mut self, parent: &Self) {
        self.may_read |= parent.may_read;
        self.may_add_children |= parent.may_add_children;
        self.may_rename |= parent.may_rename;
        self.may_delete |= parent.may_delete;
        self.may_modify_content |= parent.may_modify_content;
        self.may_share |= parent.may_share;
        self.may_write |= parent.may_write;
    }
    pub fn add(&self) -> bool {
        self.may_add_children || self.may_write
    }
    pub fn rename(&self) -> bool {
        self.may_rename || self.may_write
    }
    pub fn delete(&self) -> bool {
        self.may_delete || self.may_write
    }
    pub fn modify(&self) -> bool {
        self.may_modify_content || self.may_write
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileNode {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub blob_id: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default, rename = "type")]
    pub media_type: Option<String>,
    #[serde(default)]
    pub node_type: Option<String>,
    #[serde(default)]
    pub modified: Option<String>,
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub accessed: Option<String>,
    #[serde(default, deserialize_with = "nullable_bool")]
    pub executable: bool,
    #[serde(default)]
    pub is_subscribed: Option<bool>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub my_rights: Rights,
    #[serde(default)]
    pub share_with: Option<serde_json::Value>,
    /// WebDAV opaque strong validator; never manufacture one.
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub locked: bool,
    /// The folder or file that a OneDrive shortcut leads to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The path a link in a JMAP storage leads to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_target: Option<Box<[String]>>,
    /// What tells whether something in a OneDrive folder has changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive_contents: Option<DriveContents>,
}

/// What Graph says of all that is in a folder, along with the folder's
/// `modified`, which moves on with it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveContents {
    /// The cTag, which only a personal OneDrive gives a folder.
    pub tag: Option<String>,
    pub size: Option<u64>,
    /// How many files and folders are right in it.
    pub children: Option<u64>,
}
fn nullable_bool<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<bool, D::Error> {
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(false))
}

impl FileNode {
    pub fn is_directory(&self) -> bool {
        self.node_type
            .as_deref()
            .map_or(self.blob_id.is_none(), |kind| kind == "directory")
    }

    /// It is in someone else's OneDrive.
    pub fn is_foreign(&self) -> bool {
        self.id.starts_with("drive:")
    }

    /// Where what is in this file or folder is.
    pub fn place(&self) -> &str {
        self.target.as_deref().unwrap_or(&self.id)
    }
}

#[derive(Clone, Debug)]
pub struct AttachmentFile {
    pub remote: Option<mail_search::RemoteAttachment>,
    pub id: i64,
    pub account_id: i64,
    pub thread_id: Option<i64>,
    pub filename: String,
    pub media_type: String,
    pub size: u64,
    pub sender: String,
    pub subject: String,
    pub date: i64,
    pub cached: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionSettings {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub webdav: bool,
    /// Set only when the user connects OneDrive. Left out otherwise, so that
    /// the other storages' settings read as they did before there was one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub onedrive: bool,
}

/// Whether Files can open the account's OneDrive, if the user connects it.
pub(crate) fn offers_onedrive(config: &AccountConfig) -> bool {
    config.provider == Provider::Microsoft
        && config.auth_kind == AuthKind::Oauth2
        && !config.is_shared_mailbox()
}

fn attachment_match_query(query: &str) -> String {
    let mut output = String::new();
    for word in query
        .split(|c: char| !c.is_alphanumeric() && !is_combining_mark(c))
        .filter(|s| !s.is_empty())
        .take(32)
    {
        if !output.is_empty() {
            output.push_str(" AND ");
        }
        output.push_str(&crate::search::starting(word));
    }
    output
}

fn attachment_page(
    conn: &rusqlite::Connection,
    account: Option<i64>,
    query: &str,
    before: Option<i64>,
) -> Result<Vec<AttachmentFile>> {
    let mut stmt = conn.prepare(concat!(
                "SELECT a.id, m.account_id, m.thread_id, COALESCE(NULLIF(a.filename,''),'attachment'),
                 COALESCE(a.mime_type,'application/octet-stream'), COALESCE(a.size,0),
                 trim(COALESCE(m.from_name,'') || ' ' || COALESCE(m.from_addr,'')), m.subject, m.date,
                 a.file_path IS NOT NULL FROM attachments a JOIN messages m ON m.id=a.message_id
                 WHERE (?1 IS NULL OR m.account_id=?1) AND (?2 IS NULL OR a.id < ?2)
                 AND ", crate::db::repo::is_a_file!("a"), "
                 AND (?3='' OR a.id IN (SELECT rowid FROM attachment_files_fts WHERE attachment_files_fts MATCH ?3) OR a.id IN (SELECT rowid FROM attachment_text_fts WHERE attachment_text_fts MATCH ?3))
                 ORDER BY a.id DESC LIMIT ?4"))?;
    Ok(stmt
        .query_map(
            params![account, before, query, (PAGE_SIZE + 1) as i64],
            |r| {
                Ok(AttachmentFile {
                    remote: None,
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    thread_id: r.get(2)?,
                    filename: crate::mime::shown_attachment_name(&r.get::<_, String>(3)?),
                    media_type: r.get(4)?,
                    size: r.get::<_, i64>(5)?.max(0) as u64,
                    sender: r.get(6)?,
                    subject: r.get(7)?,
                    date: r.get(8)?,
                    cached: r.get(9)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

impl Core {
    /// SQL pagination never hydrates message bodies or marks messages read.
    /// Lists every part that counts as a file by its headers, leaving out the
    /// images a body shows through `cid:` links, as signatures' logos.
    pub async fn attachment_files(
        &self,
        account: Option<i64>,
        query: String,
        before: Option<i64>,
    ) -> Result<Vec<AttachmentFile>> {
        if query.len() > 1024 {
            return Err(err("Search is too long."));
        }
        let query = attachment_match_query(&query);
        self.db
            .read(move |conn| attachment_page(conn, account, &query, before))
            .await
    }
    pub async fn file_connection_settings(&self, account: i64) -> Result<ConnectionSettings> {
        self.files_db
            .read(move |conn| {
                let value: Option<String> = conn
                    .query_row(
                        "SELECT settings_json FROM connections WHERE account_id=?1",
                        [account],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok(value
                    .map(|v| serde_json::from_str(&v))
                    .transpose()?
                    .unwrap_or_default())
            })
            .await
    }
    pub async fn save_file_connection_settings(
        &self,
        account: i64,
        settings: ConnectionSettings,
    ) -> Result<()> {
        let value = serde_json::to_string(&settings)?;
        let anew = self.files_db.write(move |conn| {
            let tx=conn.transaction()?;
            let old:Option<String>=tx.query_row("SELECT settings_json FROM connections WHERE account_id=?1",[account],|r|r.get(0)).optional()?;
            let connected=old.is_some();
            let same=old.is_some_and(|old|serde_json::from_str::<ConnectionSettings>(&old).ok().as_ref()==Some(&settings));
            if connected && !same {
                tx.execute("UPDATE operations SET state='cancelled',error='Storage connection changed. Select the source and destination again.' WHERE account_id=?1 AND state IN ('preparing','queued')",[account])?;
                tx.execute("DELETE FROM spaces WHERE account_id=?1",[account])?;
                tx.execute("UPDATE connections SET selected_space=NULL WHERE account_id=?1",[account])?;
            }
            tx.execute("INSERT INTO connections(account_id,settings_json,updated_at) VALUES(?1,?2,?3) ON CONFLICT(account_id) DO UPDATE SET settings_json=excluded.settings_json,updated_at=excluded.updated_at",params![account,value,chrono::Utc::now().timestamp_millis()])?;
            tx.commit()?; Ok(!same)
        }).await?;
        // The view saves them each time it connects and before every change.
        if anew {
            self.file_attention.connected_anew(account);
        }
        Ok(())
    }
    /// Grants Microsoft Graph `Files.ReadWrite` consent if not already granted,
    /// and checks that the account has an accessible OneDrive.
    pub async fn authorize_onedrive_files(
        &self,
        account: i64,
        open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    ) -> Result<()> {
        let token = self
            .graph_token_with_consent(account, crate::oauth::providers::MS_FILES_SCOPE, open_url)
            .await?;
        self.tokens.forget_graph_files(account).await;
        onedrive::OneDriveClient::connect_as(
            Owner::Account(account),
            &onedrive::api(&self.paths),
            onedrive::Access::Token(token),
        )
        .await?;
        Ok(())
    }

    /// Forgets an account's storage and what is kept of it on this device.
    /// Nothing changes in the storage itself.
    pub(crate) async fn disconnect_files(&self, account: i64) -> Result<()> {
        self.files_db
            .write(move |conn| {
                conn.execute("DELETE FROM connections WHERE account_id=?1", [account])?;
                Ok(())
            })
            .await?;
        self.tokens.forget_graph_files(account).await;
        for directory in [
            self.paths.files_cache_dir(account),
            self.paths.files_staging_dir(account),
        ] {
            match tokio::fs::remove_dir_all(directory).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn files_account(&self, account: i64) -> Result<AccountConfig> {
        let configs = self.list_account_configs().await?;
        let config = configs.into_iter().find(|a| a.id == account);
        config.ok_or_else(|| err("Account was removed."))
    }

    /// Whom a WebDAV or JMAP storage of the account is asked as: the account
    /// that signs in, its user name and its password.
    async fn files_sign_in(
        &self,
        config: &AccountConfig,
    ) -> Result<(AccountConfig, String, String)> {
        if config.auth_kind != AuthKind::Password {
            return Err(err(
                "Connect storage using a Stalwart password or application-password account.",
            ));
        }
        // A shared mailbox signs in as the account it was added from.
        let (config, secret) =
            crate::jmap::client::sign_in(&self.db, &self.credentials, config).await?;
        let user = match config.username.is_empty() {
            true => config.email.clone(),
            false => config.username.clone(),
        };
        Ok((config, user, secret))
    }

    /// The account's WebDAV storage, to read its folders. Asks the server
    /// nothing yet.
    async fn webdav_to_read(&self, account: i64, endpoint: &str) -> Result<dav::DavClient> {
        let config = self.files_account(account).await?;
        let (_, user, secret) = self.files_sign_in(&config).await?;
        dav::DavClient::unasked(Owner::Account(account), endpoint, &user, &secret)
    }

    pub async fn connect_files(
        &self,
        account: i64,
        settings: &ConnectionSettings,
    ) -> Result<FileClient> {
        let config = self.files_account(account).await?;
        if settings.onedrive {
            if !offers_onedrive(&config) {
                return Err(err("Connect OneDrive using a Microsoft OAuth account."));
            }
            return Ok(FileClient::OneDrive(
                onedrive::OneDriveClient::connect_as(
                    Owner::Account(account),
                    &onedrive::api(&self.paths),
                    onedrive::Access::Account(self.tokens.clone(), account),
                )
                .await?,
            ));
        }
        let (config, user, secret) = self.files_sign_in(&config).await?;
        if settings.webdav {
            Ok(FileClient::Dav(
                dav::DavClient::connect_as(
                    Owner::Account(account),
                    &settings.endpoint,
                    &user,
                    &secret,
                )
                .await?,
            ))
        } else {
            let endpoint = if settings.endpoint.is_empty() {
                &config.jmap_url
            } else {
                &settings.endpoint
            };
            let base = crate::jmap::client::normalize_base_url(endpoint, &config.email)?;
            Ok(FileClient::Jmap(
                jmap::FileClient::connect_as(
                    Owner::Account(account),
                    &base,
                    &user,
                    &secret,
                    config.jmap_account_id.as_deref(),
                )
                .await?,
            ))
        }
    }
}

pub enum FileClient {
    Jmap(jmap::FileClient),
    Dav(dav::DavClient),
    OneDrive(onedrive::OneDriveClient),
}

/// Stream a selected file with a fixed byte length. The opened handle pins the
/// source; a file growing during upload cannot exceed the advertised boundary.
pub(crate) async fn upload_body(path: &Path, limit: usize) -> Result<(reqwest::Body, u64)> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(err(
            "Select a regular file within the storage upload limit.",
        ));
    }
    let length = metadata.len();
    let progress = progress::begin(1, length);
    let stream =
        futures::stream::try_unfold((file.take(length), 0_u64), move |(mut file, read)| {
            let progress = progress.clone();
            async move {
                if read == length {
                    return Ok::<_, std::io::Error>(None);
                }
                let mut chunk = vec![0_u8; 64 * 1024];
                let count = file.read(&mut chunk).await?;
                if count == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "Upload file changed while reading",
                    ));
                }
                if let Some(p) = &progress {
                    p.advance(count as u64);
                }
                chunk.truncate(count);
                Ok(Some((chunk, (file, read + count as u64))))
            }
        });
    Ok((reqwest::Body::wrap_stream(stream), length))
}

pub(crate) async fn save_response(
    destination: &Path,
    mut response: reqwest::Response,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    if response
        .content_length()
        .is_some_and(|n| n > MAX_TRANSFER as u64)
    {
        return Err(err("File exceeds the download limit."));
    }
    let temp = tempfile::NamedTempFile::new_in(
        destination
            .parent()
            .ok_or_else(|| err("Invalid destination."))?,
    )?;
    let mut file = tokio::fs::File::from_std(temp.reopen()?);
    let progress = progress::begin(2, response.content_length().unwrap_or(0));
    let mut total = 0usize;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| err("Download interrupted."))?
    {
        if chunk.len() > MAX_TRANSFER.saturating_sub(total) {
            return Err(err("File exceeds the download limit."));
        }
        file.write_all(&chunk).await?;
        if let Some(p) = &progress {
            p.advance(chunk.len() as u64);
        }
        total += chunk.len();
    }
    file.sync_all().await?;
    drop(file);
    persist_new(temp, destination)
}
/// Attachment downloads use the existing single-flight cache, then copy via a
/// sibling temporary file so cancellation cannot leave a partial destination.
pub async fn save_cached_file(source: &Path, destination: &Path) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let metadata = tokio::fs::metadata(source).await?;
    if !metadata.is_file() {
        return Err(err("Select a regular file."));
    }
    let progress = progress::begin(3, metadata.len());
    let mut source = tokio::fs::File::open(source)
        .await?
        .take(MAX_TRANSFER as u64 + 1);
    let temp = tempfile::NamedTempFile::new_in(
        destination
            .parent()
            .ok_or_else(|| err("Invalid destination."))?,
    )?;
    let mut file = tokio::fs::File::from_std(temp.reopen()?);
    let mut count = 0;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = source.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read]).await?;
        count += read as u64;
        if let Some(p) = &progress {
            p.advance(read as u64);
        }
    }
    if count > MAX_TRANSFER as u64 {
        return Err(err("File exceeds the download limit."));
    }
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    persist_new(temp, destination)
}

/// Writes `bytes` to a new file at `destination`, by way of a sibling temporary
/// file as [`save_cached_file`] does.
pub(crate) async fn save_new_file(bytes: &[u8], destination: &Path) -> Result<()> {
    use tokio::io::AsyncWriteExt;
    let temp = tempfile::NamedTempFile::new_in(
        destination
            .parent()
            .ok_or_else(|| err("Invalid destination."))?,
    )?;
    let mut file = tokio::fs::File::from_std(temp.reopen()?);
    file.write_all(bytes).await?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    persist_new(temp, destination)
}

/// Moves a finished temporary file into place without replacing an existing
/// file; persist_noclobber closes the TOCTOU race where the filesystem can.
fn persist_new(temp: tempfile::NamedTempFile, destination: &Path) -> Result<()> {
    persist_or_rename(temp.persist_noclobber(destination), destination)
}

/// A no-clobber move needs RENAME_NOREPLACE or a hard link. Flatpak's document
/// portal refuses hard links, and eCryptfs, NFS or ntfs-3g underneath reject
/// the flag, so a plain rename finishes the save while the name is still free.
/// Two of them at once could both find it free, so they take turns.
fn persist_or_rename(
    attempt: std::result::Result<std::fs::File, tempfile::PersistError>,
    destination: &Path,
) -> Result<()> {
    let failed = match attempt {
        Ok(_) => return Ok(()),
        Err(failed) => failed,
    };
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let free = failed.error.kind() != std::io::ErrorKind::AlreadyExists
        && std::fs::symlink_metadata(destination)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    let result = if free {
        failed.file.persist(destination).map(drop)
    } else {
        Err(failed)
    };
    result.map_err(|e| err(format!("Could not save file: {}", e.error)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_path_names() {
        for name in ["", ".", "..", "../secret", "a/b", "a\\b", "a\n"] {
            assert!(validate_name(name).is_err());
        }
        assert!(validate_name("Résumé & budget.pdf").is_ok());
    }
    #[tokio::test]
    async fn save_does_not_clobber() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("original");
        let replacement = dir.path().join("replacement");
        std::fs::write(&original, b"original").unwrap();
        std::fs::write(&replacement, b"replacement").unwrap();
        let path = dir.path().join("file");
        save_cached_file(&original, &path).await.unwrap();
        assert!(save_cached_file(&replacement, &path).await.is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"original");
    }
    // A finished temporary file whose no-clobber move failed the way a hard
    // link does through Flatpak's document portal.
    fn refused_move(dir: &Path) -> std::result::Result<std::fs::File, tempfile::PersistError> {
        let mut temp = tempfile::NamedTempFile::new_in(dir).unwrap();
        std::io::Write::write_all(&mut temp, b"saved").unwrap();
        Err(tempfile::PersistError {
            error: std::io::ErrorKind::PermissionDenied.into(),
            file: temp,
        })
    }
    #[test]
    fn save_renames_when_noclobber_is_unsupported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        persist_or_rename(refused_move(dir.path()), &path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"saved");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn two_renames_at_once_do_not_replace_each_other() {
        let dir = tempfile::tempdir().unwrap();
        for round in 0..200 {
            let path = dir.path().join(format!("file {round}"));
            let start = std::sync::Barrier::new(2);
            let saved = std::thread::scope(|scope| {
                let save = || {
                    let temp = refused_move(dir.path());
                    start.wait();
                    persist_or_rename(temp, &path).is_ok()
                };
                let other = scope.spawn(save);
                [save(), other.join().unwrap()]
            });
            assert_ne!(saved[0], saved[1], "one of them has the name");
        }
    }
    // As when the app quits.
    #[tokio::test]
    async fn a_save_that_is_dropped_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let bytes = vec![0; 64 * 1024 * 1024];
        let files = || std::fs::read_dir(dir.path()).unwrap().count();
        tokio::select! {
            biased;
            _ = save_new_file(&bytes, &path) => panic!("it was to be dropped"),
            begun = async { files() } => assert_eq!(begun, 1),
        }
        assert_eq!(files(), 0);
    }
    #[test]
    fn rename_fallback_does_not_clobber() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, b"original").unwrap();
        assert!(persist_or_rename(refused_move(dir.path()), &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
