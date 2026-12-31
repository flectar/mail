//! JMAP, Exchange and Graph give us the parent of each folder. The text
//! between two displayed names can also occur in a single name. Never use
//! that text to decide which mailboxes (or their mail) to remove.

use super::{Folder, TreeMessage};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::MailProtocol;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};

#[derive(PartialEq, Eq)]
struct Member {
    id: i64,
    remote: String,
    parent: Option<i64>,
    path: String,
}

#[derive(PartialEq, Eq)]
pub(crate) struct ServerTree {
    account: i64,
    protocol: MailProtocol,
    // Root first. Each child comes after its parent, even if a name
    // collision has given the parent a longer path than its children.
    members: Vec<Member>,
    root_parent: Option<String>,
}

fn changed() -> CoreError {
    CoreError::Other("the folder list changed, sync the account and try again".into())
}

impl ServerTree {
    pub(crate) fn load(
        conn: &Connection,
        account: i64,
        protocol: MailProtocol,
        root: i64,
    ) -> Result<Self> {
        if repo::accounts::protocol(conn, account)? != Some(protocol) {
            return Err(changed());
        }
        let mut children = HashMap::<i64, Vec<Folder>>::new();
        let mut selected = None;
        for folder in super::list(conn, Some(account))? {
            if folder.id == root {
                selected = Some(folder);
            } else if let Some(parent) = folder.parent_id {
                children.entry(parent).or_default().push(folder);
            }
        }
        let selected = selected.ok_or_else(changed)?;
        let parent = selected.parent_id;
        let root_parent = match (protocol, parent) {
            (MailProtocol::Jmap, Some(id)) => Some(
                super::get(conn, id)?
                    .filter(|f| f.account_id == account)
                    .and_then(|f| f.jmap_id)
                    .ok_or_else(changed)?,
            ),
            _ => None,
        };
        let mut pending = vec![selected];
        let mut members = Vec::new();
        while let Some(folder) = pending.pop() {
            if parent == Some(folder.id) {
                return Err(changed()); // A cycle through the root.
            }
            if folder.role.is_some() || !folder.can_delete {
                return Err(CoreError::Other(
                    "the folder contains a protected mailbox".into(),
                ));
            }
            let remote = match protocol {
                MailProtocol::Jmap => folder.jmap_id,
                MailProtocol::Exchange | MailProtocol::Graph | MailProtocol::Owa => {
                    repo::ews::folder_ews_id(conn, account, folder.id)?
                }
                _ => return Err(changed()),
            }
            .filter(|id| !id.is_empty())
            .ok_or_else(changed)?;
            members.push(Member {
                id: folder.id,
                remote,
                parent: folder.parent_id,
                path: folder.path,
            });
            if let Some(next) = children.remove(&folder.id) {
                pending.extend(next);
            }
        }
        Ok(Self {
            account,
            protocol,
            members,
            root_parent,
        })
    }

    pub(crate) fn root(&self) -> &str {
        &self.members[0].remote
    }

    pub(crate) fn account(&self) -> i64 {
        self.account
    }

    /// The folders' ids on this device.
    pub(crate) fn ids(&self) -> HashSet<i64> {
        self.members.iter().map(|member| member.id).collect()
    }

    pub(crate) fn children_first(&self) -> impl Iterator<Item = &str> {
        self.members
            .iter()
            .rev()
            .map(|member| member.remote.as_str())
    }

    pub(crate) fn jmap_parents(&self) -> Result<HashMap<&str, Option<&str>>> {
        let mut ids = HashMap::new();
        let mut parents = HashMap::new();
        for member in &self.members {
            let parent = if ids.is_empty() {
                self.root_parent.as_deref()
            } else {
                Some(
                    *ids.get(&member.parent.ok_or_else(changed)?)
                        .ok_or_else(changed)?,
                )
            };
            ids.insert(member.id, member.remote.as_str());
            if parents.insert(member.remote.as_str(), parent).is_some() {
                return Err(changed());
            }
        }
        Ok(parents)
    }

    /// The server confirmed the last members in reverse order.
    pub(crate) fn keep_deleted(&mut self, count: usize) {
        self.members.drain(..self.members.len() - count);
    }

