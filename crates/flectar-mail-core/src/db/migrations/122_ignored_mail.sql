-- Conversations the user ignores, and messages whose replies they ignore.
-- New mail there arrives read (ignored_mail.rs).
CREATE TABLE ignored_threads (
  thread_id INTEGER PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE
);
CREATE TABLE ignored_replies (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE
);
