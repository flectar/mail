//! Calendars of JMAP accounts (draft-ietf-jmap-calendars) as this device
//! keeps them (see calendar migration 15). The account's server is a
//! connection of the `jmap` kind, which holds where the calendars are on
//! the server and how far their sync got. Every calendar the server has is
//! kept as the server sent it, and those the user subscribed to are
//! calendars here, whose `url` is the calendar's id. So is every event in
//! those, with the iCalendar it converts to. Whoever shares calendars with
//! the user on that server has them in an account of their own there, which
//! is a connection beside the account's own, one for each owner (see
//! [`keep_others`]).
//!
//! The events show through rows of `calendar_events`, as those of a CalDAV
//! server do. An event shows in its home: the first of its calendars here,
//! those that show first, as the draft's section 4 shows an event in a
//! visible calendar, then the server's default, then in the server's order.
//! The events of one UID with the same home show as one row, as the events
//! of a CalDAV resource do: Cyrus keeps occurrences someone was invited to
//! without their series as an event each. Settling the rows of a UID makes
//! them as its events say: a row moves with its event, and one whose events
//! the server destroyed goes as [`calendar::delete_by_href`] says.

use super::caldav;
use super::calendar::{self, SyncRow};
use crate::caldav::gone_dates::{DeletedSeries, keep_deleted};
use crate::calendar::parse_ics;
use crate::error::{CoreError, Result};
use crate::events::NewEventInfo;
use crate::models::{
    Calendar, CalendarChange, CalendarConnectionKind, CalendarEvent, CalendarOwner, JmapCalendar,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The connection of a JMAP account's server, and how far its sync got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JmapConnection {
    pub id: i64,
    pub account_id: i64,
    /// Whose calendars they are, when someone else shares them with the
    /// account.
    pub owner: Option<CalendarOwner>,
    /// The server's JMAP address, as the account's mail connects to it.
    pub base_url: String,
    /// The account on the server that holds the calendars.
    pub remote_account_id: String,
    /// The state of the server's Calendar objects as last stored.
    pub calendar_state: Option<String>,
    /// The state of its CalendarEvent objects, once a listing of them all
    /// finished.
    pub event_state: Option<String>,
    /// Whether they sync, as the switch in the account's settings says.
    pub enabled: bool,
}

impl JmapConnection {
    /// Whoever shares its calendars, if they are someone else's.
    pub fn sharer(&self) -> Option<Sharer> {
        Some(Sharer {
            remote_account_id: self.remote_account_id.clone(),
            owner: self.owner.clone()?,
        })
    }

    /// Whether it is to the account `remote_account_id` on the server at
    /// `base_url`.
    fn is_to(&self, base_url: &str, remote_account_id: &str) -> bool {
        self.base_url == base_url && self.remote_account_id == remote_account_id
    }

    /// The connection as those to every kind of server are kept.
    pub fn config(&self) -> caldav::ConnectionConfig {
        caldav::ConnectionConfig {
            id: self.id,
            account_id: self.account_id,
            kind: CalendarConnectionKind::Jmap,
            base_url: self.base_url.clone(),
            username: String::new(),
            principal_url: None,
            home_set_url: None,
            enabled: self.enabled,
            last_error: None,
        }
    }
}

macro_rules! connection_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, account_id, owner_name, owner_address, base_url, remote_account_id, ",
            "calendar_state, event_state, enabled FROM calendar_connections ",
            "WHERE kind = 'jmap' AND ",
            $tail
        )
    };
}

fn connection_row(row: &rusqlite::Row) -> rusqlite::Result<JmapConnection> {
    Ok(JmapConnection {
        id: row.get("id")?,
        account_id: row.get("account_id")?,
        owner: caldav::owner_of(row)?,
        base_url: row.get("base_url")?,
        remote_account_id: row.get("remote_account_id")?,
        calendar_state: row.get("calendar_state")?,
        event_state: row.get("event_state")?,
        enabled: row.get("enabled")?,
    })
}

/// The account's own JMAP connection, if its server offers calendars.
pub fn of_account(conn: &Connection, account_id: i64) -> Result<Option<JmapConnection>> {
    Ok(conn
        .query_row(
            connection_select!("account_id = ?1 AND owner_name IS NULL"),
            [account_id],
            connection_row,
        )
        .optional()?)
}

