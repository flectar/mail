-- The calendars a JMAP account's server offers (draft-ietf-jmap-calendars),
-- kept whether they sync here or not: while a CalDAV server on its site
-- syncs them for the same user, the JMAP connection gives way, and Settings
-- offers to switch to it. `carried` holds what a switch kept of the CalDAV
-- server's calendars (their names, colors, whether they showed and which
-- was the default), for the server's calendars of the same names to take
-- when they first arrive.
CREATE TABLE jmap_calendar_offers (
  account_id INTEGER PRIMARY KEY,
  base_url TEXT NOT NULL,
  remote_account_id TEXT NOT NULL,
  carried TEXT
);

-- An event of a CalDAV server that a switch to the JMAP connection left,
-- kept with its id until the connection's first listing finds it by its
-- UID. One the listing doesn't find goes, as the server no longer has it,
-- and so does one the connection leaves behind.
ALTER TABLE calendar_events ADD COLUMN switched_to INTEGER
  REFERENCES calendar_connections(id) ON DELETE CASCADE;
