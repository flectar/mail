//! Calendars published on the web as a file, such as public holidays or the
//! games of a team, that the user subscribed to (#258). They belong to this
//! device rather than to an account, and are only ever read.
//!
//! Whoever has the address of such a calendar can read it. The address is
//! kept in the credential store alone, with the name and password its server
//! may ask for, and no error here repeats any of it.

mod address;
pub mod holidays;

use std::{collections::HashMap, net::IpAddr, time::Duration};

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
use crate::net::{proxy, public_https, retry_after, tls};
use crate::removal_notes;
use crate::sync::pacing::NAMED_MOST;

use address::{Address, Way};
pub use address::{Login, is_link, without_login};

/// The account id of what belongs to this device.
pub(crate) const THIS_DEVICE: i64 = 0;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(60);
const MAX_REDIRECTS: usize = 5;

/// How long a file is left before it is asked for again: as long as it says
/// itself, within these limits, and 6 hours when it doesn't say.
const SHORTEST_REFRESH_MS: i64 = 15 * 60 * 1_000;
const USUAL_REFRESH_MS: i64 = 6 * 60 * 60 * 1_000;
const LONGEST_REFRESH_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// How long a file that could not be read is left: the shortest refresh at
/// first, twice as long each time after, and no longer than this.
const LONGEST_RETRY_MS: i64 = 24 * 60 * 60 * 1_000;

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
    /// when that is empty, the name its file has. `login` is what its server
    /// asks for, as [`CoreError::NeedsReauth`] says. `from_link` is for an
    /// address that nobody typed.
    pub async fn subscribe_to_calendar(
        &self,
        address: &str,
        login: Option<Login>,
        name: String,
        from_link: bool,
    ) -> Result<()> {
        let address = Address::of(address, login, from_link)?;
        self.credentials.ask_again();
        credentials::check_available_async(self.credentials.clone()).await?;
        if self.subscribes_to(&address).await? {
            return Err(CoreError::AlreadySubscribed);
        }
        let sent = fetch(&address, &Version::default()).await?;
        let published = sent.ok_or_else(|| CoreError::CalendarNotSent {
            retry_after: None,
            detail: "unchanged".into(),
        })?;
        // Someone may give up while the file comes. From here on it finishes.
        let core = self.clone();
        tokio::spawn(async move { core.keep_subscription(address, name, published).await })
            .await
            .map_err(|error| CoreError::Other(error.to_string()))?
    }

    /// Whether this device subscribes to the calendar at `address` already.
    async fn subscribes_to(&self, address: &Address) -> Result<bool> {
        for subscription in self.calendar_subscriptions().await? {
            let id = subscription.connection_id;
            let kept = kept_address(&self.calendar_db, &self.credentials, id).await;
            if kept.is_ok_and(|(_, kept)| kept.url == address.url) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn keep_subscription(
        &self,
        address: Address,
        name: String,
        published: Published,
    ) -> Result<()> {
        let file = parse(published.text).await?;
        let public_only = address.public_only;
        let cleanup = self.removal_cleanup_lock.lock().await;
        let (connection_id, slot) = self
            .calendar_db
            .write(move |conn| {
                let id = add(conn, &name, &file, &published.version, public_only)?;
                Ok((id, slot(conn, id)?))
            })
            .await?;
        if let Err(error) = self.store_address(slot, &address).await {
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
        drop(cleanup);
        self.refresh_cal_task(THIS_DEVICE).await;
        self.bus.emit(CoreEvent::CalendarUpdated {
            account_id: THIS_DEVICE,
        });
        Ok(())
    }

    /// Give the credential store the address of a subscription, unless that
    /// is gone by now. Whoever calls this holds `removal_cleanup_lock`, so
    /// that it can't go meanwhile and leave its address behind.
    async fn store_address(&self, slot: Slot, address: &Address) -> Result<()> {
        let there = self
            .calendar_db
            .read(|conn| removal_notes::calendar_subscriptions(conn))
            .await?;
        if !matches!(slot, Slot::CalendarSubscription(key) if there.contains(&key)) {
            return Ok(());
        }
        credentials::store_async(
            self.credentials.clone(),
            THIS_DEVICE,
            slot,
            address.secret(),
        )
        .await
    }

    /// Read the subscription's file with another `login`, and keep that once
    /// its server takes it.
    pub async fn sign_in_to_subscription(&self, connection_id: i64, login: Login) -> Result<()> {
        self.credentials.ask_again();
        let db = &self.calendar_db;
        let (slot, mut address) = kept_address(db, &self.credentials, connection_id).await?;
        address.login = Some(login);
        read(db, connection_id, &address, Version::default()).await?;
        {
            let _cleanup = self.removal_cleanup_lock.lock().await;
            self.store_address(slot, &address).await?;
        }
        db.write(move |conn| repo::caldav::set_connection_error(conn, connection_id, None))
            .await?;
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
    /// subscriptions, however recently they were read. One whose server said
    /// how long to wait is left until then.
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
    Moved {
        target: Url,
        /// Where the answer came from: the server, or the proxy.
        from: Option<IpAddr>,
    },
    Sent(Published),
}

/// The file at `address`, or None when it is still `version`.
async fn fetch(address: &Address, version: &Version) -> Result<Option<Published>> {
    follow(address, version).await.map_err(|error| match error {
        CoreError::Network(detail) => CoreError::CalendarNotSent {
            retry_after: None,
            detail,
        },
        error => error,
    })
}

/// Ask for the file at `address`, and wherever its server redirects to.
async fn follow(address: &Address, version: &Version) -> Result<Option<Published>> {
    let mut url = address.url.clone();
    let mut local = None;
    for _ in 0..=MAX_REDIRECTS {
        let client = match address.way_to(&url, local.unwrap_or(false))? {
            Way::Entered => client()?,
            Way::Public => public_https::client(&url).await?,
        };
        match ask(&client, address, url, version).await? {
            Answer::Unchanged => return Ok(None),
            Answer::Sent(published) => return Ok(Some(published)),
            Answer::Moved { target, from } => {
                url = target;
                local = local.or_else(|| Some(address.is_local(from)));
            }
        }
    }
    Err(CoreError::Network(
        "the server redirects too many times".into(),
    ))
}

/// A client for the server of an address that someone entered. It keeps no
/// cookies and follows no redirects.
fn client() -> Result<reqwest::Client> {
    proxy::http_builder(proxy::Owner::App)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .user_agent(concat!("flectar-mail/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| CoreError::Network(error.to_string()))
}

/// Whether nothing listens where the request went.
fn is_refused(error: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(error), |error| error.source()).any(|error| {
        error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
    })
}

async fn ask(
    client: &reqwest::Client,
    address: &Address,
    url: Url,
    version: &Version,
) -> Result<Answer> {
    let mut request = client.get(url.clone()).timeout(DOWNLOAD_LIMIT);
    if let Some(etag) = &version.etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    if let Some(last_modified) = &version.last_modified {
        request = request.header(header::IF_MODIFIED_SINCE, last_modified);
    }
    if let Some(login) = address.login_at(&url) {
        request = request.basic_auth(&login.username, Some(&login.password));
    }
    let response = request.send().await.map_err(|error| {
        if tls::is_handshake_failure(&error) || (address.made_secure && is_refused(&error)) {
            CoreError::NoSecureConnection
        } else if error.is_timeout() || error.is_connect() {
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
        let mut target = sent(header::LOCATION)
            .and_then(|target| url.join(&target).ok())
            .ok_or_else(|| CoreError::Network("the server redirects to nowhere".into()))?;
        // It may have one (RFC 9110 section 10.2.2), which no server gets.
        target.set_fragment(None);
        return Ok(Answer::Moved {
            target,
            from: response.remote_addr().map(|from| from.ip()),
        });
    }
    // Another login doesn't help at a server that gets none.
    if status == StatusCode::UNAUTHORIZED && address.is_for(&url) {
        return Err(CoreError::NeedsReauth);
    }
    if !status.is_success()
        && let Some(wait) = retry_after::of(response.headers())
    {
        return Err(CoreError::CalendarNotSent {
            retry_after: Some(wait),
            detail: format!("HTTP {}", status.as_u16()),
        });
    }
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE) {
        return Err(CoreError::NotACalendar);
    }
    if !status.is_success() {
        return Err(CoreError::Network(format!("HTTP {}", status.as_u16())));
    }
    let version = Version {
        etag: sent(header::ETAG),
        last_modified: sent(header::LAST_MODIFIED),
    };
    let content_type = sent(header::CONTENT_TYPE).unwrap_or_default();
    let bytes = crate::http_body::bytes(response, MAX_FILE_BYTES, "calendar file")
        .await
        .map_err(|error| match error {
            CoreError::ResponseTooLarge { .. } => CoreError::CalendarTooLarge,
            error => error,
        })?;
    Ok(Answer::Sent(Published {
        text: text(bytes, &content_type),
        version,
    }))
}

/// The text of a file, in UTF-8 (RFC 5545 section 6) or what its server
/// calls it. One that is neither is of an older program in Western Europe.
fn text(bytes: Vec<u8>, content_type: &str) -> String {
    let bytes = match String::from_utf8(bytes) {
        Ok(text) => return text,
        Err(error) => error.into_bytes(),
    };
    let named = content_type.split(';').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        let label = value.trim().trim_matches('"').as_bytes();
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| encoding_rs::Encoding::for_label(label))?
    });
    let encoding = named
        .filter(|encoding| *encoding != encoding_rs::UTF_8)
        .unwrap_or(encoding_rs::WINDOWS_1252);
    encoding.decode(&bytes).0.into_owned()
}

async fn parse(text: String) -> Result<CalendarFile> {
    tokio::task::spawn_blocking(move || file::read(&text))
        .await
        .map_err(|error| CoreError::Other(error.to_string()))?
}

/// Read the subscription's file again when it is due, or when it could not be
/// read and the network is back (`returned`). Whether that changed an event,
/// or None when it isn't due yet or its calendar is hidden.
pub(crate) async fn sync(
    db: &Db,
    credentials: &CredentialStoreHandle,
    connection_id: i64,
    returned: bool,
) -> Result<Option<bool>> {
    let due = db
        .read(move |conn| due(conn, connection_id, now_ms(), returned))
        .await?;
    let Some(version) = due else {
        return Ok(None);
    };
    match refresh(db, credentials, connection_id, version).await {
        Ok(changed) => Ok(Some(changed)),
        Err(error) => {
            let named = match &error {
                CoreError::CalendarNotSent { retry_after, .. } => *retry_after,
                _ => None,
            };
            db.write(move |conn| failed(conn, connection_id, now_ms(), named))
                .await?;
            Err(error)
        }
    }
}

/// The subscription's address, and where the credential store has it.
async fn kept_address(
    db: &Db,
    credentials: &CredentialStoreHandle,
    connection_id: i64,
) -> Result<(Slot, Address)> {
    let (slot, public_only) = db
        .read(move |conn| {
            let public_only = conn.query_row(
                "SELECT public_only FROM calendar_subscriptions WHERE connection_id = ?1",
                [connection_id],
                |row| row.get(0),
            )?;
            Ok((slot(conn, connection_id)?, public_only))
        })
        .await?;
    let address = credentials::load_async(credentials.clone(), THIS_DEVICE, slot)
        .await
        .map_err(|error| match credentials::is_missing(&error) {
            true => CoreError::NoStoredAddress,
            false => error,
        })?;
    Ok((slot, Address::of(&address, None, public_only)?))
}

/// Where the credential store has the subscription's address.
pub(crate) fn slot(conn: &Connection, connection_id: i64) -> Result<Slot> {
    let key = conn.query_row(
        "SELECT address_key FROM calendar_subscriptions WHERE connection_id = ?1",
        [connection_id],
        |row| row.get(0),
    )?;
    Ok(Slot::CalendarSubscription(key))
}

async fn refresh(
    db: &Db,
    credentials: &CredentialStoreHandle,
    connection_id: i64,
    version: Version,
) -> Result<bool> {
    let (_, address) = kept_address(db, credentials, connection_id).await?;
    read(db, connection_id, &address, version).await
}

/// Read the subscription's file at `address`, unless it is still `version`.
/// Whether an event changed.
async fn read(db: &Db, connection_id: i64, address: &Address, version: Version) -> Result<bool> {
    let published = fetch(address, &version).await?;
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
fn add(
    conn: &mut Connection,
    name: &str,
    file: &CalendarFile,
    version: &Version,
    public_only: bool,
) -> Result<i64> {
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
        "INSERT INTO calendar_subscriptions
           (connection_id, address_key, public_only, refresh_ms, next_check_at)
         VALUES (?1, ?2, ?3, ?4, 0)",
        params![
            connection.id,
            rand::random_range(1..i64::MAX),
            public_only,
            USUAL_REFRESH_MS
        ],
    )?;
    keep(&tx, connection.id, Some(file), version)?;
    tx.commit()?;
    Ok(connection.id)
}

/// The version of the subscription's file that is here, when its calendar
/// shows and the file is to be asked for again by `now`. One that could not be
/// read is once the network is back (`returned`). A time further ahead than any
/// wait is from a clock that was wrong, and counts as over.
fn due(conn: &Connection, connection_id: i64, now: i64, returned: bool) -> Result<Option<Version>> {
    Ok(conn
        .query_row(
            "SELECT c.ctag, c.sync_token FROM calendar_subscriptions s
             JOIN calendars c ON c.connection_id = s.connection_id
             WHERE s.connection_id = ?1 AND c.enabled = 1
               AND s.not_before NOT BETWEEN ?2 + 1 AND ?2 + ?4
               AND (s.next_check_at NOT BETWEEN ?2 + 1 AND ?2 + ?4
                    OR (?3 AND s.failures > 0))",
            params![connection_id, now, returned, LONGEST_REFRESH_MS],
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
        "UPDATE calendar_subscriptions
         SET next_check_at = ?2 + refresh_ms, not_before = 0, failures = 0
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

struct StoredEvent {
    id: i64,
    uid: String,
    href: String,
    digest: Option<String>,
}

/// Make the calendar's events those of `file`. Whether anything changed.
fn store(conn: &Connection, calendar_id: i64, file: &CalendarFile) -> Result<bool> {
    let digests: Vec<String> = file
        .events
        .iter()
        .map(|(_, copy)| file::digest(copy.lines()))
        .collect();
    // The key and the digest of each event in the file, by its UID.
    let sent: HashMap<&str, (&String, &String)> = file
        .events
        .iter()
        .zip(file.keys.iter().zip(&digests))
        .map(|((event, _), known)| (event.uid.as_str(), known))
        .collect();
    let stored = conn
        .prepare(
            "SELECT id, ical_uid, caldav_href, etag,
                    CASE WHEN caldav_href = ical_uid
                              OR caldav_href GLOB '*' || char(10) || '????????T??????'
                         THEN ical_raw END
             FROM calendar_events WHERE calendar_id = ?1 AND caldav_href IS NOT NULL",
        )?
        .query_map([calendar_id], |row| {
            let uid: String = row.get(1)?;
            let href: String = row.get(2)?;
            let digest: Option<String> = row.get(3)?;
            let next = sent.get(uid.as_str());
            let copy: Option<String> = row.get(4)?;
            let copy = copy.as_deref().unwrap_or_default();
            let mut key = if href != uid {
                file::zoned_key(&href, copy)
            } else if let Some((next, _)) = next.filter(|(_, sent)| digest.as_ref() == Some(*sent))
            {
                // An older row that reads as before is the same event,
                // wherever its UID is from.
                (*next).clone()
            } else {
                file::legacy_key(&uid, copy).unwrap_or_else(|| href.clone())
            };
            // A single event can move without becoming a different event.
            if let Some((next, _)) = next
                && file::single(&key, &uid)
                && file::single(next, &uid)
            {
                key.clone_from(next);
            }
            Ok((
                key,
                StoredEvent {
                    id: row.get(0)?,
                    uid,
                    href,
                    digest,
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut gone: HashMap<String, StoredEvent> = HashMap::new();
    for (key, old) in stored {
        // Two older rows can come to the same event. One of them becomes it,
        // and the other keeps its old key, which no event has, and goes.
        let key = if gone.contains_key(&key) {
            old.href.clone()
        } else {
            key
        };
        gone.insert(key, old);
    }

    // upsert_remote also matches by ical_uid. Free a UID that now belongs to
    // someone else before writing either event, regardless of file order.
    // Keep the row until the end so SQLite cannot reuse its reminder ID.
    for (key, old) in &gone {
        if sent
            .get(old.uid.as_str())
            .is_some_and(|(new, _)| *new != key)
        {
            conn.execute(
                "UPDATE calendar_events SET ical_uid = ?2 WHERE id = ?1",
                params![old.id, format!("\n{}", old.id)],
            )?;
        }
    }

    let mut changed = false;
    for ((event, copy), (href, digest)) in file.events.iter().zip(file.keys.iter().zip(&digests)) {
        if let Some(old) = gone.remove(href) {
            if old.href != *href {
                conn.execute(
                    "UPDATE calendar_events SET caldav_href = ?2 WHERE id = ?1",
                    params![old.id, href],
                )?;
            }
            if old.uid == event.uid && old.digest.as_ref() == Some(digest) {
                continue;
            }
        }
        repo::calendar::upsert_remote(conn, THIS_DEVICE, calendar_id, href, digest, copy, event)?;
        changed = true;
    }
    for old in gone.values() {
        repo::calendar::hard_delete(conn, old.id)?;
        changed = true;
    }
    Ok(changed)
}

/// The file could not be read at `now`, and its server may have `named` how
/// long to wait.
fn failed(conn: &Connection, connection_id: i64, now: i64, named: Option<Duration>) -> Result<()> {
    let failures: Option<u32> = conn
        .query_row(
            "SELECT failures FROM calendar_subscriptions WHERE connection_id = ?1",
            [connection_id],
            |row| row.get(0),
        )
        .optional()?;
    // It may have been removed meanwhile.
    let Some(failures) = failures else {
        return Ok(());
    };
    let wait = (SHORTEST_REFRESH_MS << failures.min(10)).min(LONGEST_RETRY_MS);
    let named = named.map_or(0, |named| named.min(NAMED_MOST).as_millis() as i64);
    conn.execute(
        "UPDATE calendar_subscriptions
         SET next_check_at = ?2, not_before = ?3, failures = ?4 WHERE connection_id = ?1",
        params![
            connection_id,
            now + wait.max(named),
            if named > 0 { now + named } else { 0 },
            failures.saturating_add(1)
        ],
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
