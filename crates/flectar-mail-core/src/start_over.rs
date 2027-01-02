//! Starts the mail store over from what still reads of its damaged file
//! (#948): what [`crate::db::start_over`] cannot know of the store.
//!
//! Mail that a server holds is read from the server again, so none of it is
//! carried, and no account remembers how far it had read. What the user set
//! up is carried: accounts, folders, labels, rules, identities, contacts and
//! settings. Mail kept only on this device is in files beside the store, one
//! a message, and is filed again from those.
//!
//! Nothing on a server changes because of what did not read here: a row that
//! is gone is never taken for something the user removed.
//!
//! The rows of the new store get the numbers SQLite gives them, which other
//! rows of the old one had. What names mail by number outside the store and
//! is made again when it is needed goes before the new store takes the old
//! one's place. Nothing else goes before that: the rest is left to the
//! launch that follows ([`Aftermath`]), which does it before anything else
//! writes mail.

use crate::config::Paths;
use crate::db::repair::Progress;
use crate::db::repo;
use crate::db::start_over::{Aside, Plan, StartOver, Taken, start_over};
use crate::db::{StoreKind, migrations};
use crate::error::{CoreError, Result};
use crate::models::{MailProtocol, RuleAction, now_ms, roles};
use crate::sync::ingest::{self, Delivery, Importer};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The tables whose rows a start over keeps: what the user set up, and what
/// the app learned that no server gives back.
const CARRIED: &[&str] = &[
    "accounts",
    "ai_usage_events",
    "app_settings",
    "auto_replies",
    "blocked_senders",
    "carddav_addressbooks",
    "carddav_config",
    "carddav_objects",
    "contact_accounts",
    "contact_entries",
    "contact_learning_state",
    "contact_photos",
    "contact_values",
    "contacts",
    "copied_authentication_results",
    "cross_store_operations",
    "folders",
    // Google goes on counting what came of a day.
    "gmail_imap_hours",
    "gmail_labels",
    "ignored_mail",
    "ignored_message_ids",
    "jmap_address_books",
    "jmap_card_books",
    "jmap_cards",
    "jmap_contact_accounts",
    "labels",
    "link_services",
    "list_columns",
    "mail_rules",
    "oldest_first_lists",
    // What was being written becomes a draft at the launch after, and names the
    // mail it answers by its Message-ID: see `open_messages::without_other_mail`.
    "open_message_parts",
    "open_messages",
    "pop3_sync_state",
    "returned_receipts",
    "sender_identities",
    "server_rule_mirrors",
    "server_rules",
    "snippets",
    "text_repairs",
];

/// The tables that start as a new store has them: mail and what hangs off
/// it, how far each account had read its server, what waited to be done
/// there, and all of Flectar Mail Sync. A table of the store is in this list
/// or in [`CARRIED`], which a test holds every migration to.
#[cfg(test)]
const LEFT: &[&str] = &[
    "agent_activity",
    "agent_activity_actions",
    "agent_activity_labels",
    "agent_drafts",
    "app_key_shares",
    "attachment_messages",
    "attachments",
    "bodies_to_read_again",
    "device_sync",
    "device_sync_local",
    "device_sync_mirror",
    "device_sync_outbox",
    "draft_attachments",
    "draft_missing_files",
    "drafts_meta",
    "ews_folders",
    "ews_sync_state",
    // What is left of a history page that `gmail_sync_state` has read past.
    "gmail_history_threads",
    "gmail_sync_state",
    "html_bodies_to_read_again",
    "jmap_full_sync_stored",
    "jmap_sync_state",
    "mail_transfers",
    "message_bodies",
    "message_embeddings",
    "message_folders",
    "message_labels",
    "message_refs",
    "message_translations",
    "messages",
    "messages_to_index_again",
    "mute_keywords",
    // A new store numbers its messages from the start, and the numbers the
    // calendar store still names are cleared: see `Aftermath::mail_links`.
    "message_id_floor",
    "notification_outbox",
    // Read aside, and the cancels of sends a server holds made again: see
    // `cancels_asked`.
    "pending_actions",
    // Read aside and made again: see `pop3_ledger`.
    "pop3_uidls",
    "read_only_here",
    "refused_recipients",
    "reply_reminders",
    "route_cache",
    "sign_in_arrivals",
    "sign_in_holds",
    "sign_in_shares",
    "snoozes",
    "sync_failures",
    "synced_send_files_gone",
    "synced_sends",
    "synced_snoozes",
    "text_readings",
    "text_readings_kept_from",
    "threads",
    "unfinished_recipients",
    "written_bodies",
];

/// The rows of mail kept only on this device: those with a file that no
/// server has a name for.
const KEPT_HERE: &str = "kept_here";
/// The labels of every message.
const KEPT_LABELS: &str = "kept_labels";
/// What each POP3 account knew of the messages its server lists.
const POP3_LEDGER: &str = "pop3_ledger";
/// Whether Flectar Mail Sync was on.
const SYNC_WAS: &str = "sync_was";
/// The notifications on screen, each with the number of the message it was
/// shown for.
const SHOWN_BEFORE: &str = "shown_before";
/// The sends, and the filings of sent mail on its server, that were not
/// done, each with what says whether its server holds it.
const WAITING: &str = "waiting_to_go";
/// The accounts that kept their mail on this device as POP3 accounts do.
const POP3_WAS: &str = "pop3_was";

/// The highest number an account is taken to have. Accounts get their
/// numbers one after another from 1, so one far above them is what damage
/// made of a number, and no new account is numbered after it.
pub(crate) const HIGHEST_ACCOUNT: i64 = 1_000_000;

fn asides() -> Vec<Aside> {
    vec![
        Aside {
            table: "messages",
            name: KEPT_HERE,
            columns: &[
                "id",
                "account_id",
                "folder_id",
                "uid",
                "gm_msgid",
                "jmap_id",
                "ews_id",
                "raw_path",
                "is_read",
                "is_starred",
                "is_draft",
                "internal_date",
            ],
            newer: &["ews_id"],
            only: Some(
                "raw_path IS NOT NULL AND uid IS NULL AND gm_msgid IS NULL AND jmap_id IS NULL
                 AND ews_id IS NULL",
            ),
        },
        Aside {
            table: "message_labels",
            name: KEPT_LABELS,
            columns: &["message_id", "label_id"],
            newer: &[],
            only: None,
        },
        Aside {
            table: "pop3_uidls",
            name: POP3_LEDGER,
            columns: &[
                "account_id",
                "uidl",
                "state",
                "message_id",
                "size",
                "sent_at",
                "stored_at",
                "missing_since",
                "attempts",
                "retry_at",
                "last_error",
                "retrieved_in",
            ],
            newer: &["retrieved_in"],
            only: None,
        },
        Aside {
            table: "device_sync",
            name: SYNC_WAS,
            columns: &["id"],
            newer: &[],
            only: None,
        },
        Aside {
            table: "notification_outbox",
            name: SHOWN_BEFORE,
            columns: &[
                "account_id",
                "notified_message_id",
                "state",
                "in_summary",
                "created_at",
                "delivered_at",
            ],
            newer: &[],
            only: Some("state IN ('delivered', 'delivering')"),
        },
        Aside {
            table: "pending_actions",
            name: WAITING,
            columns: &["account_id", "kind", "message_id", "state", "payload"],
            newer: &[],
            // A row whose kind or state is not text is not as the app wrote
            // it, and may be one of them ([`Waiting::read`]).
            only: Some(
                "(typeof(kind) <> 'text' OR kind IN ('send', 'append_sent'))
                 AND (typeof(state) <> 'text' OR state <> 'done')",
            ),
        },
        Aside {
            table: "pop3_sync_state",
            name: POP3_WAS,
            columns: &["account_id"],
            newer: &[],
            only: None,
        },
    ]
}

/// Whether every row of what was read aside as `name` was taken.
fn read_whole(taken: &Taken, name: &str) -> bool {
    taken.asides.get(name).is_some_and(|took| took.is_whole())
}

/// What a start over kept of the mail store, and what it could not keep.
///
/// The new store holds it until the user has been told
/// ([`MailKept::left`]): the app says it once the launch is over, and a
/// launch can end before that.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailKept {
    /// Accounts that are as they were and read their mail again: mail kept
    /// on this device is left out, and so is an account the launch after
    /// takes away.
    pub accounts: u32,
    /// Accounts that did not read, as far as anything still names them, and
    /// at least one where not every account read. They have to be added
    /// again.
    pub accounts_lost: u32,
    /// Messages kept only on this device that are filed again.
    pub messages: u64,
    /// Those of them in the folder for recovered mail: the folder they were
    /// in is gone, or not known.
    pub recovered: u64,
    /// Those of them that were drafts, or were waiting to be sent. This
    /// device does not send them now.
    pub unsent: u64,
    /// Messages that were waiting to be sent, at once or at a later time,
    /// and that are not among those: no file of them was only on this
    /// device. This device does not send them now either.
    pub unsent_gone: u64,
    /// How many of the messages that were waiting to be sent, kept or not,
    /// were to go out at a later time. Flectar Mail Sync shares those, so
    /// where it was on, another of the user's devices may still send one.
    pub scheduled: u64,
    /// Files of messages kept only on this device that could not be read.
    pub unreadable: u64,
    /// The settings did not read and are the app's own again.
    pub settings_reset: bool,
    /// Rules that were turned off: a folder or a label they name is gone.
    pub rules_off: u32,
    /// Flectar Mail Sync was on, or nothing says it was not, and is off on
    /// this device now.
    pub sync_off: bool,
    /// AI agents had access and have none now: an account or a folder that
    /// was hidden from them is gone, and would not be hidden as it comes
    /// back.
    pub agents_off: bool,
    /// The name of the folder for recovered mail.
    pub folder: String,
    /// Where the damaged file is kept.
    #[serde(skip)]
    pub damaged_file: PathBuf,
}

impl MailKept {
    const KEY: &'static str = "start_over.kept";

    /// Keep it in the new store until the user has been told.
    fn leave(&self, conn: &Connection) -> Result<()> {
        conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![Self::KEY, serde_json::to_string(self)?],
        )?;
        Ok(())
    }

    /// What a start over kept that the user has not been told of, if one
    /// did. One that does not read says no more than that the store started
    /// over.
    pub(crate) fn left(conn: &Connection) -> Result<Option<Self>> {
        let left = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                [Self::KEY],
                |row| row.get::<_, Value>(0),
            )
            .optional()?;
        Ok(left.map(|left| match left {
            Value::Text(left) => serde_json::from_str(&left).unwrap_or_default(),
            _ => Self::default(),
        }))
    }

    /// The user has been told.
    pub(crate) fn told(conn: &Connection) -> Result<()> {
        conn.execute("DELETE FROM app_settings WHERE key = ?1", [Self::KEY])?;
        Ok(())
    }

    /// Take in what an earlier start over kept that the user was never told
    /// of: the launch after it ended before the app could say so, and this
    /// start over read the store it made. What that one could not keep is
    /// still not there, and nothing else says so now. The messages it filed
    /// are among those filed now, so a count that may hold the same message
    /// twice takes the higher of the two, and none says more than there is.
    fn and_untold(&mut self, earlier: &Self) {
        self.accounts_lost = self.accounts_lost.max(earlier.accounts_lost);
        self.recovered = self.recovered.max(earlier.recovered).min(self.messages);
        // What it filed as unsent is mail like any other in the store it
        // made, and what it could not send, or turned off, is not there.
        self.unsent = (self.unsent + earlier.unsent).min(self.messages);
        self.unsent_gone += earlier.unsent_gone;
        self.scheduled += earlier.scheduled;
        self.unreadable = self.unreadable.max(earlier.unreadable);
        self.settings_reset |= earlier.settings_reset;
        self.rules_off += earlier.rules_off;
        self.sync_off |= earlier.sync_off;
        self.agents_off |= earlier.agents_off;
    }
}

/// How starting the mail store over ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailStartOver {
    Done(MailKept),
    /// Something else has the store open. Nothing was changed.
    InUse,
    /// The device has no room for the new file. Nothing was changed.
    NoRoom,
}

/// Ask for the mail store to start over as the app opens next: a core has
/// it open, and a start over runs before one does. The app then calls
/// [`mail`] at its next launch, where [`asked`] says so.
pub fn ask(paths: &Paths) -> Result<()> {
    Ok(crate::db::start_over::ask(&paths.db_file())?)
}

/// Whether the mail store was asked to start over, and has not begun to.
pub fn asked(paths: &Paths) -> bool {
    crate::db::start_over::asked(&paths.db_file())
}

/// Start the mail store over, before a core has it open. It blocks until
/// that ends, and `progress` says how far it has got meanwhile.
/// `recovered_folder` names the folder for the mail kept on this device
/// whose own folder is gone or not known, in the user's language.
pub fn mail(paths: &Paths, recovered_folder: &str, progress: &Progress) -> Result<MailStartOver> {
    let mut plan = MailPlan {
        paths,
        recovered_folder: crate::mail_import::folder_name(recovered_folder),
        kept: MailKept::default(),
        waited_kept: 0,
        unread_files: Vec::new(),
        earlier: Earlier::default(),
        filed: HashSet::new(),
    };
    Ok(match start_over(&paths.db_file(), &mut plan, progress)? {
        StartOver::Done(taken) => {
            let mut kept = plan.kept;
            kept.damaged_file = taken.damaged_file;
            MailStartOver::Done(kept)
        }
        StartOver::InUse => MailStartOver::InUse,
        StartOver::NoRoom => MailStartOver::NoRoom,
    })
}

struct MailPlan<'a> {
    paths: &'a Paths,
    recovered_folder: String,
    kept: MailKept,
    /// How many of the messages filed again a send still waited for.
    waited_kept: u64,
    /// The files of mail kept only on this device that did not read, each
    /// by the account whose folder it is in and its name there
    /// ([`Aftermath::unread_files`]).
    unread_files: Vec<(i64, String)>,
    /// What an earlier start over left to do that no launch has done.
    earlier: Earlier,
    /// The files whose messages are filed again, named as those are.
    filed: HashSet<(i64, String)>,
}

impl Plan for MailPlan<'_> {
    fn kind(&self) -> StoreKind {
        StoreKind::Mail
    }

    fn latest(&self) -> i64 {
        migrations::LATEST_VERSION
    }

    fn migrate_to(&self, conn: &mut Connection, version: i64) -> Result<()> {
        migrations::run_to(conn, version)
    }

    fn carries(&self, table: &str) -> bool {
        CARRIED.contains(&table)
    }

    fn asides(&self) -> Vec<Aside> {
        asides()
    }

    fn settle(&mut self, conn: &mut Connection, taken: &Taken, so_far: &dyn Fn(f32)) -> Result<()> {
        let now = now_ms();
        self.kept.folder = self.recovered_folder.clone();
        // It is off in a new store. Where the rows that say whether it was
        // on did not all read, nothing says it was not.
        self.kept.sync_off = !read_whole(taken, SYNC_WAS)
            || conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM aside.{SYNC_WAS})"),
                [],
                |row| row.get(0),
            )?;
        let tx = conn.transaction()?;
        self.earlier = Earlier::read(&tx, taken)?;
        self.kept.settings_reset = settings_that_load(&tx, taken)?;
        let refused = accounts_that_load(&tx)?;
        let every_account_read = refused.is_empty()
            && taken
                .tables
                .get("accounts")
                .is_some_and(|took| took.is_whole());
        let folders_refused = rows_that_load(&tx, "folders", |conn, id| {
            repo::folders::get(conn, id).map(drop)
        })?;
        let labels_refused = rows_that_load(&tx, "labels", |conn, id| {
            repo::labels::get(conn, id).map(drop)
        })?;
        let removing = accounts_being_removed(&tx)?;
        let lost = lost_accounts(&tx, self.paths, taken, &refused, &removing)?;
        // The accounts whose sign-ins and folders the launch after removes:
        // those, and the ones an earlier start over lost that no launch has
        // seen to. Where nothing says what that one left, every number that
        // something still names an account by may be such an account's.
        let mut gone = lost.clone();
        gone.extend(&self.earlier.left.lost_accounts);
        if self.earlier.unknown {
            gone.extend(still_named(&tx, self.paths, taken, &refused)?);
        }
        let gone = without_an_account(&tx, gone, &removing)?;
        let accounts_not_seen = !every_account_read || self.earlier.unknown;
        forget_accounts(&tx, &gone)?;
        if accounts_not_seen {
            room_for_accounts_not_seen(&tx, &gone, &removing)?;
        }
        as_never_read(&tx)?;
        // While every folder and label there is one that came through: a
        // row made from here on may get the number of one that is gone.
        self.kept.rules_off = rules_that_hold(&tx, taken, now)?;
        let named = settings_that_name_rows(
            &tx,
            &Gone {
                accounts: &lost,
                accounts_not_seen: !every_account_read,
                removing: &removing,
                folders: !taken.whole("folders") || folders_refused > 0 || !lost.is_empty(),
                labels: !taken.whole("labels") || labels_refused > 0,
            },
        )?;
        self.kept.agents_off = named.agents_off;
        self.kept.rules_off += named.rules_off;
        let folders = folders_there(&tx)?;
        device_folders(&tx)?;
        contacts(&tx, taken, now)?;
        crate::open_messages::without_other_mail(&tx)?;
        tx.commit()?;

        let waiting = Waiting::read(conn, taken)?;
        self.file_again(conn, taken, &waiting, &folders, &removing, so_far)?;

        let tx = conn.transaction()?;
        pop3_ledger(&tx, taken)?;
        shown_before(&tx)?;
        cancels_asked(&tx, &waiting, &removing, now)?;
        // The files that did not read then and still wait for the names
        // they are kept under, unless they read now.
        let mut unread_files = std::mem::take(&mut self.unread_files);
        for file in &self.earlier.left.unread_files {
            if !self.filed.contains(file) && !unread_files.contains(file) {
                unread_files.push(file.clone());
            }
        }
        Aftermath {
            mail_files: true,
            unread_files,
            attachment_files: true,
            lost_accounts: gone.iter().copied().collect(),
            mail_links: true,
            device_events: true,
            calendar_accounts: accounts_not_seen || self.earlier.left.calendar_accounts,
            files_accounts: accounts_not_seen || self.earlier.left.files_accounts,
        }
        .leave(&tx)?;
        // Those whose mail is read again: the launch after takes away an
        // account whose sign-in never finished, and one that is being
        // removed.
        self.kept.accounts = tx.query_row(
            "SELECT count(*) FROM accounts
             WHERE mail_protocol <> 'local' AND sync_state <> ?1
               AND id NOT IN (SELECT account_id FROM cross_store_operations
                              WHERE kind = 'remove_account')",
            [repo::accounts::CREDENTIAL_SETUP_STATE],
            |row| row.get(0),
        )?;
        // An account whose row did not read may be one nothing else names.
        // Where nothing says what an earlier start over left, nothing says
        // that the user was told of the accounts it lost either, so those
        // are told of with this one's.
        let lost = match self.earlier.unknown {
            true => gone.len(),
            false => lost.len(),
        };
        self.kept.accounts_lost = (lost as u32).max(u32::from(!every_account_read));
        what_a_launch_reads(&tx)?;
        if let Some(untold) = MailKept::left(&tx)? {
            // A file it could not read that was read and filed now is no
            // file to tell of any more.
            let read_since = self.earlier.left.unread_files.iter();
            let read_since = read_since.filter(|file| self.filed.contains(*file)).count();
            let untold = MailKept {
                unreadable: untold.unreadable.saturating_sub(read_since as u64),
                ..untold
            };
            self.kept.and_untold(&untold);
        }
        self.kept.leave(&tx)?;
        tx.commit()?;
        so_far(1.0);
        Ok(())
    }

    fn before_swap(&mut self, _taken: &Taken) -> Result<()> {
        forget_caches(self.paths);
        Ok(())
    }
}

/// Settings that do not read are the app's own again: a launch reads them
/// before anything else, and stops where they do not read. Returns whether
/// they are: put back here, or gone with a row that did not come through.
fn settings_that_load(conn: &Connection, taken: &Taken) -> Result<bool> {
    if repo::settings::get(conn).is_err() {
        conn.execute("DELETE FROM app_settings WHERE key = 'settings'", [])?;
        return Ok(true);
    }
    let every_row_read = taken
        .tables
        .get("app_settings")
        .is_some_and(|took| took.is_whole());
    let there: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM app_settings WHERE key = 'settings')",
        [],
        |row| row.get(0),
    )?;
    Ok(!every_row_read && !there)
}

