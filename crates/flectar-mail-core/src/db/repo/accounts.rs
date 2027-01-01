use crate::accounts::{mailbox_key, same_mailbox};
use crate::error::Result;
use crate::models::*;
use crate::pop3::Expire;
use crate::removal_notes::IN_KEYRING;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::BTreeSet;

use super::parse_json_column;

pub const CREDENTIAL_SETUP_STATE: &str = "credential_setup";

/// Whether the account `a` is a shared mailbox, as
/// [`AccountConfig::is_shared_mailbox`] says. Others use it too, so what the
/// app does by itself to the mail of every account leaves it alone.
pub(crate) const IS_SHARED: &str =
    "(COALESCE(TRIM(json_extract(a.settings_json, '$.connection.oauthLoginEmail')), '') <> '')";

/// Whether new mail in the account `a` shows notifications and counts on the
/// app icon ([`AccountSettings::notifications`]): yes until it is turned off.
pub(crate) const NOTIFIES: &str = "COALESCE(json_extract(a.settings_json, '$.notifications'), 1)";

/// The accounts whose new mail stays quiet (see [`NOTIFIES`]).
pub fn quiet(conn: &Connection) -> Result<BTreeSet<i64>> {
    let mut stmt =
        conn.prepare_cached(&format!("SELECT a.id FROM accounts a WHERE NOT {NOTIFIES}"))?;
    let ids = stmt.query_map([], |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// Whether the account is a shared mailbox.
pub fn is_shared(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT {IS_SHARED} FROM accounts a WHERE a.id = ?1"
        ))?
        .query_row(params![id], |row| row.get(0))
        .optional()?
        .unwrap_or(false))
}

fn account_from_row(row: &Row) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get("id")?,
        email: row.get("email")?,
        display_name: row.get("display_name")?,
        name: row.get("name")?,
        avatar_url: row.get("avatar_url")?,
        provider: row.get("provider")?,
        auth_kind: row.get("auth_kind")?,
        mail_protocol: row.get("mail_protocol")?,
        sync_state: row.get("sync_state")?,
        sync_error: row.get("sync_error")?,
        sync_retry_at: row.get("sync_retry_at")?,
        can_create_top_level_mailbox: row.get::<_, i64>("can_create_top_level_mailbox")? != 0,
        server_keeps_mail_days: row.get::<_, Option<String>>("expire")?.and_then(|value| {
            match super::pop3::parse_expire(&value)? {
                Expire::Days(days) => Some(days),
                Expire::Never => None,
            }
        }),
        caught_up_at: row.get("caught_up_at")?,
        shared: row.get("shared")?,
        read_only: row.get("read_only")?,
    })
}

/// Reads accounts for [`account_from_row`], those that `rest` picks.
fn select_accounts(rest: &str) -> String {
    format!(
        "SELECT a.id, a.email, a.display_name, a.name, a.avatar_url, a.provider, a.auth_kind,
                a.mail_protocol, a.sync_state, a.sync_error, a.sync_retry_at,
                a.can_create_top_level_mailbox,
                a.caught_up_at, s.expire, {IS_SHARED} AS shared,
                COALESCE((SELECT MAX(f.can_add_mail OR f.can_remove_mail OR f.can_set_keywords) = 0
                          FROM folders f
                          WHERE f.account_id = a.id AND f.jmap_id IS NOT NULL
                            AND f.selectable = 1), 0) AS read_only
         FROM accounts a LEFT JOIN pop3_sync_state s ON s.account_id = a.id
         {rest}"
    )
}

fn config_from_row(row: &Row) -> rusqlite::Result<AccountConfig> {
    let settings_json = row.get::<_, String>("settings_json")?;
    let settings = parse_json_column(&settings_json, 14)?;
    Ok(AccountConfig {
        id: row.get("id")?,
        email: row.get("email")?,
        display_name: row.get("display_name")?,
        name: row.get("name")?,
        avatar_url: row.get("avatar_url")?,
        provider: row.get("provider")?,
        auth_kind: row.get("auth_kind")?,
        mail_protocol: row.get("mail_protocol")?,
        username: row.get("username")?,
        jmap_url: row.get("jmap_url")?,
        jmap_account_id: row.get("jmap_account_id")?,
        ews_url: row.get("ews_url")?,
        incoming_host: row.get("incoming_host")?,
        incoming_port: row.get("incoming_port")?,
        smtp_host: row.get("smtp_host")?,
        smtp_port: row.get("smtp_port")?,
        settings,
    })
}