/// The account's connections to calendars that others share with it, whose
/// mailboxes aren't open here, by their owners' names.
pub fn others(conn: &Connection, account_id: i64) -> Result<Vec<JmapConnection>> {
    let mut statement = conn.prepare(connection_select!(
        "account_id = ?1 AND owner_name IS NOT NULL ORDER BY owner_name COLLATE NOCASE, id"
    ))?;
    let connections = statement
        .query_map([account_id], connection_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(connections)
}

/// The account's connection to the calendars that the owner of the account
/// `remote_account_id` on its server shares with it, if they sync here so.
pub fn other(
    conn: &Connection,
    account_id: i64,
    remote_account_id: &str,
) -> Result<Option<JmapConnection>> {
    Ok(conn
        .query_row(
            connection_select!(
                "account_id = ?1 AND remote_account_id = ?2 AND owner_name IS NOT NULL"
            ),
            params![account_id, remote_account_id],
            connection_row,
        )
        .optional()?)
}

/// The connections of the accounts here but `account_id` to the calendars
/// that the owner of the account `remote_account_id` on the server at
/// `base_url` shares with them.
pub fn others_to(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<Vec<JmapConnection>> {
    let mut statement = conn.prepare(connection_select!(
        "account_id != ?1 AND remote_account_id = ?2 AND owner_name IS NOT NULL ORDER BY id"
    ))?;
    let mut connections = statement
        .query_map(params![account_id, remote_account_id], connection_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    connections.retain(|theirs| crate::same_origin(&theirs.base_url, base_url));
    Ok(connections)
}

/// The accounts on the server at `base_url` whose calendars come with
/// another account here than `account_id`: with the user's own one there,
/// or with a shared mailbox. Also while those sync over CalDAV instead.
pub fn present(conn: &Connection, account_id: i64, base_url: &str) -> Result<HashSet<String>> {
    Ok(offers(conn)?
        .into_iter()
        .filter(|offer| {
            offer.account_id != account_id && crate::same_origin(&offer.base_url, base_url)
        })
        .map(|offer| offer.remote_account_id)
        .collect())
}

/// Someone who shares calendars with the user, by the account that holds
/// them on the user's server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sharer {
    pub remote_account_id: String,
    pub owner: CalendarOwner,
}

/// Has the calendars of `sharers`, and of no others, sync beside the
/// account's own, on the same server and while those do. What this device
/// had of anyone else's goes, as they stopped sharing them or the user
/// turned them all off. Returns whether anything changed.
pub fn keep_others(conn: &Connection, account_id: i64, sharers: &[Sharer]) -> Result<bool> {
    let Some(own) = of_account(conn, account_id)? else {
        return Ok(false);
    };
    let mut changed = false;
    let mut kept = HashSet::new();
    for connection in others(conn, account_id)? {
        let sharer = sharers.iter().find(|sharer| {
            sharer.remote_account_id == connection.remote_account_id
                && connection.base_url == own.base_url
        });
        let Some(sharer) = sharer else {
            caldav::remove_connection(conn, connection.id)?;
            changed = true;
            continue;
        };
        kept.insert(connection.remote_account_id);
        if connection.owner.as_ref() != Some(&sharer.owner) {
            conn.execute(
                "UPDATE calendar_connections SET owner_name = ?2, owner_address = ?3
                 WHERE id = ?1",
                params![connection.id, sharer.owner.name, sharer.owner.address],
            )?;
            changed = true;
        }
    }
    for sharer in sharers {
        if sharer.remote_account_id == own.remote_account_id
            || !kept.insert(sharer.remote_account_id.clone())
        {
            continue;
        }
        add_other(conn, &own, sharer)?;
        changed = true;
    }
    Ok(changed)
}

/// Has the calendars of `sharer` sync beside those of `own`, the account's
/// own connection, on the same server and while those do.
fn add_other(conn: &Connection, own: &JmapConnection, sharer: &Sharer) -> Result<()> {
    conn.execute(
        "INSERT INTO calendar_connections
           (account_id, kind, base_url, remote_account_id, enabled, owner_name, owner_address)
         VALUES (?1, 'jmap', ?2, ?3, ?4, ?5, ?6)",
        params![
            own.account_id,
            own.base_url,
            sharer.remote_account_id,
            own.enabled,
            sharer.owner.name,
            sharer.owner.address,
        ],
    )?;
    Ok(())
}

/// Has the calendars of `sharer` sync, or no longer, after the user changed
/// one of them here: they turned on the first or turned off the last.
/// Returns whether that changed anything. It counts as a change of others'
/// calendars either way (see [`others_changed`]).
pub fn keep_other(
    conn: &Connection,
    account_id: i64,
    sharer: &Sharer,
    syncs: bool,
) -> Result<bool> {
    conn.execute(
        "UPDATE jmap_calendar_offers SET others_changed = others_changed + 1
         WHERE account_id = ?1",
        [account_id],
    )?;
    match other(conn, account_id, &sharer.remote_account_id)? {
        Some(connection) if !syncs => caldav::remove_connection(conn, connection.id)?,
        None if syncs => {
            let Some(own) = of_account(conn, account_id)? else {
                return Ok(false);
            };
            add_other(conn, &own, sharer)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// How often the user changed calendars that others share with the account,
/// here on this device.
pub fn others_changed(conn: &Connection, account_id: i64) -> Result<i64> {
    let count: Option<i64> = conn
        .query_row(
            "SELECT others_changed FROM jmap_calendar_offers WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(count.unwrap_or_default())
}

pub fn get(conn: &Connection, connection_id: i64) -> Result<Option<JmapConnection>> {
    Ok(conn
        .query_row(
            connection_select!("id = ?1"),
            [connection_id],
            connection_row,
        )
        .optional()?)
}

/// The accounts on the account's server whose calendars sync here, its own
/// and those of others, so that pushes of their changes are worth hearing.
pub fn synced_accounts(conn: &Connection, account_id: i64) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT remote_account_id FROM calendar_connections
         WHERE kind = 'jmap' AND account_id = ?1 AND enabled = 1 ORDER BY id",
    )?;
    let accounts = statement
        .query_map([account_id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(accounts)
}

/// Whether the account's JMAP calendars sync but last failed to sign in.
pub fn waits_for_sign_in(conn: &Connection, account_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM calendar_connections
          WHERE kind = 'jmap' AND account_id = ?1 AND enabled = 1 AND last_error = ?2)",
        params![account_id, CoreError::NeedsReauth.code()],
        |row| row.get(0),
    )?)
}

/// What offering an account's calendars changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offered {
    /// The account's connection was as offered.
    Kept,
    /// The account has a connection now.
    Added,
    /// The calendars are on another server, or in another account of it,
    /// so what this device had of them went.
    Moved,
}

/// Records that the account's server, reached at `base_url`, offers the
/// account's calendars in its account `remote_account_id`, so that they
/// sync. A new connection syncs; one the user paused stays paused.
pub fn offer(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<Offered> {
    note_offer(conn, account_id, base_url, remote_account_id)?;
    let Some(connection) = of_account(conn, account_id)? else {
        conn.execute(
            "INSERT INTO calendar_connections (account_id, kind, base_url, remote_account_id)
             VALUES (?1, 'jmap', ?2, ?3)",
            params![account_id, base_url, remote_account_id],
        )?;
        return Ok(Offered::Added);
    };
    Ok(
        if move_to(conn, &connection, base_url, remote_account_id)? {
            Offered::Moved
        } else {
            Offered::Kept
        },
    )
}

/// Whether the account's connection is as [`offer`] would leave it.
pub fn offered(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<bool> {
    Ok(offer_noted(conn, account_id, base_url, remote_account_id)?
        && of_account(conn, account_id)?
            .is_some_and(|connection| connection.is_to(base_url, remote_account_id)))
}

/// The calendars a JMAP account's server offers, as [`offer`] or
/// [`stand_by`] noted them last, whether they sync here or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JmapOffer {
    pub account_id: i64,
    /// The server's JMAP address, as the account's mail connects to it.
    pub base_url: String,
    /// The account on the server that holds the calendars.
    pub remote_account_id: String,
}

fn offer_row(row: &rusqlite::Row) -> rusqlite::Result<JmapOffer> {
    Ok(JmapOffer {
        account_id: row.get(0)?,
        base_url: row.get(1)?,
        remote_account_id: row.get(2)?,
    })
}

/// What the account's server offers of calendars, if it offers some.
pub fn offer_of(conn: &Connection, account_id: i64) -> Result<Option<JmapOffer>> {
    Ok(conn
        .query_row(
            "SELECT account_id, base_url, remote_account_id FROM jmap_calendar_offers
             WHERE account_id = ?1",
            [account_id],
            offer_row,
        )
        .optional()?)
}

/// What the servers of every JMAP account offer of calendars.
pub fn offers(conn: &Connection) -> Result<Vec<JmapOffer>> {
    let mut statement = conn.prepare(
        "SELECT account_id, base_url, remote_account_id FROM jmap_calendar_offers
         ORDER BY account_id",
    )?;
    let offers = statement
        .query_map([], offer_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(offers)
}

/// Whether the account's server is noted as offering the calendars of its
/// account `remote_account_id` at `base_url`.
fn offer_noted(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<bool> {
    Ok(offer_of(conn, account_id)?.is_some_and(|offer| {
        offer.base_url == base_url && offer.remote_account_id == remote_account_id
    }))
}

/// Notes what the account's server offers. What a switch carried over is
/// for that server's calendars, so it goes when they are elsewhere now.
/// Returns whether the note changed.
fn note_offer(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<bool> {
    if offer_noted(conn, account_id, base_url, remote_account_id)? {
        return Ok(false);
    }
    conn.execute(
        "INSERT INTO jmap_calendar_offers (account_id, base_url, remote_account_id)
         VALUES (?1, ?2, ?3)
         ON CONFLICT (account_id) DO UPDATE SET
           base_url = excluded.base_url, remote_account_id = excluded.remote_account_id,
           carried = NULL, gave_way_to = NULL",
        params![account_id, base_url, remote_account_id],
    )?;
    Ok(true)
}

/// Forgets which connection the account's calendars gave way to when its
/// server now offers other ones: those of its account `remote_account_id` at
/// `base_url`, which nobody compared with that connection's.
pub fn offered_elsewhere(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE jmap_calendar_offers SET gave_way_to = NULL
         WHERE account_id = ?1 AND (base_url <> ?2 OR remote_account_id <> ?3)",
        params![account_id, base_url, remote_account_id],
    )?;
    Ok(())
}

/// Whether the account's calendars gave way to the CalDAV connection
/// `caldav` (see [`note_gave_way_to`]).
pub fn gave_way_to(conn: &Connection, account_id: i64, caldav: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM jmap_calendar_offers
                        WHERE account_id = ?1 AND gave_way_to = ?2)",
        [account_id, caldav],
        |row| row.get(0),
    )?)
}

/// Notes that the account's server offers the calendars of its account
/// `remote_account_id` at `base_url`, which a CalDAV server on its site
/// syncs for the same user: the account's connection gives way to it (see
/// [`give_way`]), while Settings offers to switch. Returns whether
/// anything changed.
pub fn stand_by(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<bool> {
    let noted = note_offer(conn, account_id, base_url, remote_account_id)?;
    Ok(give_way(conn, account_id)? || noted)
}

/// What the user chose here for a calendar of a CalDAV server that a
/// switch to the account's JMAP server left, for the server's calendar of
/// the same name to take.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Carried {
    pub name: String,
    /// The color this device alone had. Any other was the CalDAV server's.
    pub color: Option<String>,
    pub shows: bool,
    /// Whether the calendar's filter hides it (see
    /// [`caldav::calendars_out_of_view`]).
    #[serde(default)]
    pub hidden: bool,
    pub default: bool,
    /// Its CalDAV address when someone else shares it, which names them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<String>,
}

impl Carried {
    /// Each of `carried` with the one of `calendars` that `name` calls the
    /// same, each name being one calendar on both sides.
    pub fn matched<'a, T>(
        carried: &'a [Self],
        calendars: &'a [T],
        name: impl Fn(&T) -> Option<&str>,
    ) -> Vec<(&'a Self, &'a T)> {
        carried
            .iter()
            .filter(|chosen| carried.iter().filter(|o| o.name == chosen.name).count() == 1)
            .filter_map(|chosen| {
                let mut named = calendars
                    .iter()
                    .filter(|calendar| name(calendar).map(str::trim) == Some(chosen.name.as_str()));
                let calendar = named.next()?;
                named.next().is_none().then_some((chosen, calendar))
            })
            .collect()
    }

    /// Gives `calendar` the color, and shows it, switches it off or hides it,
    /// as the user chose. Whether that changed it.
    fn apply(&self, conn: &Connection, calendar: &Calendar) -> Result<bool> {
        let has_it = calendar.color_here && calendar.color == self.color;
        let color = self.color.as_deref().filter(|_| !has_it);
        if let Some(color) = color {
            caldav::set_calendar_color(conn, calendar.id, color, true)?;
        }
        let shows = self.shows != calendar.enabled;
        if shows {
            caldav::set_calendar_enabled(conn, calendar.id, self.shows)?;
        }
        let hides = self.hides(conn, calendar.id)?;
        Ok(color.is_some() || shows || hides)
    }

    /// Hides the calendar `id` from the views when the user had it so.
    /// Whether that changed it.
    fn hides(&self, conn: &Connection, id: i64) -> Result<bool> {
        if !self.hidden || caldav::calendars_out_of_view(conn)?.contains(&Some(id)) {
            return Ok(false);
        }
        caldav::set_calendar_in_view(conn, Some(id), false)?;
        Ok(true)
    }
}

/// Keeps what the user chose here for `calendars`, which a switch to the
/// account's JMAP server leaves, until its calendars first arrive (see
/// [`put_calendars`]), and what others share there (see [`others_carried`]).
/// Calendars without a name can't be told apart.
pub fn carry(conn: &Connection, account_id: i64, calendars: &[Calendar]) -> Result<()> {
    let out_of_view = caldav::calendars_out_of_view(conn)?;
    let mut carried = Vec::new();
    for calendar in calendars {
        let name = calendar.display_name.as_deref().unwrap_or_default().trim();
        if name.is_empty() {
            continue;
        }
        carried.push(Carried {
            name: name.to_owned(),
            color: calendar.color.clone().filter(|_| calendar.color_here),
            shows: calendar.enabled,
            hidden: out_of_view.contains(&Some(calendar.id)),
            default: calendar.is_default,
            shared: calendar.shared_in.then(|| calendar.url.clone()),
        });
    }
    set_carried(conn, account_id, &carried)
}

fn set_carried(conn: &Connection, account_id: i64, carried: &[Carried]) -> Result<()> {
    let carried = (!carried.is_empty())
        .then(|| serde_json::to_string(carried))
        .transpose()?;
    conn.execute(
        "UPDATE jmap_calendar_offers SET carried = ?2 WHERE account_id = ?1",
        params![account_id, carried],
    )?;
    Ok(())
}

/// What a switch carried over (see [`carry`]) and is still kept: for the
/// account's own calendars, and for those of others.
fn carried(conn: &Connection, account_id: i64) -> Result<(Vec<Carried>, Vec<Carried>)> {
    let carried: Option<String> = conn
        .query_row(
            "SELECT carried FROM jmap_calendar_offers WHERE account_id = ?1",
            [account_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let carried: Vec<Carried> = carried
        .and_then(|carried| serde_json::from_str(&carried).ok())
        .unwrap_or_default();
    Ok(carried
        .into_iter()
        .partition(|calendar| calendar.shared.is_none()))
}

/// What a switch carried over for the calendars that others share with the
/// account, until the server said which they are (see
/// [`crate::jmap::calendars::offer_others`]).
pub fn others_carried(conn: &Connection, account_id: i64) -> Result<Vec<Carried>> {
    Ok(carried(conn, account_id)?.1)
}

/// Keeps `waiting` alone of [`others_carried`].
pub fn keep_carried(conn: &Connection, account_id: i64, waiting: &[Carried]) -> Result<()> {
    let (own, others) = carried(conn, account_id)?;
    if others != waiting {
        set_carried(conn, account_id, &[&own[..], waiting].concat())?;
    }
    Ok(())
}

/// Has the calendar `id` of the server of `connection` as the user had it
/// before a switch, in its color, and shown, off or hidden. One that isn't
/// here yet comes so, and the connection's next sync brings the rest of it.
/// Whether anything changed.
pub fn add_carried(
    conn: &Connection,
    connection: &JmapConnection,
    id: &str,
    chosen: &Carried,
) -> Result<bool> {
    let here = caldav::connection_calendars(conn, connection.id)?
        .into_iter()
        .find(|calendar| calendar.url == id);
    if let Some(calendar) = here {
        let changed = chosen.apply(conn, &calendar)?;
        if chosen.shows != calendar.enabled {
            rehome(conn, calendar.id)?;
        }
        return Ok(changed);
    }
    conn.execute(
        "INSERT INTO calendars
           (account_id, connection_id, url, display_name, own_color, read_only, enabled)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
        params![
            connection.account_id,
            connection.id,
            id,
            chosen.name,
            chosen.color,
            chosen.shows,
        ],
    )?;
    chosen.hides(conn, conn.last_insert_rowid())?;
    Ok(true)
}

/// Keeps `chosen`, what a switch of another account carried over for one of
/// the calendars that the server at `base_url` has in its account
/// `remote_account_id`, until the account `account_id` first gets them from
/// there (see [`put_calendars`]).
pub fn carry_to(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
    chosen: &Carried,
) -> Result<()> {
    note_offer(conn, account_id, base_url, remote_account_id)?;
    let (mut own, others) = carried(conn, account_id)?;
    own.retain(|kept| kept.name != chosen.name);
    own.push(Carried {
        default: false,
        shared: None,
        ..chosen.clone()
    });
    set_carried(conn, account_id, &[own, others].concat())
}

/// Gives the account's own calendars, those of `connection`, what a switch
/// carried over for those of their names: the color and whether it shows,
/// as the user had them, and the default. It is then no longer kept.
/// Whether a calendar changed.
fn apply_carried(conn: &Connection, connection: &JmapConnection) -> Result<bool> {
    let (carried, others) = carried(conn, connection.account_id)?;
    if carried.is_empty() {
        return Ok(false);
    }
    set_carried(conn, connection.account_id, &others)?;
    let calendars = caldav::connection_calendars(conn, connection.id)?;
    let mut changed = false;
    let matched = Carried::matched(&carried, &calendars, |calendar| {
        calendar.display_name.as_deref()
    });
    for (chosen, calendar) in matched {
        changed |= chosen.apply(conn, calendar)?;
        if chosen.default && !calendar.is_default && !calendar.read_only {
            caldav::set_default_calendar(conn, connection.account_id, calendar.id)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Settles the events a switch handed to the connection, once its first
/// listing finished: those it found by their UIDs are its own now, and the
/// others go, as the server no longer has them, but for changes made here
/// meanwhile, which go up as new events, and changed dates of a series, which
/// stay in copies. Whether any went, and those series.
pub fn settle_switched(
    conn: &Connection,
    connection_id: i64,
) -> Result<(bool, Vec<DeletedSeries>)> {
    let series: Vec<i64> = conn
        .prepare(
            "SELECT id FROM calendar_events
             WHERE switched_to = ?1 AND calendar_id IS NULL AND rrule IS NOT NULL
               AND dirty = 0 AND deleted = 0",
        )?
        .query_map([connection_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let kept = keep_deleted(conn, &series)?;
    let gone = conn.execute(
        "DELETE FROM calendar_events
         WHERE switched_to = ?1 AND calendar_id IS NULL AND dirty = 0 AND deleted = 0",
        [connection_id],
    )?;
    conn.execute(
        "UPDATE calendar_events SET switched_to = NULL WHERE switched_to = ?1",
        [connection_id],
    )?;
    Ok((gone > 0, kept))
}

/// Whether the account's server is noted as [`stand_by`] would leave it.
pub fn standing_by(
    conn: &Connection,
    account_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<bool> {
    Ok(offer_noted(conn, account_id, base_url, remote_account_id)?
        && of_account(conn, account_id)?.is_none())
}

/// The connection, ready to sync the calendars of the server at
/// `base_url` in its account `remote_account_id`. None when it is gone, or
/// is to the calendars of someone else elsewhere: whose the user has there
/// is that server's to say.
pub fn open(
    conn: &Connection,
    connection_id: i64,
    base_url: &str,
    remote_account_id: &str,
) -> Result<Option<JmapConnection>> {
    let Some(connection) = get(conn, connection_id)? else {
        return Ok(None);
    };
    if connection.owner.is_some() {
        return Ok(Some(connection).filter(|theirs| theirs.is_to(base_url, remote_account_id)));
    }
    if move_to(conn, &connection, base_url, remote_account_id)? {
        return get(conn, connection_id);
    }
    Ok(Some(connection))
}

/// Points the account's own connection at the server at `base_url` and its
/// account `remote_account_id`. Calendars elsewhere are other calendars, so
/// it starts over without what it had of those it was at, and others' go.
/// Returns whether it moved.
fn move_to(
    conn: &Connection,
    connection: &JmapConnection,
    base_url: &str,
    remote_account_id: &str,
) -> Result<bool> {
    if connection.is_to(base_url, remote_account_id) {
        return Ok(false);
    }
    keep_others(conn, connection.account_id, &[])?;
    clear(conn, connection.id)?;
    conn.execute(
        "UPDATE calendar_connections SET base_url = ?2, remote_account_id = ?3 WHERE id = ?1",
        params![connection.id, base_url, remote_account_id],
    )?;
    Ok(true)
}

/// Forgets the account's JMAP calendars, as when its server stops offering
/// them or the account reads its mail another way: their events go, but
/// for those [`caldav::forget_calendar`] keeps, and so do others' calendars
/// there. Returns whether the account had them.
pub fn withdraw(conn: &Connection, account_id: i64) -> Result<bool> {
    let offered = conn.execute(
        "DELETE FROM jmap_calendar_offers WHERE account_id = ?1",
        [account_id],
    )? > 0;
    Ok(give_way(conn, account_id)? || offered)
}

/// Whether the CalDAV connection `caldav` holds what the account's JMAP
/// connection `jmap` syncs: every event of it, by UID, in calendars that show
/// while the connection syncs. Invitations to the same meetings are in both by
/// chance, so only events without guests tell, and a few of them don't. Neither
/// does a JMAP connection whose events haven't all been listed yet, nor one
/// with a change still to go up, which would never reach its server.
pub fn events_all_in(conn: &Connection, jmap: &JmapConnection, caldav: i64) -> Result<bool> {
    const ENOUGH: i64 = 5;
    if jmap.event_state.is_none() || changes_wait(conn, jmap.id)? {
        return Ok(false);
    }
    let (events, missing): (i64, i64) = conn.query_row(
        "SELECT COUNT(*) FILTER (WHERE COALESCE(e.attendees_json, '[]') = '[]'),
                COUNT(*) FILTER (WHERE e.ical_uid NOT IN (
                  SELECT o.ical_uid FROM calendar_events o
                  JOIN calendars k ON k.id = o.calendar_id AND k.enabled = 1
                  JOIN calendar_connections n ON n.id = k.connection_id AND n.enabled = 1
                  WHERE n.id = ?2 AND o.deleted = 0 AND o.caldav_href IS NOT NULL))
         FROM calendar_events e JOIN calendars c ON c.id = e.calendar_id
         WHERE c.connection_id = ?1 AND e.deleted = 0 AND e.caldav_href IS NOT NULL",
        [jmap.id, caldav],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(events >= ENOUGH && missing == 0)
}

/// Whether a change made here to an event of the connection waits for its
/// server: an edit, a deletion, an answer or what else is queued for it.
fn changes_wait(conn: &Connection, connection_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM calendar_events e JOIN calendars c ON c.id = e.calendar_id
             WHERE c.connection_id = ?1
               AND (e.dirty = 1 OR e.deleted = 1 OR e.id IN (
                   SELECT json_extract(payload, '$.eventId') FROM pending_actions
                   WHERE state IN ('pending', 'inflight'))))",
        [connection_id],
        |row| row.get(0),
    )?)
}

/// Notes that the account's JMAP calendars give way to the CalDAV connection
/// `caldav`, which stands for them until they sync again.
pub fn note_gave_way_to(conn: &Connection, account_id: i64, caldav: i64) -> Result<()> {
    conn.execute(
        "UPDATE jmap_calendar_offers SET gave_way_to = ?2 WHERE account_id = ?1",
        [account_id, caldav],
    )?;
    Ok(())
}

/// Stops syncing the account's JMAP calendars while a CalDAV server on
/// their server's site syncs them for the same user, keeping the note of
/// what the server offers: their events go, but for those
/// [`caldav::forget_calendar`] keeps. So do others' calendars there, which
/// a CalDAV server lists among the user's own, and what a switch left for
/// any of them (see [`carry`]). Returns whether they synced.
pub fn give_way(conn: &Connection, account_id: i64) -> Result<bool> {
    let Some(connection) = of_account(conn, account_id)? else {
        return Ok(false);
    };
    caldav::remove_connection(conn, connection.id)?;
    set_carried(conn, account_id, &[])?;
    Ok(true)
}

/// Forgets what the connection had of its server's calendars, so that their
/// sync starts over.
fn clear(conn: &Connection, connection_id: i64) -> Result<()> {
    for calendar in caldav::connection_calendars(conn, connection_id)? {
        caldav::forget_calendar(conn, calendar.id)?;
    }
    conn.execute(
        "DELETE FROM jmap_calendar_events WHERE connection_id = ?1",
        [connection_id],
    )?;
    conn.execute(
        "DELETE FROM jmap_calendars WHERE connection_id = ?1",
        [connection_id],
    )?;
    conn.execute(
        "UPDATE calendar_connections SET calendar_state = NULL, event_state = NULL WHERE id = ?1",
        [connection_id],
    )?;
    Ok(())
}

pub fn set_calendar_state(conn: &Connection, connection_id: i64, state: &str) -> Result<()> {
    conn.execute(
        "UPDATE calendar_connections SET calendar_state = ?2 WHERE id = ?1",
        params![connection_id, state],
    )?;
    Ok(())
}

/// Records how far the events synced, `None` to list them all next time.
pub fn set_event_state(conn: &Connection, connection_id: i64, state: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE calendar_connections SET event_state = ?2 WHERE id = ?1",
        params![connection_id, state],
    )?;
    Ok(())
}

/// Has the next sync of the account's calendars, and of those others share
/// with it, list them and their events again, as someone else signs in to
/// its server: which calendars they see, and what they may do there, may
/// differ, and no change tells of that.
pub fn list_again(conn: &Connection, account_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendar_connections SET calendar_state = NULL, event_state = NULL
         WHERE kind = 'jmap' AND account_id = ?1",
        [account_id],
    )?;
    Ok(())
}

/// Records that the connection's calendars synced at `at`.
pub fn synced(conn: &Connection, connection_id: i64, at: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendars SET last_synced_at = ?2 WHERE connection_id = ?1",
        params![connection_id, at],
    )?;
    Ok(())
}

/// Every calendar of the connection's server, as it last sent them, by id.
pub fn calendars(conn: &Connection, connection_id: i64) -> Result<HashMap<String, Value>> {
    let mut statement =
        conn.prepare("SELECT remote_id, object FROM jmap_calendars WHERE connection_id = ?1")?;
    let rows = statement
        .query_map([connection_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, object)| (id, serde_json::from_str(&object).unwrap_or(Value::Null)))
        .collect())
}

/// Which calendars the server no longer has.
#[derive(Debug, Clone, Copy)]
pub enum Removed<'a> {
    /// Those it didn't list, as the calendars stored are all it has.
    Unlisted,
    /// Those it destroyed.
    Destroyed(&'a [String]),
}

/// What storing calendars changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CalendarsPut {
    /// Whether a calendar here is new or gone or reads differently, or an
    /// event moved.
    pub changed: bool,
    /// The calendars that came here, by their ids on the server: new ones,
    /// and those the user subscribed to that were left out before. So did
    /// one that [`add_carried`] put here ahead of its events.
    pub arrived: HashSet<String>,
    /// The calendars whose default alerts changed, so that the events
    /// taking them read differently.
    pub new_defaults: HashSet<String>,
    /// The series that went with dates changed here, which are kept.
    pub deleted: Vec<DeletedSeries>,
}

/// Stores calendars the server sent, and removes those it no longer has.
/// Those the user subscribed to are calendars here, which the user may
/// write as the server's rights say. Whether they show (`isVisible`) and
/// their color are as the server says at first and when that changes
/// there, and as the user chose here otherwise. So is the calendar new
/// events go to, when the account has none or the server's default moves,
/// and it never is someone else's. The events of the other calendars go,
/// and rows move to the homes they have now.
pub fn put_calendars(
    conn: &Connection,
    connection: &JmapConnection,
    sent: &[Value],
    removed: Removed<'_>,
) -> Result<CalendarsPut> {
    let connection_id = connection.id;
    let before = calendars(conn, connection_id)?;
    let listed = matches!(removed, Removed::Unlisted);
    let mut after = match removed {
        Removed::Unlisted => HashMap::new(),
        Removed::Destroyed(destroyed) => {
            let mut kept = before.clone();
            for id in destroyed {
                kept.remove(id);
            }
            kept
        }
    };
    for calendar in sent {
        if let Some(id) = calendar["id"].as_str() {
            after.insert(id.to_owned(), calendar.clone());
        }
    }
    let mut put = CalendarsPut::default();
    for (id, calendar) in &after {
        if before.get(id) != Some(calendar) {
            conn.execute(
                "INSERT INTO jmap_calendars (connection_id, remote_id, object) VALUES (?1, ?2, ?3)
                 ON CONFLICT (connection_id, remote_id) DO UPDATE SET object = excluded.object",
                params![connection_id, id, calendar.to_string()],
            )?;
        }
    }
    for id in before.keys().filter(|id| !after.contains_key(*id)) {
        conn.execute(
            "DELETE FROM jmap_calendars WHERE connection_id = ?1 AND remote_id = ?2",
            params![connection_id, id],
        )?;
    }
    for id in before.keys().chain(after.keys()) {
        if alerts_of(before.get(id)) != alerts_of(after.get(id)) {
            put.new_defaults.insert(id.clone());
        }
    }

    // The calendars here, as the server describes them now.
    let config = connection.config();
    let here: HashMap<String, Calendar> = caldav::connection_calendars(conn, connection_id)?
        .into_iter()
        .map(|calendar| (calendar.url.clone(), calendar))
        .collect();
    let mut reordered = HashSet::new();
    for (id, calendar) in after.iter().filter(|(_, calendar)| subscribed(calendar)) {
        let name = calendar["name"].as_str().filter(|name| !name.is_empty());
        let rgb = calendar["color"].as_str().and_then(color);
        let shows = visible(calendar);
        let read_only = !writable(calendar);
        let local = here.get(id);
        let current = local.is_some_and(|local| {
            local.display_name.as_deref() == name
                && (local.color.is_some() || rgb.is_none())
                && local.read_only == read_only
        });
        if !current {
            caldav::upsert_calendar_with_initial_enabled(
                conn,
                &config,
                id,
                name,
                // One that has a color takes the server's below.
                rgb.as_deref()
                    .filter(|_| local.is_none_or(|local| local.color.is_none())),
                read_only,
                shows,
            )?;
            put.changed = true;
        }
        if local.is_none() || !before.get(id).is_some_and(subscribed) {
            put.arrived.insert(id.clone());
        }
        let Some(local) = local else {
            continue;
        };
        // What the user may do with its events shows with them.
        let rights = before.get(id).map(|before| &before["myRights"]);
        put.changed |= rights.is_some_and(|rights| *rights != calendar["myRights"]);
        // Whether it shows is the user's, which they may have changed on
        // the server from another device.
        let showed = before.get(id).map(visible);
        if showed.is_some_and(|showed| showed != shows) && local.enabled != shows {
            caldav::set_calendar_enabled(conn, local.id, shows)?;
            put.changed = true;
            reordered.insert(id.clone());
        }
        // So is its color, as the user chose it on another device (see
        // `chosen_here` for this one). One that `add_carried` put here ahead
        // of its events has yet to get its server's.
        let colored = before
            .get(id)
            .filter(|before| subscribed(before))
            .map(|before| before["color"].as_str().and_then(color));
        if colored.is_none_or(|colored| colored != rgb) {
            put.changed |= caldav::take_server_color(conn, local.id, rgb.as_deref())?;
        }
        if order_of(before.get(id)) != order_of(Some(calendar)) {
            reordered.insert(id.clone());
        }
    }
    // So is the calendar new events go to, once the server's default moved
    // to one here, as the user chose it on another device, also before it
    // came here (see `chosen_here` for this one).
    let own = connection.owner.is_none();
    let default_of = |calendars: &HashMap<String, Value>| {
        calendars
            .iter()
            .find(|(_, calendar)| is_default(calendar))
            .map(|(id, _)| id.clone())
    };
    if let Some(chosen) = default_of(&after).filter(|_| own)
        && !before.is_empty()
        && default_of(&before).as_ref() != Some(&chosen)
        && let Some(local) = caldav::connection_calendars(conn, connection_id)?
            .into_iter()
            .find(|calendar| calendar.url == chosen)
        && !local.read_only
        && !local.is_default
    {
        caldav::set_default_calendar(conn, connection.account_id, local.id)?;
        put.changed = true;
    }
    // A switch from CalDAV left what the user chose for its calendars,
    // which theirs take as they first arrive, all of them listed.
    if listed && own && apply_carried(conn, connection)? {
        put.changed = true;
    }
    if put.changed {
        keep_a_default(conn, connection, &after)?;
    }
    let leaving: HashMap<String, i64> = here
        .iter()
        .filter(|(id, _)| !after.get(*id).is_some_and(subscribed))
        .map(|(id, calendar)| (id.clone(), calendar.id))
        .collect();

    // Events in no calendar the user subscribed to go, and those whose
    // homes may differ now settle there. A calendar the server hasn't told
    // of yet may be one (see `put_events`).
    if before == after && leaving.is_empty() && put.arrived.is_empty() && reordered.is_empty() {
        return Ok(put);
    }
    let mut uids = HashSet::new();
    for (remote_id, uid, calendar_ids) in stored_events(conn, connection_id)? {
        let out_of_view = !calendar_ids.iter().any(|id| match after.get(id) {
            Some(calendar) => subscribed(calendar),
            None => !before.contains_key(id),
        });
        if out_of_view {
            conn.execute(
                "DELETE FROM jmap_calendar_events WHERE connection_id = ?1 AND remote_id = ?2",
                params![connection_id, remote_id],
            )?;
        }
        let moves = calendar_ids.iter().any(|id| {
            leaving.contains_key(id)
                || put.arrived.contains(id)
                || (calendar_ids.len() > 1 && reordered.contains(id))
        });
        if out_of_view || moves {
            uids.insert(uid);
        }
    }
    let leaving_ids: HashSet<i64> = leaving.values().copied().collect();
    let mut settle = Settle::new(conn, connection, leaving_ids.clone(), HashSet::new(), false)?;
    for uid in &uids {
        settle.uid(uid)?;
    }
    put.changed |= settle.settled.changed;
    put.deleted = settle.settled.deleted;
    if !leaving_ids.is_empty() {
        for calendar_id in leaving_ids {
            caldav::forget_calendar(conn, calendar_id)?;
        }
        // The default may have been one of them.
        keep_a_default(conn, connection, &after)?;
        put.changed = true;
    }
    Ok(put)
}

/// Gives the account a default calendar here when it has none: the
/// server's default, as `calendars` has them, when it syncs here and the
/// user may write in it, else a calendar they may write in (see
/// [`caldav::ensure_default_calendar`]). Others' calendars have no say.
fn keep_a_default(
    conn: &Connection,
    connection: &JmapConnection,
    calendars: &HashMap<String, Value>,
) -> Result<()> {
    if connection.owner.is_some() {
        return Ok(());
    }
    let server_default = calendars
        .iter()
        .find(|(_, calendar)| is_default(calendar))
        .map(|(id, _)| id);
    let preferred = caldav::connection_calendars(conn, connection.id)?
        .into_iter()
        .find(|calendar| Some(&calendar.url) == server_default)
        .map(|calendar| calendar.id);
    caldav::ensure_default_calendar(conn, connection.account_id, preferred)
}

/// Whether the user subscribed to a calendar. Servers without
/// subscriptions show every calendar.
pub fn subscribed(calendar: &Value) -> bool {
    calendar["isSubscribed"].as_bool() != Some(false)
}

/// Whether the user may write events in a calendar: all of them, or those
/// the user owns and those no one owns (draft section 4). Who may change
/// which event, the edit gate says (see [`crate::event_edit::allowed`]),
/// and the server.
pub fn writable(calendar: &Value) -> bool {
    let rights = &calendar["myRights"];
    rights["mayWriteAll"].as_bool() == Some(true) || rights["mayWriteOwn"].as_bool() == Some(true)
}

/// Whether the user may change what is theirs alone in the events of a
/// calendar, such as their reminders (draft section 4, `mayUpdatePrivate`,
/// which writing all of them implies): also in a calendar they may only
/// read otherwise.
pub fn may_update_private(calendar: &Value) -> bool {
    let rights = &calendar["myRights"];
    rights["mayUpdatePrivate"].as_bool() == Some(true)
        || rights["mayWriteAll"].as_bool() == Some(true)
}

/// Whether the user may change their reminders of the events of
/// `calendar`, a calendar of a JMAP account, on its server (see
/// [`may_update_private`]).
pub fn reminders_changeable(conn: &Connection, calendar: &Calendar) -> Result<bool> {
    let object: Option<String> = conn
        .query_row(
            "SELECT object FROM jmap_calendars WHERE connection_id = ?1 AND remote_id = ?2",
            params![calendar.connection_id, calendar.url],
            |row| row.get(0),
        )
        .optional()?;
    Ok(object
        .and_then(|object| serde_json::from_str::<Value>(&object).ok())
        .is_some_and(|calendar| may_update_private(&calendar)))
}

/// Whether a calendar's events show, as the user set it on the server.
fn visible(calendar: &Value) -> bool {
    calendar["isVisible"].as_bool() != Some(false)
}

/// Whether new events go to a calendar, as the server has it.
fn is_default(calendar: &Value) -> bool {
    calendar["isDefault"].as_bool() == Some(true)
}

/// The calendars `listed` of a server, as Calendar/get answers them, for the
/// user to manage: each with the color it shows in here and whether new
/// events go to it here, while it syncs here, by `connection`, as the
/// calendar view shows them (see [`JmapCalendar`]). `shared`: they are
/// someone else's.
pub fn managed(
    conn: &Connection,
    connection: Option<&JmapConnection>,
    listed: &[Value],
    shared: bool,
) -> Result<Vec<JmapCalendar>> {
    let here: HashMap<String, Calendar> = match connection {
        Some(connection) => caldav::connection_calendars(conn, connection.id)?
            .into_iter()
            .map(|calendar| (calendar.url.clone(), calendar))
            .collect(),
        None => HashMap::new(),
    };
    let mut calendars = listed
        .iter()
        .filter_map(|calendar| {
            let id = calendar["id"].as_str()?;
            let local = here.get(id);
            let managed = JmapCalendar {
                id: id.to_owned(),
                name: calendar["name"].as_str().unwrap_or_default().to_owned(),
                color: match local {
                    Some(local) => local.color.clone(),
                    None => calendar["color"].as_str().and_then(color),
                },
                calendar_id: local.map(|local| local.id),
                is_default: local.is_some_and(|local| local.is_default),
                is_subscribed: subscribed(calendar),
                may_write: writable(calendar),
                may_delete: calendar["myRights"]["mayDelete"].as_bool() == Some(true),
                shared: shared
                    || calendar["shareWith"]
                        .as_object()
                        .is_some_and(|principals| !principals.is_empty()),
            };
            Some((calendar["sortOrder"].as_u64().unwrap_or(0), managed))
        })
        .collect::<Vec<_>>();
    // Draft section 4, `sortOrder`, then the name.
    calendars.sort_by_cached_key(|(order, calendar)| {
        (*order, calendar.name.to_lowercase(), calendar.id.clone())
    });
    Ok(calendars
        .into_iter()
        .map(|(_, calendar)| calendar)
        .collect())
}

/// Takes the color or the default the user chose for a calendar of the
/// server of `connection` on this device too, while the calendar syncs
/// here, once the server took it: `listed` has the calendars as the server
/// answered after the change. A color that the server `refused` stays on
/// this device alone. A server may keep its default, and says nothing then
/// (draft section 4.3). Whether it was taken here.
pub fn chosen_here(
    conn: &Connection,
    connection: &JmapConnection,
    change: &CalendarChange,
    listed: &[Value],
    refused: bool,
) -> Result<bool> {
    let (id, chosen_color) = match change {
        CalendarChange::Recolor { id, color } => (id, Some(color)),
        CalendarChange::MakeDefault { id } => (id, None),
        _ => return Ok(false),
    };
    let Some(local) = caldav::connection_calendars(conn, connection.id)?
        .into_iter()
        .find(|calendar| calendar.url == *id)
    else {
        return Ok(false);
    };
    let server = listed.iter().find(|calendar| calendar["id"] == id.as_str());
    match chosen_color {
        Some(chosen) => caldav::set_calendar_color(conn, local.id, chosen, refused)?,
        None => {
            if !server.is_some_and(is_default) || local.is_default || local.read_only {
                return Ok(false);
            }
            caldav::set_default_calendar(conn, connection.account_id, local.id)?;
        }
    }
    Ok(true)
}

/// A calendar's default alerts, none when it has none.
fn alerts_of(calendar: Option<&Value>) -> [Option<&serde_json::Map<String, Value>>; 2] {
    let alerts = |key: &str| {
        calendar
            .and_then(|calendar| calendar[key].as_object())
            .filter(|alerts| !alerts.is_empty())
    };
    [
        alerts("defaultAlertsWithTime"),
        alerts("defaultAlertsWithoutTime"),
    ]
}

/// What orders a calendar among an event's calendars, besides whether it
/// shows.
fn order_of(calendar: Option<&Value>) -> (bool, u64, String) {
    let calendar = calendar.unwrap_or(&Value::Null);
    (
        calendar["isDefault"].as_bool() == Some(true),
        calendar["sortOrder"].as_u64().unwrap_or(0),
        calendar["name"].as_str().unwrap_or_default().to_lowercase(),
    )
}

/// A calendar's color as the app keeps colors, `#rrggbb`, from the CSS
/// Color 3 name or hexadecimal value the draft's section 4 has it be. Its
/// alpha goes, from a server that sends one anyway.
pub(crate) fn color(value: &str) -> Option<String> {
    let value = value.trim();
    let Some(digits) = value.strip_prefix('#') else {
        return crate::jmap::css_colors::hex(value).map(str::to_owned);
    };
    if !digits.chars().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let digits = digits.to_ascii_lowercase();
    match digits.len() {
        3 | 4 => Some(
            digits[..3]
                .chars()
                .fold(String::from("#"), |mut out, digit| {
                    out.push(digit);
                    out.push(digit);
                    out
                }),
        ),
        6 | 8 => Some(format!("#{}", &digits[..6])),
        _ => None,
    }
}

/// Every event stored for the connection: its id, UID and calendars.
fn stored_events(
    conn: &Connection,
    connection_id: i64,
) -> Result<Vec<(String, String, Vec<String>)>> {
    let mut statement = conn.prepare(
        "SELECT remote_id, uid, calendar_ids FROM jmap_calendar_events WHERE connection_id = ?1",
    )?;
    let rows = statement
        .query_map([connection_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, uid, calendars)| {
            (
                id,
                uid,
                serde_json::from_str(&calendars).unwrap_or_default(),
            )
        })
        .collect())
}

/// The events that take the default alerts of one of `calendars`, as the
/// server sent them, to convert again now that those changed.
pub fn taking_defaults(
    conn: &Connection,
    connection_id: i64,
    calendars: &HashSet<String>,
) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT calendar_ids, object FROM jmap_calendar_events
         WHERE connection_id = ?1 AND default_alerts = 1",
    )?;
    let rows = statement
        .query_map([connection_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(ids, _)| {
            serde_json::from_str::<Vec<String>>(ids)
                .unwrap_or_default()
                .iter()
                .any(|id| calendars.contains(id))
        })
        .map(|(_, object)| object)
        .collect())
}

