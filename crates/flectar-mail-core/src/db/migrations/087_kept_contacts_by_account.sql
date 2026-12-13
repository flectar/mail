-- A contact kept on this device after its address book was removed is linked
-- again to the card with its UID when the book is connected again. Only a
-- book of the account it was kept from may do that. A card in another
-- account's book, on a server that merely repeats the UID, must not take the
-- contact over and receive its later edits. The account is known by its
-- address, since one removed and added back has a new id. Disconnecting
-- CardDAV and removing an account note it before the books go. Contacts kept
-- before this step have no address and stay on this device.
ALTER TABLE contact_entries ADD COLUMN detached_from TEXT;
