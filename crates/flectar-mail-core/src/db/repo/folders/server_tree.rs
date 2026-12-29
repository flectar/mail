//! JMAP, Exchange and Graph give us the parent of each folder. The text
//! between two displayed names can also occur in a single name. Never use
//! that text to decide which mailboxes a rename or deletion affects.

use super::{Folder, TreeMessage};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::MailProtocol;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};

mod rename;
pub(crate) use rename::{MailboxNames, ServerRename};

enum Change {
    Delete,
    Rename,
}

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

fn remote_id(conn: &Connection, folder: &Folder, protocol: MailProtocol) -> Result<String> {
    match protocol {
        MailProtocol::Jmap => folder.jmap_id.clone(),
        MailProtocol::Exchange | MailProtocol::Graph => {
            repo::ews::folder_ews_id(conn, folder.account_id, folder.id)?
        }
        _ => return Err(changed()),
    }
    .filter(|id| !id.is_empty())
    .ok_or_else(changed)
}

impl ServerTree {
    pub(crate) fn load(
        conn: &Connection,
        account: i64,
        protocol: MailProtocol,
        root: i64,
    ) -> Result<Self> {
        Self::select(conn, account, protocol, root, Change::Delete)
    }

    fn select(
        conn: &Connection,
        account: i64,
        protocol: MailProtocol,
        root: i64,
        change: Change,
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
            // A rename writes only the selected folder. Its children keep
            // their names, even those the user may not rename or delete.
            let protected = match change {
                Change::Delete => folder.role.is_some() || !folder.can_delete,
                Change::Rename => {
                    folder.id == root && (folder.role.is_some() || !folder.can_rename)
                }
            };
            if protected {
                return Err(CoreError::Other(
                    "the folder contains a protected mailbox".into(),
                ));
            }
            let remote = remote_id(conn, &folder, protocol)?;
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

    fn for_rename() -> (Connection, Folder, MailboxNames) {
        let conn = listed();
        conn.execute_batch(
            "INSERT INTO jmap_sync_state(account_id,mailbox_state) VALUES (1,'listed');
             UPDATE folders SET can_rename=(id=2), can_delete=0;
             UPDATE folders SET path='Work / Receipts [child]' WHERE id=3;",
        )
        .unwrap();
        let listing = MailboxNames {
            state: "listed".into(),
            names: HashMap::from([
                ("work".into(), "Work".into()),
                ("child".into(), "Receipts".into()),
                ("grandchild".into(), "April / May".into()),
            ]),
        };
        let root = repo::folders::get(&conn, 2).unwrap().unwrap();
        (conn, root, listing)
    }

    #[test]
    fn renaming_follows_ids_for_raw_names_and_exact_preferences() {
        let (mut conn, root, listing) = for_rename();
        let mut settings = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        for path in ["Work / Receipts [child]", "Short", "Work / Notes"] {
            settings.hidden_folders.insert(path.into());
            settings.unsynced_folders.insert(path.into());
            settings.favorite_folders.insert(path.into(), 1);
        }
        repo::accounts::set_settings(&conn, 1, &settings).unwrap();
        let rename =
            ServerRename::prepare(&conn, &root, MailProtocol::Jmap, "Team", Some(&listing))
                .unwrap();
        let tx = conn.transaction().unwrap();
        rename
            .apply(&tx, &root, "Team", Some((listing, "after".into())))
            .unwrap();
        tx.commit().unwrap();
        let expected = [
            "Team / Receipts",
            "Team / Receipts / April / May",
            "Work / Notes",
        ];
        for (id, path) in [3, 6, 4].into_iter().zip(expected) {
            assert_eq!(repo::folders::get(&conn, id).unwrap().unwrap().path, path);
        }
        let kept = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        assert_eq!(kept.hidden_folders, expected.map(str::to_owned).into());
        assert_eq!(kept.unsynced_folders, kept.hidden_folders);
        assert_eq!(kept.favorite_folders.keys().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn a_rename_checks_destinations_and_members_before_and_after_the_request() {
        for (sql, can_start_again) in [
            (
                "UPDATE folders SET path='Team / Receipts', missing_on_server=1 WHERE id=4",
                false,
            ),
            ("UPDATE folders SET can_rename=0 WHERE id=2", false),
            ("UPDATE jmap_sync_state SET mailbox_state='newer'", false),
            // A new request would affect only the root after this move.
            ("UPDATE folders SET parent_id=4 WHERE id=3", true),
        ] {
            let (mut conn, root, listing) = for_rename();
            let prepare =
                || ServerRename::prepare(&conn, &root, MailProtocol::Jmap, "Team", Some(&listing));
            let rename = prepare().unwrap();
            conn.execute(sql, []).unwrap();
            assert_eq!(prepare().is_ok(), can_start_again, "{sql}");
            let tx = conn.transaction().unwrap();
            assert!(
                rename
                    .apply(&tx, &root, "Team", Some((listing, "after".into())))
                    .is_err(),
                "{sql}"
            );
            assert_eq!(repo::folders::get(&tx, 2).unwrap().unwrap().path, "Work");
        }
    }

    #[test]
    fn graph_rename_uses_the_actual_ancestors_and_updates_the_cached_tree() {
        let mut conn = listed();
        conn.execute_batch(
            "UPDATE accounts SET provider='microsoft', auth_kind='oauth2', mail_protocol='graph';
             UPDATE folders SET ews_id=jmap_id, jmap_id=NULL, can_rename=1;
             INSERT INTO ews_folders(account_id,ews_id,name,mail,hidden)
                SELECT account_id,ews_id,path,1,0 FROM folders;
             UPDATE folders SET path='Work / Notes [neighbor]' WHERE id=4;
             UPDATE ews_folders SET name='March',parent_id='neighbor' WHERE ews_id='other-child';",
        )
        .unwrap();
        let child = repo::folders::get(&conn, 5).unwrap().unwrap();
        let rename =
            ServerRename::prepare(&conn, &child, MailProtocol::Graph, "April", None).unwrap();
        let tx = conn.transaction().unwrap();
        rename.apply(&tx, &child, "April", None).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            repo::folders::get(&conn, 5).unwrap().unwrap().path,
            "Work / Notes / April"
        );
        assert_eq!(
            repo::ews::tree(&conn, 1)
                .unwrap()
                .iter()
                .find(|f| f.ews_id == "other-child")
                .unwrap()
                .name,
            "April"
        );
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