/// Remove the accounts whose rows the app does not read, the way it removes
/// an account, and return their numbers. An account's row came whole or not
/// at all, and SQLite does not hold a value to the kind its column names.
fn accounts_that_load(conn: &Connection) -> Result<BTreeSet<i64>> {
    let accounts: Vec<(i64, bool)> = conn
        .prepare("SELECT id, mail_protocol = 'local' FROM accounts ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut refused = BTreeSet::new();
    for (id, local) in accounts {
        // The mail kept on this device has no sign-in to read.
        let reads = (1..=HIGHEST_ACCOUNT).contains(&id)
            && (local
                || (matches!(repo::accounts::get_config(conn, id), Ok(Some(_)))
                    && matches!(repo::accounts::get(conn, id), Ok(Some(_)))
                    && repo::sender_identities::list(conn, id).is_ok()));
        if !reads {
            repo::accounts::delete(conn, id)?;
            refused.insert(id);
        }
    }
    Ok(refused)
}

/// The accounts whose removal was begun and has not come to its end, which
/// the launch after sees to. A removal of a number no account can have is
/// none.
fn accounts_being_removed(conn: &Connection) -> Result<BTreeSet<i64>> {
    conn.execute(
        "DELETE FROM cross_store_operations WHERE account_id NOT BETWEEN 1 AND ?1",
        [HIGHEST_ACCOUNT],
    )?;
    Ok(conn
        .prepare("SELECT account_id FROM cross_store_operations WHERE kind = 'remove_account'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Remove the rows of `table` that the app's own reading of them refuses,
/// and return how many.
fn rows_that_load(
    conn: &Connection,
    table: &str,
    load: impl Fn(&Connection, i64) -> Result<()>,
) -> Result<usize> {
    let rows: Vec<i64> = conn
        .prepare(&format!("SELECT id FROM {table} ORDER BY id"))?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut refused = 0;
    for id in rows {
        if load(conn, id).is_err() {
            refused += conn.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])?;
        }
    }
    Ok(refused)
}

/// The numbers under `root` that name a folder each: an account's.
fn numbered(root: &Path) -> Result<BTreeSet<i64>> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error.into()),
    };
    let mut numbers = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Some(number) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
        {
            numbers.insert(number);
        }
    }
    Ok(numbers)
}

/// The folders outside the store that are named by an account's number.
fn account_folders(paths: &Paths, account_id: i64) -> [PathBuf; 4] {
    [
        paths.mail_dir(account_id),
        paths.attachments_dir(account_id),
        paths.files_cache_dir(account_id),
        paths.files_staging_dir(account_id),
    ]
}

/// The numbers of the accounts that are gone: every number something still
/// names an account by, in the store or beside it, that no account has.
/// None where every account read. An account that is being removed is not
/// one of them: the launch after ends that as it was begun.
fn lost_accounts(
    conn: &Connection,
    paths: &Paths,
    taken: &Taken,
    refused: &BTreeSet<i64>,
    removing: &BTreeSet<i64>,
) -> Result<BTreeSet<i64>> {
    let all_read = taken
        .tables
        .get("accounts")
        .is_some_and(|took| took.is_whole());
    if all_read && refused.is_empty() {
        return Ok(BTreeSet::new());
    }
    without_an_account(conn, still_named(conn, paths, taken, refused)?, removing)
}

/// Every number something still names an account by: the rows that did not
/// load (`refused`), what the store's other rows and what was read aside
/// say, and the folders beside the store.
fn still_named(
    conn: &Connection,
    paths: &Paths,
    taken: &Taken,
    refused: &BTreeSet<i64>,
) -> Result<BTreeSet<i64>> {
    let mut named = refused.clone();
    if let Some(missing) = taken.missing.get("accounts") {
        named.extend(missing);
    }
    for table in [KEPT_HERE, POP3_LEDGER, POP3_WAS, WAITING] {
        let mut accounts =
            conn.prepare(&format!("SELECT DISTINCT account_id FROM aside.{table}"))?;
        for account in accounts.query_map([], |row| row.get::<_, Value>(0))? {
            if let Value::Integer(account) = account? {
                named.insert(account);
            }
        }
    }
    for folder in account_folders(paths, 0) {
        if let Some(root) = folder.parent() {
            named.extend(numbered(root)?);
        }
    }
    Ok(named)
}

/// Those of `named` that can be an account's number, that no account has,
/// and that are not the number of an account that is being removed.
fn without_an_account(
    conn: &Connection,
    named: BTreeSet<i64>,
    removing: &BTreeSet<i64>,
) -> Result<BTreeSet<i64>> {
    let there: BTreeSet<i64> = conn
        .prepare("SELECT id FROM accounts")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(named
        .into_iter()
        .filter(|account| {
            (1..=HIGHEST_ACCOUNT).contains(account)
                && !there.contains(account)
                && !removing.contains(account)
        })
        .collect())
}

/// Take the accounts that are gone out of what the store still says of
/// them, and see that no account takes one of their numbers: what they left
/// outside the store is still named by those ([`Aftermath`]).
fn forget_accounts(conn: &Connection, lost: &BTreeSet<i64>) -> Result<()> {
    let Some(highest) = lost.last() else {
        return Ok(());
    };
    repo::accounts::numbers_taken_up_to(conn, *highest)?;
    let mut settings = repo::settings::get(conn)?;
    for account_id in lost {
        conn.execute(
            "DELETE FROM app_settings WHERE key = ?1",
            [format!("files:{account_id}")],
        )?;
        crate::forget_account_in_settings(&mut settings, *account_id);
    }
    repo::settings::set(conn, &settings)
}

/// How far above the highest account number known here the number of an
/// account that nothing here names may be.
const ACCOUNTS_NOT_SEEN: i64 = 1000;

/// Where not every account read, see that no account takes the number of one
/// that nothing here names, the account for the mail kept on this device
/// among them. The calendars and the storage connections may still name
/// such an account, and what they name is known to the launch after alone
/// ([`Aftermath::calendar_accounts`], [`Aftermath::files_accounts`]).
/// Accounts are numbered one after another, so none is far above the
/// highest that is known.
fn room_for_accounts_not_seen(
    conn: &Connection,
    lost: &BTreeSet<i64>,
    removing: &BTreeSet<i64>,
) -> Result<()> {
    let there: i64 = conn.query_row("SELECT COALESCE(MAX(id), 0) FROM accounts", [], |row| {
        row.get(0)
    })?;
    let highest = [lost.last(), removing.last()]
        .into_iter()
        .flatten()
        .fold(there, |highest, number| highest.max(*number));
    repo::accounts::numbers_taken_up_to(conn, highest + ACCOUNTS_NOT_SEEN)
}

/// What is gone of what the settings name by number.
struct Gone<'a> {
    /// The accounts that are gone, as far as anything names them.
    accounts: &'a BTreeSet<i64>,
    /// Not every account read, so an account that nothing names may be
    /// gone as well.
    accounts_not_seen: bool,
    /// The accounts whose removal the launch after ends.
    removing: &'a BTreeSet<i64>,
    /// Whether folders are gone at all. A number that names none otherwise
    /// is that of a folder deleted long ago, and the same holds for labels.
    folders: bool,
    labels: bool,
}

/// What [`settings_that_name_rows`] turned off.
struct TurnedOff {
    /// AI agents had access and have none now.
    agents_off: bool,
    /// How many of the rules that AI carries out were on and are off.
    rules_off: u32,
}

