-- Mail in a JMAP account's Scheduled mailbox waits to go out. Sync now keeps
-- it as a draft, as it keeps one in Drafts, whether or not the server left
-- it the $draft keyword, and makes Scheduled its home ahead of any other
-- mailbox but Inbox and Drafts. What sync stored before stays as it was
-- until the message changes on the server, so the Scheduled view would miss
-- it or show it as received mail. This step stores it as sync now would, and
-- recounts its conversation's unread mail, which leaves drafts out.
UPDATE messages SET folder_id = (
    SELECT f.id FROM message_folders mf
    JOIN folders f ON f.id = mf.folder_id
    WHERE mf.message_id = messages.id AND f.role = 'scheduled'
    LIMIT 1
)
WHERE EXISTS (
    SELECT 1 FROM message_folders mf
    JOIN folders f ON f.id = mf.folder_id
    WHERE mf.message_id = messages.id AND f.role = 'scheduled'
)
AND NOT EXISTS (
    SELECT 1 FROM folders home
    WHERE home.id = messages.folder_id
      AND home.role IN ('inbox', 'drafts', 'scheduled')
);

UPDATE messages SET is_draft = 1
WHERE is_draft = 0
  AND folder_id IN (SELECT id FROM folders WHERE role = 'scheduled');

UPDATE threads SET unread_count = (
    SELECT COUNT(*) FROM messages m
    WHERE m.thread_id = threads.id AND m.is_read = 0 AND m.is_draft = 0
)
WHERE id IN (
    SELECT m.thread_id FROM messages m
    JOIN folders f ON f.id = m.folder_id
    WHERE f.role = 'scheduled'
);
