-- What the server said when it last turned down a folder's sync, while the
-- folder list still has the folder. A sync of the folder that goes through
-- clears it (#979).
ALTER TABLE folders ADD COLUMN sync_refused TEXT;
