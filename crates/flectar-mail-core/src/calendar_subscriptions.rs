//! Calendars published on the web as a file, such as public holidays or the
//! games of a team, that the user subscribed to (#258). They belong to this
//! device rather than to an account, and are only ever read.
//!
//! Whoever has the address of such a calendar can read it. The address is
//! kept in the credential store alone, and no error here repeats any of it.

use std::{collections::HashMap, time::Duration};

use reqwest::{StatusCode, header};
use rusqlite::{Connection, OptionalExtension, params};
use url::Url;

use crate::Core;
use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::calendar::file::{self, CalendarFile};
use crate::db::repo::caldav::ConnectionConfig;
use crate::db::{Db, repo};
use crate::error::{CoreError, Result};
use crate::events::CoreEvent;
use crate::models::{CalendarConnectionKind, now_ms};
use crate::net::public_https;

/// The account id of what belongs to this device.
const THIS_DEVICE: i64 = 0;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 5;

/// How long a file is left before it is asked for again: as long as it says
/// itself, within these limits, and 6 hours when it doesn't say.
const SHORTEST_REFRESH_MS: i64 = 15 * 60 * 1_000;
const USUAL_REFRESH_MS: i64 = 6 * 60 * 60 * 1_000;
const LONGEST_REFRESH_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// A calendar subscription, as Settings lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarSubscription {
    pub connection_id: i64,
    pub name: Option<String>,
    /// Whether the reminders in its file show.
    pub reminders: bool,
    /// Why the file could not be read the last time, as
    /// [`crate::models::CalendarConnection::last_error`] says it.
    pub last_error: Option<String>,
}

impl Core {
    /// Subscribe to the calendar published at `address`, under `name` or,
    /// when that is empty, the name its file has.
    pub async fn subscribe_to_calendar(&self, address: &str, name: String) -> Result<()> {
        let url = published_at(address)?;
        credentials::check_available_async(self.credentials.clone()).await?;
        let published = fetch(url.clone(), &Version::default())
            .await?
            .ok_or_else(|| CoreError::Network("the server sent no calendar".into()))?;
        self.keep_subscription(url, name, published).await
    }

    async fn keep_subscription(&self, url: Url, name: String, published: Published) -> Result<()> {
        let file = parse(published.text).await?;
        let connection_id = self
            .calendar_db
            .write(move |conn| add(conn, &name, &file, &published.version))
            .await?;
        if let Err(error) = credentials::store_async(
            self.credentials.clone(),
            THIS_DEVICE,
            Slot::CalendarSubscription(connection_id),
            url.into(),
        )
        .await
        {
            self.calendar_db
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    repo::caldav::remove_connection(&tx, connection_id)?;
                    tx.commit()?;
                    Ok(())
                })
                .await?;
            return Err(error);
        }
        self.refresh_cal_task(THIS_DEVICE).await;
        self.bus.emit(CoreEvent::CalendarUpdated {
            account_id: THIS_DEVICE,
        });
        Ok(())
    }

    /// The calendar subscriptions of this device, the oldest first.
    /// [`Self::remove_calendar_connection`] removes one.
    pub async fn calendar_subscriptions(&self) -> Result<Vec<CalendarSubscription>> {
        self.calendar_db.read(|conn| list(conn)).await
    }

    /// Sync all calendars because the user asked to, as
    /// [`Self::sync_calendars_now`] does, but with the files of the
    /// subscriptions, however recently they were read.
    pub async fn refresh_calendars(&self) -> Result<()> {
        self.calendar_db
            .write(|conn| {
                conn.execute("UPDATE calendar_subscriptions SET next_check_at = 0", [])?;
                Ok(())
            })
            .await?;
        self.sync_calendars_now().await;
        Ok(())
    }

    /// Show the reminders in the subscription's file, or not.
    pub async fn set_subscription_reminders(&self, connection_id: i64, on: bool) -> Result<()> {
        self.calendar_db
            .write(move |conn| set_reminders(conn, connection_id, on))
            .await?;
        self.bus.emit(CoreEvent::RemindersChanged);
        Ok(())
    }
}

/// The address `typed` names. Many sites link their calendars as webcal,
/// which is another name for https.
fn published_at(typed: &str) -> Result<Url> {
    let typed = typed.trim();
    match typed.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("webcal") => {
            public_https::url(&format!("https://{rest}"))
        }
        Some(_) => public_https::url(typed),
        None => public_https::url(&format!("https://{typed}")),
    }
}

/// What tells a server which version of its file is here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Version {
    etag: Option<String>,
    last_modified: Option<String>,
}

struct Published {
    text: String,
    version: Version,
}

/// What a server answers to a request for a file.
enum Answer {
    /// The file is still the version named in the request.
    Unchanged,
    Moved(Url),
    Sent(Published),
}

