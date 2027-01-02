//! Canonical baseline for the standalone calendar SQLite database.

use crate::error::{CoreError, Result};
use rusqlite::Connection;

/// How one schema step is applied.
enum Migration {
    /// Runs in a single transaction with foreign keys enforced.
    Plain(&'static str),
    /// Rebuilds a table that other tables reference; see
    /// [`super::migrations::rebuild_tables`].
    TableRebuild(&'static str),
    /// Rewrites stored rows the way the code reads them now, in a single
    /// transaction with foreign keys enforced.
    Rows(fn(&Connection) -> Result<()>),
}

const MIGRATIONS: &[Migration] = &[
    Migration::Plain(
        r#"
CREATE TABLE calendars (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL,
  url TEXT NOT NULL,
  display_name TEXT,
  color TEXT,
  ctag TEXT,
  sync_token TEXT,
  read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  last_synced_at INTEGER,
  UNIQUE(account_id, url)
);
CREATE UNIQUE INDEX idx_calendars_one_default
  ON calendars(account_id) WHERE is_default = 1;

CREATE TABLE calendar_events (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL,
  message_id INTEGER,
  ical_uid TEXT NOT NULL,
  method TEXT,
  summary TEXT,
  location TEXT,
  organizer TEXT,
  starts_at INTEGER NOT NULL,
  ends_at INTEGER,
  all_day INTEGER NOT NULL DEFAULT 0 CHECK (all_day IN (0, 1)),
  status TEXT,
  description TEXT,
  attendees_json TEXT,
  join_url TEXT,
  rsvp_status TEXT,
  is_local INTEGER NOT NULL DEFAULT 0 CHECK (is_local IN (0, 1)),
  sequence INTEGER NOT NULL DEFAULT 0,
  calendar_id INTEGER REFERENCES calendars(id) ON DELETE SET NULL,
  caldav_href TEXT,
  etag TEXT,
  ical_raw TEXT,
  rrule TEXT,
  tzid TEXT,
  dirty INTEGER NOT NULL DEFAULT 0 CHECK (dirty IN (0, 1)),
  deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
  notified_at INTEGER,
  series_master_id TEXT
);
CREATE INDEX idx_calendar_starts ON calendar_events(starts_at);
CREATE UNIQUE INDEX idx_events_caldav
  ON calendar_events(calendar_id, caldav_href)
  WHERE calendar_id IS NOT NULL AND caldav_href IS NOT NULL;
-- A UID identifies one resource inside a provider collection, but the same
-- event may legitimately be copied into multiple calendars. Graph recurrence
-- instances use their unique Graph ids as local UIDs before reaching here.
CREATE UNIQUE INDEX idx_events_calendar_uid
  ON calendar_events(calendar_id, ical_uid) WHERE calendar_id IS NOT NULL;
-- One event row owns the mail-invite link. Provider disconnect may detach
-- several same-UID copies, so calendar_id IS NULL cannot itself be unique.
CREATE UNIQUE INDEX idx_events_mail_uid
  ON calendar_events(account_id, ical_uid) WHERE message_id IS NOT NULL;
CREATE INDEX idx_events_dirty ON calendar_events(dirty, deleted)
  WHERE dirty = 1 OR deleted = 1;
CREATE INDEX idx_events_series_master ON calendar_events(calendar_id, series_master_id);
CREATE INDEX idx_events_message ON calendar_events(message_id);

-- calendar_id is a local foreign key while account_id identifies the owner in
-- the separate mail store. Keep those two pieces of identity consistent.
CREATE TRIGGER calendar_event_account_insert
BEFORE INSERT ON calendar_events
WHEN NEW.calendar_id IS NOT NULL AND NOT EXISTS (
  SELECT 1 FROM calendars
  WHERE id = NEW.calendar_id AND account_id = NEW.account_id
)
BEGIN
  SELECT RAISE(ABORT, 'calendar event account mismatch');
END;
CREATE TRIGGER calendar_event_account_update
BEFORE UPDATE OF calendar_id, account_id ON calendar_events
WHEN NEW.calendar_id IS NOT NULL AND NOT EXISTS (
  SELECT 1 FROM calendars
  WHERE id = NEW.calendar_id AND account_id = NEW.account_id
)
BEGIN
  SELECT RAISE(ABORT, 'calendar event account mismatch');
END;
CREATE TRIGGER calendar_owner_immutable
BEFORE UPDATE OF account_id ON calendars
WHEN NEW.account_id != OLD.account_id AND EXISTS (
  SELECT 1 FROM calendar_events WHERE calendar_id = OLD.id
)
BEGIN
  SELECT RAISE(ABORT, 'calendar owner has events');
END;

CREATE TABLE caldav_config (
  account_id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('google','generic','microsoft')),
  base_url TEXT NOT NULL,
  username TEXT,
  principal_url TEXT,
  home_set_url TEXT,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  last_error TEXT
);

CREATE TABLE pending_actions (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  message_id INTEGER,
  thread_id INTEGER,
  payload TEXT NOT NULL DEFAULT '{}',
  state TEXT NOT NULL DEFAULT 'pending'
    CHECK (state IN ('pending','inflight','done','failed','cancelled')),
  attempts INTEGER NOT NULL DEFAULT 0,
  not_before INTEGER,
  created_at INTEGER NOT NULL,
  finished_at INTEGER,
  last_error TEXT
);
CREATE INDEX idx_calendar_actions_due
  ON pending_actions(account_id, state, not_before, created_at);
"#,
    ),
    Migration::TableRebuild(include_str!("migrations/calendar_002_connections.sql")),
    Migration::Plain(include_str!(
        "migrations/calendar_003_invitation_dtstamp.sql"
    )),
    Migration::Plain(include_str!("migrations/calendar_004_scheduling.sql")),
    Migration::Plain(include_str!("migrations/calendar_005_series_uid.sql")),
    Migration::Plain(include_str!(
        "migrations/calendar_006_message_calendars.sql"
    )),
    Migration::Plain(include_str!("migrations/calendar_007_event_url.sql")),
    Migration::Rows(super::repo::calendar::reread_links),
    Migration::Plain(include_str!("migrations/calendar_008_event_reminders.sql")),
    Migration::Plain(include_str!("migrations/calendar_009_chosen_reminders.sql")),
    Migration::Plain(include_str!(
        "migrations/calendar_010_outlook_event_data.sql"
    )),
    Migration::Plain(include_str!("migrations/calendar_011_handed_reminders.sql")),
    Migration::Plain(include_str!("migrations/calendar_012_shared_calendars.sql")),
    Migration::Plain(include_str!("migrations/calendar_013_server_copies.sql")),
    Migration::Plain(include_str!("migrations/calendar_014_editor_metadata.sql")),
    Migration::Plain(include_str!("migrations/calendar_015_reads_by_index.sql")),
    Migration::TableRebuild(include_str!("migrations/calendar_016_jmap_calendars.sql")),
    Migration::Plain(include_str!("migrations/calendar_017_event_uid_lookup.sql")),
    Migration::Rows(super::repo::calendar::reread_descriptions),
    Migration::Plain(include_str!(
        "migrations/calendar_018_server_scheduling.sql"
    )),
    Migration::Plain(include_str!(
        "migrations/calendar_019_jmap_calendar_switch.sql"
    )),
    Migration::Rows(super::repo::calendar::reread_plain_descriptions),
    Migration::TableRebuild(include_str!(
        "migrations/calendar_020_exchange_calendars.sql"
    )),
    Migration::Rows(super::repo::calendar::reread_escaped_line_ends),
    Migration::Plain(include_str!("migrations/calendar_021_view_filter.sql")),
    Migration::Plain(include_str!("migrations/calendar_022_calendar_colors.sql")),
    Migration::TableRebuild(include_str!("migrations/calendar_023_subscriptions.sql")),
    Migration::TableRebuild(include_str!("migrations/calendar_024_owners.sql")),
    Migration::Plain(include_str!(
        "migrations/calendar_025_outlook_event_times.sql"
    )),
    Migration::Plain(include_str!("migrations/calendar_026_jmap_gave_way_to.sql")),
    Migration::Plain(include_str!("migrations/calendar_027_kept_events.sql")),
    Migration::Rows(super::repo::calendar::reread_windows_times),
    Migration::Plain(include_str!(
        "migrations/calendar_029_outlook_event_zones.sql"
    )),
];
pub const LATEST_VERSION: i64 = MIGRATIONS.len() as i64;

pub fn run(conn: &mut Connection) -> Result<()> {
    upgrade_to(conn, LATEST_VERSION)
}

fn upgrade_to(conn: &mut Connection, latest: i64) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > LATEST_VERSION {
        return Err(CoreError::Other(format!(
            "calendar database schema {version} requires a newer application; open this profile with a compatible version. Existing data has not been changed."
        )));
    }

    for (index, migration) in MIGRATIONS
        .iter()
        .enumerate()
        .take(latest as usize)
        .skip(version as usize)
    {
        let target = (index + 1) as i64;
        match migration {
            Migration::Plain(sql) => {
                let tx = conn.transaction()?;
                tx.execute_batch(sql)?;
                tx.pragma_update(None, "user_version", target)?;
                tx.commit()?;
            }
            Migration::TableRebuild(sql) => {
                super::migrations::rebuild_tables(conn, "calendar", target, |tx| {
                    Ok(tx.execute_batch(sql)?)
                })?;
            }
            Migration::Rows(rewrite) => {
                let tx = conn.transaction()?;
                rewrite(&tx)?;
                tx.pragma_update(None, "user_version", target)?;
                tx.commit()?;
            }
        }
        tracing::info!(version = target, "applied calendar db migration");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn fresh() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        run(&mut conn).unwrap();
        conn
    }

