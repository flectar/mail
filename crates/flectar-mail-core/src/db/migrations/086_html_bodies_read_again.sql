-- Bodies of HTML mail to read again from the HTML kept with them, as new
-- mail is read. A head whose end tag was left out held a copy of the body,
-- which then showed twice. Mail without a plain part that IMAP or JMAP
-- downloaded ahead kept no text, so search found only the words of its
-- preview. The text of other such mail, and the previews of all of it, came
-- from a conversion that ran blocks together, so the words at their edges
-- joined (#685), or for Gmail from a bare tag stripper that kept the text of
-- style sheets (#672). Reading a large mailbox again takes a while, so the
-- app reads them in the background (`html_bodies`), from the latest message
-- down. This notes where it starts, above every body kept now. Drafts keep
-- what was written here.
CREATE TABLE html_bodies_to_read_again (
  below INTEGER NOT NULL
);

INSERT INTO html_bodies_to_read_again (below)
SELECT message_id + 1 FROM message_bodies ORDER BY message_id DESC LIMIT 1;
