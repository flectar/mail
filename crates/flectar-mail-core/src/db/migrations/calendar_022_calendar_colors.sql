-- The color the user chose here for a calendar whose server doesn't have it:
-- it can't keep one, or refused this one. It shows instead of the server's,
-- which `color` still follows and which shows again once this is gone (#602).
ALTER TABLE calendars ADD COLUMN own_color TEXT;
