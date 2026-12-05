-- Rules the app puts on a Gmail or Microsoft server as filters or inbox
-- rules (#238), which hold no script of the app's own: whether the user let
-- the app change the account's mail settings, and what it last wrote there,
-- to tell that from changes made elsewhere.
CREATE TABLE server_rule_mirrors (
  account_id INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
  allowed INTEGER NOT NULL DEFAULT 0,
  -- The digest of the rules last written, as the app compiles them.
  wanted TEXT,
  -- The digest of what the server kept of them, as it gives them back.
  kept TEXT,
  -- The ids of the filters or rules the app keeps there, as JSON.
  ids_json TEXT NOT NULL DEFAULT '[]',
  -- Those of them the app didn't make: a Gmail filter just like one it
  -- wanted was there already, the user's own or another device's. The app
  -- never deletes these.
  shared_json TEXT NOT NULL DEFAULT '[]',
  -- Set while the app writes, so a write cut short is still its own.
  writing INTEGER NOT NULL DEFAULT 0,
  -- The filter the app was making when a write stopped, as JSON, which it
  -- may have made without hearing back.
  pending TEXT,
  -- The provider refused the app right after the user allowed it.
  refused INTEGER NOT NULL DEFAULT 0,
  -- The user let the rules run beside their own filters there, which file
  -- some mail away.
  alongside INTEGER NOT NULL DEFAULT 0
);
