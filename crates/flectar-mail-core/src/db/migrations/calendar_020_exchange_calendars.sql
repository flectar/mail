-- Calendars of Exchange accounts (#809). The account's mailbox is a
-- connection of the `exchange` kind, which signs in as the account's mail
-- does, over Exchange Web Services. Its calendars are the mailbox's
-- calendar folders, whose `url` is the folder's id, and each keeps how far
-- its sync got in `sync_token`, the folder's sync state.

CREATE TABLE calendar_connections_new (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL,
  kind TEXT NOT NULL
    CHECK (kind IN ('google', 'generic', 'microsoft', 'jmap', 'exchange')),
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
  enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at,
  remote_account_id, calendar_state, event_state
)
SELECT id, account_id, kind, base_url, username, principal_url, home_set_url,
       enabled, last_error, auto_schedule, schedule_addresses, schedule_checked_at,
       remote_account_id, calendar_state, event_state
FROM calendar_connections;

-- Renaming the new table re-checks every trigger, and one reading the
-- dropped table would fail that check, so the collection triggers over
-- calendar_connections are recreated below as migration 16 made them.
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
