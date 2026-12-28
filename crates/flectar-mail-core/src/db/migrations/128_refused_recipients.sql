-- The recipients that the mail server refused though it took the message, each
-- with the server's reason. `told` is 1 once the user closed the notice of them.
CREATE TABLE refused_recipients (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  recipient TEXT NOT NULL COLLATE NOCASE,
  reason TEXT NOT NULL,
  told INTEGER NOT NULL DEFAULT 0 CHECK (told IN (0, 1)),
  PRIMARY KEY (message_id, recipient)
) WITHOUT ROWID;
