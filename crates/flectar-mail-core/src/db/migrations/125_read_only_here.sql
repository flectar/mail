-- The messages read here that their server still has as unread, since marking
-- them there could send a read receipt nobody agreed to. Most have no row.
CREATE TABLE read_only_here (
  message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE
);
