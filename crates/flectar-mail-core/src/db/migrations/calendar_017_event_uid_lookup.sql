-- An invitation finds its event by the account and the UID, and so do the
-- answers to the user's meetings and the events pulled from a server. Only
-- the events linked to a mail held both in an index, so each lookup read
-- every event of the account.
CREATE INDEX idx_events_account_uid ON calendar_events(account_id, ical_uid);
