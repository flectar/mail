-- The calendars that the calendar's filter hides from its views. They sync and
-- remind as before, unlike those with enabled = 0. A row without a calendar
-- stands for the events kept on this device alone.
CREATE TABLE calendars_out_of_view (
  calendar_id INTEGER REFERENCES calendars(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX idx_calendars_out_of_view
  ON calendars_out_of_view(COALESCE(calendar_id, -1));
