-- What became of the reminder of each occurrence (#591): when the alarm it
-- last told of went off, and whether it was shown, snoozed, dismissed or
-- taken back. An occurrence of a repeating event goes by the start the
-- series gives it; 0 stands for an event that doesn't repeat. Rows outlive
-- their events, so that a reminder still on screen can be taken back, and
-- go once their occurrence is over.
CREATE TABLE calendar_reminders (
  event_id INTEGER NOT NULL,
  occurrence INTEGER NOT NULL,
  account_id INTEGER NOT NULL,
  due_at INTEGER NOT NULL,
  ends_at INTEGER NOT NULL,
  shown_at INTEGER,
  -- When it shows again: snoozed, repeating, or not shown yet.
  next_at INTEGER,
  dismissed_at INTEGER,
  withdrawn_at INTEGER,
  PRIMARY KEY (event_id, occurrence)
) WITHOUT ROWID;

-- The one reminder Microsoft Graph gives an event, in minutes before it
-- starts. Outlook calendars sync again from the start, so that the events
-- they hold learn theirs.
ALTER TABLE calendar_events ADD COLUMN reminder_minutes INTEGER;
UPDATE calendars SET sync_token = NULL
WHERE connection_id IN (SELECT id FROM calendar_connections WHERE kind = 'microsoft');

-- The reminders before these kept one time per event, and nothing showed
-- them.
ALTER TABLE calendar_events DROP COLUMN notified_at;
