//! Prepare the paths before asking the server to rename a folder. A path
//! can include a literal separator or a suffix added to distinguish two
//! folders on this device. Neither tells us the names of the parents.

use super::{Change, Folder, ServerTree, changed, remote_id};
use crate::db::repo;
use crate::error::Result;
use crate::models::MailProtocol;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};

/// The names from one JMAP listing, before any suffixes were added here.
pub(crate) struct MailboxNames {
    pub state: String,
    pub names: HashMap<String, String>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct ServerRename {
    source: ServerTree,
    paths: Vec<String>,
}

impl ServerRename {
    pub(crate) fn prepare(
        conn: &Connection,
        folder: &Folder,
        protocol: MailProtocol,
        name: &str,
        listing: Option<&MailboxNames>,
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
            (MailProtocol::Jmap, Some(MailboxNames { state, names }))
                if source.mailbox_state(conn)? == *state =>
            {
                names
            }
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

        // Even a hidden or unlisted folder can own a path and preferences.
        // Don't ask for a rename that would overwrite them locally.
        let mut destinations = HashSet::new();
        for (member, path) in source.members.iter().zip(&paths) {
            if !destinations.insert(path)
                || repo::folders::id_at(conn, account, path)?.is_some_and(|id| id != member.id)
            {
                return Err(crate::folder_exists());
            }
        }
        Ok(Self { source, paths })
    }

    pub(crate) fn root(&self) -> &str {
        self.source.root()
    }

    pub(crate) fn apply(
        self,
        conn: &Connection,
        folder: &Folder,
        name: &str,
        jmap: Option<(MailboxNames, String)>,
    ) -> Result<()> {
        // A sync could have moved a child or reused a destination while
        // the request was in flight. All local changes share one transaction.
        if self
            != Self::prepare(
                conn,
                folder,
                self.source.protocol,
                name,
                jmap.as_ref().map(|(before, _)| before),
            )?
        {
            return Err(changed());
        }
        let account = self.source.account;
        if let Some((before, after)) = jmap {
            self.source
                .advance_mailbox_state(conn, &before.state, &after)?;
        } else {
            repo::ews::rename_in_tree(conn, account, self.root(), name)?;
        }
        let mut update =
            conn.prepare("UPDATE folders SET path=?2 WHERE id=?1 AND account_id=?3")?;
        let mut paths = HashMap::new();
        for (member, new) in self.source.members.into_iter().zip(self.paths) {
            if update.execute(params![member.id, new, account])? != 1 {
                return Err(changed());
            }
            paths.insert(member.path, new);
        }
        repo::folders::rename_choices(conn, account, |old| paths.get(old).cloned())
    }
}
