-- Whether the user may change the events of a calendar and not take any out,
-- as its CalDAV server says (RFC 3744 section 3.10). It says so at each check.
ALTER TABLE calendars ADD COLUMN keeps_events INTEGER NOT NULL DEFAULT 0
  CHECK (keeps_events IN (0, 1));
