-- Files of the message a draft forwards that weren't here yet when it was
-- saved. The draft stays on this device and isn't sent while it lacks them.
CREATE TABLE draft_missing_files (
  draft_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  files_json TEXT NOT NULL
);
