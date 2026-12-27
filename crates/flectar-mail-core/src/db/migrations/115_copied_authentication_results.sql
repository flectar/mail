-- The Authentication-Results field on top of an account's mail counts only
-- on Gmail and Microsoft accounts, whose servers put their own there on
-- every message they receive. How many of an account's messages carried a
-- field said nothing of who wrote it, as a sender can add one to each.
DROP TABLE account_authentication;

-- The topmost Authentication-Results fields of messages this app put in an
-- account itself, by an import or a copy from another account. No server
-- stamped those, so the field on top was written somewhere else, maybe by
-- the sender. Each is a SHA-256 of the field without comments or whitespace,
-- lowercase, with the Message-ID or Date of its message where it has both.
CREATE TABLE copied_authentication_results (
  account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  digest BLOB NOT NULL,
  PRIMARY KEY (account_id, digest)
) WITHOUT ROWID;

-- Clear all verification results and codes, which came from any server and
-- from a looser reading of the field. The reader checks the saved headers
-- again on opening.
UPDATE messages SET sender_verification = '', verification_code = NULL
WHERE sender_verification != '' OR verification_code IS NOT NULL;
