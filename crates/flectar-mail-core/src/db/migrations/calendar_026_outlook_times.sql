-- Outlook calendars sync again from the start: events whose times Graph ended
-- in a `Z` were left out (#2235), and a delta link names only what changed
-- since. Rows and pending changes stay during the pull.
UPDATE calendars SET sync_token = NULL
WHERE connection_id IN (SELECT id FROM calendar_connections WHERE kind = 'microsoft');
