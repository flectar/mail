-- Outlook sends a message's files inside one winmail.dat (TNEF) when its
-- sender writes in Rich Text (#257). The files inside an attachment like it
-- are attachments of their own, under it: `parent_id` is the attachment that
-- holds one, and `part_id` its place there. `unpacked` is 1 once an
-- attachment's files show in its place, 0 when it couldn't be read and shows
-- as itself, and NULL before it's read. Deleting an attachment deletes the
-- files inside it, which the index finds.
ALTER TABLE attachments ADD COLUMN parent_id INTEGER
  REFERENCES attachments(id) ON DELETE CASCADE;
ALTER TABLE attachments ADD COLUMN unpacked INTEGER;
CREATE INDEX idx_attachments_parent ON attachments(parent_id)
  WHERE parent_id IS NOT NULL;
