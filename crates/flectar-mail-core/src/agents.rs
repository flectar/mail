//! Mail for AI agents using the local MCP server (#237). The app decides what
//! an agent may see from `AgentAccess` and calls these for the rest: mail as
//! sync stored it, end-to-end encrypted messages recognized without
//! decrypting them, and the activity log.

use crate::Core;
use crate::db::repo;
use crate::db::repo::agent_activity::{NewAgentActivity, Undo};
use crate::error::{CoreError, Result};
use crate::models::{
    ActionKind, ActionParams, ActionTarget, Address, AgentAccess, AgentActivity, FolderInfo,
    MailProtocol, MailRule, MessageCursor, MessageDetail, MessagePage, MessageSearchCursor,
    MessageSearchPage, PerformActionArgs, SaveDraftArgs, now_ms, roles,
};
use crate::rules::{self, InboxMatches};
use crate::search::{Filter, ParsedQuery};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;
use tokio::time::Instant;

/// How long a count for an agent may take.
const RULE_COUNT_LIMIT: Duration = Duration::from_secs(10);

/// Counts for agents take turns, so they never keep more than one of the
/// computer's processors busy.
static COUNTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub mod sync;

impl Core {
    /// Messages matching `query` in any of `folder_ids`, newest first, that
    /// an agent may read when it may read the folders `readable`. See
    /// [`Self::agent_folder_ids`].
    pub async fn search_messages_in_folders(
        &self,
        query: String,
        folder_ids: Vec<i64>,
        readable: Vec<i64>,
        cursor: Option<MessageSearchCursor>,
        limit: i64,
    ) -> Result<MessageSearchPage> {
        let mut parsed = crate::search::parse(&query);
        parsed.folder_ids = Some(folder_ids);
        parsed.agent_readable = Some(readable);
        self.search_messages_parsed(parsed, cursor, limit).await
    }

    /// The messages in `folder_id`, newest first, that an agent may read
    /// when it may read the folders `readable`, and only the unread ones with
    /// `unread_only`. See [`Self::agent_folder_ids`].
    pub async fn agent_folder_messages(
        &self,
        folder_id: i64,
        readable: Vec<i64>,
        unread_only: bool,
        cursor: Option<MessageCursor>,
        limit: i64,
    ) -> Result<MessagePage> {
        let query = ParsedQuery {
            filters: if unread_only {
                vec![Filter::Unread]
            } else {
                Vec::new()
            },
            folder_ids: Some(vec![folder_id]),
            agent_readable: Some(readable),
            ..ParsedQuery::default()
        };
        let limit = limit.clamp(1, 100);
        self.db
            .read(move |conn| repo::search::scoped_message_page(conn, &query, cursor, limit))
            .await
    }

    /// The folders that decide whether an agent may read `message_id`: its
    /// folder and every other folder or label it's in, except Gmail's All
    /// Mail, which every Gmail message is in. An agent may read the message
    /// only when it may read each of them, so a folder or label hidden from
    /// agents, as Spam and Trash are until the user shows them, wins over any
    /// other the message is in.
    pub async fn agent_folder_ids(&self, message_id: i64) -> Result<Vec<i64>> {
        self.db
            .read(move |conn| repo::messages::agent_folder_ids(conn, message_id))
            .await
    }

    /// The Inbox mail `rule` matches now, saved or not, that an agent may
    /// read when it may read the folders `readable`. See
    /// [`Self::agent_folder_ids`].
    pub async fn agent_rule_matches(
        &self,
        rule: MailRule,
        readable: Vec<i64>,
    ) -> Result<InboxMatches> {
        // From now, so counts that queue up end together.
        let deadline = Instant::now() + RULE_COUNT_LIMIT;
        let turn = tokio::time::timeout_at(deadline, COUNTING.lock())
            .await
            .map_err(|_| {
                CoreError::Other("another count is still running; ask again in a moment".into())
            })?;
        let store = self.paths.db_file();
        // On a connection of its own, as the app's reads would wait for it.
        tokio::task::spawn_blocking(move || {
            // The count goes on when nobody waits for it any more.
            let _turn = turn;
            let conn = crate::db::pinned_reader(&store)?;
            rules::check(&conn, &rule)?;
            rules::inbox_matches_within(&conn, &rule, Some(&readable), Some(deadline.into_std()))
        })
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?
    }

    /// A message as sync stored it, without the pictures `get_body` puts in
    /// its HTML. A body that isn't downloaded yet starts downloading.
    ///
    /// A draft with files from the composer or an agent lists these files in
    /// place of its synced attachments, with the `id` that the reader gives
    /// them.
    pub async fn stored_message(&self, message_id: i64) -> Result<MessageDetail> {
        let mut message = self
            .db
            .read(move |conn| repo::messages::detail(conn, message_id))
            .await?;
        if message.body_state == "none" {
            let _ = self
                .request_body(message.account_id, message_id, false)
                .await;
        }
        self.show_staged_attachments(std::slice::from_mut(&mut message))
            .await?;
        Ok(message)
    }

    /// A conversation's messages as sync stored them, oldest first. Its
    /// drafts list their files as `stored_message` tells.
    pub async fn stored_thread_messages(&self, thread_id: i64) -> Result<Vec<MessageDetail>> {
        let mut messages = self
            .db
            .read(move |conn| repo::messages::list_for_thread(conn, thread_id))
            .await?;
        self.show_staged_attachments(&mut messages).await?;
        Ok(messages)
    }

