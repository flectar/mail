-- The reminders chosen for an event in this app, as a JSON list of minutes
-- before it starts (#591): until its calendar's server has them, or for good
-- when the event is on no server.
ALTER TABLE calendar_events ADD COLUMN chosen_reminders TEXT;
