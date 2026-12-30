//! JMAP, Exchange and Graph give us the parent of each folder. The text
//! between two displayed names can also occur in a single name. Never use
//! that text to decide which mailboxes a rename or deletion affects.

use super::{Folder, TreeMessage};
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::models::MailProtocol;
use rusqlite::{Connection, params};
use std::collections::{BTreeSet, HashMap, HashSet};

mod rename;
pub(crate) use rename::ServerRename;

/// Settings name the roots by path. Only parent IDs tell us which other
/// folders are inside them, even when two names look like the same path.
pub(super) fn hide_branches(
    folders: &[&Folder],
    roots: &BTreeSet<String>,
    hidden: &mut HashSet<i64>,
) {
    let mut children = HashMap::<i64, Vec<i64>>::new();
    let mut pending = Vec::new();
    for folder in folders {
        if super::always_shown(&folder.path, folder.role.as_deref()) {
            continue;
        }
        if roots.contains(&folder.path) {
            pending.push(folder.id);
        }
        if let Some(parent) = folder.parent_id {
            children.entry(parent).or_default().push(folder.id);
        }
    }
    while let Some(id) = pending.pop() {
        hidden.insert(id);
        if let Some(next) = children.remove(&id) {
            pending.extend(next);
        }
    }
}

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
    root_parent: Option<String>,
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
            root_parent,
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
        if matches!(self.protocol, MailProtocol::Exchange | MailProtocol::Graph) {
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
    fn hiding_a_folder_follows_parents_and_leaves_a_literal_separator_alone() {
        for listing in [
            "UPDATE folders SET delimiter='/'",
            "UPDATE accounts SET mail_protocol='exchange', ews_url='https://mail.example.test/EWS/Exchange.asmx';
             UPDATE folders SET delimiter=' / ', ews_id=jmap_id, jmap_id=NULL",
            "UPDATE accounts SET mail_protocol='graph', provider='microsoft', auth_kind='oauth2';
             UPDATE folders SET delimiter=' / ', ews_id=jmap_id, jmap_id=NULL",
        ] {
            let conn = listed();
            conn.execute_batch(listing).unwrap();
            let mut settings = repo::accounts::get_config(&conn, 1)
                .unwrap()
                .unwrap()
                .settings;
            settings.hidden_folders = ["Work".into(), "INBOX".into()].into();
            repo::accounts::set_settings(&conn, 1, &settings).unwrap();
            assert_eq!(
                repo::folders::hidden_ids(&conn, None).unwrap(),
                [2, 3, 6].into()
            );

            // Stale settings cannot hide an Archive or its children.
            conn.execute_batch("UPDATE folders SET role='archive' WHERE id=2")
                .unwrap();
            assert!(
                repo::folders::hidden_ids(&conn, Some(1))
                    .unwrap()
                    .is_empty()
            );
        }
    }

    fn for_rename() -> (Connection, Folder, HashMap<String, String>) {
        let conn = listed();
        conn.execute_batch(
            "UPDATE folders SET can_rename=(id=2), can_delete=0;
             UPDATE folders SET path='Work / Receipts [child]' WHERE id=3;",
        )
        .unwrap();
        let listing = HashMap::from([
            ("work".into(), "Work".into()),
            ("child".into(), "Receipts".into()),
            ("grandchild".into(), "April / May".into()),
        ]);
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
        rename.apply(&tx, "Team").unwrap();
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
    fn a_rename_rejects_a_siblings_name_and_a_protected_root() {
        let (conn, root, mut listing) = for_rename();
        listing.insert("neighbor".into(), "Team".into());
        let prepare =
            |name| ServerRename::prepare(&conn, &root, MailProtocol::Jmap, name, Some(&listing));
        // The server has already renamed the neighboring folder. The
        // stored path still says "Work / Notes".
        assert!(prepare("Team").is_err());
        assert!(prepare("Personal").is_ok());
        conn.execute("UPDATE folders SET can_rename=0 WHERE id=2", [])
            .unwrap();
        assert!(prepare("Personal").is_err());
    }

    #[test]
    fn a_child_can_take_a_name_that_looks_like_a_separate_top_level_folder() {
        let (mut conn, _, listing) = for_rename();
        conn.execute("UPDATE folders SET can_rename=1 WHERE id=3", [])
            .unwrap();
        let child = repo::folders::get(&conn, 3).unwrap().unwrap();
        let mut settings = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        settings.unsynced_folders.insert(child.path.clone());
        settings.hidden_folders.insert("Work / Notes".into());
        repo::accounts::set_settings(&conn, 1, &settings).unwrap();
        let rename =
            ServerRename::prepare(&conn, &child, MailProtocol::Jmap, "Notes", Some(&listing))
                .unwrap();
        let tx = conn.transaction().unwrap();
        rename.apply(&tx, "Notes").unwrap();
        // The next listing supplies the same display path for both IDs.
        for id in ["child", "neighbor"] {
            repo::folders::upsert_jmap(&tx, 1, id, "Work / Notes", None).unwrap();
        }
        tx.commit().unwrap();
        let folder = |id| repo::folders::get(&conn, id).unwrap().unwrap();
        assert_eq!(folder(3).path, "Work / Notes [child]");
        assert_eq!(folder(3).parent_id, Some(2));
        assert_eq!(folder(4).path, "Work / Notes");
        assert_eq!(folder(4).parent_id, None);
        assert_eq!(folder(6).path, "Work / Notes / April / May");
        let kept = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        assert_eq!(kept.unsynced_folders, [folder(3).path].into());
        assert_eq!(kept.hidden_folders, settings.hidden_folders);
    }

    #[test]
    fn a_sync_during_a_rename_does_not_leave_choices_on_the_old_paths() {
        let (mut conn, root, listing) = for_rename();
        let mut settings = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        for path in ["Work", "Work / Receipts [child]", "Short"] {
            settings.hidden_folders.insert(path.into());
            settings.unsynced_folders.insert(path.into());
            settings.favorite_folders.insert(path.into(), 1);
        }
        repo::accounts::set_settings(&conn, 1, &settings).unwrap();
        let rename =
            ServerRename::prepare(&conn, &root, MailProtocol::Jmap, "Team", Some(&listing))
                .unwrap();
        conn.execute_batch(
            "UPDATE folders SET path='Team', can_rename=0 WHERE id=2;
             UPDATE folders SET path='Team / Receipts', jmap_id='another' WHERE id=4;
             UPDATE folders SET path='Replacement', jmap_id='replacement' WHERE id=6;",
        )
        .unwrap();
        let tx = conn.transaction().unwrap();
        rename.apply(&tx, "Team").unwrap();
        tx.commit().unwrap();
        let path = |id| repo::folders::get(&conn, id).unwrap().unwrap().path;
        assert_eq!(path(2), "Team");
        assert_eq!(path(3), "Team / Receipts [child]");
        assert_eq!(path(4), "Team / Receipts");
        assert_eq!(path(6), "Replacement");
        let kept = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        let expected = [
            "Team",
            "Team / Receipts / April / May",
            "Team / Receipts [child]",
        ];
        assert_eq!(kept.hidden_folders, expected.map(str::to_owned).into());
        assert_eq!(kept.unsynced_folders, kept.hidden_folders);
        assert_eq!(kept.favorite_folders.keys().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn a_rename_carries_choices_from_a_name_seen_while_waiting_for_the_reply() {
        let (mut conn, root, listing) = for_rename();
        let mut settings = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        settings.unsynced_folders.insert("Work".into());
        settings.favorite_folders.insert("Work".into(), 1);
        settings
            .hidden_folders
            .insert("Work / Receipts [child]".into());
        repo::accounts::set_settings(&conn, 1, &settings).unwrap();
        let rename =
            ServerRename::prepare(&conn, &root, MailProtocol::Jmap, "Team", Some(&listing))
                .unwrap();

        // A listing from another device arrives first. A different folder
        // takes the old name and the user hides it.
        let tx = conn.transaction().unwrap();
        for (remote, path) in [
            ("work", "Office"),
            ("child", "Office / Receipts"),
            ("new", "Work"),
        ] {
            repo::folders::upsert_jmap(&tx, 1, remote, path, None).unwrap();
        }
        let mut listed = repo::accounts::get_config(&tx, 1)
            .unwrap()
            .unwrap()
            .settings;
        assert_eq!(listed.unsynced_folders, ["Office".into()].into());
        listed.hidden_folders.insert("Work".into());
        repo::accounts::set_settings(&tx, 1, &listed).unwrap();
        tx.commit().unwrap();

        let tx = conn.transaction().unwrap();
        rename.apply(&tx, "Team").unwrap();
        tx.commit().unwrap();
        let kept = repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings;
        assert_eq!(kept.unsynced_folders, ["Team".into()].into());
        assert_eq!(kept.favorite_folders, [("Team".into(), 1)].into());
        assert_eq!(
            kept.hidden_folders,
            ["Team / Receipts".into(), "Work".into()].into()
        );
    }

    #[test]
    fn a_rename_moves_a_detached_row_aside_without_losing_its_mail() {
        for detached in ["missing_on_server=1", "jmap_id=NULL"] {
            let (mut conn, root, listing) = for_rename();
            conn.execute_batch(&format!(
                "UPDATE folders SET path='Team / Receipts', {detached} WHERE id=4;
                 UPDATE folders SET path='Team / Receipts [removed 4]' WHERE id=5;"
            ))
            .unwrap();
            let (_, mail) =
                testutil::seed_message(&conn, "sender@example.test", "Only here", false);
            conn.execute("UPDATE messages SET folder_id=4 WHERE id=?1", [mail])
                .unwrap();
            let rename =
                ServerRename::prepare(&conn, &root, MailProtocol::Jmap, "Team", Some(&listing))
                    .unwrap();
            // The server could still refuse the request.
            assert_eq!(
                repo::folders::id_at(&conn, 1, "Team / Receipts").unwrap(),
                Some(4)
            );
            let tx = conn.transaction().unwrap();
            rename.apply(&tx, "Team").unwrap();
            tx.commit().unwrap();
            assert_eq!(
                repo::folders::id_at(&conn, 1, "Team / Receipts").unwrap(),
                Some(3)
            );
            assert_eq!(
                repo::folders::id_at(&conn, 1, "Team / Receipts [removed 4] 2").unwrap(),
                Some(4)
            );
            assert_eq!(
                repo::folders::id_at(&conn, 1, "Team / Receipts [removed 4]").unwrap(),
                Some(5)
            );
            assert!(
                repo::folders::messages_in(&conn, 4)
                    .unwrap()
                    .iter()
                    .any(|m| m.id == mail)
            );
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
             UPDATE folders SET path='Work / Notes / April', missing_on_server=1, ews_id=NULL WHERE id=6;
             UPDATE ews_folders SET name='March',parent_id='neighbor' WHERE ews_id='other-child';",
        )
        .unwrap();
        let child = repo::folders::get(&conn, 5).unwrap().unwrap();
        let rename =
            ServerRename::prepare(&conn, &child, MailProtocol::Graph, "April", None).unwrap();
        let tx = conn.transaction().unwrap();
        rename.apply(&tx, "April").unwrap();
        tx.commit().unwrap();
        assert_eq!(
            repo::folders::get(&conn, 6).unwrap().unwrap().path,
            "Work / Notes / April [removed 6]"
        );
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
