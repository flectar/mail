-- Exchange mail sync (#809). Exchange Web Services name folders and items by
-- ids of their own, and tell each folder's changes since a sync state.

-- The folders under the root of those the user sees, mail or not, as the
-- server's folder tree has them. The account's folders are those that hold
-- mail, aren't hidden, and are under the root through such folders.
CREATE TABLE ews_folders (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  ews_id TEXT NOT NULL,
  parent_id TEXT,
  name TEXT NOT NULL DEFAULT '',
  mail INTEGER NOT NULL DEFAULT 0 CHECK (mail IN (0, 1)),
  hidden INTEGER NOT NULL DEFAULT 0 CHECK (hidden IN (0, 1)),
  PRIMARY KEY (account_id, ews_id)
) WITHOUT ROWID;

-- Where the folder tree's changes were read up to.
CREATE TABLE ews_sync_state (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  folder_state TEXT
);

ALTER TABLE folders ADD COLUMN ews_id TEXT;
-- Where the folder's item changes were read up to.
ALTER TABLE folders ADD COLUMN ews_item_state TEXT;
-- 1 while a listing of every item in the folder runs, which ends by removing
-- the messages it didn't meet.
ALTER TABLE folders ADD COLUMN ews_listing INTEGER NOT NULL DEFAULT 0
  CHECK (ews_listing IN (0, 1));
-- The receipt time from which the folder's listing downloaded mail, as the
-- account's mail history said then; NULL for all of it.
ALTER TABLE folders ADD COLUMN ews_history_from INTEGER;
CREATE UNIQUE INDEX idx_folders_ews_id
  ON folders(account_id, ews_id) WHERE ews_id IS NOT NULL;

ALTER TABLE messages ADD COLUMN ews_id TEXT;
-- 1 for a message its folder's running listing hasn't met yet.
ALTER TABLE messages ADD COLUMN ews_unlisted INTEGER NOT NULL DEFAULT 0
  CHECK (ews_unlisted IN (0, 1));
CREATE UNIQUE INDEX idx_messages_ews_id
  ON messages(account_id, ews_id) WHERE ews_id IS NOT NULL;
-- Newest-first queue of the Exchange messages whose bodies download ahead of
-- time (#253), as idx_messages_gmail_pending_body is Gmail's.
CREATE INDEX idx_messages_ews_pending_body
  ON messages(account_id, date DESC, id DESC)
  WHERE ews_id IS NOT NULL AND body_state = 'none';