/// See to the settings that name folders and labels by number, while every
/// number there is still the row's that came through, and return what was
/// turned off for it.
///
/// Agents see what is not hidden from them, and what is hidden is named by
/// its number. An account or a folder that is gone gets another number as
/// it comes back, added again or read from its server again, and would not
/// be hidden then. So where one that was hidden is gone, agents have no
/// access until the user gives it again, in the settings where what they
/// see is chosen. Where not every account read, a hidden account without a
/// row is gone although nothing else names it.
///
/// A rule that AI carries out names the label it adds, removes or shows
/// mail in by its number, which a later label may get. One that names a
/// label that is gone is off, and names none from then on.
fn settings_that_name_rows(conn: &Connection, gone: &Gone) -> Result<TurnedOff> {
    let numbers = |table: &str| -> Result<HashSet<i64>> {
        Ok(conn
            .prepare(&format!("SELECT id FROM {table}"))?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let (accounts, folders, labels) = (
        numbers("accounts")?,
        numbers("folders")?,
        numbers("labels")?,
    );
    let account_is_gone = |account: &i64| {
        gone.accounts.contains(account)
            || (gone.accounts_not_seen
                && !accounts.contains(account)
                && !gone.removing.contains(account))
    };
    let mut settings = repo::settings::get(conn)?;
    let access = &mut settings.agent_access;
    let hidden_is_gone = access.hidden_accounts.iter().any(account_is_gone)
        || (gone.folders
            && access
                .hidden_folders
                .iter()
                .any(|folder| !folders.contains(folder)));
    let agents_off = access.enabled && hidden_is_gone;
    access.enabled &= !hidden_is_gone;
    // No row made from here on is hidden, or shown, for having the number
    // of one that is gone.
    access
        .hidden_accounts
        .retain(|account| !account_is_gone(account));
    access
        .hidden_folders
        .retain(|folder| folders.contains(folder));
    access
        .shown_folders
        .retain(|folder| folders.contains(folder));
    settings
        .notification_tabs
        .retain(|tab| match tab.strip_prefix("label:") {
            Some(label) => label
                .parse()
                .is_ok_and(|label: i64| labels.contains(&label)),
            None => true,
        });
    let mut rules_off = 0;
    for rule in settings
        .ai_automation_rules
        .iter_mut()
        .filter(|_| gone.labels)
    {
        let mut names_what_is_gone = false;
        for action in &mut rule.actions {
            // The label an action names, and how it names none.
            let (label, none) = match action.kind.as_str() {
                "add_label" | "remove_label" => (Some(action.value.as_str()), "0"),
                "route_to" => (action.value.strip_prefix("label:"), "label:0"),
                _ => (None, ""),
            };
            if label.is_some_and(|label| {
                !label
                    .parse()
                    .is_ok_and(|label: i64| labels.contains(&label))
            }) {
                action.value = none.to_owned();
                names_what_is_gone = true;
            }
        }
        if names_what_is_gone {
            rules_off += u32::from(rule.enabled);
            rule.enabled = false;
        }
    }
    repo::settings::set(conn, &settings)?;
    Ok(TurnedOff {
        agents_off,
        rules_off,
    })
}

/// Every account and every folder as one whose mail was never read from its
/// server: all of it is read again, and taken for mail that was there, not
/// for mail that just came.
fn as_never_read(conn: &Connection) -> Result<()> {
    // An account whose sign-in never finished stays that.
    conn.execute(
        "UPDATE accounts
         SET sync_state = 'idle', sync_error = NULL, sync_retry_at = NULL, caught_up_at = NULL
         WHERE sync_state <> ?1",
        [repo::accounts::CREDENTIAL_SETUP_STATE],
    )?;
    conn.execute(
        "UPDATE folders
         SET uidvalidity = NULL, uidnext = NULL, highestmodseq = NULL, last_seen_uid = 0,
             backfill_cursor = NULL, backfill_done = 0, missing_on_server = 0,
             server_messages = NULL, server_unseen = NULL, server_only_unseen = NULL,
             sync_refused = NULL, ews_item_state = NULL, ews_listing = 0,
             ews_history_from = NULL",
        [],
    )?;
    Ok(())
}

/// The folders of the store, each with its account and whether it is the
/// one for drafts.
fn folders_there(conn: &Connection) -> Result<HashMap<i64, (i64, bool)>> {
    Ok(conn
        .prepare("SELECT id, account_id, role IS NOT NULL AND role = ?1 FROM folders")?
        .query_map([roles::DRAFTS], |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// The accounts that keep their mail on this device, each with whether it
/// is a POP3 account.
fn device_accounts(conn: &Connection) -> Result<Vec<(i64, bool)>> {
    Ok(conn
        .prepare(
            "SELECT id, mail_protocol = 'pop3' FROM accounts
             WHERE mail_protocol IN ('pop3', 'local') ORDER BY id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The folders such an account cannot be without, where their rows are
/// gone.
fn device_folders(conn: &Connection) -> Result<()> {
    for (account_id, pop3) in device_accounts(conn)? {
        match pop3 {
            true => repo::pop3::restore_account_state(conn, account_id)?,
            false => repo::local::restore_folders(conn, account_id)?,
        }
    }
    Ok(())
}

/// Turn off the rules that name a folder or a label that is gone, and
/// return how many. Such a rule names none from then on: the number is one
/// a later folder or label may get. Where the rules are not all as they
/// were, the app no longer says which rules on a server are its own: it asks
/// before it changes any there again, and removes none because a rule is
/// gone here.
fn rules_that_hold(conn: &Connection, taken: &Taken, now: i64) -> Result<u32> {
    let mut off = 0;
    for mut rule in repo::rules::list(conn)? {
        let mut names_what_is_gone = false;
        for action in &mut rule.actions {
            match action {
                RuleAction::Move { folder } | RuleAction::Copy { folder } => {
                    if repo::folders::get(conn, *folder)?.is_none() {
                        *folder = 0;
                        names_what_is_gone = true;
                    }
                }
                RuleAction::Label { label } => {
                    if repo::labels::get(conn, *label)?.is_none() {
                        *label = 0;
                        names_what_is_gone = true;
                    }
                }
                RuleAction::ShowIn { tab } => {
                    if let Some(label) = tab.strip_prefix("label:")
                        && !label.parse::<i64>().is_ok_and(|label| {
                            matches!(repo::labels::get(conn, label), Ok(Some(_)))
                        })
                    {
                        *tab = "label:0".to_owned();
                        names_what_is_gone = true;
                    }
                }
                RuleAction::MarkRead
                | RuleAction::Star
                | RuleAction::Archive
                | RuleAction::Trash
                | RuleAction::Junk => {}
            }
        }
        if names_what_is_gone {
            let was_on = rule.enabled;
            rule.enabled = false;
            repo::rules::save(conn, &rule, now)?;
            off += u32::from(was_on);
        } else if rule.enabled && crate::rules::check(conn, &rule).is_err() {
            repo::rules::set_enabled(conn, rule.id, false, now)?;
            off += 1;
        }
    }
    let as_they_were = off == 0
        && [
            "accounts",
            "folders",
            "labels",
            "mail_rules",
            "server_rules",
            "server_rule_mirrors",
        ]
        .into_iter()
        .all(|table| taken.whole(table));
    if !as_they_were {
        conn.execute("DELETE FROM server_rules", [])?;
        conn.execute("DELETE FROM server_rule_mirrors", [])?;
    }
    Ok(off)
}

/// What the tables of contacts need where they are not all as they were.
fn contacts(conn: &Connection, taken: &Taken, now: i64) -> Result<()> {
    // Mail that is read again is not counted again for the addresses the
    // app suggests, unless the counts are what did not read.
    let counted = ["contacts", "contact_accounts", "contact_learning_state"]
        .into_iter()
        .all(|table| taken.whole(table));
    repo::contacts::advance_learning_boundaries(conn, counted, true, now)?;
    if !counted {
        conn.execute("UPDATE contact_learning_state SET outgoing_since = 0", [])?;
    }

    if !taken.whole("contact_entries") || !taken.whole("contact_values") {
        // What an editor shows of a contact is in rows made from its card,
        // and saving puts what it showed in the card's place. Making them
        // again is no change to the contact, so its revision stays: a
        // server is not sent what it has.
        conn.execute_batch(
            "CREATE TEMP TABLE revisions_before AS SELECT id, revision FROM contact_entries;",
        )?;
        repo::contact_entries::read_again(conn)?;
        conn.execute_batch(
            "UPDATE contact_entries
             SET revision = (SELECT was.revision FROM temp.revisions_before AS was
                             WHERE was.id = contact_entries.id)
             WHERE id IN (SELECT id FROM temp.revisions_before);
             DROP TABLE temp.revisions_before;",
        )?;
    }

    let books_as_they_were = [
        "accounts",
        "contact_entries",
        "carddav_addressbooks",
        "carddav_config",
        "carddav_objects",
        "jmap_contact_accounts",
        "jmap_address_books",
        "jmap_cards",
        "jmap_card_books",
    ]
    .into_iter()
    .all(|table| taken.whole(table));
    if books_as_they_were {
        return Ok(());
    }
    // Each address book is read whole again: a contact that is gone here
    // comes back from its server.
    conn.execute(
        "UPDATE carddav_addressbooks SET ctag = NULL, sync_token = NULL",
        [],
    )?;
    conn.execute(
        "UPDATE carddav_config SET graph_folder_delta = NULL WHERE kind='microsoft'",
        [],
    )?;
    conn.execute(
        "UPDATE jmap_contact_accounts SET book_state = NULL, card_state = NULL",
        [],
    )?;
    // A contact whose tie to its server's card is gone would be there twice
    // once the card is read again. The app ties a contact kept from an
    // account to the account's card of the same UID, so where one account
    // alone has address books, the contacts that show no card are noted as
    // kept from it. Without a revision of then, a card that differs waits
    // beside the contact for the user to choose. Those of a shared mailbox
    // are someone else's, whose cards bring them back.
    let with_books: Vec<String> = conn
        .prepare(&format!(
            "SELECT a.email FROM accounts a
             WHERE a.email IS NOT NULL AND NOT {}
               AND (a.id IN (SELECT account_id FROM carddav_config)
                    OR a.id IN (SELECT account_id FROM jmap_contact_accounts))",
            repo::accounts::IS_SHARED
        ))?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if let [email] = with_books.as_slice() {
        conn.execute(
            "UPDATE contact_entries SET detached_from = ?1
             WHERE uid IS NOT NULL AND detached_from IS NULL
               AND NOT EXISTS (SELECT 1 FROM carddav_objects AS object
                               WHERE object.entry_id = contact_entries.id)
               AND NOT EXISTS (SELECT 1 FROM jmap_cards AS card
                               WHERE card.entry_id = contact_entries.id)",
            [email],
        )?;
    }
    Ok(())
}

/// How the names of the files of mail that is on its way out end: the
/// message as it was sent, which is the only copy of mail sent from an
/// account that keeps its mail on this device. The number before it is the
/// message's row.
const OUTGOING_SUFFIX: &str = ".outgoing.eml";

/// How many messages are filed in one transaction.
const FILED_AT_ONCE: usize = 64;

/// A file of mail kept only on this device, and where its message goes.
struct Kept {
    file: PathBuf,
    /// The account whose folder the file is in.
    folder_account: i64,
    /// The message's row in the damaged store, where that read.
    was: Option<i64>,
    account_id: i64,
    /// `None` for the account's folder for recovered mail.
    folder_id: Option<i64>,
    /// The name its file has in the account's folder.
    name: String,
    /// Whose addresses say that a message is one the user sent: the
    /// account's own for mail it downloaded, as when that was stored, and
    /// every account's for the rest.
    own_of_all: bool,
    read: bool,
    starred: bool,
    received_ms: Option<i64>,
    unsent: bool,
    /// Whether a send that was still to be done names it.
    waited: bool,
    /// Whether the file is where the message's row will say.
    in_place: bool,
}

/// The sends, and the filings of sent mail on its server, that were not
/// done ([`WAITING`]) and are this device's to do. A send its mail server
/// holds is the server's: it goes out at its time whatever this device
/// knows, and shows as scheduled again once the account's mail is read
/// again (`repo::actions::mirror_held`). One its server took went out
/// (`repo::actions::SEND_TAKEN`), and only its filing was left.
struct Waiting {
    /// Nothing says which those were: their rows did not all read, or one
    /// of them is not as the app wrote it.
    unknown: bool,
    /// Each send by its account and the row of its message, with whether it
    /// still waited: one that was cancelled did not.
    sends: HashMap<(i64, i64), bool>,
    /// Each filing, the same way.
    filings: HashSet<(i64, i64)>,
    /// The sends that waited for a later time.
    scheduled: HashSet<(i64, i64)>,
    /// The sends a server holds that the user asked to cancel, which the
    /// server had not heard of ([`cancels_asked`]).
    cancels: Vec<Cancel>,
}

/// A cancel of a send its mail server holds, by what the server calls the
/// send and its message.
struct Cancel {
    account_id: i64,
    submission_id: String,
    email_id: String,
    send_at: i64,
}

impl Waiting {
    fn read(conn: &Connection, taken: &Taken) -> Result<Self> {
        let mut waiting = Self {
            unknown: !read_whole(taken, WAITING),
            sends: HashMap::new(),
            filings: HashSet::new(),
            scheduled: HashSet::new(),
            cancels: Vec::new(),
        };
        let mut statement = conn.prepare(&format!(
            "SELECT account_id, kind, message_id, state,
                    COALESCE(json_extract(said, '$.jmapHeld.submissionId') IS NOT NULL, 0),
                    COALESCE(json_extract(said, '$.scheduled') IS 1, 0),
                    COALESCE(json_extract(said, '$.jmapSubmissionAccepted') IS 1, 0),
                    COALESCE(json_extract(said, '$.unsend') IS 1, 0),
                    json_extract(said, '$.jmapHeld.submissionId'),
                    json_extract(said, '$.jmapHeld.emailId'),
                    json_extract(said, '$.sendAt')
             FROM (SELECT *, CASE WHEN typeof(payload) = 'text' AND json_valid(payload)
                                  THEN payload END AS said
                   FROM aside.{WAITING})"
        ))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            // A row that is not as the app wrote it may be a send that
            // waited, and does not say which: a store hands out a value
            // whose kind a damaged page changed as if it were whole.
            let (Ok(Value::Integer(account)), Ok(Value::Text(kind)), Ok(Value::Text(state))) = (
                row.get::<_, Value>(0),
                row.get::<_, Value>(1),
                row.get::<_, Value>(3),
            ) else {
                waiting.unknown = true;
                continue;
            };
            let (held, scheduled, taken, unsend): (bool, bool, bool, bool) =
                (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?);
            if kind == "send" && held {
                // The server's to send, unless the user asked this device
                // to cancel it and the server has yet to hear so.
                if unsend
                    && matches!(state.as_str(), "pending" | "inflight")
                    && let (Value::Text(submission_id), Value::Text(email_id)) =
                        (row.get::<_, Value>(8)?, row.get::<_, Value>(9)?)
                {
                    waiting.cancels.push(Cancel {
                        account_id: account,
                        submission_id,
                        email_id,
                        send_at: row.get::<_, i64>(10).unwrap_or_default(),
                    });
                }
                continue;
            }
            let message = match row.get::<_, Value>(2) {
                Ok(Value::Integer(message)) => message,
                // The message it named is gone.
                Ok(Value::Null) => continue,
                _ => {
                    waiting.unknown = true;
                    continue;
                }
            };
            match kind.as_str() {
                // It went out, and what was left only filed it.
                "send" if taken => {
                    waiting.filings.insert((account, message));
                }
                "send" => {
                    *waiting.sends.entry((account, message)).or_default() |= state != "cancelled";
                    if scheduled && matches!(state.as_str(), "pending" | "inflight") {
                        waiting.scheduled.insert((account, message));
                    }
                }
                _ => {
                    waiting.filings.insert((account, message));
                }
            }
        }
        Ok(waiting)
    }

    /// Whether a send or a filing that was not done names the message, and
    /// if one does, whether the message still waited to be sent.
    fn of(&self, account_id: i64, message: i64) -> Option<bool> {
        match self.sends.get(&(account_id, message)) {
            Some(waited) => Some(*waited),
            None => self
                .filings
                .contains(&(account_id, message))
                .then_some(false),
        }
    }
}

/// A row of [`KEPT_HERE`].
struct Row {
    id: i64,
    account_id: i64,
    folder_id: Option<i64>,
    read: bool,
    starred: bool,
    draft: bool,
    received_ms: Option<i64>,
}

fn is_original(name: &str) -> bool {
    crate::DURABLE_ORIGINAL_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

impl MailPlan<'_> {
    /// File the mail kept only on this device again, from its files: each
    /// message where its row in the damaged store had it, with its read and
    /// starred states and its labels, and in the folder for recovered mail
    /// where the row or its folder is gone. `waiting` is what still had to
    /// be done with mail as it went out, and `folders` are the folders that
    /// came through, by their numbers. Nothing of an account that is being
    /// removed (`removing`) is filed.
    fn file_again(
        &mut self,
        conn: &mut Connection,
        taken: &Taken,
        waiting: &Waiting,
        folders: &HashMap<i64, (i64, bool)>,
        removing: &BTreeSet<i64>,
        so_far: &dyn Fn(f32),
    ) -> Result<()> {
        conn.execute_batch(&format!(
            "CREATE TEMP TABLE filed_again (was INTEGER PRIMARY KEY, now INTEGER NOT NULL);
             CREATE INDEX aside.kept_labels_of ON {KEPT_LABELS} (message_id);"
        ))?;
        let mut rows: HashMap<String, Row> = HashMap::new();
        {
            let mut statement = conn.prepare(&format!(
                "SELECT id, account_id, folder_id, raw_path, is_read, is_starred, is_draft,
                        internal_date
                 FROM aside.{KEPT_HERE}"
            ))?;
            let mut read = statement.query([])?;
            while let Some(row) = read.next()? {
                // A row of another kind than the app writes says nothing.
                let (Ok(id), Ok(account_id), Ok(path)) = (
                    row.get::<_, i64>(0),
                    row.get::<_, i64>(1),
                    row.get::<_, String>(3),
                ) else {
                    continue;
                };
                let Some(name) = Path::new(&path).file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                rows.insert(
                    name.to_owned(),
                    Row {
                        id,
                        account_id,
                        folder_id: row.get(2).unwrap_or(None),
                        read: row.get(4).unwrap_or(true),
                        starred: row.get(5).unwrap_or(false),
                        draft: row.get(6).unwrap_or(false),
                        received_ms: row.get(7).unwrap_or(None),
                    },
                );
            }
        }
        let device: HashMap<i64, bool> = device_accounts(conn)?.into_iter().collect();
        let there: BTreeSet<i64> = conn
            .prepare("SELECT id FROM accounts")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        // The accounts that something says were POP3 accounts.
        let mut pop3: BTreeSet<i64> = BTreeSet::new();
        for table in [POP3_LEDGER, POP3_WAS] {
            let mut statement =
                conn.prepare(&format!("SELECT DISTINCT account_id FROM aside.{table}"))?;
            for account in statement.query_map([], |row| row.get::<_, Value>(0))? {
                if let Value::Integer(account) = account? {
                    pop3.insert(account);
                }
            }
        }
        // Whether what says so read whole: an account that is gone and is
        // not among them was none then.
        let pop3_known = read_whole(taken, POP3_WAS);

        // Every file that is mail kept on this device, with the account
        // whose folder it is in.
        let mut files: Vec<(i64, String, PathBuf)> = Vec::new();
        // The folders an account downloaded mail into.
        let mut downloaded_into: BTreeSet<i64> = BTreeSet::new();
        let folder_accounts = numbered(&self.paths.mail_root())?;
        for &folder_account in &folder_accounts {
            for entry in std::fs::read_dir(self.paths.mail_dir(folder_account))? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    continue;
                }
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.ends_with(crate::sync::pop3::ORIGINAL_SUFFIX) {
                    downloaded_into.insert(folder_account);
                }
                if is_original(&name) || name.ends_with(OUTGOING_SUFFIX) {
                    files.push((folder_account, name, entry.path()));
                }
            }
        }
        // The name a sent message gets may be a file's already, from a start
        // over before this one. One that did not get to its end left that
        // file without a row. One that did gave it the row, and the file as
        // it went out, which no row names any more, is still there until a
        // launch has removed it. So a file that a row names comes before
        // one that none does, and what was sent before the rest: of two
        // files that hold one message, the one with the row is filed, where
        // the row had it.
        files.sort_by_cached_key(|(account, name, _)| {
            (
                !rows.contains_key(name),
                is_original(name),
                *account,
                name.clone(),
            )
        });

        // Where a start over before this one may have left the files as
        // they went out, each one it kept has a copy as well, under the name
        // made of what it holds, in the folder of the account that one gave
        // the message to. That start over had the rows and the sends that
        // said whose the message was, so its copy is the one to file.
        let filed_before = self.earlier.unknown || self.earlier.left.mail_files;

        let mut kept: Vec<Kept> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut local: Option<i64> = None;
        for (folder_account, name, file) in files {
            let original = is_original(&name);
            let row = rows.get(&name);
            // A row says whose the message is. Without one it is the
            // account's that has the file.
            let owner = row.map_or(folder_account, |row| row.account_id);
            // What the user removed does not come back.
            if removing.contains(&owner) || removing.contains(&folder_account) {
                continue;
            }
            let owner_there = there.contains(&owner);
            // Whether the owner keeps its mail on this device. One that is
            // gone did if it downloaded mail.
            let keeps_here = match device.get(&owner) {
                Some(_) => true,
                None if owner_there => false,
                None => {
                    (owner == folder_account && downloaded_into.contains(&owner))
                        || pop3.contains(&owner)
                }
            };
            // What still had to be done with the message as it went out,
            // which is named by its row's number.
            let waits = match row {
                Some(row) => waiting.of(row.account_id, row.id),
                None => name
                    .strip_suffix(OUTGOING_SUFFIX)
                    .and_then(|number| number.parse().ok())
                    .and_then(|number| waiting.of(folder_account, number)),
            };
            match row {
                Some(_) => {}
                // The only copy of a message, whatever became of its row: a
                // store that reads whole can still be older than its files.
                // What an interrupted download left is the same message
                // again as its server lists it again.
                None if original => {}
                // The message as it went out. Its account's server has its
                // sent mail, unless the account keeps that here, the send
                // or the filing there was still to be done, or nothing says
                // that it was not, or what kind of account it was. Nothing
                // says so either where an earlier start over may have found
                // that for it, and what that one left does not read.
                None if keeps_here
                    || waits.is_some()
                    || waiting.unknown
                    || self.earlier.unknown
                    || (!owner_there && !pop3_known) => {}
                None => continue,
            }
            // What was sent has its row's number in its name, and that
            // number is another message's from now on. Its new name is made
            // of what it holds, so a start over that is run again gives the
            // message the name it gave it before.
            let name = match original {
                true => name,
                false => match read_message(&file) {
                    Ok(raw) => {
                        let name = name_of(&raw);
                        // The copy has its turn, as its account's own, where
                        // it has not had it. It is the first of that name by
                        // its folder's account, as the files are in order.
                        // One that does not hold the same is no copy of this.
                        if filed_before && row.is_none() && !seen.contains(&name) {
                            let copy = folder_accounts
                                .difference(removing)
                                .map(|account| self.paths.mail_dir(*account).join(&name))
                                .find(|copy| {
                                    std::fs::symlink_metadata(copy).is_ok_and(|copy| copy.is_file())
                                });
                            if copy.is_some_and(|copy| {
                                read_message(&copy).is_ok_and(|copy| copy == raw)
                            }) {
                                continue;
                            }
                        }
                        name
                    }
                    Err(error) => {
                        tracing::warn!(%error, "a message kept on this device does not read");
                        self.kept.unreadable += 1;
                        self.unread_files.push((folder_account, name));
                        continue;
                    }
                },
            };
            // A file an earlier start over gave another folder, or another
            // name, is there twice.
            if !seen.insert(name.clone()) {
                continue;
            }
            let waited = waits == Some(true);
            let unsent = waited || row.is_some_and(|row| row.draft);
            // A message goes back where its row had it. Mail that was
            // waiting to be sent, or sat with the drafts, would be a draft
            // there, which it is not: nothing of a draft but this file is
            // left.
            let folder_id = row
                .and_then(|row| row.folder_id)
                .filter(|_| owner_there && !unsent)
                .filter(|folder_id| {
                    folders
                        .get(folder_id)
                        .is_some_and(|(of, drafts)| *of == owner && !drafts)
                });
            // Whether the message is its account's own mail: one that was
            // downloaded or saved there, or one that went out. Its row says
            // that it did. Without a row, the sends do, where they read
            // whole and none names the message, unless a start over before
            // this one may have left the file: the sends of the store that
            // one made say nothing of it. What may not have gone out is no
            // mail of its account. Where the account keeps its sent mail on
            // this device, a copy among its mail says that the message was
            // sent (`device_sync::scheduled`), and no device of the user's
            // would then send a message that was scheduled on all of them.
            //
            // A send that was cancelled is on record for a week
            // (`repo::actions::gc`). After that, nothing tells the file of
            // a draft whose send had begun from mail that went out, and
            // where the draft's row did not read, it is filed as such.
            let its_own = original
                || match row {
                    Some(_) => !unsent,
                    None => {
                        waits.is_none()
                            && !waiting.unknown
                            && !self.earlier.unknown
                            && !self.earlier.left.mail_files
                    }
                };
            // Without its folder, it goes to its account's folder for
            // recovered mail, which only an account that keeps its mail on
            // this device can have. The rest goes to the mail kept on this
            // device, which gets its account with the first such message.
            let account_id = if folder_id.is_some() || (owner_there && keeps_here && its_own) {
                owner
            } else {
                match local {
                    Some(account_id) => account_id,
                    None => {
                        let account_id = repo::local::ensure(conn)?;
                        local = Some(account_id);
                        account_id
                    }
                }
            };
            kept.push(Kept {
                in_place: original && account_id == folder_account,
                file,
                folder_account,
                was: row.map(|row| row.id),
                account_id,
                folder_id,
                own_of_all: !name.ends_with(crate::sync::pop3::ORIGINAL_SUFFIX),
                read: row.is_none_or(|row| row.read),
                starred: row.is_some_and(|row| row.starred),
                received_ms: row.and_then(|row| row.received_ms),
                unsent,
                waited,
                name,
            });
        }
        kept.sort_by(|a, b| {
            (a.account_id, a.own_of_all, a.was, &a.file).cmp(&(
                b.account_id,
                b.own_of_all,
                b.was,
                &b.file,
            ))
        });

        let all = kept.len().max(1) as f32;
        let mut done = 0usize;
        let mut at = 0;
        while at < kept.len() {
            let (account_id, own_of_all) = (kept[at].account_id, kept[at].own_of_all);
            let batch: Vec<&Kept> = kept[at..]
                .iter()
                .take(FILED_AT_ONCE)
                .take_while(|kept| kept.account_id == account_id && kept.own_of_all == own_of_all)
                .collect();
            at += batch.len();
            self.file_batch(conn, account_id, own_of_all, &batch)?;
            done += batch.len();
            so_far(done as f32 / all);
        }
        // The sends that waited and whose message is not one of those: a
        // draft its server has, or one that had no file yet.
        let waited = waiting
            .sends
            .iter()
            .filter(|((account_id, _), waited)| **waited && !removing.contains(account_id))
            .count() as u64;
        self.kept.unsent_gone = waited.saturating_sub(self.waited_kept);
        self.kept.scheduled = waiting
            .scheduled
            .iter()
            .filter(|(account_id, _)| !removing.contains(account_id))
            .count() as u64;
        Ok(())
    }

    /// File some messages of one account in one transaction.
    fn file_batch(
        &mut self,
        conn: &mut Connection,
        account_id: i64,
        own_of_all: bool,
        batch: &[&Kept],
    ) -> Result<()> {
        let tx = conn.transaction()?;
        let local = repo::accounts::protocol(&tx, account_id)? == Some(MailProtocol::Local);
        let mut importer = match own_of_all {
            true => Importer::with_own_addresses(
                &tx,
                account_id,
                repo::sender_identities::own_addresses_of_all(&tx)?,
            )?,
            false => Importer::new(&tx, account_id)?,
        };
        let mut roles_of: HashMap<i64, Option<String>> = HashMap::new();
        let mut recovered: Option<i64> = None;
        let mut threads: BTreeSet<i64> = BTreeSet::new();
        let folder = self.paths.mail_dir(account_id);
        // Whether a file got a name in that folder.
        let mut named = false;
        for kept in batch {
            let raw = match read_message(&kept.file) {
                Ok(raw) => raw,
                Err(error) => {
                    tracing::warn!(%error, "a message kept on this device does not read");
                    self.kept.unreadable += 1;
                    if let Some(name) = kept.file.file_name().and_then(|name| name.to_str()) {
                        self.unread_files
                            .push((kept.folder_account, name.to_owned()));
                    }
                    continue;
                }
            };
            if let Some(name) = kept.file.file_name().and_then(|name| name.to_str()) {
                self.filed.insert((kept.folder_account, name.to_owned()));
            }
            let path = match kept.in_place {
                true => kept.file.clone(),
                false => {
                    let path = folder.join(&kept.name);
                    same_file(&kept.file, &raw, &path)?;
                    named = true;
                    path
                }
            };
            let folder_id = match kept.folder_id {
                Some(folder_id) => folder_id,
                None => match recovered {
                    Some(folder_id) => folder_id,
                    None => {
                        let folder_id = repo::folders::upsert(
                            &tx,
                            account_id,
                            &self.recovered_folder,
                            Some(repo::folders::DEVICE_DELIMITER),
                            None,
                        )?;
                        recovered = Some(folder_id);
                        folder_id
                    }
                },
            };
            let role = match roles_of.get(&folder_id) {
                Some(role) => role.clone(),
                None => {
                    let role = repo::folders::get(&tx, folder_id)?.and_then(|folder| folder.role);
                    roles_of.insert(folder_id, role.clone());
                    role
                }
            };
            let parsed = ingest::parse_or_text(&raw);
            // An imported file may have outlived the row that recorded its
            // stamp. Only a download into this account came from its server.
            if kept.name.ends_with(crate::mail_import::ORIGINAL_SUFFIX)
                || kept.folder_account != account_id
            {
                repo::messages::note_copied_authentication_results(
                    &tx,
                    account_id,
                    parsed.headers.authentication_stamp.as_ref(),
                )?;
            }
            let imported = importer.insert(
                &tx,
                &parsed.headers,
                &Delivery {
                    folder_id,
                    folder_role: role.as_deref(),
                    uid: None,
                    received_ms: kept.received_ms,
                    seen: kept.read,
                    flagged: kept.starred,
                    draft: false,
                    has_attachments: parsed
                        .attachments
                        .iter()
                        .any(crate::mime::ParsedAttachment::is_file),
                    size: i64::try_from(raw.len()).ok(),
                    // Kept mail is answered, or past answering.
                    receipt_handled: true,
                },
            )?;
            ingest::store_body(&tx, imported.message_id, &path.to_string_lossy(), &parsed)?;
            if let Some(was) = kept.was {
                tx.execute(
                    "INSERT OR REPLACE INTO temp.filed_again (was, now) VALUES (?1, ?2)",
                    params![was, imported.message_id],
                )?;
                tx.execute(
                    &format!(
                        "INSERT OR IGNORE INTO message_labels (message_id, label_id)
                         SELECT ?2, label_id FROM aside.{KEPT_LABELS}
                         WHERE message_id = ?1 AND label_id IN (SELECT id FROM labels)"
                    ),
                    params![was, imported.message_id],
                )?;
            }
            threads.insert(imported.thread_id);
            self.kept.messages += 1;
            self.kept.recovered += u64::from(kept.folder_id.is_none());
            self.kept.unsent += u64::from(kept.unsent);
            self.waited_kept += u64::from(kept.waited);
        }
        for thread_id in threads {
            repo::threads::recompute(&tx, thread_id)?;
        }
        // The names are on the disk before the rows that hold them are.
        if cfg!(unix) && named {
            std::fs::File::open(&folder)?.sync_all()?;
        }
        // Mail kept on this device alone reaches no inbox, and so no tab.
        match local {
            true => drop(importer.finish_unrouted()),
            false => drop(importer.finish(&tx)?),
        }
        tx.commit()?;
        Ok(())
    }
}

/// A message's file, whole. One that is empty holds no message.
fn read_message(file: &Path) -> std::io::Result<Vec<u8>> {
    let size = std::fs::metadata(file)?.len();
    if size == 0 || size > crate::MAX_CACHED_MESSAGE_BYTES as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("a message of {size} bytes"),
        ));
    }
    std::fs::read(file)
}

/// The name of a file for a message whose own has to go: what the message
/// holds says it, so the same message gets the same name each time.
fn name_of(raw: &[u8]) -> String {
    use sha2::Digest;
    let said = sha2::Sha256::digest(raw);
    let mut first = [0u8; 16];
    first.copy_from_slice(&said[..16]);
    format!(
        "{:032x}{}",
        u128::from_be_bytes(first),
        crate::mail_import::ORIGINAL_SUFFIX
    )
}

/// Have `to` hold the message `raw`, which `from` holds, without its bytes
/// being there twice where the device can do that. `from` stays: the damaged
/// store names it. A file that has the name already is the message's where
/// it holds the same, from a start over that did not get to its end. A name
/// never has part of a message: one that cannot be another name of `from`
/// is written beside the folder's files and takes the name once all of it
/// is on the disk.
fn same_file(from: &Path, raw: &[u8], to: &Path) -> Result<()> {
    let Some(folder) = to.parent() else {
        return Err(CoreError::Other("a message's file has no folder".into()));
    };
    std::fs::create_dir_all(folder)?;
    match std::fs::hard_link(from, to) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let same = std::fs::metadata(to).is_ok_and(|file| file.len() == raw.len() as u64)
                && std::fs::read(to).is_ok_and(|there| there == raw);
            if same {
                return Ok(());
            }
        }
        // A file system that has one name for a file.
        Err(_) => {}
    }
    Ok(crate::file_io::write_durable_via_blocking(
        &crate::mail_files::scratch_of(folder),
        to,
        raw,
    )?)
}

