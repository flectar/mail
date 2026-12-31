//! Durable projections and operation history. Every projection update and its
//! sync cursor commit in the same SQLite transaction.
use super::{ConnectionSettings, FileNode, dav::Contents, jmap::StateMove};
use crate::{Core, db::Db, error::Result};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use std::fmt::Write as _;

#[derive(Clone, Debug)]
pub struct Operation {
    pub id: i64,
    pub action: String,
    pub state: String,
    pub error: String,
    pub bytes: u64,
    /// The folder it was made in, from the top.
    pub folder: String,
    /// The file or folder it is about.
    pub name: String,
    pub directory: bool,
}
/// Why nobody knows whether a change went through that was cut off.
pub(super) const CANCELLED: &str = "Cancelled before the server answered.";
/// The same after the app was closed.
pub(super) const CLOSED: &str = "The app was closed before the server answered.";
/// Why an upload can't go on whose file wasn't kept yet.
pub(super) const NOT_COMPLETE: &str =
    "The upload was interrupted before it was sent. Choose the file again.";
/// The latest changes, and those that still wait or need a look, however old
/// they are. The newest comes first, so a change keeps its place when it is
/// settled.
pub async fn operations(db: &Db, account: i64) -> Result<Vec<Operation>> {
    db.read(move |c| {
        let mut query=c.prepare("SELECT * FROM (SELECT id,action,state,COALESCE(error,''),progress_bytes,payload_json FROM operations WHERE account_id=?1 ORDER BY state IN ('queued','uncertain') DESC,id DESC LIMIT 100) ORDER BY id DESC")?;
        let rows=query.query_map([account],|r|{
            let payload=r.get::<_,String>(5)?;
            let payload=serde_json::from_str::<serde_json::Value>(&payload).unwrap_or_default();
            let (folder,name)=folder_and_name(&payload);
            let action=r.get::<_,String>(1)?;
            let directory=action=="folder"||FileNode::deserialize(&payload["node"]).is_ok_and(|node|node.is_directory());
            Ok(Operation{id:r.get(0)?,action,state:r.get(2)?,error:r.get(3)?,bytes:r.get::<_,i64>(4)?.max(0) as u64,folder,name,directory})
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await
}

fn folder_and_name(payload: &serde_json::Value) -> (String, String) {
    let name = payload["stagedName"]
        .as_str()
        .or_else(|| payload["node"]["name"].as_str())
        .or_else(|| payload["a"].as_str())
        .unwrap_or("");
    let folders = payload["history"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|node| node["name"].as_str())
        .collect::<Vec<_>>();
    (format!("/{}", folders.join(" / ")), name.to_owned())
}

impl Core {
    pub(crate) async fn recover_files(&self) -> Result<()> {
        let accounts = self
            .list_account_configs()
            .await?
            .into_iter()
            .map(|a| a.id)
            .collect::<Vec<_>>();
        // Migrate the earlier branch's settings idempotently. The original is
        // deleted only after the destination commit succeeds.
        let legacy = self
            .db
            .read(|c| {
                let mut q =
                    c.prepare("SELECT key,value FROM app_settings WHERE key LIKE 'files:%'")?;
                Ok(
                    q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                )
            })
            .await?;
        for (key, value) in legacy {
            if let Some(id) = key
                .strip_prefix("files:")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|id| accounts.contains(id))
            {
                let _: ConnectionSettings = serde_json::from_str(&value)?;
                self.files_db.write(move |c| { c.execute("INSERT OR IGNORE INTO connections(account_id,settings_json,updated_at) VALUES(?1,?2,?3)",params![id,value,chrono::Utc::now().timestamp_millis()])?; Ok(()) }).await?;
            }
            self.db
                .write(move |c| {
                    c.execute("DELETE FROM app_settings WHERE key=?1", [key])?;
                    Ok(())
                })
                .await?;
        }
        self.files_db.write(move |c| {
            let tx=c.transaction()?;
            let ids={let mut q=tx.prepare("SELECT account_id FROM connections")?;q.query_map([],|r| r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?};
            for id in ids { if !accounts.contains(&id) { tx.execute("DELETE FROM connections WHERE account_id=?1",[id])?; } }
            tx.execute("UPDATE operations SET state='uncertain',error=?2,updated_at=?1 WHERE state='running'",params![chrono::Utc::now().timestamp_millis(),CLOSED])?;
            tx.execute("UPDATE operations SET state='failed',error=?1 WHERE state='preparing'",[NOT_COMPLETE])?;
            tx.commit()?; Ok(())
        }).await?;
        self.prune_file_staging().await
    }
    async fn prune_file_staging(&self) -> Result<()> {
        let pending=self.files_db.read(|c| {
            let mut q=c.prepare("SELECT account_id,id FROM operations WHERE state IN ('queued','running','uncertain')")?;
            Ok(q.query_map([],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?)))?.collect::<rusqlite::Result<std::collections::HashSet<_>>>()?)
        }).await?;
        let mut accounts =
            match tokio::fs::read_dir(self.paths.data_dir.join("file_transfers")).await {
                Ok(e) => e,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e.into()),
            };
        while let Some(account) = accounts.next_entry().await? {
            if !account.file_type().await?.is_dir() {
                continue;
            }
            let Ok(account_id) = account.file_name().to_string_lossy().parse::<i64>() else {
                continue;
            };
            let mut jobs = tokio::fs::read_dir(account.path()).await?;
            while let Some(job) = jobs.next_entry().await? {
                if !job.file_type().await?.is_dir() {
                    continue;
                }
                let Ok(id) = job.file_name().to_string_lossy().parse::<i64>() else {
                    continue;
                };
                if !pending.contains(&(account_id, id)) {
                    tokio::fs::remove_dir_all(job.path()).await?;
                }
            }
        }
        Ok(())
    }
}

pub async fn space(
    db: &Db,
    account: i64,
    remote: String,
    name: String,
    protocol: &str,
) -> Result<i64> {
    let protocol = protocol.to_owned();
    let (of, named) = (remote.clone(), name.clone());
    let known = db.read(move |c| {
        let sql = "SELECT id FROM spaces WHERE account_id=?1 AND remote_id=?2 AND name=?3";
        Ok(c.query_row(sql, params![account, of, named], |r| r.get(0))
            .optional()?)
    });
    if let Some(id) = known.await? {
        return Ok(id);
    }
    db.write(move |c| {
        c.execute("INSERT INTO spaces(account_id,remote_id,name,protocol) VALUES(?1,?2,?3,?4) ON CONFLICT(account_id,remote_id) DO UPDATE SET name=excluded.name",params![account,remote,name,protocol])?;

        Ok(c.query_row("SELECT id FROM spaces WHERE account_id=?1 AND remote_id=?2",params![account,remote],|r|r.get(0))?)
    }).await
}
/// Puts `node` in, and returns whether it wasn't there like that already.
pub(crate) fn upsert(c: &rusqlite::Connection, space: i64, node: &FileNode) -> Result<bool> {
    let changed = c.prepare_cached("INSERT INTO nodes(space_id,remote_id,parent_id,name,media_type,node_json) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(space_id,remote_id) DO UPDATE SET parent_id=excluded.parent_id,name=excluded.name,media_type=excluded.media_type,node_json=excluded.node_json WHERE (parent_id,name,media_type,node_json) IS NOT (excluded.parent_id,excluded.name,excluded.media_type,excluded.node_json)")?
        .execute(params![space,node.id,node.parent_id,node.name,node.media_type,serde_json::to_string(node)?])?;
    Ok(changed > 0)
}
/// Puts in all that a folder has, and writes only what differs. Returns
/// whether any of its files and folders did.
fn put_listing(
    c: &rusqlite::Connection,
    space: i64,
    parent: Option<&str>,
    nodes: &[FileNode],
    query: Option<&str>,
    token: Option<&str>,
) -> Result<bool> {
    // Apply moves before pruning. A promoted child must survive removal of
    // its former parent, while deleted/revoked subtrees must leave search
    // and the offline cache immediately after a complete folder refresh.
    let mut changed = false;
    let mut files = Vec::new();
    for node in nodes {
        if upsert(c, space, node)? {
            changed = true;
            if !node.is_directory() {
                files.push(&node.id);
            }
        }
    }
    // One of them may have been a folder until now.
    let files = serde_json::to_string(&files)?;
    c.execute("DELETE FROM collections WHERE space_id=?1 AND parent_id IN (SELECT value FROM json_each(?2))", params![space,files])?;
    let ids = serde_json::to_string(&nodes.iter().map(|n| &n.id).collect::<Vec<_>>())?;
    let removed = "WITH RECURSIVE removed(remote_id) AS (
        SELECT remote_id FROM nodes WHERE space_id=?1 AND parent_id IS ?2
          AND remote_id NOT IN (SELECT value FROM json_each(?3))
        UNION
        SELECT remote_id FROM nodes WHERE space_id=?1
          AND parent_id IN (SELECT value FROM json_each(?4))
        UNION
        SELECT n.remote_id FROM nodes n JOIN removed r ON n.parent_id=r.remote_id WHERE n.space_id=?1
    )";
    for (table, key) in [
        ("content_cache", "remote_id"),
        ("collections", "parent_id"),
        ("nodes", "remote_id"),
    ] {
        let gone = c.execute(&format!("{removed} DELETE FROM {table} WHERE space_id=?1 AND {key} IN (SELECT remote_id FROM removed)"), params![space,parent,ids,files])?;
        changed |= gone > 0;
    }
    c.execute("INSERT INTO collections(space_id,parent_id,sync_token,query_state,complete,synced_at) VALUES(?1,?2,?3,?4,1,?5) ON CONFLICT(space_id,parent_id) DO UPDATE SET sync_token=excluded.sync_token,query_state=excluded.query_state,complete=1,synced_at=excluded.synced_at WHERE (sync_token,query_state,complete) IS NOT (excluded.sync_token,excluded.query_state,1)",params![space,parent.unwrap_or_default(),token,query,chrono::Utc::now().timestamp_millis()])?;
    if changed {
        // Nobody looked yet at what is below, so the next check goes there.
        c.execute(
            "WITH RECURSIVE above(id) AS (
                SELECT ?2
                UNION
                SELECT n.parent_id FROM above a JOIN nodes n ON n.space_id=?1 AND n.remote_id=a.id
            )
            UPDATE collections SET etag=NULL WHERE space_id=?1 AND etag IS NOT NULL
              AND parent_id IN (SELECT ifnull(id,'') FROM above)",
            params![space, parent],
        )?;
    }
    Ok(changed)
}
/// Puts in what the view read of a folder. Returns whether anything in it
/// wasn't known like that.
pub async fn replace_collection(
    db: &Db,
    space: i64,
    parent: Option<String>,
    nodes: Vec<FileNode>,
    state: Option<String>,
    query: Option<String>,
    token: Option<String>,
) -> Result<bool> {
    db.write(move |c| {
        let tx = c.transaction()?;
        let _ = state; // Only a complete account scan owns the global sync cursor.
        let changed = put_listing(
            &tx,
            space,
            parent.as_deref(),
            &nodes,
            query.as_deref(),
            token.as_deref(),
        )?;
        tx.commit()?;
        Ok(changed)
    })
    .await
}
/// What became of a listing that a check read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kept {
    Changed,
    Same,
    /// The folder isn't here any more.
    NoFolder,
    /// The storage isn't.
    NoStorage,
}
/// Puts in what a check read of a WebDAV folder. `tag` is the folder's own when
/// nothing is left to look at below it.
pub(super) async fn keep_listing(
    db: &Db,
    space: i64,
    parent: Option<String>,
    nodes: Vec<FileNode>,
    token: Option<String>,
    tag: Option<String>,
) -> Result<Kept> {
    db.write(move |c| {
        let tx = c.transaction()?;
        let (storage, folder) = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM spaces WHERE id=?1),
                    ?2 IS NULL OR EXISTS(SELECT 1 FROM nodes WHERE space_id=?1 AND remote_id=?2)",
            params![space, parent],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
        )?;
        if !storage {
            return Ok(Kept::NoStorage);
        }
        if !folder {
            return Ok(Kept::NoFolder);
        }
        let folder = parent.as_deref();
        let changed = put_listing(&tx, space, folder, &nodes, None, token.as_deref())?;
        if let Some(tag) = tag {
            put_tag(&tx, space, folder.unwrap_or_default(), &tag)?;
        }
        tx.commit()?;
        Ok(if changed { Kept::Changed } else { Kept::Same })
    })
    .await
}
fn put_tag(c: &rusqlite::Connection, space: i64, folder: &str, tag: &str) -> Result<()> {
    c.execute(
        "UPDATE collections SET etag=?3 WHERE space_id=?1 AND parent_id=?2 AND etag IS NOT ?3",
        params![space, folder, tag],
    )?;
    Ok(())
}
/// All that is below `folder` was looked at since it had `tag`.
pub(super) async fn know_by_tag(db: &Db, space: i64, folder: String, tag: String) -> Result<()> {
    db.write(move |c| put_tag(c, space, &folder, &tag)).await
}
/// What was kept with the listing of `folder`: its sync token, and the tag that
/// it had when all below it was known.
pub(super) async fn known_as(
    db: &Db,
    space: i64,
    folder: String,
) -> Result<(Option<String>, Option<String>)> {
    db.read(move |c| {
        let sql = "SELECT sync_token,etag FROM collections WHERE space_id=?1 AND parent_id=?2";
        let known = c.query_row(sql, params![space, folder], |r| Ok((r.get(0)?, r.get(1)?)));
        Ok(known.optional()?.unwrap_or_default())
    })
    .await
}
/// Those of `folders` that don't have the tag any more that they had when all
/// below them was known.
pub(super) async fn changed_by_tag(
    db: &Db,
    space: i64,
    folders: Vec<(String, Option<String>)>,
) -> Result<Vec<String>> {
    db.read(move |c| {
        let mut known = c.prepare(
            "SELECT 1 FROM collections WHERE space_id=?1 AND parent_id=?2 AND complete=1 AND etag=?3",
        )?;
        let mut changed = Vec::new();
        for (folder, tag) in folders {
            if !known.exists(params![space, folder, tag])? {
                changed.push(folder);
            }
        }
        Ok(changed)
    })
    .await
}
/// The folders that are known to be in `parent`.
pub(super) async fn folders_in(db: &Db, space: i64, parent: Option<String>) -> Result<Vec<String>> {
    db.read(move |c| {
        let mut rows = c.prepare(
            "SELECT remote_id FROM nodes WHERE space_id=?1 AND parent_id IS ?2 AND json_extract(node_json,'$.nodeType')='directory'",
        )?;
        let rows = rows.query_map(params![space, parent], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
    .await
}
/// Whether any folder was looked at with all that is below it, and had a tag.
pub(super) async fn has_tags(db: &Db, space: i64) -> Result<bool> {
    db.read(move |c| {
        let sql = "SELECT EXISTS(SELECT 1 FROM collections WHERE space_id=?1 AND etag IS NOT NULL)";
        Ok(c.query_row(sql, [space], |r| r.get(0))?)
    })
    .await
}
/// When every folder of `space` was looked into last.
pub(super) async fn looked_through(db: &Db, space: i64) -> Result<Option<i64>> {
    db.read(move |c| {
        let sql = "SELECT last_synced_at FROM spaces WHERE id=?1";
        Ok(c.query_row(sql, [space], |r| r.get(0))
            .optional()?
            .flatten())
    })
    .await
}
pub(super) async fn note_looked_through(db: &Db, space: i64) -> Result<()> {
    db.write(move |c| {
        c.execute(
            "UPDATE spaces SET last_synced_at=?2 WHERE id=?1",
            params![space, chrono::Utc::now().timestamp_millis()],
        )?;
        Ok(())
    })
    .await
}
pub async fn cached(
    db: &Db,
    space: i64,
    parent: Option<String>,
    query: String,
) -> Result<Vec<FileNode>> {
    let query = super::attachment_match_query(&query);
    db.read(move |c| {
        let mut q=c.prepare("SELECT node_json FROM nodes WHERE space_id=?1 AND (?3!='' OR parent_id IS ?2) AND (?3='' OR id IN (SELECT rowid FROM nodes_fts WHERE nodes_fts MATCH ?3)) ORDER BY name,remote_id LIMIT 10000")?;
        let mut rows = q.query(params![space, parent, query])?;
        let mut nodes = Vec::new();
        while let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            nodes.push(serde_json::from_str(&json)?);
        }
        Ok(nodes)
    }).await
}
/// All that is known to be in a WebDAV folder, or None when one of the folders
/// in it was never listed.
pub async fn contents(db: &Db, space: i64, folder: String) -> Result<Option<Contents>> {
    db.read(move |c| {
        let mut listed = c.prepare(
            "SELECT 1 FROM collections WHERE space_id=?1 AND parent_id=?2 AND complete=1",
        )?;
        let mut children =
            c.prepare("SELECT node_json FROM nodes WHERE space_id=?1 AND parent_id=?2")?;
        let mut nodes = Vec::new();
        let mut folders = vec![folder];
        while let Some(folder) = folders.pop() {
            if !listed.exists(params![space, folder])? {
                return Ok(None);
            }
            let mut rows = children.query(params![space, folder])?;
            while let Some(row) = rows.next()? {
                let node: FileNode = serde_json::from_str(&row.get::<_, String>(0)?)?;
                if node.is_directory() {
                    folders.push(node.id.clone());
                }
                nodes.push(node);
            }
        }
        Ok(Contents::of(&nodes))
    })
    .await
}
pub async fn selected_space(db: &Db, account: i64) -> Result<Option<i64>> {
    db.read(move |c|Ok(c.query_row("SELECT s.id FROM spaces s JOIN connections c ON c.account_id=s.account_id AND c.selected_space=s.remote_id WHERE s.account_id=?1",[account],|r|r.get(0)).optional()?)).await
}
/// Where the changes after the last complete scan of `space` start.
pub(crate) async fn cursor(db: &Db, space: i64) -> Result<Option<String>> {
    db.read(move |c| {
        Ok(
            c.query_row("SELECT state FROM spaces WHERE id=?1", [space], |r| {
                r.get(0)
            })?,
        )
    })
    .await
}
pub async fn begin(
    db: &Db,
    account: i64,
    space: Option<i64>,
    action: String,
    payload: String,
) -> Result<i64> {
    db.write(move |c| {let now=chrono::Utc::now().timestamp_millis();c.execute("INSERT INTO operations(account_id,space_id,action,payload_json,state,created_at,updated_at) VALUES(?1,?2,?3,?4,'queued',?5,?5)",params![account,space,action,payload,now])?;Ok(c.last_insert_rowid())}).await
}
/// How many changes of the account wait for a Resume.
pub async fn waiting(db: &Db, account: i64) -> Result<u32> {
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT count(*) FROM operations WHERE account_id=?1 AND state='queued'",
            [account],
            |r| r.get(0),
        )?)
    })
    .await
}
pub async fn finish(db: &Db, id: i64, state: &str, error: Option<String>) -> Result<()> {
    let state = state.to_owned();
    let bytes = super::progress::bytes().min(i64::MAX as u64) as i64;
    db.write(move |c| {
        c.execute(
            "UPDATE operations SET state=?2,error=?3,updated_at=?4,progress_bytes=MAX(progress_bytes,?5) WHERE id=?1",
            params![id, state, error, chrono::Utc::now().timestamp_millis(),bytes],
        )?;
        Ok(())
    })
    .await
}
/// The server is asked for a change from now on. Not even a power loss may undo
/// that, or the change would look as if it could be sent again.
pub async fn start(db: &Db, id: i64) -> Result<()> {
    db.write_durable(move |c| {
        c.execute(
            "UPDATE operations SET state='running',error=NULL,updated_at=?2 WHERE id=?1",
            params![id, chrono::Utc::now().timestamp_millis()],
        )?;
        Ok(())
    })
    .await
}
/// Settles the changes that were cut off, such as by Cancel or another choice of
/// accounts. Only for whoever holds `Core::file_work_lock`, so that nothing is
/// being sent now.
pub async fn interrupted(db: &Db) -> Result<()> {
    db.write(|c| {
        let tx = c.transaction()?;
        tx.execute(
            "UPDATE operations SET state='failed',error=?1 WHERE state='preparing'",
            [NOT_COMPLETE],
        )?;
        tx.execute(
            "UPDATE operations SET state='uncertain',error=?1,updated_at=?2 WHERE state='running'",
            params![CANCELLED, chrono::Utc::now().timestamp_millis()],
        )?;
        tx.commit()?;
        Ok(())
    })
    .await
}
/// Lets the changes still waiting follow what `operation` did to a storage. An
/// earlier one could undo it, so only later ones do, and uploads, which touch
/// nothing that is there. The others stay as they are, like those made in any
/// other state, and are refused on Resume.
pub async fn follow(db: &Db, account: i64, operation: i64, moves: Vec<StateMove>) -> Result<()> {
    if moves.is_empty() {
        return Ok(());
    }
    db.write(move |c| {
        let tx = c.transaction()?;
        for StateMove { storage, from, to } in moves {
            tx.execute(
                "UPDATE operations SET payload_json=json_set(payload_json,'$.state',?4) WHERE account_id=?1 AND state='queued' AND space_id=(SELECT id FROM spaces WHERE account_id=?1 AND remote_id=?2) AND json_extract(payload_json,'$.state')=?3 AND (id>?5 OR action='upload')",
                params![account, storage, from, to, operation],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
    .await
}
/// Whether a change made after `operation` went to the storage `target`, or may
/// have. A copy to another storage is kept with the one it comes from, which it
/// doesn't change.
pub async fn changed_later(db: &Db, account: i64, operation: i64, target: String) -> Result<bool> {
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE account_id=?1 AND id>?2 AND state IN ('completed','uncertain','running') AND (action!='copy-space' AND space_id=(SELECT id FROM spaces WHERE account_id=?1 AND remote_id=?3) OR action='copy-space' AND substr(json_extract(payload_json,'$.b'),1,length(?3)+1)=?3||'|'))",
            params![account, operation, target],
            |r| r.get(0),
        )?)
    })
    .await
}
pub async fn activity(db: &Db, account: i64) -> Result<String> {
    db.read(move |c| {
        let mut q=c.prepare("SELECT id,action,state,COALESCE(error,'') FROM operations WHERE account_id=?1 ORDER BY id DESC LIMIT 100")?;
        let mut rows = q.query([account])?;
        let mut activity = String::new();
        while let Some(row) = rows.next()? {
            if !activity.is_empty() {
                activity.push_str("\n\n");
            }
            let _ = write!(activity, "#{} · {} · {}\n{}",
                row.get::<_, i64>(0)?, row.get::<_, String>(1)?,
                row.get::<_, String>(2)?, row.get::<_, String>(3)?);
        }
        Ok(activity)
    }).await
}
