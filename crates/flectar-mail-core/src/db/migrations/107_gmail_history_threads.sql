-- The conversations a page of Gmail's history names, still to be read (#897).
-- They are listed as the page is read, and the history's cursor moves past it
-- in the same step. Each leaves once it is stored, so a sync that stops
-- partway, as when Gmail asks to wait, goes on with the rest instead of
-- reading the whole page again. `added` holds, as a JSON array, the messages
-- the history added to the conversation: new mail, which rules sort.
CREATE TABLE gmail_history_threads (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  thread_id TEXT NOT NULL,
  added TEXT NOT NULL DEFAULT '[]',
  PRIMARY KEY (account_id, thread_id)
) WITHOUT ROWID;
