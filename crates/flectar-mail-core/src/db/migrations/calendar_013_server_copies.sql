-- The server's copy of an event while an edit of its series, written into
-- ical_raw already, waits to go up: what tells a change made on the server
-- meanwhile, such as a guest's answer, from the edit made here (#618).
ALTER TABLE calendar_events ADD COLUMN server_raw TEXT;
