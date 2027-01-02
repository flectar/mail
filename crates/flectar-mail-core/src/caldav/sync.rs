//! Per-calendar pull. Order per cycle: push dirty rows first (local intent
//! wins), then for each enabled collection a ctag gate, an incremental
//! sync-collection REPORT (RFC 6578) when we hold a token, a calendar-query
//! fallback otherwise, and calendar-multiget for changed resources.

use crate::calendar::parse_ics_on;
use crate::db::Db;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::events::{EventBus, NewEventInfo};
use crate::models::{Calendar, CalendarConnectionKind, now_ms};
use std::collections::HashSet;

use super::discovery::Rights;
use super::listing::{self, Calendars, ListCheck, Said};
use super::route::PendingPush;
use super::{Transport, err, push, xml};

const MULTIGET_BATCH: usize = 50;
pub(crate) const MAX_NEW_EVENT_NOTIFICATIONS: usize = 1_000;

/// Normalize an href to path form so stored values compare stably no matter
/// whether the server answered with absolute URLs or paths.
fn href_path(href: &str) -> String {
    match url::Url::parse(href) {
        Ok(u) => u.path().to_string(),
        Err(_) => href.to_string(),
    }
}

/// What one connection's cycle did.
#[derive(Debug, Default)]
pub struct Synced {
    pub changed: bool,
    pub new_events: Vec<NewEventInfo>,
    /// The first failed push or pull on this connection, even if other
    /// changes synced successfully.
    pub calendar_error: Option<String>,
    /// Why the cycle ended early, when what it did until then counts.
    pub stopped: Option<CoreError>,
}

impl Synced {
    pub(crate) fn add_new_events(&mut self, events: Vec<NewEventInfo>) {
        let remaining = MAX_NEW_EVENT_NOTIFICATIONS.saturating_sub(self.new_events.len());
        self.new_events.extend(events.into_iter().take(remaining));
    }
}

/// One CalDAV connection's cycle: its routed local changes first (local
/// intent wins, and their PUTs establish etags the pull then agrees with),
/// then every enabled calendar of the connection. With `check`, the
/// calendars the server has are followed (see [`super::listing`]); without,
/// they stay as they are, as Google's own list says which there are.
#[allow(clippy::too_many_arguments)]
pub async fn sync_connection(
    db: &Db,
    bus: &EventBus,
    t: &dyn Transport,
    account_id: i64,
    connection_id: i64,
    self_email: &str,
    pushes: &[PendingPush],
    check: Option<ListCheck<'_>>,
) -> Result<Synced> {
    let connection = db
        .read(move |conn| repo::caldav::get_connection(conn, connection_id))
        .await?;
    let principal = connection
        .as_ref()
        .and_then(|connection| connection.principal_url.clone());
    let mut list = connection
        .zip(check)
        .map(|(connection, check)| Calendars::of(db, bus, t, connection, check));
    if let Some(list) = &mut list {
        list.open().await?;
    }

    let mut synced = Synced::default();
    let mut changed_here = HashSet::new();
    let mut chunks: Vec<&[PendingPush]> = pushes
        .chunk_by(|a, b| a.calendar.id == b.calendar.id)
        .collect();
    if let Some(list) = &list {
        chunks.sort_by_cached_key(|pushes| list.is_further(&pushes[0].calendar));
    }
    for pushes in chunks {
        let calendar = &pushes[0].calendar;
        if let Some(list) = &mut list
            && list.lacks(calendar).await?
        {
            // They wait until it is back or gone.
            continue;
        }
        let pushed = push::push_routed(db, bus, t, account_id, self_email, pushes).await?;
        changed_here.insert(calendar.id);
        synced.changed |= pushed.changed;
        synced.add_new_events(pushed.new_events);
        synced.calendar_error = synced.calendar_error.or(pushed.calendar_error);
    }

    // A calendar's answer may have the list read, which may add calendars.
    let mut done = HashSet::new();
    loop {
        let calendars = db
            .read(move |conn| repo::caldav::connection_calendars(conn, connection_id))
            .await?;
        let mut next: Vec<Calendar> = calendars
            .iter()
            .filter(|calendar| calendar.enabled && !done.contains(&calendar.id))
            .cloned()
            .collect();
        if let Some(list) = &list {
            next.sort_by_cached_key(|calendar| list.is_further(calendar));
        }
        if next.is_empty() {
            if let Some(list) = &mut list
                && list.read_others().await?
            {
                continue;
            }
            if let Some(list) = list {
                synced.changed |= list.close(&calendars).await?;
            }
            return Ok(synced);
        }
        for cal in next {
            done.insert(cal.id);
            let said = match &mut list {
                Some(list) => list.says(&cal, changed_here.contains(&cal.id)).await,
                None => listing::ask(t, &cal.url)
                    .await
                    .map(|(_, item)| Said::Here(item.map(Box::new))),
            };
            let pulled = match said {
                Ok(Said::Missing) => continue,
                Ok(Said::LeftOut(why)) => {
                    let name = cal.display_name.as_deref();
                    synced
                        .calendar_error
                        .get_or_insert_with(|| push::sync_failure(name, &why));
                    continue;
                }
                Ok(Said::Here(state)) => {
                    sync_calendar(db, bus, t, account_id, &cal, principal.as_deref(), state).await
                }
                Err(error) => Err(error),
            };
            match pulled {
                Ok((changed, fresh)) => {
                    synced.changed |= changed;
                    synced.add_new_events(fresh);
                }
                Err(
                    error @ (CoreError::NeedsReauth
                    | CoreError::Offline
                    | CoreError::RateLimited { .. }),
                ) => return Err(error),
                Err(e) => {
                    tracing::warn!(calendar_id = cal.id, error = %e, "calendar sync failed");
                    let name = cal.display_name.as_deref();
                    synced
                        .calendar_error
                        .get_or_insert_with(|| push::sync_failure(name, &e));
                }
            }
        }
    }
}

