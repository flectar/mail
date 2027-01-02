-- Events whose times Outlook gave with a `Z` were left out (#2235), and the
-- delta link has moved past them. Outlook calendars sync again from the
-- start, so that these events come in.
UPDATE calendars SET sync_token = NULL
WHERE connection_id IN (SELECT id FROM calendar_connections WHERE kind = 'microsoft');