/// An event the server sent, read for storing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    pub remote_id: String,
    pub uid: String,
    pub recurrence_id: Option<String>,
    /// The ids of its calendars.
    pub calendar_ids: Vec<String>,
    /// Whether it takes its calendars' default alerts.
    pub default_alerts: bool,
    /// Its JSON, as the server sent it.
    pub object: String,
    /// The iCalendar it converts to, none when it can't be converted.
    pub ical: Option<String>,
}

/// What a change of events did to the rows that show them.
#[derive(Debug, Default)]
pub struct Settled {
    pub changed: bool,
    /// The events that show for the first time, when they were asked for.
    pub added: Vec<NewEventInfo>,
    /// The deleted series of which dates changed here stay in copies.
    pub deleted: Vec<DeletedSeries>,
}

/// Stores events the server sent and removes those it `destroyed`, then
/// settles the rows of their UIDs. An event in no calendar the user
/// subscribed to isn't kept, unless one of its calendars is new here.
/// With `notify`, `added` holds the events that show for the first time.
pub fn put_events(
    conn: &Connection,
    connection: &JmapConnection,
    events: &[StoredEvent],
    destroyed: &[String],
    notify: bool,
) -> Result<Settled> {
    let connection_id = connection.id;
    let known: HashSet<String> = calendars(conn, connection_id)?.into_keys().collect();
    let shown: HashSet<String> = caldav::connection_calendars(conn, connection_id)?
        .into_iter()
        .map(|calendar| calendar.url)
        .collect();
    let mut uids = HashSet::new();
    let mut gone = HashSet::new();
    for remote_id in destroyed {
        if let Some(uid) = remove_event(conn, connection_id, remote_id)? {
            uids.insert(uid);
        }
        gone.insert(remote_id.clone());
    }
    for event in events {
        if let Some(uid) = stored_uid(conn, connection_id, &event.remote_id)? {
            uids.insert(uid);
        }
        let kept = event
            .calendar_ids
            .iter()
            .any(|id| shown.contains(id) || !known.contains(id));
        if kept {
            let mut calendar_ids = event.calendar_ids.clone();
            calendar_ids.sort();
            conn.execute(
                "INSERT INTO jmap_calendar_events
                   (connection_id, remote_id, uid, recurrence_id, calendar_ids, default_alerts,
                    object, ical)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (connection_id, remote_id) DO UPDATE SET
                   uid = excluded.uid, recurrence_id = excluded.recurrence_id,
                   calendar_ids = excluded.calendar_ids, default_alerts = excluded.default_alerts,
                   object = excluded.object, ical = excluded.ical",
                params![
                    connection_id,
                    event.remote_id,
                    event.uid,
                    event.recurrence_id,
                    serde_json::to_string(&calendar_ids)?,
                    event.default_alerts,
                    event.object,
                    event.ical,
                ],
            )?;
        } else {
            remove_event(conn, connection_id, &event.remote_id)?;
        }
        uids.insert(event.uid.clone());
    }
    let mut settle = Settle::new(conn, connection, HashSet::new(), gone, notify)?;
    for uid in &uids {
        settle.uid(uid)?;
    }
    Ok(settle.settled)
}

