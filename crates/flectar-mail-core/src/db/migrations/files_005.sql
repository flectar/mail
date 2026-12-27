-- A new tag or date changes nothing for the search.
DROP TRIGGER nodes_update;
CREATE TRIGGER nodes_update AFTER UPDATE ON nodes
WHEN old.name IS NOT new.name OR old.media_type IS NOT new.media_type BEGIN
 DELETE FROM nodes_fts WHERE rowid=old.id;
 INSERT INTO nodes_fts(rowid,name,media_type) VALUES(new.id,search_text(new.name),new.media_type);
END;
