-- Events from Outlook were kept without their own time zone (#2220), and the
-- delta link has moved past them. Outlook calendars sync again from the
-- start, so that the details of these events have it too.
UPDATE calendars SET sync_token = NULL
WHERE connection_id IN (SELECT id FROM calendar_connections WHERE kind = 'microsoft');