/// The file at `url`, or None when it is still `version`.
async fn fetch(mut url: Url, version: &Version) -> Result<Option<Published>> {
    for _ in 0..=MAX_REDIRECTS {
        let client = public_https::client(&url).await?;
        match ask(&client, url, version).await? {
            Answer::Unchanged => return Ok(None),
            Answer::Sent(published) => return Ok(Some(published)),
            Answer::Moved(target) => url = target,
        }
    }
    Err(CoreError::Network(
        "the server redirects too many times".into(),
    ))
}

async fn ask(client: &reqwest::Client, url: Url, version: &Version) -> Result<Answer> {
    let mut request = client.get(url.clone()).timeout(DOWNLOAD_LIMIT);
    if let Some(etag) = &version.etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    if let Some(last_modified) = &version.last_modified {
        request = request.header(header::IF_MODIFIED_SINCE, last_modified);
    }
    let response = request.send().await.map_err(|error| {
        if error.is_timeout() || error.is_connect() {
            CoreError::Offline
        } else {
            CoreError::Network(error.without_url().to_string())
        }
    })?;
    let sent = |name: header::HeaderName| {
        let value = response.headers().get(name)?;
        value.to_str().ok().map(str::to_owned)
    };
    let status = response.status();
    if status == StatusCode::NOT_MODIFIED {
        return Ok(Answer::Unchanged);
    }
    if status.is_redirection() {
        let target = sent(header::LOCATION)
            .and_then(|target| url.join(&target).ok())
            .ok_or_else(|| CoreError::Network("the server redirects to nowhere".into()))?;
        return public_https::url(target.as_str()).map(Answer::Moved);
    }
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Err(CoreError::NotACalendar);
    }
    if !status.is_success() {
        return Err(CoreError::Network(format!("the server answered {status}")));
    }
    let version = Version {
        etag: sent(header::ETAG),
        last_modified: sent(header::LAST_MODIFIED),
    };
    let text = crate::http_body::text(response, MAX_FILE_BYTES, "calendar file")
        .await
        .map_err(|error| match error {
            CoreError::ResponseTooLarge { .. } => file::too_large(),
            error => error,
        })?;
    Ok(Answer::Sent(Published { text, version }))
}

async fn parse(text: String) -> Result<CalendarFile> {
    tokio::task::spawn_blocking(move || file::read(&text))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?
}

/// Read the subscription's file again when it is due. Whether that changed
/// an event, or None when it isn't due yet or its calendar is hidden.
pub(crate) async fn sync(
    db: &Db,
    credentials: &CredentialStoreHandle,
    connection_id: i64,
) -> Result<Option<bool>> {
    let due = db
        .read(move |conn| due(conn, connection_id, now_ms()))
        .await?;
    let Some(version) = due else {
        return Ok(None);
    };
    match refresh(db, credentials, connection_id, version).await {
        Ok(changed) => Ok(Some(changed)),
        Err(error) => {
            if !matches!(error, CoreError::Offline) {
                let next = now_ms() + SHORTEST_REFRESH_MS;
                db.write(move |conn| check_again_at(conn, connection_id, next))
                    .await?;
            }
            Err(error)
        }
    }
}

async fn refresh(
    db: &Db,
    credentials: &CredentialStoreHandle,
    connection_id: i64,
    version: Version,
) -> Result<bool> {
    let address = credentials::load_async(
        credentials.clone(),
        THIS_DEVICE,
        Slot::CalendarSubscription(connection_id),
    )
    .await?;
    let published = fetch(public_https::url(&address)?, &version).await?;
    let (file, version) = match published {
        Some(published) => (Some(parse(published.text).await?), published.version),
        None => (None, version),
    };
    db.write(move |conn| {
        let tx = conn.transaction()?;
        let changed = keep(&tx, connection_id, file.as_ref(), &version)?;
        tx.commit()?;
        Ok(changed)
    })
    .await
}

