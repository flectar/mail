//! Accounts whose mail goes out through Microsoft Graph first, as Microsoft
//! refuses their SMTP sign-in (#670), and the sends that wait for the user to
//! allow it. The choice of each device is one row in `app_settings`.
use crate::error::Result;
use crate::models::now_ms;
use crate::{SendPermission, SendPermissionRequest};
use rusqlite::{Connection, OptionalExtension, params};

/// SQL over `pending_actions`: the send waits for the user to let the app
/// send through Graph.
pub const WAITS_FOR_PERMISSION: &str = "(state = 'pending' AND kind = 'send'
    AND json_extract(payload, '$.needsSendPermission') IS NOT NULL)";

fn scope(permission: SendPermission) -> &'static str {
    match permission {
        SendPermission::Send => "send",
        SendPermission::Upload => "upload",
    }
}

fn key(account_id: i64) -> String {
    format!("graph-send:{account_id}")
}

/// Whether account `account_id` sends through Graph before it tries SMTP.
pub fn preferred(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM app_settings WHERE key = ?1",
            params![key(account_id)],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Remember that account `account_id` sends through Graph first.
pub fn prefer(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO app_settings (key, value) VALUES (?1, '1')",
        params![key(account_id)],
    )?;
    Ok(())
}

/// Account `account_id` tries SMTP first again, as when SMTP took its mail
/// or the account goes.
pub fn forget(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM app_settings WHERE key = ?1",
        params![key(account_id)],
    )?;
    Ok(())
}

/// Hold only the attempted send. A later message might need different
/// permissions, exceed Graph's size limit, or still be in its undo period.
pub fn wait(conn: &Connection, action_id: i64, permission: SendPermission) -> Result<()> {
    let changed = conn.execute(
        "UPDATE pending_actions SET state = 'pending', not_before = ?2, last_error = ?3,
            payload = json_set(json_remove(payload, '$.smtpEndOfData'), '$.needsSendPermission', ?4)
         WHERE id = ?1 AND state = 'inflight' AND kind = 'send'",
        params![
            action_id,
            super::actions::HELD,
            crate::error::CoreError::NeedsSendPermission(permission).to_string(),
            scope(permission)
        ],
    )?;
    if changed != 1 {
        return Err(crate::error::CoreError::NotFound(
            "queued Microsoft submission".into(),
        ));
    }
    Ok(())
}

pub fn waiting(conn: &Connection) -> Result<Vec<SendPermissionRequest>> {
    let mut statement = conn.prepare(&format!(
        "SELECT account_id, id, json_extract(payload, '$.needsSendPermission')
         FROM pending_actions WHERE {WAITS_FOR_PERMISSION}
           AND json_extract(payload, '$.sendPermissionDismissed') IS NOT 1 ORDER BY id"
    ))?;
    Ok(statement
        .query_map([], |row| {
            let permission = match row.get::<_, String>(2)?.as_str() {
                "send" => SendPermission::Send,
                "upload" => SendPermission::Upload,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            Ok(SendPermissionRequest {
                account_id: row.get(0)?,
                action_id: row.get(1)?,
                permission,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn release(conn: &Connection, account_id: i64, permission: SendPermission) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE pending_actions
             SET not_before = ?2, last_error = NULL,
                 payload = json_remove(payload, '$.needsSendPermission', '$.sendPermissionDismissed')
             WHERE account_id = ?1 AND {WAITS_FOR_PERMISSION}
               AND json_extract(payload, '$.needsSendPermission') = ?3"
        ),
        params![account_id, now_ms(), scope(permission)],
    )?;
    Ok(())
}

/// Send now brings a scheduled message's dismissed request back without
/// altering its delivery time or device lease.
pub fn reopen(conn: &Connection, action_id: i64) -> Result<bool> {
    Ok(conn.execute(
        &format!(
            "UPDATE pending_actions SET payload = json_remove(payload, '$.sendPermissionDismissed')
         WHERE id = ?1 AND {WAITS_FOR_PERMISSION}"
        ),
        [action_id],
    )? != 0)
}

/// Unscheduled messages stay in Drafts. Leave a scheduled message visible
/// in Scheduled where the user can reschedule it or cancel it.
pub fn decline(
    conn: &mut Connection,
    account_id: i64,
    permission: SendPermission,
) -> Result<Vec<(i64, Option<String>)>> {
    let tx = conn.transaction()?;
    // Refreshing another account's notice must not reopen this request.
    tx.execute(&format!(
        "UPDATE pending_actions SET payload = json_set(payload, '$.sendPermissionDismissed', json('true'))
         WHERE account_id = ?1 AND {WAITS_FOR_PERMISSION}
           AND json_extract(payload, '$.needsSendPermission') = ?2
           AND json_extract(payload, '$.scheduled') IS 1"
    ), params![account_id, scope(permission)])?;
    let failed = tx
        .prepare(&format!(
            "UPDATE pending_actions
         SET state = 'failed', finished_at = ?2,
             payload = json_remove(payload, '$.needsSendPermission')
         WHERE account_id = ?1 AND {WAITS_FOR_PERMISSION}
           AND json_extract(payload, '$.needsSendPermission') = ?3
           AND json_extract(payload, '$.scheduled') IS NOT 1
         RETURNING id, last_error"
        ))?
        .query_map(params![account_id, now_ms(), scope(permission)], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    tx.commit()?;
    Ok(failed)
}