/// Removes the events the server didn't list in a listing of all it has,
/// and settles the rows of their UIDs.
pub fn prune(
    conn: &Connection,
    connection: &JmapConnection,
    listed: &HashSet<String>,
) -> Result<Settled> {
    let unlisted: Vec<String> = stored_events(conn, connection.id)?
        .into_iter()
        .map(|(remote_id, _, _)| remote_id)
        .filter(|remote_id| !listed.contains(remote_id))
        .collect();
    put_events(conn, connection, &[], &unlisted, false)
}

/// Settles the rows of the events of `calendar_id` that are in other
/// calendars too, after the user showed or hid it here: an event shows in
/// a calendar that shows, when it is in one.
pub fn rehome(conn: &Connection, calendar_id: i64) -> Result<Settled> {
    let Some(calendar) = caldav::get_calendar(conn, calendar_id)? else {
        return Ok(Settled::default());
    };
    let Some(connection) = get(conn, calendar.connection_id)? else {
        return Ok(Settled::default());
    };
    let uids: HashSet<String> = stored_events(conn, connection.id)?
        .into_iter()
        .filter(|(_, _, calendar_ids)| {
            calendar_ids.len() > 1 && calendar_ids.contains(&calendar.url)
        })
        .map(|(_, uid, _)| uid)
        .collect();
    let mut settle = Settle::new(conn, &connection, HashSet::new(), HashSet::new(), false)?;
    for uid in &uids {
        settle.uid(uid)?;
    }
    Ok(settle.settled)
}

/// Marks those of `events` that are private events in someone else's
/// calendar, of which the server shows the time and nothing of what they
/// are (draft section 5.7), also when a mail tells more of them. It shows a
/// team's to its members in full.
pub fn mark_private(conn: &Connection, events: &mut [CalendarEvent]) -> Result<()> {
    // None, unless someone shares a mailbox or calendars with the user.
    let theirs: HashSet<i64> = conn
        .prepare_cached(
            "SELECT c.id FROM calendars c JOIN calendar_connections n ON n.id = c.connection_id
             WHERE c.shared_in = 1 AND n.kind = 'jmap'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut statement = conn.prepare_cached(
        "SELECT EXISTS (
           SELECT 1 FROM calendar_events e
           JOIN calendars c ON c.id = e.calendar_id
           JOIN jmap_calendar_events j
             ON j.connection_id = c.connection_id AND j.uid = e.ical_uid
           WHERE e.id = ?1
             AND COALESCE(json_extract(j.object, '$.privacy'), 'public') <> 'public'
             AND COALESCE(json_extract(j.object, '$.title'),
                          json_extract(j.object, '$.description'),
                          json_extract(j.object, '$.locations'),
                          json_extract(j.object, '$.participants')) IS NULL)",
    )?;
    // The occurrences of a series share its row.
    let mut known = HashMap::new();
    for event in events {
        if !event.calendar_id.is_some_and(|id| theirs.contains(&id)) {
            continue;
        }
        event.private = match known.get(&event.id) {
            Some(private) => *private,
            None => {
                let private = statement.query_row([event.id], |row| row.get(0))?;
                known.insert(event.id, private);
                private
            }
        };
    }
    Ok(())
}

/// Marks the calendars of the connection as someone else's: those of a
/// shared mailbox, or of an owner whose mailbox isn't open here.
pub fn mark_shared_in(conn: &Connection, connection_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendars SET shared_in = 1 WHERE connection_id = ?1 AND shared_in = 0",
        [connection_id],
    )?;
    Ok(())
}

/// What the server has of the events a row shows (see [`Settle`]).
#[derive(Debug, Default)]
pub struct RowEvents {
    /// The ids of the server's events of the row's UID that show in the
    /// row's calendar.
    pub ids: Vec<String>,
    /// The event itself among them, apart from its occurrences: its id, its
    /// JSON as the server sent it, and the iCalendar it converts to.
    pub series: Option<(String, String, Option<String>)>,
    /// The iCalendar the row shows of them.
    pub ical: Option<String>,
    /// Those of them also in calendars this app can't take them out of,
    /// as calendars that don't show here or are read-only: their ids, with
    /// the calendars that this app can take them out of.
    pub elsewhere: Vec<(String, Vec<String>)>,
}

