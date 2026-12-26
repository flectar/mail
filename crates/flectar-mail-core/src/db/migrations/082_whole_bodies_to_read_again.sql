-- Mail read over IMAP before a part that is all of its message's body was
-- read through that message, as the message's header fields and TEXT. Some
-- servers answer BODY[1.MIME] of such a part with the part itself, so its
-- text was read as its own header. Quoted-printable showed undecoded, other
-- text showed twice, and a file came as its encoded text. A message that is
-- all a forwarded message also had that message's parts numbered as its
-- own, 2 for 1.2.
--
-- Each kept body that may be one of them is read again when it is next
-- opened, or right away if it still reads as quoted-printable (see
-- `fetch_quoted_printable_bodies_now`), and each such file is downloaded
-- again. A plan kept from before can't tell a message of one part from a
-- multipart of one part, so both count. The files of a message that is all
-- a forwarded message are listed again from its next plan.
CREATE TEMP TABLE stale_plans AS
SELECT m.id AS message_id, m.mime_plan_json AS plan
FROM messages m
JOIN accounts a ON a.id = m.account_id
WHERE a.mail_protocol = 'imap'
  AND CASE WHEN json_valid(m.mime_plan_json)
      THEN json_extract(m.mime_plan_json, '$.version') < 5 END;

-- Each planned part: whether it is text to read, its section, and the
-- message in the plan's messages it is inside of, or none.
CREATE TEMP TABLE stale_parts AS
SELECT s.message_id, 1 AS is_text,
       json_extract(part.value, '$.section') AS section,
       json_extract(part.value, '$.message') AS inside
FROM stale_plans s, json_each(s.plan, '$.text_sections') AS part
UNION ALL
SELECT s.message_id, 0,
       json_extract(part.value, '$.section'),
       json_extract(part.value, '$.message')
FROM stale_plans s, json_each(s.plan, '$.attachments') AS part;

CREATE TEMP TABLE stale_messages AS
SELECT s.message_id, CAST(shown.key AS INTEGER) AS position,
       json_extract(shown.value, '$.section') AS section,
       json_extract(shown.value, '$.parent') AS parent
FROM stale_plans s, json_each(s.plan, '$.messages') AS shown;

CREATE INDEX stale_parts_in_message ON stale_parts (message_id, inside);
CREATE INDEX stale_messages_in_message ON stale_messages (message_id, position);

-- The parts that may be all of a body: the only part of the message, or of
-- a message inside it, numbered 1 within it.
CREATE TEMP TABLE whole_body_parts AS
SELECT p.message_id, p.is_text, p.section
FROM stale_parts p
WHERE (p.inside IS NULL AND p.section = '1'
       AND NOT EXISTS (
         SELECT 1 FROM stale_parts other
         WHERE other.message_id = p.message_id
           AND other.inside IS NULL
           AND other.section <> '1'))
   OR (p.inside IS NOT NULL
       AND p.section = (
         SELECT shown.section || '.1' FROM stale_messages shown
         WHERE shown.message_id = p.message_id AND shown.position = p.inside)
       AND NOT EXISTS (
         SELECT 1 FROM stale_parts other
         WHERE other.message_id = p.message_id
           AND other.inside = p.inside
           AND other.section <> p.section));

-- A message that is all a forwarded message shown in its body, with that
-- message's parts numbered as its own.
CREATE TEMP TABLE forwarded_alone AS
SELECT DISTINCT shown.message_id
FROM stale_messages shown
JOIN stale_parts p ON p.message_id = shown.message_id AND p.inside = shown.position
WHERE shown.section = '1'
  AND shown.parent IS NULL
  AND p.section NOT LIKE '1.%'
  AND NOT EXISTS (
    SELECT 1 FROM stale_parts other
    WHERE other.message_id = shown.message_id
      AND other.inside IS NULL
      AND other.section <> '1');

INSERT OR IGNORE INTO bodies_to_read_again (message_id)
SELECT m.id
FROM messages m
WHERE m.body_state = 'cached'
  AND m.is_draft = 0
  AND (m.id IN (SELECT message_id FROM whole_body_parts WHERE is_text = 1)
       OR m.id IN (SELECT message_id FROM forwarded_alone));

-- Downloaded files that may hold what the part was read as. The text found
-- in one goes with it.
CREATE TEMP TABLE files_to_download_again AS
SELECT a.id
FROM attachments a
JOIN whole_body_parts w
  ON w.message_id = a.message_id AND w.section = a.imap_section AND w.is_text = 0
WHERE a.file_path IS NOT NULL;

DELETE FROM attachment_text_fts
WHERE rowid IN (SELECT id FROM files_to_download_again);

UPDATE attachments SET file_path = NULL
WHERE id IN (SELECT id FROM files_to_download_again);

DELETE FROM attachments
WHERE imap_section IS NOT NULL
  AND message_id IN (SELECT message_id FROM forwarded_alone);

DROP TABLE files_to_download_again;
DROP TABLE forwarded_alone;
DROP TABLE whole_body_parts;
DROP TABLE stale_messages;
DROP TABLE stale_parts;
DROP TABLE stale_plans;
