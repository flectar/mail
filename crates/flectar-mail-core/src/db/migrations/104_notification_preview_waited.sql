-- A notification gives the message body a short moment to arrive so it can
-- show the first line under the subject. Keep that deadline separate from
-- not_before, which route waits and delivery retries use, so a matching body
-- can release the notification as soon as its body is cached.
ALTER TABLE notification_outbox ADD COLUMN preview_deadline INTEGER;
