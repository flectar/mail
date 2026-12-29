//! JMAP, Exchange and Graph give us the parent of each folder. The text
//! between two displayed names can also occur in a single name. Never use
//! that text to decide which mailboxes (or their mail) to remove.

use super::{Folder, TreeMessage};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::MailProtocol;
use rusqlite::{Connection, OptionalExtension, params};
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
                MailProtocol::Exchange | MailProtocol::Graph => {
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
        })
    }

    pub(crate) fn root(&self) -> &str {
        &self.members[0].remote
    }

    pub(crate) fn children_first(&self) -> impl Iterator<Item = &str> {
        self.members
            .iter()
            .rev()
            .map(|member| member.remote.as_str())
    }

    pub(crate) fn mailbox_state(&self, conn: &Connection) -> Result<String> {
        conn.query_row(
            "SELECT mailbox_state FROM jmap_sync_state WHERE account_id=?1",
            [self.account],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .filter(|s| !s.is_empty())
        .ok_or_else(changed)
    }

    // A second deletion before sync must use the state that the first
    // returned. Leave a newer listing and the independent count state alone.
    pub(crate) fn advance_mailbox_state(
        &self,
        conn: &Connection,
        before: &str,
        after: &str,
    ) -> Result<()> {
        conn.execute(
            "UPDATE jmap_sync_state SET mailbox_state=?3 WHERE account_id=?1 AND mailbox_state=?2",
            params![self.account, before, after],
        )?;
        Ok(())
    }

    /// Check the snapshot again inside the cleanup transaction. A sync
    /// might already have removed the folder or put another one in its place.
    pub(crate) fn messages(&self, conn: &Connection) -> Result<Vec<TreeMessage>> {
        if *self != Self::load(conn, self.account, self.protocol, self.members[0].id)? {
            return Err(changed());
        }
        let mut messages = Vec::new();
        for folder in &self.members {
            messages.extend(super::messages_in(conn, folder.id)?);
        }
        Ok(messages)
    }

    pub(crate) fn remove(&self, conn: &Connection) -> Result<()> {
        if matches!(self.protocol, MailProtocol::Exchange | MailProtocol::Graph) {
            let removed = self
                .members
                .iter()
                .map(|m| m.remote.clone())
                .collect::<Vec<_>>();
            repo::ews::change_tree(conn, self.account, &[], &removed, false)?;
        }
        let mut delete = conn.prepare("DELETE FROM folders WHERE id=?1 AND account_id=?2")?;
        let mut paths = HashSet::new();
        for folder in self.members.iter().rev() {
            if delete.execute(params![folder.id, self.account])? != 1 {
                return Err(changed());
            }
            paths.insert(folder.path.as_str());
        }
        super::forget_paths(conn, self.account, |path| paths.contains(path))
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
        let selection = tree(&conn).unwrap();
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
    fn a_sync_between_the_server_reply_and_cleanup_cannot_redirect_a_deletion() {
        for sql in [
            "UPDATE folders SET parent_id=NULL WHERE id=3",
            "UPDATE folders SET parent_id=2 WHERE id=4",
            "UPDATE folders SET jmap_id='replacement' WHERE id=2",
            "UPDATE folders SET path='Later' WHERE id=6",
            "UPDATE folders SET missing_on_server=1 WHERE id=6",
        ] {
            let conn = listed();
            let selection = tree(&conn).unwrap();
            conn.execute(sql, []).unwrap();
            assert!(selection.messages(&conn).is_err(), "{sql}");
        }
    }

    #[test]
    fn a_newer_mailbox_listing_wins_over_the_delete_response() {
        let conn = listed();
        let selection = tree(&conn).unwrap();
        assert!(selection.mailbox_state(&conn).is_err());
        conn.execute(
            "INSERT INTO jmap_sync_state(account_id,mailbox_state,count_state) VALUES(1,'newer','count')", []
        ).unwrap();
        selection
            .advance_mailbox_state(&conn, "old", "response")
            .unwrap();
        assert_eq!(selection.mailbox_state(&conn).unwrap(), "newer");
        let count: String = conn
            .query_row(
                "SELECT count_state FROM jmap_sync_state WHERE account_id=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, "count");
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
        let selection = ServerTree::load(&conn, 1, MailProtocol::Graph, 2).unwrap();
        assert_eq!(selection.root(), "work");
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
