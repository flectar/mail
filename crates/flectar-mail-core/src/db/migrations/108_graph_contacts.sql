-- A single contacts connection per account. Graph shares the address books,
-- vCards and pending changes, but has its own transport and folder cursor.
CREATE TABLE contacts_config_new (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  base_url TEXT NOT NULL,
  username TEXT NOT NULL,
  principal_url TEXT,
  home_set_url TEXT NOT NULL,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  last_error TEXT,
  kind TEXT NOT NULL DEFAULT 'generic' CHECK (kind IN ('generic', 'google', 'microsoft')),
  graph_generation TEXT,
  graph_folder_delta TEXT
);
INSERT INTO contacts_config_new
  (account_id, base_url, username, principal_url, home_set_url, enabled, last_error, kind)
  SELECT account_id, base_url, username, principal_url, home_set_url, enabled, last_error, kind
  FROM carddav_config;
DROP TABLE carddav_config;
ALTER TABLE contacts_config_new RENAME TO carddav_config;

-- Graph assigns the id on POST. Track an outstanding request across an
-- interrupted sync, including edits made while waiting for the response.
ALTER TABLE carddav_objects ADD COLUMN graph_create_id TEXT;
ALTER TABLE carddav_objects ADD COLUMN graph_create_revision INTEGER;
ALTER TABLE carddav_objects ADD COLUMN graph_refused TEXT;
ALTER TABLE carddav_addressbooks ADD COLUMN graph_folder_id TEXT;
