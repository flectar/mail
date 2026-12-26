-- Whether the contacts a JMAP account's server offers sync on this device,
-- as the switch in the account's settings says. Off, they stay as they are
-- and changes made here wait, as with a CardDAV connection that is off.
-- An account's row now stays while CardDAV syncs its contacts, without the
-- cards, so its settings can offer to sync them over JMAP instead.
ALTER TABLE jmap_contact_accounts ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1
  CHECK (enabled IN (0, 1));
