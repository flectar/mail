-- An Outlook message file (.msg) holds a message, which the reader shows
-- below the text of the mail it came with once the file is read, as it shows
-- a message forwarded inside one (#257). `message` is what it shows, as JSON,
-- its HTML sanitized as a body's is, and `text` its text as the body would
-- say it, which search reads. Deleting the file deletes it.
CREATE TABLE attachment_messages (
  attachment_id INTEGER PRIMARY KEY REFERENCES attachments(id) ON DELETE CASCADE,
  message TEXT NOT NULL,
  text TEXT NOT NULL
);
