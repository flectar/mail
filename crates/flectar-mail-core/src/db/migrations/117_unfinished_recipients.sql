-- What was typed as a recipient of a draft and is no address yet, such as a
-- name. It stays apart from the addresses the draft goes to, so it can show
-- again in the composer and never goes out as one.
CREATE TABLE unfinished_recipients (
  draft_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  to_json TEXT NOT NULL,
  cc_json TEXT NOT NULL,
  bcc_json TEXT NOT NULL
);
