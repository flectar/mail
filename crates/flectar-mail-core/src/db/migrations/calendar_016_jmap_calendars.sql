-- Calendars of JMAP accounts (draft-ietf-jmap-calendars). The account's
-- server is a connection of the `jmap` kind, which signs in as the
-- account's mail does. It keeps where the calendars are on the server,
-- which may be another account than the mail, and how far their sync got:
-- the states of the Calendar and CalendarEvent objects (RFC 8620 section
-- 5.1). Only that kind has a remote account.

CREATE TABLE calendar_connections_new (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('google', 'generic', 'microsoft', 'jmap')),
  base_url TEXT NOT NULL,
  username TEXT NOT NULL DEFAULT '',
  principal_url TEXT,
  home_set_url TEXT,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  last_error TEXT,
  auto_schedule INTEGER CHECK (auto_schedule IN (0, 1)),
  schedule_addresses TEXT,
  schedule_checked_at INTEGER,
  remote_account_id TEXT,
  calendar_state TEXT,
  event_state TEXT,
  CHECK ((kind = 'jmap') = (remote_account_id IS NOT NULL))
);

INSERT INTO calendar_connections_new (
  id, account_id, kind, base_url, username, principal_url, home_set_url,
  enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at
)
SELECT id, account_id, kind, base_url, username, principal_url, home_set_url,
       enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at
FROM calendar_connections;

-- Renaming the new table re-checks every trigger, and one reading the
-- dropped table would fail that check, so the collection triggers over
-- calendar_connections are recreated below as migration 2 made them.
DROP TRIGGER calendar_connection_account_insert;
DROP TRIGGER calendar_connection_account_update;
DROP TABLE calendar_connections;
ALTER TABLE calendar_connections_new RENAME TO calendar_connections;

CREATE INDEX idx_calendar_connections_account ON calendar_connections(account_id);
-- Provider calendars sign in with the account's own tokens or password, so
-- each exists once per account.
CREATE UNIQUE INDEX idx_calendar_connections_provider
  ON calendar_connections(account_id, kind) WHERE kind <> 'generic';

CREATE TRIGGER calendar_connection_account_insert
BEFORE INSERT ON calendars
WHEN NOT EXISTS (
  SELECT 1 FROM calendar_connections
  WHERE id = NEW.connection_id AND account_id = NEW.account_id
)
BEGIN
  SELECT RAISE(ABORT, 'calendar connection account mismatch');
END;
CREATE TRIGGER calendar_connection_account_update
BEFORE UPDATE OF connection_id, account_id ON calendars
WHEN NOT EXISTS (
  SELECT 1 FROM calendar_connections
  WHERE id = NEW.connection_id AND account_id = NEW.account_id
)
BEGIN
  SELECT RAISE(ABORT, 'calendar connection account mismatch');
END;
CREATE TRIGGER calendar_connection_owner_immutable
BEFORE UPDATE OF account_id ON calendar_connections
WHEN NEW.account_id != OLD.account_id AND EXISTS (
  SELECT 1 FROM calendars WHERE connection_id = OLD.id
)
BEGIN
  SELECT RAISE(ABORT, 'calendar connection owner has calendars');
END;

-- Every calendar of the account on the server, as the server last sent it
-- (`object`, a Calendar object). Those the user subscribed to are calendars
-- here, whose `url` is the calendar's id. The others still give the events
-- in them their default alerts.
CREATE TABLE jmap_calendars (
  connection_id INTEGER NOT NULL
    REFERENCES calendar_connections(id) ON DELETE CASCADE,
  remote_id TEXT NOT NULL,
  object TEXT NOT NULL,
  UNIQUE (connection_id, remote_id)
);

-- Every event in a calendar the user subscribed to, as the server last
-- sent it (`object`, a CalendarEvent object), with what its sync reads of
-- it: its UID and recurrence id, the ids of its calendars (a JSON list),
-- whether it takes its calendars' default alerts, and the iCalendar it
-- converts to with those, which it lacks when it can't be converted. The
-- events of one UID whose first calendar is the same show as one event
-- there, as a CalDAV resource would: a series, or occurrences of one the
-- user was invited to without it.
CREATE TABLE jmap_calendar_events (
  connection_id INTEGER NOT NULL
    REFERENCES calendar_connections(id) ON DELETE CASCADE,
  remote_id TEXT NOT NULL,
  uid TEXT NOT NULL,
  recurrence_id TEXT,
  calendar_ids TEXT NOT NULL,
  default_alerts INTEGER NOT NULL DEFAULT 0 CHECK (default_alerts IN (0, 1)),
  object TEXT NOT NULL,
  ical TEXT,
  UNIQUE (connection_id, remote_id)
);
CREATE INDEX idx_jmap_calendar_events_uid ON jmap_calendar_events(connection_id, uid);
