-- The reminders handed to the system ahead, which shows each at its time by
-- itself, while the app may not be running, as iOS shows notifications
-- scheduled ahead (#591). One that came due was shown then, so the app
-- doesn't show it again. Rows go once their occurrence is over.
CREATE TABLE calendar_handed_reminders (
  event_id INTEGER NOT NULL,
  occurrence INTEGER NOT NULL,
  at INTEGER NOT NULL,
  ends_at INTEGER NOT NULL,
  PRIMARY KEY (event_id, occurrence, at)
) WITHOUT ROWID;
