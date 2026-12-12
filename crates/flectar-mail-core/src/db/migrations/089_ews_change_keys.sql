-- Exchange item ids carry a change key, which UpdateItem, MoveItem and
-- DeleteItem require. Keep the one each synced item had.
ALTER TABLE ews_items ADD COLUMN change_key TEXT;