pub fn list(conn: &Connection) -> Result<Vec<Account>> {
    let mut stmt = conn.prepare(&select_accounts(
        "WHERE a.sync_state <> ?1 AND a.mail_protocol <> 'local' ORDER BY a.sort_order, a.id",
    ))?;
    let rows = stmt
        .query_map(params![CREDENTIAL_SETUP_STATE], account_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn list_configs(conn: &Connection) -> Result<Vec<AccountConfig>> {
    let mut stmt = conn.prepare(
        "SELECT id, email, display_name, name, avatar_url, provider, auth_kind,
                mail_protocol, username, jmap_url, jmap_account_id, ews_url, incoming_host,
                incoming_port, smtp_host, smtp_port, settings_json
         FROM accounts
         WHERE sync_state <> ?1 AND mail_protocol <> 'local'
         ORDER BY sort_order, id",
    )?;
    let rows = stmt
        .query_map(params![CREDENTIAL_SETUP_STATE], config_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The accounts with a server, in their order, each with its sync state.
pub fn sync_states(conn: &Connection) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, sync_state FROM accounts
         WHERE sync_state <> ?1 AND mail_protocol <> 'local'
         ORDER BY sort_order, id",
    )?;
    let rows = stmt
        .query_map(params![CREDENTIAL_SETUP_STATE], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// When the account was added to this device.
pub fn created_at(conn: &Connection, id: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT created_at FROM accounts WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )?)
}

pub fn get_config(conn: &Connection, id: i64) -> Result<Option<AccountConfig>> {
    let mut stmt = conn.prepare(
        "SELECT id, email, display_name, name, avatar_url, provider, auth_kind,
                mail_protocol, username, jmap_url, jmap_account_id, ews_url, incoming_host,
                incoming_port, smtp_host, smtp_port, settings_json
         FROM accounts WHERE id = ?1 AND mail_protocol <> 'local'",
    )?;
    Ok(stmt.query_row(params![id], config_from_row).optional()?)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Account>> {
    let mut stmt = conn.prepare(&select_accounts(
        "WHERE a.id = ?1 AND a.mail_protocol <> 'local'",
    ))?;
    Ok(stmt.query_row(params![id], account_from_row).optional()?)
}

/// The account whose address belongs to the same mailbox as `email`, in any
/// spelling (see [`mailbox_key`]). An account stored with exactly this
/// address wins over another spelling of it.
pub fn find_by_mailbox(conn: &Connection, email: &str) -> Result<Option<Account>> {
    let email = email.trim();
    let key = mailbox_key(email);
    let mut statement =
        conn.prepare("SELECT id, email FROM accounts WHERE mail_protocol <> 'local' ORDER BY id")?;
    let accounts = statement
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let id = accounts
        .iter()
        .find(|(_, stored)| stored.eq_ignore_ascii_case(email))
        .or_else(|| {
            accounts
                .iter()
                .find(|(_, stored)| mailbox_key(stored) == key)
        })
        .map(|(id, _)| *id);
    match id {
        Some(id) => get(conn, id),
        None => Ok(None),
    }
}

/// The account whose sign-in `config` uses: its own, or for a shared
/// mailbox, the account it was added from. That account keeps the only
/// tokens, refreshed for both, or for JMAP the only password.
pub fn token_owner(conn: &Connection, config: &AccountConfig) -> Result<i64> {
    Ok(sign_in_owner(conn, config)?.map_or(config.id, |owner| owner.id))
}

/// For a shared mailbox, the account whose sign-in opens it, or `None` for
/// any other account.
pub fn sign_in_owner(conn: &Connection, config: &AccountConfig) -> Result<Option<AccountConfig>> {
    let Some(owner) = config.shared_mailbox_owner() else {
        return Ok(None);
    };
    let kind = if config.mail_protocol == MailProtocol::Jmap {
        "JMAP"
    } else {
        "Outlook"
    };
    list_configs(conn)?
        .into_iter()
        .find(|account| account.opens_shared_mailbox(config))
        .map(Some)
        .ok_or_else(|| {
            crate::error::CoreError::Other(format!(
                "{} opens with the {kind} account {owner}, which isn't on this device. Add {owner} to open it.",
                config.email
            ))
        })
}

/// The shared mailboxes added from the account `owner`, which open with its
/// sign-in, in the order of the account list.
pub fn shared_mailboxes_of(conn: &Connection, owner: &AccountConfig) -> Result<Vec<AccountConfig>> {
    Ok(list_configs(conn)?
        .into_iter()
        .filter(|account| owner.opens_shared_mailbox(account))
        .collect())
}

/// The protocol of any account, including the one holding mail kept on
/// this device, which the other functions here leave out: it has no address,
/// server, or settings.
pub fn protocol(conn: &Connection, id: i64) -> Result<Option<MailProtocol>> {
    Ok(conn
        .query_row(
            "SELECT mail_protocol FROM accounts WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn credential_setup_ids(conn: &Connection) -> Result<Vec<i64>> {
    let mut statement =
        conn.prepare("SELECT id FROM accounts WHERE sync_state = ?1 ORDER BY id")?;
    Ok(statement
        .query_map(params![CREDENTIAL_SETUP_STATE], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub struct NewAccount<'a> {
    pub email: &'a str,
    pub display_name: Option<&'a str>,
    pub avatar_url: Option<&'a str>,
    pub provider: Provider,
    pub auth_kind: AuthKind,
    pub mail_protocol: MailProtocol,
    pub username: &'a str,
    pub jmap_url: &'a str,
    pub jmap_account_id: Option<&'a str>,
    pub ews_url: &'a str,
    pub incoming_host: &'a str,
    pub incoming_port: u16,
    pub smtp_host: &'a str,
    pub smtp_port: u16,
}

/// The key in `app_settings` of the highest number of an account that a
/// start over could not keep (`crate::start_over`).
pub(crate) const NUMBERS_TAKEN: &str = "accounts.numbers_taken";

/// The number a new account gets: the one above every account's, as SQLite
/// would give it, above every number of an account that a start over could
/// not keep, above that of every account whose removal has not come to its
/// end, and above every number that the keyring may still hold something of
/// (`crate::removal_notes`). What such an account left outside the store is named by its
/// number until a launch has removed it, and what is left to do of a removal
/// is done to whatever account has the number then.
pub(super) fn next_id(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT MAX(COALESCE((SELECT MAX(id) FROM accounts), 0),
                    COALESCE((SELECT CAST(value AS INTEGER) FROM app_settings
                              WHERE key = ?1), 0),
                    COALESCE((SELECT MAX(account_id) FROM cross_store_operations
                              WHERE kind = 'remove_account'), 0),
                    COALESCE((SELECT MAX(CAST(substr(key, length(?2) + 1) AS INTEGER))
                              FROM app_settings
                              WHERE substr(key, 1, length(?2)) = ?2), 0)) + 1",
        [NUMBERS_TAKEN, IN_KEYRING],
        |row| row.get(0),
    )?)
}

/// No new account gets a number up to `number` from now on.
pub(crate) fn numbers_taken_up_to(conn: &Connection, number: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value
         WHERE CAST(excluded.value AS INTEGER) > CAST(app_settings.value AS INTEGER)",
        params![NUMBERS_TAKEN, number.to_string()],
    )?;
    Ok(())
}

pub fn insert(conn: &Connection, a: &NewAccount, settings: &AccountSettings) -> Result<i64> {
    insert_with_sync_state(conn, a, settings, "idle")
}

pub fn insert_with_sync_state(
    conn: &Connection,
    a: &NewAccount,
    settings: &AccountSettings,
    sync_state: &str,
) -> Result<i64> {
    let settings_json = serde_json::to_string(settings)?;
    // JMAP advertises top-level mailbox rights during discovery; until then
    // the UI must not offer a mutation the server may reject. Other
    // protocols validate the operation when it is attempted.
    let can_create_top_level_mailbox = match a.mail_protocol {
        MailProtocol::Gmail
        | MailProtocol::Imap
        | MailProtocol::Pop3
        | MailProtocol::Exchange
        | MailProtocol::Graph => true,
        MailProtocol::Jmap => false,
        MailProtocol::Local => {
            return Err(crate::error::CoreError::Other(
                "mail kept on this device has no account settings".into(),
            ));
        }
    };
    let id = next_id(conn)?;
    conn.execute(
        "INSERT INTO accounts (email, display_name, avatar_url, provider, auth_kind, mail_protocol, username,
                               jmap_url, jmap_account_id, ews_url,
                               incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                               sort_order, settings_json, sync_state,
                               can_create_top_level_mailbox, id)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,
                 COALESCE((SELECT MAX(sort_order) + 1 FROM accounts), 0), ?16, ?17, ?18, ?19)",
        params![
            a.email,
            a.display_name,
            a.avatar_url,
            a.provider,
            a.auth_kind,
            a.mail_protocol,
            a.username,
            a.jmap_url,
            a.jmap_account_id,
            a.ews_url,
            a.incoming_host,
            a.incoming_port,
            a.smtp_host,
            a.smtp_port,
            now_ms(),
            settings_json,
            sync_state,
            can_create_top_level_mailbox,
            id,
        ],
    )?;
    let account_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO sender_identities (
           account_id,email,display_name,is_primary,is_provider_default,
           verification_status,last_synced_at
         ) VALUES (?1,?2,?3,1,1,'accepted',?4)",
        params![account_id, a.email, a.display_name, now_ms()],
    )?;
    match a.mail_protocol {
        MailProtocol::Pop3 => super::pop3::create_account_state(conn, account_id)?,
        // Folders come from the server.
        MailProtocol::Gmail
        | MailProtocol::Imap
        | MailProtocol::Jmap
        | MailProtocol::Exchange
        | MailProtocol::Graph => {}
        MailProtocol::Local => unreachable!("refused above"),
    }
    Ok(account_id)
}

pub fn set_settings(conn: &Connection, id: i64, settings: &AccountSettings) -> Result<()> {
    let settings_json = serde_json::to_string(settings)?;
    let changed = conn.execute(
        "UPDATE accounts SET settings_json = ?2 WHERE id = ?1",
        params![id, settings_json],
    )?;
    if changed == 0 {
        return Err(crate::error::CoreError::NotFound(format!("account {id}")));
    }
    Ok(())
}

/// Give an account the name lists of accounts show for it, or take its name
/// away with `None`. See [`Account::name`].
pub fn set_name(conn: &Connection, id: i64, name: Option<&str>) -> Result<()> {
    let changed = conn.execute(
        "UPDATE accounts SET name = ?2 WHERE id = ?1 AND mail_protocol <> 'local'",
        params![id, name],
    )?;
    if changed == 0 {
        return Err(crate::error::CoreError::NotFound(format!("account {id}")));
    }
    Ok(())
}

/// Store how a password account connects from now on. Returns its sends that
/// were under way and may have gone out.
pub fn update_password(conn: &Connection, id: i64, a: &NewAccount) -> Result<Vec<i64>> {
    let (old_protocol, old_jmap_url, old_jmap_account_id, old_outgoing, old_incoming_host): (
        MailProtocol,
        String,
        Option<String>,
        (String, u16, String),
        String,
    ) = conn.query_row(
        "SELECT mail_protocol,jmap_url,jmap_account_id,smtp_host,smtp_port,username,incoming_host
         FROM accounts WHERE id=?1",
        params![id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                (row.get(3)?, row.get(4)?, row.get(5)?),
                row.get(6)?,
            ))
        },
    )?;
    // POP3 mail exists only on this device, so it can't move to or from a
    // protocol that keeps mail on the server.
    if (old_protocol == MailProtocol::Pop3) != (a.mail_protocol == MailProtocol::Pop3) {
        return Err(crate::error::CoreError::Other(
            "an account can't switch between POP3 and IMAP or JMAP".into(),
        ));
    }
    // Nothing matches the mail of an Exchange account with the same mail
    // read another way yet (#809).
    if (old_protocol == MailProtocol::Exchange) != (a.mail_protocol == MailProtocol::Exchange) {
        return Err(crate::error::CoreError::Other(
            "an account can't switch between Exchange and other protocols yet".into(),
        ));
    }
    if (old_protocol == MailProtocol::Graph) != (a.mail_protocol == MailProtocol::Graph) {
        return Err(crate::error::CoreError::Other(
            "an account can't switch between Microsoft Graph and other protocols".into(),
        ));
    }
    let jmap_identity_changed = (old_protocol == MailProtocol::Jmap
        || a.mail_protocol == MailProtocol::Jmap)
        && (old_protocol != a.mail_protocol
            || old_jmap_url != a.jmap_url
            || old_jmap_account_id.as_deref() != a.jmap_account_id);
    // Addresses the user declared stay while the same server judges them:
    // re-entering a password (as every imported account must) is not a
    // reason to forget them. A JMAP server only allows those under its own
    // wildcard identities, so a new identity source drops them.
    let keep_manual = !jmap_identity_changed;
    let outgoing_changed = (
        old_outgoing.0.as_str(),
        old_outgoing.1,
        old_outgoing.2.as_str(),
    ) != (a.smtp_host, a.smtp_port, a.username);
    let opened = match get_config(conn, id)? {
        Some(config) => shared_mailboxes_of(conn, &config)?,
        None => Vec::new(),
    };
    // The caller has stopped the account workers, and those of the shared
    // mailboxes it opens, before this transaction. A submission that was
    // interrupted at that instant is inherently uncertain and must never be
    // replayed automatically. Other same-account operations are safe to
    // release back to the durable queue.
    let mut uncertain = Vec::new();
    for account_id in std::iter::once(id).chain(opened.iter().map(|mailbox| mailbox.id)) {
        uncertain.extend(super::actions::end_sends_elsewhere(conn, account_id)?);
        conn.execute(
            "UPDATE pending_actions SET state='pending',not_before=?2
             WHERE account_id=?1 AND kind<>'send' AND state='inflight'",
            params![account_id, now_ms()],
        )?;
    }
    conn.execute(
        "UPDATE accounts SET email = ?2, display_name = COALESCE(?3, display_name),
                avatar_url = ?4, provider = ?5,
                auth_kind = ?6, mail_protocol = ?7, username = ?8,
                jmap_url = ?9, jmap_account_id = ?10, ews_url = ?11, incoming_host = ?12,
                incoming_port = ?13, smtp_host = ?14, smtp_port = ?15, sync_state = 'idle',
                sync_error = NULL
         WHERE id = ?1",
        params![
            id,
            a.email,
            a.display_name,
            a.avatar_url,
            a.provider,
            a.auth_kind,
            a.mail_protocol,
            a.username,
            a.jmap_url,
            a.jmap_account_id,
            a.ews_url,
            a.incoming_host,
            a.incoming_port,
            a.smtp_host,
            a.smtp_port,
        ],
    )?;
    // A password-account edit invalidates any provider aliases discovered for
    // the old connection. Seed the new authenticated address after the
    // account row itself has been accepted (for example, by its UNIQUE email
    // constraint), so a rejected edit cannot leave mismatched identities.
    conn.execute(
        "DELETE FROM sender_identities WHERE account_id=?1 AND (source<>'manual' OR ?2=0)",
        params![id, keep_manual],
    )?;
    if outgoing_changed {
        // What the old outgoing server did with an address says nothing
        // about the new one.
        conn.execute(
            "UPDATE sender_identities SET delivery_status='unknown',delivery_error=NULL
             WHERE account_id=?1",
            params![id],
        )?;
    }
    conn.execute(
        "INSERT INTO sender_identities (
           account_id,email,display_name,is_primary,is_provider_default,
           verification_status,last_synced_at
         ) VALUES (?1,?2,(SELECT display_name FROM accounts WHERE id=?1),1,1,'accepted',?3)
         ON CONFLICT(account_id,email) DO UPDATE SET
           display_name=excluded.display_name,is_primary=1,is_provider_default=1,
           verification_status='accepted',source='provider'",
        params![id, a.email, now_ms()],
    )?;
    // UIDLs only identify messages on the server and mailbox that issued
    // them.
    if a.mail_protocol == MailProtocol::Pop3
        && (!old_incoming_host.eq_ignore_ascii_case(a.incoming_host)
            || old_outgoing.2 != a.username)
    {
        super::pop3::forget_server(conn, id)?;
    }
    let imap_identity_changed = a.mail_protocol == MailProtocol::Imap
        && (old_protocol != MailProtocol::Imap
            || !old_incoming_host.eq_ignore_ascii_case(a.incoming_host)
            || old_outgoing.2 != a.username);
    // Mail from the previous server or protocol keeps its local state and
    // waits to be matched by Message-ID with its copy on the new server; what
    // isn't there goes once the new server's mail has been gone through. This
    // runs before the identities below are forgotten: they tell the mail that
    // came from a server apart from the sent mail only this device holds.
    if imap_identity_changed || jmap_identity_changed {
        super::messages::await_relink(conn, id, None)?;
        // That the old server can't delete single messages says nothing of
        // the new one (`cleanup::keeps_old_mail`).
        conn.execute(
            "DELETE FROM pending_actions
             WHERE account_id=?1 AND kind='delete_permanently' AND state='failed'",
            params![id],
        )?;
    }
    // UIDs only identify messages on the IMAP server that issued them.
    // Sending, and filing what was sent, don't depend on the old server, so
    // they stay queued.
    if imap_identity_changed {
        conn.execute(
            "UPDATE pending_actions
             SET state='cancelled',finished_at=?2,
                 last_error='remote mail account changed before this action completed'
             WHERE account_id=?1 AND state IN ('pending','inflight')
               AND kind NOT IN ('send','append_sent')",
            params![id, now_ms()],
        )?;
        conn.execute(
            "UPDATE folders SET uidvalidity=NULL, uidnext=NULL, highestmodseq=NULL,
                    last_seen_uid=0, backfill_cursor=NULL, backfill_done=0
             WHERE account_id=?1",
            params![id],
        )?;
        conn.execute("DELETE FROM sync_failures WHERE account_id=?1", params![id])?;
    } else if a.mail_protocol != MailProtocol::Imap {
        // Only an IMAP server leaves folders out of its list.
        conn.execute(
            "UPDATE folders SET missing_on_server=0
             WHERE account_id=?1 AND missing_on_server=1",
            params![id],
        )?;
    }
    let stays_jmap = old_protocol == MailProtocol::Jmap && a.mail_protocol == MailProtocol::Jmap;
    if jmap_identity_changed {
        forget_jmap_server(conn, id, stays_jmap)?;
        // The old server's contacts stay on this device.
        super::jmap_contacts::keep_contacts(conn, id)?;
    }
    // The shared mailboxes it opens move to another server with it, but
    // their contacts are someone else's.
    if stays_jmap && old_jmap_url != a.jmap_url {
        for mailbox in opened {
            super::messages::await_relink(conn, mailbox.id, None)?;
            forget_jmap_server(conn, mailbox.id, true)?;
            super::jmap_contacts::forget(conn, mailbox.id)?;
            super::jmap_contacts::set_available(conn, mailbox.id, false)?;
        }
    } else if stays_jmap && (jmap_identity_changed || old_outgoing.2 != a.username) {
        for mailbox in opened {
            super::jmap_contacts::list_again(conn, mailbox.id)?;
        }
    }
    Ok(uncertain)
}

