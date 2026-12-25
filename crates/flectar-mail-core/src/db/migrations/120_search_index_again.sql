-- Text without spaces between words is cut up for the search tables by the
-- app's function search_text (`search::unspaced`), so that a word inside a
-- sentence is found (#784). The names of files go in through these triggers.
DROP TRIGGER attachment_files_insert;
DROP TRIGGER attachment_files_update;
DROP TRIGGER attachment_files_message_update;
CREATE TRIGGER attachment_files_insert AFTER INSERT ON attachments BEGIN
    INSERT INTO attachment_files_fts(rowid, filename, media_type, sender, subject)
    SELECT new.id, search_text(new.filename), new.mime_type,
           search_text(COALESCE(m.from_name,'') || ' ' || COALESCE(m.from_addr,'')),
           search_text(m.subject)
    FROM messages m WHERE m.id = new.message_id;
END;
CREATE TRIGGER attachment_files_update AFTER UPDATE OF filename,mime_type,message_id ON attachments BEGIN
    DELETE FROM attachment_files_fts WHERE rowid = old.id;
    INSERT INTO attachment_files_fts(rowid, filename, media_type, sender, subject)
    SELECT new.id, search_text(new.filename), new.mime_type,
           search_text(COALESCE(m.from_name,'') || ' ' || COALESCE(m.from_addr,'')),
           search_text(m.subject)
    FROM messages m WHERE m.id = new.message_id;
END;
CREATE TRIGGER attachment_files_message_update AFTER UPDATE OF from_name,from_addr,subject ON messages BEGIN
    UPDATE attachment_files_fts
    SET sender = search_text(COALESCE(new.from_name,'') || ' ' || COALESCE(new.from_addr,'')),
        subject = search_text(new.subject)
    WHERE rowid IN (SELECT id FROM attachments WHERE message_id = new.id);
END;

-- A large mailbox takes a while to index again, so the app does it in the
-- background (`index_again`), from the latest message down. This notes where
-- it starts, above every message kept now.
CREATE TABLE messages_to_index_again (
  below INTEGER NOT NULL
);

INSERT INTO messages_to_index_again (below)
SELECT id + 1 FROM messages ORDER BY id DESC LIMIT 1;
