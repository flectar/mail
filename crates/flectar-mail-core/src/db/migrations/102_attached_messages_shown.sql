-- A message sent as an attachment shows below the text of the mail it came
-- with, as one forwarded inside a mail does (#455, #257). A reply, a forward,
-- Edit as New and a draft take the body as it was written, without such
-- messages: `written_bodies` keeps that for a body that shows any, and goes
-- with the kept body.
CREATE TABLE written_bodies (
  message_id INTEGER PRIMARY KEY REFERENCES message_bodies(message_id) ON DELETE CASCADE,
  text_body TEXT,
  html_body TEXT
);

-- A file of a message that is one of the files goes where that message goes:
-- a forward carries it only inside that message.
ALTER TABLE attachments ADD COLUMN inside_message INTEGER NOT NULL DEFAULT 0;

-- Those listed already: the files numbered after a message, by its part, its
-- IMAP section or its Gmail part and a dot, and those of the message an
-- Outlook message file holds.
UPDATE attachments SET inside_message = 1
WHERE message_id IN (
    SELECT message_id FROM attachments
    WHERE lower(mime_type) IN ('message/rfc822', 'message/global'))
  AND EXISTS (
    SELECT 1 FROM attachments m
    WHERE m.message_id = attachments.message_id
      AND m.id <> attachments.id
      AND m.parent_id IS attachments.parent_id
      AND lower(m.mime_type) IN ('message/rfc822', 'message/global')
      AND (substr(attachments.part_id, 1, length(m.part_id) + 1) = m.part_id || '.'
           OR substr(attachments.imap_section, 1, length(m.imap_section) + 1)
              = m.imap_section || '.'));

-- Each kept body that carries a message is read again when it is next
-- opened: one sent as an attachment now shows, and what was written is kept.
-- A draft keeps what was written here.
INSERT OR IGNORE INTO bodies_to_read_again (message_id)
SELECT m.id
FROM messages m
WHERE m.body_state = 'cached'
  AND m.is_draft = 0
  AND m.id IN (
    SELECT message_id FROM attachments
    WHERE parent_id IS NULL
      AND lower(mime_type) IN ('message/rfc822', 'message/global'));