/// Forgets what the JMAP server that account `id` read until now called its
/// mail, and in its folders too when it reads another one, `stays_jmap`. The
/// changes queued for the old server are dropped, and sync starts over.
fn forget_jmap_server(conn: &Connection, id: i64, stays_jmap: bool) -> Result<()> {
    conn.execute(
        "UPDATE pending_actions
         SET state='cancelled',finished_at=?2,
             last_error='remote mail account changed before this action completed'
         WHERE account_id=?1 AND state IN ('pending','inflight')",
        params![id, now_ms()],
    )?;
    conn.execute(
        "DELETE FROM jmap_sync_state WHERE account_id=?1",
        params![id],
    )?;
    conn.execute(
        "DELETE FROM jmap_full_sync_stored WHERE account_id=?1",
        params![id],
    )?;
    conn.execute(
        "UPDATE messages SET jmap_id=NULL,jmap_blob_id=NULL WHERE account_id=?1",
        params![id],
    )?;
    conn.execute(
        "UPDATE threads SET jmap_id=NULL WHERE account_id=?1",
        params![id],
    )?;
    if stays_jmap {
        conn.execute(
            &format!(
                "UPDATE folders SET {} WHERE account_id=?1",
                super::folders::OFF_SERVER
            ),
            params![id],
        )?;
    }
    Ok(())
}

pub fn update_oauth_identity(
    conn: &Connection,
    id: i64,
    display_name: Option<&str>,
    avatar_url: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE accounts
         SET display_name = COALESCE(?2, display_name),
             avatar_url = COALESCE(?3, avatar_url)
         WHERE id = ?1",
        params![id, display_name, avatar_url],
    )?;
    Ok(())
}

/// Keeps the tenant a Microsoft account signed in from, when its sign-in
/// named one; see [`AccountSettings::microsoft_tenant`].
pub fn set_microsoft_tenant(conn: &Connection, id: i64, tenant: Option<&str>) -> Result<()> {
    let Some(tenant) = tenant else {
        return Ok(());
    };
    let Some(mut config) = get_config(conn, id)? else {
        return Ok(());
    };
    if config.settings.microsoft_tenant.as_deref() == Some(tenant) {
        return Ok(());
    }
    // Permission to send searches to one organization never carries over.
    config.settings.company_directory = false;
    config.settings.microsoft_tenant = Some(tenant.to_owned());
    set_settings(conn, id, &config.settings)
}

