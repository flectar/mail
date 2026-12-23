-- Remember the highest message id ever deleted so new messages never reuse
-- an id that side stores (such as the calendar database) may still refer to (#1408).
CREATE TABLE message_id_floor (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    highest_deleted INTEGER NOT NULL DEFAULT 0
);

INSERT INTO message_id_floor (singleton, highest_deleted) VALUES (1, 0);

CREATE TRIGGER messages_record_deleted_id
AFTER DELETE ON messages
BEGIN
    UPDATE message_id_floor
    SET highest_deleted = MAX(highest_deleted, OLD.id)
    WHERE singleton = 1;
END;
