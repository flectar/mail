-- Contacts of JMAP accounts (RFC 9610). Each card shows as an entry whose
-- document is its RFC 9555 conversion, like a card of a CardDAV address
-- book, and stays read-only until edits upload. After this step every
-- entry's card is read again (repo::contact_entries::read_again), now that
-- UIDs written as text and numbers written as tel: URIs read as they are.

-- Where a JMAP account keeps its contacts on its server, which may be
-- another account than its mail, and how far their sync got. `available`
-- is 0 while the server stops offering them.
CREATE TABLE jmap_contact_accounts (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  remote_account_id TEXT NOT NULL,
  book_state TEXT,
  card_state TEXT,
  available INTEGER NOT NULL DEFAULT 1 CHECK (available IN (0, 1)),
  last_error TEXT,
  last_synced_at INTEGER
);

-- Cards only in address books the user hasn't subscribed to stay on the
-- server (RFC 9610 section 2).
CREATE TABLE jmap_address_books (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL
    REFERENCES jmap_contact_accounts(account_id) ON DELETE CASCADE,
  remote_id TEXT NOT NULL,
  name TEXT NOT NULL,
  sort_order INTEGER NOT NULL DEFAULT 0,
  is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
  is_subscribed INTEGER NOT NULL DEFAULT 1 CHECK (is_subscribed IN (0, 1)),
  may_write INTEGER NOT NULL DEFAULT 0 CHECK (may_write IN (0, 1)),
  UNIQUE (account_id, remote_id)
);

-- A card and the entry that shows it, which a card that couldn't be
-- converted lacks. `card` is the JSContact object as the server last sent
-- it. A contact made on this device has neither it nor `remote_id` until
-- the server creates its card.
CREATE TABLE jmap_cards (
  id INTEGER PRIMARY KEY,
  account_id INTEGER NOT NULL
    REFERENCES jmap_contact_accounts(account_id) ON DELETE CASCADE,
  remote_id TEXT,
  entry_id INTEGER UNIQUE REFERENCES contact_entries(id) ON DELETE CASCADE,
  card TEXT,
  last_error TEXT,
  UNIQUE (account_id, remote_id)
);

-- The address books each card is in, one at least on the server.
CREATE TABLE jmap_card_books (
  card_id INTEGER NOT NULL REFERENCES jmap_cards(id) ON DELETE CASCADE,
  book_id INTEGER NOT NULL REFERENCES jmap_address_books(id) ON DELETE CASCADE,
  PRIMARY KEY (card_id, book_id)
) WITHOUT ROWID;
CREATE INDEX idx_jmap_card_books_book ON jmap_card_books(book_id);

-- A JMAP card's entry belongs to its account, as a CardDAV card's does.
DROP VIEW directory_accounts;
CREATE VIEW directory_accounts AS
SELECT o.entry_id AS contact_id, b.account_id
FROM carddav_objects o JOIN carddav_addressbooks b ON b.id = o.addressbook_id
WHERE o.entry_id IS NOT NULL
UNION ALL
SELECT entry_id, account_id FROM jmap_cards WHERE entry_id IS NOT NULL
UNION ALL
SELECT e.id, a.id FROM contact_entries e CROSS JOIN accounts a
WHERE a.mail_protocol <> 'local'
  AND NOT EXISTS (SELECT 1 FROM carddav_objects o WHERE o.entry_id = e.id)
  AND NOT EXISTS (SELECT 1 FROM jmap_cards c WHERE c.entry_id = e.id)
UNION ALL
SELECT -contact_id, account_id FROM contact_accounts;
