-- Changes to the contacts of JMAP accounts upload (RFC 9610 section 3.5),
-- as those of CardDAV address books do (see migration 13). A change waits
-- in its card until the server takes it: an edit, a deletion, or a new
-- contact, whose card has no `remote_id` or `card` yet. `revision` counts
-- them, so an upload clears only the changes it carried. A change the
-- server made meanwhile merges with the waiting one, or else waits beside
-- it for the user to choose: the server's card in `conflict_card` with its
-- vCard in `conflict_document`, or `conflict_deleted`. `refused` says why
-- the server refused the last upload, which each sync tries again. Every
-- card is listed again, so the photos the server keeps as blobs come in.

ALTER TABLE jmap_cards ADD COLUMN dirty INTEGER NOT NULL DEFAULT 0 CHECK (dirty IN (0, 1));
ALTER TABLE jmap_cards ADD COLUMN deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1));
ALTER TABLE jmap_cards ADD COLUMN revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jmap_cards ADD COLUMN conflict_card TEXT;
ALTER TABLE jmap_cards ADD COLUMN conflict_document TEXT;
ALTER TABLE jmap_cards ADD COLUMN conflict_deleted INTEGER NOT NULL DEFAULT 0
  CHECK (conflict_deleted IN (0, 1));
ALTER TABLE jmap_cards ADD COLUMN refused TEXT;
CREATE INDEX idx_jmap_cards_dirty ON jmap_cards(account_id) WHERE dirty = 1;

UPDATE jmap_contact_accounts SET card_state = NULL;

-- An entry whose deletion waits to upload stays hidden, as with CardDAV.
DROP VIEW contact_directory;
CREATE VIEW contact_directory AS
SELECT e.id, e.name, e.email, e.phone, e.company, e.job_title, e.website,
       e.birthday, e.postal_address, e.notes, e.tags, e.folded, e.is_favorite,
       1 AS is_managed,
       COALESCE(h.send_count, 0) AS send_count,
       COALESCE(h.recv_count, 0) AS recv_count,
       h.last_interacted
FROM contact_entries e
LEFT JOIN (
  SELECT contact_id, SUM(send_count) AS send_count, SUM(recv_count) AS recv_count,
         MAX(last_interacted) AS last_interacted
  FROM (
    SELECT DISTINCT v.contact_id, c.id, c.send_count, c.recv_count, c.last_interacted
    FROM contact_values v JOIN contacts c ON c.email = v.value
    WHERE v.kind = 'EMAIL'
  )
  GROUP BY contact_id
) h ON h.contact_id = e.id
WHERE NOT EXISTS (
  SELECT 1 FROM carddav_objects o
  WHERE o.entry_id = e.id AND o.deleted = 1
    AND o.conflict_vcard IS NULL AND o.conflict_deleted = 0
)
AND NOT EXISTS (
  SELECT 1 FROM jmap_cards j
  WHERE j.entry_id = e.id AND j.deleted = 1
    AND j.conflict_card IS NULL AND j.conflict_deleted = 0
)
UNION ALL
SELECT -c.id, COALESCE(c.name, ''), c.email, '', '', '', '', '', '', '', '',
       COALESCE(c.folded, c.email), 0, 0, c.send_count, c.recv_count, c.last_interacted
FROM contacts c
WHERE NOT EXISTS (
  SELECT 1 FROM contact_values v WHERE v.kind = 'EMAIL' AND v.value = c.email COLLATE NOCASE
);
