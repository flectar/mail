-- What each folder lets the user do with its mail. A folder someone shares over
-- JMAP may allow less than all of it (RFC 8621 section 2, `myRights`). The next
-- sync reads what the server says.
ALTER TABLE folders ADD COLUMN can_add_mail INTEGER NOT NULL DEFAULT 1
    CHECK (can_add_mail IN (0, 1));
ALTER TABLE folders ADD COLUMN can_remove_mail INTEGER NOT NULL DEFAULT 1
    CHECK (can_remove_mail IN (0, 1));
ALTER TABLE folders ADD COLUMN can_mark_read INTEGER NOT NULL DEFAULT 1
    CHECK (can_mark_read IN (0, 1));
ALTER TABLE folders ADD COLUMN can_set_keywords INTEGER NOT NULL DEFAULT 1
    CHECK (can_set_keywords IN (0, 1));
