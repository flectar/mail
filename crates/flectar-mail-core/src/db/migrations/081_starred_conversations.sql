-- The sidebar asks each account whether it has starred conversations, to
-- show Starred only while it has (#665). This index holds only those, so the
-- answer never reads an account's other conversations.
CREATE INDEX IF NOT EXISTS idx_threads_starred
    ON threads(account_id)
    WHERE starred_count > 0;
