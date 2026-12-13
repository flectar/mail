-- A notification may be shown before its message body has been fetched. Once
-- the body (and with it the snippet) arrives, the host raises the same
-- notification again with the preview. Remember that this update was sent so
-- it happens once per notification.
ALTER TABLE notification_outbox ADD COLUMN preview_delivered INTEGER NOT NULL DEFAULT 0;
