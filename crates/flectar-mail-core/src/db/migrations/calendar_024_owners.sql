-- Calendars that people whose mailbox isn't open here share with a JMAP
-- account (#1294). Each of them is a connection of its own, in the account
-- they are shared with, and names the person or team: NULL names mark what
-- is the account's own.
--
-- Theirs come and go by themselves. AUTOINCREMENT keeps the ids of those that
-- are gone, and of their calendars, from being reused while a sync or the
-- event editor may still refer to them.
CREATE TABLE calendar_connections_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL,
  kind TEXT NOT NULL
    CHECK (kind IN ('google', 'generic', 'microsoft', 'jmap', 'exchange', 'subscription')),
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
  owner_name TEXT,
  owner_address TEXT,
  CHECK ((kind = 'jmap') = (remote_account_id IS NOT NULL)),
  CHECK (kind <> 'subscription' OR account_id = 0)
);

INSERT INTO calendar_connections_new (
  id, account_id, kind, base_url, username, principal_url, home_set_url,
  enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at,
  remote_account_id, calendar_state, event_state
)
SELECT id, account_id, kind, base_url, username, principal_url, home_set_url,
       enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at,
       remote_account_id, calendar_state, event_state
FROM calendar_connections;

-- A JMAP server names the calendars of each account by ids of their own,
-- so two people's may read the same, and an address is one calendar's only
-- within its connection.
CREATE TABLE calendars_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL,
  connection_id INTEGER NOT NULL REFERENCES calendar_connections(id),
  url TEXT NOT NULL,
  display_name TEXT,
  color TEXT,
  ctag TEXT,
  sync_token TEXT,
  read_only INTEGER NOT NULL DEFAULT 0 CHECK (read_only IN (0, 1)),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  last_synced_at INTEGER,
  shared_in INTEGER NOT NULL DEFAULT 0,
  own_color TEXT,
  UNIQUE (connection_id, url)
);

INSERT INTO calendars_new (
  id, account_id, connection_id, url, display_name, color, ctag, sync_token,
  read_only, enabled, is_default, last_synced_at, shared_in, own_color
)
SELECT id, account_id, connection_id, url, display_name, color, ctag, sync_token,
       read_only, enabled, is_default, last_synced_at, shared_in, own_color
FROM calendars;

-- Renaming the new tables re-checks every trigger, and one reading a
-- dropped table would fail that check, so those over either are recreated
-- below as they were.
DROP TRIGGER calendar_event_account_insert;
DROP TRIGGER calendar_event_account_update;
DROP TABLE calendars;
DROP TABLE calendar_connections;
ALTER TABLE calendar_connections_new RENAME TO calendar_connections;
ALTER TABLE calendars_new RENAME TO calendars;

CREATE INDEX idx_calendar_connections_account ON calendar_connections(account_id);
-- Provider calendars sign in with the account's own tokens or password, so
-- each exists once per account, and those of others once per owner.
CREATE UNIQUE INDEX idx_calendar_connections_provider
  ON calendar_connections(account_id, kind)
  WHERE kind NOT IN ('generic', 'subscription') AND owner_name IS NULL;
CREATE UNIQUE INDEX idx_calendar_connections_owner
  ON calendar_connections(account_id, remote_account_id)
  WHERE owner_name IS NOT NULL;
CREATE UNIQUE INDEX idx_calendars_one_default
  ON calendars(account_id) WHERE is_default = 1;
-- A web address is the same calendar in every connection, and one of the
-- account's connections syncs it.
CREATE UNIQUE INDEX idx_calendars_address
  ON calendars(account_id, url) WHERE url GLOB '*://*';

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

-- How often the user changed others' calendars from this device, so that
-- what their server said before such a change isn't taken for newer.
ALTER TABLE jmap_calendar_offers
  ADD COLUMN others_changed INTEGER NOT NULL DEFAULT 0;
