-- A change to mail that Gmail refused was given up, yet stayed here (#1337).
-- Mail that Undo took out of Trash could show in its old folder while Gmail
-- still had it in Trash, where it is deleted after 30 days. The conversations
-- of the changes given up so far are read again once, as Gmail has them.
INSERT OR IGNORE INTO gmail_history_threads (account_id, thread_id)
SELECT m.account_id, m.gm_thrid
FROM pending_actions p
JOIN messages m ON m.id = p.message_id
JOIN accounts a ON a.id = m.account_id
WHERE p.state = 'failed'
  AND p.kind IN ('mark_read', 'mark_unread', 'star', 'unstar', 'add_label', 'remove_label',
                 'archive', 'unarchive', 'trash', 'spam', 'not_spam', 'move')
  AND a.mail_protocol = 'gmail'
  AND m.gm_thrid IS NOT NULL;
