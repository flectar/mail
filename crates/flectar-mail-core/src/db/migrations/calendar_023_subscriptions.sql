-- Calendars published on the web as a file that the user subscribed to
-- (#258). Each is a connection of the `subscription` kind, which belongs to
-- this device (account 0) and holds one read-only calendar. Whoever has its
-- address can read the calendar, so the address is in the credential store
-- alone. The calendar keeps the file's ETag as its `ctag` and its
-- Last-Modified as its `sync_token`.

CREATE TABLE calendar_connections_new (
  id INTEGER PRIMARY KEY,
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
  ON calendar_connections(account_id, kind) WHERE kind NOT IN ('generic', 'subscription');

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

CREATE TABLE calendar_subscriptions (
  connection_id INTEGER PRIMARY KEY
    REFERENCES calendar_connections(id) ON DELETE CASCADE,
  -- Names its address in the credential store. It is random, as the number of
  -- a connection that is gone may come again, and a calendar in a restored
  -- backup must not find the address of another there.
  address_key INTEGER NOT NULL UNIQUE,
  -- The address comes from a link, so it may only lead to the public
  -- internet.
  public_only INTEGER NOT NULL DEFAULT 0 CHECK (public_only IN (0, 1)),
  -- How long the file is left before it is asked for again.
  refresh_ms INTEGER NOT NULL,
  next_check_at INTEGER NOT NULL,
  -- Until when its server asked to be left alone, whoever asks.
  not_before INTEGER NOT NULL DEFAULT 0,
  -- How many times in a row the file could not be read.
  failures INTEGER NOT NULL DEFAULT 0,
  -- Whether the reminders in the file show, which starts as no.
  reminders INTEGER NOT NULL DEFAULT 0 CHECK (reminders IN (0, 1))
);