fn list(conn: &Connection) -> Result<Vec<CalendarSubscription>> {
    let mut statement = conn.prepare(
        "SELECT s.connection_id, c.display_name, s.reminders, k.last_error
         FROM calendar_subscriptions s
         JOIN calendar_connections k ON k.id = s.connection_id
         JOIN calendars c ON c.connection_id = s.connection_id
         ORDER BY s.connection_id",
    )?;
    let subscriptions = statement
        .query_map([], |row| {
            Ok(CalendarSubscription {
                connection_id: row.get(0)?,
                name: row.get(1)?,
                reminders: row.get(2)?,
                last_error: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(subscriptions)
}

/// Keep a new subscription to `file`, whose connection id it returns.
fn add(conn: &mut Connection, name: &str, file: &CalendarFile, version: &Version) -> Result<i64> {
    let tx = conn.transaction()?;
    let mut connection = ConnectionConfig {
        id: 0,
        account_id: THIS_DEVICE,
        kind: CalendarConnectionKind::Subscription,
        base_url: String::new(),
        username: String::new(),
        principal_url: None,
        home_set_url: None,
        enabled: true,
        last_error: None,
    };
    connection.id = repo::caldav::insert_connection(&tx, &connection)?;
    let name = Some(name.trim())
        .filter(|name| !name.is_empty())
        .or(file.name.as_deref());
    // Every calendar of an account has a URL of its own here, which the
    // secret address must not be.
    let placeholder = format!("subscription:{}", connection.id);
    repo::caldav::upsert_calendar(&tx, &connection, &placeholder, name, None, true)?;
    tx.execute(
        "INSERT INTO calendar_subscriptions (connection_id, refresh_ms, next_check_at)
         VALUES (?1, ?2, 0)",
        params![connection.id, USUAL_REFRESH_MS],
    )?;
    keep(&tx, connection.id, Some(file), version)?;
    tx.commit()?;
    Ok(connection.id)
}

/// The version of the subscription's file that is here, when its calendar
/// shows and the file is to be asked for again by `now`.
fn due(conn: &Connection, connection_id: i64, now: i64) -> Result<Option<Version>> {
    Ok(conn
        .query_row(
            "SELECT c.ctag, c.sync_token FROM calendar_subscriptions s
             JOIN calendars c ON c.connection_id = s.connection_id
             WHERE s.connection_id = ?1 AND c.enabled = 1 AND s.next_check_at <= ?2",
            [connection_id, now],
            |row| {
                Ok(Version {
                    etag: row.get(0)?,
                    last_modified: row.get(1)?,
                })
            },
        )
        .optional()?)
}

/// Keep what the server just sent: `file`, which is `version`, or None when
/// that is the one here already. Whether an event changed.
fn keep(
    conn: &Connection,
    connection_id: i64,
    file: Option<&CalendarFile>,
    version: &Version,
) -> Result<bool> {
    let calendars = repo::caldav::connection_calendars(conn, connection_id)?;
    // It may have been removed while its file came.
    let Some(calendar) = calendars.first() else {
        return Ok(false);
    };
    let mut changed = false;
    if let Some(file) = file {
        changed = store(conn, calendar.id, file)?;
        let refresh_ms = file.refresh_ms.map_or(USUAL_REFRESH_MS, |asked| {
            asked.clamp(SHORTEST_REFRESH_MS, LONGEST_REFRESH_MS)
        });
        conn.execute(
            "UPDATE calendar_subscriptions SET refresh_ms = ?2 WHERE connection_id = ?1",
            [connection_id, refresh_ms],
        )?;
    }
    let now = now_ms();
    conn.execute(
        "UPDATE calendar_subscriptions SET next_check_at = ?2 + refresh_ms
         WHERE connection_id = ?1",
        [connection_id, now],
    )?;
    repo::caldav::set_sync_state(
        conn,
        calendar.id,
        version.etag.as_deref(),
        version.last_modified.as_deref(),
        now,
    )?;
    Ok(changed)
}

/// Make the calendar's events those of `file`. An event is known by its UID
/// and by a digest of its copy, in place of a server's address and ETag.
/// Whether anything changed.
fn store(conn: &Connection, calendar_id: i64, file: &CalendarFile) -> Result<bool> {
    let mut gone: HashMap<String, (i64, Option<String>)> =
        repo::calendar::hrefs_for_calendar(conn, calendar_id)?
            .into_iter()
            .map(|(id, uid, digest)| (uid, (id, digest)))
            .collect();
    let mut changed = false;
    for (event, copy) in &file.events {
        let digest = file::digest(copy.lines());
        let same = gone
            .remove(&event.uid)
            .is_some_and(|(_, stored)| stored.as_ref() == Some(&digest));
        if same {
            continue;
        }
        repo::calendar::upsert_remote(
            conn,
            THIS_DEVICE,
            calendar_id,
            &event.uid,
            &digest,
            copy,
            event,
        )?;
        changed = true;
    }
    for (id, _) in gone.values() {
        repo::calendar::hard_delete(conn, *id)?;
        changed = true;
    }
    Ok(changed)
}

fn check_again_at(conn: &Connection, connection_id: i64, at: i64) -> Result<()> {
    conn.execute(
        "UPDATE calendar_subscriptions SET next_check_at = ?2 WHERE connection_id = ?1",
        [connection_id, at],
    )?;
    Ok(())
}

fn set_reminders(conn: &Connection, connection_id: i64, on: bool) -> Result<()> {
    let found = conn.execute(
        "UPDATE calendar_subscriptions SET reminders = ?2 WHERE connection_id = ?1",
        params![connection_id, on],
    )?;
    if found == 0 {
        return Err(CoreError::NotFound("calendar subscription".into()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "calendar_subscriptions_tests.rs"]
mod tests;
