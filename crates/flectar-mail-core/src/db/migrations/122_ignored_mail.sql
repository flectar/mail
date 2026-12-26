-- Conversations the user ignores, and messages whose replies they ignore.
-- New mail there arrives quietly (ignored_mail.rs). A choice names messages by
-- their Message-IDs, so it outlives them: a reply to mail that was deleted
-- for good is still ignored.
CREATE TABLE ignored_mail (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  -- The message whose replies are ignored. NULL for a conversation.
  replies_to TEXT
);
CREATE INDEX idx_ignored_mail_account ON ignored_mail(account_id);
CREATE UNIQUE INDEX idx_ignored_mail_replies ON ignored_mail(account_id, replies_to)
  WHERE replies_to IS NOT NULL;

-- The messages that belong to a choice, those that arrived since too. Mail
-- that answers one of them does as well.
CREATE TABLE ignored_message_ids (
  choice_id INTEGER NOT NULL REFERENCES ignored_mail(id) ON DELETE CASCADE,
  message_id TEXT NOT NULL,
  PRIMARY KEY (choice_id, message_id)
) WITHOUT ROWID;
CREATE INDEX idx_ignored_message_ids_message ON ignored_message_ids(message_id);

-- The messages that had the keyword $muted or $followed (RFC 9979) when the
-- mail server last told of their keywords.
CREATE TABLE mute_keywords (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  muted INTEGER NOT NULL,
  followed INTEGER NOT NULL,
  -- What the server called the message then. A copy under another name may
  -- have lost its keywords on the way there.
  place TEXT NOT NULL
);