    /// Give each draft the files that the composer or an agent attached to
    /// it, as the composer shows them. These files replace the attachments
    /// that sync stored for the draft, as in `get_draft`. The paths of the
    /// files stay out: an agent gets the name, the type and the size.
    async fn show_staged_attachments(&self, messages: &mut [MessageDetail]) -> Result<()> {
        for message in messages.iter_mut().filter(|message| message.is_draft) {
            let staged = self.staged_files(message.id).await?;
            if staged.is_empty() {
                // The synced files without a name get the names that
                // `get_draft` gives them. Thus the draft tools find them.
                for file in message.attachments.iter_mut() {
                    if !file.is_inline && file.filename.as_deref().is_none_or(str::is_empty) {
                        file.filename = Some(crate::mime::unnamed_attachment_name(file.id));
                    }
                }
                continue;
            }
            message
                .attachments
                .retain(|attachment| attachment.is_inline);
            message.attachments.extend(staged);
        }
        Ok(())
    }

    /// Contacts matching `query` that `account_ids` know, or every account
    /// when `None`: saved contacts, and people from the mail when the user lets
    /// suggestions learn. Unlike `list_contacts`, the accounts always narrow it,
    /// whatever the suggestion settings say.
    pub async fn contacts_for_accounts(
        &self,
        query: String,
        account_ids: Option<Vec<i64>>,
        limit: i64,
    ) -> Result<Vec<Address>> {
        self.db
            .read(move |conn| {
                let learned = repo::settings::get(conn)?.suggest_learned_contacts;
                let limit = limit.clamp(1, 50);
                let Some(account_ids) = account_ids else {
                    return repo::contacts::autocomplete(conn, &query, None, learned, limit);
                };
                let mut found: Vec<Address> = Vec::new();
                for account_id in account_ids {
                    let matches = repo::contacts::autocomplete(
                        conn,
                        &query,
                        Some(account_id),
                        learned,
                        limit,
                    )?;
                    for address in matches {
                        if !found
                            .iter()
                            .any(|known| known.email.eq_ignore_ascii_case(&address.email))
                        {
                            found.push(address);
                        }
                    }
                }
                found.truncate(usize::try_from(limit).unwrap_or_default());
                Ok(found)
            })
            .await
    }

    /// Saves a draft an agent wrote, remembering it as the agent's until
    /// someone else saves it. Saving over a draft that isn't the agent's, or
    /// that changed or went to Trash or Spam since the agent's last save,
    /// fails with `NotFound`.
    pub async fn save_agent_draft(&self, args: SaveDraftArgs, agent: String) -> Result<i64> {
        self.save_draft_as(args, Some(agent)).await
    }

    /// Whether `draft_id` is a draft an agent wrote that nobody saved or
    /// threw away since.
    pub async fn agent_draft_unchanged(&self, draft_id: i64) -> Result<bool> {
        self.db
            .read(move |conn| repo::agent_drafts::unchanged(conn, draft_id))
            .await
    }

    /// Tells if `path` is in a folder where Flectar Mail keeps mail, keys
    /// and settings. Agents cannot attach those files, and cannot save files
    /// there. A path can name these folders as the app names them, with their
    /// links resolved, or through another mount of the same folder, as the
    /// Flatpak's `/var/data` is.
    pub async fn keeps_file(&self, path: &Path) -> bool {
        let folders = [self.paths.data_dir.clone(), self.paths.cache_dir.clone()];
        for folder in &folders {
            if path.starts_with(folder) {
                return true;
            }
            if let Ok(folder) = tokio::fs::canonicalize(folder).await
                && path.starts_with(folder)
            {
                return true;
            }
        }
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || is_in_one_of(&folders, &path))
            .await
            .unwrap_or(true)
    }

    /// The folder for the copies of the files that agents attach. A copy
    /// stays there until its draft keeps a copy of its own. If the app stops
    /// before that, the app removes the copy when it starts again.
    pub fn agent_file_copies_dir(&self) -> std::path::PathBuf {
        self.paths.temp_dir()
    }

    /// Changes what agents may do, read and written on the writer thread so
    /// no other preference is overwritten with a stale copy.
    pub async fn update_agent_access(
        &self,
        change: impl FnOnce(&mut AgentAccess) + Send + 'static,
    ) -> Result<AgentAccess> {
        self.db
            .write(move |conn| {
                let mut settings = repo::settings::get(conn)?;
                change(&mut settings.agent_access);
                repo::settings::set(conn, &settings)?;
                Ok(settings.agent_access)
            })
            .await
    }

    pub async fn record_agent_activity(&self, entry: NewAgentActivity) -> Result<()> {
        self.db
            .write(move |conn| repo::agent_activity::record(conn, &entry))
            .await
    }

    /// The newest `limit` activity log entries, newest first.
    pub async fn agent_activity(&self, limit: i64) -> Result<Vec<AgentActivity>> {
        self.db
            .read(move |conn| repo::agent_activity::list(conn, limit, now_ms()))
            .await
    }

    /// Takes back what an agent changed in activity entry `activity_id`, as
    /// far as it still can. False when there was nothing left to undo.
    pub async fn undo_agent_activity(&self, activity_id: i64) -> Result<bool> {
        let undo = self
            .db
            .write(move |conn| repo::agent_activity::claim_undo(conn, activity_id, now_ms()))
            .await?;
        if undo.is_empty() {
            return Ok(false);
        }
        let undone = self.take_back(undo).await;
        // The entry stays undone once anything was taken back, so nothing is
        // taken back twice.
        if matches!(undone, Ok(false)) {
            self.db
                .write(move |conn| repo::agent_activity::release_undo(conn, activity_id))
                .await?;
        }
        undone
    }

    /// Takes back queued actions, and puts labels back as they were, where
    /// the mail's folders still allow it.
    async fn take_back(&self, undo: Undo) -> Result<bool> {
        let mut undone = !undo.action_ids.is_empty() && self.undo_actions(undo.action_ids).await?;
        let mut labels = BTreeMap::<(i64, bool), Vec<i64>>::new();
        for change in undo.label_changes {
            labels
                .entry((change.label_id, change.added))
                .or_default()
                .push(change.message_id);
        }
        for ((label_id, added), message_ids) in labels {
            let relabeled = self
                .perform_action(PerformActionArgs {
                    kind: if added {
                        ActionKind::RemoveLabel
                    } else {
                        ActionKind::AddLabel
                    },
                    target: ActionTarget::Messages(message_ids),
                    params: Some(ActionParams {
                        label_id: Some(label_id),
                        ..Default::default()
                    }),
                })
                .await;
            match relabeled {
                Ok(_) => undone = true,
                Err(CoreError::NotAllowed(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(undone)
    }

    /// Which of `message_ids` have label `label_id`.
    pub async fn messages_with_label(
        &self,
        message_ids: Vec<i64>,
        label_id: i64,
    ) -> Result<Vec<i64>> {
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT 1 FROM message_labels WHERE message_id = ?1 AND label_id = ?2",
                )?;
                let mut labelled = Vec::new();
                for message_id in message_ids {
                    if stmt.exists(rusqlite::params![message_id, label_id])? {
                        labelled.push(message_id);
                    }
                }
                Ok(labelled)
            })
            .await
    }

    pub async fn clear_agent_activity(&self) -> Result<()> {
        self.db
            .write(move |conn| repo::agent_activity::clear(conn))
            .await
    }
}

