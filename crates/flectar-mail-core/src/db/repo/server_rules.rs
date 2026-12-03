//! Where each account's rules run, as last checked (#238).
use crate::error::Result;
use crate::models::ServerRules;
use rusqlite::{Connection, OptionalExtension, Row, params};

const COLUMNS: &str = "account_id, state_json, on_server_json, here_json, checked_at";

fn server_rules(row: &Row<'_>) -> rusqlite::Result<Option<ServerRules>> {
    let json = |index: usize| row.get::<_, String>(index);
    let (Ok(state), Ok(on_server), Ok(here)) = (
        serde_json::from_str(&json(1)?),
        serde_json::from_str(&json(2)?),
        serde_json::from_str(&json(3)?),
    ) else {
        // Written by a later version: checked again soon.
        return Ok(None);
    };
    Ok(Some(ServerRules {
        account_id: row.get(0)?,
        state,
        on_server,
        here,
        checked_at: row.get(4)?,
    }))
}

/// Where account `account_id`'s rules run, once checked.
pub fn get(conn: &Connection, account_id: i64) -> Result<Option<ServerRules>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM server_rules WHERE account_id = ?1"),
            params![account_id],
            server_rules,
        )
        .optional()?
        .flatten())
}

/// Where each checked account's rules run, by account.
pub fn all(conn: &Connection) -> Result<Vec<ServerRules>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM server_rules ORDER BY account_id"
    ))?;
    let rows = stmt.query_map([], server_rules)?;
    Ok(rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect())
}

