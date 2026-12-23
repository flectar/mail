-- Launch asks which accounts own calendar rows, to remove those of an
-- account that is gone. No index held the account of every event, so the
-- answer took a read of every event, and of every kept calendar with it.
CREATE INDEX idx_events_account ON calendar_events(account_id);
CREATE INDEX idx_message_calendars_account ON message_calendars(account_id);

-- A month shows the events that start before its end and end after its
-- start. With the end beside the start, the events that ended before the
-- month are passed over in the index, not one row at a time.
DROP INDEX idx_calendar_starts;
CREATE INDEX idx_events_span ON calendar_events(starts_at, ends_at);

-- Every month shown reads the repeating events that started before its end,
-- and they are few among the events that did.
CREATE INDEX idx_events_repeating ON calendar_events(starts_at)
  WHERE rrule IS NOT NULL;

-- So does it read the occurrences that a server lists by themselves, each
-- of which names its series. Most events name none.
CREATE INDEX idx_events_series_occurrences
  ON calendar_events(calendar_id, series_master_id)
  WHERE series_master_id IS NOT NULL AND deleted = 0;