/// One calendar's pull, and what the server says of its color and of the
/// user's rights in it now (see [`super::discovery::Rights`]), with
/// `principal_url` the user's principal as discovery found it. Google's
/// calendar list says those for its calendars instead. `state` is what the
/// server said of the calendar in this cycle, if anything.
async fn sync_calendar(
    db: &Db,
    bus: &EventBus,
    t: &dyn Transport,
    account_id: i64,
    calendar: &Calendar,
    principal_url: Option<&str>,
    state: Option<Box<xml::DavItem>>,
) -> Result<(bool, Vec<NewEventInfo>)> {
    let (calendar_id, calendar_url) = (calendar.id, calendar.url.as_str());
    let (stored_ctag, stored_token) = db
        .read(move |conn| repo::caldav::sync_state(conn, calendar_id))
        .await?;

    let mut look_changed = false;
    if let Some(item) = &state
        && calendar.kind == CalendarConnectionKind::Generic
    {
        let rights = Rights::of(item, calendar_url, principal_url);
        let color = item.color.clone();
        look_changed = db
            .write(move |conn| {
                let recolored =
                    repo::caldav::take_server_color(conn, calendar_id, color.as_deref())?;
                Ok(repo::caldav::set_calendar_rights(conn, calendar_id, rights)? || recolored)
            })
            .await?;
    }
    let (ctag, current_token) = state
        .map(|item| (item.ctag, item.sync_token))
        .unwrap_or_default();
    // Cheap gate: unchanged ctag = nothing to do.
    if ctag.is_some() && ctag == stored_ctag {
        return Ok((look_changed, Vec::new()));
    }

    // Changed hrefs via incremental sync, else the time-range fallback.
    let mut removed: Vec<String> = Vec::new();
    let mut changed: Vec<(String, Option<String>)> = Vec::new(); // (href, etag)
    let mut new_token: Option<String> = None;

    let mut incremental_ok = false;
    if let Some(token) = &stored_token {
        let resp = t
            .request(
                "REPORT",
                calendar_url,
                Some("1"),
                &[],
                Some(xml::report_sync_collection(token)),
            )
            .await?;
        if resp.status == 207 && !resp.body.contains("valid-sync-token") {
            let ms = xml::parse_multistatus(&resp.body)?;
            for item in &ms.items {
                let path = href_path(&item.href);
                if path.is_empty() || path == href_path(calendar_url) {
                    continue;
                }
                if item.status == 404 {
                    removed.push(path);
                } else {
                    changed.push((path, item.etag.clone()));
                }
            }
            new_token = ms.sync_token.or_else(|| current_token.clone());
            incremental_ok = true;
        }
        // 403/409/507 or valid-sync-token error: fall through to full query.
    }

    if !incremental_ok {
        let resp = t
            .request(
                "REPORT",
                calendar_url,
                Some("1"),
                &[],
                Some(xml::report_calendar_query()),
            )
            .await?;
        if resp.status != 207 {
            return Err(err(format!("calendar-query: HTTP {}", resp.status)));
        }
        let ms = xml::parse_multistatus(&resp.body)?;
        let server: Vec<(String, Option<String>)> = ms
            .items
            .iter()
            .filter(|i| i.status == 200 && !i.href.is_empty())
            .map(|i| (href_path(&i.href), i.etag.clone()))
            .collect();

        // Local rows in the window that vanished server-side are removals.
        let local = db
            .read(move |conn| repo::calendar::hrefs_for_calendar(conn, calendar_id))
            .await?;
        let server_set: std::collections::HashSet<&str> =
            server.iter().map(|(h, _)| h.as_str()).collect();
        for (_, href, _) in &local {
            if !server_set.contains(href.as_str()) {
                removed.push(href.clone());
            }
        }
        changed = server;
        new_token = current_token.clone();
    }

    // Drop unchanged etags before fetching bodies.
    {
        let local = db
            .read(move |conn| repo::calendar::hrefs_for_calendar(conn, calendar_id))
            .await?;
        let etags: std::collections::HashMap<String, Option<String>> = local
            .into_iter()
            .map(|(_, href, etag)| (href, etag))
            .collect();
        changed.retain(|(href, etag)| match etags.get(href) {
            Some(stored) => etag.is_none() || stored != etag,
            None => true,
        });
    }

    let mut changed_any = false;
    // Events inserted for the first time, surfaced as "new event" notifications
    // - but only for an incremental pull. The initial full sync would otherwise
    // flag every existing event as new.
    let mut new_events: Vec<NewEventInfo> = Vec::new();

    // Fetch changed resources in batches.
    for batch in changed.chunks(MULTIGET_BATCH) {
        let hrefs: Vec<String> = batch.iter().map(|(h, _)| h.clone()).collect();
        let resp = t
            .request(
                "REPORT",
                calendar_url,
                Some("1"),
                &[],
                Some(xml::report_multiget(&hrefs)),
            )
            .await?;
        if resp.status != 207 {
            return Err(err(format!("multiget: HTTP {}", resp.status)));
        }
        let ms = xml::parse_multistatus(&resp.body)?;
        let items: Vec<(String, String, String)> = ms
            .items
            .iter()
            .filter(|i| i.status == 200)
            .filter_map(|i| {
                Some((
                    href_path(&i.href),
                    i.etag.clone().unwrap_or_default(),
                    i.calendar_data.clone()?,
                ))
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        changed_any = true;
        // Google's copies keep a formatted description as HTML in
        // DESCRIPTION, whatever their PRODID (see `calendar::parse_ics_on`).
        let google = super::google_calendar_id(calendar_url).is_some();
        let batch_new = db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut fresh: Vec<NewEventInfo> = Vec::new();
                for (href, etag, ics) in &items {
                    // The master is the VEVENT without RECURRENCE-ID; overrides
                    // ride along inside ical_raw for the expander.
                    let events = parse_ics_on(ics, google);
                    let Some(master) = events
                        .iter()
                        .find(|e| e.recurrence_id_ms.is_none())
                        .or_else(|| events.first())
                    else {
                        continue;
                    };
                    let inserted = repo::calendar::upsert_remote(
                        &tx,
                        account_id,
                        calendar_id,
                        href,
                        etag,
                        ics,
                        master,
                    )?;
                    super::gone_dates::deleted_there_too(&tx, calendar_id, href, ics)?;
                    if inserted {
                        fresh.push(NewEventInfo {
                            summary: master.summary.clone(),
                            starts_at: master.starts_at_ms,
                            all_day: master.all_day,
                        });
                    }
                }
                tx.commit()?;
                Ok(fresh)
            })
            .await?;
        let remaining = MAX_NEW_EVENT_NOTIFICATIONS.saturating_sub(new_events.len());
        new_events.extend(batch_new.into_iter().take(remaining));
    }

    // Only the incremental path yields genuinely-new events worth announcing;
    // the initial/fallback full pull inserts the whole collection.
    if !incremental_ok {
        new_events.clear();
    }

    if !removed.is_empty() {
        changed_any = true;
        let deleted = db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut deleted = Vec::new();
                for href in &removed {
                    deleted.extend(repo::calendar::delete_by_href(&tx, calendar_id, href)?);
                }
                tx.commit()?;
                Ok(deleted)
            })
            .await?;
        super::gone_dates::tell_deleted(bus, deleted);
    }

    let synced_at = now_ms();
    db.write(move |conn| {
        repo::caldav::set_sync_state(
            conn,
            calendar_id,
            ctag.as_deref(),
            new_token.as_deref(),
            synced_at,
        )
    })
    .await?;
    Ok((changed_any || look_changed, new_events))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::caldav::http::{DavResponse, MockTransport};

    /// Account 1 with one CalDAV connection (id 1) syncing calendar 10.
    pub(crate) async fn seed_db() -> (Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("t.db")).unwrap();
        db.write(|c| {
            c.execute(
                "INSERT INTO calendar_connections (id, account_id, kind, base_url) VALUES (1, 1, 'generic', 'https://dav.example.com/')",
                [],
            )?;
            c.execute(
                "INSERT INTO calendars (id, account_id, connection_id, url, enabled) VALUES (10, 1, 1, 'https://dav.example.com/cal/me/work/', 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        (db, dir)
    }

    /// The calendar task's cycle for the seeded account's one connection.
    pub(crate) async fn sync_account(
        db: &Db,
        bus: &EventBus,
        t: &dyn Transport,
        account_id: i64,
        self_email: &str,
    ) -> Result<bool> {
        let mut own = crate::db::repo::sender_identities::OwnAddresses::default();
        own.insert(self_email.to_owned());
        let routes = db
            .read(move |c| crate::caldav::route::pending(c, account_id, &[], &own))
            .await?;
        let pushes: Vec<PendingPush> = routes.pushes.into_values().flatten().collect();
        sync_connection(db, bus, t, account_id, 1, self_email, &pushes, None)
            .await
            .map(|synced| synced.changed)
    }

    pub(crate) fn ms207(body: &str) -> DavResponse {
        DavResponse {
            dav: None,
            status: 207,
            etag: None,
            body: body.into(),
        }
    }

    const CTAG_1: &str = r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/"><d:response><d:href>/cal/me/work/</d:href><d:propstat><d:prop><cs:getctag>c1</cs:getctag><d:sync-token>tok-1</d:sync-token></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
    const QUERY_ONE: &str = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/cal/me/work/a.ics</d:href><d:propstat><d:prop><d:getetag>"e1"</d:getetag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
    const MULTIGET_ONE: &str = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>/cal/me/work/a.ics</d:href><d:propstat><d:prop><d:getetag>"e1"</d:getetag><c:calendar-data>BEGIN:VCALENDAR
BEGIN:VEVENT
UID:a@server
SUMMARY:Pulled
DTSTART:20260801T090000Z
DTEND:20260801T100000Z
END:VEVENT
END:VCALENDAR</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
    const SYNC_REMOVE: &str = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/cal/me/work/a.ics</d:href><d:status>HTTP/1.1 404 Not Found</d:status></d:response><d:sync-token>tok-2</d:sync-token></d:multistatus>"#;

    #[tokio::test]
    async fn initial_full_sync_then_incremental_removal() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();

        // Cycle 1: no token yet -> ctag probe, calendar-query, multiget.
        let t = MockTransport::new(vec![ms207(CTAG_1), ms207(QUERY_ONE), ms207(MULTIGET_ONE)]);
        let changed = sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert!(changed);
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].summary.as_deref(), Some("Pulled"));

        // Cycle 2: same ctag -> nothing else fetched.
        let t = MockTransport::new(vec![ms207(CTAG_1)]);
        let changed = sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert!(!changed);
        assert_eq!(t.seen.lock().unwrap().len(), 1);

        // Cycle 3: new ctag, incremental removal via stored token.
        let ctag2 = CTAG_1.replace("c1", "c2").replace("tok-1", "tok-2");
        let t = MockTransport::new(vec![ms207(&ctag2), ms207(SYNC_REMOVE)]);
        let changed = sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert!(changed);
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert!(events.is_empty());
    }

    async fn calendar_10(db: &Db) -> Calendar {
        db.read(|c| repo::caldav::get_calendar(c, 10))
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn each_cycle_learns_whose_a_calendar_is_and_what_the_user_may_do() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        db.write(|c| {
            c.execute(
                "UPDATE calendar_connections
                 SET principal_url = 'https://dav.example.com/principals/me/' WHERE id = 1",
                [],
            )?;
            // Pulled before, and unchanged since.
            repo::caldav::set_sync_state(c, 10, Some("c1"), Some("tok-1"), 1)
        })
        .await
        .unwrap();
        let rights = |privileges: &[&str], owner: &str| {
            let privileges: String = privileges
                .iter()
                .map(|privilege| format!("<d:privilege><d:{privilege}/></d:privilege>"))
                .collect();
            ms207(&CTAG_1.replace(
                "</d:prop>",
                &format!(
                    "<d:current-user-privilege-set>{privileges}</d:current-user-privilege-set>\
                     <d:owner><d:href>{owner}</d:href></d:owner></d:prop>"
                ),
            ))
        };
        // Shared with the user to read.
        let t = MockTransport::new(vec![rights(&["read"], "/principals/alice/")]);
        assert!(sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        let calendar = calendar_10(&db).await;
        assert!(calendar.read_only && calendar.shared_in);
        let t = MockTransport::new(vec![rights(&["read"], "/principals/alice/")]);
        assert!(!sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        // The user's own again, to write in.
        let t = MockTransport::new(vec![rights(&["read", "write"], "/principals/me/")]);
        assert!(sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        let calendar = calendar_10(&db).await;
        assert!(!calendar.read_only && !calendar.shared_in);
        assert!(!calendar.keeps_events);
        // To add and change events, and no more.
        let adds = ["read", "bind", "write-content"];
        let t = MockTransport::new(vec![rights(&adds, "/principals/me/")]);
        assert!(sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        let calendar = calendar_10(&db).await;
        assert!(!calendar.read_only && calendar.keeps_events);
        // What the server doesn't say stays as it was.
        db.write(|c| {
            c.execute("UPDATE calendars SET read_only = 1 WHERE id = 10", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let t = MockTransport::new(vec![ms207(CTAG_1)]);
        assert!(!sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap());
        let calendar = calendar_10(&db).await;
        assert!(calendar.read_only && calendar.keeps_events);
    }

    #[tokio::test]
    async fn invalid_sync_token_falls_back_to_query() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();
        db.write(|c| repo::caldav::set_sync_state(c, 10, Some("old"), Some("stale-token"), 1))
            .await
            .unwrap();

        let invalid = DavResponse {
            dav: None,
            status: 409,
            etag: None,
            body: "<d:error xmlns:d=\"DAV:\"><d:valid-sync-token/></d:error>".into(),
        };
        let t = MockTransport::new(vec![
            ms207(CTAG_1),
            invalid,
            ms207(QUERY_ONE),
            ms207(MULTIGET_ONE),
        ]);
        let changed = sync_account(&db, &bus, &t, 1, "me@test.dev").await.unwrap();
        assert!(changed);
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
    }

    #[tokio::test]
    async fn dirty_local_edit_survives_pull() {
        let (db, _dir) = seed_db().await;
        let bus = EventBus::new();

        db.write(|c| {
            let ev = crate::calendar::IcsEvent {
                uid: "a@server".into(),
                summary: Some("Server".into()),
                starts_at_ms: 1_000,
                ends_at_ms: Some(2_000),
                ..Default::default()
            };
            repo::calendar::upsert_remote(c, 1, 10, "/cal/me/work/a.ics", "\"e0\"", "RAW", &ev)?;
            c.execute(
                "UPDATE calendar_events SET summary = 'Mine', dirty = 1 WHERE ical_uid = 'a@server'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

        // push_dirty PUT fails with 500 (row stays dirty); the pull then sees
        // a changed etag for the same href and must not clobber the edit.
        let put_fail = DavResponse {
            dav: None,
            status: 500,
            etag: None,
            body: String::new(),
        };
        let ctag2 = CTAG_1.replace("c1", "c9");
        let t = MockTransport::new(vec![
            put_fail,
            ms207(&ctag2),
            ms207(QUERY_ONE),
            ms207(MULTIGET_ONE),
        ]);
        let _ = sync_account(&db, &bus, &t, 1, "me@test.dev").await;
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert_eq!(events[0].summary.as_deref(), Some("Mine"));
    }

    #[tokio::test]
    async fn a_connection_pulls_only_its_calendars_and_names_a_failing_one() {
        let (db, _dir) = seed_db().await;
        db.write(|c| {
            c.execute(
                "UPDATE calendars SET display_name = 'Work' WHERE id = 10",
                [],
            )?;
            c.execute(
                "INSERT INTO calendars (id, account_id, connection_id, url, display_name, enabled)
                 VALUES (11, 1, 1, 'https://dav.example.com/cal/me/home/', 'Home', 1)",
                [],
            )?;
            // A second server of the same account syncs on its own.
            c.execute(
                "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                 VALUES (2, 1, 'generic', 'https://shared.example.com/')",
                [],
            )?;
            c.execute(
                "INSERT INTO calendars (id, account_id, connection_id, url, enabled)
                 VALUES (20, 1, 2, 'https://shared.example.com/team/', 1)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let bus = EventBus::new();
        let forbidden = DavResponse {
            dav: None,
            status: 403,
            etag: None,
            body: String::new(),
        };
        // Home syncs normally; Work refuses both its ctag probe and the
        // calendar-query that follows.
        let home = |body: &str| body.replace("/cal/me/work/", "/cal/me/home/");
        let t = MockTransport::new(vec![
            ms207(&home(CTAG_1)),
            ms207(&home(QUERY_ONE)),
            ms207(&home(MULTIGET_ONE)),
            forbidden.clone(),
            forbidden.clone(),
        ]);
        let synced = sync_connection(&db, &bus, &t, 1, 1, "me@test.dev", &[], None)
            .await
            .unwrap();
        assert!(synced.changed);
        assert_eq!(
            synced.calendar_error.as_deref(),
            Some("Work: caldav error: calendar-query: HTTP 403")
        );
        let urls: Vec<String> = t
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|(_, url, _)| url.clone())
            .collect();
        assert!(
            urls.iter()
                .all(|url| url.starts_with("https://dav.example.com/"))
        );
        let events = db
            .read(|c| repo::calendar::list_range(c, 0, i64::MAX / 2))
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].calendar_id, Some(11));

        // Without a name, the error still leaves the address out.
        db.write(|c| {
            c.execute("UPDATE calendars SET enabled = 0 WHERE id = 11", [])?;
            c.execute("UPDATE calendars SET display_name = NULL WHERE id = 10", [])?;
            Ok(())
        })
        .await
        .unwrap();
        let t = MockTransport::new(vec![forbidden.clone(), forbidden]);
        let synced = sync_connection(&db, &bus, &t, 1, 1, "me@test.dev", &[], None)
            .await
            .unwrap();
        assert_eq!(
            synced.calendar_error.as_deref(),
            Some("caldav error: calendar-query: HTTP 403")
        );
    }
}