/// Make the ledgers of the POP3 accounts again from what was read aside of
/// them (see `repo::pop3`).
///
/// A row that says a message was stored and names none means the user
/// deleted it here, and an account may remove such mail from its server. So
/// no row is carried with its message gone: one whose message was filed
/// again names that, and one whose message was not is left out. The server
/// lists such a message again, and the account takes it for the one it has
/// where it was filed after all, by its Message-ID.
fn pop3_ledger(conn: &Connection, taken: &Taken) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT OR IGNORE INTO pop3_uidls
                 (account_id, uidl, state, message_id, size, sent_at, stored_at, missing_since,
                  attempts, retry_at, last_error, retrieved_in)
             SELECT ledger.account_id, ledger.uidl, ledger.state, filed.now, ledger.size,
                    ledger.sent_at, ledger.stored_at, ledger.missing_since, ledger.attempts,
                    ledger.retry_at, ledger.last_error, ledger.retrieved_in
             FROM aside.{POP3_LEDGER} AS ledger
             LEFT JOIN temp.filed_again AS filed ON filed.was = ledger.message_id
             WHERE ledger.account_id IN (SELECT id FROM accounts WHERE mail_protocol = 'pop3')
               AND (ledger.message_id IS NULL
                    OR EXISTS (SELECT 1 FROM messages
                               WHERE messages.id = filed.now
                                 AND messages.account_id = ledger.account_id))"
        ),
        [],
    )?;
    // Mail an account downloads again is mail that was there, as on the
    // account's first day: no rule sorts it a second time. That is every
    // account's whose ledger is not what it was.
    let whole = taken
        .asides
        .get(POP3_LEDGER)
        .is_some_and(|took| took.is_whole());
    conn.execute(
        &format!(
            "UPDATE pop3_sync_state SET first_synced_at = NULL
             WHERE ?1 OR (SELECT count(*) FROM aside.{POP3_LEDGER} AS ledger
                          WHERE ledger.account_id = pop3_sync_state.account_id)
                         <> (SELECT count(*) FROM pop3_uidls
                             WHERE pop3_uidls.account_id = pop3_sync_state.account_id)"
        ),
        [!whole],
    )?;
    Ok(())
}

/// Keep the cancels of sends a mail server holds that the server had not
/// heard of. The user asked for each, and its server sends the message at
/// its time unless it is told not to. A cancel names the send by what its
/// server calls it and no row of this store, so its account runs it as it
/// reads its mail again, the way it runs one asked for just now
/// (`repo::actions::request_unsend`). One of an account that did not come
/// through, or that is being removed (`removing`), is nobody's to run.
fn cancels_asked(
    conn: &Connection,
    waiting: &Waiting,
    removing: &BTreeSet<i64>,
    now: i64,
) -> Result<()> {
    for cancel in &waiting.cancels {
        let holds: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM accounts
                            WHERE id = ?1 AND mail_protocol = 'jmap' AND sync_state <> ?2)",
            params![cancel.account_id, repo::accounts::CREDENTIAL_SETUP_STATE],
            |row| row.get(0),
        )?;
        if holds && !removing.contains(&cancel.account_id) {
            repo::actions::unsend_held_again(
                conn,
                cancel.account_id,
                &cancel.submission_id,
                &cancel.email_id,
                cancel.send_at,
                now,
            )?;
        }
    }
    Ok(())
}

/// A notification that is on screen names its message by a number that is
/// another message's before long, and its buttons act on what they name. The
/// store keeps what it showed under the number it showed it for, without the
/// message, as it keeps a notification whose message was deleted: the app
/// takes such a notification back, and no button of it does anything
/// meanwhile ([`repo::notifications::names_its_message`]). One that was on
/// its way to the screen may have got there.
fn shown_before(conn: &Connection) -> Result<()> {
    // A row of another kind than the app writes says nothing.
    conn.execute(
        &format!(
            "INSERT OR IGNORE INTO notification_outbox
                 (account_id, message_id, notified_message_id, thread_id, state, in_summary,
                  created_at, delivered_at)
             SELECT account_id, NULL, notified_message_id, NULL, 'delivered', in_summary IS 1,
                    created_at, delivered_at
             FROM aside.{SHOWN_BEFORE}
             WHERE typeof(account_id) = 'integer' AND typeof(notified_message_id) = 'integer'
               AND typeof(created_at) = 'integer'
               AND typeof(delivered_at) IN ('integer', 'null')"
        ),
        [],
    )?;
    Ok(())
}

/// Read what a launch reads of the store before it shows a window, so that
/// a store a launch would stop at never takes the old one's place.
fn what_a_launch_reads(conn: &Connection) -> Result<()> {
    repo::settings::get(conn)?;
    repo::accounts::caught_up(conn)?;
    repo::accounts::list(conn)?;
    repo::accounts::list_configs(conn)?;
    repo::folders::list(conn, None)?;
    repo::labels::list(conn)?;
    repo::rules::list(conn)?;
    Ok(())
}

/// What the launch after a start over has to do, kept in the new store
/// until it is done: what was named by the numbers of rows that are gone and
/// is not in reach of a start over, which runs before the app has its
/// keyring or its other stores.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Aftermath {
    /// Files in the folders of mail are named by the numbers of rows that
    /// are other rows' now: the messages read from servers, and what was
    /// sent as it went out. Those no message names go
    /// ([`forget_unnamed_mail_files`]).
    #[serde(default)]
    pub mail_files: bool,
    /// The files of mail kept only on this device that did not read, each
    /// by the account whose folder it is in and its name there. No message
    /// names them, and nothing else has what they hold, so they stay, under
    /// names nothing takes for a file to remove ([`keep_unread_files`]).
    #[serde(default)]
    pub unread_files: Vec<(i64, String)>,
    /// Files of attachments that were opened may be left: another program
    /// had one open as the start over removed them ([`forget_caches`]).
    #[serde(default)]
    pub attachment_files: bool,
    /// The accounts that are gone. Their sign-ins and their folders beside
    /// the store go, and nothing else of theirs is in the mail store.
    #[serde(default)]
    pub lost_accounts: Vec<i64>,
    /// Calendar events name the messages they came in by number, and those
    /// numbers are other messages' now.
    #[serde(default)]
    pub mail_links: bool,
    /// The calendar store keeps the events of an account that is gone only
    /// until the launch after removes them, as it does for every account
    /// the mail store does not have. Those that are on this device alone
    /// are no account's from then on, and stay.
    #[serde(default)]
    pub device_events: bool,
    /// Not every account read, so one that is gone may be named by the
    /// calendar store alone. Those are among the accounts that are gone
    /// too.
    #[serde(default)]
    pub calendar_accounts: bool,
    /// The same for the files store.
    #[serde(default)]
    pub files_accounts: bool,
}

/// What an earlier start over left for a launch to do and no launch has
/// done ([`Aftermath`]), as the store that starts over now says it. It is
/// still to do after this start over: what it names is outside the store.
#[derive(Default)]
struct Earlier {
    left: Aftermath,
    /// Nothing says what one left, or whether one did: the settings did not
    /// all read, or what they say of it does not.
    unknown: bool,
}

impl Earlier {
    fn read(conn: &Connection, taken: &Taken) -> Result<Self> {
        let said = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                [Aftermath::KEY],
                |row| row.get::<_, Value>(0),
            )
            .optional()?;
        let left = match said {
            None => Some(Aftermath::default()),
            Some(Value::Text(said)) => serde_json::from_str(&said).ok(),
            Some(_) => None,
        };
        let settings_read = taken
            .tables
            .get("app_settings")
            .is_some_and(|took| took.is_whole());
        Ok(Self {
            unknown: left.is_none() || !settings_read,
            left: left.unwrap_or_default(),
        })
    }
}

impl Aftermath {
    const KEY: &'static str = "start_over.aftermath";

    /// What is left to do, which is this from now on.
    pub(crate) fn leave(&self, conn: &Connection) -> Result<()> {
        conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![Self::KEY, serde_json::to_string(self)?],
        )?;
        Ok(())
    }

    /// What a start over left to do, if one did. One that does not read
    /// leaves the most there can be to do.
    pub(crate) fn left(conn: &Connection) -> Result<Option<Self>> {
        let left: Option<String> = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                [Self::KEY],
                |row| row.get(0),
            )
            .optional()?;
        Ok(left.map(|left| {
            serde_json::from_str(&left).unwrap_or(Self {
                mail_files: true,
                unread_files: Vec::new(),
                attachment_files: true,
                lost_accounts: Vec::new(),
                mail_links: true,
                device_events: true,
                calendar_accounts: true,
                files_accounts: true,
            })
        }))
    }

    /// Whether nothing of it is left to do.
    pub(crate) fn is_done(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn done(conn: &Connection) -> Result<()> {
        conn.execute("DELETE FROM app_settings WHERE key = ?1", [Self::KEY])?;
        Ok(())
    }
}

/// Remove what names mail by the numbers its rows had and is made again
/// when it is needed: the files of attachments that were opened, and the
/// list a launch shows before the store is open. A store that stays the
/// damaged one after all makes them again too.
///
/// What cannot be removed stays, and keeps no store from starting over: a
/// file another program has open, where the system then holds on to it. No
/// row takes a file of an attachment for its own but the one it had written
/// itself, and the launch after removes what is left
/// ([`Aftermath::attachment_files`]).
fn forget_caches(paths: &Paths) {
    forget_attachment_files(paths);
    match std::fs::remove_file(paths.warm_start_file()) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!(%error, "the list a launch shows first stays through a start over");
        }
        _ => {}
    }
}

/// Remove the files of attachments that were opened, and return whether
/// none is left.
pub(crate) fn forget_attachment_files(paths: &Paths) -> bool {
    let Some(attachments) = paths.attachments_dir(0).parent().map(Path::to_owned) else {
        return true;
    };
    match std::fs::remove_dir_all(attachments) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            tracing::warn!(%error, "files of opened attachments stay for now");
            false
        }
        _ => true,
    }
}

/// How the name ends of a file of mail kept only on this device that did
/// not read. Nothing takes a file of such a name for one to remove, and no
/// row's number is part of what it is named by.
pub(crate) const UNREAD_SUFFIX: &str = ".unreadable";

/// Give the files of mail that did not read ([`Aftermath::unread_files`])
/// names of their own in their folders: the message of each may yet be read
/// from it by other means, and nothing else has it. Returns the files that
/// still have the names they had, to be tried again by the next launch.
pub(crate) fn keep_unread_files(paths: &Paths, files: &[(i64, String)]) -> Vec<(i64, String)> {
    let mut as_they_were = Vec::new();
    for (account, name) in files {
        // The store is data: this names a file in the account's folder, or
        // nothing.
        if Path::new(name).file_name().and_then(|file| file.to_str()) != Some(name.as_str()) {
            continue;
        }
        let folder = paths.mail_dir(*account);
        let from = folder.join(name);
        if !std::fs::symlink_metadata(&from).is_ok_and(|file| file.is_file()) {
            continue;
        }
        // One an earlier start over kept under the name stays as well.
        let free = (0u32..)
            .map(|nth| match nth {
                0 => format!("{name}{UNREAD_SUFFIX}"),
                nth => format!("{name}.{nth}{UNREAD_SUFFIX}"),
            })
            .map(|name| folder.join(name))
            .find(|to| std::fs::symlink_metadata(to).is_err());
        // Another program may hold the file for a moment.
        let kept = match free {
            Some(to) => crate::db::repair::rename(&from, &to),
            None => Err(std::io::ErrorKind::AlreadyExists.into()),
        };
        if let Err(error) = kept {
            tracing::warn!(%error, "a file of mail that did not read keeps its name for now");
            as_they_were.push((*account, name.clone()));
        }
    }
    as_they_were
}

/// Remove the files in the folders of mail that are named by the number of
/// a row and that no message names, and return how many: the messages read
/// from servers, which are read again, and what was sent as it went out,
/// which has a file under a name of its own by now. `named` are the names
/// of the files the store's messages have. The files that are the only
/// copy of a message stay, named or not, and so do those that did not read:
/// the ones that have their names for it, and `unread`, which still wait
/// for theirs.
///
/// One that cannot be removed stops the launch, which names it: a message
/// that gets its number would take it for its own.
pub(crate) fn forget_unnamed_mail_files(
    paths: &Paths,
    named: &HashSet<std::ffi::OsString>,
    unread: &[(i64, String)],
) -> Result<usize> {
    let mut removed = 0;
    // Those that did not go as their turn came.
    let mut held: Vec<(PathBuf, std::io::Error)> = Vec::new();
    for account in numbered(&paths.mail_root())? {
        for entry in std::fs::read_dir(paths.mail_dir(account))? {
            let entry = entry?;
            // The folder inside is the one for writes under way.
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let stays = name.to_str().is_some_and(|name| {
                is_original(name)
                    || name.ends_with(UNREAD_SUFFIX)
                    || unread
                        .iter()
                        .any(|(of, unread)| *of == account && unread == name)
            });
            if stays || named.contains(&name) {
                continue;
            }
            match std::fs::remove_file(entry.path()) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => held.push((entry.path(), error)),
            }
        }
    }
    let tries = match crate::db::repair::OTHERS_HOLD_FILES {
        true => crate::db::repair::TRIES_FOR_OTHERS,
        false => 0,
    };
    let between = crate::db::repair::BETWEEN_TRIES;
    match remove_held(held, tries, between, |file| std::fs::remove_file(file)) {
        Ok(later) => Ok(removed + later),
        Err((file, error)) => Err(CoreError::Io(std::io::Error::new(
            error.kind(),
            format!(
                "a mail file of the database that was damaged stays: {}: {error}",
                file.display()
            ),
        ))),
    }
}

