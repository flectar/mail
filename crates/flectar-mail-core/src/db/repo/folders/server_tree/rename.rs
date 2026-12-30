//! Prepare the paths before asking the server to rename a folder. A path
//! can include a literal separator or a suffix added to distinguish two
//! folders on this device. Neither tells us the names of the parents.

use super::{Change, Folder, ServerTree, changed, remote_id};
use crate::db::repo;
use crate::error::Result;
use crate::models::MailProtocol;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet, hash_map::Entry};

pub(crate) struct ServerRename {
    source: ServerTree,
    paths: Vec<String>,
}

enum Destination {
    Free,
    Leftover(i64),
    Occupied,
}

fn destination(
    conn: &Connection,
    account: i64,
    path: &str,
    id: i64,
    protocol: MailProtocol,
) -> Result<Destination> {
    let other = conn
        .prepare_cached(
            "SELECT id, missing_on_server OR
                    (CASE WHEN ?4 THEN jmap_id ELSE ews_id END) IS NULL
             FROM folders WHERE account_id=?1 AND path=?2 AND id<>?3",
        )?
        .query_row(
            params![account, path, id, protocol == MailProtocol::Jmap],
            |row| {
                Ok(if row.get::<_, bool>(1)? {
                    Destination::Leftover(row.get(0)?)
                } else {
                    Destination::Occupied
                })
            },
        )
        .optional()?;
    Ok(other.unwrap_or(Destination::Free))
}

impl ServerRename {
    pub(crate) fn prepare(
        conn: &Connection,
        folder: &Folder,
        protocol: MailProtocol,
        name: &str,
        listing: Option<&HashMap<String, String>>,
    ) -> Result<Self> {
        let account = folder.account_id;
        let source = ServerTree::select(conn, account, protocol, folder.id, Change::Rename)?;
        let root = &source.members[0];
        if root.path != folder.path
            || root.parent != folder.parent_id
            || (protocol == MailProtocol::Jmap && Some(&root.remote) != folder.jmap_id.as_ref())
        {
            return Err(changed());
        }
        let exchange;
        let names = match (protocol, listing) {
            (MailProtocol::Jmap, Some(names)) => names,
            (MailProtocol::Exchange | MailProtocol::Graph, None) => {
                exchange = repo::ews::tree(conn, account)?
                    .into_iter()
                    .map(|f| (f.ews_id, f.name))
                    .collect();
                &exchange
            }
            _ => return Err(changed()),
        };
        let original = |id: &str| names.get(id).filter(|s| !s.is_empty()).ok_or_else(changed);
        original(&root.remote)?;
        // Only a sibling can already have this name. A separate mailbox
        // can have the same display path as the renamed folder or a child.
        let mut siblings = conn.prepare(
            "SELECT CASE WHEN ?4 THEN jmap_id ELSE ews_id END FROM folders
             WHERE account_id=?1 AND parent_id IS ?2 AND id<>?3 AND missing_on_server=0",
        )?;
        let ids = params![
            account,
            root.parent,
            root.id,
            protocol == MailProtocol::Jmap
        ];
        for sibling in siblings.query_map(ids, |row| row.get::<_, Option<String>>(0))? {
            if let Some(id) = sibling?
                && names.get(&id).is_some_and(|s| s == name)
            {
                return Err(crate::folder_exists());
            }
        }
        // Walk up to the top once, then build each child's path from its
        // actual parent's new path. A shared subtree can start at any level.
        let mut next = root.parent;
        let mut seen = HashSet::new();
        let mut parts = Vec::new();
        while let Some(id) = next {
            let parent = repo::folders::get(conn, id)?.ok_or_else(changed)?;
            if !seen.insert(id) || parent.account_id != account {
                return Err(changed());
            }
            parts.push(original(&remote_id(conn, &parent, protocol)?)?.as_str());
            next = parent.parent_id;
        }
        parts.reverse();
        parts.push(name);
        let mut paths = vec![parts.join(repo::ews::DELIMITER)];
        let mut index = HashMap::from([(root.id, 0usize)]);
        for member in &source.members[1..] {
            let parent = member
                .parent
                .and_then(|id| index.get(&id))
                .ok_or_else(changed)?;
            let child = format!(
                "{}{}{}",
                paths[*parent],
                repo::ews::DELIMITER,
                original(&member.remote)?
            );
            index.insert(member.id, paths.len());
            paths.push(child);
        }

        Ok(Self { source, paths })
    }

    pub(crate) fn root(&self) -> &str {
        self.source.root()
    }

    pub(crate) fn apply(self, conn: &Connection, name: &str) -> Result<()> {
        let account = self.source.account;
        let protocol = self.source.protocol;
        if repo::accounts::protocol(conn, account)? != Some(protocol) {
            return Ok(());
        }
        let jmap = protocol == MailProtocol::Jmap;
        if !jmap {
            repo::ews::rename_in_tree(conn, account, self.root(), name)?;
        }
        // A listing can arrive while the rename is in flight and move the
        // choices to a different path. Find that path by the server's ID.
        let mut current = conn.prepare(if jmap {
            "SELECT id, path FROM folders WHERE account_id=?1 AND jmap_id=?2"
        } else {
            "SELECT id, path FROM folders WHERE account_id=?1 AND ews_id=?2"
        })?;
        let mut update =
            conn.prepare("UPDATE folders SET path=?2 WHERE id=?1 AND account_id=?3")?;
        let mut paths = HashMap::new();
        for (member, mut new) in self.source.members.into_iter().zip(self.paths) {
            let row = current
                .query_row(params![account, member.remote], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .optional()?;
            if let Some((id, path)) = row {
                match destination(conn, account, &new, id, protocol)? {
                    Destination::Free => {}
                    Destination::Leftover(other) => {
                        repo::folders::move_leftover(conn, account, other, &new)?;
                    }
                    // Same display path, different folder. Keep the other
                    // path and give this one the suffix used during sync.
                    Destination::Occupied => {
                        new = if jmap {
                            repo::folders::unique_jmap_name(
                                conn,
                                account,
                                &new,
                                &member.remote,
                                Some(id),
                            )?
                        } else {
                            repo::ews::free_path(conn, account, &new, &member.remote, Some(id))?
                        };
                    }
                }
                update.execute(params![id, new, account])?;
                paths.insert(path, new.clone());
            }
            // An old choice can still be waiting at the original path.
            // Leave it alone if another folder has taken that name.
            if let Entry::Vacant(previous) = paths.entry(member.path)
                && !repo::folders::path_exists(conn, account, previous.key())?
            {
                previous.insert(new);
            }
        }
        repo::folders::rename_choices(conn, account, |old| paths.get(old).cloned())
    }
}
