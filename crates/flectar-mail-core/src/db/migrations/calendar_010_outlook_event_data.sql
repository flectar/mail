-- The fields of an event edited here that its calendar's server doesn't have
-- yet, as bits (see `repo::calendar::EditedFields`). An update to Outlook
-- sends only those, so what Outlook keeps of the rest stays as it is. An edit
-- still waiting to go up sends every field, as it did before.
ALTER TABLE calendar_events ADD COLUMN edited_fields INTEGER NOT NULL DEFAULT 0;
UPDATE calendar_events SET edited_fields = 63 WHERE dirty = 1 AND deleted = 0;

-- Outlook calendars sync again from the start, so that the events they hold
-- get their whole description, which was cut short at 255 characters.
UPDATE calendars SET sync_token = NULL
WHERE connection_id IN (SELECT id FROM calendar_connections WHERE kind = 'microsoft');
