-- How the text of a message was read that didn't say for sure which encoding
-- it is in (#883). Most messages have no row.
CREATE TABLE text_readings (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  -- "Repair text encoding" may show it another way.
  repairable INTEGER NOT NULL DEFAULT 0,
  -- 1 when its text is stored as a repair reads it, 0 when the user took that
  -- back, and NULL when nobody asked for this copy of it.
  repaired INTEGER,
  -- Its subject and its names were read here from the message itself, so
  -- they stay when its server lists them again.
  own_header INTEGER NOT NULL DEFAULT 0,
  -- Its header as it came, kept until its text says which encoding both
  -- are in.
  header BLOB
);

-- The messages the user had repaired, by their Message-ID. One that a server
-- hands over anew, after a move or when its folder is read from the start, is
-- another message here. One without a Message-ID isn't known again, and reads
-- as it came then.
CREATE TABLE text_repairs (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  original_message_id TEXT NOT NULL,
  PRIMARY KEY (account_id, original_message_id)
) WITHOUT ROWID;

-- Mail stored before this was kept, below this message. Nobody looked at the
-- encoding of its text, and it stays as it is until the user asks.
CREATE TABLE text_readings_kept_from (
  below INTEGER NOT NULL
);

INSERT INTO text_readings_kept_from (below)
SELECT id + 1 FROM messages ORDER BY id DESC LIMIT 1;
