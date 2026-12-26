CREATE TABLE spaces_new (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 account_id INTEGER NOT NULL REFERENCES connections(account_id) ON DELETE CASCADE,
 remote_id TEXT NOT NULL,
 name TEXT NOT NULL,
 protocol TEXT NOT NULL CHECK(protocol IN ('jmap','dav','onedrive')),
 state TEXT,
 last_synced_at INTEGER,
 UNIQUE(account_id, remote_id)
);
INSERT INTO spaces_new (id, account_id, remote_id, name, protocol, state, last_synced_at)
SELECT id, account_id, remote_id, name, protocol, state, last_synced_at FROM spaces;
DROP TABLE spaces;
ALTER TABLE spaces_new RENAME TO spaces;
