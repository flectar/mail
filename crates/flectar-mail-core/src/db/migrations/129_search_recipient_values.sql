-- Even mail already checked for unspaced text can have JSON keys in its
-- recipient index. Start the same background pass again above all the mail
-- kept now. A pass still in progress will cover its remaining messages too.
DELETE FROM messages_to_index_again;
INSERT INTO messages_to_index_again (below)
SELECT id + 1 FROM messages ORDER BY id DESC LIMIT 1;
