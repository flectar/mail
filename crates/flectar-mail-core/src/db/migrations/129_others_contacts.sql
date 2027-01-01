-- Address books that people whose mailbox isn't open here share with a JMAP
-- account (#1294). Each of them has a row here beside the account's own, and
-- names the person or team: NULL names mark what is the account's own.
-- `remote_name` is what the server calls their account, which is in the
-- CardDAV addresses of their address books too, and the contacts kept from
-- them on this device go by it. A shared mailbox has it for its own, which
-- are someone else's as well. The account's own row counts in
-- `others_changed` how often the user changed others' address books from
-- this device, so that what their server said before isn't taken for newer,
-- and has in `carried` those that showed over CardDAV before a switch.
--
-- Theirs come and go by themselves. AUTOINCREMENT keeps the ids of those that
-- are gone, and of their cards, from being reused while a sync or the contact
-- form may still refer to them.
CREATE TABLE jmap_contact_accounts_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  remote_account_id TEXT NOT NULL,
  book_state TEXT,
  card_state TEXT,
  available INTEGER NOT NULL DEFAULT 1 CHECK (available IN (0, 1)),
  last_error TEXT,
  last_synced_at INTEGER,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  owner_name TEXT,
  owner_address TEXT,
  remote_name TEXT,
  others_changed INTEGER NOT NULL DEFAULT 0,
  carried TEXT
);

INSERT INTO jmap_contact_accounts_new (
  account_id, remote_account_id, book_state, card_state, available, last_error,
  last_synced_at, enabled
)
SELECT account_id, remote_account_id, book_state, card_state, available, last_error,
       last_synced_at, enabled
FROM jmap_contact_accounts ORDER BY account_id;

-- A server names the address books and cards of each account by ids of their
-- own, so two people's may read the same.
CREATE TABLE jmap_address_books_new (
  id INTEGER PRIMARY KEY,
  contact_account_id INTEGER NOT NULL
    REFERENCES jmap_contact_accounts(id) ON DELETE CASCADE,
  remote_id TEXT NOT NULL,
  name TEXT NOT NULL,
  sort_order INTEGER NOT NULL DEFAULT 0,
  is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  is_subscribed INTEGER NOT NULL DEFAULT 1 CHECK (is_subscribed IN (0, 1)),
  may_write INTEGER NOT NULL DEFAULT 0 CHECK (may_write IN (0, 1)),
  UNIQUE (contact_account_id, remote_id)
);

INSERT INTO jmap_address_books_new (
  id, contact_account_id, remote_id, name, sort_order, is_default, is_subscribed, may_write
)
SELECT b.id, a.id, b.remote_id, b.name, b.sort_order, b.is_default, b.is_subscribed, b.may_write
FROM jmap_address_books b JOIN jmap_contact_accounts_new a ON a.account_id = b.account_id;

-- `books_named` counts the address books the server's card names. One that
-- is in an address book the user can't see takes no changes from them.
CREATE TABLE jmap_cards_new (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  contact_account_id INTEGER NOT NULL
    REFERENCES jmap_contact_accounts(id) ON DELETE CASCADE,
  remote_id TEXT,
  entry_id INTEGER UNIQUE REFERENCES contact_entries(id) ON DELETE CASCADE,
  card TEXT,
  books_named INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  dirty INTEGER NOT NULL DEFAULT 0 CHECK (dirty IN (0, 1)),
  deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0, 1)),
  revision INTEGER NOT NULL DEFAULT 0,
  conflict_card TEXT,
  conflict_document TEXT,
  conflict_deleted INTEGER NOT NULL DEFAULT 0 CHECK (conflict_deleted IN (0, 1)),
  refused TEXT,
  UNIQUE (contact_account_id, remote_id)
);

INSERT INTO jmap_cards_new (
  id, contact_account_id, remote_id, entry_id, card, books_named, last_error, dirty, deleted,
  revision, conflict_card, conflict_document, conflict_deleted, refused
)
SELECT c.id, a.id, c.remote_id, c.entry_id, c.card,
       (SELECT count(*)
        FROM json_each(CASE WHEN json_valid(c.card) THEN c.card ELSE '{}' END, '$.addressBookIds') j
        WHERE j.type = 'true'),
       c.last_error, c.dirty, c.deleted, c.revision, c.conflict_card, c.conflict_document,
       c.conflict_deleted, c.refused
FROM jmap_cards c JOIN jmap_contact_accounts_new a ON a.account_id = c.account_id;

-- Renaming the new tables checks every view again, and one reading a dropped
-- table would fail that check, so both are made again below.
DROP VIEW directory_accounts;
DROP VIEW contact_directory;
DROP TABLE jmap_cards;
DROP TABLE jmap_address_books;
DROP TABLE jmap_contact_accounts;
ALTER TABLE jmap_contact_accounts_new RENAME TO jmap_contact_accounts;
ALTER TABLE jmap_address_books_new RENAME TO jmap_address_books;
ALTER TABLE jmap_cards_new RENAME TO jmap_cards;

CREATE UNIQUE INDEX idx_jmap_contact_accounts_own
  ON jmap_contact_accounts(account_id) WHERE owner_name IS NULL;
CREATE UNIQUE INDEX idx_jmap_contact_accounts_owner
  ON jmap_contact_accounts(account_id, remote_account_id) WHERE owner_name IS NOT NULL;
CREATE INDEX idx_jmap_cards_dirty ON jmap_cards(contact_account_id) WHERE dirty = 1;

-- `shared_by` is whose contact it is, by their row above, when someone else
-- shares it with the account.
CREATE VIEW directory_accounts AS
SELECT o.entry_id AS contact_id, b.account_id, NULL AS shared_by
FROM carddav_objects o JOIN carddav_addressbooks b ON b.id = o.addressbook_id
WHERE o.entry_id IS NOT NULL
UNION ALL
SELECT c.entry_id, a.account_id, CASE WHEN a.owner_name IS NOT NULL THEN a.id END
FROM jmap_cards c JOIN jmap_contact_accounts a ON a.id = c.contact_account_id
WHERE c.entry_id IS NOT NULL
UNION ALL
SELECT e.id, a.id, NULL FROM contact_entries e CROSS JOIN accounts a
WHERE a.mail_protocol <> 'local'
  AND NOT EXISTS (SELECT 1 FROM carddav_objects o WHERE o.entry_id = e.id)
  AND NOT EXISTS (SELECT 1 FROM jmap_cards c WHERE c.entry_id = e.id)
UNION ALL
SELECT -contact_id, account_id, NULL FROM contact_accounts;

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

-- Whether an address book is someone else's, shared with the user, as its
-- CardDAV server says. A switch to JMAP brings those back under their names.
ALTER TABLE carddav_addressbooks ADD COLUMN shared_in INTEGER NOT NULL DEFAULT 0
  CHECK (shared_in IN (0, 1));

-- Every sync of someone else's contacts looks for what such a switch left of
-- theirs on this device.
CREATE INDEX idx_contact_entries_kept ON contact_entries(detached_from)
  WHERE detached_from IS NOT NULL;
