//! Account-scoped disk content cache. Remote identifiers never become paths.
use super::{FileClient, FileNode, err};
use crate::{Core, error::Result};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

pub async fn content(
    core: &Core,
    account: i64,
    space: i64,
    node: &FileNode,
    client: Option<&FileClient>,
    offline: bool,
) -> Result<PathBuf> {
    if !node.my_rights.may_read {
        return Err(err("You do not have permission to read this file."));
    }
    if node.is_directory() {
        return Err(err("Select a file."));
    }
    let validator = node
        .blob_id
        .as_deref()
        .filter(|id| !id.starts_with("http://") && !id.starts_with("https://"))
        .or(node.etag.as_deref())
        .unwrap_or("");
    // A OneDrive for work leaves the content's tag out of its changes, so a
    // copy is found by either tag: the content's, or the item's in its name.
    let version = node.etag.as_deref().unwrap_or(validator);
    let key = content_key(&[&space.to_string(), &node.id, version]);
    let directory = core.paths.files_cache_dir(account);
    let path = directory.join(&key);
    let lookup = (node.id.clone(), validator.to_owned(), key.clone());
    let recorded = core
        .files_db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT relative_path,byte_size FROM content_cache WHERE space_id=?1 AND remote_id=?2 AND (validator=?3 OR relative_path=?4)",
                params![space, lookup.0, lookup.1, lookup.2],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?)
        })
        .await?
        .map(|(name, size)| (directory.join(name), size));
    // A shortcut's tags don't tell whether the file it leads to changed.
    let known = offline || node.target.is_none();
    if known
        && !validator.is_empty()
        && let Some((path, size)) = recorded
        && tokio::fs::metadata(&path)
            .await
            .is_ok_and(|m| m.len() as i64 == size)
    {
        let remote = node.id.clone();
        core.files_db
            .write(move |c| {
                c.execute(
                    "UPDATE content_cache SET accessed_at=?3 WHERE space_id=?1 AND remote_id=?2",
                    params![space, remote, chrono::Utc::now().timestamp_millis()],
                )?;
                Ok(())
            })
            .await?;
        return Ok(path);
    }
    if offline {
        return Err(err(
            "This file is not available offline. Connect and choose Keep offline first.",
        ));
    }
    tokio::fs::create_dir_all(&directory).await?;
    // Reserve the bounded transfer maximum when the server omitted its size.
    let reserve = super::MAX_TRANSFER as i64;
    trim(core, account, CACHE_BUDGET - reserve).await?;
    // A per-core operation lock serializes duplicate downloads and cache writes.
    // The copy that is there stays until the new one is complete.
    let fresh = directory.join(content_key(&[&key, "fresh"]));
    match tokio::fs::remove_file(&fresh).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    match client.ok_or_else(|| err("Storage is disconnected."))? {
        FileClient::Jmap(c) => c.download_to(node, &fresh).await?,
        FileClient::Dav(c) => c.download_to(node, &fresh).await?,
        FileClient::OneDrive(c) => c.download_to(node, &fresh).await?,
    }
    tokio::fs::rename(&fresh, &path).await?;
    let size = tokio::fs::metadata(&path).await?.len() as i64;
    let remote = node.id.clone();
    let validator = validator.to_owned();
    core.files_db.write(move |c|{c.execute("INSERT INTO content_cache(space_id,remote_id,validator,relative_path,byte_size,accessed_at) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(space_id,remote_id) DO UPDATE SET validator=excluded.validator,relative_path=excluded.relative_path,byte_size=excluded.byte_size,accessed_at=excluded.accessed_at",params![space,remote,validator,key,size,chrono::Utc::now().timestamp_millis()])?;Ok(())}).await?;
    Ok(path)
}

// Two GiB per account, including explicitly pinned files. Pins survive ordinary
// eviction, but server deletion/revocation and account removal take precedence.
const CACHE_BUDGET: i64 = 2 * 1024 * 1024 * 1024;

/// Hash identifiers without joining potentially large remote values. Keep the
/// NUL separators so existing disk cache names remain valid.
pub(super) fn content_key(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            hash.update(b"\0");
        }
        hash.update(part.as_bytes());
    }
    format!("{:x}", hash.finalize())
}

pub async fn pin(core: &Core, space: i64, remote: String, pinned: bool) -> Result<()> {
    core.files_db
        .write(move |c| {
            c.execute(
                "UPDATE content_cache SET pinned=?3 WHERE space_id=?1 AND remote_id=?2",
                params![space, remote, pinned],
            )?;
            Ok(())
        })
        .await
}
pub(crate) async fn trim(core: &Core, account: i64, budget: i64) -> Result<()> {
    let obsolete = core
        .files_db
        .write(move |c| trim_records(c, account, budget))
        .await?;
    for key in obsolete {
        if safe_key(&key) {
            let _ = tokio::fs::remove_file(core.paths.files_cache_dir(account).join(key)).await;
        }
    }
    sweep(core, account).await
}

fn trim_records(c: &mut rusqlite::Connection, account: i64, budget: i64) -> Result<Vec<String>> {
    let tx = c.transaction()?;
    let mut size: i64 = tx.query_row(
        "SELECT COALESCE(SUM(byte_size),0) FROM content_cache c JOIN spaces s ON s.id=c.space_id WHERE s.account_id=?1",
        [account], |r| r.get(0),
    )?;
    let mut candidates = Vec::new();
    if size > budget {
        let mut query = tx.prepare(
            "SELECT c.space_id,c.remote_id,c.relative_path,c.byte_size FROM content_cache c JOIN spaces s ON s.id=c.space_id WHERE s.account_id=?1 AND c.pinned=0 ORDER BY c.accessed_at,c.remote_id",
        )?;
        let mut rows = query.query([account])?;
        while size > budget {
            let Some(row) = rows.next()? else { break };
            let bytes: i64 = row.get(3)?;
            candidates.push((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ));
            size -= bytes;
        }
    }
    if size > budget {
        return Err(err(
            "Offline files fill the 2 GiB account cache. Release an offline copy before downloading another file.",
        ));
    }
    // Finish reading before deleting: mutating a table under an active SQLite
    // cursor can alter traversal. Retain only the prefix actually being evicted.
    let mut obsolete = Vec::with_capacity(candidates.len());
    for (space, remote, path) in candidates {
        tx.execute(
            "DELETE FROM content_cache WHERE space_id=?1 AND remote_id=?2",
            params![space, remote],
        )?;
        obsolete.push(path);
    }
    tx.commit()?;
    Ok(obsolete)
}

fn safe_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}
/// Remove crash leftovers and superseded blob versions. Only our opaque names
/// are touched; no server path can escape the account cache.
pub(crate) async fn sweep(core: &Core, account: i64) -> Result<()> {
    let keys=core.files_db.read(move |c| {let mut q=c.prepare("SELECT relative_path FROM content_cache c JOIN spaces s ON s.id=c.space_id WHERE s.account_id=?1")?;Ok(q.query_map([account],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<std::collections::HashSet<_>>>()?)}).await?;
    let mut entries = match tokio::fs::read_dir(core.paths.files_cache_dir(account)).await {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        let key = name.to_string_lossy();
        if safe_key(&key) && !keys.contains(key.as_ref()) && entry.file_type().await?.is_file() {
            tokio::fs::remove_file(entry.path()).await?;
        }
    }
    Ok(())
}
