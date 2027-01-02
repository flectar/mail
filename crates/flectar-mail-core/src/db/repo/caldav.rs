//! Calendar connections (each server an account syncs with) and the
//! collections they discovered. Credentials never live here: CalDAV app
//! passwords go to the keyring under their connection, Google and Microsoft
//! ride the account's OAuth tokens.

use crate::caldav::lies_in;
use crate::error::Result;
use crate::models::{Calendar, CalendarConnection, CalendarConnectionKind, CalendarOwner, now_ms};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::{BTreeSet, HashMap, HashSet};

macro_rules! connection_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, account_id, kind, base_url, username, principal_url, ",
            "home_set_url, enabled, last_error FROM calendar_connections ",
            $tail
        )
    };
}

macro_rules! calendar_select {
    ($tail:literal) => {
        concat!(
            "SELECT c.id, c.account_id, c.connection_id, k.kind, c.url, ",
            "c.display_name, COALESCE(c.own_color, c.color) AS color, ",
            "c.own_color IS NOT NULL AS color_here, c.read_only, c.keeps_events, ",
            "c.shared_in, k.owner_name, k.owner_address, c.enabled, c.is_default, ",
            "c.last_synced_at, c.shared_in AND EXISTS (SELECT 1 FROM jmap_calendars j ",
            "WHERE j.connection_id = c.connection_id AND j.remote_id = c.url ",
            "AND json_extract(j.object, '$.myRights.mayWriteOwn') = 1 ",
            "AND json_extract(j.object, '$.myRights.mayWriteAll') IS NOT 1) ",
            "AS plain_events_only FROM calendars c ",
            "JOIN calendar_connections k ON k.id = c.connection_id ",
            $tail
        )
    };
}

/// One connection's stored configuration.
#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    pub id: i64,
    pub account_id: i64,
    pub kind: CalendarConnectionKind,
    /// What the user entered for CalDAV; the provider's endpoint otherwise.
    pub base_url: String,
    pub username: String,
    pub principal_url: Option<String>,
    pub home_set_url: Option<String>,
    pub enabled: bool,
    pub last_error: Option<String>,
}

fn connection_row(row: &Row) -> rusqlite::Result<ConnectionConfig> {
    Ok(ConnectionConfig {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        kind: row.get("kind")?,
        base_url: row.get("base_url")?,
        username: row.get("username")?,
        principal_url: row.get("principal_url")?,
        home_set_url: row.get("home_set_url")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        last_error: row.get("last_error")?,
    })
}

/// Whose calendars a connection syncs, when they are someone else's.
pub(super) fn owner_of(row: &Row) -> rusqlite::Result<Option<CalendarOwner>> {
    let name: Option<String> = row.get("owner_name")?;
    let address = row.get("owner_address")?;
    Ok(name.map(|name| CalendarOwner { name, address }))
}

fn calendar_row(row: &Row) -> rusqlite::Result<Calendar> {
    Ok(Calendar {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        connection_id: row.get("connection_id")?,
        kind: row.get("kind")?,
        url: row.get("url")?,
        display_name: row.get("display_name")?,
        color: row.get("color")?,
        color_here: row.get("color_here")?,
        read_only: row.get::<_, i64>("read_only")? != 0,
        keeps_events: row.get("keeps_events")?,
        shared_in: row.get::<_, i64>("shared_in")? != 0,
        owner: owner_of(row)?,
        plain_events_only: row.get("plain_events_only")?,
        enabled: row.get::<_, i64>("enabled")? != 0,
        is_default: row.get::<_, i64>("is_default")? != 0,
        last_synced_at: row.get("last_synced_at")?,
    })
}

