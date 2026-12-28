use super::accounts::IS_SHARED;
use crate::error::{CoreError, Result};
use crate::models::{
    AccountConfig, SenderDeliveryStatus, SenderIdentity, SenderIdentitySource, now_ms,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

/// An identity's columns. The sign-in address goes out with the name the
/// user chose for it in the account's settings (#1219), else with the one
/// the provider gave, so every reader sends with the same name.
const COLUMNS: &str = "account_id,email,
    CASE WHEN is_primary=1 THEN COALESCE((
      SELECT CASE WHEN json_valid(settings_json) THEN
        CASE WHEN json_type(settings_json,'$.senderName')='text'
          THEN NULLIF(trim(json_extract(settings_json,'$.senderName')),'') END END
      FROM accounts WHERE accounts.id=sender_identities.account_id),display_name)
    ELSE display_name END AS display_name,
    reply_to_email,is_primary,is_provider_default,verification_status,last_synced_at,source,
    delivery_status,delivery_error,bcc";

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SenderIdentity> {
    Ok(SenderIdentity {
        account_id: row.get("account_id")?,
        email: row.get("email")?,
        display_name: row.get("display_name")?,
        reply_to_email: row.get("reply_to_email")?,
        is_primary: row.get::<_, i64>("is_primary")? != 0,
        is_provider_default: row.get::<_, i64>("is_provider_default")? != 0,
        verification_status: row.get("verification_status")?,
        last_synced_at: row.get("last_synced_at")?,
        source: SenderIdentitySource::parse(&row.get::<_, String>("source")?),
        delivery_status: SenderDeliveryStatus::parse(&row.get::<_, String>("delivery_status")?),
        delivery_error: row.get("delivery_error")?,
        // Unreadable JSON is no Bcc, as the identity's next refresh rewrites it.
        bcc: serde_json::from_str(&row.get::<_, String>("bcc")?).unwrap_or_default(),
    })
}

pub fn ensure_primary(conn: &Connection, account: &AccountConfig) -> Result<()> {
    conn.execute(
        "INSERT INTO sender_identities (
           account_id,email,display_name,is_primary,is_provider_default,
           verification_status,last_synced_at
         ) VALUES (?1,?2,?3,1,1,'accepted',?4)
         ON CONFLICT(account_id,email) DO UPDATE SET
           display_name=COALESCE(excluded.display_name,sender_identities.display_name),
           is_primary=1,verification_status='accepted',source='provider'",
        params![account.id, account.email, account.display_name, now_ms()],
    )?;
    Ok(())
}

