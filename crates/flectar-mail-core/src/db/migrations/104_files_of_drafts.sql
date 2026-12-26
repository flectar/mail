-- The conversation list reads the files of drafts from `draft_attachments`.
-- This index has only the drafts, thus the list reads no other message of a
-- conversation to find them.
CREATE INDEX idx_messages_drafts ON messages(thread_id) WHERE is_draft = 1;

-- The Gmail sync of an older version cleared the paperclip of a draft, and
-- the recounts of 083 and 089 leave drafts out. Set it for each draft with
-- files: the files that the composer staged, or the files that sync stored,
-- by the rule of 083. A JMAP draft whose files describe a version that it no
-- longer is keeps its paperclip, as in 083. Then count the files of the
-- conversations with drafts again.
UPDATE messages SET has_attachments = 1
WHERE is_draft = 1 AND has_attachments = 0
  AND (EXISTS (SELECT 1 FROM draft_attachments d WHERE d.draft_id = messages.id)
       OR ((jmap_blob_id IS NULL OR jmap_attachments_blob_id IS jmap_blob_id
            OR body_state = 'cached')
           AND EXISTS (
             SELECT 1 FROM attachments a
             WHERE a.message_id = messages.id AND COALESCE(a.unpacked, 0) = 0
               AND NOT (a.is_inline = 1 AND COALESCE(a.content_id, '') <> ''
                        AND COALESCE(a.mime_type, '') LIKE 'image/%'))));
UPDATE threads SET attachment_count = (
  SELECT COUNT(*) FROM messages m
  WHERE m.thread_id = threads.id AND m.has_attachments = 1)
WHERE id IN (SELECT thread_id FROM messages WHERE is_draft = 1)
  AND attachment_count IS NOT (
    SELECT COUNT(*) FROM messages m
    WHERE m.thread_id = threads.id AND m.has_attachments = 1);