/// The digest of the rules this device last put on account `account_id`'s
/// server.
pub fn written(conn: &Connection, account_id: i64) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT written FROM server_rules WHERE account_id = ?1",
            params![account_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

/// Keeps `checked` for its account, and `written` as the digest of the
/// rules this device put on the server, when it wrote them. Whether where
/// the rules run changed.
pub fn store(
    conn: &Connection,
    checked: &ServerRules,
    written: Option<Option<&str>>,
) -> Result<bool> {
    let before = get(conn, checked.account_id)?;
    conn.execute(
        "INSERT INTO server_rules
           (account_id, written, state_json, on_server_json, here_json, checked_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(account_id) DO UPDATE SET
           written = CASE WHEN ?7 THEN excluded.written ELSE written END,
           state_json = excluded.state_json,
           on_server_json = excluded.on_server_json,
           here_json = excluded.here_json,
           checked_at = excluded.checked_at",
        params![
            checked.account_id,
            written.flatten(),
            serde_json::to_string(&checked.state)?,
            serde_json::to_string(&checked.on_server)?,
            serde_json::to_string(&checked.here)?,
            checked.checked_at,
            written.is_some(),
        ],
    )?;
    Ok(before.is_none_or(|before| {
        before.state != checked.state
            || before.on_server != checked.on_server
            || before.here != checked.here
    }))
}

/// What the app put on a Gmail or Microsoft server for an account's rules,
/// where no script of its own holds them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mirror {
    /// The user let the app change the account's mail settings.
    pub allowed: bool,
    /// The digest of the rules last written, as the app compiles them.
    pub wanted: Option<String>,
    /// The digest of what the server kept of them, as it gives them back.
    pub kept: Option<String>,
    /// The ids of the filters or rules the app keeps there, in order.
    pub ids: Vec<String>,
    /// Those of `ids` it didn't make, which were there already, the user's
    /// own or another device's. The app never deletes these.
    pub shared: Vec<String>,
    /// A write began and may not have ended.
    pub writing: bool,
    /// The filter a write was making when it stopped, as JSON.
    pub pending: Option<String>,
    /// The provider refused the app right after the user allowed it.
    pub refused: bool,
    /// The user let the rules run beside their own filters, which file some
    /// mail away.
    pub alongside: bool,
}

impl Mirror {
    /// The ids of what the app made there itself.
    pub fn made(&self) -> impl Iterator<Item = &String> {
        self.ids.iter().filter(|id| !self.shared.contains(id))
    }
}

/// What the app put on account `account_id`'s server, nothing until it was
/// let.
pub fn mirror(conn: &Connection, account_id: i64) -> Result<Mirror> {
    Ok(conn
        .query_row(
            "SELECT allowed, wanted, kept, ids_json, shared_json, writing, pending, refused,
                    alongside
             FROM server_rule_mirrors WHERE account_id = ?1",
            params![account_id],
            |row| {
                // Ids a later version wrote another way are lost, and what
                // they stood for counts as changed elsewhere.
                let ids = |index| {
                    row.get::<_, String>(index)
                        .map(|json| serde_json::from_str(&json).unwrap_or_default())
                };
                Ok(Mirror {
                    allowed: row.get(0)?,
                    wanted: row.get(1)?,
                    kept: row.get(2)?,
                    ids: ids(3)?,
                    shared: ids(4)?,
                    writing: row.get(5)?,
                    pending: row.get(6)?,
                    refused: row.get(7)?,
                    alongside: row.get(8)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

/// Keeps `mirror` as what the app put on account `account_id`'s server.
pub fn set_mirror(conn: &Connection, account_id: i64, mirror: &Mirror) -> Result<()> {
    conn.execute(
        "INSERT INTO server_rule_mirrors
           (account_id, allowed, wanted, kept, ids_json, shared_json, writing, pending,
            refused, alongside)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(account_id) DO UPDATE SET
           allowed = excluded.allowed,
           wanted = excluded.wanted,
           kept = excluded.kept,
           ids_json = excluded.ids_json,
           shared_json = excluded.shared_json,
           writing = excluded.writing,
           pending = excluded.pending,
           refused = excluded.refused,
           alongside = excluded.alongside",
        params![
            account_id,
            mirror.allowed,
            mirror.wanted,
            mirror.kept,
            serde_json::to_string(&mirror.ids)?,
            serde_json::to_string(&mirror.shared)?,
            mirror.writing,
            mirror.pending,
            mirror.refused,
            mirror.alongside,
        ],
    )?;
    Ok(())
}

/// Whether the user let the app change account `account_id`'s mail settings
/// for its rules.
pub fn allowed(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(mirror(conn, account_id)?.allowed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::models::{RuleHere, RuleHereWhy, ServerRulesState};

    #[test]
    fn where_rules_run_is_kept_with_what_this_device_wrote() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let account_id = 1;
        assert_eq!(get(&conn, account_id).unwrap(), None);
        let checked = ServerRules {
            account_id,
            state: ServerRulesState::RunBefore("roundcube".into()),
            on_server: vec![],
            here: vec![RuleHere {
                rule_id: 4,
                why: RuleHereWhy::Pattern,
            }],
            checked_at: 10,
        };
        assert!(store(&conn, &checked, None).unwrap());
        assert_eq!(get(&conn, account_id).unwrap().as_ref(), Some(&checked));
        assert_eq!(written(&conn, account_id).unwrap(), None);
        // The same again, later, changes nothing that shows.
        let later = ServerRules {
            checked_at: 20,
            ..checked.clone()
        };
        assert!(!store(&conn, &later, Some(Some("abc"))).unwrap());
        assert_eq!(written(&conn, account_id).unwrap().as_deref(), Some("abc"));
        // Leaving the digest out keeps it.
        let runs = ServerRules {
            state: ServerRulesState::Runs,
            on_server: vec![4],
            here: vec![],
            ..later
        };
        assert!(store(&conn, &runs, None).unwrap());
        assert_eq!(written(&conn, account_id).unwrap().as_deref(), Some("abc"));
        assert_eq!(all(&conn).unwrap(), vec![runs.clone()]);
        assert!(!store(&conn, &runs, Some(None)).unwrap());
        assert_eq!(written(&conn, account_id).unwrap(), None);
    }

    #[test]
    fn what_the_app_put_on_a_server_is_kept_until_the_account_goes() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        assert_eq!(mirror(&conn, 1).unwrap(), Mirror::default());
        assert!(!allowed(&conn, 1).unwrap());
        let written = Mirror {
            allowed: true,
            wanted: Some("w".into()),
            kept: Some("k".into()),
            ids: vec!["a".into(), "b".into()],
            shared: vec!["b".into()],
            writing: false,
            pending: Some("{}".into()),
            refused: true,
            alongside: true,
        };
        set_mirror(&conn, 1, &written).unwrap();
        assert_eq!(mirror(&conn, 1).unwrap(), written);
        assert_eq!(written.made().collect::<Vec<_>>(), ["a"]);
        assert!(allowed(&conn, 1).unwrap());
        let writing = Mirror {
            writing: true,
            ids: vec![],
            ..written
        };
        set_mirror(&conn, 1, &writing).unwrap();
        assert_eq!(mirror(&conn, 1).unwrap(), writing);
        conn.execute("DELETE FROM accounts WHERE id = 1", [])
            .unwrap();
        assert_eq!(mirror(&conn, 1).unwrap(), Mirror::default());
    }
}
