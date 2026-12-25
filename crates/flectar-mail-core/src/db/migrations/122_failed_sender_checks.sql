-- The checks of its sender that a message failed, as JSON
-- (`models::FailedChecks`), when the account's server reports them.
CREATE TABLE failed_sender_checks (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  checks TEXT NOT NULL
);
