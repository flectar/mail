-- The address that takes mail for the mailing list a message came from (its
-- RFC 2369 List-Post), so that a reply can go to the list alone.
ALTER TABLE messages ADD COLUMN list_post TEXT;
