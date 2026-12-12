-- Exchange accounts sync their calendars over EWS, so 'ews' joins the
-- connection kinds. base_url holds the EWS endpoint and username the
-- Exchange sign-in name; each calendar's url is its EWS folder id.
--
-- SQLite cannot change a CHECK constraint in place, so the table is rebuilt
-- following SQLite's documented procedure, and everything created on it is
-- recreated below.

-- The triggers reading calendar_connections are dropped first: they are
-- recreated after the rename, and a trigger naming the table while it is
-- gone fails the next schema step.
DROP TRIGGER calendar_connection_account_insert;
DROP TRIGGER calendar_connection_account_update;
DROP TRIGGER calendar_connection_owner_immutable;

CREATE TABLE calendar_connections_new (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('google', 'generic', 'microsoft', 'ews')),
  base_url TEXT NOT NULL,
  username TEXT NOT NULL DEFAULT '',
  principal_url TEXT,
  home_set_url TEXT,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  last_error TEXT,
  auto_schedule INTEGER CHECK (auto_schedule IN (0, 1)),
  schedule_addresses TEXT,
  schedule_checked_at INTEGER
);

INSERT INTO calendar_connections_new (
  id, account_id, kind, base_url, username, principal_url, home_set_url,
  enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at
)
SELECT
  id, account_id, kind, base_url, username, principal_url, home_set_url,
  enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at
FROM calendar_connections;

DROP TABLE calendar_connections;
ALTER TABLE calendar_connections_new RENAME TO calendar_connections;

CREATE INDEX idx_calendar_connections_account ON calendar_connections(account_id);

CREATE UNIQUE INDEX idx_calendar_connections_provider
  ON calendar_connections(account_id, kind) WHERE kind <> 'generic';

-- As created by migration 002.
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