/// What the server has of the events the row `event_id` shows, nothing for
/// a row of no calendar.
pub fn row_events(
    conn: &Connection,
    connection: &JmapConnection,
    event_id: i64,
) -> Result<RowEvents> {
    let row: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT ical_uid, calendar_id FROM calendar_events WHERE id = ?1",
            [event_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((uid, Some(calendar_id))) = row else {
        return Ok(RowEvents::default());
    };
    let settle = Settle::new(conn, connection, HashSet::new(), HashSet::new(), false)?;
    let mut statement = conn.prepare_cached(
        "SELECT remote_id, recurrence_id, calendar_ids, object, ical FROM jmap_calendar_events
         WHERE connection_id = ?1 AND uid = ?2 ORDER BY remote_id",
    )?;
    let objects = statement
        .query_map(params![connection.id, uid], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // The calendars the user may take events out of here.
    let writable: HashSet<String> = caldav::connection_calendars(conn, connection.id)?
        .into_iter()
        .filter(|calendar| calendar.enabled && !calendar.read_only)
        .map(|calendar| calendar.url)
        .collect();
    let mut events = RowEvents::default();
    let mut members = Vec::new();
    for (remote_id, recurrence_id, calendar_ids, object, ical) in objects {
        let calendar_ids: Vec<String> = serde_json::from_str(&calendar_ids).unwrap_or_default();
        if settle.home(&calendar_ids) != Some(calendar_id) {
            continue;
        }
        if !calendar_ids.iter().all(|id| writable.contains(id)) {
            let here = calendar_ids
                .iter()
                .filter(|id| writable.contains(*id))
                .cloned()
                .collect();
            events.elsewhere.push((remote_id.clone(), here));
        }
        events.ids.push(remote_id.clone());
        if recurrence_id.is_none() && events.series.is_none() {
            events.series = Some((remote_id.clone(), object, ical.clone()));
        }
        if let Some(ical) = ical {
            members.push(Member {
                remote_id,
                recurrence_id,
                ical,
            });
        }
    }
    events.ical = shape(&uid, members).map(|shaped| shaped.ical);
    Ok(events)
}

/// Keeps what the server has of the event `event_id` beside the copy here,
/// before it is deleted (see [`calendar::mark_deleted`]). Nothing for an
/// event of another kind of calendar, or with a change waiting to go up.
pub fn keep_server_copy(conn: &Connection, event_id: i64) -> Result<()> {
    let connection = conn
        .query_row(
            connection_select!(
                "id = (SELECT c.connection_id FROM calendar_events e
                       JOIN calendars c ON c.id = e.calendar_id
                       WHERE e.id = ?1 AND e.dirty = 0 AND e.deleted = 0)"
            ),
            [event_id],
            connection_row,
        )
        .optional()?;
    let Some(connection) = connection else {
        return Ok(());
    };
    if let Some(ical) = row_events(conn, &connection, event_id)?.ical {
        conn.execute(
            "UPDATE calendar_events SET server_raw = ?2 WHERE id = ?1",
            params![event_id, ical],
        )?;
    }
    Ok(())
}

/// Gives the row `event_id` the server's copy of its event back over the
/// change made here, which goes, as when the server's copy won over an
/// edit or a deletion here. The row's own dates changed here have to be kept
/// or ended by then, as its text goes first. What this gives are other series
/// of the UID that went.
pub fn take_server_copy(
    conn: &Connection,
    connection: &JmapConnection,
    event_id: i64,
) -> Result<Vec<DeletedSeries>> {
    // Without the copy it showed, the row takes the server's anew.
    conn.execute(
        "UPDATE calendar_events
         SET dirty = 0, deleted = 0, edited_fields = 0, status = NULL, ical_raw = NULL,
             server_raw = NULL, server_schedules = 0
         WHERE id = ?1",
        [event_id],
    )?;
    settle_row(conn, connection, event_id)
}

/// Settles the events of the UID of the row `event_id` again, as when the
/// server's copy changed: a row with no change waiting to go up takes the
/// server's copy. Gives the series that went with dates changed here.
pub fn settle_row(
    conn: &Connection,
    connection: &JmapConnection,
    event_id: i64,
) -> Result<Vec<DeletedSeries>> {
    let uid: Option<String> = conn
        .query_row(
            "SELECT ical_uid FROM calendar_events WHERE id = ?1",
            [event_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(uid) = uid else {
        return Ok(Vec::new());
    };
    let mut settle = Settle::new(conn, connection, HashSet::new(), HashSet::new(), false)?;
    settle.uid(&uid)?;
    Ok(settle.settled.deleted)
}

/// The row `event_id` as it is now, with what the server has of its event
/// (see [`row_events`]), while a change of it waits to go up.
pub fn pending_row(
    conn: &Connection,
    connection: &JmapConnection,
    event_id: i64,
) -> Result<Option<(SyncRow, RowEvents)>> {
    let pending: Option<bool> = conn
        .query_row(
            "SELECT dirty != 0 OR deleted != 0 FROM calendar_events WHERE id = ?1",
            [event_id],
            |row| row.get(0),
        )
        .optional()?;
    if pending != Some(true) {
        return Ok(None);
    }
    let Some(row) = calendar::sync_row_for(conn, event_id)? else {
        return Ok(None);
    };
    Ok(Some((row, row_events(conn, connection, event_id)?)))
}

/// Records that one occurrence of the event `event_id` changed on the
/// server: its copy here reads `ical_raw`, and the server's copy an edit
/// waiting to go up was made over, if any, `server_raw` (see
/// [`calendar::set_series_copy`]).
pub fn occurrence_changed(
    conn: &Connection,
    event_id: i64,
    ical_raw: &str,
    server_raw: Option<&str>,
) -> Result<()> {
    calendar::set_occurrence_copy(conn, event_id, None, ical_raw)?;
    if let Some(server_raw) = server_raw {
        conn.execute(
            "UPDATE calendar_events SET server_raw = ?2 WHERE id = ?1 AND server_raw IS NOT NULL",
            params![event_id, server_raw],
        )?;
    }
    Ok(())
}

/// Forgets the server's event `remote_id`, which the server answered it
/// doesn't have, as a pull does with one it destroyed: a change of the row
/// that showed it goes up as a new event (see [`row_events`]).
pub fn lost(conn: &Connection, connection_id: i64, remote_id: &str) -> Result<()> {
    remove_event(conn, connection_id, remote_id)?;
    Ok(())
}

fn stored_uid(conn: &Connection, connection_id: i64, remote_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT uid FROM jmap_calendar_events WHERE connection_id = ?1 AND remote_id = ?2",
            params![connection_id, remote_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Removes a stored event. Returns its UID, if it was stored.
fn remove_event(conn: &Connection, connection_id: i64, remote_id: &str) -> Result<Option<String>> {
    let uid = stored_uid(conn, connection_id, remote_id)?;
    conn.execute(
        "DELETE FROM jmap_calendar_events WHERE connection_id = ?1 AND remote_id = ?2",
        params![connection_id, remote_id],
    )?;
    Ok(uid)
}

/// What orders the calendars an event may show in: those that show first,
/// then the server's default, then by its order and name (draft section 4),
/// then as they came here.
type HomeOrder = (bool, bool, u64, String, i64);

/// One of the events of a UID that has a home.
struct Member {
    remote_id: String,
    recurrence_id: Option<String>,
    ical: String,
}

/// A row that shows events of the connection.
struct Row {
    id: i64,
    calendar_id: i64,
    href: Option<String>,
    ical: Option<String>,
    dirty: bool,
    deleted: bool,
}

/// Settles the rows of UIDs, one at a time.
struct Settle<'a> {
    conn: &'a Connection,
    connection_id: i64,
    account_id: i64,
    /// The calendars here that events may show in, by their ids on the
    /// server: the local id, and what orders it.
    homes: HashMap<String, (i64, HomeOrder)>,
    /// Calendars here about to go, whose rows move or go with them.
    leaving: HashSet<i64>,
    /// The ids of events the server destroyed.
    gone: HashSet<String>,
    notify: bool,
    settled: Settled,
}

impl<'a> Settle<'a> {
    fn new(
        conn: &'a Connection,
        connection: &JmapConnection,
        leaving: HashSet<i64>,
        gone: HashSet<String>,
        notify: bool,
    ) -> Result<Self> {
        let objects = calendars(conn, connection.id)?;
        let homes = caldav::connection_calendars(conn, connection.id)?
            .into_iter()
            .filter(|calendar| !leaving.contains(&calendar.id))
            .map(|calendar| {
                let (is_default, sort_order, name) = order_of(objects.get(&calendar.url));
                let order = (
                    !calendar.enabled,
                    !is_default,
                    sort_order,
                    name,
                    calendar.id,
                );
                (calendar.url, (calendar.id, order))
            })
            .collect();
        Ok(Self {
            conn,
            connection_id: connection.id,
            account_id: connection.account_id,
            homes,
            leaving,
            gone,
            notify,
            settled: Settled::default(),
        })
    }

    /// The calendar here an event in `calendar_ids` shows in, if any.
    fn home(&self, calendar_ids: &[String]) -> Option<i64> {
        calendar_ids
            .iter()
            .filter_map(|id| self.homes.get(id))
            .min_by(|a, b| a.1.cmp(&b.1))
            .map(|(id, _)| *id)
    }

    /// Makes the rows of `uid` as its events say.
    fn uid(&mut self, uid: &str) -> Result<()> {
        let conn = self.conn;
        let mut statement = conn.prepare_cached(
            "SELECT remote_id, recurrence_id, calendar_ids, ical FROM jmap_calendar_events
             WHERE connection_id = ?1 AND uid = ?2 ORDER BY remote_id",
        )?;
        let objects = statement
            .query_map(params![self.connection_id, uid], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut groups: BTreeMap<i64, Vec<Member>> = BTreeMap::new();
        for (remote_id, recurrence_id, calendar_ids, ical) in objects {
            let calendar_ids: Vec<String> = serde_json::from_str(&calendar_ids).unwrap_or_default();
            if let (Some(ical), Some(home)) = (ical, self.home(&calendar_ids)) {
                groups.entry(home).or_default().push(Member {
                    remote_id,
                    recurrence_id,
                    ical,
                });
            }
        }
        let shaped: BTreeMap<i64, Shaped> = groups
            .into_iter()
            .filter_map(|(home, members)| Some((home, shape(uid, members)?)))
            .collect();

        let mut statement = conn.prepare_cached(
            "SELECT e.id, e.calendar_id, e.caldav_href, e.ical_raw, e.dirty, e.deleted
             FROM calendar_events e JOIN calendars c ON c.id = e.calendar_id
             WHERE c.connection_id = ?1 AND e.ical_uid = ?2
             ORDER BY e.id",
        )?;
        let rows = statement
            .query_map(params![self.connection_id, uid], |row| {
                Ok(Row {
                    id: row.get(0)?,
                    calendar_id: row.get(1)?,
                    href: row.get(2)?,
                    ical: row.get(3)?,
                    dirty: row.get(4)?,
                    deleted: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // The row in each home that the server's copy updates, as
        // `calendar::upsert_remote` finds it: the one known by the events'
        // id, else the first. The others are free to move or go, but for
        // changes waiting to go up.
        let mut at: HashMap<i64, Row> = HashMap::new();
        let mut free = Vec::new();
        for row in rows {
            let spare = match shaped.get(&row.calendar_id) {
                None => Some(row),
                Some(shaped) => match at.get(&row.calendar_id) {
                    Some(kept)
                        if kept.href.as_ref() == Some(&shaped.href)
                            || row.href.as_ref() != Some(&shaped.href) =>
                    {
                        Some(row)
                    }
                    _ => at.insert(row.calendar_id, row),
                },
            };
            if let Some(spare) = spare.filter(|row| !row.dirty && !row.deleted) {
                free.push(spare);
            }
        }

        for (home, shaped) in shaped {
            if let Entry::Vacant(slot) = at.entry(home) {
                // A row moves with its events, or else with its UID.
                let index = free
                    .iter()
                    .position(|row| {
                        row.href
                            .as_ref()
                            .is_some_and(|href| shaped.ids.contains(href))
                    })
                    .or_else(|| (!free.is_empty()).then_some(0));
                if let Some(index) = index {
                    let mut row = free.remove(index);
                    conn.execute(
                        "UPDATE calendar_events SET calendar_id = ?2, caldav_href = ?3 WHERE id = ?1",
                        params![row.id, home, shaped.href],
                    )?;
                    row.calendar_id = home;
                    row.href = Some(shaped.href.clone());
                    slot.insert(row);
                    self.settled.changed = true;
                }
            }
            if let Some(row) = at.get(&home) {
                // A change waiting to go up stays (see `calendar::upsert_remote`).
                // A new event of this device that the server has already, as
                // when the answer to its creation got lost, goes up as an
                // edit of the server's copy.
                if row.dirty && !row.deleted && row.href.is_none() {
                    conn.execute(
                        "UPDATE calendar_events SET caldav_href = ?2, server_raw = ?3 WHERE id = ?1",
                        params![row.id, shaped.href, shaped.ical],
                    )?;
                }
                if row.dirty || row.deleted {
                    continue;
                }
                if row.href.as_ref() == Some(&shaped.href)
                    && row.ical.as_ref() == Some(&shaped.ical)
                {
                    continue;
                }
            }
            let events = parse_ics(&shaped.ical);
            let Some(main) = events
                .iter()
                .find(|event| event.recurrence_id_ms.is_none())
                .or_else(|| events.first())
            else {
                tracing::warn!(uid, "a JMAP calendar event converted to no event");
                continue;
            };
            let inserted = calendar::upsert_remote(
                conn,
                self.account_id,
                home,
                &shaped.href,
                "",
                &shaped.ical,
                main,
            )?;
            self.settled.changed = true;
            if inserted && self.notify {
                self.settled.added.push(NewEventInfo {
                    summary: main.summary.clone(),
                    starts_at: main.starts_at_ms,
                    all_day: main.all_day,
                });
            }
        }

        // Rows no event shows in any more: those of events the server
        // destroyed go as such, the others as when their calendar goes. Dates
        // changed here are kept of both. A calendar about to go takes its own
        // rows along.
        for row in free {
            if self.leaving.contains(&row.calendar_id) {
                continue;
            }
            match &row.href {
                Some(href) if self.gone.contains(href) => {
                    let deleted = calendar::delete_by_href(conn, row.calendar_id, href)?;
                    self.settled.deleted.extend(deleted);
                }
                _ => {
                    let kept = keep_deleted(conn, &[row.id])?;
                    self.settled.deleted.extend(kept);
                    calendar::forget_event(conn, row.id)?;
                }
            }
            self.settled.changed = true;
        }
        Ok(())
    }
}

/// What a row shows of the events of one UID with one home.
struct Shaped {
    /// The id of the event the row is known by.
    href: String,
    ical: String,
    /// The ids of the events it shows.
    ids: HashSet<String>,
}

/// The row that shows the events of one UID with one home. A series
/// stands for its occurrences, so events of the UID besides it are left
/// out; occurrences without it come in their order, one each.
fn shape(uid: &str, mut members: Vec<Member>) -> Option<Shaped> {
    let ids = members
        .iter()
        .map(|member| member.remote_id.clone())
        .collect();
    if let Some(series) = members
        .iter()
        .position(|member| member.recurrence_id.is_none())
    {
        if members.len() > 1 {
            tracing::warn!(uid, "a JMAP calendar holds more than a series of one UID");
        }
        let series = members.swap_remove(series);
        return Some(Shaped {
            href: series.remote_id,
            ical: series.ical,
            ids,
        });
    }
    members.sort_by(|a, b| (&a.recurrence_id, &a.remote_id).cmp(&(&b.recurrence_id, &b.remote_id)));
    members.dedup_by(|later, earlier| later.recurrence_id == earlier.recurrence_id);
    let href = members.first()?.remote_id.clone();
    let ical = if members.len() == 1 {
        members.swap_remove(0).ical
    } else {
        crate::calendar::combined(members.iter().map(|member| member.ical.as_str()))?
    };
    Some(Shaped { href, ical, ids })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use serde_json::json;

    const URL: &str = "https://jmap.example.com";

    /// A row of `calendar_events`: its id, its calendar by its id on the
    /// server, its href, title, and whether it's deleted.
    type Shown = (i64, Option<String>, Option<String>, Option<String>, bool);

    fn ical(uid: &str, summary: &str, occurrence: Option<&str>) -> String {
        let occurrence = occurrence
            .map(|at| format!("RECURRENCE-ID:{at}\r\n"))
            .unwrap_or_default();
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\n\
             UID:{uid}\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20261210T090000Z\r\n\
             {occurrence}SUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    fn event(id: &str, uid: &str, calendars: &[&str], summary: &str) -> StoredEvent {
        StoredEvent {
            remote_id: id.into(),
            uid: uid.into(),
            recurrence_id: None,
            calendar_ids: calendars.iter().map(|id| id.to_string()).collect(),
            default_alerts: false,
            object: json!({"id": id, "uid": uid, "title": summary}).to_string(),
            ical: Some(ical(uid, summary, None)),
        }
    }

    fn occurrence(id: &str, uid: &str, summary: &str, at: &str) -> StoredEvent {
        let mut event = event(id, uid, &["a"], summary);
        event.recurrence_id = Some(at.into());
        event.ical = Some(ical(uid, summary, Some(at)));
        event
    }

    fn calendar(id: &str, order: u64, subscribed: bool) -> Value {
        json!({
            "id": id, "name": id.to_uppercase(), "sortOrder": order,
            "isSubscribed": subscribed,
        })
    }

    /// Account 1's connection, with the calendars a and b, in that order,
    /// and c, which the user didn't subscribe to.
    fn connected(conn: &Connection) -> JmapConnection {
        assert_eq!(offer(conn, 1, URL, "u1").unwrap(), Offered::Added);
        let connection = of_account(conn, 1).unwrap().unwrap();
        let calendars = [
            calendar("a", 1, true),
            calendar("b", 2, true),
            calendar("c", 3, false),
        ];
        put_calendars(conn, &connection, &calendars, Removed::Unlisted).unwrap();
        connection
    }

    fn local(conn: &Connection, connection: &JmapConnection, remote: &str) -> i64 {
        conn.query_row(
            "SELECT id FROM calendars WHERE connection_id = ?1 AND url = ?2",
            params![connection.id, remote],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn rows(conn: &Connection, uid: &str) -> Vec<Shown> {
        conn.prepare(
            "SELECT e.id, c.url, e.caldav_href, e.summary, e.deleted
             FROM calendar_events e LEFT JOIN calendars c ON c.id = e.calendar_id
             WHERE e.ical_uid = ?1 ORDER BY e.id",
        )
        .unwrap()
        .query_map([uid], |row| {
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
        .unwrap()
    }

    fn shown(id: i64, calendar: &str, href: &str, summary: &str) -> Shown {
        (
            id,
            Some(calendar.into()),
            Some(href.into()),
            Some(summary.into()),
            false,
        )
    }

    fn stored(conn: &Connection, connection: &JmapConnection) -> Vec<String> {
        let mut ids: Vec<String> = stored_events(conn, connection.id)
            .unwrap()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn a_copy_stored_under_googles_product_stays_plain_once_settled_again() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        // As stored before a JMAP copy dropped Google's prodId: its
        // description read as HTML.
        let mut old = event("e1", "u1", &["a"], "Syntax");
        old.ical = Some(
            ical("u1", "Syntax", None)
                .replace(
                    "PRODID:-//Test//EN",
                    "PRODID:-//Google Inc//Google Calendar 70.9054//EN",
                )
                .replace(
                    "SUMMARY:Syntax",
                    "SUMMARY:Syntax\r\nDESCRIPTION:Use <b>literal</b> &amp\\; here",
                ),
        );
        put_events(&conn, &connection, &[old], &[], false).unwrap();
        let read = |conn: &Connection| -> (Option<String>, String, String) {
            conn.query_row(
                "SELECT e.description, e.ical_raw, j.ical
                 FROM calendar_events e, jmap_calendar_events j
                 WHERE e.ical_uid = 'u1' AND j.uid = 'u1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(read(&conn).0.as_deref(), Some("Use literal & here"));
        let object: String = conn
            .query_row("SELECT object FROM jmap_calendar_events", [], |row| {
                row.get(0)
            })
            .unwrap();

        calendar::reread_plain_descriptions(&conn).unwrap();
        let plain = Some("Use <b>literal</b> &amp; here");
        // Settled again, as when the server's copy wins, it stays so.
        let id = rows(&conn, "u1")[0].0;
        take_server_copy(&conn, &connection, id).unwrap();
        let (description, ical_raw, server_copy) = read(&conn);
        assert_eq!(description.as_deref(), plain);
        for copy in [&ical_raw, &server_copy] {
            assert!(!copy.contains("Google"), "{copy}");
        }
        // The server's own event stays as it sent it.
        let kept: String = conn
            .query_row("SELECT object FROM jmap_calendar_events", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(kept, object);
        calendar::reread_plain_descriptions(&conn).unwrap();
        assert_eq!(read(&conn), (description, ical_raw, server_copy));
    }

    #[test]
    fn offers_add_keep_and_move_the_connection() {
        let conn = testutil::calendar_conn();
        assert!(!offered(&conn, 1, URL, "u1").unwrap());
        assert_eq!(offer(&conn, 1, URL, "u1").unwrap(), Offered::Added);
        let connection = of_account(&conn, 1).unwrap().unwrap();
        assert!(connection.enabled);
        assert_eq!(synced_accounts(&conn, 1).unwrap(), ["u1"]);
        assert!(offered(&conn, 1, URL, "u1").unwrap());
        assert_eq!(offer(&conn, 1, URL, "u1").unwrap(), Offered::Kept);
        // A connection the user paused stays paused.
        caldav::set_connection_enabled(&conn, connection.id, false).unwrap();
        assert_eq!(offer(&conn, 1, URL, "u1").unwrap(), Offered::Kept);
        assert!(synced_accounts(&conn, 1).unwrap().is_empty());

        // Calendars in another account of the server are other calendars,
        // so what the device had of the first ones goes.
        put_calendars(
            &conn,
            &connection,
            &[calendar("a", 1, true)],
            Removed::Unlisted,
        )
        .unwrap();
        put_events(
            &conn,
            &connection,
            &[event("e1", "u1", &["a"], "Standup")],
            &[],
            false,
        )
        .unwrap();
        set_calendar_state(&conn, connection.id, "s1").unwrap();
        set_event_state(&conn, connection.id, Some("s2")).unwrap();
        assert!(!offered(&conn, 1, URL, "u2").unwrap());
        assert_eq!(offer(&conn, 1, URL, "u2").unwrap(), Offered::Moved);
        let moved = of_account(&conn, 1).unwrap().unwrap();
        assert_eq!(
            (moved.id, moved.remote_account_id.as_str()),
            (connection.id, "u2")
        );
        assert!(moved.calendar_state.is_none() && moved.event_state.is_none());
        assert!(!moved.enabled);
        assert!(calendars(&conn, moved.id).unwrap().is_empty());
        assert!(
            caldav::connection_calendars(&conn, moved.id)
                .unwrap()
                .is_empty()
        );
        assert!(stored(&conn, &moved).is_empty() && rows(&conn, "u1").is_empty());
        // So are those of another server, and a sync finds them moved.
        let elsewhere = "https://other.example.com";
        assert!(open(&conn, moved.id, URL, "u2").unwrap().is_some());
        let reopened = open(&conn, moved.id, elsewhere, "u2").unwrap().unwrap();
        assert_eq!(reopened.base_url, elsewhere);
        assert_eq!(offer(&conn, 1, elsewhere, "u2").unwrap(), Offered::Kept);

        // Withdrawn, it goes with its calendars.
        assert!(withdraw(&conn, 1).unwrap());
        assert!(of_account(&conn, 1).unwrap().is_none());
        assert!(!withdraw(&conn, 1).unwrap());
        assert!(open(&conn, moved.id, elsewhere, "u2").unwrap().is_none());
    }

    fn sharer(remote: &str, name: &str) -> Sharer {
        Sharer {
            remote_account_id: remote.into(),
            owner: CalendarOwner {
                name: name.into(),
                address: Some(format!("{remote}@example.com")),
            },
        }
    }

    /// Whose calendars sync beside the account's own, and in which account
    /// of the server.
    fn sharing(conn: &Connection) -> Vec<(String, String)> {
        others(conn, 1)
            .unwrap()
            .into_iter()
            .map(|theirs| (theirs.owner.unwrap().name, theirs.remote_account_id))
            .collect()
    }

    #[test]
    fn others_calendars_sync_beside_the_accounts_own() {
        let conn = testutil::calendar_conn();
        let (ann, team) = (sharer("u2", "Ann"), sharer("t1", "Team"));
        // They are on the server that has the account's own.
        assert!(!keep_others(&conn, 1, std::slice::from_ref(&ann)).unwrap());
        assert!(sharing(&conn).is_empty());
        let own = connected(&conn);
        assert!(keep_others(&conn, 1, &[team.clone(), ann.clone()]).unwrap());
        let shared = |name: &str, remote: &str| (name.to_owned(), remote.to_owned());
        assert_eq!(sharing(&conn), [shared("Ann", "u2"), shared("Team", "t1")]);
        assert!(!keep_others(&conn, 1, &[ann.clone(), team.clone()]).unwrap());
        assert_eq!(of_account(&conn, 1).unwrap().unwrap(), own);
        assert_eq!(offer(&conn, 1, URL, "u1").unwrap(), Offered::Kept);

        // Every account of the server names its calendars and its events by
        // ids of its own, which may read the same, and an event may be in
        // the calendars of several people.
        let anns = others(&conn, 1).unwrap().remove(0);
        put_events(
            &conn,
            &own,
            &[event("e1", "u1", &["a"], "Mine")],
            &[],
            false,
        )
        .unwrap();
        put_calendars(&conn, &anns, &[calendar("a", 1, true)], Removed::Unlisted).unwrap();
        put_events(
            &conn,
            &anns,
            &[event("e1", "u1", &["a"], "Hers")],
            &[],
            false,
        )
        .unwrap();
        let titles = |conn: &Connection| -> Vec<Option<String>> {
            rows(conn, "u1").into_iter().map(|row| row.3).collect()
        };
        assert_eq!(titles(&conn), [Some("Mine".into()), Some("Hers".into())]);
        let owners = |conn: &Connection| -> Vec<Option<CalendarOwner>> {
            let mut calendars = caldav::list_calendars(conn, Some(1)).unwrap();
            calendars.retain(|calendar| calendar.url == "a");
            calendars.sort_by_key(|calendar| calendar.id);
            calendars
                .into_iter()
                .map(|calendar| calendar.owner)
                .collect()
        };
        assert_eq!(owners(&conn), [None, Some(ann.owner.clone())]);

        // Their server's name for them follows.
        let renamed = sharer("u2", "Ann Example");
        assert!(keep_others(&conn, 1, &[renamed.clone(), team.clone()]).unwrap());
        assert_eq!(owners(&conn), [None, Some(renamed.owner)]);
        assert_eq!(others(&conn, 1).unwrap()[0].id, anns.id);

        // What someone stops sharing goes, and nothing else does.
        assert!(keep_others(&conn, 1, std::slice::from_ref(&team)).unwrap());
        assert_eq!(sharing(&conn), [shared("Team", "t1")]);
        assert_eq!(titles(&conn), [Some("Mine".into())]);
        assert!(get(&conn, anns.id).unwrap().is_none());
        assert!(calendars(&conn, anns.id).unwrap().is_empty());

        // They go with the server, as others there may have the same ids.
        assert_eq!(offer(&conn, 1, URL, "u9").unwrap(), Offered::Moved);
        assert!(sharing(&conn).is_empty());
        assert!(keep_others(&conn, 1, std::slice::from_ref(&team)).unwrap());
        assert!(give_way(&conn, 1).unwrap());
        assert!(of_account(&conn, 1).unwrap().is_none() && sharing(&conn).is_empty());
    }

    /// Someone's calendars are with whichever account here is theirs, or has
    /// their mailbox, and no connection to them is taken for another's.
    #[test]
    fn someones_calendars_are_told_by_their_account_and_its_server() {
        let conn = testutil::calendar_conn();
        connected(&conn);
        let ann = sharer("u2", "Ann");
        keep_others(&conn, 1, std::slice::from_ref(&ann)).unwrap();
        let anns = others(&conn, 1).unwrap().remove(0);
        let elsewhere = "https://elsewhere.example.com";
        for (url, remote, found) in [
            (URL, "u2", Some(&anns)),
            (URL, "u1", None),
            (elsewhere, "u2", None),
        ] {
            assert_eq!(open(&conn, anns.id, url, remote).unwrap().as_ref(), found);
        }
        assert_eq!(others(&conn, 1).unwrap(), std::slice::from_ref(&anns));

        let on_the_server = format!("{URL}/jmap/session");
        for (account_id, url, remote, found) in [
            (2, on_the_server.as_str(), "u2", true),
            (1, on_the_server.as_str(), "u2", false),
            (2, on_the_server.as_str(), "u3", false),
            (2, elsewhere, "u2", false),
        ] {
            let theirs = others_to(&conn, account_id, url, remote).unwrap();
            assert_eq!(theirs.first(), found.then_some(&anns));
        }
        let here = |account_id, url: &str| present(&conn, account_id, url).unwrap();
        assert_eq!(here(2, &on_the_server), HashSet::from(["u1".to_owned()]));
        assert!(here(1, URL).is_empty() && here(2, elsewhere).is_empty());
        // Also those a CalDAV server syncs in place of the JMAP server.
        stand_by(&conn, 3, URL, "u3").unwrap();
        assert_eq!(here(1, URL), HashSet::from(["u3".to_owned()]));
    }

    #[test]
    fn others_calendars_are_part_of_the_accounts_own_connection() {
        let conn = testutil::calendar_conn();
        let own = connected(&conn);
        keep_others(&conn, 1, &[sharer("u2", "Ann"), sharer("t1", "Team")]).unwrap();
        let theirs = others(&conn, 1).unwrap();
        for connection in &theirs {
            let mut calendar = calendar("a", 1, true);
            calendar["name"] = json!(connection.owner.as_ref().unwrap().name);
            put_calendars(&conn, connection, &[calendar], Removed::Unlisted).unwrap();
        }
        let shown = |conn: &Connection| {
            let mut listed = caldav::list_connections(conn).unwrap();
            assert_eq!(listed.len(), 1);
            let shown = listed.remove(0);
            assert_eq!(shown.id, own.id);
            (shown.enabled, shown.calendars.join(" "), shown.last_error)
        };
        let error = |id: i64, error: Option<&str>| {
            caldav::set_connection_error(&conn, id, error).unwrap();
        };
        let all = "A B Ann Team".to_owned();
        assert_eq!(shown(&conn), (true, all.clone(), None));
        // What goes wrong with them shows, after what does with the user's.
        error(theirs[1].id, Some("theirs"));
        assert_eq!(shown(&conn).2.as_deref(), Some("theirs"));
        error(own.id, Some("mine"));
        assert_eq!(shown(&conn).2.as_deref(), Some("mine"));

        // One switch pauses them all, also those that come later.
        assert!(caldav::set_connection_enabled(&conn, own.id, false).unwrap());
        assert_eq!(shown(&conn), (false, all, None));
        let sharers = ["u2", "t1", "u3"].map(|remote| sharer(remote, remote));
        keep_others(&conn, 1, &sharers).unwrap();
        let syncing = |conn: &Connection| {
            let syncing = others(conn, 1).unwrap();
            syncing.iter().filter(|theirs| theirs.enabled).count()
        };
        assert_eq!((others(&conn, 1).unwrap().len(), syncing(&conn)), (3, 0));
        assert!(caldav::set_connection_enabled(&conn, own.id, true).unwrap());
        assert_eq!(syncing(&conn), 3);

        // The lookups of an account's connections find its own.
        let kind = CalendarConnectionKind::Jmap;
        let found = caldav::provider_connection(&conn, 1, kind)
            .unwrap()
            .unwrap();
        assert_eq!(found.id, own.id);
        let connections = caldav::account_connections(&conn, 1).unwrap();
        assert_eq!(connections.len(), 1);
        // Removed, it takes them along.
        caldav::remove_connection(&conn, own.id).unwrap();
        assert!(others(&conn, 1).unwrap().is_empty());
        assert!(caldav::list_calendars(&conn, Some(1)).unwrap().is_empty());
    }

    #[test]
    fn new_events_never_go_to_someone_elses_calendar_by_themselves() {
        let conn = testutil::calendar_conn();
        offer(&conn, 1, URL, "u1").unwrap();
        keep_others(&conn, 1, &[sharer("t1", "Team")]).unwrap();
        let own = of_account(&conn, 1).unwrap().unwrap();
        let team = others(&conn, 1).unwrap().remove(0);
        let writable = |id: &str, default: bool| json!({"id": id, "name": id, "isDefault": default, "myRights": {"mayWriteAll": true}});
        let put = |connection: &JmapConnection, calendars: &[Value]| {
            put_calendars(&conn, connection, calendars, Removed::Unlisted).unwrap();
        };
        let default = |conn: &Connection| {
            caldav::default_calendar(conn, 1)
                .unwrap()
                .map(|calendar| (calendar.url, calendar.owner.is_none(), calendar.is_default))
        };
        // A team's members see its default calendar, which is the team's.
        put(&team, &[writable("a", true), writable("b", false)]);
        assert_eq!(default(&conn), None);
        caldav::ensure_default_calendar(&conn, 1, None).unwrap();
        assert_eq!(default(&conn), None);
        put(&own, &[writable("a", false), writable("b", true)]);
        assert_eq!(default(&conn), Some(("b".into(), true, true)));
        // Neither does the team's moving to another change it.
        put(&team, &[writable("a", false), writable("b", true)]);
        assert_eq!(default(&conn), Some(("b".into(), true, true)));
        put(&own, &[writable("a", true), writable("b", false)]);
        assert_eq!(default(&conn), Some(("a".into(), true, true)));
        // Nor does one left alone take its place.
        put(&own, &[]);
        assert_eq!(default(&conn), None);
    }

    #[test]
    fn subscribed_calendars_show_as_the_server_has_them() {
        let conn = testutil::calendar_conn();
        offer(&conn, 1, URL, "u1").unwrap();
        let connection = of_account(&conn, 1).unwrap().unwrap();
        let work =
            json!({"id": "a", "name": "Work", "color": "CornflowerBlue", "isSubscribed": true});
        let hidden = json!({"id": "b", "name": "Hidden", "color": "#ABC", "isVisible": false});
        let theirs = json!({"id": "c", "name": "Theirs", "isSubscribed": false});
        let all = [work.clone(), hidden.clone(), theirs.clone()];
        let put = put_calendars(&conn, &connection, &all, Removed::Unlisted).unwrap();
        assert!(put.changed);
        assert_eq!(put.arrived, HashSet::from(["a".to_owned(), "b".to_owned()]));
        let listed = |conn: &Connection| {
            caldav::connection_calendars(conn, connection.id)
                .unwrap()
                .into_iter()
                .map(|c| (c.url, c.display_name, c.color, c.enabled, c.read_only))
                .collect::<Vec<_>>()
        };
        let calendar = |url: &str, name: &str, color: &str, enabled: bool| {
            (
                url.to_owned(),
                Some(name.to_owned()),
                Some(color.to_owned()),
                enabled,
                true,
            )
        };
        assert_eq!(
            listed(&conn),
            [
                calendar("b", "Hidden", "#aabbcc", false),
                calendar("a", "Work", "#6495ed", true),
            ]
        );
        assert_eq!(calendars(&conn, connection.id).unwrap().len(), 3);
        // The same calendars again change nothing.
        assert_eq!(
            put_calendars(&conn, &connection, &all, Removed::Unlisted).unwrap(),
            CalendarsPut::default()
        );

        // The color the user chose here stays, and so does whether a
        // calendar shows, while the server's stay the same.
        let a = local(&conn, &connection, "a");
        caldav::set_calendar_color(&conn, a, "#112233", false).unwrap();
        caldav::set_calendar_enabled(&conn, a, false).unwrap();
        let renamed = json!({"id": "a", "name": "Office", "color": "CornflowerBlue"});
        let put = put_calendars(&conn, &connection, &[renamed], Removed::Destroyed(&[])).unwrap();
        assert!(put.changed && put.arrived.is_empty());
        assert_eq!(listed(&conn)[1], calendar("a", "Office", "#112233", false));
        // The server's color comes back when the user's goes.
        conn.execute("UPDATE calendars SET color = NULL WHERE id = ?1", [a])
            .unwrap();
        assert!(
            put_calendars(&conn, &connection, &[], Removed::Destroyed(&[]))
                .unwrap()
                .changed
        );
        assert_eq!(listed(&conn)[1], calendar("a", "Office", "#6495ed", false));
        // A color the user chose on another device follows.
        caldav::set_calendar_color(&conn, a, "#112233", false).unwrap();
        let recolored = json!({"id": "a", "name": "Office", "color": "Red"});
        let put = put_calendars(&conn, &connection, &[recolored], Removed::Destroyed(&[])).unwrap();
        assert!(put.changed && put.arrived.is_empty());
        assert_eq!(listed(&conn)[1], calendar("a", "Office", "#ff0000", false));
        // But for one the server refused, which this device alone has.
        caldav::set_calendar_color(&conn, a, "#112233", true).unwrap();
        let recolored = json!({"id": "a", "name": "Office", "color": "Blue"});
        put_calendars(&conn, &connection, &[recolored], Removed::Destroyed(&[])).unwrap();
        assert_eq!(listed(&conn)[1], calendar("a", "Office", "#112233", false));
        // Shown on the server from another device, it shows here too.
        let visible = json!({"id": "b", "name": "Hidden", "color": "#ABC", "isVisible": true});
        put_calendars(&conn, &connection, &[visible], Removed::Destroyed(&[])).unwrap();
        assert_eq!(listed(&conn)[0], calendar("b", "Hidden", "#aabbcc", true));

        // One the user subscribes to comes here.
        let subscribed = json!({"id": "c", "name": "Theirs", "isSubscribed": true});
        let put =
            put_calendars(&conn, &connection, &[subscribed], Removed::Destroyed(&[])).unwrap();
        assert!(put.changed);
        assert_eq!(put.arrived, HashSet::from(["c".to_owned()]));
        // One destroyed goes, and the defaults of its alerts with it.
        let alerts = json!({"k1": {"@type": "Alert", "trigger": {"offset": "-PT10M"}}});
        let alerting =
            json!({"id": "a", "name": "Office", "color": "Red", "defaultAlertsWithTime": alerts});
        let put = put_calendars(&conn, &connection, &[alerting], Removed::Destroyed(&[])).unwrap();
        assert_eq!(put.new_defaults, HashSet::from(["a".to_owned()]));
        let put =
            put_calendars(&conn, &connection, &[], Removed::Destroyed(&["a".into()])).unwrap();
        assert!(put.changed);
        assert_eq!(put.new_defaults, HashSet::from(["a".to_owned()]));
        assert!(listed(&conn).iter().all(|calendar| calendar.0 != "a"));
        assert!(!calendars(&conn, connection.id).unwrap().contains_key("a"));
        // Those a listing leaves out go too.
        put_calendars(&conn, &connection, &[theirs], Removed::Unlisted).unwrap();
        assert!(listed(&conn).is_empty());
        assert_eq!(calendars(&conn, connection.id).unwrap().len(), 1);
    }

    /// What the user may do with a calendar's events shows with them, so
    /// rights that change alone have them shown again.
    #[test]
    fn a_calendar_whose_rights_change_reads_differently() {
        let conn = testutil::calendar_conn();
        offer(&conn, 1, URL, "u1").unwrap();
        let connection = of_account(&conn, 1).unwrap().unwrap();
        let put = |rights: Value| {
            let mut calendar = calendar("a", 1, true);
            calendar["myRights"] = rights;
            put_calendars(&conn, &connection, &[calendar], Removed::Unlisted).unwrap()
        };
        let own = json!({"mayReadItems": true, "mayWriteOwn": true});
        assert!(put(own.clone()).changed);
        assert!(!put(own).changed);
        let all = json!({"mayReadItems": true, "mayWriteOwn": true, "mayWriteAll": true});
        // Neither makes it a calendar to read alone.
        assert!(put(all.clone()).changed);
        assert!(!put(all).changed);
    }

    #[test]
    fn calendars_list_again_for_another_user_of_their_server() {
        let conn = testutil::calendar_conn();
        for account in [1, 2] {
            offer(&conn, account, URL, "team").unwrap();
            let connection = of_account(&conn, account).unwrap().unwrap();
            set_calendar_state(&conn, connection.id, "s1").unwrap();
            set_event_state(&conn, connection.id, Some("s2")).unwrap();
        }
        let states = |account: i64| {
            let connection = of_account(&conn, account).unwrap().unwrap();
            (connection.calendar_state, connection.event_state)
        };
        list_again(&conn, 1).unwrap();
        assert_eq!(states(1), (None, None));
        assert_eq!(states(2), (Some("s1".into()), Some("s2".into())));
    }

    #[test]
    fn an_event_shows_once_in_its_home() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let standup = |calendars: &[&str], summary: &str| event("e1", "u1", calendars, summary);
        let settled =
            put_events(&conn, &connection, &[standup(&["a"], "Standup")], &[], true).unwrap();
        assert!(settled.changed);
        let added = settled.added.iter().map(|event| event.summary.as_deref());
        assert_eq!(added.collect::<Vec<_>>(), [Some("Standup")]);
        let id = rows(&conn, "u1")[0].0;
        assert_eq!(rows(&conn, "u1"), [shown(id, "a", "e1", "Standup")]);
        // The same event again changes nothing.
        let again =
            put_events(&conn, &connection, &[standup(&["a"], "Standup")], &[], true).unwrap();
        assert!(!again.changed && again.added.is_empty());

        // In both calendars it shows once, in the first. Moved to the
        // second, its row moves along and isn't new.
        put_events(
            &conn,
            &connection,
            &[standup(&["a", "b"], "Standup")],
            &[],
            true,
        )
        .unwrap();
        assert_eq!(rows(&conn, "u1"), [shown(id, "a", "e1", "Standup")]);
        let moved = put_events(&conn, &connection, &[standup(&["b"], "Retro")], &[], true).unwrap();
        assert!(moved.changed && moved.added.is_empty());
        assert_eq!(rows(&conn, "u1"), [shown(id, "b", "e1", "Retro")]);

        // It shows in a calendar that shows when one does (draft section 4).
        put_events(
            &conn,
            &connection,
            &[standup(&["a", "b"], "Retro")],
            &[],
            true,
        )
        .unwrap();
        assert_eq!(rows(&conn, "u1"), [shown(id, "a", "e1", "Retro")]);
        let a = local(&conn, &connection, "a");
        caldav::set_calendar_enabled(&conn, a, false).unwrap();
        assert!(rehome(&conn, a).unwrap().changed);
        assert_eq!(rows(&conn, "u1"), [shown(id, "b", "e1", "Retro")]);
        caldav::set_calendar_enabled(&conn, a, true).unwrap();
        assert!(rehome(&conn, a).unwrap().changed);
        assert!(!rehome(&conn, a).unwrap().changed);
        assert_eq!(rows(&conn, "u1"), [shown(id, "a", "e1", "Retro")]);
        // So does the server's order, when it changes.
        let reordered = [calendar("a", 3, true), calendar("b", 2, true)];
        assert!(
            put_calendars(&conn, &connection, &reordered, Removed::Destroyed(&[]))
                .unwrap()
                .changed
        );
        assert_eq!(rows(&conn, "u1"), [shown(id, "b", "e1", "Retro")]);

        // In no calendar the user subscribed to, it isn't kept.
        let gone = put_events(&conn, &connection, &[standup(&["c"], "Retro")], &[], true).unwrap();
        assert!(gone.changed);
        assert!(rows(&conn, "u1").is_empty() && stored(&conn, &connection).is_empty());
    }

    #[test]
    fn an_invitation_from_mail_stays_when_its_event_goes() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        conn.execute(
            "INSERT INTO calendar_events (account_id, ical_uid, starts_at, message_id, summary)
             VALUES (1, 'u2', 1000, 77, 'Invitation')",
            [],
        )
        .unwrap();
        let invitation = conn.last_insert_rowid();
        // The server's copy takes the row of the invitation, which isn't new.
        let planning = |calendars: &[&str]| event("e2", "u2", calendars, "Planning");
        let settled = put_events(&conn, &connection, &[planning(&["a"])], &[], true).unwrap();
        assert!(settled.changed && settled.added.is_empty());
        assert_eq!(
            rows(&conn, "u2"),
            [shown(invitation, "a", "e2", "Planning")]
        );
        // Out of sight, the invitation stays, in no calendar.
        put_events(&conn, &connection, &[planning(&["c"])], &[], true).unwrap();
        let out_of_sight = (invitation, None, None, Some("Planning".into()), false);
        assert_eq!(rows(&conn, "u2"), [out_of_sight]);
        // Back, and then destroyed, it's cancelled.
        put_events(&conn, &connection, &[planning(&["a"])], &[], true).unwrap();
        assert_eq!(
            rows(&conn, "u2"),
            [shown(invitation, "a", "e2", "Planning")]
        );
        put_events(&conn, &connection, &[], &["e2".into()], true).unwrap();
        let cancelled = (invitation, None, None, Some("Planning".into()), true);
        assert_eq!(rows(&conn, "u2"), [cancelled]);
        let status: String = conn
            .query_row(
                "SELECT status FROM calendar_events WHERE id = ?1",
                [invitation],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "CANCELLED");
    }

    #[test]
    fn occurrences_without_their_series_show_in_one_row() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let later = occurrence("o2", "u3", "Visit again", "20261217T090000Z");
        let first = occurrence("o1", "u3", "Visit", "20261210T090000Z");
        // Cyrus may send the same occurrence twice.
        let mut twice = first.clone();
        twice.remote_id = "o3".into();
        put_events(&conn, &connection, &[later, first, twice], &[], false).unwrap();
        let shown_rows = rows(&conn, "u3");
        let id = shown_rows[0].0;
        assert_eq!(shown_rows, [shown(id, "a", "o1", "Visit")]);
        let raw: String = conn
            .query_row(
                "SELECT ical_raw FROM calendar_events WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        let summaries = parse_ics(&raw)
            .into_iter()
            .map(|event| event.summary.unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(summaries, ["Visit", "Visit again"]);

        // The series, once there, stands for them in the same row.
        put_events(
            &conn,
            &connection,
            &[event("s3", "u3", &["a"], "Visits")],
            &[],
            false,
        )
        .unwrap();
        assert_eq!(rows(&conn, "u3"), [shown(id, "a", "s3", "Visits")]);
        // An event of the UID in another calendar is another row.
        put_events(
            &conn,
            &connection,
            &[event("x3", "u3", &["b"], "Elsewhere")],
            &[],
            false,
        )
        .unwrap();
        let both = rows(&conn, "u3");
        assert_eq!(both[0], shown(id, "a", "s3", "Visits"));
        assert_eq!(both[1], shown(both[1].0, "b", "x3", "Elsewhere"));
        // An event that can't be converted shows nothing.
        let mut unreadable = event("x3", "u3", &["b"], "Elsewhere");
        unreadable.ical = None;
        put_events(&conn, &connection, &[unreadable], &[], false).unwrap();
        assert_eq!(rows(&conn, "u3"), [shown(id, "a", "s3", "Visits")]);
    }

    #[test]
    fn calendars_that_go_take_their_events_along() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let events = [
            event("e1", "u1", &["a", "b"], "Both"),
            event("e2", "u2", &["a"], "First"),
        ];
        put_events(&conn, &connection, &events, &[], false).unwrap();
        let both = rows(&conn, "u1")[0].0;
        assert_eq!(rows(&conn, "u1"), [shown(both, "a", "e1", "Both")]);
        // Unsubscribed, a calendar's events go, but for those in another,
        // whose rows move there.
        let unsubscribed = [calendar("a", 1, false)];
        let put =
            put_calendars(&conn, &connection, &unsubscribed, Removed::Destroyed(&[])).unwrap();
        assert!(put.changed);
        assert_eq!(rows(&conn, "u1"), [shown(both, "b", "e1", "Both")]);
        assert!(rows(&conn, "u2").is_empty());
        assert_eq!(stored(&conn, &connection), ["e1"]);
        // Destroyed, it goes with the rest.
        let put =
            put_calendars(&conn, &connection, &[], Removed::Destroyed(&["b".into()])).unwrap();
        assert!(put.changed);
        assert!(rows(&conn, "u1").is_empty() && stored(&conn, &connection).is_empty());
    }

    #[test]
    fn events_of_calendars_not_told_of_yet_wait_for_them() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let events = [
            event("e8", "u8", &["y"], "Later"),
            event("e9", "u9", &["z"], "Sooner"),
        ];
        put_events(&conn, &connection, &events, &[], false).unwrap();
        assert_eq!(stored(&conn, &connection), ["e8", "e9"]);
        assert!(rows(&conn, "u8").is_empty() && rows(&conn, "u9").is_empty());
        // One the user subscribed to shows them, another lets them go.
        let came = [calendar("y", 5, false), calendar("z", 4, true)];
        let put = put_calendars(&conn, &connection, &came, Removed::Destroyed(&[])).unwrap();
        assert!(put.changed);
        assert_eq!(put.arrived, HashSet::from(["z".to_owned()]));
        assert_eq!(stored(&conn, &connection), ["e9"]);
        let id = rows(&conn, "u9")[0].0;
        assert_eq!(rows(&conn, "u9"), [shown(id, "z", "e9", "Sooner")]);
    }

    #[test]
    fn a_listing_prunes_what_it_left_out() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let events = [
            event("e1", "u1", &["a"], "Kept"),
            event("e2", "u2", &["b"], "Gone"),
        ];
        put_events(&conn, &connection, &events, &[], false).unwrap();
        let listed = HashSet::from(["e1".to_owned()]);
        assert!(prune(&conn, &connection, &listed).unwrap().changed);
        assert!(!prune(&conn, &connection, &listed).unwrap().changed);
        assert_eq!(stored(&conn, &connection), ["e1"]);
        assert!(rows(&conn, "u2").is_empty());
        assert_eq!(rows(&conn, "u1").len(), 1);
    }

    #[test]
    fn events_taking_default_alerts_are_found_by_calendar() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let mut defaults = event("e1", "u1", &["a", "b"], "Defaults");
        defaults.default_alerts = true;
        let mut own = event("e2", "u2", &["a"], "Own");
        own.default_alerts = false;
        put_events(&conn, &connection, &[defaults, own], &[], false).unwrap();
        let found = |calendars: &[&str]| {
            let calendars = calendars.iter().map(|id| id.to_string()).collect();
            taking_defaults(&conn, connection.id, &calendars)
                .unwrap()
                .into_iter()
                .map(|object| serde_json::from_str::<Value>(&object).unwrap()["id"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(found(&["b"]), [json!("e1")]);
        assert!(found(&["c"]).is_empty());
    }

    #[test]
    fn a_switch_tells_calendars_by_the_names_that_only_one_has() {
        let carried = ["Work", "Home", "Twice", "Twice", "Here twice", "Gone"];
        let carried = carried.map(|name| Carried {
            name: name.into(),
            color: None,
            shows: true,
            hidden: false,
            default: false,
            shared: None,
        });
        let here = [" Home", "Work", "Twice", "Here twice", "Here twice", "New"];
        let matched = Carried::matched(&carried, &here, |name| Some(*name))
            .into_iter()
            .map(|(chosen, calendar)| (chosen.name.as_str(), *calendar))
            .collect::<Vec<_>>();
        assert_eq!(matched, [("Work", "Work"), ("Home", " Home")]);
    }

    /// How a calendar looks here: by its id on the server, its color, and
    /// whether it shows.
    type Look = (String, Option<String>, bool);

    fn looks(conn: &Connection, connection: &JmapConnection) -> Vec<Look> {
        let mut looks: Vec<_> = caldav::connection_calendars(conn, connection.id)
            .unwrap()
            .into_iter()
            .map(|calendar| (calendar.url, calendar.color, calendar.enabled))
            .collect();
        looks.sort();
        looks
    }

    fn look(id: &str, color: Option<&str>, shows: bool) -> Look {
        (id.to_owned(), color.map(str::to_owned), shows)
    }

    fn chosen(name: &str, shows: bool) -> Carried {
        Carried {
            name: name.into(),
            color: Some("#123456".into()),
            shows,
            hidden: false,
            default: true,
            shared: Some("https://dav.example.com/someone/".into()),
        }
    }

    /// A calendar takes how a switch left it whether it is here by then or
    /// not. Its events come with the first list that has it.
    #[test]
    fn a_calendar_looks_as_a_switch_left_it_when_it_comes_later() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let red = |subscribed| {
            let mut calendar = calendar("c", 3, subscribed);
            calendar["color"] = json!("#ff0000");
            calendar
        };
        put_calendars(&conn, &connection, &[red(false)], Removed::Destroyed(&[])).unwrap();
        let (plain, blue) = (None, Some("#123456"));
        let here = [look("a", plain, true), look("b", plain, true)];
        assert_eq!(looks(&conn, &connection), here);
        assert!(add_carried(&conn, &connection, "c", &chosen("C", false)).unwrap());
        let [a, b] = here;
        let with = |c| [a.clone(), b.clone(), c];
        assert_eq!(looks(&conn, &connection), with(look("c", blue, false)));
        let all = [calendar("a", 1, true), calendar("b", 2, true), red(true)];
        let put = put_calendars(&conn, &connection, &all, Removed::Unlisted).unwrap();
        assert_eq!(put.arrived, HashSet::from(["c".to_owned()]));
        assert_eq!(looks(&conn, &connection), with(look("c", blue, false)));
        // One that is here changes as far as it looks another way.
        assert!(!add_carried(&conn, &connection, "c", &chosen("C", false)).unwrap());
        assert!(add_carried(&conn, &connection, "c", &chosen("C", true)).unwrap());
        assert_eq!(looks(&conn, &connection), with(look("c", blue, true)));
        let put = put_calendars(&conn, &connection, &all, Removed::Unlisted).unwrap();
        assert!(!put.changed && put.arrived.is_empty());
        // Its server's color is there to go back to.
        caldav::drop_own_color(&conn, local(&conn, &connection, "c")).unwrap();
        let red = Some("#ff0000");
        assert_eq!(looks(&conn, &connection), with(look("c", red, true)));
    }

    /// So does one that the calendar's filter hid.
    #[test]
    fn a_calendar_hidden_before_a_switch_stays_hidden() {
        let conn = testutil::calendar_conn();
        let connection = connected(&conn);
        let hidden = Carried {
            hidden: true,
            ..chosen("Hidden", true)
        };
        for id in ["a", "c"] {
            assert!(add_carried(&conn, &connection, id, &hidden).unwrap());
            assert!(!add_carried(&conn, &connection, id, &hidden).unwrap());
        }
        assert!(add_carried(&conn, &connection, "b", &chosen("B", true)).unwrap());
        let out_of_view = ["a", "c"].map(|id| Some(local(&conn, &connection, id)));
        let expected = HashSet::from(out_of_view);
        assert_eq!(caldav::calendars_out_of_view(&conn).unwrap(), expected);
        // What an older version of the app kept says nothing of the filter.
        let older = r#"{"name": "A", "color": null, "shows": true, "default": false}"#;
        assert!(!serde_json::from_str::<Carried>(older).unwrap().hidden);
    }

    /// What a switch left for calendars that didn't come yet is of no use
    /// once a CalDAV server syncs them again.
    #[test]
    fn what_a_switch_left_goes_once_caldav_is_back() {
        let conn = testutil::calendar_conn();
        offer(&conn, 1, URL, "u1").unwrap();
        let own = Carried {
            shared: None,
            hidden: true,
            ..chosen("A", false)
        };
        set_carried(&conn, 1, &[own, chosen("Theirs", true)]).unwrap();
        assert!(give_way(&conn, 1).unwrap());
        assert!(others_carried(&conn, 1).unwrap().is_empty());
        let connection = connected(&conn);
        let plain = [look("a", None, true), look("b", None, true)];
        assert_eq!(looks(&conn, &connection), plain);
        assert!(caldav::calendars_out_of_view(&conn).unwrap().is_empty());
    }

    /// The calendars of a shared mailbox look as they did among those of the
    /// account that opens it, once they first come over JMAP.
    #[test]
    fn a_mailboxs_calendars_look_as_its_openers_switch_left_them() {
        let conn = testutil::calendar_conn();
        carry_to(&conn, 1, URL, "u1", &chosen("A", true)).unwrap();
        carry_to(&conn, 1, URL, "u1", &chosen("B", true)).unwrap();
        carry_to(&conn, 1, URL, "u1", &chosen("B", false)).unwrap();
        assert!(others_carried(&conn, 1).unwrap().is_empty());
        let connection = connected(&conn);
        let blue = Some("#123456");
        let expected = [look("a", blue, true), look("b", blue, false)];
        assert_eq!(looks(&conn, &connection), expected);
        let calendars = caldav::connection_calendars(&conn, connection.id).unwrap();
        assert!(calendars.iter().all(|calendar| !calendar.is_default));
    }

    #[test]
    fn colors_are_css_names_or_hexadecimal() {
        for (value, expected) in [
            ("CornflowerBlue", Some("#6495ed")),
            (" grey ", Some("#808080")),
            ("#ABC", Some("#aabbcc")),
            ("#a1B2c3", Some("#a1b2c3")),
            // Alpha, which the draft leaves out, goes.
            ("#abcd", Some("#aabbcc")),
            ("#A1B2C3D4", Some("#a1b2c3")),
            ("rgb(1, 2, 3)", None),
            ("#ab", None),
            ("#ggg", None),
            ("", None),
        ] {
            assert_eq!(color(value).as_deref(), expected, "{value}");
        }
    }
}