/// The name the provider gave the sign-in address, before the one the user
/// may have chosen instead (#1219).
pub fn provider_name(conn: &Connection, account_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT display_name FROM sender_identities WHERE account_id=?1 AND is_primary=1",
            params![account_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

pub fn list(conn: &Connection, account_id: i64) -> Result<Vec<SenderIdentity>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM sender_identities WHERE account_id=?1
         ORDER BY is_provider_default DESC,is_primary DESC,LOWER(email)"
    ))?;
    Ok(statement
        .query_map(params![account_id], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Atomically replace a provider's discovered identities. The caller only
/// supplies values parsed from an authenticated provider endpoint. Manual
/// identities survive unless the provider now lists the same address, and
/// learned delivery outcomes are kept for addresses that remain.
pub fn replace(
    conn: &mut Connection,
    account_id: i64,
    identities: &[SenderIdentity],
) -> Result<()> {
    if identities.is_empty() || !identities.iter().any(|identity| identity.is_primary) {
        return Err(CoreError::Other(
            "sender identity discovery omitted the primary address".into(),
        ));
    }
    let tx = conn.transaction()?;
    let current = identities
        .iter()
        .map(|identity| identity.email.to_lowercase())
        .collect::<HashSet<_>>();
    let stale = list(&tx, account_id)?
        .into_iter()
        .filter(|identity| {
            identity.source == SenderIdentitySource::Provider
                && !current.contains(&identity.email.to_lowercase())
        })
        .map(|identity| identity.email)
        .collect::<Vec<_>>();
    for email in stale {
        tx.execute(
            "DELETE FROM sender_identities WHERE account_id=?1 AND email=?2",
            params![account_id, email],
        )?;
    }
    for identity in identities {
        tx.execute(
            "INSERT INTO sender_identities (
               account_id,email,display_name,reply_to_email,is_primary,
               is_provider_default,verification_status,last_synced_at,source,bcc
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'provider',?9)
             ON CONFLICT(account_id,email) DO UPDATE SET
               email=excluded.email,display_name=excluded.display_name,
               reply_to_email=excluded.reply_to_email,is_primary=excluded.is_primary,
               is_provider_default=excluded.is_provider_default,
               verification_status=excluded.verification_status,
               last_synced_at=excluded.last_synced_at,source='provider',bcc=excluded.bcc",
            params![
                account_id,
                identity.email,
                identity.display_name,
                identity.reply_to_email,
                identity.is_primary as i64,
                identity.is_provider_default as i64,
                identity.verification_status,
                identity.last_synced_at,
                serde_json::to_string(&identity.bcc)?,
            ],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Return the identity that authorizes `email` as a From address. Exact
/// addresses win; otherwise a verified `*@domain` identity yields a concrete
/// identity carrying the requested address and the wildcard's settings.
pub fn get_verified(
    conn: &Connection,
    account_id: i64,
    email: &str,
) -> Result<Option<SenderIdentity>> {
    let email = email.trim();
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM sender_identities
         WHERE account_id=?1 AND email=?2 COLLATE NOCASE
           AND (is_primary=1 OR verification_status='accepted')"
    ))?;
    if let Some(identity) = statement
        .query_row(params![account_id, email], from_row)
        .optional()?
        .filter(|identity| !identity.is_wildcard())
    {
        return Ok(Some(identity));
    }
    Ok(list(conn, account_id)?
        .into_iter()
        .find(|identity| identity.is_verified() && identity.authorizes(email))
        .map(|wildcard| SenderIdentity {
            email: email.to_owned(),
            is_primary: false,
            is_provider_default: false,
            delivery_status: SenderDeliveryStatus::Unknown,
            delivery_error: None,
            ..wildcard
        }))
}

pub fn resolve_default(conn: &Connection, account: &AccountConfig) -> Result<SenderIdentity> {
    ensure_primary(conn, account)?;
    if let Some(email) = account.settings.default_sender_email.as_deref()
        && let Some(identity) = get_verified(conn, account.id, email)?
    {
        return Ok(identity);
    }
    let mut statement = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM sender_identities
         WHERE account_id=?1 AND (is_primary=1 OR verification_status='accepted')
           AND email NOT LIKE '*@%'
         ORDER BY is_provider_default DESC,is_primary DESC,LOWER(email) LIMIT 1"
    ))?;
    statement
        .query_row(params![account.id], from_row)
        .optional()?
        .ok_or_else(|| CoreError::Other("account has no authorized sender identity".into()))
}

/// A file can suggest an address, never approve one. Neither a provider
/// identity nor a previous choice on this device can be overwritten.
pub(crate) fn insert_pending_manual(
    conn: &Connection,
    account_id: i64,
    email: &str,
    display_name: Option<&str>,
    reply_to: Option<&str>,
) -> Result<()> {
    conn.execute(
        "INSERT INTO sender_identities (
           account_id,email,display_name,reply_to_email,verification_status,source
         ) VALUES (?1,?2,?3,?4,'pending','manual')
         ON CONFLICT(account_id,email) DO NOTHING",
        params![account_id, email, display_name, reply_to],
    )?;
    Ok(())
}