    /// A sync can finish while a deletion is in flight. Work from the
    /// confirmed IDs, never a new subtree or a reused local path. Both
    /// steps of cleanup run in one transaction with the message deletes.
    pub(crate) fn prepare_removal(&mut self, conn: &Connection) -> Result<Vec<TreeMessage>> {
        if repo::accounts::protocol(conn, self.account)? != Some(self.protocol) {
            self.members.clear();
            return Ok(Vec::new());
        }
        let current = super::list(conn, Some(self.account))?
            .into_iter()
            .map(|f| (f.id, f))
            .collect::<HashMap<_, _>>();
        // Exchange deletes the root alone. Protect a child moved outside it
        // and all its descendants. JMAP confirmed every ID individually.
        let exchange = self.protocol != MailProtocol::Jmap;
        let mut inside = HashSet::new();
        if exchange {
            let mut children = HashMap::<i64, Vec<i64>>::new();
            for f in current.values() {
                if let Some(parent) = f.parent_id {
                    children.entry(parent).or_default().push(f.id);
                }
            }
            let root = &self.members[0];
            if repo::ews::folder_ews_id(conn, self.account, root.id)?.as_deref()
                == Some(&root.remote)
            {
                let mut pending = vec![root.id];
                while let Some(id) = pending.pop() {
                    if inside.insert(id)
                        && let Some(next) = children.remove(&id)
                    {
                        pending.extend(next);
                    }
                }
            }
        }
        let mut forget = HashSet::new();
        let mut remove = HashSet::new();
        let mut messages = Vec::new();
        for member in &self.members {
            let Some(folder) = current.get(&member.id) else {
                // Already gone or detached by sync. Let the usual account
                // cleanup handle any mail kept only on this device.
                forget.insert(member.path.as_str());
                continue;
            };
            let same = if exchange {
                inside.contains(&member.id)
                    && repo::ews::folder_ews_id(conn, self.account, member.id)?.as_deref()
                        == Some(&member.remote)
            } else {
                folder.jmap_id.as_ref() == Some(&member.remote)
            };
            if same {
                messages.extend(super::messages_in(conn, member.id)?);
                remove.insert(member.id);
                forget.insert(member.path.as_str());
                forget.insert(folder.path.as_str());
            }
        }
        // A new mailbox can have taken a deleted mailbox's old path.
        for folder in current.values().filter(|f| !remove.contains(&f.id)) {
            forget.remove(folder.path.as_str());
        }
        super::forget_paths(conn, self.account, |path| forget.contains(path))?;
        self.members.retain(|member| remove.contains(&member.id));
        Ok(messages)
    }

