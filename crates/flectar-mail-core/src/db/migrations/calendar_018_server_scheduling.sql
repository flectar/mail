-- A change to an event of a JMAP calendar, waiting to go up, whose server
-- tells the meeting's guests or its organizer of it, as decided when the
-- change was made: the server sends the scheduling messages then
-- (sendSchedulingMessages), not this app's mail.
ALTER TABLE calendar_events ADD COLUMN server_schedules INTEGER NOT NULL DEFAULT 0;
