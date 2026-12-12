-- Re-read Outlook's categories and rich descriptions for events imported
-- before the complete editor. Keep rows and pending changes during the pull.
UPDATE calendars SET sync_token = NULL
WHERE connection_id IN (SELECT id FROM calendar_connections WHERE kind = 'microsoft');

-- Category suggestions read only a bounded tail of the selected calendar.
CREATE INDEX idx_event_category_suggestions
ON calendar_events(account_id, calendar_id, id DESC)
WHERE deleted = 0 AND ical_raw IS NOT NULL;
