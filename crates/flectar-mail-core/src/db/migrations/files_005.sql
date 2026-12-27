-- The tag that a WebDAV folder had when all that is below it was known here.
-- Only for servers that change it with everything below. Not the tag in the
-- folder's row in `nodes`, which is new before anybody looked into the folder.
ALTER TABLE collections ADD COLUMN etag TEXT;
-- WebDAV folders are put in one by one now, so nobody collects them first.
DROP TABLE scan_collections;
DELETE FROM scan_nodes;
-- A new tag or date changes nothing for the search.
DROP TRIGGER nodes_update;
CREATE TRIGGER nodes_update AFTER UPDATE ON nodes
WHEN old.name IS NOT new.name OR old.media_type IS NOT new.media_type BEGIN
 DELETE FROM nodes_fts WHERE rowid=old.id;
 INSERT INTO nodes_fts(rowid,name,media_type) VALUES(new.id,search_text(new.name),new.media_type);
END;