/// Stores the spelling of an OAuth account's address that its provider
/// signed in with, such as Gmail's dotted form of an imported login. The
/// account signs in as that address, and its own sender identity, default
/// sender and drafts move to it. Fails when another account already has the
/// mailbox.
pub fn set_signed_in_address(conn: &Connection, id: i64, email: &str) -> Result<()> {
    let mut config = get_config(conn, id)?
        .ok_or_else(|| crate::error::CoreError::NotFound(format!("account {id}")))?;
    let previous = std::mem::replace(&mut config.email, email.to_owned());
    if previous == email {
        return Ok(());
    }
    if !same_mailbox(&previous, email) {
        return Err(crate::error::CoreError::Auth(format!(
            "{email} is a different mailbox than {previous}"
        )));
    }
    let mut statement =
        conn.prepare("SELECT email FROM accounts WHERE id <> ?1 AND mail_protocol <> 'local'")?;
    let others = statement
        .query_map(params![id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if let Some(other) = others.iter().find(|other| same_mailbox(other, email)) {
        return Err(crate::error::CoreError::Other(format!(
            "{other} is already added as another account"
        )));
    }

    conn.execute(
        "UPDATE accounts SET email = ?2, username = ?2 WHERE id = ?1",
        params![id, email],
    )?;
    // The identity keeps its settings under the new spelling, unless the
    // provider already listed that spelling.
    conn.execute(
        "UPDATE OR IGNORE sender_identities SET email = ?3 WHERE account_id = ?1 AND email = ?2",
        params![id, previous, email],
    )?;
    conn.execute(
        "DELETE FROM sender_identities WHERE account_id = ?1 AND email = ?2 AND email <> ?3",
        params![id, previous, email],
    )?;
    super::sender_identities::ensure_primary(conn, &config)?;
    if config
        .settings
        .default_sender_email
        .as_deref()
        .is_some_and(|sender| sender.eq_ignore_ascii_case(&previous))
    {
        config.settings.default_sender_email = Some(email.to_owned());
        set_settings(conn, id, &config.settings)?;
    }
    // Sending checks the From address of a draft against the identities.
    conn.execute(
        "UPDATE messages SET from_addr = ?3
         WHERE account_id = ?1 AND is_draft = 1 AND from_addr = ?2 COLLATE NOCASE",
        params![id, previous, email],
    )?;
    Ok(())
}

/// Gives a shared mailbox the `address` it sends from now, in place of its
/// account's name on the server or the address it had.
pub fn set_shared_address(conn: &Connection, id: i64, address: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM sender_identities
         WHERE account_id = ?1 AND email = (SELECT email FROM accounts WHERE id = ?1)",
        params![id],
    )?;
    conn.execute(
        "UPDATE accounts SET email = ?2 WHERE id = ?1",
        params![id, address],
    )?;
    Ok(())
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    // Search entries don't cascade.
    conn.execute(
        "DELETE FROM messages_fts
         WHERE rowid IN (SELECT id FROM messages WHERE account_id = ?1)",
        params![id],
    )?;
    // Its address books go with it, and their contacts stay on this device,
    // unless they are a shared mailbox's, which are someone else's. An account
    // that doesn't read, as one a start over removes, isn't known to be one.
    super::carddav::note_kept_contacts(conn, id)?;
    if is_shared(conn, id).unwrap_or(false) {
        super::jmap_contacts::forget(conn, id)?;
    } else {
        super::jmap_contacts::note_kept_contacts(conn, id)?;
    }
    super::graph_sends::forget(conn, id)?;
    // What the user's other devices scheduled in it still goes out from them.
    crate::device_sync::forget_sends_of_others(conn, id)?;
    conn.execute("DELETE FROM accounts WHERE id = ?1", params![id])?;
    crate::open_messages::forget_parts_without_message(conn)?;
    Ok(())
}

pub fn set_sync_state(conn: &Connection, id: i64, state: &str) -> Result<()> {
    set_sync_state_with_error(conn, id, state, None)
}

pub fn set_sync_state_with_error(
    conn: &Connection,
    id: i64,
    state: &str,
    error: Option<&str>,
) -> Result<()> {
    update_sync_state_with_error(conn, id, state, error, None)?;
    Ok(())
}

/// Where the account's sync stands.
pub fn sync_state(conn: &Connection, id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT sync_state FROM accounts WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Persist a state transition and report whether the observable state changed.
/// The null-safe comparison prevents tight sync follow-up loops from flooding
/// UI subscribers with duplicate events.
pub fn update_sync_state_with_error(
    conn: &Connection,
    id: i64,
    state: &str,
    error: Option<&str>,
    retry_at: Option<i64>,
) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE accounts SET sync_state = ?2, sync_error = ?3, sync_retry_at = ?4
         WHERE id = ?1
           AND (sync_state IS NOT ?2 OR sync_error IS NOT ?3 OR sync_retry_at IS NOT ?4)",
        params![id, state, error, retry_at],
    )? != 0)
}

/// Note that a sync of the account that started at `started` stored all the
/// mail its Inbox had by then.
pub fn set_caught_up(conn: &Connection, id: i64, started: i64) -> Result<()> {
    conn.execute(
        "UPDATE accounts SET caught_up_at = ?2 WHERE id = ?1",
        params![id, started],
    )?;
    Ok(())
}

