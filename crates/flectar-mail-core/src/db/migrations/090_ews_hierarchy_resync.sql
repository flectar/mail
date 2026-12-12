-- The folder list now follows the Exchange tree and leaves out the folders
-- that hold no mail. Forget the hierarchy state once, so the next sync lists
-- every folder again: parents come with it, and folders the mailbox no
-- longer has are let go of.
DELETE FROM ews_sync_state WHERE folder_id = 0;