/// Store a new connection and return its id. `cfg.id` is ignored.
pub fn insert_connection(conn: &Connection, cfg: &ConnectionConfig) -> Result<i64> {
    conn.execute(
        "INSERT INTO calendar_connections
            (account_id, kind, base_url, username, principal_url, home_set_url, enabled)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            cfg.account_id,
            cfg.kind,
            cfg.base_url,
            cfg.username,
            cfg.principal_url,
            cfg.home_set_url,
            cfg.enabled as i64,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Replace a connection's server details after a successful discovery. The
/// last sync error no longer applies. Neither does what the principal
/// schedules for (see [`scheduling`]) once the connection signs in to
/// another server, as another user or to another principal: its next sync
/// asks again, and JMAP calendars that gave way to it are compared with it
/// anew (see [`super::jmap_calendars::events_all_in`]).
pub fn update_connection(conn: &Connection, cfg: &ConnectionConfig) -> Result<()> {
    conn.execute(
        "UPDATE jmap_calendar_offers SET gave_way_to = NULL
         WHERE gave_way_to = ?1 AND NOT EXISTS (
             SELECT 1 FROM calendar_connections
             WHERE id = ?1 AND base_url IS ?2 AND username IS ?3 AND principal_url IS ?4)",
        params![cfg.id, cfg.base_url, cfg.username, cfg.principal_url],
    )?;
    conn.execute(
        "UPDATE calendar_connections SET
            auto_schedule = CASE WHEN base_url IS ?2 AND username IS ?3
                AND principal_url IS ?4 THEN auto_schedule END,
            schedule_addresses = CASE WHEN base_url IS ?2 AND username IS ?3
                AND principal_url IS ?4 THEN schedule_addresses END,
            schedule_checked_at = CASE WHEN base_url IS ?2 AND username IS ?3
                AND principal_url IS ?4 THEN schedule_checked_at END,
            base_url = ?2, username = ?3, principal_url = ?4, home_set_url = ?5,
            enabled = ?6, last_error = NULL
         WHERE id = ?1",
        params![
            cfg.id,
            cfg.base_url,
            cfg.username,
            cfg.principal_url,
            cfg.home_set_url,
            cfg.enabled as i64,
        ],
    )?;
    Ok(())
}

pub fn get_connection(conn: &Connection, connection_id: i64) -> Result<Option<ConnectionConfig>> {
    conn.query_row(
        connection_select!("WHERE id = ?1"),
        params![connection_id],
        connection_row,
    )
    .optional()
    .map_err(Into::into)
}

/// How the connection's server schedules for the account, as last asked
/// ([`crate::caldav::discovery::scheduling`]), and when it was asked. None
/// until then.
pub fn scheduling(
    conn: &Connection,
    connection_id: i64,
) -> Result<Option<(crate::caldav::discovery::Scheduling, i64)>> {
    let row: Option<(Option<bool>, Option<String>, Option<i64>)> = conn
        .query_row(
            "SELECT auto_schedule, schedule_addresses, schedule_checked_at
             FROM calendar_connections WHERE id = ?1",
            params![connection_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((Some(auto_schedule), addresses, Some(checked_at))) = row else {
        return Ok(None);
    };
    let addresses = match addresses {
        Some(json) => serde_json::from_str(&json)?,
        None => Vec::new(),
    };
    Ok(Some((
        crate::caldav::discovery::Scheduling {
            auto_schedule,
            addresses,
        },
        checked_at,
    )))
}

/// Keeps what the principal of `connection` schedules for, as its server
/// said at `checked_at`. False, with nothing changed, when the connection
/// signs in to another server, as another user or to another principal
/// since it asked (see [`update_connection`]), or is gone.
pub fn set_scheduling(
    conn: &Connection,
    connection: &ConnectionConfig,
    scheduling: &crate::caldav::discovery::Scheduling,
    checked_at: i64,
) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE calendar_connections
         SET auto_schedule = ?2, schedule_addresses = ?3, schedule_checked_at = ?4
         WHERE id = ?1 AND base_url IS ?5 AND username IS ?6 AND principal_url IS ?7",
        params![
            connection.id,
            scheduling.auto_schedule,
            serde_json::to_string(&scheduling.addresses)?,
            checked_at,
            connection.base_url,
            connection.username,
            connection.principal_url,
        ],
    )?;
    Ok(changed > 0)
}

/// The account's own connection of `kind`, one other than CalDAV, which
/// exists at most once.
pub fn provider_connection(
    conn: &Connection,
    account_id: i64,
    kind: CalendarConnectionKind,
) -> Result<Option<ConnectionConfig>> {
    conn.query_row(
        connection_select!("WHERE account_id = ?1 AND kind = ?2 AND owner_name IS NULL"),
        params![account_id, kind],
        connection_row,
    )
    .optional()
    .map_err(Into::into)
}

/// Every connection of one account: the provider's first, then CalDAV
/// servers in the order they were added. Without those to others' calendars
/// on its JMAP server (see [`super::jmap_calendars::others`]).
pub fn account_connections(conn: &Connection, account_id: i64) -> Result<Vec<ConnectionConfig>> {
    let mut stmt = conn.prepare(connection_select!(
        "WHERE account_id = ?1 AND owner_name IS NULL ORDER BY kind = 'generic', id"
    ))?;
    let rows = stmt
        .query_map(params![account_id], connection_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The CalDAV servers whose calendars of a user sync here, each by its
/// address and the name it is signed in to with. One calendar's own address
/// brings none of the user's others, and names no principal.
pub fn caldav_sign_ins(conn: &Connection) -> Result<Vec<(String, String)>> {
    Ok(conn
        .prepare(
            "SELECT base_url, username FROM calendar_connections
             WHERE kind = 'generic' AND principal_url IS NOT NULL ORDER BY id",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Whether the account syncs with a calendar server, which a subscription's
/// file isn't.
pub fn account_has_connections(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM calendar_connections
                       WHERE account_id = ?1 AND kind <> 'subscription')",
        params![account_id],
        |row| row.get(0),
    )?)
}

/// The error that the last sync of each of the account's connections ended
/// with, if any, also of those to others' calendars. Not of those that are
/// off.
pub fn last_errors(conn: &Connection, account_id: i64) -> Result<Vec<Option<String>>> {
    Ok(conn
        .prepare(
            "SELECT last_error FROM calendar_connections
             WHERE account_id = ?1 AND enabled = 1 ORDER BY id",
        )?
        .query_map(params![account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Accounts with at least one connection that syncs.
pub fn accounts_with_enabled_connections(conn: &Connection) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT account_id FROM calendar_connections
         WHERE enabled = 1 ORDER BY account_id",
    )?;
    let rows = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Why a server turned down what goes up to it on its own, by connection. A
/// successful pull clears the connection's own error, not a rejected change:
/// that of an occurrence shows until it is saved successfully or its series
/// is removed, and an answer to an invitation until one is taken or the event
/// is over. The queue retains the original payload and error.
fn rejected(conn: &Connection) -> Result<HashMap<i64, String>> {
    let mut statement = conn.prepare(
        "SELECT c.connection_id, a.last_error, a.kind = 'cal_answer', c.display_name
         FROM pending_actions a
         JOIN calendar_events e ON e.id = json_extract(a.payload, '$.eventId')
         JOIN calendars c
           ON c.id = COALESCE(e.calendar_id, json_extract(a.payload, '$.calendarId'))
         WHERE e.deleted = 0 AND a.last_error IS NOT NULL
           AND ((a.kind = 'cal_occurrence' AND a.state = 'failed')
                OR (a.kind = 'cal_answer' AND a.state IN ('pending', 'failed') AND a.attempts > 0
                    AND (e.rrule IS NOT NULL OR COALESCE(e.ends_at, e.starts_at) > ?1)))
           AND NOT EXISTS (
               SELECT 1 FROM pending_actions newer
               WHERE newer.account_id = a.account_id AND newer.kind = a.kind
                 AND newer.id > a.id AND newer.state = 'done'
                 AND json_extract(newer.payload, '$.eventId') = e.id
                 AND json_extract(newer.payload, '$.occurrence') IS json_extract(a.payload, '$.occurrence'))
         ORDER BY a.id",
    )?;
    let rows = statement
        .query_map([now_ms()], |row| {
            let (error, answer): (String, bool) = (row.get(1)?, row.get(2)?);
            let calendar: Option<String> = row.get(3)?;
            let error = match calendar.as_deref().map(str::trim) {
                _ if !answer => error,
                Some(name) if !name.is_empty() => {
                    format!("Could not answer an invitation in {name} ({error})")
                }
                _ => format!("Could not answer an invitation ({error})"),
            };
            Ok((row.get(0)?, error))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Every connection for account settings, with its calendars' names. The
/// calendars others share with an account are part of what its own JMAP
/// server has, and so is what goes wrong with them.
pub fn list_connections(conn: &Connection) -> Result<Vec<CalendarConnection>> {
    let mut rejected = rejected(conn)?;
    let mut names: HashMap<i64, Vec<String>> = HashMap::new();
    for calendar in list_calendars(conn, None)? {
        names
            .entry(calendar.connection_id)
            .or_default()
            .push(calendar.display_name.unwrap_or_default());
    }
    let mut listed = |cfg: ConnectionConfig| CalendarConnection {
        calendars: names.remove(&cfg.id).unwrap_or_default(),
        id: cfg.id,
        account_id: cfg.account_id,
        kind: cfg.kind,
        base_url: cfg.base_url,
        username: cfg.username,
        enabled: cfg.enabled,
        last_error: cfg.last_error.or_else(|| rejected.remove(&cfg.id)),
        switches_to_jmap: false,
    };
    let mut stmt = conn.prepare(connection_select!(
        "WHERE owner_name IS NULL ORDER BY account_id, kind = 'generic', id"
    ))?;
    let mut connections = stmt
        .query_map([], |row| Ok(listed(connection_row(row)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stmt = conn.prepare(connection_select!(
        "WHERE owner_name IS NOT NULL ORDER BY owner_name COLLATE NOCASE, id"
    ))?;
    let others = stmt
        .query_map([], |row| Ok(listed(connection_row(row)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for theirs in others {
        let own = connections.iter_mut().find(|connection| {
            connection.account_id == theirs.account_id && connection.kind == theirs.kind
        });
        if let Some(own) = own {
            own.calendars.extend(theirs.calendars);
            own.last_error = own.last_error.take().or(theirs.last_error);
        }
    }
    Ok(connections)
}

/// Has the connection sync, or not. The account's own to a JMAP server
/// takes those to others' calendars there along.
pub fn set_connection_enabled(
    conn: &Connection,
    connection_id: i64,
    enabled: bool,
) -> Result<bool> {
    let mut changed = 0;
    for id in with_others(conn, connection_id)? {
        changed += conn.execute(
            "UPDATE calendar_connections SET enabled = ?2, last_error = NULL WHERE id = ?1",
            params![id, enabled as i64],
        )?;
    }
    Ok(changed > 0)
}

/// The connection `connection_id`, after those to others' calendars that
/// are there by it: on the same JMAP server, when it is the account's own.
fn with_others(conn: &Connection, connection_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT theirs.id FROM calendar_connections own
         JOIN calendar_connections theirs
           ON theirs.account_id = own.account_id AND theirs.kind = own.kind
              AND theirs.owner_name IS NOT NULL
         WHERE own.id = ?1 AND own.owner_name IS NULL
         ORDER BY theirs.id",
    )?;
    let mut ids = stmt
        .query_map([connection_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ids.push(connection_id);
    Ok(ids)
}

pub fn set_connection_error(
    conn: &Connection,
    connection_id: i64,
    error: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE calendar_connections SET last_error = ?2 WHERE id = ?1",
        params![connection_id, error],
    )?;
    Ok(())
}

/// Drop a connection with its collections; see [`forget_calendar`] for what
/// happens to their events. A pending secret move goes with it, and so do
/// others' calendars on the account's JMAP server.
pub fn remove_connection(conn: &Connection, connection_id: i64) -> Result<()> {
    for id in with_others(conn, connection_id)? {
        for calendar_id in connection_calendar_ids(conn, id)? {
            forget_calendar(conn, calendar_id)?;
        }
        conn.execute(
            "DELETE FROM calendar_connections WHERE id = ?1",
            params![id],
        )?;
    }
    Ok(())
}

/// Connections whose CalDAV password still waits under its account's
/// pre-connection keyring entry, as (connection id, account id).
pub fn pending_secret_moves(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut stmt = conn.prepare(
        "SELECT m.connection_id, k.account_id
         FROM calendar_secret_moves m
         JOIN calendar_connections k ON k.id = m.connection_id
         ORDER BY m.connection_id",
    )?;
    let rows = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn secret_move_pending(conn: &Connection, connection_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM calendar_secret_moves WHERE connection_id = ?1)",
        params![connection_id],
        |row| row.get(0),
    )?)
}

pub fn finish_secret_move(conn: &Connection, connection_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM calendar_secret_moves WHERE connection_id = ?1",
        params![connection_id],
    )?;
    Ok(())
}

/// Upsert a discovered collection of `connection`; returns its id. Existing
/// sync state (ctag/sync_token/enabled) survives re-discovery.
pub fn upsert_calendar(
    conn: &Connection,
    connection: &ConnectionConfig,
    url: &str,
    display_name: Option<&str>,
    color: Option<&str>,
    read_only: bool,
) -> Result<i64> {
    upsert_calendar_with_initial_enabled(
        conn,
        connection,
        url,
        display_name,
        color,
        read_only,
        true,
    )
}

/// Insert a newly discovered collection with the provider's initial
/// visibility. Existing local visibility and sync state always survive
/// re-discovery. A web address another connection of the account already
/// syncs is an error: callers keep each collection with one connection.
pub fn upsert_calendar_with_initial_enabled(
    conn: &Connection,
    connection: &ConnectionConfig,
    url: &str,
    display_name: Option<&str>,
    color: Option<&str>,
    read_only: bool,
    enabled: bool,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO calendars
            (account_id, connection_id, url, display_name, read_only, enabled)
         VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(connection_id, url) DO UPDATE SET
            display_name = excluded.display_name,
            read_only = excluded.read_only",
        params![
            connection.account_id,
            connection.id,
            url,
            display_name,
            read_only as i64,
            enabled as i64
        ],
    )?;
    let id = conn.query_row(
        "SELECT id FROM calendars WHERE connection_id = ?1 AND url = ?2",
        params![connection.id, url],
        |r| r.get(0),
    )?;
    take_server_color(conn, id, color)?;
    Ok(id)
}

/// Keep what the server says of a calendar's rights now (see
/// [`crate::caldav::discovery::Rights`]); what it doesn't say stays as it
/// was. Whether that changed anything.
pub fn set_calendar_rights(
    conn: &Connection,
    calendar_id: i64,
    rights: crate::caldav::discovery::Rights,
) -> Result<bool> {
    let read_only = rights.writable.map(|writable| !writable);
    let keeps_events = rights.removes.map(|removes| !removes);
    let changed = conn.execute(
        "UPDATE calendars
         SET read_only = COALESCE(?2, read_only), shared_in = COALESCE(?3, shared_in),
             keeps_events = COALESCE(?4, keeps_events)
         WHERE id = ?1
           AND (read_only IS NOT COALESCE(?2, read_only)
                OR shared_in IS NOT COALESCE(?3, shared_in)
                OR keeps_events IS NOT COALESCE(?4, keeps_events))",
        params![calendar_id, read_only, rights.shared_in, keeps_events],
    )?;
    Ok(changed > 0)
}

/// Take up what `connection`'s server lists now: the calendars it didn't
/// have, and the names and colors the others have there (see
/// [`take_server_color`]). What the user chose for those
/// stays, and so do calendars the list doesn't have. One that another
/// connection of the account syncs stays with that one. Nothing is stored
/// for a connection that was changed or removed meanwhile. Whether that
/// changed anything.
pub fn take_up_listed(
    conn: &Connection,
    connection: &ConnectionConfig,
    listed: &[crate::caldav::discovery::DiscoveredCalendar],
) -> Result<bool> {
    if !is_current(conn, connection)? {
        return Ok(false);
    }
    // Servers may spell one address in several ways.
    let mut known: HashMap<String, Calendar> = list_calendars(conn, Some(connection.account_id))?
        .into_iter()
        .map(|calendar| (crate::caldav::collection_identity(&calendar.url), calendar))
        .collect();
    let mut changed = false;
    for found in listed {
        let identity = crate::caldav::collection_identity(&found.url);
        if let Some(calendar) = known.get(&identity) {
            if calendar.connection_id != connection.id {
                continue;
            }
            let whose = crate::caldav::discovery::Rights {
                writable: None,
                ..found.rights
            };
            changed |= set_calendar_rights(conn, calendar.id, whose)?;
            changed |= take_server_name(conn, calendar.id, found.display_name.as_deref())?;
            changed |= take_server_color(conn, calendar.id, found.color.as_deref())?;
            continue;
        }
        let id = upsert_calendar(
            conn,
            connection,
            &found.url,
            found.display_name.as_deref(),
            found.color.as_deref(),
            found.rights.writable == Some(false),
        )?;
        set_calendar_rights(conn, id, found.rights)?;
        if let Some(calendar) = get_calendar(conn, id)? {
            known.insert(identity, calendar);
        }
        changed = true;
    }
    if changed {
        ensure_default_calendar(conn, connection.account_id, None)?;
    }
    Ok(changed)
}

/// Whether `connection` still reads the same home set of the same server.
fn is_current(conn: &Connection, connection: &ConnectionConfig) -> Result<bool> {
    Ok(get_connection(conn, connection.id)?.is_some_and(|now| {
        now.base_url == connection.base_url && now.home_set_url == connection.home_set_url
    }))
}

/// Have `connection` keep the home set at `home` instead of the one it has.
/// When the server says it is the user's own, `is_own`, the default calendar
/// goes there too (see [`leave_home_set`]). False, with nothing changed, when
/// the connection was changed or removed meanwhile.
pub fn set_home_set(
    conn: &Connection,
    connection: &ConnectionConfig,
    home: &str,
    is_own: bool,
) -> Result<bool> {
    if !is_current(conn, connection)? {
        return Ok(false);
    }
    conn.execute(
        "UPDATE calendar_connections SET home_set_url = ?2 WHERE id = ?1",
        params![connection.id, home],
    )?;
    if is_own && let Some(before) = &connection.home_set_url {
        let connection = ConnectionConfig {
            home_set_url: Some(home.to_owned()),
            ..connection.clone()
        };
        leave_home_set(conn, &connection, before)?;
    }
    Ok(true)
}

/// Take the default from a calendar in the home set `before`, which
/// `connection` kept until it found the user's own, and give it to the first
/// calendar there that takes events. The user could choose only among
/// somebody else's calendars, so theirs was no choice against their own.
pub fn leave_home_set(
    conn: &Connection,
    connection: &ConnectionConfig,
    before: &str,
) -> Result<()> {
    let home = connection.home_set_url.as_deref().unwrap_or_default();
    let calendars = connection_calendars(conn, connection.id)?;
    let leaves = calendars.iter().any(|calendar| {
        calendar.is_default && lies_in(&calendar.url, before) && !lies_in(&calendar.url, home)
    });
    if !leaves {
        return Ok(());
    }
    conn.execute(
        "UPDATE calendars SET is_default = 0 WHERE account_id = ?1",
        params![connection.account_id],
    )?;
    let first = own_calendars(conn, connection.account_id)?
        .into_iter()
        .map(|(calendar, _)| calendar)
        .filter(|calendar| calendar.connection_id == connection.id)
        .min_by_key(|calendar| (!calendar.enabled, calendar.id));
    ensure_default_calendar(
        conn,
        connection.account_id,
        first.map(|calendar| calendar.id),
    )
}

/// The events of the calendars `calendars`.
pub fn events_in(conn: &Connection, calendars: &[i64]) -> Result<HashSet<i64>> {
    let mut statement = conn.prepare("SELECT id FROM calendar_events WHERE calendar_id = ?1")?;
    let mut events = HashSet::new();
    for id in calendars {
        for event in statement.query_map(params![id], |row| row.get(0))? {
            events.insert(event?);
        }
    }
    Ok(events)
}

/// Forget the calendars `gone` of `connection`, which its server no longer
/// has (see [`forget_calendar`]). The account's default moves on when it was
/// one of them. An event of another calendar takes the place of a copy that
/// an invitation in the mail would keep here, as after all the calendars
/// moved to new addresses. Returns whether any went.
pub fn forget_gone_calendars(
    conn: &Connection,
    connection: &ConnectionConfig,
    gone: &[i64],
) -> Result<bool> {
    if !is_current(conn, connection)? {
        return Ok(false);
    }
    let mut changed = false;
    for &id in gone {
        if get_calendar(conn, id)?.is_some_and(|calendar| calendar.connection_id == connection.id) {
            let from_mail = conn
                .prepare(
                    "SELECT id FROM calendar_events
                     WHERE calendar_id = ?1 AND message_id IS NOT NULL",
                )?
                .query_map(params![id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            forget_calendar(conn, id)?;
            for event in from_mail {
                leave_to_other_copy(conn, connection, event)?;
            }
            changed = true;
        }
    }
    if changed {
        ensure_default_calendar(conn, connection.account_id, None)?;
    }
    Ok(changed)
}

/// Let the event `id`, which an invitation in the mail keeps here without a
/// calendar, go when a shown calendar of the account's own has it too: the
/// event there, one of `connection` first, is the message's from now on,
/// with the answer and the reminders chosen here. An answer that still waits
/// goes to the same connection only, and not over one given there.
fn leave_to_other_copy(conn: &Connection, connection: &ConnectionConfig, id: i64) -> Result<()> {
    struct Copy {
        id: i64,
        same_connection: bool,
        answered: bool,
        message_id: i64,
        answer: Option<String>,
        reminders: Option<String>,
    }
    let copy = conn
        .query_row(
            "SELECT copy.id, c.connection_id = ?2, copy.rsvp_status IS NOT NULL,
                    kept.message_id, kept.rsvp_status, kept.chosen_reminders
             FROM calendar_events kept
             JOIN calendar_events copy ON copy.account_id = kept.account_id
               AND copy.ical_uid = kept.ical_uid AND copy.deleted = 0
             JOIN calendars c ON c.id = copy.calendar_id AND c.enabled = 1 AND c.shared_in = 0
             WHERE kept.id = ?1 AND kept.message_id IS NOT NULL
             ORDER BY c.connection_id = ?2 DESC, copy.id LIMIT 1",
            params![id, connection.id],
            |row| {
                Ok(Copy {
                    id: row.get(0)?,
                    same_connection: row.get(1)?,
                    answered: row.get(2)?,
                    message_id: row.get(3)?,
                    answer: row.get(4)?,
                    reminders: row.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(copy) = copy else {
        return Ok(());
    };
    let answer_waits: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pending_actions
                        WHERE kind = 'cal_answer' AND state = 'pending'
                          AND json_extract(payload, '$.eventId') = ?1)",
        params![id],
        |row| row.get(0),
    )?;
    if answer_waits && copy.same_connection && !copy.answered {
        let answers = conn
            .prepare(
                "UPDATE pending_actions SET payload = json_set(payload, '$.eventId', ?2)
                 WHERE kind = 'cal_answer' AND state = 'pending'
                   AND json_extract(payload, '$.eventId') = ?1
                 RETURNING payload",
            )?
            .query_map(params![id, copy.id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        // The copy's text says it at once too, as when it is answered here.
        for answer in answers {
            write_answer(conn, copy.id, &serde_json::from_str(&answer)?)?;
        }
    }
    let answer = copy
        .answer
        .filter(|_| copy.same_connection || !answer_waits);
    conn.execute("DELETE FROM calendar_events WHERE id = ?1", params![id])?;
    conn.execute(
        "UPDATE calendar_events
         SET message_id = ?2, rsvp_status = COALESCE(rsvp_status, ?3),
             chosen_reminders = COALESCE(chosen_reminders, ?4)
         WHERE id = ?1",
        params![copy.id, copy.message_id, answer, copy.reminders],
    )?;
    if copy.reminders.is_some() {
        super::event_reminders::send_choice(conn, connection.account_id, copy.id)?;
    }
    Ok(())
}

/// Write `answer`, which waits to go up, into the text of the event `id`.
fn write_answer(
    conn: &Connection,
    id: i64,
    answer: &crate::caldav::task::QueuedAnswer,
) -> Result<()> {
    let raw = super::calendar::sync_row_for(conn, id)?.and_then(|row| row.ical_raw);
    // It says so when it goes up (see `push::occurrence_gone`).
    let raw = raw.filter(|raw| {
        let lacks = |original| crate::calendar::lacks_occurrence(raw, original);
        !answer.ends_without().is_some_and(lacks)
    });
    let (attendee, partstat) = (&answer.attendee, &answer.partstat);
    let answered = raw.and_then(|raw| match answer.occurrence {
        Some(occurrence) => {
            let now = crate::models::now_ms();
            crate::calendar::with_occurrence_partstat(&raw, occurrence, attendee, partstat, now)
        }
        None => crate::calendar::with_partstat(&raw, attendee, partstat),
    });
    if let Some(answered) = answered {
        super::calendar::set_ical_raw(conn, id, &answered)?;
    }
    Ok(())
}

/// Forget the connection's collections that are no longer advertised.
pub fn retain_calendars(
    conn: &Connection,
    connection_id: i64,
    urls: &HashSet<String>,
) -> Result<()> {
    let mut statement = conn.prepare("SELECT id, url FROM calendars WHERE connection_id = ?1")?;
    let calendars = statement
        .query_map(params![connection_id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for (id, url) in calendars {
        if !urls.contains(&url) {
            forget_calendar(conn, id)?;
        }
    }
    Ok(())
}

/// Stop syncing a collection. Its server copies go with it; what exists only
/// here stays as local events: mail invitations (which keep their
/// invitation's state, tombstones included) and edits that never reached
/// the server, to a whole event or to one occurrence of a series, which
/// become events of the user's own here, to edit or delete, or conflict
/// copies when another calendar of the account has the event. These are no
/// account's, as an event made without one is: with an account, their next
/// edit would go to its default calendar.
pub fn forget_calendar(conn: &Connection, calendar_id: i64) -> Result<()> {
    let Some(account_id) = conn
        .query_row(
            "SELECT account_id FROM calendars WHERE id = ?1",
            params![calendar_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(());
    };
    let open = super::actions::open_occurrence();
    let occurrences = conn
        .prepare(&format!(
            "SELECT a.id, e.id FROM pending_actions a
             JOIN calendar_events e ON e.id = json_extract(a.payload, '$.eventId')
             WHERE {open} AND e.calendar_id = ?1",
        ))?
        .query_map(params![calendar_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
    // The copies here read as changed while a change waits, but may not once
    // it failed for good and a pull brought the server's.
    let changed: BTreeSet<i64> = occurrences.iter().map(|&(_, event_id)| event_id).collect();
    for event_id in changed {
        crate::caldav::gone_dates::write_open(conn, event_id)?;
    }
    // A series whose occurrence changed isn't dirty: the change is in the
    // queue, and in the copy here. An occurrence that was only deleted is no
    // reason to keep the others. An edited event that belongs to a message
    // leaves it, as a calendar that is back takes over what does (see
    // `super::calendar::upsert_remote`). An invitation that is only answered
    // stays the message's.
    let kept = conn
        .prepare(&format!(
            "UPDATE calendar_events
         SET calendar_id = NULL, caldav_href = NULL, etag = NULL, dirty = 0, edited_fields = 0,
             server_raw = NULL, server_schedules = 0, is_local = 1, message_id = NULL,
             account_id = 0
         WHERE calendar_id = ?1 AND deleted = 0
           AND ((dirty = 1 AND (message_id IS NULL OR is_local = 1 OR edited_fields <> 0))
                OR id IN (SELECT json_extract(a.payload, '$.eventId') FROM pending_actions a
                          WHERE {open} AND json_extract(a.payload, '$.change') IS NOT NULL))
         RETURNING ical_uid",
        ))?
        .query_map(params![calendar_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    conn.execute(
        "UPDATE calendar_events
         SET calendar_id = NULL, caldav_href = NULL, etag = NULL, dirty = 0, edited_fields = 0,
             server_raw = NULL, server_schedules = 0
         WHERE calendar_id = ?1 AND message_id IS NOT NULL",
        params![calendar_id],
    )?;
    conn.execute(
        "DELETE FROM calendar_events WHERE calendar_id = ?1",
        params![calendar_id],
    )?;
    // No server is left to take them.
    for (id, _) in occurrences {
        conn.execute("DELETE FROM pending_actions WHERE id = ?1", params![id])?;
    }
    conn.execute("DELETE FROM calendars WHERE id = ?1", params![calendar_id])?;
    for uid in kept {
        if super::calendar::in_own_calendar(conn, account_id, &uid)? {
            super::calendar::set_kept_apart(conn, account_id, &uid)?;
        }
    }
    Ok(())
}

/// Hands a collection's events to the JMAP connection `to`, whose server
/// has the same calendars, as a switch to it does. The server's events wait
/// unfiled, with their ids, until the connection's first listing finds them
/// by their UIDs (see [`super::calendar::upsert_remote`]); those it doesn't
/// find go then (see [`super::jmap_calendars::settle_switched`]). What
/// exists only here stays as [`forget_calendar`] keeps it, and deletions
/// that never reached the server are undone there, as its event stays.
/// Edits of the server's events that never reached it must have been dealt
/// with first, or they stay as new events of the user's own.
pub fn hand_over_calendar(conn: &Connection, calendar_id: i64, to: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendar_events
         SET calendar_id = NULL, caldav_href = NULL, etag = NULL, dirty = 0, edited_fields = 0,
             server_raw = NULL,
             is_local = CASE WHEN message_id IS NULL THEN 1 ELSE is_local END,
             account_id = CASE WHEN message_id IS NULL THEN 0 ELSE account_id END
         WHERE calendar_id = ?1
           AND (message_id IS NOT NULL OR (dirty = 1 AND deleted = 0))",
        params![calendar_id],
    )?;
    conn.execute(
        "UPDATE calendar_events
         SET calendar_id = NULL, caldav_href = NULL, etag = NULL, server_raw = NULL,
             switched_to = ?2
         WHERE calendar_id = ?1 AND dirty = 0 AND deleted = 0",
        params![calendar_id, to],
    )?;
    conn.execute(
        "DELETE FROM calendar_events WHERE calendar_id = ?1",
        params![calendar_id],
    )?;
    conn.execute("DELETE FROM calendars WHERE id = ?1", params![calendar_id])?;
    Ok(())
}

fn connection_calendar_ids(conn: &Connection, connection_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT id FROM calendars WHERE connection_id = ?1")?;
    let rows = stmt
        .query_map(params![connection_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The calendars of one account or of all, in the sidebar's order: an
/// account's own, its default one first, then those others share with it,
/// each person's together.
pub fn list_calendars(conn: &Connection, account_id: Option<i64>) -> Result<Vec<Calendar>> {
    let mut stmt = conn.prepare(calendar_select!(
        "WHERE ?1 IS NULL OR c.account_id = ?1
         ORDER BY c.account_id, k.owner_name IS NOT NULL, k.owner_name COLLATE NOCASE,
                  CASE WHEN k.owner_name IS NOT NULL THEN k.id END,
                  c.is_default DESC, c.shared_in, c.display_name COLLATE NOCASE, c.id"
    ))?;
    let rows = stmt
        .query_map(params![account_id], calendar_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn connection_calendars(conn: &Connection, connection_id: i64) -> Result<Vec<Calendar>> {
    let mut stmt = conn.prepare(calendar_select!(
        "WHERE c.connection_id = ?1
         ORDER BY c.is_default DESC, c.shared_in, c.display_name COLLATE NOCASE, c.id"
    ))?;
    let rows = stmt
        .query_map(params![connection_id], calendar_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get_calendar(conn: &Connection, calendar_id: i64) -> Result<Option<Calendar>> {
    conn.query_row(
        calendar_select!("WHERE c.id = ?1"),
        params![calendar_id],
        calendar_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn set_calendar_enabled(conn: &Connection, calendar_id: i64, enabled: bool) -> Result<()> {
    conn.execute(
        "UPDATE calendars SET enabled = ?2 WHERE id = ?1",
        params![calendar_id, enabled as i64],
    )?;
    Ok(())
}

/// The calendars the calendar's filter hides, with None for the events kept
/// on this device alone.
pub fn calendars_out_of_view(conn: &Connection) -> Result<HashSet<Option<i64>>> {
    Ok(conn
        .prepare("SELECT calendar_id FROM calendars_out_of_view")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Hide a calendar from the calendar's views, or show it there again. A
/// calendar that is gone by now stays gone.
pub fn set_calendar_in_view(
    conn: &Connection,
    calendar_id: Option<i64>,
    in_view: bool,
) -> Result<()> {
    if in_view {
        conn.execute(
            "DELETE FROM calendars_out_of_view WHERE calendar_id IS ?1",
            params![calendar_id],
        )?;
    } else {
        conn.execute(
            "INSERT OR IGNORE INTO calendars_out_of_view (calendar_id)
             SELECT ?1 WHERE ?1 IS NULL OR EXISTS (SELECT 1 FROM calendars WHERE id = ?1)",
            params![calendar_id],
        )?;
    }
    Ok(())
}

/// Show every calendar in the calendar's views again.
pub fn show_calendars_in_view(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM calendars_out_of_view", [])?;
    Ok(())
}

/// Give a calendar a color. `here_alone` says that the user chose it and the
/// calendar's server doesn't have it: it then shows instead of the server's
/// until [`drop_own_color`].
pub fn set_calendar_color(
    conn: &Connection,
    calendar_id: i64,
    color: &str,
    here_alone: bool,
) -> Result<()> {
    conn.execute(
        if here_alone {
            "UPDATE calendars SET own_color = ?2 WHERE id = ?1"
        } else {
            "UPDATE calendars SET color = ?2, own_color = NULL WHERE id = ?1"
        },
        params![calendar_id, color],
    )?;
    Ok(())
}

/// Show a calendar in its server's color again instead of the one that this
/// device alone has.
pub fn drop_own_color(conn: &Connection, calendar_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendars SET own_color = NULL WHERE id = ?1",
        params![calendar_id],
    )?;
    Ok(())
}

/// Take over the name a calendar has on its server. A server that names none
/// leaves the calendar as it is. Whether that changed it.
pub fn take_server_name(conn: &Connection, calendar_id: i64, name: Option<&str>) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE calendars SET display_name = ?2
         WHERE id = ?1 AND ?2 IS NOT NULL AND display_name IS NOT ?2",
        params![calendar_id, name],
    )?;
    Ok(changed > 0)
}

/// Take over the color a calendar has on its server, which one that this
/// device alone has still hides. A server that names none leaves the calendar
/// as it is. Whether the calendar shows in another color now.
pub fn take_server_color(conn: &Connection, calendar_id: i64, color: Option<&str>) -> Result<bool> {
    let Some(color) = color.and_then(super::jmap_calendars::color) else {
        return Ok(false);
    };
    let shows = conn
        .query_row(
            "UPDATE calendars SET color = ?2 WHERE id = ?1 AND color IS NOT ?2
             RETURNING own_color IS NULL",
            params![calendar_id, color],
            |row| row.get(0),
        )
        .optional()?;
    Ok(shows.unwrap_or(false))
}

/// Give each calendar without a color one that no calendar of any account
/// has yet, nor the events on this device alone when there are any. The color
/// its server may name later replaces it.
pub fn color_the_rest(conn: &Connection) -> Result<()> {
    let mut taken = Vec::new();
    let mut without = Vec::new();
    for calendar in list_calendars(conn, None)? {
        match calendar.color {
            // As it will show: one stored by an earlier version may be the
            // shade Google's API says, or end in its opacity.
            Some(stored) => {
                let color = super::jmap_calendars::color(&stored).unwrap_or(stored);
                taken.push(match calendar.kind {
                    CalendarConnectionKind::Google => {
                        crate::calendar_colors::google_drawn(&color).to_owned()
                    }
                    _ => color,
                });
            }
            None => without.push(calendar.id),
        }
    }
    let on_this_device: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM calendar_events WHERE calendar_id IS NULL)",
        [],
        |row| row.get(0),
    )?;
    if on_this_device {
        taken.push(crate::calendar_colors::ON_THIS_DEVICE.to_owned());
    }
    for id in without {
        let color = crate::calendar_colors::unused(&taken);
        set_calendar_color(conn, id, color, false)?;
        taken.push(color.to_owned());
    }
    Ok(())
}

/// Exactly one default (new-event target) per account, whichever of its
/// own connections holds it. The old default goes first: SQLite checks
/// `idx_calendars_one_default` at each row an update changes, so a single
/// statement that sets the new default and clears the old one fails when
/// it reaches the new one first.
pub fn set_default_calendar(conn: &Connection, account_id: i64, calendar_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendars SET is_default = 0 WHERE account_id = ?1 AND is_default = 1 AND id <> ?2",
        params![account_id, calendar_id],
    )?;
    conn.execute(
        "UPDATE calendars SET is_default = 1 WHERE account_id = ?1 AND id = ?2",
        params![account_id, calendar_id],
    )?;
    Ok(())
}

/// The account's calendars that new events may go to without anyone choosing
/// one, each with whether its connection syncs: the user's own that take
/// events. A CalDAV server may list what others share along with those, by
/// calendar or in home sets of their own (see [`crate::caldav::listing`]), so
/// of its calendars only those in the home set the connection keeps count,
/// and none it says is somebody else's. What others share on a JMAP server
/// syncs by connections that [`account_connections`] leaves out.
fn own_calendars(conn: &Connection, account_id: i64) -> Result<Vec<(Calendar, bool)>> {
    let connections = account_connections(conn, account_id)?;
    Ok(list_calendars(conn, Some(account_id))?
        .into_iter()
        .filter(|calendar| !calendar.read_only)
        .filter_map(|calendar| {
            let connection = connections
                .iter()
                .find(|connection| connection.id == calendar.connection_id)?;
            let home = connection.home_set_url.as_ref();
            let own = connection.kind != CalendarConnectionKind::Generic
                || (!calendar.shared_in && home.is_none_or(|home| lies_in(&calendar.url, home)));
            own.then_some((calendar, connection.enabled))
        })
        .collect())
}

/// Where a new event without a chosen calendar goes: the account's default,
/// else one of the user's own (see [`own_calendars`]), preferring connections
/// that sync. Without one the event stays on this device until there is.
pub fn default_calendar(conn: &Connection, account_id: i64) -> Result<Option<Calendar>> {
    let chosen = conn
        .query_row(
            calendar_select!(
                "WHERE c.account_id = ?1 AND c.is_default = 1 AND c.enabled = 1
                   AND c.read_only = 0"
            ),
            params![account_id],
            calendar_row,
        )
        .optional()?;
    if chosen.is_some() {
        return Ok(chosen);
    }
    Ok(own_calendars(conn, account_id)?
        .into_iter()
        .filter(|(calendar, _)| calendar.enabled)
        .min_by_key(|(calendar, syncs)| (!syncs, calendar.id))
        .map(|(calendar, _)| calendar))
}

/// Give the account a default calendar when it has none: `preferred` when it
/// is one of those that may be (see [`own_calendars`]), else the first of
/// them. The user may choose any other calendar that takes events.
pub fn ensure_default_calendar(
    conn: &Connection,
    account_id: i64,
    preferred: Option<i64>,
) -> Result<()> {
    let has_default: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM calendars WHERE account_id = ?1 AND is_default = 1)",
        params![account_id],
        |row| row.get(0),
    )?;
    if has_default {
        return Ok(());
    }
    let chosen = own_calendars(conn, account_id)?
        .into_iter()
        .min_by_key(|(calendar, syncs)| {
            let is_preferred = Some(calendar.id) == preferred;
            (!is_preferred, !syncs, !calendar.enabled, calendar.id)
        });
    if let Some((calendar, _)) = chosen {
        set_default_calendar(conn, account_id, calendar.id)?;
    }
    Ok(())
}

pub fn set_sync_state(
    conn: &Connection,
    calendar_id: i64,
    ctag: Option<&str>,
    sync_token: Option<&str>,
    synced_at: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE calendars SET ctag = ?2, sync_token = ?3, last_synced_at = ?4 WHERE id = ?1",
        params![calendar_id, ctag, sync_token, synced_at],
    )?;
    Ok(())
}

/// (ctag, sync_token) as last stored.
pub fn sync_state(conn: &Connection, calendar_id: i64) -> Result<(Option<String>, Option<String>)> {
    conn.query_row(
        "SELECT ctag, sync_token FROM calendars WHERE id = ?1",
        params![calendar_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .map_err(Into::into)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::testutil;

    pub(crate) fn connection(account_id: i64, kind: CalendarConnectionKind) -> ConnectionConfig {
        ConnectionConfig {
            id: 0,
            account_id,
            kind,
            base_url: "https://dav.example.com/".into(),
            username: "me".into(),
            principal_url: None,
            home_set_url: None,
            enabled: true,
            last_error: None,
        }
    }

    /// Store a connection and return it with its id.
    pub(crate) fn add_connection(
        c: &Connection,
        account_id: i64,
        kind: CalendarConnectionKind,
    ) -> ConnectionConfig {
        let mut cfg = connection(account_id, kind);
        cfg.id = insert_connection(c, &cfg).unwrap();
        cfg
    }

    #[test]
    fn a_calendar_out_of_view_syncs_and_takes_that_with_it() {
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let add = |name: &str| {
            let url = format!("https://dav.example.com/cal/{name}/");
            upsert_calendar(&c, &cfg, &url, Some(name), None, false).unwrap()
        };
        let work = add("work");
        for _ in 0..2 {
            set_calendar_in_view(&c, Some(work), false).unwrap();
            set_calendar_in_view(&c, None, false).unwrap();
        }
        let hidden = |ids: &[Option<i64>]| ids.iter().copied().collect::<HashSet<_>>();
        assert_eq!(
            calendars_out_of_view(&c).unwrap(),
            hidden(&[Some(work), None])
        );
        assert!(get_calendar(&c, work).unwrap().unwrap().enabled);
        // Listed again by its server, it stays hidden.
        assert_eq!(add("work"), work);
        assert!(calendars_out_of_view(&c).unwrap().contains(&Some(work)));

        // One that is gone stays gone, and the next gets a number of its own.
        forget_calendar(&c, work).unwrap();
        assert_eq!(calendars_out_of_view(&c).unwrap(), hidden(&[None]));
        set_calendar_in_view(&c, Some(work), false).unwrap();
        assert_eq!(calendars_out_of_view(&c).unwrap(), hidden(&[None]));
        let next = add("next");
        assert_ne!(next, work);

        set_calendar_in_view(&c, Some(next), false).unwrap();
        set_calendar_in_view(&c, None, true).unwrap();
        assert_eq!(calendars_out_of_view(&c).unwrap(), hidden(&[Some(next)]));
        show_calendars_in_view(&c).unwrap();
        assert!(calendars_out_of_view(&c).unwrap().is_empty());
    }

    #[test]
    fn config_and_calendar_lifecycle() {
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        assert_eq!(accounts_with_enabled_connections(&c).unwrap(), vec![1]);

        let initially_hidden = upsert_calendar_with_initial_enabled(
            &c,
            &cfg,
            "https://dav.example.com/cal/hidden/",
            Some("Hidden"),
            None,
            true,
            false,
        )
        .unwrap();
        assert!(!get_calendar(&c, initially_hidden).unwrap().unwrap().enabled);
        // Provider re-discovery never overwrites the user's local choice.
        set_calendar_enabled(&c, initially_hidden, true).unwrap();
        upsert_calendar_with_initial_enabled(
            &c,
            &cfg,
            "https://dav.example.com/cal/hidden/",
            Some("Hidden renamed"),
            None,
            true,
            false,
        )
        .unwrap();
        assert!(get_calendar(&c, initially_hidden).unwrap().unwrap().enabled);
        set_calendar_enabled(&c, initially_hidden, false).unwrap();

        let a = upsert_calendar(
            &c,
            &cfg,
            "https://dav.example.com/cal/a/",
            Some("A"),
            None,
            false,
        )
        .unwrap();
        let b = upsert_calendar(
            &c,
            &cfg,
            "https://dav.example.com/cal/b/",
            Some("B"),
            None,
            false,
        )
        .unwrap();
        c.execute(
            "INSERT INTO calendar_events
             (account_id, ical_uid, starts_at, calendar_id, caldav_href, etag, dirty)
             VALUES (1, 'removed@test', 1000, ?1, '/cal/b/removed.ics', 'etag', 1)",
            params![b],
        )
        .unwrap();
        // Re-discovery keeps ids and sync state.
        set_sync_state(&c, a, Some("c1"), Some("t1"), 42).unwrap();
        let a2 = upsert_calendar(
            &c,
            &cfg,
            "https://dav.example.com/cal/a/",
            Some("A2"),
            None,
            false,
        )
        .unwrap();
        assert_eq!(a, a2);
        assert_eq!(
            sync_state(&c, a).unwrap(),
            (Some("c1".into()), Some("t1".into()))
        );
        let stored = get_calendar(&c, a).unwrap().unwrap();
        assert_eq!(
            (stored.connection_id, stored.kind),
            (cfg.id, CalendarConnectionKind::Generic)
        );

        // Its color is the server's, unless this device alone has it.
        for (here_alone, color) in [(false, "#123456"), (true, "#dc2626")] {
            set_calendar_color(&c, a, "#dc2626", here_alone).unwrap();
            upsert_calendar(
                &c,
                &cfg,
                "https://dav.example.com/cal/a/",
                Some("A3"),
                Some("#123456FF"),
                false,
            )
            .unwrap();
            assert_eq!(
                get_calendar(&c, a).unwrap().unwrap().color.as_deref(),
                Some(color)
            );
        }
        // It followed the server's meanwhile, and goes back to that.
        assert!(!take_server_color(&c, a, Some("#abcdef")).unwrap());
        let shown = |c: &Connection| {
            let calendar = get_calendar(c, a).unwrap().unwrap();
            (calendar.color.unwrap(), calendar.color_here)
        };
        assert_eq!(shown(&c), ("#dc2626".to_owned(), true));
        drop_own_color(&c, a).unwrap();
        assert_eq!(shown(&c), ("#abcdef".to_owned(), false));

        set_default_calendar(&c, 1, b).unwrap();
        assert_eq!(default_calendar(&c, 1).unwrap().unwrap().id, b);
        // Back to an older one too, which the update reaches first.
        set_default_calendar(&c, 1, a).unwrap();
        assert_eq!(default_calendar(&c, 1).unwrap().unwrap().id, a);
        set_default_calendar(&c, 1, b).unwrap();
        assert_eq!(default_calendar(&c, 1).unwrap().unwrap().id, b);
        set_calendar_enabled(&c, b, false).unwrap();
        // Default falls back to an enabled, writable calendar.
        assert_eq!(default_calendar(&c, 1).unwrap().unwrap().id, a);

        retain_calendars(
            &c,
            cfg.id,
            &HashSet::from(["https://dav.example.com/cal/a/".into()]),
        )
        .unwrap();
        assert_eq!(list_calendars(&c, Some(1)).unwrap().len(), 1);
        let detached: (Option<i64>, Option<String>, Option<String>, bool) = c
            .query_row(
                "SELECT calendar_id, caldav_href, etag, dirty
                 FROM calendar_events WHERE ical_uid = 'removed@test'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, i64>(3)? != 0,
                    ))
                },
            )
            .unwrap();
        assert_eq!(detached, (None, None, None, false));

        remove_connection(&c, cfg.id).unwrap();
        assert!(list_connections(&c).unwrap().is_empty());
        assert!(list_calendars(&c, Some(1)).unwrap().is_empty());
    }

    #[test]
    fn calendars_without_a_color_get_one_no_account_has() {
        use crate::calendar_colors::PALETTE;
        let c = testutil::calendar_conn();
        let mine = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let theirs = add_connection(&c, 2, CalendarConnectionKind::Exchange);
        let add = |connection, url: &str, color| {
            upsert_calendar(&c, connection, url, Some(url), color, false).unwrap()
        };
        let a = add(&mine, "a", None);
        let b = add(&mine, "b", None);
        let colored = add(&theirs, "c", Some(PALETTE[0]));
        let d = add(&theirs, "d", None);
        color_the_rest(&c).unwrap();
        let color = |id| get_calendar(&c, id).unwrap().unwrap().color.unwrap();
        assert_eq!(
            [a, b, colored, d].map(color),
            [PALETTE[1], PALETTE[2], PALETTE[0], PALETTE[3]]
        );
        // They keep it, but for the color the server names later.
        color_the_rest(&c).unwrap();
        assert_eq!(color(a), PALETTE[1]);
        add(&mine, "a", Some("#123456"));
        assert_eq!(color(a), "#123456");
        // Events in no calendar have the first of the palette.
        c.execute_batch(
            "UPDATE calendars SET color = NULL;
             INSERT INTO calendar_events (account_id, ical_uid, starts_at)
             VALUES (0, 'here@test', 1000);",
        )
        .unwrap();
        color_the_rest(&c).unwrap();
        assert_eq!(
            [a, b, colored, d].map(color),
            [PALETTE[1], PALETTE[2], PALETTE[3], PALETTE[4]]
        );
    }

    /// At the first start after an update no server was asked yet.
    #[test]
    fn calendars_without_a_color_avoid_those_that_others_will_show() {
        use crate::calendar_colors::PALETTE;
        let c = testutil::calendar_conn();
        let google = add_connection(&c, 1, CalendarConnectionKind::Google);
        let dav = add_connection(&c, 2, CalendarConnectionKind::Generic);
        let add = |connection, url: &str| {
            upsert_calendar(&c, connection, url, None, None, false).unwrap()
        };
        let store = |id: i64, color: &str| {
            c.execute(
                "UPDATE calendars SET color = ?2 WHERE id = ?1",
                params![id, color],
            )
            .unwrap();
        };
        let without = add(&dav, "without");
        let color = || get_calendar(&c, without).unwrap().unwrap().color.unwrap();
        // What Google's API says for the first of the palette.
        let there = add(&google, "google");
        store(there, "#9fc6e7");
        color_the_rest(&c).unwrap();
        assert_eq!(color(), PALETTE[1]);
        store(there, "#123456");
        store(add(&dav, "opaque"), "#4285F4FF");
        c.execute("UPDATE calendars SET color = NULL WHERE id = ?1", [without])
            .unwrap();
        color_the_rest(&c).unwrap();
        assert_eq!(color(), PALETTE[1]);
    }

    #[test]
    fn a_series_keeps_an_unsent_change_to_one_occurrence() {
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let url = |name: &str| format!("https://dav.example.com/cal/{name}/");
        let gone = upsert_calendar(&c, &cfg, &url("gone"), None, None, false).unwrap();
        let kept = upsert_calendar(&c, &cfg, &url("kept"), None, None, false).unwrap();
        let series = |uid: &str, calendar: i64| {
            c.execute(
                "INSERT INTO calendar_events
                 (account_id, ical_uid, starts_at, rrule, calendar_id, caldav_href, ical_raw)
                 VALUES (1, ?1, 1000, 'FREQ=DAILY', ?2, ?1, 'changed here')",
                params![uid, calendar],
            )
            .unwrap();
            c.last_insert_rowid()
        };
        let queue = |event: i64, change: serde_json::Value, state: &str| {
            let payload = serde_json::json!({
                "eventId": event, "occurrence": 1000, "change": change, "at": 1,
            });
            let id = crate::db::repo::actions::enqueue(
                &c,
                1,
                "cal_occurrence",
                None,
                None,
                &payload,
                None,
            )
            .unwrap();
            crate::db::repo::actions::set_state(&c, id, state, None).unwrap();
        };
        let changed = serde_json::json!({ "summary": "Moved" });
        for state in ["pending", "inflight", "done"] {
            queue(series(state, gone), changed.clone(), state);
        }
        queue(series("deleted", gone), serde_json::Value::Null, "pending");
        // The server's copy came here again since this one failed.
        let failed = series("failed", gone);
        c.execute(
            "UPDATE calendar_events SET ical_raw = ?2 WHERE id = ?1",
            params![
                failed,
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:failed\r\n\
                 DTSTART:19700101T000001Z\r\nDTEND:19700101T010001Z\r\nRRULE:FREQ=DAILY\r\n\
                 SUMMARY:Lunch\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            ],
        )
        .unwrap();
        queue(failed, changed.clone(), "failed");
        series("untouched", gone);
        queue(series("elsewhere", kept), changed.clone(), "pending");
        // Made here, and not filed in a calendar yet.
        let unfiled = series("unfiled", kept);
        c.execute(
            "UPDATE calendar_events SET calendar_id = NULL, caldav_href = NULL, dirty = 1
             WHERE id = ?1",
            params![unfiled],
        )
        .unwrap();
        queue(unfiled, changed, "pending");

        forget_calendar(&c, gone).unwrap();

        let mut left: Vec<(String, Option<i64>, bool, String)> = c
            .prepare(
                "SELECT ical_uid, calendar_id, is_local, ical_raw FROM calendar_events
                 ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let copy = "changed here".to_owned();
        let at = left.iter().position(|row| row.0 == "failed").unwrap();
        let (_, calendar, local, raw) = left.remove(at);
        assert_eq!((calendar, local), (None, true));
        assert!(raw.contains("SUMMARY:Moved"), "{raw}");
        assert_eq!(
            left,
            [
                ("pending".to_owned(), None, true, copy.clone()),
                ("inflight".to_owned(), None, true, copy.clone()),
                ("elsewhere".to_owned(), Some(kept), false, copy.clone()),
                ("unfiled".to_owned(), None, false, copy),
            ]
        );
        let waiting = crate::db::repo::actions::waiting_occurrences(&c, 1).unwrap();
        assert_eq!(waiting.len(), 2, "those of the forgotten calendar are gone");
        let open = crate::db::repo::actions::open_occurrences(&c, failed).unwrap();
        assert!(open.is_empty(), "{open:?}");
    }

    /// A switch to the server's JMAP calendars keeps them the same way.
    #[test]
    fn what_a_switch_leaves_here_is_no_accounts() {
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let url = "https://dav.example.com/cal/work/";
        let calendar = upsert_calendar(&c, &cfg, url, None, None, false).unwrap();
        let to = add_connection(&c, 1, CalendarConnectionKind::Generic).id;
        c.execute(
            "INSERT INTO calendar_events
                 (account_id, ical_uid, summary, starts_at, calendar_id, is_local, dirty)
             VALUES (1, 'new', 'New', 1000, ?1, 1, 1),
                    (1, 'theirs', 'Theirs', 1000, ?1, 0, 0)",
            params![calendar],
        )
        .unwrap();

        hand_over_calendar(&c, calendar, to).unwrap();

        let left: Vec<(String, i64)> = c
            .prepare("SELECT ical_uid, account_id FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(left, [("new".to_owned(), 0), ("theirs".to_owned(), 1)]);
    }

    /// A change of one date of the series `event` that waits to go up.
    fn queue_change(c: &Connection, event: i64) {
        let payload = serde_json::json!({
            "eventId": event, "occurrence": 1000, "change": { "summary": "Mine once" },
        });
        let kind = "cal_occurrence";
        crate::db::repo::actions::enqueue(c, 1, kind, None, None, &payload, None).unwrap();
    }

    /// The conflict copy of the event `uid`, which is no account's.
    fn conflict_copy(c: &Connection, uid: &str) -> crate::db::repo::calendar::SyncRow {
        let id = c
            .query_row(
                "SELECT id FROM calendar_events
                 WHERE account_id = 0 AND ical_uid LIKE ?1 || '-conflict-%'
                   AND summary = 'Mine (conflict copy)'",
                params![uid],
                |row| row.get(0),
            )
            .unwrap();
        crate::db::repo::calendar::sync_row_for(c, id)
            .unwrap()
            .unwrap()
    }

    /// When another calendar has the event already, as after a move to a new
    /// address, the change is kept apart as the calendar goes. An edited
    /// event stays also when it belongs to a message.
    #[test]
    fn a_change_kept_beside_another_calendars_copy_is_a_conflict_copy() {
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let url = |name: &str| format!("https://dav.example.com/cal/{name}/");
        let gone = upsert_calendar(&c, &cfg, &url("gone"), None, None, false).unwrap();
        let moved = upsert_calendar(&c, &cfg, &url("moved"), None, None, false).unwrap();
        // Its UID, message, whether it is edited, and whether one date is.
        let rows = [
            ("edited", None, true, false),
            ("one date", None, false, true),
            ("edited, of a message", Some(7), true, false),
            ("one date, of a message", Some(8), false, true),
            ("answered", Some(9), false, false),
            ("only here", None, true, false),
        ];
        for (uid, message, edited, one_date) in rows {
            c.execute(
                "INSERT INTO calendar_events
                 (account_id, ical_uid, summary, starts_at, rrule, calendar_id, caldav_href,
                  message_id, dirty, edited_fields)
                 VALUES (1, ?1, 'Mine', 1000, 'FREQ=DAILY', ?2, ?1, ?3, ?4, ?5)",
                params![uid, gone, message, edited || uid == "answered", edited],
            )
            .unwrap();
            if one_date {
                queue_change(&c, c.last_insert_rowid());
            }
            if uid != "only here" {
                c.execute(
                    "INSERT INTO calendar_events
                     (account_id, ical_uid, summary, starts_at, calendar_id, caldav_href)
                     VALUES (1, ?1, 'Theirs', 1000, ?2, ?1)",
                    params![uid, moved],
                )
                .unwrap();
            }
        }

        assert!(forget_gone_calendars(&c, &cfg, &[gone]).unwrap());

        for (uid, _, edited, one_date) in rows {
            if (edited || one_date) && uid != "only here" {
                assert_eq!(conflict_copy(&c, uid).event.calendar_id, None, "{uid}");
            }
        }
        // Everything else is as the calendar that is left has it, but for the
        // change no other calendar has the event of.
        let left: Vec<(String, String, bool)> = c
            .prepare(
                "SELECT ical_uid, summary, calendar_id IS NULL FROM calendar_events
                 WHERE ical_uid NOT LIKE '%-conflict-%' ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected: Vec<_> = rows
            .iter()
            .map(|(uid, ..)| {
                let here = *uid == "only here";
                let title = if here { "Mine" } else { "Theirs" };
                ((*uid).to_owned(), title.to_owned(), here)
            })
            .collect();
        assert_eq!(left, expected);
    }

    /// Another network may reach a server that this one didn't.
    #[test]
    fn a_failed_sync_of_someones_calendars_is_known_too() {
        let c = testutil::calendar_conn();
        c.execute_batch(
            "INSERT INTO calendar_connections
               (account_id, kind, base_url, remote_account_id, owner_name, enabled, last_error)
             VALUES (1, 'jmap', 'https://jmap.test/', 'mine', NULL, 1, NULL),
                    (1, 'jmap', 'https://jmap.test/', 'anns', 'Ann', 1, 'offline'),
                    (1, 'google', 'https://google.test/', NULL, NULL, 0, 'off'),
                    (2, 'google', 'https://google.test/', NULL, NULL, 1, 'other account');",
        )
        .unwrap();
        assert_eq!(
            last_errors(&c, 1).unwrap(),
            [None, Some("offline".to_owned())]
        );
    }

    #[test]
    fn calendars_others_share_come_after_the_users_own() {
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        for (name, shared) in [
            ("Birthdays", true),
            ("work", false),
            ("Allotment", true),
            ("Family", false),
        ] {
            let url = format!("https://a.example/{name}/");
            let id = upsert_calendar(&c, &cfg, &url, Some(name), None, false).unwrap();
            c.execute(
                "UPDATE calendars SET shared_in = ?2 WHERE id = ?1",
                params![id, shared],
            )
            .unwrap();
        }
        c.execute(
            "UPDATE calendars SET is_default = display_name = 'work'",
            [],
        )
        .unwrap();
        let sorted = ["work", "Family", "Allotment", "Birthdays"];
        for calendars in [
            list_calendars(&c, Some(1)).unwrap(),
            list_calendars(&c, None).unwrap(),
            connection_calendars(&c, cfg.id).unwrap(),
        ] {
            let names: Vec<_> = calendars
                .iter()
                .filter_map(|c| c.display_name.as_deref())
                .collect();
            assert_eq!(names, sorted);
        }
    }

    /// Whether the server says whose a calendar is or only keeps it in
    /// another home set, new events go there only when the user says so.
    #[test]
    fn the_app_chooses_no_calendar_of_somebody_else() {
        for says_so in [true, false] {
            let c = testutil::calendar_conn();
            let mut cfg = connection(1, CalendarConnectionKind::Generic);
            cfg.home_set_url = Some("https://a.example/me/".into());
            cfg.id = insert_connection(&c, &cfg).unwrap();
            let add = |url: &str| upsert_calendar(&c, &cfg, url, None, None, false).unwrap();
            // Theirs came first.
            let theirs = add(if says_so {
                "https://a.example/me/kim.plans/"
            } else {
                "https://a.example/kim/plans/"
            });
            c.execute(
                "UPDATE calendars SET shared_in = ?2 WHERE id = ?1",
                params![theirs, says_so],
            )
            .unwrap();
            let default = || default_calendar(&c, 1).unwrap().map(|calendar| calendar.id);
            ensure_default_calendar(&c, 1, Some(theirs)).unwrap();
            assert_eq!(default(), None);
            let mine = add("https://a.example/me/work/");
            ensure_default_calendar(&c, 1, None).unwrap();
            assert_eq!(default(), Some(mine));

            set_calendar_enabled(&c, mine, false).unwrap();
            assert_eq!(default(), None);
            set_calendar_enabled(&c, mine, true).unwrap();
            assert_eq!(default(), Some(mine));
            assert!(forget_gone_calendars(&c, &cfg, &[mine]).unwrap());
            assert_eq!(default(), None);
            // It is back.
            let mine = add("https://a.example/me/work/");
            ensure_default_calendar(&c, 1, None).unwrap();
            assert_eq!(default(), Some(mine));

            set_default_calendar(&c, 1, theirs).unwrap();
            ensure_default_calendar(&c, 1, None).unwrap();
            assert_eq!(default(), Some(theirs));
        }
    }

    /// An answer the organizer hasn't heard of yet doesn't read as given
    /// where it can't go any more.
    #[test]
    fn a_waiting_answer_goes_to_the_same_connection_and_not_over_another() {
        for (same_connection, shared, answered, waits) in [
            (true, false, None, true),
            (false, false, None, true),
            (false, false, None, false),
            (true, false, Some("DECLINED"), true),
            (true, true, None, true),
        ] {
            let c = testutil::calendar_conn();
            let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
            let other = add_connection(&c, 1, CalendarConnectionKind::Generic);
            let gone = upsert_calendar(&c, &cfg, "https://a.example/old/", None, None, false);
            let gone = gone.unwrap();
            let home = if same_connection { &cfg } else { &other };
            let left = upsert_calendar(&c, home, "https://a.example/new/", None, None, false);
            let left = left.unwrap();
            c.execute(
                "UPDATE calendars SET shared_in = ?2 WHERE id = ?1",
                params![left, shared],
            )
            .unwrap();
            c.execute(
                "INSERT INTO calendar_events
                 (id, account_id, ical_uid, starts_at, calendar_id, caldav_href, message_id,
                  rsvp_status)
                 VALUES (1, 1, 'meeting', 1000, ?1, 'a', 5, 'ACCEPTED'),
                        (2, 1, 'meeting', 1000, ?2, 'a', NULL, ?3)",
                params![gone, left, answered],
            )
            .unwrap();
            let payload = serde_json::json!({
                "eventId": 1, "partstat": "ACCEPTED", "attendee": "me@test.dev",
                "comment": null, "notify": true,
            });
            let state = if waits { "pending" } else { "done" };
            let queue = crate::db::repo::actions::enqueue;
            let action = queue(&c, 1, "cal_answer", None, None, &payload, None).unwrap();
            crate::db::repo::actions::set_state(&c, action, state, None).unwrap();

            assert!(forget_gone_calendars(&c, &cfg, &[gone]).unwrap());

            let case = format!("{same_connection} {shared} {answered:?} {waits}");
            let events: Vec<(i64, Option<i64>, Option<String>)> = c
                .prepare("SELECT id, message_id, rsvp_status FROM calendar_events ORDER BY id")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let accepted = Some("ACCEPTED".to_owned());
            let goes_along = same_connection && !shared && answered.is_none();
            let expected = if shared {
                // Somebody else's calendar takes nothing over.
                vec![(1, Some(5), accepted), (2, None, None)]
            } else {
                let answer = answered.map(str::to_owned);
                let answer = answer.or(accepted.filter(|_| goes_along || !waits));
                vec![(2, Some(5), answer)]
            };
            assert_eq!(events, expected, "{case}");
            let named: i64 = c
                .query_row(
                    "SELECT json_extract(payload, '$.eventId') FROM pending_actions",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(named, if goes_along { 2 } else { 1 }, "{case}");
        }
    }

    /// The server's copy comes beside a change kept here, and takes over
    /// what holds none: an invitation, and an event only added from mail.
    #[test]
    fn a_calendar_that_is_back_leaves_the_changes_kept_here_alone() {
        use crate::db::repo::calendar::{get, upsert_remote};
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let url = "https://dav.example.com/cal/team/";
        let calendar = upsert_calendar(&c, &cfg, url, None, None, false).unwrap();
        let ics = |uid: &str, title: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
                 SUMMARY:{title}\r\nDTSTART:20270801T090000Z\r\nRRULE:FREQ=DAILY\r\n\
                 END:VEVENT\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:{title} once\r\n\
                 RECURRENCE-ID:20270802T090000Z\r\nDTSTART:20270802T100000Z\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        // Its UID, message, whether it is the user's own, edited, answered.
        let rows = [
            ("edited", None, false, true, None),
            ("one date", None, false, false, None),
            ("added and edited", Some(7), true, true, None),
            ("added", Some(8), true, false, None),
            ("invitation", Some(9), false, true, Some("ACCEPTED")),
        ];
        for (uid, message, own, dirty, answer) in rows {
            let raw = ics(uid, "Mine");
            let starts_at = crate::calendar::parse_ics(&raw)[0].starts_at_ms;
            c.execute(
                "INSERT INTO calendar_events
                 (account_id, ical_uid, summary, starts_at, rrule, calendar_id, caldav_href,
                  ical_raw, message_id, is_local, dirty, rsvp_status)
                 VALUES (1, ?1, 'Mine', ?2, 'FREQ=DAILY', ?3, ?1, ?4, ?5, ?6, ?7, ?8)",
                params![uid, starts_at, calendar, raw, message, own, dirty, answer],
            )
            .unwrap();
            if uid == "one date" {
                queue_change(&c, c.last_insert_rowid());
            }
        }
        forget_calendar(&c, calendar).unwrap();
        let back = upsert_calendar(&c, &cfg, url, None, None, false).unwrap();

        for _ in 0..2 {
            for (uid, ..) in rows {
                let raw = ics(uid, "Theirs");
                let event = crate::calendar::parse_ics(&raw).remove(0);
                upsert_remote(&c, 1, back, uid, "\"1\"", &raw, &event).unwrap();
            }
        }

        for (id, (uid, ..)) in (1..).zip(rows) {
            let kept = ["edited", "one date", "added and edited"].contains(&uid);
            if !kept {
                let event = get(&c, id).unwrap().unwrap();
                assert_eq!(event.summary.as_deref(), Some("Theirs"), "{uid}");
                assert_eq!(event.calendar_id, Some(back), "{uid}");
                continue;
            }
            let copy = conflict_copy(&c, uid);
            assert_eq!(copy.event.calendar_id, None, "{uid}");
            // Another event now, all through its text.
            let own = crate::calendar::parse_ics(copy.ical_raw.as_deref().unwrap());
            assert_eq!(own.len(), 2, "{uid}");
            assert!(own.iter().all(|event| event.uid == copy.ical_uid), "{uid}");
            assert_eq!(own[1].summary.as_deref(), Some("Mine once"), "{uid}");
        }
        let answer = get(&c, 5).unwrap().unwrap().rsvp_status;
        assert_eq!(answer.as_deref(), Some("ACCEPTED"));
        let all: i64 = c
            .query_row("SELECT COUNT(*) FROM calendar_events", [], |row| row.get(0))
            .unwrap();
        assert_eq!(all, 5 + 3, "the server's copies of the three kept");
    }

    #[test]
    fn one_account_syncs_several_servers() {
        let c = testutil::calendar_conn();
        let google = add_connection(&c, 1, CalendarConnectionKind::Google);
        let shared = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let other = add_connection(&c, 1, CalendarConnectionKind::Generic);
        assert!(
            insert_connection(&c, &connection(1, CalendarConnectionKind::Google)).is_err(),
            "an account signs in to Google once"
        );
        let mine = upsert_calendar(&c, &google, "https://g/me", Some("Me"), None, false).unwrap();
        upsert_calendar(
            &c,
            &shared,
            "https://dav/shared/",
            Some("Team"),
            None,
            false,
        )
        .unwrap();
        // The same collection stays with the connection that synced it first.
        assert!(upsert_calendar(&c, &other, "https://g/me", Some("Me"), None, false).is_err());
        assert_eq!(
            get_calendar(&c, mine).unwrap().unwrap().connection_id,
            google.id
        );

        let listed = list_connections(&c).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|connection| (connection.id, connection.calendars.clone()))
                .collect::<Vec<_>>(),
            vec![
                (google.id, vec!["Me".to_owned()]),
                (shared.id, vec!["Team".to_owned()]),
                (other.id, Vec::new()),
            ]
        );
        assert_eq!(
            account_connections(&c, 1)
                .unwrap()
                .iter()
                .map(|connection| connection.id)
                .collect::<Vec<_>>(),
            vec![google.id, shared.id, other.id]
        );

        ensure_default_calendar(&c, 1, None).unwrap();
        assert_eq!(default_calendar(&c, 1).unwrap().unwrap().id, mine);
        remove_connection(&c, google.id).unwrap();
        assert!(default_calendar(&c, 1).unwrap().is_some());
        ensure_default_calendar(&c, 1, None).unwrap();
        let calendars = list_calendars(&c, Some(1)).unwrap();
        assert_eq!(calendars.len(), 1);
        assert!(calendars[0].is_default);
        assert_eq!(calendars[0].connection_id, shared.id);
    }

    /// Why a server turned down an answer to an invitation shows until it
    /// takes one or there is nothing left to answer.
    #[test]
    fn a_refused_answer_shows_until_one_is_taken_or_the_event_is_over() {
        const HOUR: i64 = 3_600_000;
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let url = "https://dav.example.com/cal/planning/";
        let calendar = upsert_calendar(&c, &cfg, url, Some("Planning"), None, false).unwrap();
        let event = |uid: &str, start: i64, calendar: Option<i64>| {
            crate::db::repo::calendar::insert_local(
                &c,
                1,
                calendar,
                uid,
                "Meeting",
                None,
                None,
                None,
                None,
                "ann@example.test",
                &[],
                start,
                start + HOUR,
                false,
            )
            .unwrap()
        };
        let now = now_ms();
        let held = Some(calendar);
        let coming = event("coming@example.test", now + HOUR, held);
        let over = event("over@example.test", now - 2 * HOUR, held);
        let series = event("series@example.test", now - 48 * HOUR, held);
        let mailed = event("mailed@example.test", now + HOUR, None);
        c.execute(
            "UPDATE calendar_events SET rrule = 'FREQ=DAILY' WHERE id = ?1",
            [series],
        )
        .unwrap();
        let answer = |event: i64, occurrence: Option<i64>, state: &str, attempts: i64| {
            // One known from its mail alone names a calendar with its series.
            let answered_in = (event == mailed).then_some(calendar);
            let payload = serde_json::json!({
                "eventId": event, "occurrence": occurrence, "calendarId": answered_in,
            });
            let action =
                crate::db::repo::actions::enqueue(&c, 1, "cal_answer", None, None, &payload, None)
                    .unwrap();
            c.execute(
                "UPDATE pending_actions SET state = ?2, attempts = ?3, last_error = ?4
                 WHERE id = ?1",
                params![action, state, attempts, (state != "done").then_some("no")],
            )
            .unwrap();
        };
        let shown = || list_connections(&c).unwrap().remove(0).last_error;
        let refused = Some("Could not answer an invitation in Planning (no)".to_owned());

        // One the server couldn't be asked for yet, and one too late.
        answer(coming, None, "pending", 0);
        answer(over, None, "failed", 8);
        assert_eq!(shown(), None);
        for (event, state, attempts) in [
            (coming, "pending", 1),
            (coming, "failed", 8),
            (mailed, "failed", 8),
        ] {
            answer(event, None, state, attempts);
            assert_eq!(shown(), refused, "{state}");
            answer(event, None, "done", 0);
            assert_eq!(shown(), None, "{state}");
        }
        // The answer to a series isn't the one to an occurrence of it.
        answer(series, Some(now + HOUR), "failed", 8);
        answer(series, None, "done", 0);
        assert_eq!(shown(), refused);
        answer(series, Some(now + HOUR), "done", 0);
        assert_eq!(shown(), None);
    }

    #[test]
    fn forgetting_a_calendar_keeps_only_what_exists_here() {
        let c = testutil::calendar_conn();
        let cfg = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let calendar =
            upsert_calendar(&c, &cfg, "https://dav/cal/", Some("Cal"), None, false).unwrap();
        for (uid, message_id, dirty, deleted) in [
            ("synced", None, 0, 0),
            ("edited", None, 1, 0),
            ("deleting", None, 0, 1),
            ("invite", Some(7), 0, 0),
            ("declined-invite", Some(8), 1, 1),
        ] {
            c.execute(
                "INSERT INTO calendar_events
                    (account_id, ical_uid, starts_at, calendar_id, caldav_href, etag,
                     message_id, dirty, deleted, server_raw)
                 VALUES (1, ?1, 1000, ?2, '/cal/' || ?1, 'etag', ?3, ?4, ?5, 'copy')",
                params![uid, calendar, message_id, dirty, deleted],
            )
            .unwrap();
        }

        remove_connection(&c, cfg.id).unwrap();

        // (uid, calendar, href, dirty, deleted)
        type EventState = (String, Option<i64>, Option<String>, bool, bool);
        let rows: Vec<EventState> = c
            .prepare(
                "SELECT ical_uid, calendar_id, caldav_href, dirty, deleted
                 FROM calendar_events ORDER BY ical_uid",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, i64>(3)? != 0,
                    row.get::<_, i64>(4)? != 0,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                ("declined-invite".into(), None, None, false, true),
                ("edited".into(), None, None, false, false),
                ("invite".into(), None, None, false, false),
            ]
        );
        // The edit that stayed here is the user's own event now, and the
        // invitations stay invitations. No server copy is kept for any.
        let kept: Vec<(String, bool, Option<String>)> = c
            .prepare("SELECT ical_uid, is_local, server_raw FROM calendar_events ORDER BY ical_uid")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get::<_, i64>(1)? != 0, row.get(2)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            kept,
            vec![
                ("declined-invite".into(), false, None),
                ("edited".into(), true, None),
                ("invite".into(), false, None),
            ]
        );
        assert!(get_connection(&c, cfg.id).unwrap().is_none());
    }

    #[test]
    fn secret_moves_finish_once_and_leave_with_their_connection() {
        let c = testutil::calendar_conn();
        let first = add_connection(&c, 1, CalendarConnectionKind::Generic);
        let second = add_connection(&c, 2, CalendarConnectionKind::Generic);
        c.execute(
            "INSERT INTO calendar_secret_moves (connection_id) VALUES (?1), (?2)",
            params![first.id, second.id],
        )
        .unwrap();
        assert_eq!(
            pending_secret_moves(&c).unwrap(),
            vec![(first.id, 1), (second.id, 2)]
        );
        finish_secret_move(&c, first.id).unwrap();
        assert!(!secret_move_pending(&c, first.id).unwrap());
        remove_connection(&c, second.id).unwrap();
        assert!(pending_secret_moves(&c).unwrap().is_empty());
    }
}
