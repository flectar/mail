-- Names without spaces between words are cut up for the search table by the
-- app's function search_text (`search::unspaced`), as the mail store's are.
DROP TRIGGER nodes_insert;
DROP TRIGGER nodes_update;
CREATE TRIGGER nodes_insert AFTER INSERT ON nodes BEGIN
 INSERT INTO nodes_fts(rowid,name,media_type) VALUES(new.id,search_text(new.name),new.media_type);
END;
CREATE TRIGGER nodes_update AFTER UPDATE ON nodes BEGIN
 DELETE FROM nodes_fts WHERE rowid=old.id;
 INSERT INTO nodes_fts(rowid,name,media_type) VALUES(new.id,search_text(new.name),new.media_type);
END;
UPDATE nodes_fts SET name=search_text(name) WHERE search_text(name) IS NOT name;
