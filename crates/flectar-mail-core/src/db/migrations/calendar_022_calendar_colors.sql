-- Whether the user chose a calendar's color here and its server doesn't have
-- it: it can't keep one, or refused this one. The server's own color doesn't
-- replace such a color (#602). The colors stored so far came from the
-- servers.
ALTER TABLE calendars ADD COLUMN color_here INTEGER NOT NULL DEFAULT 0
    CHECK (color_here IN (0, 1));