    /// A profile left at `version` by an older build.
    fn staged(version: i64) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        upgrade_to(&mut conn, version).unwrap();
        conn
    }

    fn foreign_key_violations(conn: &Connection) -> bool {
        conn.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_some()
    }

    #[test]
    fn editor_refresh_preserves_events_and_pending_changes() {
        let mut conn = staged(14);
        conn.execute_batch(
            "INSERT INTO calendar_connections (id,account_id,kind,base_url)
             VALUES (1,7,'microsoft','https://graph.test/'), (2,7,'generic','https://dav.test/');
             INSERT INTO calendars (id,account_id,connection_id,url,sync_token)
             VALUES (1,7,1,'graph','old-delta'), (2,7,2,'dav','keep-token');
             INSERT INTO calendar_events
               (id,account_id,calendar_id,ical_uid,starts_at,ical_raw,dirty,edited_fields)
             VALUES (1,7,1,'pending',1000,'local-rich-copy',1,63);
             INSERT INTO pending_actions (account_id,kind,payload,created_at)
             VALUES (7,'cal_put','{\"eventId\":1}',1000);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let tokens: Vec<Option<String>> = conn
            .prepare("SELECT sync_token FROM calendars ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(tokens, vec![None, Some("keep-token".into())]);
        let event: (String, i64, i64) = conn
            .query_row(
                "SELECT ical_raw, dirty, edited_fields FROM calendar_events WHERE id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(event, ("local-rich-copy".into(), 1, 63));
        let state: String = conn
            .query_row("SELECT state FROM pending_actions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(state, "pending");
        assert!(!foreign_key_violations(&conn));
    }

    #[test]
    fn a_calendar_keeps_its_events_when_its_reads_get_their_indexes() {
        let mut conn = staged(15);
        // A series, an occurrence of it that the server lists by itself,
        // another that was removed here, and an invitation from a mail.
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'microsoft', 'https://graph.test/');
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (1, 7, 1, 'graph');
             INSERT INTO calendar_events
               (id, account_id, calendar_id, message_id, ical_uid, caldav_href,
                starts_at, ends_at, rrule, series_master_id, deleted)
             VALUES (1, 7, 1, NULL, 'series', 'series-href', 1000, 2000, 'FREQ=DAILY', NULL, 0),
                    (2, 7, 1, NULL, 'listed', 'listed-href', 3000, NULL, NULL, 'series-href', 0),
                    (3, 7, 1, NULL, 'removed', 'removed-href', 5000, 6000, NULL, 'series-href', 1),
                    (4, 7, NULL, 40, 'invited', NULL, 7000, 8000, NULL, NULL, 0);
             INSERT INTO message_calendars (message_id, account_id, calendar)
             VALUES (40, 7, 'BEGIN:VCALENDAR');",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let indexes: BTreeSet<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index'
                   AND tbl_name IN ('calendar_events', 'message_calendars')",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for index in [
            "idx_events_account",
            "idx_message_calendars_account",
            "idx_events_span",
            "idx_events_repeating",
            "idx_events_series_occurrences",
        ] {
            assert!(indexes.contains(index), "{index} is not in {indexes:?}");
        }
        // The index of the starts alone would be chosen over the one that
        // holds both ends.
        assert!(!indexes.contains("idx_calendar_starts"), "{indexes:?}");

        let events: Vec<(i64, i64, Option<i64>)> = conn
            .prepare("SELECT id, starts_at, ends_at FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            events,
            [
                (1, 1000, Some(2000)),
                (2, 3000, None),
                (3, 5000, Some(6000)),
                (4, 7000, Some(8000)),
            ]
        );
        // Every index holds an entry for each of the rows that it covers.
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        assert!(!foreign_key_violations(&conn));
    }

    #[test]
    fn events_keep_their_rows_when_their_uids_get_an_index() {
        let mut conn = staged(17);
        // The same event in two calendars, its invitation from a mail, and
        // a copy left behind by a calendar removed.
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'generic', 'https://dav.test/');
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (1, 7, 1, 'a'), (2, 7, 1, 'b');
             INSERT INTO calendar_events (id, account_id, calendar_id, message_id, ical_uid, starts_at)
             VALUES (1, 7, 1, NULL, 'shared', 1000),
                    (2, 7, 2, NULL, 'shared', 1000),
                    (3, 7, NULL, 40, 'shared', 1000),
                    (4, 7, NULL, NULL, 'shared', 1000);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let index: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'idx_events_account_uid'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(index.contains("(account_id, ical_uid)"), "{index}");
        let found: Vec<i64> = conn
            .prepare(
                "SELECT id FROM calendar_events INDEXED BY idx_events_account_uid
                 WHERE account_id = 7 AND ical_uid = 'shared' ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(found, [1, 2, 3, 4]);
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
    }

    #[test]
    fn fresh_schema_has_the_canonical_calendar_contract() {
        let conn = fresh();

        let tables: BTreeSet<String> = conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected = [
            "calendar_connections",
            "calendar_events",
            "calendar_handed_reminders",
            "calendar_reminders",
            "calendar_secret_moves",
            "calendar_subscriptions",
            "calendars",
            "calendars_out_of_view",
            "jmap_calendar_events",
            "jmap_calendar_offers",
            "jmap_calendars",
            "message_calendars",
            "pending_actions",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(tables, expected);
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            LATEST_VERSION
        );
        assert!(!foreign_key_violations(&conn));
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
    }

    #[test]
    fn identity_constraints_preserve_distinct_calendar_copies() {
        let conn = fresh();
        conn.execute(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'generic', 'https://cal.test/'),
                    (2, 7, 'generic', 'https://shared.cal.test/')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO calendars (id, account_id, connection_id, url, display_name)
             VALUES (1, 7, 1, 'https://cal.test/a/', 'A'),
                    (2, 7, 2, 'https://shared.cal.test/b/', 'B')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO calendar_events
                (account_id, calendar_id, caldav_href, ical_uid, starts_at)
             VALUES (7, 1, '/a/event.ics', 'shared@test', 1000),
                    (7, 2, '/b/event.ics', 'shared@test', 1000)",
            [],
        )
        .unwrap();

        assert!(
            conn.execute(
                "INSERT INTO calendar_events
                    (account_id, calendar_id, caldav_href, ical_uid, starts_at)
                 VALUES (7, 1, '/a/duplicate.ics', 'shared@test', 1000)",
                [],
            )
            .is_err()
        );
        assert!(
            conn.execute(
                "INSERT INTO calendar_events
                    (account_id, calendar_id, caldav_href, ical_uid, starts_at)
                 VALUES (8, 1, '/a/wrong-account.ics', 'wrong@test', 1000)",
                [],
            )
            .is_err()
        );

        conn.execute(
            "UPDATE calendar_events SET message_id = 10
             WHERE calendar_id = 1 AND ical_uid = 'shared@test'",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "UPDATE calendar_events SET message_id = 11
                 WHERE calendar_id = 2 AND ical_uid = 'shared@test'",
                [],
            )
            .is_err()
        );

        // Disconnecting a provider detaches every copy. This must remain
        // valid even though the detached rows share an iCalendar UID.
        conn.execute(
            "UPDATE calendar_events
             SET calendar_id = NULL, caldav_href = NULL, etag = NULL",
            [],
        )
        .unwrap();
        let copies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM calendar_events WHERE ical_uid = 'shared@test'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(copies, 2);
    }

    #[test]
    fn collections_belong_to_their_connections_account() {
        let conn = fresh();
        conn.execute(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'google', 'https://google.test/'),
                    (2, 8, 'generic', 'https://dav.test/')",
            [],
        )
        .unwrap();
        // A provider calendar exists once per account.
        assert!(
            conn.execute(
                "INSERT INTO calendar_connections (account_id, kind, base_url)
                 VALUES (7, 'google', 'https://google.test/')",
                [],
            )
            .is_err()
        );
        conn.execute(
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (8, 'generic', 'https://other.dav.test/')",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO calendars (account_id, connection_id, url)
                 VALUES (7, 2, 'https://dav.test/cal/')",
                [],
            )
            .is_err()
        );
        conn.execute(
            "INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (5, 8, 2, 'https://dav.test/cal/')",
            [],
        )
        .unwrap();
        assert!(
            conn.execute("UPDATE calendars SET connection_id = 1 WHERE id = 5", [])
                .is_err()
        );
        assert!(
            conn.execute(
                "UPDATE calendar_connections SET account_id = 9 WHERE id = 2",
                [],
            )
            .is_err()
        );
        // Removing a connection must forget its collections first.
        assert!(
            conn.execute("DELETE FROM calendar_connections WHERE id = 2", [])
                .is_err()
        );
        conn.execute("DELETE FROM calendars WHERE id = 5", [])
            .unwrap();
        conn.execute("DELETE FROM calendar_connections WHERE id = 2", [])
            .unwrap();
    }

    #[test]
    fn stored_events_learn_their_web_page_and_meeting_link() {
        let mut conn = staged(6);
        conn.execute(
            "INSERT INTO calendar_events (account_id, ical_uid, starts_at, join_url, ical_raw)
             VALUES (1, 'page@test', 1000, 'https://example.com/launch', ?1)",
            ["BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:page@test\r\n\
              DTSTART:19700101T000001Z\r\nURL:https://example.com/launch\r\n\
              LOCATION:https://telemost.yandex.ru/j/1\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"],
        )
        .unwrap();

        run(&mut conn).unwrap();

        let links: (Option<String>, Option<String>) = conn
            .query_row("SELECT url, join_url FROM calendar_events", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(
            links,
            (
                Some("https://example.com/launch".into()),
                Some("https://telemost.yandex.ru/j/1".into())
            )
        );
    }

    /// The copy of an event a server has, with line ends it escaped wrongly,
    /// one of them folded in the middle.
    const ESCAPED_LINE_ENDS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
        UID:teams@test\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261102T100000Z\r\n\
        DTEND:20261102T110000Z\r\nSUMMARY:Planning\\r\\n\r\n\
        LOCATION:Room 2\\r\\nSecond floor\r\n\
        DESCRIPTION:Join: https://teams.microsoft.com/meet/123456789?p=AbCdEf\\r\r\n \\n\\r\\nPasscode: Xy12Zw\\r\\n\r\n\
        X-ALT-DESC;FMTTYPE=text/html:<p>Join the <b>meeting</b></p>\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn stored_events_lose_the_stray_r_and_keep_edits() {
        use super::super::repo::calendar;
        type Texts = [Option<String>; 4];
        let own = |texts: [&str; 4]| texts.map(|text| Some(text.to_owned()));
        let link = "https://teams.microsoft.com/meet/123456789?p=AbCdEf";
        let was = own([
            "Planningr\n",
            &format!("Join: {link}r\nr\nPasscode: Xy12Zwr\n"),
            "Room 2r\nSecond floor",
            &format!("{link}r"),
        ]);
        let now = own([
            "Planning\n",
            &format!("Join: {link}\n\nPasscode: Xy12Zw\n"),
            "Room 2\nSecond floor",
            link,
        ]);
        // Edited here and not sent yet: the title, then the description.
        let mut renamed = was.clone();
        renamed[0] = Some("Renamed here".into());
        let mut renamed_after = now.clone();
        renamed_after[0] = renamed[0].clone();
        let mut described = was.clone();
        described[1] = Some("My own wordsr\nhere".into());
        let mut described_after = now.clone();
        described_after[1] = described[1].clone();

        let mut conn = staged(23);
        let insert = |conn: &Connection, uid: &str, texts: &Texts, dirty: bool, raw: &str| {
            conn.execute(
                "INSERT INTO calendar_events
                   (account_id, ical_uid, starts_at, ends_at, summary, description, location,
                    join_url, dirty, ical_raw)
                 VALUES (1, ?1, 1793613600000, 1793617200000, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![uid, texts[0], texts[1], texts[2], texts[3], dirty, raw],
            )
            .unwrap();
            conn.last_insert_rowid()
        };
        let copy = ESCAPED_LINE_ENDS;
        let of = |uid: &str| copy.replace("teams@test", uid);
        let read: Vec<i64> = (0..250)
            .map(|n| format!("{n}@test"))
            .map(|uid| insert(&conn, &uid, &was, false, &of(&uid)))
            .collect();
        let renamed = insert(&conn, "teams@test", &renamed, true, copy);
        let described = insert(
            &conn,
            "described@test",
            &described,
            true,
            &of("described@test"),
        );
        // Text that ends its lines in "r" itself.
        let plain = own(["Tea", "For\nfour", "Bar\n", link]);
        let plain_copy = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:tea@test\r\n\
            DTSTART:20261102T100000Z\r\nSUMMARY:Tea\r\nDESCRIPTION:For\\nfour\r\n\
            LOCATION:Bar\\n\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let plain_id = insert(&conn, "tea@test", &plain, false, plain_copy);

        // Without the step, moving the event writes the stray letters into
        // the server's description and drops its formatted copy.
        let moved = |conn: &Connection, id: i64| {
            conn.execute(
                "UPDATE calendar_events SET starts_at = starts_at + 3600000,
                   ends_at = ends_at + 3600000, ical_uid = 'teams@test', dirty = 1
                 WHERE id = ?1",
                [id],
            )
            .unwrap();
            let row = calendar::sync_row_for(conn, id).unwrap().unwrap();
            crate::caldav::push::build_put_body(&row, None)
        };
        assert!(!moved(&conn, renamed).contains("X-ALT-DESC"));

        run(&mut conn).unwrap();

        let stored = |id: i64| -> Texts {
            conn.query_row(
                "SELECT summary, description, location, join_url FROM calendar_events WHERE id = ?1",
                [id],
                |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?]),
            )
            .unwrap()
        };
        for id in &read {
            assert_eq!(stored(*id), now);
        }
        assert_eq!(stored(renamed), renamed_after);
        assert_eq!(stored(described), described_after);
        assert_eq!(stored(plain_id), plain);

        let body = moved(&conn, renamed).replace("\r\n ", "");
        let sent = copy.replace("\r\n ", "");
        for name in ["DESCRIPTION:", "LOCATION:", "X-ALT-DESC;"] {
            let line = sent.lines().find(|line| line.starts_with(name)).unwrap();
            assert!(
                body.lines().any(|written| written == line),
                "{name} in {body}"
            );
        }
        assert!(body.contains("SUMMARY:Renamed here"), "{body}");
        assert!(body.contains("DTSTART:20261102T120000Z"), "{body}");
    }

    #[test]
    fn events_stored_by_beta_1_lose_the_stray_r() {
        let link = "https://teams.microsoft.com/meet/123456789?p=AbCdEf";
        let google = "-//Google Inc//Google Calendar 70.9054//EN";
        let other = "-//Example Corp//Calendar//EN";
        // (who wrote the copy, its description, as beta 1 read it, as it is)
        let events = [
            (
                other,
                format!("Join <{link}>\\r\\n\\r\\nPasscode: Xy12Zw\\r\\n"),
                format!("Join <{link}>r\nr\nPasscode: Xy12Zwr\n"),
                format!("Join <{link}>\n\nPasscode: Xy12Zw\n"),
            ),
            // Text that looks like HTML, and HTML.
            (
                other,
                format!("The <b>literal</b> tag\\r\\n{link}\\r\\nBye"),
                format!("The <b>literal</b> tagr\n{link}r\nBye"),
                format!("The <b>literal</b> tag\n{link}\nBye"),
            ),
            (
                google,
                format!("The <b>bold</b> word\\r\\n{link}\\r\\nBye"),
                format!("The <b>bold</b> wordr\n{link}r\nBye"),
                format!("The bold word\n{link}\nBye"),
            ),
            // Lines that end in "r" themselves, with and without the fault.
            (
                other,
                format!("Four\\r\\nor her\\nfor beer\\r\\n{link}"),
                format!("Fourr\nor her\nfor beerr\n{link}"),
                format!("Four\nor her\nfor beer\n{link}"),
            ),
            (
                other,
                format!("Four\\nor her\\nfor beer\\n{link}"),
                format!("Four\nor her\nfor beer\n{link}"),
                format!("Four\nor her\nfor beer\n{link}"),
            ),
        ];
        let mut conn = staged(6);
        for (writer, written, was, _) in &events {
            let link_was = if was.contains(&format!("{link}r")) {
                format!("{link}r")
            } else {
                link.to_owned()
            };
            conn.execute(
                "INSERT INTO calendar_events
                   (account_id, ical_uid, starts_at, description, join_url, ical_raw)
                 VALUES (1, 'a@test', 1793613600000, ?1, ?2, ?3)",
                rusqlite::params![
                    was,
                    link_was,
                    format!(
                        "BEGIN:VCALENDAR\r\nPRODID:{writer}\r\nBEGIN:VEVENT\r\nUID:a@test\r\n\
                         DTSTART:20261102T100000Z\r\nDESCRIPTION:{written}\r\n\
                         END:VEVENT\r\nEND:VCALENDAR\r\n"
                    )
                ],
            )
            .unwrap();
        }

        run(&mut conn).unwrap();

        let stored: Vec<(String, String)> = conn
            .prepare("SELECT description, join_url FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected: Vec<(String, String)> = events
            .into_iter()
            .map(|(_, _, _, now)| (now, link.to_owned()))
            .collect();
        assert_eq!(stored, expected);
    }

    /// The description, location and meeting link of the event `uid`.
    fn texts_of(conn: &Connection, uid: &str) -> [Option<String>; 3] {
        conn.query_row(
            "SELECT description, location, join_url FROM calendar_events WHERE ical_uid = ?1",
            [uid],
            |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]),
        )
        .unwrap()
    }

    #[test]
    fn stored_events_are_read_again_once() {
        let mut conn = staged(23);
        conn.execute(
            "INSERT INTO calendar_events (account_id, ical_uid, starts_at, location, ical_raw)
             VALUES (1, 'teams@test', 1793613600000, ?1, ?2)",
            ["Room 2r\nSecond floor", ESCAPED_LINE_ENDS],
        )
        .unwrap();
        run(&mut conn).unwrap();
        let location = |conn: &Connection| texts_of(conn, "teams@test")[1].clone().unwrap();
        assert_eq!(location(&conn), "Room 2\nSecond floor");
        // The next start leaves the stored text alone.
        conn.execute(
            "UPDATE calendar_events SET location = ?1",
            ["Room 2r\nSecond floor"],
        )
        .unwrap();
        run(&mut conn).unwrap();
        assert_eq!(location(&conn), "Room 2r\nSecond floor");
    }

    #[test]
    fn every_event_of_a_file_loses_the_stray_r() {
        let mut conn = staged(23);
        let event = |uid: &str, day: u32, more: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:202611{day:02}T100000Z\r\n{more}\r\nEND:VEVENT\r\n"
            )
        };
        let file = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}{}{}{}{}END:VCALENDAR\r\n",
            event("a", 2, "DESCRIPTION:First\\r\\none"),
            event("b", 3, "DESCRIPTION:Second\\r\\ntwo"),
            // A whole event after a changed occurrence of it.
            event(
                "c",
                5,
                "RECURRENCE-ID:20261104T100000Z\r\nDESCRIPTION:Moved\\r\\nday"
            ),
            event("c", 4, "RRULE:FREQ=WEEKLY\r\nDESCRIPTION:Every\\r\\nweek"),
            // An occurrence without its series, the second one kept.
            event(
                "d",
                7,
                "RECURRENCE-ID:20261107T100000Z\r\nDESCRIPTION:Other\\r\\nday"
            ),
        )
        .replace(
            "END:VCALENDAR",
            &format!(
                "{}END:VCALENDAR",
                event(
                    "d",
                    6,
                    "RECURRENCE-ID:20261106T100000Z\r\nDESCRIPTION:This\\r\\nday"
                )
            ),
        );
        let day = 86_400_000;
        let second = 1_793_613_600_000_i64;
        for (uid, starts_at, was) in [
            ("a", second, "Firstr\none"),
            ("b", second + day, "Secondr\ntwo"),
            ("c", second + 2 * day, "Everyr\nweek"),
            // Moved here since.
            ("d", second + 9 * day, "Thisr\nday"),
        ] {
            conn.execute(
                "INSERT INTO calendar_events
                   (account_id, ical_uid, starts_at, description, ical_raw)
                 VALUES (1, ?1, ?2, ?3, ?4)",
                rusqlite::params![uid, starts_at, was, file],
            )
            .unwrap();
        }
        run(&mut conn).unwrap();
        for (uid, now) in [
            ("a", "First\none"),
            ("b", "Second\ntwo"),
            ("c", "Every\nweek"),
            ("d", "This\nday"),
        ] {
            assert_eq!(texts_of(&conn, uid)[0].as_deref(), Some(now), "{uid}");
        }
    }

    #[test]
    fn a_place_with_a_folded_line_end_loses_the_stray_r() {
        let mut conn = staged(23);
        for (uid, name) in [("place", "LOCATION"), ("title", "SUMMARY")] {
            conn.execute(
                &format!(
                    "INSERT INTO calendar_events (account_id, ical_uid, starts_at, {name}, ical_raw)
                     VALUES (1, ?1, 1793613600000, ?2, ?3)"
                ),
                [
                    uid,
                    "Room 2r\nSecond floor",
                    &format!(
                        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
                         DTSTART:20261102T100000Z\r\n{name}:Room 2\\r\r\n \\nSecond floor\r\n\
                         END:VEVENT\r\nEND:VCALENDAR\r\n"
                    ),
                ],
            )
            .unwrap();
        }
        run(&mut conn).unwrap();
        let texts: Vec<String> = conn
            .prepare("SELECT COALESCE(location, summary) FROM calendar_events")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(texts, ["Room 2\nSecond floor", "Room 2\nSecond floor"]);
    }

    /// A calendar of the event `uid` with the property lines `lines`.
    fn calendar_of(uid: &str, lines: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:20261102T100000Z\r\n\
             {lines}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn an_invitations_text_over_a_servers_copy_loses_the_stray_r() {
        let link = "https://teams.microsoft.com/meet/123456789?p=AbCdEf";
        let was = format!("Bring fourr\nor her\nJoin: {link}r\nBye");
        let now = format!("Bring four\nor her\nJoin: {link}\nBye");
        let mail = format!("DESCRIPTION:Bring four\\r\\nor her\\nJoin: {link}\\r\\nBye");
        let clean = "DESCRIPTION:The server says\\nsomething else";
        let mut conn = staged(23);
        // (its copy, whether its message is still here, its text after)
        let rows = [
            ("a", Some(clean), true, &now),
            ("no-copy", None, true, &now),
            ("no-message", Some(clean), false, &was),
        ];
        for (n, (uid, copy, mailed, _)) in (1_i64..).zip(&rows) {
            conn.execute(
                "INSERT INTO calendar_events
                   (account_id, message_id, ical_uid, starts_at, description, join_url, ical_raw)
                 VALUES (1, ?1, ?2, 1793613600000, ?3, ?4, ?5)",
                rusqlite::params![
                    n,
                    uid,
                    was,
                    format!("{link}r"),
                    copy.map(|copy| calendar_of(uid, copy))
                ],
            )
            .unwrap();
            if *mailed {
                conn.execute(
                    "INSERT INTO message_calendars (message_id, account_id, calendar)
                     VALUES (?1, 1, ?2)",
                    rusqlite::params![n, calendar_of(uid, &mail)],
                )
                .unwrap();
            }
        }
        run(&mut conn).unwrap();
        for (uid, _, mailed, text) in rows {
            let link = if mailed {
                link.to_owned()
            } else {
                format!("{link}r")
            };
            assert_eq!(
                texts_of(&conn, uid),
                [Some(text.clone()), None, Some(link)],
                "{uid}"
            );
        }
    }

    #[test]
    fn right_text_that_ends_its_lines_in_r_stays() {
        let link = "https://teams.microsoft.com/meet/123456789?p=AbCdEf";
        let mut conn = staged(23);
        let insert =
            |conn: &Connection, uid: &str, description: &str, join_url: &str, raw: &str| {
                conn.execute(
                    "INSERT INTO calendar_events
                   (account_id, message_id, ical_uid, starts_at, description, join_url, dirty,
                    edited_fields, ical_raw)
                 VALUES (1, 7, ?1, 1793613600000, ?2, ?3, 1, ?4, ?5)",
                    rusqlite::params![
                        uid,
                        description,
                        join_url,
                        (super::super::repo::calendar::EditedFields::DESCRIPTION
                            | super::super::repo::calendar::EditedFields::JOIN_URL)
                            .bits(),
                        raw
                    ],
                )
                .unwrap();
            };
        // Both corrected here and not sent yet, over a copy and a message
        // with right line ends.
        let clean = calendar_of(
            "edited",
            &format!("DESCRIPTION:Bring you\\nlaptop\r\nCONFERENCE;VALUE=URI:{link}"),
        );
        insert(
            &conn,
            "edited",
            "Bring your\nlaptop",
            &format!("{link}r"),
            &clean,
        );
        conn.execute(
            "INSERT INTO message_calendars (message_id, account_id, calendar) VALUES (7, 1, ?1)",
            [&clean],
        )
        .unwrap();
        // An occurrence on its own, beside another that lacks the letter
        // and, in the second file, has the wrong line end.
        for (uid, line_end) in [("clean", "\\n"), ("wrong", "\\r\\n")] {
            let file = format!(
                "BEGIN:VCALENDAR\r\n\
                 BEGIN:VEVENT\r\nUID:{uid}\r\nRECURRENCE-ID:20261101T100000Z\r\n\
                 DTSTART:20261101T100000Z\r\nDESCRIPTION:Bring you{line_end}laptop\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:{uid}\r\nRECURRENCE-ID:20261102T100000Z\r\n\
                 DTSTART:20261102T100000Z\r\nDESCRIPTION:Bring your\\nlaptop\r\nEND:VEVENT\r\n\
                 END:VCALENDAR\r\n"
            );
            insert(&conn, uid, "Bring your\nlaptop", link, &file);
        }
        run(&mut conn).unwrap();
        for (uid, join_url) in [
            ("edited", format!("{link}r")),
            ("clean", link.to_owned()),
            ("wrong", link.to_owned()),
        ] {
            assert_eq!(
                texts_of(&conn, uid),
                [Some("Bring your\nlaptop".to_owned()), None, Some(join_url)],
                "{uid}"
            );
        }
    }

    #[test]
    fn outlook_calendars_sync_again_to_learn_their_reminders() {
        let mut conn = staged(8);
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'microsoft', 'https://graph.test/'),
                    (2, 7, 'generic', 'https://dav.test/');
             INSERT INTO calendars (id, account_id, connection_id, url, sync_token)
             VALUES (1, 7, 1, 'graph-calendar', 'https://graph.test/delta?token=1'),
                    (2, 7, 2, 'https://dav.test/cal/', 'dav-token');
             INSERT INTO calendar_events (account_id, calendar_id, ical_uid, starts_at, notified_at)
             VALUES (7, 1, 'graph-1', 1000, 900);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let tokens: Vec<Option<String>> = conn
            .prepare("SELECT sync_token FROM calendars ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(tokens, [None, Some("dav-token".to_owned())]);
        let reminder: Option<i64> = conn
            .query_row(
                "SELECT reminder_minutes FROM calendar_events WHERE ical_uid = 'graph-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reminder, None);
        assert!(
            conn.prepare("SELECT notified_at FROM calendar_events")
                .is_err()
        );
        assert!(!foreign_key_violations(&conn));
    }

    #[test]
    fn outlook_events_come_down_again_and_waiting_edits_send_every_field() {
        let mut conn = staged(10);
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'microsoft', 'https://graph.test/'),
                    (2, 7, 'generic', 'https://dav.test/');
             INSERT INTO calendars (id, account_id, connection_id, url, sync_token)
             VALUES (1, 7, 1, 'graph-calendar', 'https://graph.test/delta?token=1'),
                    (2, 7, 2, 'https://dav.test/cal/', 'dav-token');
             INSERT INTO calendar_events (id, account_id, ical_uid, starts_at, dirty, deleted)
             VALUES (1, 7, 'edited', 1000, 1, 0),
                    (2, 7, 'synced', 1000, 0, 0),
                    (3, 7, 'removed', 1000, 1, 1);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let tokens: Vec<Option<String>> = conn
            .prepare("SELECT sync_token FROM calendars ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(tokens, [None, Some("dav-token".to_owned())]);

        let edited: Vec<i64> = conn
            .prepare("SELECT edited_fields FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // This historical migration marks the six fields its editor knew.
        // Newly supported metadata must not be sent as an explicit empty edit.
        assert_eq!(edited, [(1 << 6) - 1, 0, 0]);
    }

    #[test]
    fn single_server_profiles_become_connections() {
        let mut conn = staged(1);
        conn.execute_batch(
            "INSERT INTO caldav_config (account_id, kind, base_url, username, home_set_url, enabled, last_error)
             VALUES (1, 'generic', 'https://dav.test/', 'me', 'https://dav.test/cal/', 0, 'offline'),
                    (2, 'google', 'https://google.test/me/events', NULL, NULL, 1, NULL);
             INSERT INTO calendars (id, account_id, url, display_name, ctag, sync_token, is_default)
             VALUES (10, 1, 'https://dav.test/cal/work/', 'Work', 'c1', 't1', 1),
                    (11, 2, 'https://google.test/me/events', 'Me', NULL, NULL, 1),
                    (12, 3, 'https://gone.test/cal/', 'Gone', NULL, NULL, 0);
             INSERT INTO calendar_events
                (id, account_id, ical_uid, starts_at, calendar_id, caldav_href, etag, dirty)
             VALUES (100, 1, 'kept@test', 1000, 10, '/cal/work/kept.ics', 'e1', 0),
                    (101, 3, 'orphan@test', 1000, 12, '/cal/orphan.ics', 'e2', 1);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let connections: Vec<(i64, i64, String, String, bool, Option<String>)> = conn
            .prepare(
                "SELECT id, account_id, kind, username, enabled, last_error
                 FROM calendar_connections ORDER BY account_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, i64>(4)? != 0,
                    row.get(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            connections,
            vec![
                (
                    1,
                    1,
                    "generic".into(),
                    "me".into(),
                    false,
                    Some("offline".into())
                ),
                (2, 2, "google".into(), String::new(), true, None),
            ]
        );
        // Only the generic server's password still lives under its account.
        let moves: Vec<i64> = conn
            .prepare("SELECT connection_id FROM calendar_secret_moves")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(moves, vec![1]);

        // (id, connection, ctag, sync token, default)
        type CalendarState = (i64, i64, Option<String>, Option<String>, bool);
        let calendars: Vec<CalendarState> = conn
            .prepare(
                "SELECT id, connection_id, ctag, sync_token, is_default
                 FROM calendars ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, i64>(4)? != 0,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            calendars,
            vec![
                (10, 1, Some("c1".into()), Some("t1".into()), true),
                (11, 2, None, None, true),
            ]
        );

        let events: Vec<(i64, Option<i64>, Option<String>, bool)> = conn
            .prepare("SELECT id, calendar_id, caldav_href, dirty FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, i64>(3)? != 0,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            events,
            vec![
                (100, Some(10), Some("/cal/work/kept.ics".into()), false),
                (101, None, None, false),
            ]
        );
        assert!(!foreign_key_violations(&conn));
        assert!(
            conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))
                .unwrap()
        );
        // The recreated event triggers still guard collection ownership.
        assert!(
            conn.execute(
                "INSERT INTO calendar_events (account_id, ical_uid, starts_at, calendar_id)
                 VALUES (2, 'moved@test', 1000, 10)",
                [],
            )
            .is_err()
        );
    }

    #[test]
    fn connections_take_jmap_servers_and_keep_what_they_had() {
        let mut conn = staged(16);
        let schema = |conn: &Connection| -> BTreeSet<(String, String)> {
            conn.prepare(
                "SELECT type, name FROM sqlite_master
                 WHERE type IN ('index', 'trigger') AND name NOT LIKE 'sqlite_%'",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };
        let mut expected_schema = schema(&conn);
        conn.execute_batch(
            "INSERT INTO calendar_connections
               (id, account_id, kind, base_url, username, principal_url, home_set_url,
                enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at)
             VALUES (1, 7, 'generic', 'https://dav.test/', 'me', 'https://dav.test/p/',
                     'https://dav.test/h/', 0, 'offline', 1, '[\"me@test\"]', 500),
                    (2, 7, 'microsoft', 'https://graph.test/', '', NULL, NULL, 1, NULL,
                     NULL, NULL, NULL);
             INSERT INTO calendar_secret_moves (connection_id) VALUES (1);
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (10, 7, 1, 'https://dav.test/h/a/');
             INSERT INTO calendar_events (id, account_id, calendar_id, caldav_href, ical_uid, starts_at)
             VALUES (100, 7, 10, '/h/a/e.ics', 'e@test', 1000);",
        )
        .unwrap();

        upgrade_to(&mut conn, 17).unwrap();

        let connections: Vec<serde_json::Value> = conn
            .prepare(
                "SELECT json_array(id, account_id, kind, base_url, username, principal_url,
                          home_set_url, enabled, last_error, auto_schedule, schedule_addresses,
                          schedule_checked_at, remote_account_id, calendar_state, event_state)
                 FROM calendar_connections ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|row| serde_json::from_str(&row.unwrap()).unwrap())
            .collect();
        assert_eq!(
            connections,
            [
                serde_json::json!([
                    1,
                    7,
                    "generic",
                    "https://dav.test/",
                    "me",
                    "https://dav.test/p/",
                    "https://dav.test/h/",
                    0,
                    "offline",
                    1,
                    "[\"me@test\"]",
                    500,
                    null,
                    null,
                    null
                ]),
                serde_json::json!([
                    2,
                    7,
                    "microsoft",
                    "https://graph.test/",
                    "",
                    null,
                    null,
                    1,
                    null,
                    null,
                    null,
                    null,
                    null,
                    null,
                    null
                ]),
            ]
        );
        let kept: (i64, i64, i64) = conn
            .query_row(
                "SELECT (SELECT connection_id FROM calendars WHERE id = 10),
                        (SELECT calendar_id FROM calendar_events WHERE id = 100),
                        (SELECT connection_id FROM calendar_secret_moves)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(kept, (1, 10, 1));

        // A JMAP server, and only it, has a remote account, once per account
        // like the other providers.
        conn.execute(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url, remote_account_id)
             VALUES (3, 7, 'jmap', 'https://jmap.test/', 'u1')",
            [],
        )
        .unwrap();
        for refused in [
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (8, 'jmap', 'https://jmap.test/')",
            "INSERT INTO calendar_connections (account_id, kind, base_url, remote_account_id)
             VALUES (8, 'generic', 'https://dav.test/', 'u1')",
            "INSERT INTO calendar_connections (account_id, kind, base_url, remote_account_id)
             VALUES (7, 'jmap', 'https://other.test/', 'u2')",
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (8, 'ews', 'https://ews.test/')",
        ] {
            assert!(conn.execute(refused, []).is_err(), "{refused}");
        }
        // The recreated triggers still keep collections with their
        // connection's account.
        assert!(
            conn.execute(
                "INSERT INTO calendars (account_id, connection_id, url) VALUES (8, 3, 'c1')",
                [],
            )
            .is_err()
        );
        assert!(
            conn.execute(
                "UPDATE calendar_connections SET account_id = 9 WHERE id = 1",
                [],
            )
            .is_err()
        );

        // A connection takes its server's objects and its waiting secret
        // move along when it goes.
        conn.execute_batch(
            "INSERT INTO jmap_calendars (connection_id, remote_id, object)
             VALUES (3, 'c1', '{}');
             INSERT INTO jmap_calendar_events (connection_id, remote_id, uid, calendar_ids, object)
             VALUES (3, 'e1', 'e@test', '[\"c1\"]', '{}');
             DELETE FROM calendars;
             DELETE FROM calendar_connections;",
        )
        .unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM jmap_calendars)
                      + (SELECT COUNT(*) FROM jmap_calendar_events)
                      + (SELECT COUNT(*) FROM calendar_secret_moves)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);

        expected_schema.insert(("index".into(), "idx_jmap_calendar_events_uid".into()));
        assert_eq!(schema(&conn), expected_schema);
        assert!(!foreign_key_violations(&conn));
        assert!(
            conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))
                .unwrap()
        );
    }

    #[test]
    fn connections_take_exchange_mailboxes_and_keep_what_they_had() {
        let mut conn = staged(22);
        // A CalDAV server whose password has yet to move, and a JMAP server
        // with its objects and an event that the switch to it left.
        conn.execute_batch(
            "INSERT INTO calendar_connections
               (id, account_id, kind, base_url, username, principal_url, home_set_url,
                enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at,
                remote_account_id, calendar_state, event_state)
             VALUES (1, 7, 'generic', 'https://dav.test/', 'me', 'https://dav.test/p/',
                     'https://dav.test/h/', 0, 'offline', 1, '[\"me@test\"]', 500,
                     NULL, NULL, NULL),
                    (2, 7, 'jmap', 'https://jmap.test/', '', NULL, NULL, 1, NULL,
                     NULL, NULL, NULL, 'u1', 'calendars-1', 'events-1');
             INSERT INTO calendar_secret_moves (connection_id) VALUES (1);
             INSERT INTO calendars (id, account_id, connection_id, url, sync_token)
             VALUES (10, 7, 1, 'https://dav.test/h/a/', 't1'), (20, 7, 2, 'c1', NULL);
             INSERT INTO calendar_events
               (id, account_id, calendar_id, caldav_href, ical_uid, starts_at, switched_to)
             VALUES (100, 7, 10, '/h/a/e.ics', 'e@test', 1000, NULL),
                    (101, 7, NULL, NULL, 'left@test', 1000, 2);
             INSERT INTO jmap_calendars (connection_id, remote_id, object)
             VALUES (2, 'c1', '{}');
             INSERT INTO jmap_calendar_events (connection_id, remote_id, uid, calendar_ids, object)
             VALUES (2, 'e1', 'f@test', '[\"c1\"]', '{}');",
        )
        .unwrap();
        let contents = |conn: &Connection| -> Vec<String> {
            [
                "SELECT name || ' ' || sql FROM sqlite_master
                 WHERE type IN ('index', 'trigger') AND sql IS NOT NULL ORDER BY name",
                "SELECT json_array(name, type, \"notnull\", dflt_value, pk)
                 FROM pragma_table_info('calendar_connections') ORDER BY cid",
                "SELECT json_array(id, account_id, kind, base_url, username, principal_url,
                                   home_set_url, enabled, last_error, auto_schedule,
                                   schedule_addresses, schedule_checked_at,
                                   remote_account_id, calendar_state, event_state)
                 FROM calendar_connections ORDER BY id",
                "SELECT json_array(id, connection_id, url, sync_token) FROM calendars ORDER BY id",
                "SELECT json_array(id, calendar_id, ical_uid, switched_to)
                 FROM calendar_events ORDER BY id",
                "SELECT json_array(connection_id, remote_id) FROM jmap_calendars",
                "SELECT json_array(connection_id, remote_id) FROM jmap_calendar_events",
                "SELECT json_array(connection_id) FROM calendar_secret_moves",
            ]
            .into_iter()
            .flat_map(|sql| {
                conn.prepare(sql)
                    .unwrap()
                    .query_map([], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap()
            })
            .collect()
        };
        let before = contents(&conn);

        upgrade_to(&mut conn, 23).unwrap();

        assert_eq!(contents(&conn), before);

        // An Exchange mailbox has no remote account, and comes once per
        // account like the other providers. The rules for the others stay.
        conn.execute(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (3, 7, 'exchange', 'https://mail.test/EWS/Exchange.asmx')",
            [],
        )
        .unwrap();
        for refused in [
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (7, 'exchange', 'https://other.test/EWS/Exchange.asmx')",
            "INSERT INTO calendar_connections (account_id, kind, base_url, remote_account_id)
             VALUES (8, 'exchange', 'https://mail.test/EWS/Exchange.asmx', 'u1')",
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (8, 'jmap', 'https://jmap.test/')",
            "INSERT INTO calendars (account_id, connection_id, url) VALUES (8, 3, 'folder')",
            "UPDATE calendar_connections SET account_id = 9 WHERE id = 1",
        ] {
            assert!(conn.execute(refused, []).is_err(), "{refused}");
        }

        // The JMAP server still takes what is its own along when it goes.
        conn.execute_batch(
            "DELETE FROM calendars WHERE connection_id = 2;
             DELETE FROM calendar_connections WHERE id = 2;",
        )
        .unwrap();
        let left: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM jmap_calendars)
                      + (SELECT COUNT(*) FROM jmap_calendar_events)
                      + (SELECT COUNT(*) FROM calendar_events WHERE switched_to IS NOT NULL)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
        assert!(!foreign_key_violations(&conn));
        assert!(
            conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))
                .unwrap()
        );
    }

    #[test]
    fn colors_stored_before_count_as_the_servers() {
        let mut conn = staged(25);
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'generic', 'https://dav.test/');
             INSERT INTO calendars (id, account_id, connection_id, url, color)
             VALUES (10, 7, 1, 'https://dav.test/h/a/', '#3B87E0FF');",
        )
        .unwrap();

        upgrade_to(&mut conn, 26).unwrap();

        let stored: (String, Option<String>) = conn
            .query_row("SELECT color, own_color FROM calendars", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(stored, ("#3B87E0FF".to_owned(), None));
    }

    #[test]
    fn connections_take_subscriptions_and_keep_what_they_had() {
        let before_it = MIGRATIONS
            .iter()
            .position(|migration| {
                matches!(migration, Migration::TableRebuild(sql) if sql.contains("calendar_subscriptions"))
            })
            .unwrap() as i64;
        let mut conn = staged(before_it);
        conn.execute_batch(
            "INSERT INTO calendar_connections
               (id, account_id, kind, base_url, username, principal_url, home_set_url,
                enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at,
                remote_account_id, calendar_state, event_state)
             VALUES (1, 7, 'generic', 'https://dav.test/', 'me', 'https://dav.test/p/',
                     'https://dav.test/h/', 0, 'offline', 1, '[\"me@test\"]', 500,
                     NULL, NULL, NULL),
                    (2, 7, 'jmap', 'https://jmap.test/', '', NULL, NULL, 1, NULL,
                     NULL, NULL, NULL, 'u1', 'calendars-1', 'events-1');
             INSERT INTO calendar_secret_moves (connection_id) VALUES (1);
             INSERT INTO calendars (id, account_id, connection_id, url, sync_token)
             VALUES (10, 7, 1, 'https://dav.test/h/a/', 't1'), (20, 7, 2, 'c1', NULL);
             INSERT INTO calendar_events
               (id, account_id, calendar_id, caldav_href, ical_uid, starts_at)
             VALUES (100, 7, 10, '/h/a/e.ics', 'e@test', 1000);
             INSERT INTO jmap_calendars (connection_id, remote_id, object)
             VALUES (2, 'c1', '{}');",
        )
        .unwrap();
        let contents = |conn: &Connection| -> Vec<String> {
            [
                "SELECT name || ' ' || sql FROM sqlite_master
                 WHERE type IN ('index', 'trigger') AND sql IS NOT NULL
                   AND name <> 'idx_calendar_connections_provider' ORDER BY name",
                "SELECT json_array(name, type, \"notnull\", dflt_value)
                 FROM pragma_table_info('calendar_connections') ORDER BY name",
                "SELECT json_array(id, account_id, kind, base_url, username, principal_url,
                                   home_set_url, enabled, last_error, auto_schedule,
                                   schedule_addresses, schedule_checked_at,
                                   remote_account_id, calendar_state, event_state)
                 FROM calendar_connections ORDER BY id",
                "SELECT json_array(id, connection_id, url, sync_token) FROM calendars ORDER BY id",
                "SELECT json_array(id, calendar_id, ical_uid) FROM calendar_events",
                "SELECT json_array(connection_id, remote_id) FROM jmap_calendars",
                "SELECT json_array(connection_id) FROM calendar_secret_moves",
            ]
            .into_iter()
            .flat_map(|sql| {
                conn.prepare(sql)
                    .unwrap()
                    .query_map([], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap()
            })
            .collect()
        };
        let before = contents(&conn);

        // The app stops while the table is gone.
        let Migration::TableRebuild(sql) = &MIGRATIONS[before_it as usize] else {
            panic!("another step");
        };
        let (until_then, _) = sql
            .split_once("ALTER TABLE calendar_connections_new")
            .unwrap();
        let stopped =
            crate::db::migrations::rebuild_tables(&mut conn, "calendar", before_it + 1, |tx| {
                tx.execute_batch(until_then)?;
                Err(CoreError::Other("stopped".into()))
            });
        assert!(stopped.is_err());
        assert_eq!(contents(&conn), before);

        upgrade_to(&mut conn, before_it + 1).unwrap();

        assert_eq!(contents(&conn), before);
        // This device takes any number of subscriptions, an account none.
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (3, 0, 'subscription', ''), (4, 0, 'subscription', '');
             INSERT INTO calendar_subscriptions
               (connection_id, address_key, refresh_ms, next_check_at)
             VALUES (3, 30, 1000, 0), (4, 40, 1000, 0);",
        )
        .unwrap();
        for refused in [
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (7, 'subscription', '')",
            "INSERT INTO calendar_connections (account_id, kind, base_url, remote_account_id)
             VALUES (7, 'jmap', 'https://other.test/', 'u2')",
        ] {
            assert!(conn.execute(refused, []).is_err(), "{refused}");
        }
        conn.execute("DELETE FROM calendar_connections WHERE id = 3", [])
            .unwrap();
        let left: Vec<(i64, i64)> = conn
            .prepare("SELECT connection_id, reminders FROM calendar_subscriptions")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(left, [(4, 0)]);
        assert!(!foreign_key_violations(&conn));
    }

    #[test]
    fn an_account_takes_the_calendars_that_others_share_with_it() {
        let before_it = MIGRATIONS
            .iter()
            .position(|migration| {
                matches!(migration, Migration::TableRebuild(sql) if sql.contains("owner_name TEXT"))
            })
            .unwrap() as i64;
        let mut conn = staged(before_it);
        conn.execute_batch(
            "INSERT INTO calendar_connections
               (id, account_id, kind, base_url, username, remote_account_id, calendar_state)
             VALUES (1, 7, 'generic', 'https://dav.test/', 'me', NULL, NULL),
                    (2, 7, 'google', 'https://google.test/', '', NULL, NULL),
                    (3, 7, 'jmap', 'https://jmap.test/', '', 'mine', 'calendars-1'),
                    (4, 0, 'subscription', '', '', NULL, NULL);
             INSERT INTO calendar_subscriptions
               (connection_id, address_key, refresh_ms, next_check_at)
             VALUES (4, 40, 1000, 7);
             INSERT INTO calendars
               (id, account_id, connection_id, url, display_name, color, ctag, sync_token,
                read_only, enabled, is_default, last_synced_at, shared_in, own_color)
             VALUES (10, 7, 1, 'https://dav.test/a/', 'A', '#112233', 'c1', 't1', 1, 0, 0, 5, 1,
                     '#445566'),
                    (20, 7, 3, 'Default', 'Mine', NULL, NULL, NULL, 0, 1, 1, NULL, 0, NULL),
                    (30, 0, 4, 'subscription:4', 'Games', NULL, 'c2', 't2', 1, 1, 0, 6, 0, NULL);
             INSERT INTO calendar_events (id, account_id, calendar_id, caldav_href, ical_uid, starts_at)
             VALUES (100, 7, 10, '/a/e.ics', 'e@test', 1000),
                    (101, 7, 20, 'e1', 'e@test', 1000),
                    (102, 0, 30, 'e@test', 'e@test', 1000);
             INSERT INTO calendars_out_of_view (calendar_id) VALUES (10), (NULL);
             INSERT INTO jmap_calendars (connection_id, remote_id, object)
             VALUES (3, 'Default', '{}');
             INSERT INTO jmap_calendar_offers (account_id, base_url, remote_account_id)
             VALUES (7, 'https://jmap.test/', 'mine');
             UPDATE calendar_connections
             SET principal_url = 'p', home_set_url = 'h', enabled = 0, last_error = 'e',
                 auto_schedule = 1, schedule_addresses = '[]', schedule_checked_at = 6
             WHERE id = 1;
             UPDATE calendar_connections SET event_state = 'events-1' WHERE id = 3;",
        )
        .unwrap();
        let contents = |conn: &Connection| -> Vec<String> {
            [
                "SELECT name || ' ' || sql FROM sqlite_master
                 WHERE type = 'trigger' ORDER BY name",
                "SELECT json_array(name, type, \"notnull\", dflt_value, pk)
                 FROM pragma_table_info('calendars') ORDER BY cid",
                "SELECT json_array(id, account_id, connection_id, url, display_name, color, ctag,
                                   sync_token, read_only, enabled, is_default, last_synced_at,
                                   shared_in, own_color)
                 FROM calendars ORDER BY id",
                "SELECT json_array(id, account_id, kind, base_url, username, principal_url,
                                   home_set_url, enabled, last_error, auto_schedule,
                                   schedule_addresses, schedule_checked_at, remote_account_id,
                                   calendar_state, event_state)
                 FROM calendar_connections ORDER BY id",
                "SELECT json_array(id, calendar_id, caldav_href) FROM calendar_events ORDER BY id",
                "SELECT json_array(calendar_id) FROM calendars_out_of_view ORDER BY calendar_id",
                "SELECT json_array(connection_id, address_key, next_check_at)
                 FROM calendar_subscriptions",
                "SELECT json_array(connection_id, remote_id, object) FROM jmap_calendars",
                "SELECT json_array(account_id, base_url, remote_account_id, carried)
                 FROM jmap_calendar_offers",
            ]
            .into_iter()
            .flat_map(|sql| {
                conn.prepare(sql)
                    .unwrap()
                    .query_map([], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap()
            })
            .collect()
        };
        let before = contents(&conn);

        upgrade_to(&mut conn, before_it + 1).unwrap();

        assert_eq!(contents(&conn), before);
        // What was there is the account's own.
        let own: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM calendar_connections
                 WHERE owner_name IS NULL AND owner_address IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(own, 4);

        // Others' calendars sync beside them, each owner's by a connection of
        // its own, also those with the ids and the events of the user's.
        conn.execute_batch(
            "INSERT INTO calendar_connections
               (id, account_id, kind, base_url, remote_account_id, owner_name, owner_address)
             VALUES (5, 7, 'jmap', 'https://jmap.test/', 'anns', 'Ann', 'ann@test'),
                    (6, 7, 'jmap', 'https://jmap.test/', 'team', 'Team', NULL);
             INSERT INTO calendars (id, account_id, connection_id, url)
             VALUES (40, 7, 5, 'Default'), (50, 7, 6, 'Default');
             INSERT INTO calendar_events (id, account_id, calendar_id, caldav_href, ical_uid, starts_at)
             VALUES (103, 7, 40, 'e1', 'e@test', 1000);",
        )
        .unwrap();
        for refused in [
            // An account has one of its own on a server, and one for each
            // other.
            "INSERT INTO calendar_connections (account_id, kind, base_url, remote_account_id)
             VALUES (7, 'jmap', 'https://jmap.test/', 'other')",
            "INSERT INTO calendar_connections
               (account_id, kind, base_url, remote_account_id, owner_name)
             VALUES (7, 'jmap', 'https://jmap.test/', 'anns', 'Ann')",
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (7, 'google', 'https://google.test/')",
            "INSERT INTO calendar_connections (account_id, kind, base_url)
             VALUES (7, 'subscription', '')",
            // A calendar comes once in a connection, and one with a web
            // address once in the account.
            "INSERT INTO calendars (account_id, connection_id, url) VALUES (7, 5, 'Default')",
            "INSERT INTO calendars (account_id, connection_id, url)
             VALUES (7, 2, 'https://dav.test/a/')",
            "UPDATE calendars SET is_default = 1 WHERE id = 40",
            // The recreated triggers keep each with its account.
            "INSERT INTO calendars (account_id, connection_id, url) VALUES (8, 5, 'b')",
            "UPDATE calendars SET account_id = 8 WHERE id = 40",
            "UPDATE calendar_connections SET account_id = 8 WHERE id = 5",
            "INSERT INTO calendar_events (account_id, calendar_id, ical_uid, starts_at)
             VALUES (8, 40, 'f@test', 1000)",
            "UPDATE calendar_events SET account_id = 8 WHERE id = 103",
        ] {
            assert!(conn.execute(refused, []).is_err(), "{refused}");
        }

        // What still writes for someone who is gone can't reach whoever
        // comes after them.
        conn.execute_batch(
            "DELETE FROM calendars WHERE id = 50;
             DELETE FROM calendar_connections WHERE id = 6;
             INSERT INTO calendar_connections
               (account_id, kind, base_url, remote_account_id, owner_name)
             VALUES (7, 'jmap', 'https://jmap.test/', 'bobs', 'Bob');
             INSERT INTO calendars (account_id, connection_id, url)
             SELECT 7, id, 'Default' FROM calendar_connections WHERE owner_name = 'Bob';",
        )
        .unwrap();
        let bobs: (i64, i64) = conn
            .query_row(
                "SELECT c.connection_id, c.id FROM calendars c
                 JOIN calendar_connections n ON n.id = c.connection_id
                 WHERE n.owner_name = 'Bob'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(bobs.0 > 6 && bobs.1 > 50, "{bobs:?}");
        let late = "INSERT INTO jmap_calendars (connection_id, remote_id, object)
                    VALUES (6, 'Default', '{}')";
        assert!(conn.execute(late, []).is_err());
        assert!(!foreign_key_violations(&conn));
        assert!(
            conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))
                .unwrap()
        );
    }

    #[test]
    fn outlook_calendars_sync_again_to_bring_the_events_left_out() {
        sync_again_since("(#2235)");
    }

    #[test]
    fn outlook_calendars_sync_again_to_learn_the_time_zones_of_their_events() {
        sync_again_since("(#2220)");
    }

    /// Calendars from before the migration that names `issue` start over, if they are Outlook's.
    fn sync_again_since(issue: &str) {
        let before_it = MIGRATIONS
            .iter()
            .position(|migration| matches!(migration, Migration::Plain(sql) if sql.contains(issue)))
            .unwrap() as i64;
        let mut conn = staged(before_it);
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url)
             VALUES (1, 7, 'microsoft', 'https://graph.test/'),
                    (2, 7, 'generic', 'https://dav.test/');
             INSERT INTO calendars (id, account_id, connection_id, url, sync_token)
             VALUES (1, 7, 1, 'graph-calendar', 'https://graph.test/delta?token=1'),
                    (2, 7, 2, 'https://dav.test/cal/', 'dav-token');
             INSERT INTO calendar_events (id, account_id, calendar_id, ical_uid, starts_at, dirty)
             VALUES (1, 7, 1, 'edited', 1000, 1);",
        )
        .unwrap();

        run(&mut conn).unwrap();

        let tokens: Vec<Option<String>> = conn
            .prepare("SELECT sync_token FROM calendars ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(tokens, [None, Some("dav-token".to_owned())]);
        let waiting: i64 = conn
            .query_row("SELECT dirty FROM calendar_events WHERE id = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(waiting, 1, "an edit still to go up stays");
    }

    #[test]
    fn newer_profiles_are_rejected_without_mutation() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", LATEST_VERSION + 1)
            .unwrap();
        let error = run(&mut conn).unwrap_err().to_string();
        assert!(error.contains("requires a newer application"));
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            LATEST_VERSION + 1
        );
    }

    /// A calendar with these events `name` at `times`.
    fn calendar_with(events: &[(&str, &str)]) -> String {
        let events: String = events
            .iter()
            .map(|(name, times)| format!("BEGIN:VEVENT\r\nUID:{name}\r\n{times}\r\nEND:VEVENT\r\n"))
            .collect();
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n")
    }

    fn starts(conn: &Connection) -> Vec<(String, i64)> {
        conn.prepare("SELECT ical_uid, starts_at FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The version that `reread_windows_times` makes.
    const WINDOWS_TIMES: i64 = 32;

    /// A store before that step, with a calendar of each kind.
    fn before_windows_times() -> Connection {
        let conn = staged(WINDOWS_TIMES - 1);
        conn.execute_batch(
            "INSERT INTO calendar_connections (id, account_id, kind, base_url, remote_account_id)
             VALUES (1, 1, 'generic', 'https://dav.test/', NULL),
                    (2, 1, 'microsoft', 'https://graph.test/', NULL),
                    (3, 1, 'google', 'https://google.test/', NULL),
                    (4, 1, 'jmap', 'https://jmap.test/', 'mine'),
                    (5, 1, 'exchange', 'https://ews.test/', NULL);
             INSERT INTO calendars (id, account_id, connection_id, url)
             SELECT id, 1, id, 'calendar-' || id FROM calendar_connections;",
        )
        .unwrap();
        conn
    }

    fn at(value: &str) -> i64 {
        crate::calendar::parse_dt(value).unwrap().0
    }

    /// Stores the event `uid` with the copy `raw` and these columns, those of
    /// one on the server of the first calendar unless they say otherwise.
    fn store(conn: &Connection, uid: &str, raw: &str, columns: &str) {
        conn.execute(
            "INSERT INTO calendar_events (account_id, calendar_id, caldav_href, ical_uid,
                starts_at, ical_raw)
             VALUES (1, 1, ?1, ?1, 0, ?2)",
            [uid, raw],
        )
        .unwrap();
        let sql = format!("UPDATE calendar_events SET {columns} WHERE ical_uid = ?1");
        assert_eq!(conn.execute(&sql, [uid]).unwrap(), 1);
    }

    /// The rows of `table`, each with its columns by name.
    fn rows(conn: &Connection, table: &str) -> Vec<BTreeMap<String, rusqlite::types::Value>> {
        let mut all = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY id"))
            .unwrap();
        let names: Vec<String> = all.column_names().map(str::to_owned).collect();
        all.query_map([], |row| {
            names
                .iter()
                .enumerate()
                .map(|(index, name)| Ok((name.clone(), row.get(index)?)))
                .collect()
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    fn times(conn: &Connection) -> Vec<(String, i64, Option<i64>)> {
        conn.prepare("SELECT ical_uid, starts_at, ends_at FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn stored_events_take_the_time_of_the_windows_zone_they_name() {
        let mut conn = before_windows_times();
        let pacific = "DTSTART;TZID=Pacific Standard Time:20270105T100000";
        let right = at("20270105T180000Z");
        // As a clock an hour ahead of UTC and this device's read it.
        let (elsewhere, here) = (at("20270105T090000Z"), at("20270105T100000"));
        let edited = at("20270107T123000Z");
        let dates = [
            "RECURRENCE-ID;TZID=Pacific Standard Time:20270104T100000\r\n\
             DTSTART;TZID=Pacific Standard Time:20270105T100000",
            "RECURRENCE-ID;TZID=Pacific Standard Time:20270111T100000\r\n\
             DTSTART;TZID=Pacific Standard Time:20270112T100000",
        ];
        let defined = format!(
            "{pacific}\r\nEND:VEVENT\r\nBEGIN:VTIMEZONE\r\nTZID:Pacific Standard Time\r\n\
             BEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0100\r\n\
             TZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:other"
        );
        // (name, its copy's events, calendar, on its server, made here,
        // fields changed, stored, then)
        let rows = [
            (
                "dav",
                vec![pacific],
                Some(1),
                true,
                false,
                0,
                elsewhere,
                right,
            ),
            (
                "title",
                vec![pacific],
                Some(1),
                true,
                false,
                1,
                elsewhere,
                right,
            ),
            (
                "moved",
                vec![pacific],
                Some(1),
                true,
                false,
                9,
                edited,
                edited,
            ),
            (
                "mail",
                vec![pacific],
                None,
                false,
                false,
                0,
                elsewhere,
                right,
            ),
            (
                "date",
                vec![dates[0]],
                None,
                false,
                false,
                0,
                elsewhere,
                right,
            ),
            ("dates", dates.to_vec(), None, false, false, 0, here, right),
            (
                "unsure",
                dates.to_vec(),
                None,
                false,
                false,
                0,
                edited,
                edited,
            ),
            ("device", vec![pacific], None, false, true, 0, here, right),
            (
                "device moved",
                vec![pacific],
                None,
                false,
                true,
                0,
                edited,
                edited,
            ),
            (
                "file",
                vec![pacific],
                Some(2),
                false,
                true,
                0,
                elsewhere,
                right,
            ),
            (
                "outlook",
                vec![pacific],
                Some(2),
                true,
                true,
                0,
                elsewhere,
                elsewhere,
            ),
            (
                "defined",
                vec![defined.as_str()],
                Some(1),
                true,
                false,
                0,
                elsewhere,
                elsewhere,
            ),
            (
                "unknown",
                vec!["DTSTART;TZID=My own time:20270105T100000"],
                Some(1),
                true,
                false,
                0,
                elsewhere,
                elsewhere,
            ),
        ];
        for (name, times, calendar, on_server, local, fields, stored, _) in &rows {
            let events: Vec<_> = times.iter().map(|times| (*name, *times)).collect();
            conn.execute(
                "INSERT INTO calendar_events (account_id, calendar_id, caldav_href, ical_uid,
                    is_local, dirty, edited_fields, starts_at, ical_raw, organizer)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5 <> 0, ?5, ?6, ?7, 'host@example.com')",
                rusqlite::params![
                    calendar,
                    on_server.then_some(name),
                    name,
                    local,
                    fields,
                    stored,
                    calendar_with(&events)
                ],
            )
            .unwrap();
        }
        let copies = |conn: &Connection| -> Vec<String> {
            conn.prepare("SELECT ical_raw FROM calendar_events ORDER BY id")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let own = copies(&conn);

        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        let now: Vec<_> = rows.iter().map(|row| (row.0.to_owned(), row.7)).collect();
        assert_eq!(starts(&conn), now);
        assert_eq!(copies(&conn), own);
        crate::db::repo::calendar::reread_windows_times(&conn).unwrap();
        assert_eq!(starts(&conn), now);
    }

    #[test]
    fn stored_times_stay_as_they_were_when_the_step_stops_halfway() {
        let mut conn = before_windows_times();
        let raw = calendar_with(&[("a", "DTSTART;TZID=Pacific Standard Time:20270105T100000")]);
        let here = at("20270105T100000") + 60_000;
        for uid in ["first", "second"] {
            let raw = raw.replace("UID:a", &format!("UID:{uid}"));
            store(&conn, uid, &raw, &format!("starts_at = {here}"));
        }
        let stored = starts(&conn);
        conn.execute_batch(
            "CREATE TRIGGER stops BEFORE UPDATE ON calendar_events WHEN NEW.ical_uid = 'second'
             BEGIN SELECT RAISE(ABORT, 'stopped'); END;",
        )
        .unwrap();
        assert!(upgrade_to(&mut conn, WINDOWS_TIMES).is_err());
        assert_eq!(starts(&conn), stored);
        conn.execute_batch("DROP TRIGGER stops").unwrap();
        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        let right = at("20270105T180000Z");
        assert_eq!(
            starts(&conn),
            [("first".to_owned(), right), ("second".to_owned(), right)]
        );
    }

    #[test]
    fn a_stored_meeting_keeps_the_time_a_newer_message_gave_it() {
        const HOUR: i64 = 3_600_000;
        let mut conn = before_windows_times();
        let stamp = "DTSTAMP:20270101T080000Z\r\n";
        let (stamped, later) = (at("20270101T080000Z"), at("20270102T080000Z"));
        let here = at("20270105T100000");
        let moved = at("20270107T123000Z");
        let elsewhere = at("20270105T093000Z");
        let right = at("20270105T180000Z");
        // (name, whether its copy says when it was written, columns)
        for (name, has_stamp, columns) in [
            (
                "sequence",
                true,
                format!("sequence = 2, starts_at = {moved}"),
            ),
            (
                "stamp",
                true,
                format!("sequence = 1, dtstamp = {later}, starts_at = {moved}"),
            ),
            (
                "no stamp",
                false,
                format!("sequence = 1, dtstamp = {later}, starts_at = {moved}"),
            ),
            // Its calendar isn't kept here any more.
            (
                "message",
                true,
                format!(
                    "sequence = 2, starts_at = {moved}, calendar_id = NULL, caldav_href = NULL,
                     message_id = 5, organizer = 'host@example.com'"
                ),
            ),
            // Nor is that of one without an organizer, which the user moved.
            (
                "own",
                true,
                format!(
                    "sequence = 1, starts_at = {moved}, calendar_id = NULL, caldav_href = NULL,
                     message_id = 6"
                ),
            ),
            // A newer version that moved its end alone.
            ("longer", true, format!("sequence = 2, starts_at = {here}")),
            // No newer than its copy.
            (
                "same",
                true,
                format!("sequence = 1, dtstamp = {stamped}, starts_at = {elsewhere}"),
            ),
        ] {
            let raw = calendar_with(&[(
                name,
                &format!(
                    "SEQUENCE:1\r\n{}DTSTART;TZID=Pacific Standard Time:20270105T100000\r\n\
                     DTEND;TZID=Pacific Standard Time:20270105T110000",
                    if has_stamp { stamp } else { "" }
                ),
            )]);
            store(&conn, name, &raw, &columns);
        }
        conn.execute_batch(
            "UPDATE calendar_events SET ends_at = starts_at + 5400000;
             UPDATE calendar_events SET ends_at = starts_at + 3600000 WHERE ical_uid = 'same';",
        )
        .unwrap();
        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        let long = HOUR + HOUR / 2;
        assert_eq!(
            times(&conn),
            [
                ("sequence", moved, long),
                ("stamp", moved, long),
                ("no stamp", moved, long),
                ("message", moved, long),
                ("own", moved, long),
                ("longer", right, long),
                ("same", right, HOUR),
            ]
            .map(|(name, start, length)| (
                name.to_owned(),
                start,
                Some(start + length)
            ))
        );
    }

    #[test]
    fn a_moved_meeting_takes_the_windows_zone_its_newer_message_names() {
        const MINUTE: i64 = 60_000;
        let mut conn = before_windows_times();
        let pacific = |day: &str, hour: u32| {
            format!(
                "DTSTART;TZID=Pacific Standard Time:{day}T{hour}0000\r\n\
                 DTEND;TZID=Pacific Standard Time:{day}T{hour}3000"
            )
        };
        let defined = format!(
            "{}\r\nEND:VEVENT\r\nBEGIN:VTIMEZONE\r\nTZID:Pacific Standard Time\r\n\
             BEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:-0800\r\n\
             TZOFFSETTO:-0800\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:other",
            pacific("20270105", 14)
        );
        let moved = Some(pacific("20270105", 14));
        // The first message had it at ten, and the next one at two.
        let here = at("20270105T140000");
        let right = at("20270105T220000Z");
        let elsewhere = at("20270107T123000Z");
        let rule = "\r\nRRULE:FREQ=WEEKLY\r\nEXDATE:20270119T100000Z";
        // (name, its message's event, more columns, stored, then)
        let rows = [
            ("moved", moved.clone(), "", here, right),
            (
                "series",
                Some(pacific("20270105", 14) + rule),
                "",
                here,
                right,
            ),
            ("defined", Some(defined), "", here, here),
            ("message gone", None, "", here, here),
            ("moved again", moved.clone(), "", elsewhere, elsewhere),
            (
                "by hand",
                moved,
                ", dirty = 1, edited_fields = 8",
                here,
                here,
            ),
        ];
        let copy = |name: &str| {
            let more = if name == "series" { rule } else { "" };
            let times = format!("SEQUENCE:1\r\n{}{more}", pacific("20270105", 10));
            calendar_with(&[(name, &times)])
        };
        for (message, (name, event, more, stored, _)) in rows.iter().enumerate() {
            store(
                &conn,
                name,
                &copy(name),
                &format!(
                    "sequence = 2, message_id = {message}, organizer = 'host@example.com',
                     starts_at = {stored}, ends_at = {stored} + {}{more}",
                    30 * MINUTE
                ),
            );
            if let Some(event) = event {
                conn.execute(
                    "INSERT INTO message_calendars (message_id, account_id, calendar)
                     VALUES (?1, 1, ?2)",
                    rusqlite::params![
                        message as i64,
                        calendar_with(&[(*name, &format!("SEQUENCE:2\r\n{event}"))])
                    ],
                )
                .unwrap();
            }
        }
        conn.execute(
            "INSERT INTO pending_actions (account_id, kind, payload, created_at)
             SELECT 1, 'cal_answer', json_object('eventId', id, 'occurrence', ?1), 1
             FROM calendar_events WHERE ical_uid = 'series'",
            [at("20270112T140000")],
        )
        .unwrap();
        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        let now: Vec<_> = rows
            .iter()
            .map(|(name, _, _, _, start)| ((*name).to_owned(), *start, Some(start + 30 * MINUTE)))
            .collect();
        assert_eq!(times(&conn), now);
        // The date still to be answered follows the message. Those left out of
        // the older copy stay.
        let occurrence: i64 = conn
            .query_row(
                "SELECT json_extract(payload, '$.occurrence') FROM pending_actions",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(occurrence, at("20270112T220000Z"));
        let kept: String = conn
            .query_row(
                "SELECT ical_raw FROM calendar_events WHERE ical_uid = 'series'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, copy("series"));
    }

    #[test]
    fn a_date_left_out_never_changes_places_with_its_neighbour() {
        let mut conn = before_windows_times();
        // Twice or three times a day, an hour apart, or once.
        let rule = |name: &str| match name {
            "once in summer" | "once between" => "FREQ=DAILY;COUNT=400",
            "between two" => "FREQ=DAILY;BYHOUR=9,10,11;COUNT=400",
            _ => "FREQ=DAILY;BYHOUR=9,10;COUNT=400",
        };
        let series = |name: &str, more: &str| {
            calendar_with(&[(
                name,
                &format!(
                    "DTSTART;TZID=Pacific Standard Time:20270105T090000\r\n\
                     DTEND;TZID=Pacific Standard Time:20270105T093000\r\n\
                     RRULE:{}{more}",
                    rule(name)
                ),
            )])
        };
        let right = at("20270105T170000Z");
        let here = at("20270105T090000");
        let elsewhere = at("20270105T080000Z");
        let utc = |ms: i64| {
            chrono::DateTime::from_timestamp_millis(ms)
                .unwrap()
                .format("%Y%m%dT%H%M%SZ")
                .to_string()
        };
        let left_out = "\r\nEXDATE;TZID=Pacific Standard Time:20270105T100000";
        let cancelled = "\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:cancelled\r\nSTATUS:CANCELLED\r\n\
             RECURRENCE-ID;TZID=Pacific Standard Time:20270105T100000\r\n\
             DTSTART;TZID=Pacific Standard Time:20270105T100000";
        // As the version before wrote it, and one between the two.
        let by_this_clock = format!("\r\nEXDATE:{}", utc(at("20270105T100000")));
        let between = format!("\r\nEXDATE:{}", utc(at("20270105T093000")));
        let rows = [
            // Read on a clock an hour ahead of the one it names.
            ("between two", left_out.to_owned(), at("20270105T160000Z")),
            ("left out", left_out.to_owned(), right),
            ("left out here", left_out.to_owned(), here),
            ("cancelled", cancelled.to_owned(), right),
            ("by this clock", by_this_clock.clone(), here),
            ("between", between, here),
            // Read on a clock an hour ahead of UTC in January, two in July.
            (
                "between elsewhere",
                "\r\nEXDATE:20270105T083000Z".to_owned(),
                elsewhere,
            ),
            // Half an hour from the one of its day, so it is from before the
            // series had these times.
            (
                "once between",
                "\r\nEXDATE:20270105T083000Z".to_owned(),
                elsewhere,
            ),
            (
                "summer",
                "\r\nEXDATE:20270706T080000Z".to_owned(),
                elsewhere,
            ),
            (
                "once in summer",
                "\r\nEXDATE:20270706T070000Z".to_owned(),
                elsewhere,
            ),
        ];
        for (name, more, stored) in &rows {
            store(
                &conn,
                name,
                &series(name, more),
                &format!("starts_at = {stored}, rrule = '{}'", rule(name)),
            );
        }
        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        let copies: Vec<String> = conn
            .prepare("SELECT ical_raw FROM calendar_events ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for ((name, more, _), copy) in rows.iter().zip(copies) {
            let more = match *name {
                "by this clock" => "\r\nEXDATE:20270105T180000Z",
                "once in summer" => "\r\nEXDATE:20270706T160000Z",
                _ => more,
            };
            assert_eq!(copy, series(name, more));
        }
    }

    #[test]
    fn a_waiting_change_of_the_end_alone_keeps_the_length() {
        const MINUTE: i64 = 60_000;
        let mut conn = before_windows_times();
        let here = at("20270105T100000");
        let moved = at("20270107T123000Z");
        let right = at("20270105T180000Z");
        // (name, its end in the copy, columns, start, minutes)
        let rows = [
            (
                "longer",
                None,
                format!("dirty = 1, edited_fields = 8, starts_at = {here}"),
                right,
            ),
            (
                "moved",
                None,
                format!("dirty = 1, edited_fields = 8, starts_at = {moved}"),
                moved,
            ),
            (
                "all day",
                None,
                format!("dirty = 1, edited_fields = 8, all_day = 1, starts_at = {here}"),
                here,
            ),
            // That change has gone up already, as the version before wrote it.
            (
                "sent",
                Some("DTEND:20270105T113000Z"),
                format!("starts_at = {here}"),
                right,
            ),
        ];
        for (name, end, columns, _) in &rows {
            let raw = calendar_with(&[(
                name,
                &format!(
                    "DTSTART;TZID=Pacific Standard Time:20270105T100000\r\n{}",
                    end.unwrap_or("DTEND;TZID=Pacific Standard Time:20270105T110000")
                ),
            )]);
            store(&conn, name, &raw, columns);
        }
        conn.execute(
            "UPDATE calendar_events SET ends_at = starts_at + ?1",
            [90 * MINUTE],
        )
        .unwrap();
        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        let now: Vec<_> = rows
            .iter()
            .map(|(name, _, _, start)| ((*name).to_owned(), *start, Some(start + 90 * MINUTE)))
            .collect();
        assert_eq!(times(&conn), now);
    }

    #[test]
    fn a_waiting_answer_to_a_lone_date_names_it_as_its_copy_does() {
        let mut conn = before_windows_times();
        let dates = [
            "RECURRENCE-ID;TZID=Pacific Standard Time:20270104T100000\r\n\
             DTSTART;TZID=Pacific Standard Time:20270105T100000",
            "RECURRENCE-ID;TZID=Pacific Standard Time:20270111T100000\r\n\
             DTSTART;TZID=Pacific Standard Time:20270112T100000",
        ];
        let raw = calendar_with(&dates.map(|times| ("date", times)));
        let here = at("20270105T100000");
        store(&conn, "date", &raw, &format!("starts_at = {here}"));
        conn.execute(
            "INSERT INTO pending_actions (account_id, kind, payload, created_at)
             SELECT 1, 'cal_answer', json_object('eventId', id, 'occurrence', ?1), 1
             FROM calendar_events",
            [at("20270104T100000")],
        )
        .unwrap();
        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        let named: i64 = conn
            .query_row(
                "SELECT json_extract(payload, '$.occurrence') FROM pending_actions",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(named, at("20270104T180000Z"));
    }

    #[test]
    fn dates_named_anew_are_no_change_of_the_server() {
        let mut conn = before_windows_times();
        let here = at("20270105T100000");
        let copy = |name: &str| {
            calendar_with(&[(
                name,
                &format!(
                    "DTSTART;TZID=Pacific Standard Time:20270105T100000\r\n\
                     RRULE:FREQ=WEEKLY;COUNT=4\r\nEXDATE:{}",
                    chrono::DateTime::from_timestamp_millis(at("20270112T100000"))
                        .unwrap()
                        .format("%Y%m%dT%H%M%SZ")
                ),
            )])
        };
        let rows = [
            ("title", "dirty = 1, edited_fields = 1", true),
            ("answer", "dirty = 1", false),
            ("still", "dirty = 0", false),
        ];
        for (name, columns, _) in &rows {
            let columns = format!("{columns}, starts_at = {here}, rrule = 'FREQ=WEEKLY;COUNT=4'");
            store(&conn, name, &copy(name), &columns);
        }
        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        for (name, _, kept) in rows {
            let (own, server): (String, Option<String>) = conn
                .query_row(
                    "SELECT ical_raw, server_raw FROM calendar_events WHERE ical_uid = ?1",
                    [name],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert!(own.contains("EXDATE:20270112T180000Z"), "{own}");
            assert_eq!(server, kept.then(|| copy(name)), "{name}");
        }
    }

    /// Every kind of stored event there is, in every kind of calendar and
    /// state, before and after the step, on this device's clock. What was
    /// right stays letter by letter, and in the zone the events name, all of
    /// it does.
    #[test]
    fn the_step_for_windows_zones_leaves_every_right_event_as_it_was() {
        use rusqlite::types::Value;
        const CHILD: &str = "FLECTAR_TEST_WINDOWS_TIMES_ZONE";
        const HOUR: i64 = 3_600_000;
        if std::env::var_os(CHILD).is_none() {
            for zone in ["UTC", "Europe/Madrid", "America/Los_Angeles"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "db::calendar_migrations::tests::the_step_for_windows_zones_leaves_every_right_event_as_it_was",
                        "--nocapture",
                    ])
                    .env(CHILD, zone)
                    .env("TZ", zone)
                    .output()
                    .unwrap();
                let said = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && said.contains("1 passed"),
                    "{zone}: {said}{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            return;
        }
        let own_zone = std::env::var(CHILD).unwrap() == "America/Los_Angeles";
        let utc = |ms: i64| {
            chrono::DateTime::from_timestamp_millis(ms)
                .unwrap()
                .format("%Y%m%dT%H%M%SZ")
                .to_string()
        };
        // The start the version before stored, and the one it has now.
        let (here, right) = (at("20270705T100000"), at("20270705T170000Z"));
        let moved = at("20270707T123000Z");
        let pacific = "DTSTART;TZID=Pacific Standard Time:20270705T100000\r\n\
             DTEND;TZID=Pacific Standard Time:20270705T110000";
        // The dates that were left out here have the time they had then.
        let series = format!(
            "{pacific}\r\nRRULE:FREQ=WEEKLY;COUNT=30\r\n\
             EXDATE;TZID=Pacific Standard Time:20270712T100000\r\n\
             EXDATE:{}\r\nEXDATE:{}\r\nEXDATE:{}",
            utc(at("20270719T100000")),
            utc(at("20271213T100000")),
            // None of them, and it stays none.
            utc(at("20270802T103000"))
        );
        let series_now = series
            .replace(&utc(at("20270719T100000")), "20270719T170000Z")
            .replace(&utc(at("20271213T100000")), "20271213T180000Z");
        let defined = format!(
            "{pacific}\r\nEND:VEVENT\r\nBEGIN:VTIMEZONE\r\nTZID:Pacific Standard Time\r\n\
             BEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0100\r\n\
             TZOFFSETTO:+0100\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:other"
        );
        let lone = format!("RECURRENCE-ID;TZID=Pacific Standard Time:20270704T100000\r\n{pacific}");
        let changed_date = format!(
            "{pacific}\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:NAME\r\n\
             RECURRENCE-ID;TZID=Pacific Standard Time:20270712T100000\r\n\
             DTSTART;TZID=Pacific Standard Time:20270713T100000"
        );
        // (name, times, the start stored, whether it was read on the wrong
        // clock, its copy then when that changes)
        let contents = [
            ("single", Some(pacific.to_owned()), here, true, None),
            ("series", Some(series), here, true, Some(series_now)),
            ("changed date", Some(changed_date), here, true, None),
            ("lone", Some(lone), here, true, None),
            (
                "cancelled",
                Some(format!("STATUS:CANCELLED\r\n{pacific}")),
                here,
                true,
                None,
            ),
            (
                "right already",
                Some(pacific.to_owned()),
                right,
                false,
                None,
            ),
            (
                "all day",
                Some("DTSTART;VALUE=DATE:20270705\r\nDTEND;VALUE=DATE:20270706".to_owned()),
                at("20270705"),
                false,
                None,
            ),
            (
                "in utc",
                Some("DTSTART:20270705T170000Z".to_owned()),
                right,
                false,
                None,
            ),
            (
                "by its city",
                Some("DTSTART;TZID=America/Los_Angeles:20270705T100000".to_owned()),
                right,
                false,
                None,
            ),
            (
                "floating",
                Some("DTSTART:20270705T100000".to_owned()),
                here,
                false,
                None,
            ),
            (
                "defined",
                Some(defined),
                at("20270705T090000Z"),
                false,
                None,
            ),
            (
                "unknown zone",
                Some("DTSTART;TZID=My own time:20270705T100000".to_owned()),
                here,
                false,
                None,
            ),
            ("no copy", None, here, false, None),
            (
                "unreadable",
                Some("DTSTART;TZID=Pacific Standard Time:soon".to_owned()),
                here,
                false,
                None,
            ),
        ];
        // (name, calendar, on its server, columns)
        let places = [
            ("dav", "1", true, "organizer = 'host@example.com'"),
            ("outlook", "2", true, "is_local = 0"),
            ("to outlook", "2", false, "is_local = 1"),
            ("google", "3", true, "is_local = 0"),
            ("jmap", "4", true, "is_local = 0"),
            ("exchange", "5", true, "is_local = 0"),
            ("mail", "NULL", false, "organizer = 'host@example.com'"),
            ("device", "NULL", false, "is_local = 1"),
        ];
        // (name, columns, whether its time stays)
        let moved_to = format!("starts_at = {moved}, ends_at = {moved} + 3600000");
        let states = [
            ("still", "dirty = 0".to_owned(), false),
            ("title", "dirty = 1, edited_fields = 1".into(), false),
            (
                "answer",
                "dirty = 1, rsvp_status = 'ACCEPTED'".into(),
                false,
            ),
            ("deleted", "deleted = 1".into(), false),
            (
                "moved",
                format!("dirty = 1, edited_fields = 8, sequence = 1, {moved_to}"),
                true,
            ),
            ("newer", format!("sequence = 3, {moved_to}"), true),
        ];
        let mut conn = before_windows_times();
        let mut changed = Vec::new();
        for (content, times, start, wrong, now) in &contents {
            for (place, calendar, on_server, more) in places {
                for (state, columns, stays) in &states {
                    let name = format!("{content}, {place}, {state}");
                    let copy = |times: &str| {
                        let times = times.replace("UID:NAME", &format!("UID:{name}"));
                        calendar_with(&[(&name, &times)])
                    };
                    let raw = times.as_deref().map(copy);
                    let columns = format!(
                        "starts_at = {start}, ends_at = {start} + {HOUR}, all_day = {},
                         calendar_id = {calendar}, {more}, {columns}",
                        *content == "all day",
                    );
                    store(&conn, &name, raw.as_deref().unwrap_or_default(), &columns);
                    conn.execute(
                        "UPDATE calendar_events SET ical_raw = ?2,
                            caldav_href = CASE WHEN ?3 THEN caldav_href END
                         WHERE ical_uid = ?1",
                        rusqlite::params![name, raw, on_server],
                    )
                    .unwrap();
                    let changes = *wrong && !stays && place != "outlook" && !own_zone;
                    changed.push(changes.then(|| {
                        let now = now.as_deref().map(copy);
                        // An edit goes up over what the server has.
                        let server =
                            raw.filter(|_| now.is_some() && on_server && *state == "title");
                        (now, server)
                    }));
                }
            }
        }
        for (kind, state) in [
            ("cal_occurrence", "pending"),
            ("cal_occurrence", "failed"),
            ("cal_answer", "pending"),
            ("cal_acknowledge", "pending"),
        ] {
            conn.execute(
                "INSERT INTO pending_actions (account_id, kind, state, payload, created_at)
                 SELECT 1, ?1, ?2, json_object('eventId', id, 'occurrence', ?3), 1
                 FROM calendar_events WHERE ical_uid LIKE 'series, %'",
                rusqlite::params![kind, state, at("20270726T100000")],
            )
            .unwrap();
        }
        let mut events = rows(&conn, "calendar_events");
        let mut waiting = rows(&conn, "pending_actions");
        assert_eq!(events.len(), changed.len());
        for (event, now) in events.iter_mut().zip(changed) {
            let Some((copy, server)) = now else {
                continue;
            };
            event.insert("starts_at".into(), Value::Integer(right));
            event.insert("ends_at".into(), Value::Integer(right + HOUR));
            if let Some(copy) = copy {
                event.insert("ical_raw".into(), Value::Text(copy));
                let id = &event["id"];
                for action in &mut waiting {
                    let Value::Text(payload) = &action["payload"] else {
                        unreachable!();
                    };
                    let mut payload: serde_json::Value = serde_json::from_str(payload).unwrap();
                    if Value::Integer(payload["eventId"].as_i64().unwrap()) == *id {
                        payload["occurrence"] = at("20270726T170000Z").into();
                        action.insert("payload".into(), Value::Text(payload.to_string()));
                    }
                }
            }
            if let Some(server) = server {
                event.insert("server_raw".into(), Value::Text(server));
            }
        }

        upgrade_to(&mut conn, WINDOWS_TIMES).unwrap();
        // A second time nothing is left to do.
        for _ in 0..2 {
            for (now, event) in rows(&conn, "calendar_events").iter().zip(&events) {
                assert_eq!(now, event);
            }
            assert_eq!(rows(&conn, "pending_actions"), waiting);
            crate::db::repo::calendar::reread_windows_times(&conn).unwrap();
        }
    }
}
