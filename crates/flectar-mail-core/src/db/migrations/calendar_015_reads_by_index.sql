-- Launch asks which accounts own calendar rows, to remove those of an
-- account that is gone. No index held the account of every event, so the
-- answer took a read of every event, and of every kept calendar with it.
CREATE INDEX idx_events_account ON calendar_events(account_id);
CREATE INDEX idx_message_calendars_account ON message_calendars(account_id);