/// Insert or edit a user-declared identity. Saving a restored address
/// approves it. Provider-owned rows are never overwritten.
pub fn save_manual(conn: &Connection, identity: &SenderIdentity) -> Result<()> {
    let existing = conn
        .query_row(
            "SELECT source FROM sender_identities WHERE account_id=?1 AND email=?2",
            params![identity.account_id, identity.email],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if existing
        .is_some_and(|source| SenderIdentitySource::parse(&source) != SenderIdentitySource::Manual)
    {
        return Err(CoreError::Other(format!(
            "{} is already provided by this account",
            identity.email
        )));
    }
    conn.execute(
        "INSERT INTO sender_identities (
           account_id,email,display_name,reply_to_email,is_primary,
           is_provider_default,verification_status,last_synced_at,source
         ) VALUES (?1,?2,?3,?4,0,0,'accepted',?5,'manual')
         ON CONFLICT(account_id,email) DO UPDATE SET
           email=excluded.email,display_name=excluded.display_name,
           reply_to_email=excluded.reply_to_email,last_synced_at=excluded.last_synced_at,
           verification_status=excluded.verification_status",
        params![
            identity.account_id,
            identity.email,
            identity.display_name,
            identity.reply_to_email,
            now_ms(),
        ],
    )?;
    Ok(())
}

/// Delete a user-declared identity. Returns false when no manual row matched.
pub fn remove_manual(conn: &Connection, account_id: i64, email: &str) -> Result<bool> {
    Ok(conn.execute(
        "DELETE FROM sender_identities
         WHERE account_id=?1 AND email=?2 COLLATE NOCASE AND source='manual'",
        params![account_id, email.trim()],
    )? > 0)
}

/// Record what the server did with the most recent submission from `email`.
pub fn record_delivery(
    conn: &Connection,
    account_id: i64,
    email: &str,
    status: SenderDeliveryStatus,
    error: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE sender_identities SET delivery_status=?3,delivery_error=?4
         WHERE account_id=?1 AND email=?2 COLLATE NOCASE",
        params![account_id, email.trim(), status.as_str(), error],
    )?;
    Ok(())
}

/// Every address that belongs to the account, for telling outgoing mail and
/// the user's own addresses apart from correspondents.
#[derive(Debug, Clone, Default)]
pub struct OwnAddresses {
    exact: HashSet<String>,
    domains: HashSet<String>,
}

impl OwnAddresses {
    pub fn insert(&mut self, email: String) {
        let email = email.trim().to_ascii_lowercase();
        match email.split_once('@') {
            Some(("*", domain)) => {
                self.domains.insert(domain.to_owned());
            }
            _ => {
                self.exact.insert(email);
            }
        }
    }

    pub fn contains(&self, email: &str) -> bool {
        let email = email.trim();
        let lowered;
        let email = if email.bytes().any(|byte| byte.is_ascii_uppercase()) {
            lowered = email.to_ascii_lowercase();
            lowered.as_str()
        } else {
            email
        };
        self.exact.contains(email)
            || email
                .rsplit_once('@')
                .is_some_and(|(local, domain)| !local.is_empty() && self.domains.contains(domain))
    }

    /// Whether `email` is one of these addresses itself, not one that a
    /// wildcard identity covers along with everyone else at its domain.
    pub fn contains_exactly(&self, email: &str) -> bool {
        self.exact.contains(&email.trim().to_ascii_lowercase())
    }
}

pub fn own_addresses(conn: &Connection, account_id: i64) -> Result<OwnAddresses> {
    let mut own = OwnAddresses::default();
    for identity in list(conn, account_id)? {
        if identity.is_verified() {
            own.insert(identity.email);
        }
    }
    Ok(own)
}

/// The addresses of every account, for mail that may have been sent from
/// any of them.
pub fn own_addresses_of_all(conn: &Connection) -> Result<OwnAddresses> {
    let mut own = OwnAddresses::default();
    let mut statement = conn.prepare(
        "SELECT email FROM sender_identities
         WHERE is_primary = 1 OR verification_status = 'accepted'",
    )?;
    for email in statement.query_map([], |row| row.get::<_, String>(0))? {
        own.insert(email?);
    }
    Ok(own)
}