/// Which of an account's `folders` that hold mail are its own rather than
/// other people's or shared with the user, as far as Flectar Mail can tell,
/// for agents moving mail. On IMAP that takes working out; with every other
/// protocol each folder is the account's own. Gmail labels belong to one
/// account, Flectar Mail reads only the JMAP account the user signed in to,
/// which JMAP keeps apart from the accounts of mailboxes others share, the
/// folder tree of an Exchange mailbox holds only its own folders, and POP3
/// folders and mail on this device exist only here.
pub fn own_folder_ids(protocol: MailProtocol, folders: &[&FolderInfo]) -> HashSet<i64> {
    match protocol {
        MailProtocol::Imap => own_imap_folder_ids(folders),
        MailProtocol::Gmail
        | MailProtocol::Jmap
        | MailProtocol::Pop3
        | MailProtocol::Local
        | MailProtocol::Exchange
        | MailProtocol::Graph => folders
            .iter()
            .filter(|folder| folder.selectable)
            .map(|folder| folder.id)
            .collect(),
    }
}

/// An IMAP server lists other users' and shared folders with the account's
/// own (RFC 2342 namespaces), and Flectar Mail doesn't ask which are which:
/// imap-proto can't read the NAMESPACE answer. Those folders sit under a
/// namespace root such as "Other Users/" or "Shared Folders/", which holds no
/// mail, so a folder counts when every folder above it holds mail. A folder of
/// the account's own under a folder that holds none doesn't count either,
/// which is the safe way to be wrong. The Inbox and what's inside it are
/// always the account's own. A server that keeps the account's folders inside
/// the Inbox, as its special folders show, can keep shared ones at the top, so
/// there only those count.
fn own_imap_folder_ids(folders: &[&FolderInfo]) -> HashSet<i64> {
    let in_inbox = |folder: &FolderInfo| {
        let Some(rest) = folder
            .path
            .get(..5)
            .filter(|start| start.eq_ignore_ascii_case("INBOX"))
            .map(|_| &folder.path[5..])
        else {
            return false;
        };
        rest.is_empty()
            || folder
                .delimiter
                .as_deref()
                .is_some_and(|delimiter| !delimiter.is_empty() && rest.starts_with(delimiter))
    };
    let kept_in_inbox = folders.iter().any(|folder| {
        folder
            .role
            .as_deref()
            .is_some_and(|role| role != roles::INBOX)
            && in_inbox(folder)
            && !folder.path.eq_ignore_ascii_case("INBOX")
    });
    let holding_mail = folders
        .iter()
        .filter(|folder| folder.selectable)
        .map(|folder| folder.path.as_str())
        .collect::<HashSet<_>>();
    let under_folders_only = |folder: &FolderInfo| {
        let Some(delimiter) = folder.delimiter.as_deref().filter(|d| !d.is_empty()) else {
            return true;
        };
        let mut path = folder.path.as_str();
        while let Some((parent, _)) = path.rsplit_once(delimiter) {
            if parent.is_empty() {
                break;
            }
            if !holding_mail.contains(parent) {
                return false;
            }
            path = parent;
        }
        true
    };
    folders
        .iter()
        .filter(|folder| {
            folder.selectable
                && (in_inbox(folder) || (!kept_in_inbox && under_folders_only(folder)))
        })
        .map(|folder| folder.id)
        .collect()
}

