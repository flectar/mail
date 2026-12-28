-- The state of the participant identities of a JMAP connection's account
-- (draft-ietf-jmap-calendars section 3) when its server was last asked whom
-- it schedules for: a change of it asks again. NULL for a CalDAV server, and
-- until then.
ALTER TABLE calendar_connections ADD COLUMN schedule_state TEXT;