/// When each account's last complete sync started, for the accounts that
/// have had one.
pub fn caught_up(conn: &Connection) -> Result<std::collections::BTreeMap<i64, i64>> {
    let mut statement =
        conn.prepare("SELECT id, caught_up_at FROM accounts WHERE caught_up_at IS NOT NULL")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Move one account before or after another and compact the persisted order.
/// A complete rewrite keeps ordering deterministic after any number of moves
/// and avoids fragile fractional positions.
pub fn reorder(conn: &mut Connection, source_id: i64, target_id: i64, after: bool) -> Result<()> {
    if source_id == target_id {
        return Ok(());
    }
    let mut ids = {
        let mut stmt = conn.prepare(
            "SELECT id FROM accounts WHERE mail_protocol <> 'local' ORDER BY sort_order, id",
        )?;
        stmt.query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let source_index = ids
        .iter()
        .position(|id| *id == source_id)
        .ok_or_else(|| crate::error::CoreError::NotFound("source account".into()))?;
    ids.remove(source_index);
    let target_index = ids
        .iter()
        .position(|id| *id == target_id)
        .ok_or_else(|| crate::error::CoreError::NotFound("target account".into()))?;
    ids.insert(target_index + usize::from(after), source_id);

    let tx = conn.transaction()?;
    for (position, account_id) in ids.into_iter().enumerate() {
        tx.execute(
            "UPDATE accounts SET sort_order = ?2 WHERE id = ?1",
            params![account_id, position as i64],
        )?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::account_settings as settings;

    #[test]
    fn no_account_gets_a_number_the_keyring_may_hold_something_of() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        assert_eq!(next_id(&conn).unwrap(), 2);
        // The app's own passwords are noted under 0.
        for (number, next) in [(0, 2), (5, 6)] {
            conn.execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, '{}')",
                [format!("{IN_KEYRING}{number}")],
            )
            .unwrap();
            assert_eq!(next_id(&conn).unwrap(), next, "{number}");
        }
    }

    #[test]
    fn deleting_an_account_drops_its_search_entries() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (_, message_id) =
            crate::db::testutil::seed_message(&conn, "sender@test.dev", "leftover", false);
        super::super::search::index_message(&conn, message_id).unwrap();

        delete(&conn, 1).unwrap();

        let entries: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'leftover'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(entries, 0);
    }

    #[test]
    fn a_shared_mailbox_is_read_only_while_no_folder_lets_mail_change() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let kind = || {
            let account = get(&conn, 1).unwrap().unwrap();
            let listed = &list(&conn).unwrap()[0];
            assert_eq!(
                (listed.shared, listed.read_only),
                (account.shared, account.read_only)
            );
            (account.shared, account.read_only)
        };
        assert_eq!(kind(), (false, false));

        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap',
                 settings_json = json_set(settings_json, '$.connection.oauthLoginEmail', 'me@test.dev');
             INSERT INTO folders (id, account_id, path) VALUES (2, 1, 'Projects');
             UPDATE folders SET can_add_mail = 0, can_remove_mail = 0, can_set_keywords = 0;",
        )
        .unwrap();
        assert_eq!(kind(), (true, false), "its folders aren't known yet");
        conn.execute("UPDATE folders SET jmap_id = 'folder-' || id", [])
            .unwrap();
        assert_eq!(kind(), (true, true), "marking read is still allowed");
        for right in ["can_add_mail", "can_remove_mail", "can_set_keywords"] {
            let allow = |allowed: bool| {
                conn.execute(
                    &format!("UPDATE folders SET {right} = ?1 WHERE id = 2"),
                    params![allowed],
                )
                .unwrap();
            };
            allow(true);
            assert_eq!(kind(), (true, false), "{right}");
            allow(false);
        }
    }

    #[test]
    fn password_edits_keep_declared_identities_and_the_display_name() {
        let conn = crate::db::testutil::conn();
        let account = NewAccount {
            email: "me@test.dev",
            display_name: Some("Me Myself"),
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: "me",
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "imap.test.dev",
            incoming_port: 993,
            smtp_host: "smtp.test.dev",
            smtp_port: 465,
        };
        let id = insert_with_sync_state(&conn, &account, &settings(), "needs_reauth").unwrap();
        let identity = |email: &str, source| SenderIdentity {
            account_id: id,
            email: email.into(),
            display_name: None,
            reply_to_email: None,
            is_primary: false,
            is_provider_default: false,
            verification_status: "accepted".into(),
            last_synced_at: 0,
            source,
            delivery_status: Default::default(),
            delivery_error: None,
            bcc: Vec::new(),
        };
        super::super::sender_identities::save_manual(
            &conn,
            &identity("alias@test.dev", SenderIdentitySource::Manual),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sender_identities (account_id,email,is_primary,is_provider_default,
               verification_status,last_synced_at,source)
             VALUES (?1,'discovered@test.dev',0,0,'accepted',0,'provider')",
            params![id],
        )
        .unwrap();

        // The account editor sends no display name when the user signs in.
        update_password(
            &conn,
            id,
            &NewAccount {
                display_name: None,
                ..account
            },
        )
        .unwrap();

        assert_eq!(
            get(&conn, id).unwrap().unwrap().display_name.as_deref(),
            Some("Me Myself")
        );
        let identities = super::super::sender_identities::list(&conn, id).unwrap();
        let emails = identities
            .iter()
            .map(|identity| identity.email.as_str())
            .collect::<Vec<_>>();
        assert_eq!(emails, ["me@test.dev", "alias@test.dev"]);
        assert!(identities[0].is_primary);
        assert_eq!(identities[0].display_name.as_deref(), Some("Me Myself"));
    }

    #[test]
    fn password_edits_reassess_declared_identities_for_a_new_server() {
        let conn = crate::db::testutil::conn();
        let account = NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: "me",
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "imap.test.dev",
            incoming_port: 993,
            smtp_host: "smtp.test.dev",
            smtp_port: 465,
        };
        let id = insert(&conn, &account, &settings()).unwrap();
        super::super::sender_identities::save_manual(
            &conn,
            &SenderIdentity {
                account_id: id,
                email: "alias@test.dev".into(),
                display_name: None,
                reply_to_email: None,
                is_primary: false,
                is_provider_default: false,
                verification_status: "accepted".into(),
                last_synced_at: 0,
                source: SenderIdentitySource::Manual,
                delivery_status: Default::default(),
                delivery_error: None,
                bcc: Vec::new(),
            },
        )
        .unwrap();
        super::super::sender_identities::record_delivery(
            &conn,
            id,
            "alias@test.dev",
            SenderDeliveryStatus::Rejected,
            Some("550 sender not allowed"),
        )
        .unwrap();

        // The new outgoing server has not refused the alias yet.
        let moved = NewAccount {
            smtp_host: "mail.test.dev",
            ..account
        };
        update_password(&conn, id, &moved).unwrap();
        let identities = super::super::sender_identities::list(&conn, id).unwrap();
        let alias = identities
            .iter()
            .find(|identity| identity.email == "alias@test.dev")
            .unwrap();
        assert_eq!(alias.delivery_status, SenderDeliveryStatus::Unknown);
        assert_eq!(alias.delivery_error, None);

        // A JMAP server only allows the addresses it grants.
        update_password(
            &conn,
            id,
            &NewAccount {
                mail_protocol: MailProtocol::Jmap,
                jmap_url: "https://jmap.test.dev/.well-known/jmap",
                ..moved
            },
        )
        .unwrap();
        let identities = super::super::sender_identities::list(&conn, id).unwrap();
        let emails = identities
            .iter()
            .map(|identity| identity.email.as_str())
            .collect::<Vec<_>>();
        assert_eq!(emails, ["me@test.dev"]);
    }

    #[test]
    fn find_by_mailbox_is_case_insensitive_and_update_keeps_account_id() {
        let conn = crate::db::testutil::conn();
        let first = NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: "me",
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "imap.test.dev",
            incoming_port: 993,
            smtp_host: "smtp.test.dev",
            smtp_port: 465,
        };
        let id = insert(&conn, &first, &settings()).unwrap();
        assert_eq!(
            get_config(&conn, id)
                .unwrap()
                .unwrap()
                .settings
                .mail_history,
            MailHistory::SixMonths
        );

        assert_eq!(
            find_by_mailbox(&conn, "ME@TEST.DEV").unwrap().unwrap().id,
            id
        );

        let updated = NewAccount {
            email: "me@test.dev",
            display_name: Some("Me"),
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: "updated-user",
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "imap2.test.dev",
            incoming_port: 993,
            smtp_host: "smtp2.test.dev",
            smtp_port: 587,
        };
        update_password(&conn, id, &updated).unwrap();

        let config = get_config(&conn, id).unwrap().unwrap();
        assert_eq!(config.id, id);
        assert_eq!(config.username, "updated-user");
        assert_eq!(config.smtp_host, "smtp2.test.dev");
        assert_eq!(config.smtp_port, 587);

        update_oauth_identity(
            &conn,
            id,
            Some("Profile Name"),
            Some("https://lh3.googleusercontent.com/a/profile"),
        )
        .unwrap();
        let account = get(&conn, id).unwrap().unwrap();
        assert_eq!(account.display_name.as_deref(), Some("Profile Name"));
        assert_eq!(
            account.avatar_url.as_deref(),
            Some("https://lh3.googleusercontent.com/a/profile")
        );
    }

    #[test]
    fn credential_setup_accounts_are_recoverable_but_not_visible_or_started() {
        let conn = crate::db::testutil::conn();
        let account = NewAccount {
            email: "pending@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Gmail,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Gmail,
            username: "pending@test.dev",
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "imap.gmail.com",
            incoming_port: 993,
            smtp_host: "smtp.gmail.com",
            smtp_port: 465,
        };
        let id =
            insert_with_sync_state(&conn, &account, &settings(), CREDENTIAL_SETUP_STATE).unwrap();

        assert!(list(&conn).unwrap().is_empty());
        assert!(list_configs(&conn).unwrap().is_empty());
        assert_eq!(
            find_by_mailbox(&conn, "PENDING@test.dev")
                .unwrap()
                .unwrap()
                .id,
            id
        );

        set_sync_state(&conn, id, "idle").unwrap();
        assert_eq!(list(&conn).unwrap().len(), 1);
        assert_eq!(list_configs(&conn).unwrap().len(), 1);
    }

    fn google(email: &str) -> NewAccount<'_> {
        NewAccount {
            email,
            display_name: None,
            avatar_url: None,
            provider: Provider::Gmail,
            auth_kind: AuthKind::Oauth2,
            mail_protocol: MailProtocol::Gmail,
            username: email,
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "imap.gmail.com",
            incoming_port: 993,
            smtp_host: "smtp.gmail.com",
            smtp_port: 465,
        }
    }

    #[test]
    fn find_by_mailbox_matches_gmail_spellings_and_prefers_the_exact_address() {
        let conn = crate::db::testutil::conn();
        let imported = insert(&conn, &google("johndoe@gmail.com"), &settings()).unwrap();
        let find = |email: &str| find_by_mailbox(&conn, email).unwrap().map(|found| found.id);
        assert_eq!(find(" John.Doe@googlemail.com "), Some(imported));
        assert_eq!(find("jane@gmail.com"), None);

        // Older versions could add a second spelling of the same mailbox.
        let added = insert(&conn, &google("john.doe@gmail.com"), &settings()).unwrap();
        assert_eq!(find("JOHN.DOE@gmail.com"), Some(added));
        assert_eq!(find("j.ohndoe@gmail.com"), Some(imported));

        let workspace = insert(&conn, &google("jane.doe@example.com"), &settings()).unwrap();
        assert_eq!(find("Jane.Doe@Example.com"), Some(workspace));
        assert_eq!(find("janedoe@example.com"), None);
    }

    #[test]
    fn signed_in_address_moves_the_identity_default_sender_and_drafts() {
        let conn = crate::db::testutil::conn();
        let mut account_settings = settings();
        account_settings.default_sender_email = Some("JohnDoe@gmail.com".into());
        let id = insert_with_sync_state(
            &conn,
            &google("johndoe@gmail.com"),
            &account_settings,
            "needs_reauth",
        )
        .unwrap();
        let message = |is_draft: bool| {
            conn.execute(
                "INSERT INTO messages (account_id, from_addr, date, is_draft)
                 VALUES (?1, 'johndoe@gmail.com', 0, ?2)",
                params![id, is_draft],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let (draft, received) = (message(true), message(false));

        set_signed_in_address(&conn, id, "john.doe@gmail.com").unwrap();

        let config = get_config(&conn, id).unwrap().unwrap();
        assert_eq!(config.email, "john.doe@gmail.com");
        assert_eq!(config.username, "john.doe@gmail.com");
        assert_eq!(
            config.settings.default_sender_email.as_deref(),
            Some("john.doe@gmail.com")
        );
        let identities = super::super::sender_identities::list(&conn, id).unwrap();
        assert_eq!(identities.len(), 1);
        assert_eq!(identities[0].email, "john.doe@gmail.com");
        assert!(identities[0].is_primary);
        let from = |message: i64| {
            conn.query_row(
                "SELECT from_addr FROM messages WHERE id = ?1",
                [message],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
        };
        assert_eq!(from(draft), "john.doe@gmail.com");
        assert_eq!(from(received), "johndoe@gmail.com");
    }

    #[test]
    fn signed_in_address_keeps_one_identity_and_only_respells_its_own_mailbox() {
        let conn = crate::db::testutil::conn();
        let id = insert(&conn, &google("JohnDoe@gmail.com"), &settings()).unwrap();
        let emails = || {
            super::super::sender_identities::list(&conn, id)
                .unwrap()
                .into_iter()
                .map(|identity| (identity.email, identity.is_primary))
                .collect::<Vec<_>>()
        };

        set_signed_in_address(&conn, id, "johndoe@gmail.com").unwrap();
        assert_eq!(emails(), [("johndoe@gmail.com".to_owned(), true)]);

        // Gmail already listed the dotted spelling as a send-as address.
        conn.execute(
            "INSERT INTO sender_identities (account_id, email, is_primary, is_provider_default)
             VALUES (?1, 'john.doe@gmail.com', 0, 0)",
            params![id],
        )
        .unwrap();
        set_signed_in_address(&conn, id, "john.doe@gmail.com").unwrap();
        assert_eq!(emails(), [("john.doe@gmail.com".to_owned(), true)]);

        assert!(set_signed_in_address(&conn, id, "jane@gmail.com").is_err());
        insert(&conn, &google("j.ohndoe@googlemail.com"), &settings()).unwrap();
        let error = set_signed_in_address(&conn, id, "johndoe@gmail.com").unwrap_err();
        assert_eq!(
            error.to_string(),
            "j.ohndoe@googlemail.com is already added as another account"
        );
        assert_eq!(
            get_config(&conn, id).unwrap().unwrap().email,
            "john.doe@gmail.com"
        );
    }

    /// Mail kept on this device has an account without an address, which
    /// looking an address up passes over (#609).
    #[test]
    fn addresses_are_looked_up_past_mail_kept_on_this_device() {
        let conn = crate::db::testutil::conn();
        super::super::local::ensure(&conn).unwrap();
        let find = |email: &str| find_by_mailbox(&conn, email).unwrap().map(|found| found.id);
        assert_eq!(find("johndoe@gmail.com"), None);

        let id = insert(&conn, &google("johndoe@gmail.com"), &settings()).unwrap();
        assert_eq!(find("JohnDoe@gmail.com"), Some(id));
        set_signed_in_address(&conn, id, "john.doe@gmail.com").unwrap();
        assert_eq!(
            get_config(&conn, id).unwrap().unwrap().email,
            "john.doe@gmail.com"
        );
    }

    #[test]
    fn stored_account_values_are_read_strictly() {
        let conn = crate::db::testutil::conn();
        conn.execute(
            "INSERT INTO accounts (
               email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES ('stored@test.dev', 'generic', 'password', 'imap', 'stored', 'imap',
                       143, 'smtp', 587, 0,
                       '{\"connection\":{\"incomingSecurity\":\"starttls\",\"smtpSecurity\":\"starttls\"}}')",
            [],
        )
        .unwrap();
        let config = get_config(&conn, 1).unwrap().unwrap();
        assert_eq!(config.settings.mail_history, MailHistory::SixMonths);
        assert_eq!(
            config.settings.connection.incoming_security,
            ConnectionSecurity::Starttls
        );
        assert_eq!(config.incoming_port, 143);

        conn.execute("UPDATE accounts SET settings_json = '{}' WHERE id = 1", [])
            .unwrap();
        assert!(
            get_config(&conn, 1).is_err(),
            "connection security is required"
        );
    }

    #[test]
    fn sync_state_update_reports_only_observable_transitions() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);

        assert!(update_sync_state_with_error(&conn, 1, "syncing", None, None).unwrap());
        assert!(!update_sync_state_with_error(&conn, 1, "syncing", None, None).unwrap());
        assert!(
            update_sync_state_with_error(&conn, 1, "retrying", Some("connection lost"), None)
                .unwrap()
        );
        assert!(
            !update_sync_state_with_error(&conn, 1, "retrying", Some("connection lost"), None)
                .unwrap()
        );
        // A new time to try again is a change, and leaving the wait clears it.
        assert!(
            update_sync_state_with_error(&conn, 1, "throttled", Some("rate limit"), Some(1_000))
                .unwrap()
        );
        assert!(
            update_sync_state_with_error(&conn, 1, "throttled", Some("rate limit"), Some(2_000))
                .unwrap()
        );
        assert_eq!(get(&conn, 1).unwrap().unwrap().sync_retry_at, Some(2_000));
        assert!(update_sync_state_with_error(&conn, 1, "idle", None, None).unwrap());
        assert_eq!(get(&conn, 1).unwrap().unwrap().sync_retry_at, None);
    }

    #[test]
    fn accounts_tell_when_a_check_last_caught_their_inbox_up() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        assert_eq!(get(&conn, 1).unwrap().unwrap().caught_up_at, None);

        set_caught_up(&conn, 1, 1_763_100_000_000).unwrap();
        assert_eq!(
            get(&conn, 1).unwrap().unwrap().caught_up_at,
            Some(1_763_100_000_000)
        );
        assert_eq!(
            list(&conn).unwrap()[0].caught_up_at,
            Some(1_763_100_000_000)
        );
    }

    #[test]
    fn an_account_keeps_the_name_it_was_given_until_it_is_taken_away() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        assert_eq!(get(&conn, 1).unwrap().unwrap().name, None);

        set_name(&conn, 1, Some("Shop")).unwrap();
        assert_eq!(
            get(&conn, 1).unwrap().unwrap().name.as_deref(),
            Some("Shop")
        );
        assert_eq!(list(&conn).unwrap()[0].name.as_deref(), Some("Shop"));
        assert_eq!(
            get_config(&conn, 1).unwrap().unwrap().name.as_deref(),
            Some("Shop")
        );
        assert_eq!(list(&conn).unwrap()[0].label(), "Shop");

        set_name(&conn, 1, None).unwrap();
        let account = get(&conn, 1).unwrap().unwrap();
        assert_eq!(account.name, None);
        assert_eq!(account.label(), account.email);
        assert!(matches!(
            set_name(&conn, 99, Some("Gone")),
            Err(crate::error::CoreError::NotFound(_))
        ));
    }

    #[test]
    fn changing_jmap_identity_invalidates_all_remote_checkpoints() {
        let conn = crate::db::testutil::conn();
        let initial = NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Jmap,
            username: "me@test.dev",
            jmap_url: "https://mail.test.dev",
            jmap_account_id: Some("account-a"),
            ews_url: "",
            incoming_host: "",
            incoming_port: 993,
            smtp_host: "",
            smtp_port: 465,
        };
        let id = insert(&conn, &initial, &settings()).unwrap();
        assert!(
            !get(&conn, id)
                .unwrap()
                .unwrap()
                .can_create_top_level_mailbox,
            "JMAP creation controls stay hidden until the session advertises permission"
        );
        conn.execute(
            "INSERT INTO folders(account_id,path,jmap_id) VALUES(?1,'Inbox','mailbox-a')",
            params![id],
        )
        .unwrap();
        let folder_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO threads(account_id,jmap_id) VALUES(?1,'thread-a')",
            params![id],
        )
        .unwrap();
        let thread_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO messages(account_id,folder_id,thread_id,date,jmap_id,jmap_blob_id)
             VALUES(?1,?2,?3,1,'email-a','blob-a')",
            params![id, folder_id, thread_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO jmap_sync_state(account_id,email_state) VALUES(?1,'state-a')",
            params![id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO jmap_full_sync_stored(account_id,email_id) VALUES(?1,'email-a')",
            params![id],
        )
        .unwrap();
        let full_sync_progress = |conn: &Connection| {
            conn.query_row(
                "SELECT COUNT(*) FROM jmap_full_sync_stored WHERE account_id=?1",
                params![id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };

        update_password(&conn, id, &initial).unwrap();
        assert_eq!(full_sync_progress(&conn), 1);
        assert_eq!(
            conn.query_row(
                "SELECT email_state FROM jmap_sync_state WHERE account_id=?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
            "state-a"
        );

        let changed = NewAccount {
            jmap_url: "https://new.test.dev",
            jmap_account_id: Some("account-b"),
            ..initial
        };
        let mutation = crate::db::repo::actions::enqueue(
            &conn,
            id,
            "star",
            None,
            None,
            &serde_json::json!({}),
            None,
        )
        .unwrap();
        let send = crate::db::repo::actions::enqueue(
            &conn,
            id,
            "send",
            None,
            None,
            &serde_json::json!({}),
            None,
        )
        .unwrap();
        crate::db::repo::actions::set_state(&conn, send, "inflight", None).unwrap();
        let waiting = |conn: &Connection| {
            conn.query_row(
                "SELECT relink_pending FROM messages WHERE account_id=?1",
                params![id],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
        };
        assert!(!waiting(&conn));
        update_password(&conn, id, &changed).unwrap();
        assert!(waiting(&conn), "mail of the old server waits for its copy");
        assert!(
            conn.query_row(
                "SELECT email_state FROM jmap_sync_state WHERE account_id=?1",
                params![id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .unwrap()
            .is_none()
        );
        assert_eq!(full_sync_progress(&conn), 0);
        for query in [
            "SELECT jmap_id FROM folders WHERE id=?1",
            "SELECT jmap_id FROM threads WHERE id=?1",
            "SELECT jmap_id FROM messages WHERE account_id=?1",
        ] {
            assert!(
                conn.query_row(
                    query,
                    params![if query.contains("account_id") {
                        id
                    } else if query.contains("folders") {
                        folder_id
                    } else {
                        thread_id
                    }],
                    |row| row.get::<_, Option<String>>(0)
                )
                .unwrap()
                .is_none()
            );
        }
        assert_eq!(
            crate::db::repo::actions::get(&conn, mutation)
                .unwrap()
                .unwrap()
                .state,
            "cancelled"
        );
        let interrupted_send = crate::db::repo::actions::get(&conn, send).unwrap().unwrap();
        assert_eq!(interrupted_send.state, "failed");
    }

    #[test]
    fn reorder_moves_before_and_after_and_persists_for_both_lists() {
        let mut conn = crate::db::testutil::conn();
        fn account(email: &str) -> NewAccount<'_> {
            NewAccount {
                email,
                display_name: None,
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: MailProtocol::Imap,
                username: email,
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "imap.test.dev",
                incoming_port: 993,
                smtp_host: "smtp.test.dev",
                smtp_port: 465,
            }
        }
        let first = insert(&conn, &account("first@test.dev"), &settings()).unwrap();
        let second = insert(&conn, &account("second@test.dev"), &settings()).unwrap();
        let third = insert(&conn, &account("third@test.dev"), &settings()).unwrap();

        reorder(&mut conn, first, third, true).unwrap();
        assert_eq!(
            list(&conn)
                .unwrap()
                .into_iter()
                .map(|account| account.id)
                .collect::<Vec<_>>(),
            vec![second, third, first]
        );
        assert_eq!(
            list_configs(&conn)
                .unwrap()
                .into_iter()
                .map(|account| account.id)
                .collect::<Vec<_>>(),
            vec![second, third, first]
        );

        reorder(&mut conn, first, second, false).unwrap();
        assert_eq!(
            list(&conn)
                .unwrap()
                .into_iter()
                .map(|account| account.id)
                .collect::<Vec<_>>(),
            vec![first, second, third]
        );
    }

    #[test]
    fn pop3_edits_keep_the_ledger_only_for_the_same_server_and_user() {
        let conn = crate::db::testutil::conn();
        let initial = NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Pop3,
            username: "me",
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "pop.test.dev",
            incoming_port: 995,
            smtp_host: "smtp.test.dev",
            smtp_port: 465,
        };
        let id = insert(&conn, &initial, &settings()).unwrap();
        let known = |conn: &Connection| super::super::pop3::known_uidls(conn, id).unwrap().len();
        super::super::pop3::record_skipped(&conn, id, "a", 1, 1).unwrap();

        // Another port or letter case reaches the same mailbox.
        let same = NewAccount {
            incoming_host: "POP.test.dev",
            incoming_port: 110,
            ..initial
        };
        update_password(&conn, id, &same).unwrap();
        assert_eq!(known(&conn), 1);

        let other_user = NewAccount {
            username: "other",
            ..same
        };
        update_password(&conn, id, &other_user).unwrap();
        assert_eq!(known(&conn), 0);

        super::super::pop3::record_skipped(&conn, id, "b", 1, 1).unwrap();
        let other_server = NewAccount {
            incoming_host: "mail.test.dev",
            ..other_user
        };
        update_password(&conn, id, &other_server).unwrap();
        assert_eq!(known(&conn), 0);

        let to_imap = NewAccount {
            mail_protocol: MailProtocol::Imap,
            ..other_server
        };
        assert!(update_password(&conn, id, &to_imap).is_err());
    }

    fn relink_state(conn: &Connection, id: i64) -> (bool, Option<i64>) {
        conn.query_row(
            "SELECT relink_pending, uid FROM messages WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    fn seed_message(
        conn: &Connection,
        account_id: i64,
        folder_id: i64,
        uid: Option<i64>,
        jmap_id: Option<&str>,
        is_outgoing: bool,
    ) -> i64 {
        conn.execute(
            "INSERT INTO messages (account_id, folder_id, uid, jmap_id, is_outgoing, date)
             VALUES (?1, ?2, ?3, ?4, ?5, 1)",
            params![account_id, folder_id, uid, jmap_id, is_outgoing],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    #[test]
    fn another_imap_server_unlinks_the_mail_that_came_from_a_server() {
        let conn = crate::db::testutil::conn();
        let initial = NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            username: "me",
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host: "imap.test.dev",
            incoming_port: 993,
            smtp_host: "smtp.test.dev",
            smtp_port: 465,
        };
        let id = insert(&conn, &initial, &settings()).unwrap();
        let inbox =
            super::super::folders::upsert(&conn, id, "INBOX", Some("/"), Some("inbox")).unwrap();
        let sent =
            super::super::folders::upsert(&conn, id, "Sent", Some("/"), Some("sent")).unwrap();
        super::super::folders::set_uid_state(&conn, inbox, Some(7), Some(9), None).unwrap();
        super::super::folders::set_last_seen_uid(&conn, inbox, 8).unwrap();
        super::super::folders::set_backfill(&conn, inbox, Some(1), true).unwrap();
        let received = seed_message(&conn, id, inbox, Some(5), None, false);
        let filed = seed_message(&conn, id, sent, Some(6), None, true);
        let only_here = seed_message(&conn, id, sent, None, None, true);
        let draft = seed_message(&conn, id, sent, None, None, false);
        conn.execute(
            "INSERT INTO drafts_meta (message_id) VALUES (?1)",
            params![draft],
        )
        .unwrap();
        let actions = [
            ("star", received),
            ("append_sent", only_here),
            ("send", draft),
        ]
        .map(|(kind, message_id)| {
            crate::db::repo::actions::enqueue(
                &conn,
                id,
                kind,
                Some(message_id),
                None,
                &serde_json::json!({}),
                None,
            )
            .unwrap()
        });
        super::super::sync_failures::record_header(&conn, inbox, 4, None, "bad header", None)
            .unwrap();
        let states = |conn: &Connection| {
            actions.map(|action| {
                crate::db::repo::actions::get(conn, action)
                    .unwrap()
                    .unwrap()
                    .state
            })
        };

        // Another port or letter case reaches the same mailbox.
        let same = NewAccount {
            incoming_host: "IMAP.test.dev",
            incoming_port: 143,
            ..initial
        };
        update_password(&conn, id, &same).unwrap();
        assert_eq!(relink_state(&conn, received), (false, Some(5)));
        assert_eq!(states(&conn), ["pending", "pending", "pending"]);

        let moved = NewAccount {
            incoming_host: "mail.example.net",
            ..same
        };
        update_password(&conn, id, &moved).unwrap();
        assert_eq!(relink_state(&conn, received), (true, None));
        assert_eq!(relink_state(&conn, filed), (true, None));
        assert_eq!(relink_state(&conn, only_here), (false, None));
        assert_eq!(relink_state(&conn, draft), (false, None));
        assert_eq!(states(&conn), ["cancelled", "pending", "pending"]);
        let folder = super::super::folders::get(&conn, inbox).unwrap().unwrap();
        assert_eq!(
            (
                folder.uidvalidity,
                folder.last_seen_uid,
                folder.backfill_cursor
            ),
            (None, 0, None)
        );
        assert!(!folder.backfill_done);
        let failures: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sync_failures WHERE account_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(failures, 0);

        // Another user on the same server is another mailbox.
        conn.execute(
            "UPDATE messages SET uid = 5, relink_pending = 0 WHERE id = ?1",
            params![received],
        )
        .unwrap();
        update_password(
            &conn,
            id,
            &NewAccount {
                username: "other",
                ..moved
            },
        )
        .unwrap();
        assert_eq!(relink_state(&conn, received), (true, None));

        // A JMAP server matches the same mail, and has no missing folders.
        conn.execute(
            "UPDATE folders SET missing_on_server = 1 WHERE id = ?1",
            params![sent],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET uid = 6, relink_pending = 0 WHERE id = ?1",
            params![filed],
        )
        .unwrap();
        update_password(
            &conn,
            id,
            &NewAccount {
                username: "other",
                mail_protocol: MailProtocol::Jmap,
                jmap_url: "https://mail.example.net/.well-known/jmap",
                ..moved
            },
        )
        .unwrap();
        assert_eq!(relink_state(&conn, received), (true, None));
        assert_eq!(relink_state(&conn, filed), (true, None));
        assert_eq!(relink_state(&conn, only_here), (false, None));
        assert_eq!(relink_state(&conn, draft), (false, None));
        let missing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM folders WHERE missing_on_server = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(missing, 0);
    }

    #[test]
    fn switching_from_jmap_to_imap_unlinks_the_jmap_mail() {
        let conn = crate::db::testutil::conn();
        let jmap = NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Jmap,
            username: "me@test.dev",
            jmap_url: "https://mail.test.dev",
            jmap_account_id: Some("account-a"),
            ews_url: "",
            incoming_host: "",
            incoming_port: 993,
            smtp_host: "",
            smtp_port: 465,
        };
        let id = insert(&conn, &jmap, &settings()).unwrap();
        let inbox =
            super::super::folders::upsert_jmap(&conn, id, "mailbox-a", "Inbox", Some("inbox"))
                .unwrap();
        let received = seed_message(&conn, id, inbox, None, Some("email-a"), false);
        let sent = seed_message(&conn, id, inbox, None, Some("email-b"), true);
        let only_here = seed_message(&conn, id, inbox, None, None, true);

        update_password(
            &conn,
            id,
            &NewAccount {
                mail_protocol: MailProtocol::Imap,
                jmap_url: "",
                jmap_account_id: None,
                incoming_host: "mail.test.dev",
                smtp_host: "mail.test.dev",
                ..jmap
            },
        )
        .unwrap();
        assert_eq!(relink_state(&conn, received), (true, None));
        assert_eq!(relink_state(&conn, sent), (true, None));
        assert_eq!(relink_state(&conn, only_here), (false, None));
        let jmap_ids: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE jmap_id IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(jmap_ids, 0);
        // An IMAP folder that takes over this one's name starts its history.
        assert!(
            !super::super::folders::get(&conn, inbox)
                .unwrap()
                .unwrap()
                .backfill_done
        );
    }

    #[test]
    fn a_jmap_shared_mailbox_moves_to_another_server_with_its_account() {
        let conn = crate::db::testutil::conn();
        let account = NewAccount {
            email: "me@test.dev",
            display_name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Jmap,
            username: "me@test.dev",
            jmap_url: "https://old.test.dev",
            jmap_account_id: Some("a1"),
            ews_url: "",
            incoming_host: "",
            incoming_port: 993,
            smtp_host: "",
            smtp_port: 465,
        };
        let id = insert(&conn, &account, &settings()).unwrap();
        let mut shared = settings();
        shared.connection.oauth_login_email = Some(account.email.into());
        let team = NewAccount {
            email: "team@test.dev",
            jmap_account_id: Some("t1"),
            ..account
        };
        let team = insert(&conn, &team, &shared).unwrap();
        let inbox =
            super::super::folders::upsert_jmap(&conn, team, "m1", "Inbox", Some("inbox")).unwrap();
        let received = seed_message(&conn, team, inbox, None, Some("e1"), false);
        conn.execute(
            "INSERT INTO jmap_sync_state (account_id, email_state) VALUES (?1, 's1')",
            params![team],
        )
        .unwrap();
        let actions = ["star", "send"].map(|kind| {
            let payload = serde_json::json!({});
            crate::db::repo::actions::enqueue(&conn, team, kind, None, None, &payload, None)
                .unwrap()
        });
        conn.execute("UPDATE pending_actions SET state = 'inflight'", [])
            .unwrap();
        use super::super::jmap_contacts;
        jmap_contacts::open(&conn, team, "t1").unwrap();
        // What its contacts were last synced to, once they are.
        let contacts = |conn: &Connection| {
            let contacts = jmap_contacts::of_account(conn, team).unwrap().unwrap();
            (contacts.book_state, contacts.card_state)
        };
        let sync_contacts = |conn: &Connection| {
            let own = jmap_contacts::of_account(conn, team).unwrap().unwrap().id;
            jmap_contacts::set_book_state(conn, own, "b1").unwrap();
            jmap_contacts::set_card_state(conn, own, Some("c1")).unwrap();
        };
        let mailbox = |conn: &Connection| {
            let known: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM jmap_sync_state WHERE account_id = ?1)",
                    params![team],
                    |row| row.get(0),
                )
                .unwrap();
            let folder = super::super::folders::get(conn, inbox).unwrap().unwrap();
            let states = actions.map(|action| {
                let action = crate::db::repo::actions::get(conn, action).unwrap();
                action.unwrap().state
            });
            (known, folder.jmap_id, relink_state(conn, received), states)
        };

        // Another user of the same server may well see the same mailbox. What
        // its worker was doing, stopped with the account's, waits again, but
        // for mail that may have gone out.
        let other_user = NewAccount {
            username: "other@test.dev",
            jmap_account_id: Some("a2"),
            ..account
        };
        sync_contacts(&conn);
        update_password(&conn, id, &other_user).unwrap();
        assert_eq!(
            mailbox(&conn),
            (
                true,
                Some("m1".to_owned()),
                (false, None),
                ["pending".to_owned(), "failed".to_owned()]
            )
        );
        // Which of its address books they see may differ, though. So may what
        // someone sees whose name came from another device, but not what the
        // same user does.
        assert_eq!(contacts(&conn), (None, None));
        sync_contacts(&conn);
        update_password(&conn, id, &other_user).unwrap();
        assert_eq!(contacts(&conn), (Some("b1".into()), Some("c1".into())));
        conn.execute(
            "UPDATE accounts SET jmap_account_id = 'a1' WHERE id = ?1",
            [id],
        )
        .unwrap();
        update_password(&conn, id, &other_user).unwrap();
        assert_eq!(contacts(&conn), (None, None));

        // Another server calls everything something else.
        let moved = NewAccount {
            jmap_url: "https://new.test.dev",
            ..other_user
        };
        update_password(&conn, id, &moved).unwrap();
        assert_eq!(
            mailbox(&conn),
            (
                false,
                None,
                (true, None),
                ["cancelled".to_owned(), "failed".to_owned()]
            )
        );
        let config = get_config(&conn, team).unwrap().unwrap();
        assert_eq!(config.jmap_account_id.as_deref(), Some("t1"));
    }

    /// An Outlook account and the shared mailboxes added from it, with the
    /// owner's address as given for each.
    fn outlook_with_shared(conn: &Connection, owner: &str, shared: &[(&str, &str)]) -> Vec<i64> {
        let add = |email: &str, opened_with: Option<&str>| {
            let mut account_settings = settings();
            account_settings.connection.oauth_login_email = opened_with.map(str::to_owned);
            insert(
                conn,
                &NewAccount {
                    email,
                    display_name: None,
                    avatar_url: None,
                    provider: Provider::Microsoft,
                    auth_kind: AuthKind::Oauth2,
                    mail_protocol: MailProtocol::Imap,
                    username: email,
                    jmap_url: "",
                    jmap_account_id: None,
                    ews_url: "",
                    incoming_host: "outlook.office365.com",
                    incoming_port: 993,
                    smtp_host: "smtp.office365.com",
                    smtp_port: 587,
                },
                &account_settings,
            )
            .unwrap()
        };
        let mut ids = vec![add(owner, None)];
        ids.extend(shared.iter().map(|(email, owner)| add(email, Some(owner))));
        ids
    }

    #[test]
    fn a_shared_mailbox_signs_in_with_its_outlook_account() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let ids = outlook_with_shared(
            &conn,
            "Megan@Contoso.test",
            &[
                ("sales@contoso.test", "megan@contoso.test"),
                ("support@contoso.test", " MEGAN@contoso.test "),
                ("orphan@contoso.test", "gone@contoso.test"),
            ],
        );
        let config = |id| get_config(&conn, id).unwrap().unwrap();
        let (owner, sales, support, orphan) = (ids[0], ids[1], ids[2], ids[3]);

        // Accounts that aren't shared mailboxes use their own tokens.
        assert_eq!(token_owner(&conn, &config(1)).unwrap(), 1);
        assert_eq!(token_owner(&conn, &config(owner)).unwrap(), owner);
        assert_eq!(token_owner(&conn, &config(sales)).unwrap(), owner);
        assert_eq!(token_owner(&conn, &config(support)).unwrap(), owner);
        let error = token_owner(&conn, &config(orphan)).unwrap_err().to_string();
        assert!(
            error.contains("orphan@contoso.test opens with the Outlook account gone@contoso.test"),
            "{error}"
        );

        let shared = |id| {
            shared_mailboxes_of(&conn, &config(id))
                .unwrap()
                .into_iter()
                .map(|account| account.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(shared(owner), [sales, support]);
        assert!(shared(sales).is_empty());
        assert!(shared(1).is_empty());
    }
}
