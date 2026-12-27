-- Whether the message's From names one address alone. Only the first address
-- is stored, and mail from several gets no logo (section 7.1 of the draft for
-- BIMI). NULL while it isn't known, as for mail stored before this column.
-- Opening the message may tell.
ALTER TABLE messages ADD COLUMN one_sender INTEGER CHECK (one_sender IN (0, 1));
