-- Where a JMAP account's Session was read last, and how the account signed in
-- there, so that a start asks for it at once (see `jmap::client::Known`).
-- `session_of` is the server address and the login both are for.
ALTER TABLE jmap_sync_state ADD COLUMN session_of TEXT;
ALTER TABLE jmap_sync_state ADD COLUMN session_base TEXT;
ALTER TABLE jmap_sync_state ADD COLUMN session_url TEXT;
ALTER TABLE jmap_sync_state ADD COLUMN session_scheme TEXT;
ALTER TABLE jmap_sync_state ADD COLUMN session_found_at INTEGER;
