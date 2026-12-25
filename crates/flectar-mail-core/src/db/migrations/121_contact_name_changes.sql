-- Which parts of a contact's name changed here since the last upload, one bit
-- for each that Outlook keeps (ContactName::changes, #1386).
ALTER TABLE carddav_objects ADD COLUMN graph_name_changes INTEGER NOT NULL DEFAULT 0;
