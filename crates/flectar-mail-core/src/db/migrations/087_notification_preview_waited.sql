-- A notification gives the message body a short moment to arrive so it can
-- show the first line under the subject. Remember that it already waited, so
-- a slow or offline fetch does not postpone it forever.
ALTER TABLE notification_outbox ADD COLUMN preview_waited INTEGER NOT NULL DEFAULT 0;
