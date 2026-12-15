-- The revision a contact kept on this device had when its address book went
-- (see migration 87), so that the card linking it again over JMAP can tell
-- whether it changed here since. One that didn't takes the server's version,
-- which may write the same fields another way, as a server does when it
-- shows its CardDAV cards over JMAP. Contacts kept before this step compare
-- their fields instead.
ALTER TABLE contact_entries ADD COLUMN detached_revision INTEGER;
