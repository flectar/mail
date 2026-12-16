-- For a message the Inbox's scan for new mail left to the ledger, the first
-- UID that arrived while the account was followed. Fetched again, the message
-- is sorted by the rules and may notify, as the scan would have done (#995).
ALTER TABLE sync_failures ADD COLUMN notify_min_uid INTEGER;
