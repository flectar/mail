-- Graph leaves `isAllDay` out of the occurrences of a series, and they were
-- kept as timed events (#2238). Outlook calendars sync again from the start,
-- so that the occurrences they hold take it from their series.
UPDATE calendars SET sync_token = NULL
WHERE connection_id IN (SELECT id FROM calendar_connections WHERE kind = 'microsoft');
