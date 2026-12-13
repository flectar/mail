-- A reply lists the Message-IDs its parent refers to in their order, oldest
-- first, then the parent's own (RFC 5322 section 3.6.4). Each reference now
-- keeps its place in that order. Those stored before have none and keep
-- listing by their text.
ALTER TABLE message_refs ADD COLUMN position INTEGER;