/// The addresses that a message in `account_id` has for the user: those of
/// that account and of every other one but the shared mailboxes, which are
/// other people's.
pub fn own_addresses_in_mail_of(conn: &Connection, account_id: i64) -> Result<OwnAddresses> {
    let mut own = OwnAddresses::default();
    let mut statement = conn.prepare(&format!(
        "SELECT email FROM sender_identities
         WHERE (is_primary = 1 OR verification_status = 'accepted')
           AND (account_id = ?1
                OR account_id NOT IN (SELECT a.id FROM accounts a WHERE {IS_SHARED}))"
    ))?;
    for email in statement.query_map([account_id], |row| row.get::<_, String>(0))? {
        own.insert(email?);
    }
    Ok(own)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repo::accounts::{self, NewAccount};
    use crate::models::{AuthKind, MailProtocol, Provider};

    fn account(conn: &Connection, provider: Provider) -> i64 {
        let (auth_kind, mail_protocol) = match provider {
            Provider::Gmail => (AuthKind::Oauth2, MailProtocol::Gmail),
            Provider::Microsoft => (AuthKind::Oauth2, MailProtocol::Imap),
            Provider::Generic => (AuthKind::Password, MailProtocol::Imap),
        };
        accounts::insert(
            conn,
            &NewAccount {
                email: "login@example.test",
                display_name: Some("Login"),
                avatar_url: None,
                provider,
                auth_kind,
                mail_protocol,
                username: "login@example.test",
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "",
                incoming_port: 993,
                smtp_host: "",
                smtp_port: 465,
            },
            &crate::db::testutil::account_settings(),
        )
        .unwrap()
    }

    fn identity(account_id: i64, email: &str, primary: bool, status: &str) -> SenderIdentity {
        SenderIdentity {
            account_id,
            email: email.into(),
            display_name: None,
            reply_to_email: None,
            is_primary: primary,
            is_provider_default: primary,
            verification_status: status.into(),
            last_synced_at: now_ms(),
            source: SenderIdentitySource::Provider,
            delivery_status: SenderDeliveryStatus::Unknown,
            delivery_error: None,
            bcc: Vec::new(),
        }
    }

    #[test]
    fn only_verified_provider_identities_resolve() {
        let mut conn = crate::db::testutil::conn();
        let account_id = account(&conn, Provider::Gmail);
        let mut login = identity(account_id, "login@example.test", true, "accepted");
        login.is_provider_default = false;
        let mut work = identity(account_id, "work@example.test", false, "accepted");
        work.is_provider_default = true;
        replace(
            &mut conn,
            account_id,
            &[
                login,
                work,
                identity(account_id, "pending@example.test", false, "pending"),
            ],
        )
        .unwrap();

        assert!(
            get_verified(&conn, account_id, "WORK@example.test")
                .unwrap()
                .is_some()
        );
        assert!(
            get_verified(&conn, account_id, "pending@example.test")
                .unwrap()
                .is_none()
        );
        let account = accounts::get_config(&conn, account_id).unwrap().unwrap();
        assert_eq!(
            resolve_default(&conn, &account).unwrap().email,
            "work@example.test"
        );
    }

    #[test]
    fn provider_refresh_keeps_manual_identities_and_learned_delivery() {
        let mut conn = crate::db::testutil::conn();
        let account_id = account(&conn, Provider::Generic);
        let mut alias = identity(account_id, "alias@example.test", false, "accepted");
        alias.display_name = Some("Alias".into());
        alias.reply_to_email = Some("desk@example.test".into());
        save_manual(&conn, &alias).unwrap();
        record_delivery(
            &conn,
            account_id,
            "ALIAS@example.test",
            SenderDeliveryStatus::Rejected,
            Some("553 5.7.1 not owned by user"),
        )
        .unwrap();
        record_delivery(
            &conn,
            account_id,
            "login@example.test",
            SenderDeliveryStatus::Confirmed,
            None,
        )
        .unwrap();

        replace(
            &mut conn,
            account_id,
            &[identity(account_id, "login@example.test", true, "accepted")],
        )
        .unwrap();

        let identities = list(&conn, account_id).unwrap();
        assert_eq!(identities.len(), 2);
        let alias = identities
            .iter()
            .find(|identity| identity.email == "alias@example.test")
            .unwrap();
        assert_eq!(alias.source, SenderIdentitySource::Manual);
        assert_eq!(alias.delivery_status, SenderDeliveryStatus::Rejected);
        assert_eq!(alias.reply_to_email.as_deref(), Some("desk@example.test"));
        let login = identities
            .iter()
            .find(|identity| identity.is_primary)
            .unwrap();
        assert_eq!(login.delivery_status, SenderDeliveryStatus::Confirmed);
        assert!(
            get_verified(&conn, account_id, "alias@example.test")
                .unwrap()
                .is_some()
        );

        // A provider that starts listing the address takes ownership of it.
        replace(
            &mut conn,
            account_id,
            &[
                identity(account_id, "login@example.test", true, "accepted"),
                identity(account_id, "alias@example.test", false, "accepted"),
            ],
        )
        .unwrap();
        assert!(!remove_manual(&conn, account_id, "alias@example.test").unwrap());
        assert!(
            save_manual(
                &conn,
                &identity(account_id, "alias@example.test", false, "accepted")
            )
            .is_err()
        );
    }

    /// The Bcc a provider keeps for an identity is stored with it, comes
    /// with an address its wildcard authorizes, and goes when the provider
    /// drops it (#252).
    #[test]
    fn provider_identities_keep_their_bcc() {
        let mut conn = crate::db::testutil::conn();
        let account_id = account(&conn, Provider::Generic);
        let archive = crate::models::Address {
            name: Some("Archive".into()),
            email: "archive@example.test".into(),
        };
        let mut login = identity(account_id, "login@example.test", true, "accepted");
        login.bcc = vec![archive.clone()];
        let mut team = identity(account_id, "*@team.example.test", false, "accepted");
        team.bcc = vec![archive.clone()];
        replace(&mut conn, account_id, &[login.clone(), team]).unwrap();
        let listed = list(&conn, account_id).unwrap();
        assert!(
            listed
                .iter()
                .all(|identity| identity.bcc == [archive.clone()])
        );
        assert_eq!(
            get_verified(&conn, account_id, "anne@team.example.test")
                .unwrap()
                .unwrap()
                .bcc,
            [archive]
        );

        login.bcc.clear();
        replace(&mut conn, account_id, &[login]).unwrap();
        assert!(list(&conn, account_id).unwrap()[0].bcc.is_empty());
    }

    /// Every reader gets the name the user chose for the sign-in address,
    /// over the one a provider refresh writes (#1219), and only for it.
    #[test]
    fn the_sign_in_address_reads_with_the_chosen_name() {
        let mut conn = crate::db::testutil::conn();
        let account_id = account(&conn, Provider::Gmail);
        let mut login = identity(account_id, "login@example.test", true, "accepted");
        login.display_name = Some("Gmail Name".into());
        let mut work = identity(account_id, "work@example.test", false, "accepted");
        work.display_name = Some("Work".into());
        replace(&mut conn, account_id, &[login.clone(), work.clone()]).unwrap();
        let named = |conn: &Connection| {
            list(conn, account_id)
                .unwrap()
                .into_iter()
                .map(|identity| (identity.email, identity.display_name))
                .collect::<Vec<_>>()
        };
        let set = |conn: &Connection, value: serde_json::Value| {
            let mut settings = serde_json::to_value(
                accounts::get_config(conn, account_id)
                    .unwrap()
                    .unwrap()
                    .settings,
            )
            .unwrap();
            settings["senderName"] = value;
            conn.execute(
                "UPDATE accounts SET settings_json=?2 WHERE id=?1",
                params![account_id, settings.to_string()],
            )
            .unwrap();
        };

        set(&conn, serde_json::json!("Alex Rivera"));
        assert_eq!(
            named(&conn),
            [
                (
                    "login@example.test".to_owned(),
                    Some("Alex Rivera".to_owned())
                ),
                ("work@example.test".to_owned(), Some("Work".to_owned())),
            ]
        );
        assert_eq!(
            get_verified(&conn, account_id, "LOGIN@example.test")
                .unwrap()
                .unwrap()
                .display_name
                .as_deref(),
            Some("Alex Rivera")
        );
        let account = accounts::get_config(&conn, account_id).unwrap().unwrap();
        assert_eq!(account.settings.sender_name.as_deref(), Some("Alex Rivera"));
        assert_eq!(
            resolve_default(&conn, &account)
                .unwrap()
                .display_name
                .as_deref(),
            Some("Alex Rivera")
        );
        // A refresh rewrites the provider's name underneath.
        login.display_name = Some("Renamed in Gmail".into());
        replace(&mut conn, account_id, &[login, work]).unwrap();
        assert_eq!(named(&conn)[0].1.as_deref(), Some("Alex Rivera"));
        assert_eq!(
            provider_name(&conn, account_id).unwrap().as_deref(),
            Some("Renamed in Gmail")
        );

        // No choice, a blank one or one that isn't text reads the
        // provider's name.
        for value in [
            serde_json::Value::Null,
            serde_json::json!(""),
            serde_json::json!(" "),
            serde_json::json!(7),
        ] {
            set(&conn, value);
            assert_eq!(named(&conn)[0].1.as_deref(), Some("Renamed in Gmail"));
        }
        // Settings that don't parse don't stop the list.
        conn.execute(
            "UPDATE accounts SET settings_json='{' WHERE id=?1",
            params![account_id],
        )
        .unwrap();
        assert_eq!(named(&conn)[0].1.as_deref(), Some("Renamed in Gmail"));
    }

    #[test]
    fn wildcard_identities_authorize_concrete_addresses_only() {
        let mut conn = crate::db::testutil::conn();
        let account_id = account(&conn, Provider::Generic);
        let mut wildcard = identity(account_id, "*@team.test", false, "accepted");
        wildcard.display_name = Some("Team".into());
        wildcard.reply_to_email = Some("help@team.test".into());
        replace(
            &mut conn,
            account_id,
            &[
                identity(account_id, "login@example.test", true, "accepted"),
                wildcard,
            ],
        )
        .unwrap();

        let resolved = get_verified(&conn, account_id, "sales@TEAM.test")
            .unwrap()
            .unwrap();
        assert_eq!(resolved.email, "sales@TEAM.test");
        assert_eq!(resolved.display_name.as_deref(), Some("Team"));
        assert_eq!(resolved.reply_to_email.as_deref(), Some("help@team.test"));
        assert!(!resolved.is_wildcard());
        assert!(
            get_verified(&conn, account_id, "*@team.test")
                .unwrap()
                .is_none()
        );
        assert!(
            get_verified(&conn, account_id, "sales@other.test")
                .unwrap()
                .is_none()
        );

        let account = accounts::get_config(&conn, account_id).unwrap().unwrap();
        assert_eq!(
            resolve_default(&conn, &account).unwrap().email,
            "login@example.test"
        );

        let own = own_addresses(&conn, account_id).unwrap();
        assert!(own.contains("Login@Example.test"));
        assert!(own.contains("anyone@team.test"));
        assert!(!own.contains("team.test"));
        assert!(!own.contains("friend@example.test"));
    }
}
