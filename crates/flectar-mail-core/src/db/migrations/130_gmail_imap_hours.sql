-- How many bytes of an account's mail came over Gmail's IMAP in each hour, as
-- hours since the epoch. Google suspends an account, with all its apps, that
-- goes over its limit for a day, so the app counts and stops far below it. An
-- hour leaves once it is more than a day ago.
CREATE TABLE gmail_imap_hours (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  hour INTEGER NOT NULL,
  bytes INTEGER NOT NULL,
  PRIMARY KEY (account_id, hour)
) WITHOUT ROWID;
