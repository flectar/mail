-- Whether a calendar is another's, shared with the user, as its CalDAV
-- server names its owner (RFC 3744 §5.1). The user's meetings there are
-- their guests' copies, which only the guests change (#618).
ALTER TABLE calendars ADD COLUMN shared_in INTEGER NOT NULL DEFAULT 0;
