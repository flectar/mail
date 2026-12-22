-- A server that keeps no mail (RFC 2449 EXPIRE 0) lets go of a message once
-- the session that retrieved it ends with QUIT. A session that ends any other
-- way leaves it listed, and Gmail lists the oldest messages it holds first,
-- so mail left there would hold up newer mail. Such mail is retrieved again.
-- The sign-in time of the session that last retrieved the message, until
-- that session ended with QUIT.
ALTER TABLE pop3_uidls ADD COLUMN retrieved_in INTEGER;
