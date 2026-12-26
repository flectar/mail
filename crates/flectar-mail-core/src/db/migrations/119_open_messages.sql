-- Messages being written, as they were a moment ago. A save, a send and a
-- discard take a message out again, so what is here at the start was being
-- written when the app ended, and becomes a draft. One without changes since
-- a save that left it open has the draft it is in, `saved_as`, instead.
-- `settled` says it was written to stay, when the person paused: a commit
-- that changes nothing isn't synced, so writing the same again has to change
-- something.
CREATE TABLE open_messages (
  key TEXT PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  message_json TEXT,
  saved_as INTEGER,
  settled INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX idx_open_messages_account ON open_messages(account_id);

-- What doesn't change while a message is written, such as its pictures and
-- the message it answers, each written once. `name` stands for it in the text.
CREATE TABLE open_message_parts (
  key TEXT NOT NULL,
  name TEXT NOT NULL,
  content TEXT NOT NULL,
  PRIMARY KEY (key, name)
);
