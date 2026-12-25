-- What the account's server says against the sender of a message, as JSON
-- (`models::SenderDoubt`), for the line above it. NULL where the header of
-- an older message was read and says nothing against it. The column
-- `messages.sender_verification` only says who is confirmed.
CREATE TABLE sender_doubts (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  doubt TEXT
);