/// Remove the files that did not go as their turn came, each of `held` with
/// what stopped it: another program may hold a file for a moment, and lets
/// go of it a little later. They are tried again up to `tries` times,
/// `between` apart, and one wait is for all of them, however many there
/// are. Returns how many went, or one that stays with what stops it.
fn remove_held(
    mut held: Vec<(PathBuf, std::io::Error)>,
    tries: u32,
    between: std::time::Duration,
    remove: impl Fn(&Path) -> std::io::Result<()>,
) -> std::result::Result<usize, (PathBuf, std::io::Error)> {
    let mut removed = 0;
    for _ in 0..tries {
        if held.is_empty() {
            break;
        }
        std::thread::sleep(between);
        held.retain_mut(|(file, stopped)| match remove(file) {
            Ok(()) => {
                removed += 1;
                false
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => {
                *stopped = error;
                true
            }
        });
    }
    match held.into_iter().next() {
        Some(stays) => Err(stays),
        None => Ok(removed),
    }
}

/// Remove the mail folder of an account that is gone, all but the files of
/// mail that did not read: no account has its number again, and nothing
/// else has those messages. They are the files that have their names for it
/// ([`UNREAD_SUFFIX`]) and `unread`, which still wait for theirs
/// ([`keep_unread_files`]).
pub(crate) fn forget_mail_folder(
    paths: &Paths,
    account_id: i64,
    unread: &[(i64, String)],
) -> std::io::Result<()> {
    let folder = paths.mail_dir(account_id);
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut stay = false;
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else if entry.file_name().to_str().is_some_and(|name| {
            name.ends_with(UNREAD_SUFFIX)
                || unread
                    .iter()
                    .any(|(of, unread)| *of == account_id && unread == name)
        }) {
            stay = true;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    match stay {
        true => Ok(()),
        false => std::fs::remove_dir(&folder),
    }
}

/// Remove every account's mail folder: no account is left, and nothing of
/// one stays on the device, the files of mail that did not read among it.
/// One that can't be removed keeps none of the others, and is told of.
pub(crate) fn forget_mail_folders(paths: &Paths) -> Result<()> {
    let mut removed = Ok(());
    for account in numbered(&paths.mail_root())? {
        match std::fs::remove_dir_all(paths.mail_dir(account)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                removed = removed.and(Err(error.into()));
            }
            _ => {}
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repair::tests::{lose, root};
    use crate::db::repo::accounts::NewAccount;
    use crate::db::testutil;
    use crate::models::{AuthKind, MailRule, Provider, RuleCondition, RuleField, RuleOp, Settings};

    const RECOVERED: &str = "Recovered mail";

    /// A profile with a mail store that has an account on a server, a POP3
    /// account and mail kept on this device, and the files beside it that
    /// such a store has.
    struct Profile {
        _folder: tempfile::TempDir,
        paths: Paths,
        pop3: i64,
        local: i64,
        label: i64,
        /// The files of the POP3 account's two downloaded messages.
        downloaded: [PathBuf; 2],
        /// The file of the message the POP3 account sent, named by its row.
        sent: PathBuf,
        /// The file of the message kept on this device.
        saved: PathBuf,
    }

    fn message(word: &str, from: &str) -> Vec<u8> {
        format!(
            "From: {from}\r\nTo: pop@example.com\r\nSubject: About {word}\r\n\
             Message-ID: <{word}@example.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
             MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
             A few lines about {word}.\r\n"
        )
        .into_bytes()
    }

    /// Keep a message the way the app keeps one on this device: its file,
    /// then its rows.
    #[allow(clippy::too_many_arguments)]
    fn keep(
        conn: &Connection,
        paths: &Paths,
        account_id: i64,
        folder_id: i64,
        suffix: &str,
        word: &str,
        from: &str,
        read: bool,
        starred: bool,
    ) -> (i64, PathBuf) {
        let folder = paths.mail_dir(account_id);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join(format!("{:032x}{suffix}", rand::random::<u128>()));
        let raw = message(word, from);
        std::fs::write(&file, &raw).unwrap();
        let parsed = ingest::parse_or_text(&raw);
        let role = repo::folders::get(conn, folder_id).unwrap().unwrap().role;
        let mut importer = Importer::with_own_addresses(
            conn,
            account_id,
            repo::sender_identities::own_addresses_of_all(conn).unwrap(),
        )
        .unwrap();
        let imported = importer
            .insert(
                conn,
                &parsed.headers,
                &Delivery {
                    folder_id,
                    folder_role: role.as_deref(),
                    uid: None,
                    received_ms: Some(1_796_119_200_000),
                    seen: read,
                    flagged: starred,
                    draft: false,
                    has_attachments: false,
                    size: Some(raw.len() as i64),
                    receipt_handled: true,
                },
            )
            .unwrap();
        // The tests open the store by themselves, not as the app does.
        crate::db::add_search_text(conn).unwrap();
        ingest::store_body(conn, imported.message_id, &file.to_string_lossy(), &parsed).unwrap();
        repo::threads::recompute(conn, imported.thread_id).unwrap();
        drop(importer.finish_unrouted());
        (imported.message_id, file)
    }

    fn profile() -> Profile {
        let folder = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(folder.path());
        paths.ensure().unwrap();
        let mut conn = Connection::open(paths.db_file()).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        migrations::run(&mut conn).unwrap();

        // An account whose mail its server has, read up to somewhere.
        testutil::seed_account(&conn);
        for n in 0..3 {
            testutil::seed_message(
                &conn,
                &format!("server{n}@example.test"),
                &format!("On the server {n}"),
                false,
            );
        }
        conn.execute(
            "UPDATE folders SET uidvalidity = 7, uidnext = 99, last_seen_uid = 98,
                    backfill_done = 1, server_messages = 3 WHERE id = 1",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE accounts SET sync_error = 'no', sync_retry_at = 9, caught_up_at = 5
             WHERE id = 1",
            [],
        )
        .unwrap();

        let pop3 = repo::accounts::insert(
            &conn,
            &NewAccount {
                email: "pop@example.com",
                display_name: None,
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: MailProtocol::Pop3,
                username: "pop",
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "pop.example.com",
                incoming_port: 995,
                smtp_host: "smtp.example.com",
                smtp_port: 465,
            },
            &testutil::account_settings(),
        )
        .unwrap();
        let of = |role: &str| {
            repo::folders::by_role(&conn, pop3, role)
                .unwrap()
                .unwrap()
                .id
        };
        let (inbox, archive, sent_folder) = (of(roles::INBOX), of(roles::ARCHIVE), of(roles::SENT));
        let download = crate::sync::pop3::ORIGINAL_SUFFIX;
        let import = crate::mail_import::ORIGINAL_SUFFIX;
        let (tulip, tulip_file) = keep(
            &conn,
            &paths,
            pop3,
            inbox,
            download,
            "tulip",
            "ann@example.test",
            false,
            true,
        );
        let (crocus, crocus_file) = keep(
            &conn,
            &paths,
            pop3,
            archive,
            download,
            "crocus",
            "bob@example.test",
            true,
            false,
        );
        // What the account sent is a file named by its row.
        let (sent_id, written) = keep(
            &conn,
            &paths,
            pop3,
            sent_folder,
            import,
            "dahlia",
            "pop@example.com",
            true,
            false,
        );
        let sent = paths
            .mail_dir(pop3)
            .join(format!("{sent_id}{OUTGOING_SUFFIX}"));
        std::fs::rename(written, &sent).unwrap();
        conn.execute(
            "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
            params![sent_id, sent.to_string_lossy()],
        )
        .unwrap();
        repo::pop3::record_stored(&conn, pop3, "uidl-tulip", 10, None, tulip, 5).unwrap();
        // Retrieved in a session that never ended with QUIT.
        repo::pop3::record_retrieved(&conn, pop3, "uidl-tulip", 3).unwrap();
        repo::pop3::record_stored(&conn, pop3, "uidl-crocus", 10, None, crocus, 6).unwrap();
        // Downloaded, and deleted here since.
        conn.execute(
            "INSERT INTO pop3_uidls (account_id, uidl, state, size, stored_at)
             VALUES (?1, 'uidl-deleted', 'stored', 10, 4)",
            [pop3],
        )
        .unwrap();
        repo::pop3::record_skipped(&conn, pop3, "uidl-old", 10, 1).unwrap();
        repo::pop3::record_first_sync(&conn, pop3, 77).unwrap();

        let local = repo::local::ensure(&conn).unwrap();
        let saved_folder = repo::folders::upsert(
            &conn,
            local,
            "Saved",
            Some(repo::folders::DEVICE_DELIMITER),
            None,
        )
        .unwrap();
        let (_, saved) = keep(
            &conn,
            &paths,
            local,
            saved_folder,
            import,
            "peony",
            "cy@example.test",
            true,
            false,
        );

        conn.execute(
            "INSERT INTO labels (name, keyword) VALUES ('Garden', 'garden')",
            [],
        )
        .unwrap();
        let label = conn.last_insert_rowid();
        repo::labels::add_to_message(&conn, tulip, label).unwrap();
        repo::rules::save(
            &conn,
            &MailRule {
                id: 0,
                account_id: Some(pop3),
                name: "Bulbs".into(),
                enabled: true,
                match_all: true,
                conditions: vec![RuleCondition {
                    field: RuleField::Subject,
                    header: String::new(),
                    op: RuleOp::Contains,
                    value: "bulb".into(),
                    negate: false,
                }],
                actions: vec![RuleAction::Move { folder: archive }],
                stop: false,
            },
            1,
        )
        .unwrap();
        let mut settings = Settings {
            sync_interval_minutes: 7,
            ..Settings::default()
        };
        settings.account_colors.insert("1".into(), "#112233".into());
        repo::settings::set(&conn, &settings).unwrap();
        conn.execute(
            "INSERT INTO device_sync (id, server_url, chain, created_at)
             VALUES (1, 'https://sync.example.test', 'chain', 1)",
            [],
        )
        .unwrap();
        conn.close().unwrap();

        // What is made again when it is needed.
        std::fs::create_dir_all(paths.mail_dir(1)).unwrap();
        std::fs::write(
            paths.mail_dir(1).join("1-17.eml"),
            b"a message a server has",
        )
        .unwrap();
        std::fs::create_dir_all(paths.attachments_dir(1).join("9")).unwrap();
        std::fs::write(paths.attachments_dir(1).join("9").join("a.txt"), b"opened").unwrap();
        std::fs::create_dir_all(&paths.cache_dir).unwrap();
        std::fs::write(paths.warm_start_file(), b"{}").unwrap();

        Profile {
            _folder: folder,
            paths,
            pop3,
            local,
            label,
            downloaded: [tulip_file, crocus_file],
            sent,
            saved,
        }
    }

    fn started_over(profile: &Profile) -> (MailKept, Connection) {
        let kept = match mail(&profile.paths, RECOVERED, &Progress::default()).unwrap() {
            MailStartOver::Done(kept) => kept,
            other => panic!("{other:?}"),
        };
        let conn = Connection::open(profile.paths.db_file()).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        (kept, conn)
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// (number, account, folder, read, starred, file) of the message about
    /// `word`.
    fn filed(conn: &Connection, word: &str) -> (i64, i64, String, bool, bool, PathBuf) {
        conn.query_row(
            "SELECT m.id, m.account_id, f.path, m.is_read, m.is_starred, m.raw_path
             FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.subject = ?1",
            [format!("About {word}")],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    PathBuf::from(row.get::<_, String>(5)?),
                ))
            },
        )
        .unwrap()
    }

    fn ledger(conn: &Connection) -> Vec<(String, String, Option<i64>)> {
        conn.prepare("SELECT uidl, state, message_id FROM pop3_uidls ORDER BY uidl")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The names of the files the store's messages have.
    fn named(conn: &Connection) -> HashSet<std::ffi::OsString> {
        conn.prepare("SELECT raw_path FROM messages WHERE raw_path IS NOT NULL")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|path| Path::new(&path.unwrap()).file_name().unwrap().to_owned())
            .collect()
    }

    /// Every file that is the only copy of a message is one a message of
    /// the store names, and returns how many there are.
    fn every_original_is_named(conn: &Connection, paths: &Paths) -> usize {
        let mut originals = 0;
        for account in numbered(&paths.mail_root()).unwrap() {
            for entry in std::fs::read_dir(paths.mail_dir(account)).unwrap() {
                let entry = entry.unwrap();
                if !entry.file_name().to_str().is_some_and(is_original) {
                    continue;
                }
                let named: i64 = conn
                    .query_row(
                        "SELECT count(*) FROM messages WHERE raw_path = ?1",
                        [entry.path().to_string_lossy()],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(named, 1, "{}", entry.path().display());
                originals += 1;
            }
        }
        originals
    }

    #[test]
    fn what_the_user_set_up_and_the_mail_kept_here_come_through() {
        let profile = profile();
        let (kept, conn) = started_over(&profile);
        assert_eq!(
            kept,
            MailKept {
                accounts: 2,
                messages: 4,
                sync_off: true,
                folder: RECOVERED.to_owned(),
                damaged_file: kept.damaged_file.clone(),
                ..MailKept::default()
            }
        );
        assert!(kept.damaged_file.exists());
        // The store says so until the user has been told.
        assert_eq!(
            MailKept::left(&conn).unwrap(),
            Some(MailKept {
                damaged_file: PathBuf::new(),
                ..kept.clone()
            })
        );

        // Mail a server has is read from it again, as from the first day.
        assert_eq!(
            count(&conn, "SELECT count(*) FROM messages WHERE account_id = 1"),
            0
        );
        assert_eq!(count(&conn, "SELECT count(*) FROM device_sync"), 0);
        let folder: (Option<i64>, Option<i64>, i64, i64, Option<i64>) = conn
            .query_row(
                "SELECT uidvalidity, uidnext, last_seen_uid, backfill_done, server_messages
                 FROM folders WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(folder, (None, None, 0, 0, None));
        let account: (Option<String>, Option<i64>, Option<i64>) = conn
            .query_row(
                "SELECT sync_error, sync_retry_at, caught_up_at FROM accounts WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(account, (None, None, None));

        // Mail kept here is where it was, as it was.
        let tulip = filed(&conn, "tulip");
        assert_eq!(
            (tulip.1, tulip.2.as_str(), tulip.3, tulip.4, &tulip.5),
            (profile.pop3, "Inbox", false, true, &profile.downloaded[0])
        );
        assert_eq!(
            count(
                &conn,
                &format!(
                    "SELECT count(*) FROM message_labels WHERE message_id = {} AND label_id = {}",
                    tulip.0, profile.label
                )
            ),
            1
        );
        let crocus = filed(&conn, "crocus");
        assert_eq!(
            (crocus.1, crocus.2.as_str(), crocus.3, crocus.4, &crocus.5),
            (profile.pop3, "Archive", true, false, &profile.downloaded[1])
        );
        let peony = filed(&conn, "peony");
        assert_eq!(
            (peony.1, peony.2.as_str(), &peony.5),
            (profile.local, "Saved", &profile.saved)
        );
        // What was sent has a name no later message's row gives a file.
        let dahlia = filed(&conn, "dahlia");
        assert_eq!((dahlia.1, dahlia.2.as_str()), (profile.pop3, "Sent"));
        assert!(
            dahlia
                .5
                .to_string_lossy()
                .ends_with(crate::mail_import::ORIGINAL_SUFFIX)
        );
        assert!(dahlia.5.exists());
        assert_eq!(every_original_is_named(&conn, &profile.paths), 4);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'tulip'"
            ),
            1
        );

        // The account knows what its server lists as it did.
        assert_eq!(
            ledger(&conn),
            [
                (
                    "uidl-crocus".to_owned(),
                    "stored".to_owned(),
                    Some(crocus.0)
                ),
                ("uidl-deleted".to_owned(), "stored".to_owned(), None),
                ("uidl-old".to_owned(), "skipped".to_owned(), None),
                ("uidl-tulip".to_owned(), "stored".to_owned(), Some(tulip.0)),
            ]
        );
        assert_eq!(
            repo::pop3::known_uidls(&conn, profile.pop3).unwrap()["uidl-tulip"].retrieved_in,
            Some(3)
        );
        assert_eq!(
            repo::pop3::sync_state(&conn, profile.pop3)
                .unwrap()
                .first_synced_at,
            Some(77)
        );

        let settings = repo::settings::get(&conn).unwrap();
        assert_eq!(settings.sync_interval_minutes, 7);
        assert_eq!(
            settings.account_colors.get("1").map(String::as_str),
            Some("#112233")
        );
        assert!(repo::rules::list(&conn).unwrap()[0].enabled);
        assert_eq!(
            Aftermath::left(&conn).unwrap(),
            Some(Aftermath {
                mail_files: true,
                attachment_files: true,
                mail_links: true,
                device_events: true,
                ..Aftermath::default()
            })
        );
        // Every account read, so the next one gets the next number.
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM app_settings WHERE key = 'accounts.numbers_taken'"
            ),
            0
        );

        // What is made again when it is needed is gone. What names mail by
        // number in the folders of mail goes at the launch after, and
        // nothing else does.
        assert!(!profile.paths.attachments_dir(1).exists());
        assert!(!profile.paths.warm_start_file().exists());
        let read_from_a_server = profile.paths.mail_dir(1).join("1-17.eml");
        assert!(read_from_a_server.exists() && profile.sent.exists());
        assert_eq!(
            forget_unnamed_mail_files(&profile.paths, &named(&conn), &[]).unwrap(),
            2
        );
        assert!(!read_from_a_server.exists() && !profile.sent.exists());
        assert_eq!(every_original_is_named(&conn, &profile.paths), 4);
    }

    #[test]
    fn copies_stay_unverified_when_the_store_starts_over() {
        let profile = profile();
        let stamped = |word: &str| {
            let mut raw = format!(
                "Authentication-Results: mx.google.com; dkim=pass header.i=@example.test \
                 header.b={word}; dmarc=pass header.from=example.test\r\n"
            )
            .into_bytes();
            raw.extend(message(word, "ann@example.test"));
            raw
        };
        let copy = stamped("snowdrop");
        let stamp = ingest::parse_or_text(&copy).headers.authentication_stamp;
        {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.execute(
                "UPDATE accounts SET incoming_host = 'imap.gmail.com' WHERE id = 1",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE accounts SET incoming_host = 'pop.gmail.com' WHERE id = ?1",
                [profile.pop3],
            )
            .unwrap();
            // The IMAP account will read its copy from the server again.
            assert!(repo::messages::vouches(&conn, 1, stamp.as_ref()).unwrap());
            repo::messages::note_copied_authentication_results(&conn, 1, stamp.as_ref()).unwrap();
        }
        // The POP3 account has an import whose row is gone, and a download.
        let file = profile.paths.mail_dir(profile.pop3).join(format!(
            "{:032x}{}",
            7u128,
            crate::mail_import::ORIGINAL_SUFFIX
        ));
        std::fs::write(file, copy).unwrap();
        std::fs::write(&profile.downloaded[0], stamped("tulip")).unwrap();

        let (_, conn) = started_over(&profile);
        assert!(!repo::messages::vouches(&conn, 1, stamp.as_ref()).unwrap());
        let verification = |word: &str| {
            let (id, account, ..) = filed(&conn, word);
            assert_eq!(account, profile.pop3);
            conn.query_row(
                "SELECT sender_verification FROM messages WHERE id = ?1",
                [id],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
        };
        assert_eq!(verification("snowdrop"), "");
        assert_eq!(verification("tulip"), "domain");
    }

    #[test]
    fn a_start_over_that_is_run_again_files_each_message_once() {
        // The first got as far as the new store, which is as far as one
        // that then failed can have got: the store is the damaged one
        // again. Without the rows of the messages, no row says which files
        // are a message's.
        for rows_read in [true, false] {
            let profile = profile();
            let store = profile.paths.db_file();
            if !rows_read {
                lose(&store, root(&store, "messages"));
            }
            let (first, conn) = started_over(&profile);
            let sent_before = filed(&conn, "dahlia").5;
            drop(conn);
            std::fs::rename(&first.damaged_file, &store).unwrap();

            let (again, conn) = started_over(&profile);
            assert_eq!((again.messages, again.unreadable), (4, 0), "{rows_read}");
            assert_eq!(
                count(&conn, "SELECT count(*) FROM messages"),
                4,
                "{rows_read}"
            );
            assert_eq!(filed(&conn, "dahlia").5, sent_before, "{rows_read}");
            assert_eq!(
                every_original_is_named(&conn, &profile.paths),
                4,
                "{rows_read}"
            );
        }
    }

    #[test]
    fn mail_whose_rows_did_not_read_is_in_the_folder_for_recovered_mail() {
        let profile = profile();
        let store = profile.paths.db_file();
        lose(&store, root(&store, "messages"));
        let (kept, conn) = started_over(&profile);
        assert_eq!(
            (
                kept.accounts,
                kept.accounts_lost,
                kept.messages,
                kept.recovered,
                kept.unreadable
            ),
            (2, 0, 4, 4, 0)
        );
        for (word, account) in [
            ("tulip", profile.pop3),
            ("crocus", profile.pop3),
            ("dahlia", profile.pop3),
            ("peony", profile.local),
        ] {
            let message = filed(&conn, word);
            assert_eq!(
                (message.1, message.2.as_str()),
                (account, RECOVERED),
                "{word}"
            );
            assert!(message.5.exists(), "{word}");
        }
        assert_eq!(every_original_is_named(&conn, &profile.paths), 4);
        // No row says of a message that is here that it was deleted here:
        // the server lists those two again.
        assert_eq!(
            ledger(&conn),
            [
                ("uidl-deleted".to_owned(), "stored".to_owned(), None),
                ("uidl-old".to_owned(), "skipped".to_owned(), None),
            ]
        );
        assert_eq!(
            repo::pop3::sync_state(&conn, profile.pop3)
                .unwrap()
                .first_synced_at,
            None
        );
    }

    /// An account whose row came through and doesn't read is taken out the
    /// way one the user removes is, which asks what kind of account it was.
    #[test]
    fn an_account_that_does_not_read_is_lost_alone() {
        for damage in ["display_name = x'FFFE'", "settings_json = '{'"] {
            let profile = profile();
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.execute(&format!("UPDATE accounts SET {damage} WHERE id = 1"), [])
                .unwrap();
            conn.close().unwrap();
            let (kept, conn) = started_over(&profile);
            assert_eq!((kept.accounts, kept.accounts_lost), (1, 1), "{damage}");
            let left = repo::accounts::list_configs(&conn).unwrap();
            let left: Vec<i64> = left.iter().map(|account| account.id).collect();
            assert_eq!(left, [profile.pop3], "{damage}");
        }
    }

    #[test]
    fn mail_of_accounts_that_did_not_read_goes_to_the_mail_kept_here() {
        let profile = profile();
        let store = profile.paths.db_file();
        lose(&store, root(&store, "accounts"));
        let (kept, conn) = started_over(&profile);
        assert_eq!(
            (
                kept.accounts,
                kept.accounts_lost,
                kept.messages,
                kept.recovered
            ),
            (0, 3, 4, 4)
        );
        // No account has a number one of them had, or one that an account
        // nothing in the store names may have had.
        let local = repo::local::id(&conn).unwrap().unwrap();
        assert_eq!(local, 3 + ACCOUNTS_NOT_SEEN + 1);
        assert_eq!(count(&conn, "SELECT count(*) FROM accounts"), 1);
        for word in ["tulip", "crocus", "dahlia", "peony"] {
            let message = filed(&conn, word);
            assert_eq!(
                (message.1, message.2.as_str()),
                (local, RECOVERED),
                "{word}"
            );
            assert!(
                message.5.starts_with(profile.paths.mail_dir(local)),
                "{word}"
            );
            assert!(message.5.exists(), "{word}");
        }
        // The damaged store's files are where it has them.
        assert!(profile.downloaded.iter().all(|file| file.exists()));
        assert!(profile.saved.exists());
        assert_eq!(count(&conn, "SELECT count(*) FROM pop3_uidls"), 0);
        assert!(
            repo::settings::get(&conn)
                .unwrap()
                .account_colors
                .is_empty()
        );
        assert_eq!(
            Aftermath::left(&conn).unwrap(),
            Some(Aftermath {
                mail_files: true,
                attachment_files: true,
                lost_accounts: vec![1, 2, 3],
                mail_links: true,
                device_events: true,
                calendar_accounts: true,
                files_accounts: true,
                ..Aftermath::default()
            })
        );
        let next = repo::accounts::insert(
            &conn,
            &NewAccount {
                email: "new@example.com",
                display_name: None,
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: MailProtocol::Imap,
                username: "new",
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "imap.example.com",
                incoming_port: 993,
                smtp_host: "smtp.example.com",
                smtp_port: 465,
            },
            &testutil::account_settings(),
        )
        .unwrap();
        assert_eq!(next, local + 1);
    }

    #[test]
    fn a_rule_that_names_a_folder_that_is_gone_is_off_and_names_none() {
        let profile = profile();
        let store = profile.paths.db_file();
        lose(&store, root(&store, "folders"));
        let (kept, conn) = started_over(&profile);
        assert_eq!(
            (kept.accounts, kept.rules_off, kept.messages, kept.recovered),
            (2, 1, 4, 4)
        );
        let rules = repo::rules::list(&conn).unwrap();
        assert!(!rules[0].enabled);
        assert_eq!(rules[0].actions, [RuleAction::Move { folder: 0 }]);
        // Each account has the folders it cannot be without again, and no
        // message is in one for having had its number.
        let mut roles_there: Vec<String> = repo::folders::list(&conn, Some(profile.pop3))
            .unwrap()
            .into_iter()
            .filter_map(|folder| folder.role)
            .collect();
        roles_there.sort();
        assert_eq!(
            roles_there,
            ["archive", "drafts", "inbox", "sent", "spam", "trash"]
        );
        assert!(
            repo::folders::by_role(&conn, profile.local, roles::TRASH)
                .unwrap()
                .is_some()
        );
        for word in ["tulip", "crocus", "dahlia", "peony"] {
            assert_eq!(filed(&conn, word).2, RECOVERED, "{word}");
        }
    }

    #[test]
    fn settings_that_do_not_read_are_the_apps_own_again() {
        let profile = profile();
        let conn = Connection::open(profile.paths.db_file()).unwrap();
        conn.execute(
            "UPDATE app_settings SET value = '{\"theme\": ' WHERE key = 'settings'",
            [],
        )
        .unwrap();
        conn.close().unwrap();
        let (kept, conn) = started_over(&profile);
        assert!(kept.settings_reset);
        assert_eq!(repo::settings::get(&conn).unwrap().sync_interval_minutes, 5);
        assert_eq!(kept.messages, 4);
    }

    #[test]
    fn a_file_that_is_no_store_keeps_the_mail_that_is_in_files() {
        let profile = profile();
        std::fs::write(profile.paths.db_file(), vec![0x5A; 8192]).unwrap();
        let (kept, conn) = started_over(&profile);
        // The accounts' numbers are known by their folders alone.
        assert_eq!((kept.accounts, kept.accounts_lost), (0, 3));
        assert_eq!((kept.messages, kept.recovered), (4, 4));
        let local = repo::local::id(&conn).unwrap().unwrap();
        assert_eq!(local, 3 + ACCOUNTS_NOT_SEEN + 1);
        for word in ["tulip", "crocus", "dahlia", "peony"] {
            assert_eq!(filed(&conn, word).1, local, "{word}");
        }
    }

    #[test]
    fn what_was_asked_for_is_begun_once() {
        let profile = profile();
        assert!(!asked(&profile.paths));
        ask(&profile.paths).unwrap();
        // Asked twice, it is asked.
        ask(&profile.paths).unwrap();
        assert!(asked(&profile.paths));
        started_over(&profile);
        assert!(!asked(&profile.paths));
    }

    /// A message `account_id` sent, as its file is named: by its row.
    fn sent_as(
        conn: &Connection,
        paths: &Paths,
        account_id: i64,
        folder_id: i64,
        word: &str,
    ) -> (i64, PathBuf) {
        let (id, written) = keep(
            conn,
            paths,
            account_id,
            folder_id,
            crate::mail_import::ORIGINAL_SUFFIX,
            word,
            "me@test.dev",
            true,
            false,
        );
        let file = paths
            .mail_dir(account_id)
            .join(format!("{id}{OUTGOING_SUFFIX}"));
        std::fs::rename(written, &file).unwrap();
        conn.execute(
            "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
            params![id, file.to_string_lossy()],
        )
        .unwrap();
        (id, file)
    }

    /// Something that is still to be done, or was, with a message on its way
    /// out.
    fn to_do(conn: &Connection, account_id: i64, kind: &str, message: i64, state: &str) {
        conn.execute(
            "INSERT INTO pending_actions (account_id, kind, message_id, state, created_at)
             VALUES (?1, ?2, ?3, ?4, 1)",
            params![account_id, kind, message, state],
        )
        .unwrap();
    }

    #[test]
    fn what_went_out_is_kept_where_its_server_may_not_have_it() {
        let profile = profile();
        {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            // Each is a message its server names, so none is among the mail
            // kept here: only what is still to be done says that the server
            // may not have the message as it went out.
            let named = |word: &str| {
                let (id, _) = sent_as(&conn, &profile.paths, 1, 1, word);
                conn.execute("UPDATE messages SET uid = 500 + id WHERE id = ?1", [id])
                    .unwrap();
                id
            };
            to_do(&conn, 1, "send", named("unsent"), "pending");
            to_do(&conn, 1, "send", named("refused"), "failed");
            to_do(&conn, 1, "append_sent", named("unfiled"), "pending");
            to_do(&conn, 1, "send", named("withdrawn"), "cancelled");
            to_do(&conn, 1, "send", named("delivered"), "done");
            // One its mail server took: it went out, and its filing was
            // still to be done.
            to_do(&conn, 1, "send", named("taken"), "pending");
            conn.execute(
                "UPDATE pending_actions SET payload = '{\"jmapSubmissionAccepted\":true}'
                 WHERE id = last_insert_rowid()",
                [],
            )
            .unwrap();
            named("filed");
            // And a draft its server has that was to go out later, with no
            // file here yet.
            let (_, later) = testutil::seed_message(&conn, "me@test.dev", "Later", false);
            to_do(&conn, 1, "send", later, "pending");
        }
        let (kept, conn) = started_over(&profile);
        // The one its server took is kept and is not one that was not sent.
        assert_eq!((kept.messages, kept.unsent, kept.unsent_gone), (9, 2, 1));
        // The account does not keep mail here, so they are with the mail
        // kept on this device.
        for word in ["unsent", "refused", "unfiled", "withdrawn", "taken"] {
            let message = filed(&conn, word);
            assert_eq!(
                (message.1, message.2.as_str()),
                (profile.local, RECOVERED),
                "{word}"
            );
            assert!(message.5.exists(), "{word}");
        }
        for word in ["delivered", "filed"] {
            assert_eq!(
                count(
                    &conn,
                    &format!("SELECT count(*) FROM messages WHERE subject = 'About {word}'")
                ),
                0,
                "{word}"
            );
        }
    }

    #[test]
    fn what_went_out_is_kept_where_nothing_says_what_was_still_to_do() {
        let profile = profile();
        let store = profile.paths.db_file();
        {
            let conn = Connection::open(&store).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            let (id, _) = sent_as(&conn, &profile.paths, 1, 1, "unknown");
            conn.execute("UPDATE messages SET uid = 500 WHERE id = ?1", [id])
                .unwrap();
            to_do(&conn, 1, "send", id, "pending");
        }
        lose(&store, root(&store, "pending_actions"));
        let (kept, conn) = started_over(&profile);
        assert_eq!((kept.messages, kept.unsent), (5, 0));
        assert_eq!(filed(&conn, "unknown").1, profile.local);
    }

    /// A draft of the POP3 account whose send had begun: its file as it was
    /// to go out, which its row names, and what says how the send stood.
    fn begun(conn: &Connection, profile: &Profile, word: &str, state: &str) {
        let drafts = repo::folders::by_role(conn, profile.pop3, roles::DRAFTS)
            .unwrap()
            .unwrap()
            .id;
        let (id, _) = sent_as(conn, &profile.paths, profile.pop3, drafts, word);
        conn.execute("UPDATE messages SET is_draft = 1 WHERE id = ?1", [id])
            .unwrap();
        to_do(conn, profile.pop3, "send", id, state);
    }

    /// How many messages of `account_id` say that the one about `word` went
    /// out: what tells a device that a message scheduled on all of the
    /// user's devices needs no sending (`device_sync::scheduled`).
    fn sent_copies(conn: &Connection, account_id: i64, word: &str) -> i64 {
        conn.query_row(
            "SELECT count(*) FROM messages
             WHERE account_id = ?1 AND message_id = ?2 AND is_draft = 0",
            params![account_id, format!("{word}@example.test")],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn what_may_not_have_gone_out_is_no_mail_of_an_account_that_keeps_its_own() {
        for (rows_read, sends_read) in [(true, true), (false, true), (true, false), (false, false)]
        {
            let case = format!("rows {rows_read}, sends {sends_read}");
            let profile = profile();
            let store = profile.paths.db_file();
            {
                let conn = Connection::open(&store).unwrap();
                conn.pragma_update(None, "foreign_keys", "ON").unwrap();
                begun(&conn, &profile, "waiting", "pending");
                begun(&conn, &profile, "refused", "failed");
                begun(&conn, &profile, "withdrawn", "cancelled");
            }
            if !rows_read {
                lose(&store, root(&store, "messages"));
            }
            if !sends_read {
                lose(&store, root(&store, "pending_actions"));
            }
            let (kept, conn) = started_over(&profile);
            assert_eq!(kept.messages, 7, "{case}");
            // Each is with the mail kept on this device, and the account
            // has no copy that says it went out.
            for word in ["waiting", "refused", "withdrawn"] {
                let message = filed(&conn, word);
                assert_eq!(
                    (message.1, message.2.as_str()),
                    (profile.local, RECOVERED),
                    "{case}: {word}"
                );
                assert!(message.5.exists(), "{case}: {word}");
                assert_eq!(
                    (
                        sent_copies(&conn, profile.pop3, word),
                        sent_copies(&conn, profile.local, word)
                    ),
                    (0, 1),
                    "{case}: {word}"
                );
            }
            // What the account sent is its own mail where something says
            // that it went out: its row, or the sends, which read whole and
            // name it nowhere.
            assert_eq!(
                filed(&conn, "dahlia").1 == profile.pop3,
                rows_read || sends_read,
                "{case}"
            );
        }
    }

    #[test]
    fn what_an_earlier_start_over_found_unsent_is_no_mail_of_its_account_after_the_next() {
        let profile = profile();
        let store = profile.paths.db_file();
        {
            let conn = Connection::open(&store).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            begun(&conn, &profile, "waiting", "pending");
        }
        let (first, conn) = started_over(&profile);
        assert_eq!((first.messages, first.unsent), (5, 1));
        assert_eq!(filed(&conn, "waiting").1, profile.local);
        drop(conn);
        // No launch has removed the file as it was to go out. The store the
        // first start over made says nothing of its send, and the rows of
        // that store's messages do not read.
        lose(&store, root(&store, "messages"));
        let (kept, conn) = started_over(&profile);
        assert_eq!(kept.messages, 5);
        assert_eq!(filed(&conn, "waiting").1, profile.local);
        assert_eq!(
            (
                sent_copies(&conn, profile.pop3, "waiting"),
                sent_copies(&conn, profile.local, "waiting")
            ),
            (0, 1)
        );
    }

    #[test]
    fn what_an_earlier_start_over_filed_is_its_accounts_own_after_the_next() {
        let profile = profile();
        let store = profile.paths.db_file();
        let (_, conn) = started_over(&profile);
        assert_eq!(filed(&conn, "dahlia").1, profile.pop3);
        drop(conn);
        // No launch has removed the file as it went out, and the rows of
        // the messages the first start over filed do not read.
        assert!(profile.sent.exists());
        lose(&store, root(&store, "messages"));
        let (kept, conn) = started_over(&profile);
        assert_eq!(kept.messages, 4);
        assert_eq!(filed(&conn, "dahlia").1, profile.pop3);
        assert_eq!(
            (
                sent_copies(&conn, profile.pop3, "dahlia"),
                sent_copies(&conn, profile.local, "dahlia")
            ),
            (1, 0)
        );
    }

    #[test]
    fn what_an_earlier_start_over_filed_is_kept_where_its_copy_holds_something_else() {
        let profile = profile();
        let store = profile.paths.db_file();
        let went_out = std::fs::read(&profile.sent).unwrap();
        let (_, conn) = started_over(&profile);
        let copy = filed(&conn, "dahlia").5;
        drop(conn);
        // The copy is a file of its own that holds another message by now,
        // and the rows of the messages the first start over filed do not
        // read.
        assert_ne!(copy, profile.sent);
        std::fs::remove_file(&copy).unwrap();
        std::fs::write(&copy, message("aster", "pop@example.com")).unwrap();
        lose(&store, root(&store, "messages"));
        let (kept, conn) = started_over(&profile);
        assert_eq!(kept.messages, 4);
        // The file as it went out is the message. Nothing says any more
        // that it went out, so it is with the mail kept on this device.
        let dahlia = filed(&conn, "dahlia");
        assert_eq!(dahlia.1, profile.local);
        assert_eq!(std::fs::read(&dahlia.5).unwrap(), went_out);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM messages WHERE subject = 'About aster'"
            ),
            0
        );
    }

    #[test]
    fn what_went_out_is_kept_where_a_send_is_not_as_the_app_wrote_it() {
        let kept: Vec<(&str, u64, bool)> = ["account_id", "kind", "message_id", "state"]
            .into_iter()
            .map(|field| {
                let profile = profile();
                {
                    let conn = Connection::open(profile.paths.db_file()).unwrap();
                    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
                    let (id, _) = sent_as(&conn, &profile.paths, 1, 1, "garbled");
                    conn.execute("UPDATE messages SET uid = 500 WHERE id = ?1", [id])
                        .unwrap();
                    to_do(&conn, 1, "send", id, "pending");
                    // What a changed bit in the row's page leaves: a value
                    // of another kind, which the store hands out as it is.
                    conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
                    conn.pragma_update(None, "ignore_check_constraints", "ON")
                        .unwrap();
                    conn.execute(
                        &format!(
                            "UPDATE pending_actions SET {field} = x'00'
                             WHERE id = last_insert_rowid()"
                        ),
                        [],
                    )
                    .unwrap();
                }
                let (kept, conn) = started_over(&profile);
                // With the mail kept on this device, as what may not have
                // gone out.
                let with_the_kept = conn
                    .query_row(
                        "SELECT account_id = ?1 FROM messages WHERE subject = 'About garbled'",
                        [profile.local],
                        |row| row.get(0),
                    )
                    .optional()
                    .unwrap()
                    .unwrap_or(false);
                (field, kept.messages, with_the_kept)
            })
            .collect();
        assert_eq!(
            kept,
            [
                ("account_id", 5, true),
                ("kind", 5, true),
                ("message_id", 5, true),
                ("state", 5, true)
            ]
        );
    }

    #[test]
    fn a_send_its_server_holds_is_not_this_devices_to_send() {
        let profile = profile();
        {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            // Each is a draft its server has that was to go out later.
            let later = |subject: &str| {
                let (_, draft) = testutil::seed_message(&conn, "me@test.dev", subject, false);
                conn.execute(
                    "INSERT INTO pending_actions (account_id, kind, message_id, payload, created_at)
                     VALUES (1, 'send', ?1, ?2, 1)",
                    params![draft, r#"{"scheduled":true,"sendAt":9000}"#],
                )
                .unwrap();
                conn.last_insert_rowid()
            };
            // One the server sends at its time, whatever this device knows.
            repo::actions::hold_on_server(&conn, later("Held"), "S1", "E1").unwrap();
            // One the server holds whose cancel had not reached it.
            let cancelled = later("Unsent");
            repo::actions::hold_on_server(&conn, cancelled, "S2", "E2").unwrap();
            assert!(repo::actions::request_unsend(&conn, cancelled, 5).unwrap());
            // And one this device was to send.
            later("Here");
        }
        let (kept, conn) = started_over(&profile);
        // Only the last is told of as one this device does not send, and as
        // one another device may.
        assert_eq!(
            (kept.messages, kept.unsent, kept.unsent_gone, kept.scheduled),
            (4, 0, 1, 1)
        );
        // The account is not one whose server holds mail, so no cancel is
        // kept for it to run.
        assert_eq!(count(&conn, "SELECT count(*) FROM pending_actions"), 0);
    }

    #[test]
    fn a_cancel_its_server_had_not_heard_of_is_kept_for_the_account_to_run() {
        let profile = profile();
        {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'jmap' WHERE id = 1",
                [],
            )
            .unwrap();
            let later = |account_id: i64, subject: &str| {
                let (_, draft) = testutil::seed_message(&conn, "me@test.dev", subject, false);
                conn.execute(
                    "INSERT INTO pending_actions (account_id, kind, message_id, payload, created_at)
                     VALUES (?1, 'send', ?2, ?3, 1)",
                    params![account_id, draft, r#"{"scheduled":true,"sendAt":9000}"#],
                )
                .unwrap();
                conn.last_insert_rowid()
            };
            // One the server sends at its time.
            repo::actions::hold_on_server(&conn, later(1, "Held"), "S1", "E1").unwrap();
            // One the user asked to cancel, which the server had not heard.
            let cancelled = later(1, "Unsent");
            repo::actions::hold_on_server(&conn, cancelled, "S2", "E2").unwrap();
            assert!(repo::actions::request_unsend(&conn, cancelled, 5).unwrap());
            // One whose cancel the server confirmed.
            let confirmed = later(1, "Confirmed");
            repo::actions::hold_on_server(&conn, confirmed, "S3", "E3").unwrap();
            assert!(repo::actions::request_unsend(&conn, confirmed, 5).unwrap());
            repo::actions::set_state(&conn, confirmed, "cancelled", None).unwrap();
            // And what says the same of an account whose server holds no
            // mail, as nothing the app writes does.
            let stray = later(profile.pop3, "Stray");
            repo::actions::hold_on_server(&conn, stray, "S4", "E4").unwrap();
            assert!(repo::actions::request_unsend(&conn, stray, 5).unwrap());
        }
        let (kept, conn) = started_over(&profile);
        // None of them was this device's to send.
        assert_eq!((kept.unsent, kept.unsent_gone, kept.scheduled), (0, 0, 0));
        let held = repo::actions::held_submissions(&conn, 1).unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(
            (
                held[0].draft_id,
                held[0].submission_id.as_str(),
                held[0].email_id.as_str(),
                held[0].send_at,
                held[0].unsend,
            ),
            (None, "S2", "E2", 9000, true)
        );
        // It is due at once, and it is all that waits in the new store.
        let due = repo::actions::due(&conn, 1, now_ms(), 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, held[0].action_id);
        assert_eq!(count(&conn, "SELECT count(*) FROM pending_actions"), 1);
    }

    #[test]
    fn an_account_the_launch_takes_away_is_not_one_that_downloads_again() {
        let profile = profile();
        {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            // The account on a server is being removed, and the POP3
            // account's sign-in never finished.
            conn.execute(
                "INSERT INTO cross_store_operations (kind, account_id, created_at)
                 VALUES ('remove_account', 1, 1000)",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE accounts SET sync_state = ?2 WHERE id = ?1",
                params![profile.pop3, repo::accounts::CREDENTIAL_SETUP_STATE],
            )
            .unwrap();
        }
        let (kept, conn) = started_over(&profile);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM accounts WHERE mail_protocol <> 'local'"
            ),
            2
        );
        assert_eq!((kept.accounts, kept.accounts_lost), (0, 0));
    }

    #[test]
    fn mail_no_row_names_is_kept_though_every_row_read() {
        let profile = profile();
        // A store can read whole and be older than its files: what it wrote
        // last was in a log that did not come through.
        let file = profile.paths.mail_dir(profile.pop3).join(format!(
            "{:032x}{}",
            7u128,
            crate::sync::pop3::ORIGINAL_SUFFIX
        ));
        std::fs::write(&file, message("snowdrop", "dee@example.test")).unwrap();
        let (kept, conn) = started_over(&profile);
        assert_eq!((kept.messages, kept.recovered), (5, 1));
        let snowdrop = filed(&conn, "snowdrop");
        assert_eq!(
            (snowdrop.1, snowdrop.2.as_str(), &snowdrop.5),
            (profile.pop3, RECOVERED, &file)
        );
        assert_eq!(every_original_is_named(&conn, &profile.paths), 5);
    }

    #[test]
    fn the_folder_of_an_account_that_is_gone_keeps_what_did_not_read() {
        let folder = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(folder.path());
        let mail = paths.mail_dir(7);
        std::fs::create_dir_all(mail.join("tmp")).unwrap();
        for name in [
            "1-17.eml",
            "3.pop3.eml",
            "4.pop3.eml",
            "5.pop3.eml.unreadable",
            "tmp/9.part",
        ] {
            std::fs::write(mail.join(name), b"a message").unwrap();
        }
        // One file that did not read still waits for the name it is kept
        // under: another program held it as it was to get the name. A file
        // of the same name in another account's folder says nothing here.
        let unread = [(7, "4.pop3.eml".to_owned()), (8, "3.pop3.eml".to_owned())];
        forget_mail_folder(&paths, 7, &unread).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&mail)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["4.pop3.eml", "5.pop3.eml.unreadable"]);

        // A folder with nothing of the kind goes whole.
        let mail = paths.mail_dir(9);
        std::fs::create_dir_all(&mail).unwrap();
        std::fs::write(mail.join("1-17.eml"), b"a message").unwrap();
        forget_mail_folder(&paths, 9, &unread).unwrap();
        assert!(!mail.exists());
    }

    #[test]
    fn a_name_never_has_part_of_a_message() {
        let folder = tempfile::tempdir().unwrap();
        let raw = message("iris", "eve@example.test");
        let from = folder.path().join("7").join("old.pop3.eml");
        std::fs::create_dir_all(from.parent().unwrap()).unwrap();
        std::fs::write(&from, &raw).unwrap();
        let mail = folder.path().join("9");
        let names = |folder: &Path| {
            let mut names: Vec<String> = std::fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };

        // What a copy that was cut short left under the name makes way for
        // the message, whole.
        let to = mail.join("new.pop3.eml");
        std::fs::create_dir_all(&mail).unwrap();
        std::fs::write(&to, &raw[..raw.len() / 2]).unwrap();
        same_file(&from, &raw, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), raw);
        // Nothing is left of the write beside the folder's files.
        assert!(names(&crate::mail_files::scratch_of(&mail)).is_empty());
        // A file that holds the message already is the message's.
        same_file(&from, &raw, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), raw);
        // A free name is the file's own where the device can do that.
        let other = mail.join("other.pop3.eml");
        same_file(&from, &raw, &other).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), raw);
        assert_eq!(names(&mail), ["new.pop3.eml", "other.pop3.eml", "tmp"]);
        assert_eq!(std::fs::read(&from).unwrap(), raw);
    }

    #[test]
    fn mail_of_an_account_that_is_being_removed_does_not_come_back() {
        // The removal stopped before the account's row went, and after.
        for row_gone in [false, true] {
            let profile = profile();
            {
                let conn = Connection::open(profile.paths.db_file()).unwrap();
                conn.pragma_update(None, "foreign_keys", "ON").unwrap();
                conn.execute(
                    "INSERT INTO cross_store_operations (kind, account_id, created_at)
                     VALUES ('remove_account', ?1, 1)",
                    [profile.pop3],
                )
                .unwrap();
                if row_gone {
                    repo::accounts::delete(&conn, profile.pop3).unwrap();
                }
            }
            let (kept, conn) = started_over(&profile);
            // Its mail is not filed, and it is not one to add again: the
            // launch after ends the removal as it was begun.
            assert_eq!((kept.messages, kept.accounts_lost), (1, 0), "{row_gone}");
            assert_eq!(filed(&conn, "peony").1, profile.local, "{row_gone}");
            assert_eq!(
                count(&conn, "SELECT count(*) FROM cross_store_operations"),
                1,
                "{row_gone}"
            );
            assert!(
                Aftermath::left(&conn)
                    .unwrap()
                    .unwrap()
                    .lost_accounts
                    .is_empty(),
                "{row_gone}"
            );
        }
    }

    #[test]
    fn no_account_takes_the_number_of_one_that_is_being_removed() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO cross_store_operations (kind, account_id, created_at)
             VALUES ('remove_account', 6, 1)",
            [],
        )
        .unwrap();
        assert_eq!(repo::local::ensure(&conn).unwrap(), 7);
    }

    #[test]
    fn a_number_no_account_can_have_names_none() {
        let profile = profile();
        let store = profile.paths.db_file();
        std::fs::create_dir_all(profile.paths.mail_dir(HIGHEST_ACCOUNT + 1)).unwrap();
        {
            let conn = Connection::open(&store).unwrap();
            conn.execute(
                "INSERT INTO cross_store_operations (kind, account_id, created_at)
                 VALUES ('remove_account', ?1, 1)",
                [i64::MAX],
            )
            .unwrap();
        }
        lose(&store, root(&store, "accounts"));
        let (kept, conn) = started_over(&profile);
        assert_eq!(kept.accounts_lost, 3);
        assert_eq!(
            count(&conn, "SELECT count(*) FROM cross_store_operations"),
            0
        );
        assert_eq!(
            repo::local::id(&conn).unwrap(),
            Some(3 + ACCOUNTS_NOT_SEEN + 1)
        );
    }

    #[test]
    fn agents_have_no_access_once_what_was_hidden_from_them_is_gone() {
        // What is hidden from agents: the POP3 account, its archive folder,
        // and a folder that was deleted long ago.
        let (account, folder, long_gone) = ("the account", "its folder", "a folder long gone");
        // (what is lost, what is hidden, whether agents keep their access)
        for (lost, hidden, keep_access) in [
            (None, &[account, folder, long_gone][..], true),
            (Some("folders"), &[account, folder, long_gone][..], false),
            (Some("accounts"), &[account, folder, long_gone][..], false),
            (Some("folders"), &[][..], true),
            // The folder alone, whose row went with its account's.
            (Some("accounts"), &[folder][..], false),
            // The folder alone. By the end the account has its folders
            // again, and one of them has the folder's number: settings that
            // were seen to after that would hide that one, and leave agents
            // their access.
            (Some("folders"), &[folder][..], false),
        ] {
            let profile = profile();
            let store = profile.paths.db_file();
            let archive = {
                let conn = Connection::open(&store).unwrap();
                let archive = repo::folders::by_role(&conn, profile.pop3, roles::ARCHIVE)
                    .unwrap()
                    .unwrap()
                    .id;
                let mut settings = repo::settings::get(&conn).unwrap();
                let access = &mut settings.agent_access;
                access.enabled = true;
                if hidden.contains(&folder) {
                    access.hidden_folders.push(archive);
                }
                if hidden.contains(&long_gone) {
                    access.hidden_folders.push(9_999);
                }
                if hidden.contains(&account) {
                    access.hidden_accounts.push(profile.pop3);
                }
                access.shown_folders = vec![9_998];
                settings.notification_tabs = vec!["other".into(), "label:9997".into()];
                repo::settings::set(&conn, &settings).unwrap();
                archive
            };
            if let Some(table) = lost {
                lose(&store, root(&store, table));
            }
            let (kept, conn) = started_over(&profile);
            let case = format!("{lost:?} {hidden:?}");
            assert_eq!(kept.agents_off, !keep_access, "{case}");
            let settings = repo::settings::get(&conn).unwrap();
            let access = settings.agent_access;
            assert_eq!(access.enabled, keep_access, "{case}");
            // A number that names no row names none that is made later.
            assert!(access.shown_folders.is_empty(), "{case}");
            assert_eq!(settings.notification_tabs, ["other"], "{case}");
            // What came through is hidden as it was, and nothing else is.
            let folder_there = hidden.contains(&folder) && lost.is_none();
            assert_eq!(
                access.hidden_folders,
                if folder_there {
                    vec![archive]
                } else {
                    Vec::new()
                },
                "{case}"
            );
            let account_there = hidden.contains(&account) && lost != Some("accounts");
            assert_eq!(
                access.hidden_accounts,
                if account_there {
                    vec![profile.pop3]
                } else {
                    Vec::new()
                },
                "{case}"
            );
            // A folder made since has the number of the one that was hidden.
            if lost == Some("folders") {
                assert!(
                    repo::folders::get(&conn, archive).unwrap().is_some(),
                    "{case}"
                );
            }
        }
    }

    #[test]
    fn agents_have_no_access_once_a_hidden_account_nothing_names_may_be_gone() {
        // (whether every account read, whether agents keep their access)
        for (accounts_read, keep_access) in [(true, true), (false, false)] {
            let profile = profile();
            let store = profile.paths.db_file();
            {
                let conn = Connection::open(&store).unwrap();
                let mut settings = repo::settings::get(&conn).unwrap();
                settings.agent_access.enabled = true;
                // No row, folder or file says that there was this account.
                settings.agent_access.hidden_accounts = vec![40];
                repo::settings::set(&conn, &settings).unwrap();
            }
            if !accounts_read {
                lose(&store, root(&store, "accounts"));
            }
            let (kept, conn) = started_over(&profile);
            assert_eq!(kept.agents_off, !keep_access, "{accounts_read}");
            let access = repo::settings::get(&conn).unwrap().agent_access;
            assert_eq!(access.enabled, keep_access, "{accounts_read}");
            // An account added from here on is not hidden for its number.
            assert_eq!(
                access.hidden_accounts,
                if accounts_read { vec![40] } else { Vec::new() },
                "{accounts_read}"
            );
        }
    }

    #[test]
    fn a_rule_ai_carries_out_that_names_a_label_that_is_gone_is_off_and_names_none() {
        use crate::models::{AiAutomationAction, AiAutomationRule};
        let rule = |id: &str, enabled: bool, actions: &[(&str, String)]| AiAutomationRule {
            id: id.into(),
            name: id.into(),
            source_prompt: String::new(),
            instruction: "It is about bulbs".into(),
            enabled,
            actions: actions
                .iter()
                .map(|(kind, value)| AiAutomationAction {
                    kind: (*kind).into(),
                    value: value.clone(),
                })
                .collect(),
        };
        // The labels that are gone: none, every one, or the second alone,
        // whose row the app's own reading refuses.
        for gone in ["none", "all", "one"] {
            let profile = profile();
            let store = profile.paths.db_file();
            let label = profile.label.to_string();
            let conn = Connection::open(&store).unwrap();
            conn.execute(
                "INSERT INTO labels (name, keyword) VALUES ('Shed', 'shed')",
                [],
            )
            .unwrap();
            let other = conn.last_insert_rowid();
            if gone == "one" {
                conn.execute("UPDATE labels SET name = x'FFFE' WHERE id = ?1", [other])
                    .unwrap();
            }
            let other = other.to_string();
            let rules = vec![
                rule(
                    "labels",
                    true,
                    &[("mark_read", String::new()), ("add_label", label.clone())],
                ),
                rule("shows", true, &[("route_to", format!("label:{label}"))]),
                rule(
                    "stars",
                    true,
                    &[("star", String::new()), ("route_to", "important".into())],
                ),
                rule("labels the other", true, &[("add_label", other.clone())]),
                // One that was off before.
                rule("unlabels", false, &[("remove_label", other.clone())]),
            ];
            let mut settings = repo::settings::get(&conn).unwrap();
            settings.ai_automation_rules = rules.clone();
            repo::settings::set(&conn, &settings).unwrap();
            drop(conn);
            if gone == "all" {
                lose(&store, root(&store, "labels"));
            }
            let (kept, conn) = started_over(&profile);
            let now = repo::settings::get(&conn).unwrap().ai_automation_rules;
            // A rule that names a label that came through is as it was,
            // whatever became of the other labels.
            let (first, first_shown, first_there) = match gone {
                "all" => ("0".to_owned(), "label:0".to_owned(), false),
                _ => (label.clone(), format!("label:{label}"), true),
            };
            let (second, second_there) = match gone {
                "none" => (other.clone(), true),
                _ => ("0".to_owned(), false),
            };
            assert_eq!(
                now,
                [
                    rule(
                        "labels",
                        first_there,
                        &[("mark_read", String::new()), ("add_label", first)],
                    ),
                    rule("shows", first_there, &[("route_to", first_shown)]),
                    rules[2].clone(),
                    rule(
                        "labels the other",
                        second_there,
                        &[("add_label", second.clone())]
                    ),
                    rule("unlabels", false, &[("remove_label", second)]),
                ],
                "{gone}"
            );
            // A rule that was off before is none that was turned off.
            let turned_off = match gone {
                "none" => 0,
                "all" => 3,
                _ => 1,
            };
            assert_eq!(kept.rules_off, turned_off, "{gone}");
        }
    }

    #[test]
    fn what_did_not_come_through_is_told_of_where_nothing_says_how_it_was() {
        let profile = profile();
        let store = profile.paths.db_file();
        {
            let conn = Connection::open(&store).unwrap();
            conn.execute("DELETE FROM device_sync", []).unwrap();
        }
        lose(&store, root(&store, "device_sync"));
        lose(&store, root(&store, "app_settings"));
        let (kept, conn) = started_over(&profile);
        assert!(kept.sync_off);
        assert!(kept.settings_reset);
        assert_eq!(repo::settings::get(&conn).unwrap().sync_interval_minutes, 5);
    }

    /// The launch after a start over, on the store and the files as the
    /// start over left them: it goes on, does what was left to it, and no
    /// message that was kept loses its file to what a launch clears away.
    #[tokio::test]
    async fn the_launch_after_goes_on_with_what_a_start_over_left() {
        for damaged in [None, Some("messages"), Some("accounts")] {
            let profile = profile();
            let store = profile.paths.db_file();
            if let Some(table) = damaged {
                lose(&store, root(&store, table));
            }
            let (kept, conn) = started_over(&profile);
            drop(conn);

            let core = crate::Core::start_mail_ui_with_credentials(
                profile.paths.clone(),
                std::sync::Arc::new(crate::credentials::DevelopmentFileCredentialStore::new(
                    profile.paths.data_dir.join("test-credentials.json"),
                )),
            )
            .await
            .unwrap_or_else(|error| panic!("{damaged:?}: {error}"));
            // What a launch sweeps behind itself has run as well.
            let (_, sweep) = core.interrupted_mail_files().await.unwrap();
            if let Some(sweep) = sweep {
                sweep.await;
            }

            let (left, files) = core
                .db
                .read(|conn| {
                    let mut statement =
                        conn.prepare("SELECT raw_path FROM messages WHERE raw_path IS NOT NULL")?;
                    let files = statement
                        .query_map([], |row| row.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok((Aftermath::left(conn)?, files))
                })
                .await
                .unwrap();
            assert_eq!(left, None, "{damaged:?}");
            assert_eq!(files.len() as u64, kept.messages, "{damaged:?}");
            for file in &files {
                assert!(Path::new(file).is_file(), "{damaged:?}: {file}");
            }
            // What a row's number named is gone, and the folders of the
            // accounts that did not read.
            assert!(!profile.sent.exists(), "{damaged:?}");
            assert_eq!(
                profile.paths.mail_dir(profile.pop3).exists(),
                damaged != Some("accounts"),
                "{damaged:?}"
            );
            // Nothing is left for the launch after that one.
            core.recover_cross_store_state().await.unwrap();
            // What was kept is still to tell, whichever launch gets to it,
            // and is told once.
            assert_eq!(
                core.started_over().await.unwrap().as_ref(),
                Some(&kept),
                "{damaged:?}"
            );
            core.start_over_told().await.unwrap();
            assert_eq!(core.started_over().await.unwrap(), None, "{damaged:?}");
        }
    }

    /// A removal that had begun before the start over is ended by the launch
    /// after, and the damaged file goes with it: it may hold that account's
    /// mail. Nothing then says that the file stays.
    #[tokio::test]
    async fn the_damaged_file_goes_with_an_account_whose_removal_the_launch_ends() {
        use crate::db::repair::{DAMAGED_FILE_KEPT_DAYS, days_left};
        let profile = profile();
        {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.execute(
                "INSERT INTO cross_store_operations (kind, account_id, created_at)
                 VALUES ('remove_account', ?1, 1)",
                [profile.pop3],
            )
            .unwrap();
        }
        let (kept, conn) = started_over(&profile);
        drop(conn);
        assert_eq!(days_left(&kept.damaged_file), Some(DAMAGED_FILE_KEPT_DAYS));

        let core = crate::Core::start_mail_ui_with_credentials(
            profile.paths.clone(),
            std::sync::Arc::new(crate::credentials::DevelopmentFileCredentialStore::new(
                profile.paths.data_dir.join("test-credentials.json"),
            )),
        )
        .await
        .unwrap();
        // The launch ends it once the keyring has answered.
        assert!(core.finish_removals().await.unwrap().is_none());
        let told = core.started_over().await.unwrap().unwrap();
        assert_eq!(told.damaged_file, kept.damaged_file);
        assert!(!told.damaged_file.exists());
        assert_eq!(days_left(&told.damaged_file), None);

        // A removal that a launch could not end takes the file with it at a
        // later one. No file is named meanwhile, so nothing says that one
        // stays.
        std::fs::write(&kept.damaged_file, b"kept").unwrap();
        core.db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO cross_store_operations (kind, account_id, created_at)
                     VALUES ('remove_account', 1, 1)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let told = core.started_over().await.unwrap().unwrap();
        assert_eq!(told.damaged_file, PathBuf::new());
        assert_eq!(days_left(&told.damaged_file), None);
    }

    /// A file that is the only copy of a message and does not read is told
    /// of, and is there after the launch after, under a name nothing takes
    /// for a file to remove.
    #[tokio::test]
    async fn mail_that_does_not_read_stays_in_its_file() {
        let profile = profile();
        // A message the account downloaded and one it sent, with nothing in
        // their files.
        let unread = [profile.downloaded[0].clone(), profile.sent.clone()];
        for file in &unread {
            std::fs::write(file, b"").unwrap();
        }
        let name = |file: &Path| file.file_name().unwrap().to_str().unwrap().to_owned();
        let (kept, conn) = started_over(&profile);
        assert_eq!((kept.messages, kept.unreadable), (2, 2));
        let mut left = Aftermath::left(&conn).unwrap().unwrap().unread_files;
        left.sort();
        let mut listed: Vec<(i64, String)> = unread
            .iter()
            .map(|file| (profile.pop3, name(file)))
            .collect();
        listed.sort();
        assert_eq!(left, listed);
        drop(conn);

        let core = crate::Core::start_mail_ui_with_credentials(
            profile.paths.clone(),
            std::sync::Arc::new(crate::credentials::DevelopmentFileCredentialStore::new(
                profile.paths.data_dir.join("test-credentials.json"),
            )),
        )
        .await
        .unwrap();
        let (_, sweep) = core.interrupted_mail_files().await.unwrap();
        if let Some(sweep) = sweep {
            sweep.await;
        }
        let left = core.db.read(|conn| Aftermath::left(conn)).await.unwrap();
        assert_eq!(left, None);
        for file in &unread {
            assert!(!file.exists(), "{}", file.display());
            let kept = file.with_file_name(format!("{}{UNREAD_SUFFIX}", name(file)));
            assert!(kept.is_file(), "{}", kept.display());
        }
        // The mail that read is where it was.
        assert!(profile.downloaded[1].is_file() && profile.saved.is_file());
    }

    #[test]
    fn what_was_kept_is_told_once() {
        let profile = profile();
        let (kept, conn) = started_over(&profile);
        assert!(MailKept::left(&conn).unwrap().is_some());
        MailKept::told(&conn).unwrap();
        assert_eq!(MailKept::left(&conn).unwrap(), None);
        // A start over of the store it made tells of itself alone.
        drop(conn);
        let (again, conn) = started_over(&profile);
        assert!(!again.sync_off && kept.sync_off);
        assert_eq!(
            MailKept::left(&conn).unwrap(),
            Some(MailKept {
                damaged_file: PathBuf::new(),
                ..again
            })
        );
        // What does not read says no more than that the store started over.
        conn.execute(
            "UPDATE app_settings SET value = 'not what was kept' WHERE key = 'start_over.kept'",
            [],
        )
        .unwrap();
        assert_eq!(MailKept::left(&conn).unwrap(), Some(MailKept::default()));
    }

    /// A store that an earlier start over made starts over before a launch
    /// has done what that one left, and before the user was told what it
    /// kept: all of that is still to do, and to tell.
    #[test]
    fn what_an_earlier_start_over_left_is_still_to_do_after_the_next() {
        let profile = profile();
        let (first, conn) = started_over(&profile);
        // It lost an account, whose sign-ins and folders are still there,
        // and a message it could not read still has the name its row gave
        // it. Nothing says that message waited to be sent this time. A
        // second file that it could not read reads now.
        let waits = profile.paths.mail_dir(1).join("31.outgoing.eml");
        std::fs::write(&waits, b"").unwrap();
        let reads_now = profile.downloaded[0].file_name().unwrap();
        let reads_now = (profile.pop3, reads_now.to_str().unwrap().to_owned());
        Aftermath {
            lost_accounts: vec![7],
            unread_files: vec![(1, "31.outgoing.eml".to_owned()), reads_now],
            calendar_accounts: true,
            ..Aftermath::left(&conn).unwrap().unwrap()
        }
        .leave(&conn)
        .unwrap();
        repo::accounts::numbers_taken_up_to(&conn, 7).unwrap();
        MailKept {
            accounts_lost: 1,
            recovered: 1,
            unsent: 1,
            unsent_gone: 2,
            scheduled: 1,
            unreadable: 2,
            rules_off: 1,
            agents_off: true,
            ..first
        }
        .leave(&conn)
        .unwrap();
        drop(conn);

        let (kept, conn) = started_over(&profile);
        let left = Aftermath::left(&conn).unwrap().unwrap();
        assert_eq!(left.lost_accounts, [7]);
        assert_eq!(left.unread_files, [(1, "31.outgoing.eml".to_owned())]);
        assert!(left.calendar_accounts && !left.files_accounts);
        assert!(waits.exists());
        // No account takes the number meanwhile.
        assert_eq!(
            count(
                &conn,
                "SELECT CAST(value AS INTEGER) FROM app_settings
                 WHERE key = 'accounts.numbers_taken'"
            ),
            7
        );
        // This one lost no account, turned nothing off and read every file
        // it looked at. What the first could not keep is told with it, less
        // the file that was read since.
        assert_eq!((kept.accounts, kept.messages), (2, 4));
        assert_eq!(
            (
                kept.accounts_lost,
                kept.unsent,
                kept.unsent_gone,
                kept.scheduled,
                kept.unreadable,
                kept.rules_off,
            ),
            (1, 1, 2, 1, 1, 1)
        );
        assert!(kept.recovered >= 1 && kept.recovered <= kept.messages);
        assert!(kept.sync_off && kept.agents_off && !kept.settings_reset);
        assert_eq!(
            MailKept::left(&conn).unwrap(),
            Some(MailKept {
                damaged_file: PathBuf::new(),
                ..kept
            })
        );
        // What the account sent is where the first start over filed it. Its
        // file as it went out is still there, and no row names that one now.
        assert!(profile.sent.exists());
        let dahlia = filed(&conn, "dahlia");
        assert_eq!((dahlia.1, dahlia.2.as_str()), (profile.pop3, "Sent"));
    }

    /// The same where the settings did not read whole, so that nothing says
    /// what the earlier start over left, or whether there was one: the most
    /// there can be is left to do.
    #[test]
    fn where_nothing_says_what_an_earlier_start_over_left_the_most_is_left_to_do() {
        let profile = profile();
        let (_, conn) = started_over(&profile);
        drop(conn);
        // The folder of an account it lost is still there, and so is a
        // message as it went out, which no row names.
        std::fs::create_dir_all(profile.paths.mail_dir(7)).unwrap();
        std::fs::write(
            profile.paths.mail_dir(1).join("31.outgoing.eml"),
            message("iris", "one@example.com"),
        )
        .unwrap();
        let store = profile.paths.db_file();
        lose(&store, root(&store, "app_settings"));

        let (kept, conn) = started_over(&profile);
        let left = Aftermath::left(&conn).unwrap().unwrap();
        assert_eq!(left.lost_accounts, [7]);
        assert!(left.calendar_accounts && left.files_accounts);
        assert_eq!(
            count(
                &conn,
                "SELECT CAST(value AS INTEGER) FROM app_settings
                 WHERE key = 'accounts.numbers_taken'"
            ),
            7 + ACCOUNTS_NOT_SEEN
        );
        // Every account read this time. The one whose folder is still there
        // may be one the earlier start over lost and never told of, so it is
        // told of now.
        assert_eq!((kept.accounts, kept.accounts_lost), (2, 1));
        // The message may be one that had waited to be sent.
        assert_eq!(kept.messages, 5);
        assert_eq!(filed(&conn, "iris").2, RECOVERED);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_removed_is_named_by_what_stops_the_launch() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(folder.path());
        let mail = paths.mail_dir(1);
        std::fs::create_dir_all(&mail).unwrap();
        let stale = mail.join("17.eml");
        std::fs::write(&stale, b"read from a server").unwrap();
        let nothing_named = HashSet::new();

        std::fs::set_permissions(&mail, std::fs::Permissions::from_mode(0o555)).unwrap();
        let stopped = forget_unnamed_mail_files(&paths, &nothing_named, &[]);
        std::fs::set_permissions(&mail, std::fs::Permissions::from_mode(0o755)).unwrap();
        match stopped {
            // Whoever may write every folder removes the file all the same.
            Ok(removed) => assert_eq!(removed, 1),
            Err(error) => {
                assert!(error.to_string().contains("17.eml"), "{error}");
                assert!(stale.exists());
                // The next launch tries again.
                assert_eq!(
                    forget_unnamed_mail_files(&paths, &nothing_named, &[]).unwrap(),
                    1
                );
            }
        }
        assert!(!stale.exists());
    }

    #[test]
    fn a_file_another_program_holds_for_a_moment_is_removed_a_little_later() {
        use std::io::ErrorKind;
        let held = |names: &[&str]| -> Vec<(PathBuf, std::io::Error)> {
            names
                .iter()
                .map(|name| (PathBuf::from(name), ErrorKind::PermissionDenied.into()))
                .collect()
        };
        // How often each was tried.
        let tried: std::cell::RefCell<HashMap<PathBuf, u32>> = Default::default();
        let remove = |file: &Path| {
            let mut tried = tried.borrow_mut();
            let tries = tried.entry(file.to_owned()).or_default();
            *tries += 1;
            match file.to_str().unwrap() {
                "let go of at once" => Ok(()),
                "let go of later" if *tries == 3 => Ok(()),
                "removed by the other program" => Err(ErrorKind::NotFound.into()),
                _ => Err(ErrorKind::ResourceBusy.into()),
            }
        };
        let no_wait = std::time::Duration::ZERO;

        // Each goes once it is let go of, and one that is gone by then is
        // none to remove.
        let all = [
            "let go of at once",
            "let go of later",
            "removed by the other program",
        ];
        assert_eq!(remove_held(held(&all), 3, no_wait, remove).unwrap(), 2);
        assert_eq!(
            all.map(|name| tried.borrow()[Path::new(name)]),
            [1, 3, 1],
            "none is tried again once it went"
        );

        // One that is still held after the last try stays, and is named
        // with what stopped it then.
        tried.borrow_mut().clear();
        let (stays, stopped) = remove_held(held(&all[..2]), 2, no_wait, remove).unwrap_err();
        assert_eq!(stays, Path::new("let go of later"));
        assert_eq!(stopped.kind(), ErrorKind::ResourceBusy);
        assert_eq!(tried.borrow()[Path::new("let go of later")], 2);

        // Where no program holds another's files, none is tried again.
        tried.borrow_mut().clear();
        let (stays, stopped) = remove_held(held(&all[1..]), 0, no_wait, remove).unwrap_err();
        assert_eq!(stays, Path::new("let go of later"));
        assert_eq!(stopped.kind(), ErrorKind::PermissionDenied);
        assert!(tried.borrow().is_empty());
        assert_eq!(remove_held(Vec::new(), 3, no_wait, remove).unwrap(), 0);
    }

    fn card(uid: &str, name: &str) -> crate::carddav::vcard::Card {
        crate::carddav::vcard::Card::parse(format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\n\
             EMAIL;TYPE=work:{uid}@example.test\r\nTEL;TYPE=cell:+1 555 0100\r\nEND:VCARD\r\n"
        ))
        .unwrap()
    }

    /// (name, revision, the account it is kept from, how many values) of
    /// each saved contact.
    fn saved_contacts(conn: &Connection) -> Vec<(String, i64, Option<String>, i64)> {
        conn.prepare(
            "SELECT name, revision, detached_from,
                    (SELECT count(*) FROM contact_values WHERE contact_id = contact_entries.id)
             FROM contact_entries ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    #[test]
    fn contacts_are_read_again_from_their_cards_and_tied_to_their_server_again() {
        let profile = profile();
        let store = profile.paths.db_file();
        const BOOK: &str = "https://dav.example.test/books/all/";
        let (book, account) = {
            let conn = Connection::open(&store).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            repo::carddav::upsert_config(
                &conn,
                &repo::carddav::CardDavConfig {
                    account_id: 1,
                    kind: crate::models::CardDavKind::Generic,
                    base_url: "https://dav.example.test/".into(),
                    username: "me".into(),
                    principal_url: None,
                    home_set_url: "https://dav.example.test/books/".into(),
                    enabled: true,
                    last_error: None,
                },
            )
            .unwrap();
            let book =
                repo::carddav::upsert_addressbook(&conn, 1, BOOK, Some("All"), false).unwrap();
            repo::carddav::apply_remote(&conn, book, "ada.vcf", Some("1"), &card("ada", "Ada"))
                .unwrap();
            repo::carddav::set_sync_state(&conn, book, Some("ctag"), Some("token"), 5).unwrap();
            // And a contact made on this device.
            repo::contact_entries::store(&conn, None, &card("ben", "Ben")).unwrap();
            // A shared mailbox's address books are someone else's, so none of
            // these contacts is kept from it.
            conn.execute(
                "INSERT INTO accounts (email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                 SELECT 'team@example.test', provider, auth_kind, username, incoming_host,
                        incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                        settings_json
                 FROM accounts WHERE id = 1",
                [],
            )
            .unwrap();
            let team = conn.last_insert_rowid();
            testutil::share_account(&conn, team);
            repo::jmap_contacts::open(&conn, team, "remote").unwrap();
            let account: String = conn
                .query_row("SELECT email FROM accounts WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .unwrap();
            (book, account)
        };
        let before = saved_contacts(&Connection::open(&store).unwrap());
        assert_eq!(
            before
                .iter()
                .map(|(name, _, kept_from, values)| (name.as_str(), kept_from.as_deref(), *values))
                .collect::<Vec<_>>(),
            [("Ada", None, 2), ("Ben", None, 2)]
        );

        // What an editor shows of each contact does not read, and neither
        // does what ties a contact to its server's card.
        lose(&store, root(&store, "contact_values"));
        lose(&store, root(&store, "carddav_objects"));
        let (_, conn) = started_over(&profile);

        // The values are there again, made from the cards, and no contact
        // counts as changed for it.
        let after = saved_contacts(&conn);
        assert_eq!(after.len(), 2);
        for (now, was) in after.iter().zip(&before) {
            assert_eq!((&now.0, now.1, now.3), (&was.0, was.1, 2));
            // Without its tie, a contact is one kept from the account that
            // has the address books.
            assert_eq!(now.2.as_deref(), Some(account.as_str()));
        }
        // The address book is read whole again, and the server's card finds
        // its contact: it is there once.
        assert_eq!(
            repo::carddav::sync_state(&conn, book).unwrap(),
            (None, None)
        );
        repo::carddav::apply_remote(&conn, book, "ada.vcf", Some("1"), &card("ada", "Ada"))
            .unwrap();
        let tied = saved_contacts(&conn);
        assert_eq!(tied.len(), 2);
        assert_eq!(tied[0].2, None);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM carddav_objects AS object
                 JOIN contact_entries AS entry ON entry.id = object.entry_id
                 WHERE entry.name = 'Ada'"
            ),
            1
        );
    }

    /// The column a server of each kind names a message by: none for the
    /// accounts that keep their mail on this device.
    fn named_by(protocol: MailProtocol) -> Option<&'static str> {
        match protocol {
            MailProtocol::Imap => Some("uid"),
            MailProtocol::Gmail => Some("gm_msgid"),
            MailProtocol::Jmap => Some("jmap_id"),
            MailProtocol::Exchange | MailProtocol::Graph => Some("ews_id"),
            MailProtocol::Pop3 | MailProtocol::Local => None,
        }
    }

    #[test]
    fn mail_a_server_names_is_not_kept_here_whatever_names_it() {
        // Graph and EWS share a column. Seed one message per distinct column.
        let names: std::collections::BTreeSet<&str> = [
            MailProtocol::Imap,
            MailProtocol::Gmail,
            MailProtocol::Jmap,
            MailProtocol::Exchange,
            MailProtocol::Graph,
            MailProtocol::Pop3,
            MailProtocol::Local,
        ]
        .into_iter()
        .filter_map(named_by)
        .collect();
        let kept_here = asides()
            .into_iter()
            .find(|aside| aside.name == KEPT_HERE)
            .unwrap();
        for name in &names {
            assert!(kept_here.columns.contains(name), "{name}");
            assert!(
                kept_here.only.unwrap().contains(&format!("{name} IS NULL")),
                "{name}"
            );
        }

        // What an account on a server sent is in a file named by its row,
        // also once the server has the message.
        let profile = profile();
        {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            let sent = |word: &str| {
                let (id, written) = keep(
                    &conn,
                    &profile.paths,
                    1,
                    1,
                    crate::mail_import::ORIGINAL_SUFFIX,
                    word,
                    "me@test.dev",
                    true,
                    false,
                );
                let file = profile
                    .paths
                    .mail_dir(1)
                    .join(format!("{id}{OUTGOING_SUFFIX}"));
                std::fs::rename(written, &file).unwrap();
                conn.execute(
                    "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                    params![id, file.to_string_lossy()],
                )
                .unwrap();
                id
            };
            for name in &names {
                let id = sent(&format!("{name}named"));
                conn.execute(
                    &format!("UPDATE messages SET {name} = 77 WHERE id = ?1"),
                    [id],
                )
                .unwrap();
            }
            // And one the server does not have yet.
            sent("waiting");
        }
        let (kept, conn) = started_over(&profile);
        assert_eq!(kept.messages, 5);
        assert_eq!(
            count(&conn, "SELECT count(*) FROM messages WHERE account_id = 1"),
            1
        );
        let waiting = filed(&conn, "waiting");
        assert_eq!((waiting.1, waiting.2.as_str()), (1, "INBOX"));
    }

    #[test]
    fn notifications_that_were_on_screen_are_kept_to_be_taken_back() {
        // (account, the number it was shown for, message, conversation, state)
        type Shown = (i64, i64, Option<i64>, Option<i64>, String);
        let profile = profile();
        let shown: Vec<i64> = {
            let conn = Connection::open(profile.paths.db_file()).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            let mail: Vec<i64> = conn
                .prepare("SELECT id FROM messages WHERE account_id = 1 ORDER BY id")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            // One is on screen, one is on its way there, and of one nobody
            // was told yet.
            let on_screen = repo::notifications::enqueue_at(&conn, mail[0], false, 10).unwrap();
            assert!(repo::notifications::try_claim(&conn, on_screen, 20).unwrap());
            assert!(repo::notifications::mark_delivered(&conn, on_screen, false, 30).unwrap());
            let on_its_way = repo::notifications::enqueue_at(&conn, mail[1], false, 10).unwrap();
            assert!(repo::notifications::try_claim(&conn, on_its_way, 20).unwrap());
            repo::notifications::enqueue_at(&conn, mail[2], false, 10).unwrap();
            vec![mail[0], mail[1]]
        };

        let (_, conn) = started_over(&profile);
        let kept: Vec<Shown> = conn
            .prepare(
                "SELECT account_id, notified_message_id, message_id, thread_id, state
                 FROM notification_outbox ORDER BY notified_message_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            kept,
            [
                (1, shown[0], None, None, "delivered".to_owned()),
                (1, shown[1], None, None, "delivered".to_owned()),
            ]
        );
        // The app takes them back as it takes back those of deleted mail.
        let stale = repo::notifications::stale(&conn, now_ms()).unwrap();
        let mut taken_back: Vec<(i64, i64)> = stale
            .messages
            .iter()
            .map(|shown| (shown.account_id, shown.message_id))
            .collect();
        taken_back.sort_unstable();
        assert_eq!(taken_back, [(1, shown[0]), (1, shown[1])]);
        // Their numbers are other messages' now, and none of their buttons
        // names one of those.
        assert_eq!(
            count(
                &conn,
                &format!(
                    "SELECT count(*) FROM messages WHERE id IN ({}, {})",
                    shown[0], shown[1]
                )
            ),
            2
        );
        for number in &shown {
            assert!(!repo::notifications::names_its_message(&conn, 1, *number).unwrap());
        }
    }

    /// The numbers it names are other mail's in the new store.
    #[test]
    fn a_message_being_written_goes_on_as_one_of_its_own() {
        let profile = profile();
        let conn = Connection::open(profile.paths.db_file()).unwrap();
        conn.execute(
            "INSERT INTO open_messages (key, account_id, message_json) VALUES ('open', ?1, ?2)",
            params![
                profile.pop3,
                r#"{"draft":{"draftId":3,"accountId":2,"to":[],"subject":"Tulips",
                    "bodyText":"About [1]","inReplyToMessageId":1,
                    "inReplyToHeader":"tulip@example.test"},
                    "missingFiles":[{"messageId":1,"headerId":"tulip@example.test",
                    "attachmentId":4,"filename":"a.pdf","size":9}]}"#
            ],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO open_message_parts (key, name, content) VALUES ('open', '[1]', 'them');
             INSERT INTO open_messages (key, account_id, saved_as)
             SELECT 'saved', account_id, 3 FROM open_messages;
             INSERT INTO open_messages (key, account_id, message_json)
             SELECT 'unread', account_id, 'no message' FROM open_messages WHERE key = 'open';",
        )
        .unwrap();
        drop(conn);

        let (_, conn) = started_over(&profile);
        let messages: Vec<(String, String)> = conn
            .prepare("SELECT key, message_json FROM open_messages ORDER BY key")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1], ("unread".into(), "no message".into()));
        let open: crate::open_messages::OpenMessage = serde_json::from_str(&messages[0].1).unwrap();
        assert_eq!(open.draft.subject, "Tulips");
        assert_eq!(open.draft.body_text, "About [1]");
        assert_eq!(open.draft.draft_id, None);
        assert_eq!(open.draft.in_reply_to_message_id, None);
        assert_eq!(
            open.draft.in_reply_to_header.as_deref(),
            Some("tulip@example.test")
        );
        let file = &open.missing_files[0];
        assert_eq!((file.message_id, file.attachment_id), (0, Some(0)));
        assert_eq!(file.header_id.as_deref(), Some("tulip@example.test"));
        assert_eq!(count(&conn, "SELECT count(*) FROM open_message_parts"), 1);
    }

    fn tables_of(conn: &Connection) -> Vec<String> {
        conn.prepare(
            "SELECT name FROM pragma_table_list
             WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    #[test]
    fn every_table_is_carried_or_left() {
        let conn = testutil::conn();
        let tables = tables_of(&conn);
        for table in &tables {
            assert!(
                CARRIED.contains(&table.as_str()) != LEFT.contains(&table.as_str()),
                "a start over has to say whether the rows of `{table}` are carried"
            );
        }
        for table in CARRIED.iter().chain(LEFT) {
            assert!(
                tables.iter().any(|there| there == table),
                "no table `{table}`"
            );
        }
        // A carried row points at carried rows alone: one that pointed at a
        // row that is left out would go with it, or point at nothing.
        for table in CARRIED {
            let mut others = conn
                .prepare("SELECT DISTINCT \"table\" FROM pragma_foreign_key_list(?1)")
                .unwrap();
            for other in others
                .query_map([table], |row| row.get::<_, String>(0))
                .unwrap()
            {
                let other = other.unwrap();
                assert!(
                    CARRIED.contains(&other.as_str()),
                    "`{table}` points at `{other}`"
                );
            }
        }
        // And every table read aside is one of them. A carried one is read
        // aside for the rows of accounts that are gone, which go from it
        // before anything is settled.
        for aside in asides() {
            assert!(
                LEFT.contains(&aside.table) || aside.table == "pop3_sync_state",
                "`{}` is read aside",
                aside.table
            );
            assert!(
                tables.iter().any(|there| there == aside.table),
                "no table `{}`",
                aside.table
            );
        }
    }

    #[test]
    fn every_column_of_an_account_and_a_folder_is_kept_or_started_over() {
        const KEPT: [(&str, &[&str]); 2] = [
            (
                "accounts",
                &[
                    "id",
                    "email",
                    "display_name",
                    "provider",
                    "auth_kind",
                    "mail_protocol",
                    "username",
                    "jmap_url",
                    "jmap_account_id",
                    "ews_url",
                    "incoming_host",
                    "incoming_port",
                    "smtp_host",
                    "smtp_port",
                    "created_at",
                    "settings_json",
                    "sort_order",
                    "avatar_url",
                    "can_create_top_level_mailbox",
                    "sync_id",
                    "jmap_max_delayed_send",
                    "name",
                ],
            ),
            (
                "folders",
                &[
                    "id",
                    "account_id",
                    "path",
                    "delimiter",
                    "role",
                    "jmap_id",
                    "ews_id",
                    "parent_id",
                    "selectable",
                    "can_create_children",
                    "can_rename",
                    "can_delete",
                    "can_add_mail",
                    "can_remove_mail",
                    "can_mark_read",
                    "can_set_keywords",
                    "moved_to_at",
                    "detected_role",
                    "role_since",
                    "noted_role",
                ],
            ),
        ];
        const STARTED_OVER: [(&str, &[&str]); 2] = [
            (
                "accounts",
                &["sync_state", "sync_error", "sync_retry_at", "caught_up_at"],
            ),
            (
                "folders",
                &[
                    "uidvalidity",
                    "uidnext",
                    "highestmodseq",
                    "last_seen_uid",
                    "backfill_cursor",
                    "backfill_done",
                    "missing_on_server",
                    "server_messages",
                    "server_unseen",
                    "server_only_unseen",
                    "sync_refused",
                    "ews_item_state",
                    "ews_listing",
                    "ews_history_from",
                ],
            ),
        ];
        let conn = testutil::conn();
        for ((table, kept), (_, started_over)) in KEPT.into_iter().zip(STARTED_OVER) {
            let columns: Vec<String> = conn
                .prepare("SELECT name FROM pragma_table_info(?1)")
                .unwrap()
                .query_map([table], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            for column in &columns {
                assert!(
                    kept.contains(&column.as_str()) != started_over.contains(&column.as_str()),
                    "a start over has to say what becomes of `{table}.{column}`"
                );
            }
            assert_eq!(columns.len(), kept.len() + started_over.len(), "{table}");
        }
        // What starts over is what `as_never_read` writes, and it leaves a
        // folder as a new one is.
        testutil::seed_account(&conn);
        conn.execute(
            "UPDATE folders SET uidvalidity = 1, uidnext = 2, highestmodseq = 3, last_seen_uid = 4,
                    backfill_cursor = 5, backfill_done = 1, missing_on_server = 1,
                    server_messages = 6, server_unseen = 7, server_only_unseen = 8,
                    sync_refused = 'no', ews_item_state = 'state', ews_listing = 1,
                    ews_history_from = 9",
            [],
        )
        .unwrap();
        as_never_read(&conn).unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, path) VALUES (2, 1, 'New')",
            [],
        )
        .unwrap();
        let started_over = STARTED_OVER[1].1.join(", ");
        let differing: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM (SELECT DISTINCT {started_over} FROM folders)"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(differing, 1);
    }
}
