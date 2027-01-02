-- The CalDAV connection the account's JMAP calendars gave way to. One that
-- has the same events without signing in as the account does stands for them
-- only while it is this one, as no other was compared with them.
ALTER TABLE jmap_calendar_offers ADD COLUMN gave_way_to INTEGER
  REFERENCES calendar_connections(id) ON DELETE SET NULL;