/// Whether a message is end-to-end encrypted, with OpenPGP or S/MIME, judged
/// from what sync stored and without decrypting anything.
pub fn is_end_to_end_encrypted(message: &MessageDetail) -> bool {
    const ARMOR: &str = "-----BEGIN PGP MESSAGE-----";
    let armored = |body: &Option<String>| body.as_deref().is_some_and(|body| body.contains(ARMOR));
    armored(&message.text_body)
        || armored(&message.html_body)
        || crate::mime::smime_parts(
            &message.attachments,
            [&message.text_body, &message.html_body]
                .into_iter()
                .flatten()
                .any(|body| !body.trim().is_empty()),
        )
        .encrypted
        || message.attachments.iter().any(|attachment| {
            let name = attachment.filename.as_deref().unwrap_or_default();
            name.eq_ignore_ascii_case("encrypted.asc")
                || attachment
                    .mime_type
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("application/pgp-encrypted"))
        })
}

/// Tells if `path`, or a folder above it, is one of `folders`. The check asks
/// the system which folder each path leads to, so it doesn't depend on how
/// the path spells it. A bind mount shows a folder at a second path, and the
/// Flatpak shows the app's own folders at `/var/data` and `/var/cache` too.
fn is_in_one_of(folders: &[std::path::PathBuf], path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let kept = folders
            .iter()
            .filter_map(|folder| std::fs::metadata(folder).ok())
            .map(|folder| (folder.dev(), folder.ino()))
            .collect::<Vec<_>>();
        path.ancestors()
            .filter_map(|folder| std::fs::metadata(folder).ok())
            .any(|folder| kept.contains(&(folder.dev(), folder.ino())))
    }
    #[cfg(not(unix))]
    {
        let _ = (folders, path);
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::models::{AttachmentMeta, MailRights};

    fn attachment(filename: &str, mime_type: &str) -> AttachmentMeta {
        AttachmentMeta {
            id: 1,
            filename: Some(filename.into()),
            mime_type: Some(mime_type.into()),
            size: Some(10),
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        }
    }

    fn folder(id: i64, path: &str, delimiter: &str, role: Option<&str>) -> FolderInfo {
        FolderInfo {
            id,
            account_id: 1,
            parent_id: None,
            display_name: path.into(),
            is_jmap: false,
            path: path.into(),
            delimiter: Some(delimiter.into()),
            role: role.map(str::to_owned),
            selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            mail_rights: MailRights::ALL,
        }
    }

    /// A namespace root or other folder that holds no mail.
    fn container(id: i64, path: &str, delimiter: &str) -> FolderInfo {
        FolderInfo {
            selectable: false,
            ..folder(id, path, delimiter, None)
        }
    }

    fn own(protocol: MailProtocol, folders: &[FolderInfo]) -> Vec<i64> {
        let folders = folders.iter().collect::<Vec<_>>();
        let mut ids = own_folder_ids(protocol, &folders)
            .into_iter()
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn agents_move_mail_only_between_folders_the_account_owns() {
        // Dovecot and Cyrus keep the account's folders at the top, other
        // users' and shared ones under a namespace root that holds no mail,
        // listed or not.
        let at_top = [
            folder(1, "INBOX", "/", Some(roles::INBOX)),
            folder(2, "INBOX/Receipts", "/", None),
            folder(3, "Sent", "/", Some(roles::SENT)),
            folder(4, "Work", "/", None),
            folder(5, "Work/Clients", "/", None),
            container(6, "shared", "/"),
            container(7, "shared/bob", "/"),
            folder(8, "shared/bob/Drop", "/", None),
            folder(9, "Public Folders/Drop", "/", None),
            container(10, "Shared Folders", "/"),
            // Named like a special folder, so taken for one.
            folder(11, "Shared Folders/Trash", "/", Some(roles::TRASH)),
        ];
        assert_eq!(own(MailProtocol::Imap, &at_top), [1, 2, 3, 4, 5]);
        // Courier and older Cyrus keep them inside the Inbox, and shared
        // folders, another user's Inbox among them, can sit at the top.
        let in_inbox = [
            folder(1, "INBOX", ".", Some(roles::INBOX)),
            folder(2, "INBOX.Sent", ".", Some(roles::SENT)),
            folder(3, "INBOX.Receipts", ".", None),
            folder(4, "announcements", ".", None),
            container(5, "user", "."),
            folder(6, "user.bob", ".", None),
        ];
        assert_eq!(own(MailProtocol::Imap, &in_inbox), [1, 2, 3]);
        // Elsewhere every folder that holds mail is the account's own.
        for protocol in [
            MailProtocol::Gmail,
            MailProtocol::Jmap,
            MailProtocol::Pop3,
            MailProtocol::Local,
            MailProtocol::Exchange,
            MailProtocol::Graph,
        ] {
            assert_eq!(own(protocol, &in_inbox), [1, 2, 3, 4, 6]);
        }
    }

    #[test]
    fn every_folder_a_message_is_in_decides_for_agents_but_gmail_all_mail() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
                (2, 1, 'Work', NULL), (3, 1, 'All Mail', 'all');",
        )
        .unwrap();
        let (_, message_id) = testutil::seed_message(&conn, "a@example.com", "Plans", false);
        conn.execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 2), (?1, 3)",
            [message_id],
        )
        .unwrap();
        let folders = || repo::messages::agent_folder_ids(&conn, message_id).unwrap();
        // Each folder a message is in counts, as a JMAP message is in each of
        // its mailboxes, and a server's own All Mail is a folder like any
        // other.
        assert_eq!(folders(), [1, 2, 3]);
        // Gmail's All Mail has every message, Spam and Trash too, so it
        // decides nothing; labels do.
        conn.execute(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail' WHERE id = 1",
            [],
        )
        .unwrap();
        assert_eq!(folders(), [1, 2]);
        // A message only in All Mail is in no folder an agent could read it in.
        conn.execute(
            "UPDATE messages SET folder_id = 3 WHERE id = ?1",
            [message_id],
        )
        .unwrap();
        conn.execute(
            "DELETE FROM message_folders WHERE message_id = ?1 AND folder_id = 2",
            [message_id],
        )
        .unwrap();
        assert!(folders().is_empty());
    }

    /// A Gmail account as sync stores it: Inbox, the synthetic Archive and
    /// All Mail, Spam, Trash and a user label, with every message in All Mail.
    /// Returns the ids of a message in the Inbox, one in Spam, one in the Inbox
    /// under the label, one archived, and one sync placed only in All Mail.
    fn seed_gmail(conn: &rusqlite::Connection) -> [i64; 5] {
        testutil::seed_account(conn);
        conn.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES
                (2, 1, '[Gmail]/Archive', 'archive'),
                (3, 1, '[Gmail]/All Mail', 'all'),
                (4, 1, 'SPAM', 'spam'),
                (5, 1, 'TRASH', 'trash'),
                (6, 1, 'Taxes', NULL);",
        )
        .unwrap();
        // Each message, oldest first: its folder, its labels besides All Mail,
        // and whether it's read.
        let shapes: [(i64, &[i64], bool); 5] = [
            (1, &[1], true),
            (4, &[4], false),
            (1, &[1, 6], true),
            (2, &[2], false),
            (3, &[], true),
        ];
        let mut ids = [0; 5];
        for (index, (folder, labels, read)) in shapes.into_iter().enumerate() {
            let (_, id) = testutil::seed_message(conn, "a@example.com", "quarterly plans", false);
            conn.execute(
                "UPDATE messages SET folder_id = ?2, date = ?3, is_read = ?4 WHERE id = ?1",
                rusqlite::params![id, folder, 1000 + index as i64, read],
            )
            .unwrap();
            for label in labels.iter().chain(&[3]) {
                conn.execute(
                    "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, ?2)",
                    [id, *label],
                )
                .unwrap();
            }
            repo::search::index_message(conn, id).unwrap();
            ids[index] = id;
        }
        ids
    }

    /// The folders an agent may read under `access`, as the app works them
    /// out: selectable folders `AgentAccess::shows_folder` keeps.
    async fn readable(core: &Core, access: &AgentAccess) -> Vec<i64> {
        core.list_folders(None)
            .await
            .unwrap()
            .iter()
            .filter(|folder| folder.selectable && access.shows_folder(folder))
            .map(|folder| folder.id)
            .collect()
    }

    #[tokio::test]
    async fn a_count_for_an_agent_holds_up_no_read_and_waits_its_turn() {
        use crate::models::{RuleAction, RuleCondition, RuleField, RuleOp};
        use tokio::time::timeout;

        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let message_id = core
            .db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(testutil::seed_message(conn, "news@example.com", "Digest", false).1)
            })
            .await
            .unwrap();
        let rule = MailRule {
            id: 0,
            account_id: Some(1),
            name: "News".into(),
            enabled: true,
            match_all: true,
            conditions: vec![RuleCondition {
                field: RuleField::From,
                header: String::new(),
                op: RuleOp::Contains,
                value: "news".into(),
                negate: false,
            }],
            actions: vec![RuleAction::MarkRead],
            stop: false,
        };
        let count = || core.agent_rule_matches(rule.clone(), vec![1]);
        let soon = Duration::from_secs(5);

        // It counts while the app reads, so neither waits for the other.
        let (started, starts) = tokio::sync::oneshot::channel();
        let (end, ends) = std::sync::mpsc::channel::<()>();
        let db = core.db.clone();
        let reading = tokio::spawn(async move {
            db.read(move |_| {
                let _ = started.send(());
                let _ = ends.recv();
                Ok(())
            })
            .await
        });
        starts.await.unwrap();
        let found = timeout(soon, count()).await.expect("a read held it up");
        assert_eq!(found.unwrap().message_ids, [message_id]);
        drop(end);
        reading.await.unwrap().unwrap();

        // Another agent's count goes first, and one that waits too long says so.
        let turn = COUNTING.lock().await;
        tokio::time::pause();
        let late = count().await;
        tokio::time::resume();
        assert!(late.unwrap_err().to_string().contains("still running"));
        drop(turn);
        assert!(timeout(soon, count()).await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn on_gmail_spam_and_hidden_labels_stay_hidden_from_agents_everywhere() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let [inbox, spam, labeled, archived, all_only] =
            core.db.write(|conn| Ok(seed_gmail(conn))).await.unwrap();
        let mut access = AgentAccess {
            enabled: true,
            ..AgentAccess::default()
        };
        let sorted = |mut ids: Vec<i64>| {
            ids.sort_unstable();
            ids
        };
        // Every way an agent comes to mail agrees with the rule for one
        // message: each folder that decides it is one the agent may read.
        let check = async |access: &AgentAccess, expected: &[i64]| {
            let readable = readable(&core, access).await;
            for id in [inbox, spam, labeled, archived, all_only] {
                let folders = core.agent_folder_ids(id).await.unwrap();
                let shown = !folders.is_empty() && folders.iter().all(|id| readable.contains(id));
                assert_eq!(shown, expected.contains(&id), "message {id} in {folders:?}");
            }
            let found = core
                .search_messages_in_folders(
                    "quarterly".into(),
                    readable.clone(),
                    readable.clone(),
                    None,
                    50,
                )
                .await
                .unwrap();
            assert_eq!(
                sorted(found.messages.iter().map(|message| message.id).collect()),
                expected
            );
            // All Mail lists only what agents may read, as does a search in it.
            if readable.contains(&3) {
                let listed = core
                    .agent_folder_messages(3, readable.clone(), false, None, 50)
                    .await
                    .unwrap();
                assert_eq!(
                    sorted(listed.messages.iter().map(|message| message.id).collect()),
                    expected
                );
                let found = core
                    .search_messages_in_folders(
                        "quarterly".into(),
                        vec![3],
                        readable.clone(),
                        None,
                        50,
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    sorted(found.messages.iter().map(|message| message.id).collect()),
                    expected
                );
            }
        };

        // Spam and Trash stay out until the user shows them, though every
        // message is in All Mail, and so does mail sync left only there.
        check(&access, &[inbox, labeled, archived]).await;
        // Hiding a label hides its mail, though it's in the Inbox too.
        access.hidden_folders = vec![6];
        check(&access, &[inbox, archived]).await;
        let inbox_list = core
            .agent_folder_messages(1, readable(&core, &access).await, false, None, 50)
            .await
            .unwrap();
        assert_eq!(
            inbox_list
                .messages
                .iter()
                .map(|message| message.id)
                .collect::<Vec<_>>(),
            [inbox]
        );
        // An agent that names Spam in its search finds nothing there.
        let readable_now = readable(&core, &access).await;
        let named = core
            .search_messages_in_folders(
                "in:spam quarterly".into(),
                readable_now.clone(),
                readable_now,
                None,
                50,
            )
            .await
            .unwrap();
        assert!(named.messages.is_empty());
        // Hiding the synthetic Archive hides archived mail, while hiding All
        // Mail only takes that folder away: the Inbox still shows.
        access.hidden_folders = vec![2, 3];
        check(&access, &[inbox, labeled]).await;
        // Once the user shows Spam, its mail is there for agents.
        access.hidden_folders.clear();
        access.shown_folders = vec![4];
        check(&access, &[inbox, spam, labeled, archived]).await;

        // Unread only, newest first, a page at a time.
        access.shown_folders.clear();
        let readable_now = readable(&core, &access).await;
        let first = core
            .agent_folder_messages(3, readable_now.clone(), false, None, 2)
            .await
            .unwrap();
        assert_eq!(
            first
                .messages
                .iter()
                .map(|message| message.id)
                .collect::<Vec<_>>(),
            [archived, labeled]
        );
        let rest = core
            .agent_folder_messages(3, readable_now.clone(), false, first.next_cursor, 2)
            .await
            .unwrap();
        assert_eq!(
            rest.messages
                .iter()
                .map(|message| message.id)
                .collect::<Vec<_>>(),
            [inbox]
        );
        assert!(rest.next_cursor.is_none());
        // The spam is unread too, but stays hidden.
        let unread = core
            .agent_folder_messages(3, readable_now, true, None, 50)
            .await
            .unwrap();
        assert_eq!(
            unread
                .messages
                .iter()
                .map(|message| message.id)
                .collect::<Vec<_>>(),
            [archived]
        );
    }

    #[tokio::test]
    async fn an_agent_changes_its_draft_only_until_the_user_does() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let draft = |draft_id: Option<i64>, text: &str| SaveDraftArgs {
            draft_id,
            account_id: 1,
            from: None,
            to: vec![Address {
                name: None,
                email: "alex@example.com".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Plans".into(),
            body_text: text.into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        };

        let id = core
            .save_agent_draft(draft(None, "First"), "Test agent".into())
            .await
            .unwrap();
        assert!(core.agent_draft_unchanged(id).await.unwrap());
        let again = core
            .save_agent_draft(draft(Some(id), "Second"), "Test agent".into())
            .await
            .unwrap();
        assert_eq!(again, id, "saved in place");
        assert!(core.agent_draft_unchanged(id).await.unwrap());
        assert_eq!(core.get_draft(id).await.unwrap().body_text, "Second");

        // The user throws it away, and the agent cannot change it then.
        core.db
            .write(move |conn| {
                conn.execute_batch(&format!(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (9, 1, 'Trash', 'trash');
                     INSERT INTO message_folders (message_id, folder_id) VALUES ({id}, 9);"
                ))?;
                Ok(())
            })
            .await
            .unwrap();
        let thrown = core
            .save_agent_draft(draft(Some(id), "Kept"), "Test agent".into())
            .await;
        assert!(matches!(thrown, Err(CoreError::NotFound(_))), "{thrown:?}");
        assert_eq!(core.get_draft(id).await.unwrap().body_text, "Second");
        core.db
            .write(|conn| {
                conn.execute("DELETE FROM message_folders WHERE folder_id = 9", [])?;
                Ok(())
            })
            .await
            .unwrap();

        // The user saves it from the composer: from now on it's theirs, even
        // for a save the agent started before.
        core.save_draft(draft(Some(id), "Mine now")).await.unwrap();
        assert!(!core.agent_draft_unchanged(id).await.unwrap());
        let late = core
            .save_agent_draft(draft(Some(id), "Third"), "Test agent".into())
            .await;
        assert!(matches!(late, Err(CoreError::NotFound(_))), "{late:?}");
        assert_eq!(core.get_draft(id).await.unwrap().body_text, "Mine now");
        // A draft the user wrote never was the agent's.
        let own = core.save_draft(draft(None, "My own")).await.unwrap();
        assert!(!core.agent_draft_unchanged(own).await.unwrap());
        let taken = core
            .save_agent_draft(draft(Some(own), "Taken"), "Test agent".into())
            .await;
        assert!(matches!(taken, Err(CoreError::NotFound(_))), "{taken:?}");
        assert_eq!(core.get_draft(own).await.unwrap().body_text, "My own");
    }

    #[tokio::test]
    async fn agents_read_the_files_attached_to_a_draft() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let notes = temp.path().join("notes.txt");
        std::fs::write(&notes, "Bring the plans.").unwrap();
        let draft = SaveDraftArgs {
            draft_id: None,
            account_id: 1,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Plans".into(),
            body_text: "Hi".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![crate::models::DraftAttachmentIn {
                file_path: notes.to_string_lossy().into_owned(),
                filename: "notes.txt".into(),
                mime_type: None,
            }],
            request_read_receipt: false,
            importance: Default::default(),
        };
        let id = core
            .save_agent_draft(draft.clone(), "Test agent".into())
            .await
            .unwrap();
        let plain = core
            .save_agent_draft(
                SaveDraftArgs {
                    attachments: Vec::new(),
                    ..draft
                },
                "Test agent".into(),
            )
            .await
            .unwrap();
        // Sync stored parts for both drafts, as for a draft from another
        // device. The files of the composer replace them, except the inline
        // image that the text shows. Parts without a name get the names that
        // `get_draft` gives them.
        core.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO attachments (id, message_id, filename, mime_type, size, is_inline)
                     VALUES (1, ?1, 'old.pdf', 'application/pdf', 5, 0),
                            (2, ?1, 'logo.png', 'image/png', 3, 1),
                            (3, ?2, 'kept.pdf', 'application/pdf', 7, 0),
                            (4, ?2, NULL, 'application/pdf', 4, 0),
                            (5, ?2, '\u{202E}', 'application/pdf', 4, 0)",
                    [id, plain],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let files = |message: &MessageDetail| {
            message
                .attachments
                .iter()
                .map(|file| {
                    (
                        file.filename.clone().unwrap_or_default(),
                        file.mime_type.clone().unwrap_or_default(),
                        file.size,
                        file.is_inline,
                    )
                })
                .collect::<Vec<_>>()
        };
        let expected = [
            ("logo.png".to_owned(), "image/png".to_owned(), Some(3), true),
            (
                "notes.txt".to_owned(),
                "text/plain".to_owned(),
                Some(16),
                false,
            ),
        ];
        assert_eq!(files(&core.stored_message(id).await.unwrap()), expected);
        let synced = |name: &str, size| {
            (
                name.to_owned(),
                "application/pdf".to_owned(),
                Some(size),
                false,
            )
        };
        let kept = [
            synced("kept.pdf", 7),
            synced("attachment-4", 4),
            synced("attachment-5", 4),
        ];
        assert_eq!(files(&core.stored_message(plain).await.unwrap()), kept);

        let thread_id = core.stored_message(id).await.unwrap().thread_id;
        let thread = core.stored_thread_messages(thread_id).await.unwrap();
        let draft = thread.iter().find(|message| message.id == id).unwrap();
        assert_eq!(files(draft), expected);

        // A staged file that is gone does not stop the read. The draft still
        // lists it, without a size.
        let staged = core.get_draft(id).await.unwrap().attachments[0]
            .file_path
            .clone();
        std::fs::remove_file(staged).unwrap();
        assert_eq!(
            files(&core.stored_message(id).await.unwrap()),
            [
                expected[0].clone(),
                ("notes.txt".to_owned(), "text/plain".to_owned(), None, false),
            ]
        );
    }

    #[tokio::test]
    async fn the_user_undoes_what_an_agent_changed_from_its_log_entry() {
        use crate::models::AgentOutcome;

        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let message_id = core
            .db
            .write(|conn| {
                testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Archive', 'archive')",
                    [],
                )?;
                Ok(testutil::seed_message(conn, "alice@test.dev", "Plans", false).1)
            })
            .await
            .unwrap();
        let folder = || async {
            core.db
                .read(move |conn| repo::messages::get_row(conn, message_id))
                .await
                .unwrap()
                .unwrap()
                .folder_id
        };
        let archived = core
            .perform_action(PerformActionArgs {
                kind: ActionKind::Archive,
                target: ActionTarget::Messages(vec![message_id]),
                params: None,
            })
            .await
            .unwrap()
            .action_ids;
        assert_eq!(folder().await, Some(2));
        core.record_agent_activity(NewAgentActivity {
            occurred_at: 1,
            agent: "Test agent".into(),
            tool: "move_messages".into(),
            account_id: Some(1),
            folder_id: Some(2),
            items: 1,
            outcome: AgentOutcome::Done,
            action_ids: archived,
            label_changes: Vec::new(),
        })
        .await
        .unwrap();
        let entry = core.agent_activity(1).await.unwrap().remove(0);
        assert!(entry.undoable);

        assert!(core.undo_agent_activity(entry.id).await.unwrap());
        assert_eq!(folder().await, Some(1), "back in the inbox");
        let entry = core.agent_activity(1).await.unwrap().remove(0);
        assert!(entry.undone && !entry.undoable);
        assert!(
            !core.undo_agent_activity(entry.id).await.unwrap(),
            "undone once"
        );
        assert_eq!(folder().await, Some(1));

        // A label it added comes off again.
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO labels (id, name, keyword) VALUES (7, 'Later', 'later')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        core.perform_action(PerformActionArgs {
            kind: ActionKind::AddLabel,
            target: ActionTarget::Messages(vec![message_id]),
            params: Some(ActionParams {
                label_id: Some(7),
                ..Default::default()
            }),
        })
        .await
        .unwrap();
        assert_eq!(
            core.messages_with_label(vec![message_id], 7).await.unwrap(),
            [message_id]
        );
        core.record_agent_activity(NewAgentActivity {
            occurred_at: now_ms(),
            agent: "Test agent".into(),
            tool: "label_messages".into(),
            account_id: Some(1),
            folder_id: None,
            items: 1,
            outcome: AgentOutcome::Done,
            action_ids: Vec::new(),
            label_changes: vec![repo::agent_activity::LabelChange {
                message_id,
                label_id: 7,
                added: true,
            }],
        })
        .await
        .unwrap();
        let entry = core.agent_activity(1).await.unwrap().remove(0);
        assert_eq!(entry.tool, "label_messages");
        assert!(core.undo_agent_activity(entry.id).await.unwrap());
        assert!(
            core.messages_with_label(vec![message_id], 7)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn smime_parts_scope_the_reader_actions_to_this_message() {
        use crate::mime::{SmimeParts, smime_parts};
        for (name, kind, signed, encrypted) in [
            ("", "application/pkcs7-signature", true, false),
            (
                "smime.p7m",
                "APPLICATION/X-PKCS7-MIME; Smime-Type=\"signed-data\"",
                true,
                false,
            ),
            ("smime.p7m", "application/pkcs7-mime", true, true),
            ("", "application/x-pkcs7-mime", true, true),
            (
                "",
                "application/pkcs7-mime; smime-type=enveloped-data",
                false,
                true,
            ),
            ("contract.pdf.p7m", "application/pkcs7-mime", false, false),
            (
                "",
                "application/pkcs7-mime; smime-type=authEnveloped-data",
                false,
                true,
            ),
            ("SMIME.P7M", "application/octet-stream", true, true),
            ("schedule", "text/calendar", false, false),
        ] {
            let mut file = attachment(name, kind);
            assert_eq!(
                smime_parts(std::slice::from_ref(&file), true),
                SmimeParts { signed, encrypted }
            );
            file.inside_message = true;
            assert_eq!(smime_parts(&[file], true), SmimeParts::default());
        }
    }

    #[test]
    fn encrypted_mail_is_recognized_without_decrypting_it() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (_, message_id) = testutil::seed_message(&conn, "a@example.com", "Plans", false);
        let mut message = repo::messages::detail(&conn, message_id).unwrap();
        assert!(!is_end_to_end_encrypted(&message));

        message.text_body = Some("Hi\n-----BEGIN PGP MESSAGE-----\nhQEM...".into());
        assert!(is_end_to_end_encrypted(&message));
        message.text_body = Some("Signed, not secret.".into());
        assert!(!is_end_to_end_encrypted(&message));

        for (filename, mime_type) in [
            ("Encrypted.asc", "application/octet-stream"),
            ("", "application/pgp-encrypted"),
            ("smime.p7m", "application/pkcs7-mime"),
            ("", "application/x-pkcs7-mime; smime-type=enveloped-data"),
        ] {
            message.attachments = vec![attachment(filename, mime_type)];
            assert!(is_end_to_end_encrypted(&message), "{filename} {mime_type}");
        }
        message.attachments = vec![attachment(
            "smime.p7m",
            "application/pkcs7-mime; smime-type=signed-data",
        )];
        assert!(!is_end_to_end_encrypted(&message));
        message.attachments = vec![attachment("contract.pdf.p7m", "application/pkcs7-mime")];
        assert!(!is_end_to_end_encrypted(&message));
        message.text_body = None;
        message.html_body = None;
        assert!(is_end_to_end_encrypted(&message));
        message.attachments = vec![attachment("signature.asc", "application/pgp-signature")];
        assert!(!is_end_to_end_encrypted(&message));
    }

    /// The Flatpak also shows the app's data folder at /var/data. The check
    /// goes by the folder that a path leads to, so that path is the app's too.
    #[cfg(unix)]
    #[test]
    fn the_folders_of_the_app_are_closed_at_any_path() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let mail = root.path().join("mail");
        std::fs::create_dir(&data).unwrap();
        std::fs::create_dir(&mail).unwrap();
        // A link leads to the folder the way a bind mount does, which a test
        // can't make without privileges. The check doesn't read the text of
        // the path.
        let elsewhere = root.path().join("elsewhere");
        std::os::unix::fs::symlink(&data, &elsewhere).unwrap();
        let folders = [data.clone()];
        assert!(is_in_one_of(&folders, &elsewhere.join("flectar-mail.db")));
        assert!(is_in_one_of(&folders, &elsewhere.join("attachments/1")));
        assert!(is_in_one_of(&folders, &data));
        assert!(!is_in_one_of(&folders, &mail.join("flectar-mail.db")));
        assert!(!is_in_one_of(&folders, root.path()));
    }
}