    pub(crate) fn remove(&self, conn: &Connection) -> Result<()> {
        if matches!(
            self.protocol,
            MailProtocol::Exchange | MailProtocol::Graph | MailProtocol::Owa
        ) {
            let removed = self
                .members
                .iter()
                .map(|m| m.remote.clone())
                .collect::<Vec<_>>();
            repo::ews::change_tree(conn, self.account, &[], &removed, false)?;
        }
        let mut delete = conn.prepare("DELETE FROM folders WHERE id=?1 AND account_id=?2")?;
        for folder in self.members.iter().rev() {
            delete.execute(params![folder.id, self.account])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    fn listed() -> Connection {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol='jmap', jmap_account_id='mail';
             UPDATE folders SET jmap_id='inbox' WHERE id=1;
             INSERT INTO folders(id,account_id,path,parent_id,jmap_id,can_delete) VALUES
                (2,1,'Work',NULL,'work',1),
                (3,1,'Work / Receipts',2,'child',1),
                (4,1,'Work / Notes',NULL,'neighbor',1),
                (5,1,'Work / Notes / March',4,'other-child',1),
                (6,1,'Short',3,'grandchild',1);",
        )
        .unwrap();
        conn
    }

    fn tree(conn: &Connection) -> Result<ServerTree> {
        ServerTree::load(conn, 1, MailProtocol::Jmap, 2)
    }

    #[test]
    fn folders_follow_parents_even_when_display_paths_say_otherwise() {
        let conn = listed();
        let mut selection = tree(&conn).unwrap();
        assert_eq!(
            selection.children_first().collect::<Vec<_>>(),
            ["grandchild", "child", "work"]
        );
        let mut settings = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        for path in ["Work", "Work / Notes", "Short"] {
            settings.hidden_folders.insert(path.into());
            settings.unsynced_folders.insert(path.into());
            settings.favorite_folders.insert(path.into(), 1);
        }
        repo::accounts::set_settings(&conn, 1, &settings).unwrap();
        selection.prepare_removal(&conn).unwrap();
        selection.remove(&conn).unwrap();
        assert!(repo::folders::get(&conn, 2).unwrap().is_none());
        assert!(repo::folders::get(&conn, 6).unwrap().is_none());
        assert!(repo::folders::get(&conn, 4).unwrap().is_some());
        assert!(repo::folders::get(&conn, 5).unwrap().is_some());
        let kept = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        assert_eq!(kept.hidden_folders, ["Work / Notes".to_owned()].into());
        assert_eq!(kept.unsynced_folders, kept.hidden_folders);
        assert_eq!(
            kept.favorite_folders.keys().collect::<Vec<_>>(),
            ["Work / Notes"]
        );
    }

    #[test]
    fn a_cycle_protected_child_or_missing_remote_id_stops_the_whole_deletion() {
        for sql in [
            "UPDATE folders SET parent_id=6 WHERE id=2",
            "UPDATE folders SET can_delete=0 WHERE id=3",
            "UPDATE folders SET role='sent' WHERE id=6",
            "UPDATE folders SET jmap_id='' WHERE id=2",
        ] {
            let conn = listed();
            conn.execute(sql, []).unwrap();
            assert!(tree(&conn).is_err(), "{sql}");
        }
    }

    #[test]
    fn a_sync_between_the_server_reply_and_cleanup_keeps_replacements_and_their_choices() {
        let conn = listed();
        let mut selection = tree(&conn).unwrap();
        let mut settings = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        for path in ["Work", "Work / Receipts", "Short"] {
            settings.hidden_folders.insert(path.into());
        }
        repo::accounts::set_settings(&conn, 1, &settings).unwrap();
        conn.execute_batch(&format!(
            "UPDATE folders SET jmap_id='replacement' WHERE id=2;
             UPDATE folders SET {} WHERE id=3;
             DELETE FROM folders WHERE id=6;
             UPDATE folders SET parent_id=2 WHERE id=4;",
            repo::folders::OFF_SERVER
        ))
        .unwrap();
        assert!(selection.prepare_removal(&conn).unwrap().is_empty());
        selection.remove(&conn).unwrap();
        let kept = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        assert_eq!(kept.hidden_folders, ["Work".to_owned()].into());
        for id in ["replacement", "neighbor", "other-child"] {
            assert!(repo::folders::by_jmap_id(&conn, 1, id).unwrap().is_some());
        }
    }

    #[test]
    fn only_confirmed_jmap_folders_are_removed_even_after_a_local_rename() {
        let conn = listed();
        let mut selection = tree(&conn).unwrap();
        selection.keep_deleted(1);
        conn.execute("UPDATE folders SET path='Later' WHERE id=6", [])
            .unwrap();
        selection.prepare_removal(&conn).unwrap();
        selection.remove(&conn).unwrap();
        assert!(repo::folders::get(&conn, 6).unwrap().is_none());
        assert!(repo::folders::get(&conn, 3).unwrap().is_some());
        assert!(repo::folders::get(&conn, 2).unwrap().is_some());
    }

    #[test]
    fn an_exchange_child_moved_elsewhere_keeps_its_subtree() {
        let conn = listed();
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol='exchange', ews_url='https://example.test/ews';
             UPDATE folders SET ews_id=jmap_id, jmap_id=NULL;
             INSERT INTO ews_folders(account_id,ews_id,name,mail,hidden)
                SELECT account_id,ews_id,path,1,0 FROM folders;",
        )
        .unwrap();
        let mut selection = ServerTree::load(&conn, 1, MailProtocol::Exchange, 2).unwrap();
        conn.execute("UPDATE folders SET parent_id=4 WHERE id=3", [])
            .unwrap();
        selection.prepare_removal(&conn).unwrap();
        selection.remove(&conn).unwrap();
        assert!(repo::folders::get(&conn, 2).unwrap().is_none());
        assert_eq!(repo::ews::by_ews_id(&conn, 1, "child").unwrap(), Some(3));
        assert_eq!(
            repo::ews::by_ews_id(&conn, 1, "grandchild").unwrap(),
            Some(6)
        );
        assert!(
            repo::ews::tree(&conn, 1)
                .unwrap()
                .iter()
                .any(|f| f.ews_id == "child")
        );
    }

    #[test]
    fn graph_uses_the_same_folder_ids_for_the_tree_and_mail() {
        let conn = listed();
        conn.execute_batch(
            "UPDATE accounts SET provider='microsoft', auth_kind='oauth2', mail_protocol='graph';
             UPDATE folders SET ews_id=jmap_id, jmap_id=NULL;
             INSERT INTO ews_folders(account_id,ews_id,name,mail,hidden)
                SELECT account_id,ews_id,path,1,0 FROM folders;",
        )
        .unwrap();
        let mut selection = ServerTree::load(&conn, 1, MailProtocol::Graph, 2).unwrap();
        assert_eq!(selection.root(), "work");
        selection.prepare_removal(&conn).unwrap();
        selection.remove(&conn).unwrap();
        let remaining = repo::ews::tree(&conn, 1)
            .unwrap()
            .into_iter()
            .map(|folder| folder.ews_id)
            .collect::<HashSet<_>>();
        assert_eq!(
            remaining,
            ["inbox".into(), "neighbor".into(), "other-child".into()].into()
        );
        assert_eq!(repo::ews::by_ews_id(&conn, 1, "neighbor").unwrap(), Some(4));
    }
}
