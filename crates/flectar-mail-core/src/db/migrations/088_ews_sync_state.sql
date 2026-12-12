-- Exchange accounts keep their EWS bookkeeping beside the mail: the server's
-- sync state per folder, which local folder each EWS folder stands for, and
-- which local message each EWS item became.

-- One sync state per account and folder; folder_id 0 is the folder hierarchy.
CREATE TABLE ews_sync_state (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  folder_id INTEGER NOT NULL DEFAULT 0,
  sync_state TEXT NOT NULL,
  PRIMARY KEY (account_id, folder_id)
);

-- The EWS folder each local folder stands for.
CREATE TABLE ews_folders (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  ews_id TEXT NOT NULL,
  folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
  PRIMARY KEY (account_id, ews_id)
);

-- The EWS item each local message came from, so changes to it find the
-- message.
CREATE TABLE ews_items (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
  item_id TEXT NOT NULL,
  message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
  PRIMARY KEY (account_id, folder_id, item_id)
);
