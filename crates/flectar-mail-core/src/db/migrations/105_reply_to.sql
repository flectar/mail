-- Where a message's author asks replies to go (RFC 5322 section 3.6.2), as
-- JSON addresses, NULL when it names none. Mail stored before this column
-- has none here; a reply reads its Reply-To from the original kept on this
-- device, when there is one.
ALTER TABLE messages ADD COLUMN reply_to TEXT;
