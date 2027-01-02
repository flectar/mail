use crate::error::{CoreError, Result};
use rusqlite::Connection;

/// How one schema step is applied.
enum Migration {
    /// Runs in a single transaction with foreign keys enforced.
    Plain(&'static str),
    /// Rebuilds a table that other tables reference, following SQLite's
    /// documented procedure for schema changes ALTER TABLE cannot make.
    /// Enforcement is disabled for the step so dropping the old table neither
    /// cascades into nor is blocked by the referencing rows; the step only
    /// commits when it introduced no foreign-key violation.
    TableRebuild(&'static str),
}

// File metadata search is additive and preserves existing mail profiles.
const MIGRATIONS: &[Migration] = &[
    Migration::Plain(include_str!("migrations/001_init.sql")),
    Migration::Plain(include_str!("migrations/002_attachment_files.sql")),
    Migration::Plain(include_str!("migrations/003_attachment_content.sql")),
    Migration::Plain(include_str!("migrations/004_carddav.sql")),
    Migration::Plain(include_str!("migrations/005_mailbox_count_indexes.sql")),
    Migration::Plain(include_str!("migrations/006_contact_recovery.sql")),
    Migration::Plain(include_str!("migrations/007_account_label_ownership.sql")),
    Migration::Plain(include_str!("migrations/008_sender_identities.sql")),
    Migration::Plain(include_str!(
        "migrations/009_contact_learning_clean_start.sql"
    )),
    Migration::Plain(include_str!("migrations/010_folder_hierarchy.sql")),
    Migration::Plain(include_str!("migrations/011_pending_body_page.sql")),
    Migration::Plain(include_str!("migrations/012_sender_identity_sources.sql")),
    Migration::Plain(include_str!("migrations/013_contact_entries.sql")),
    Migration::Plain(include_str!("migrations/014_folder_paths.sql")),
    Migration::TableRebuild(include_str!("migrations/015_account_protocols.sql")),
    Migration::Plain(include_str!("migrations/016_pop3.sql")),
    Migration::Plain(include_str!("migrations/017_jmap_attachment_listing.sql")),
    Migration::Plain(include_str!("migrations/018_jmap_full_sync_progress.sql")),
    Migration::Plain(include_str!("migrations/019_clean_snippets.sql")),
    Migration::Plain(include_str!("migrations/020_server_relink.sql")),
    Migration::Plain(include_str!("migrations/021_verification_codes.sql")),
    Migration::Plain(include_str!("migrations/022_search_leftovers.sql")),
    Migration::TableRebuild(include_str!("migrations/023_local_mail.sql")),
    Migration::Plain(include_str!("migrations/024_message_list_indexes.sql")),
    Migration::Plain(include_str!("migrations/025_draft_reply_header.sql")),
    Migration::Plain(include_str!("migrations/026_unread_message_index.sql")),
    Migration::Plain(include_str!("migrations/027_folder_server_counts.sql")),
    Migration::Plain(include_str!("migrations/028_folder_move_recency.sql")),
    Migration::Plain(include_str!("migrations/029_mail_transfers.sql")),
    Migration::Plain(include_str!("migrations/030_folder_server_only_unseen.sql")),
    Migration::Plain(include_str!("migrations/031_notification_tracking.sql")),
    Migration::Plain(include_str!("migrations/032_account_caught_up_at.sql")),
    Migration::Plain(include_str!("migrations/033_list_id.sql")),
    Migration::Plain(include_str!("migrations/034_blocked_senders.sql")),
    Migration::Plain(include_str!("migrations/035_read_receipts.sql")),
    Migration::Plain(include_str!("migrations/036_returned_receipts.sql")),
    Migration::Plain(include_str!("migrations/037_mark_read.sql")),
    Migration::Plain(include_str!("migrations/038_oldest_first_lists.sql")),
    Migration::Plain(include_str!("migrations/039_link_services.sql")),
    Migration::Plain(include_str!("migrations/040_agent_activity.sql")),
    Migration::Plain(include_str!("migrations/041_agent_drafts.sql")),
    Migration::Plain(include_str!("migrations/042_agent_undo.sql")),
    Migration::Plain(include_str!("migrations/043_cloud_link_services.sql")),
    Migration::Plain(include_str!("migrations/044_auto_replies.sql")),
    Migration::Plain(include_str!("migrations/045_message_importance.sql")),
    Migration::Plain(include_str!("migrations/046_mail_rules.sql")),
    Migration::Plain(include_str!("migrations/047_rules_waiting.sql")),
    Migration::Plain(include_str!("migrations/048_server_rules.sql")),
    Migration::Plain(include_str!("migrations/049_folder_since.sql")),
    Migration::Plain(include_str!("migrations/050_rule_tabs.sql")),
    Migration::Plain(include_str!("migrations/051_message_translations.sql")),
    Migration::Plain(include_str!("migrations/052_sync_retry_at.sql")),
    Migration::Plain(include_str!("migrations/053_device_sync.sql")),
    Migration::Plain(include_str!("migrations/054_synced_templates.sql")),
    Migration::Plain(include_str!("migrations/055_synced_snoozes.sql")),
    Migration::Plain(include_str!("migrations/056_synced_sends.sql")),
    Migration::Plain(include_str!("migrations/057_reply_reminders.sql")),
    Migration::Plain(include_str!("migrations/058_shared_send_messages.sql")),
    Migration::Plain(include_str!("migrations/059_shared_send_files.sql")),
    Migration::Plain(include_str!("migrations/060_jmap_delayed_send.sql")),
    Migration::Plain(include_str!("migrations/061_sign_in_sync.sql")),
    Migration::Plain(include_str!("migrations/062_synced_send_turns.sql")),
    Migration::Plain(include_str!("migrations/063_send_indexes.sql")),
    Migration::Plain(include_str!("migrations/064_synced_send_fences.sql")),
    Migration::Plain(include_str!("migrations/065_folder_detected_role.sql")),
    Migration::Plain(include_str!("migrations/066_sender_identity_bcc.sql")),
    Migration::Plain(include_str!("migrations/067_jmap_body_downloads.sql")),
    Migration::Plain(include_str!("migrations/068_account_names.sql")),
    Migration::Plain(include_str!("migrations/069_bodies_to_read_again.sql")),
    Migration::Plain(include_str!("migrations/070_app_key_sync.sql")),
    Migration::Plain(include_str!("migrations/071_account_authentication.sql")),
    Migration::Plain(include_str!("migrations/072_sealed_deletions.sql")),
    Migration::Plain(include_str!("migrations/073_sync_turned_away.sql")),
    Migration::Plain(include_str!("migrations/074_sign_in_holds.sql")),
    Migration::Plain(include_str!("migrations/075_gmail_text_decoded_twice.sql")),
    Migration::Plain(include_str!("migrations/076_gmail_body_downloads.sql")),
    Migration::Plain(include_str!("migrations/077_google_contacts.sql")),
    Migration::Plain(include_str!(
        "migrations/078_flowed_bodies_to_read_again.sql"
    )),
    Migration::Plain(include_str!(
        "migrations/079_gmail_label_list_visibility.sql"
    )),
    Migration::Plain(include_str!("migrations/080_server_rule_mirrors.sql")),
    Migration::Plain(include_str!("migrations/081_starred_conversations.sql")),
    Migration::Plain(include_str!(
        "migrations/082_whole_bodies_to_read_again.sql"
    )),
    Migration::Plain(include_str!("migrations/083_files_by_their_headers.sql")),
    Migration::Plain(include_str!("migrations/084_gmail_html_only_text.sql")),
    Migration::Plain(include_str!("migrations/085_scheduled_mail_as_drafts.sql")),
    Migration::Plain(include_str!("migrations/086_html_bodies_read_again.sql")),
    Migration::Plain(include_str!("migrations/087_kept_contacts_by_account.sql")),
    Migration::Plain(include_str!("migrations/088_reference_order.sql")),
    Migration::Plain(include_str!("migrations/089_files_of_sent_mail.sql")),
    Migration::Plain(include_str!("migrations/090_no_subject_threading.sql")),
    Migration::Plain(include_str!("migrations/091_label_keywords.sql")),
    Migration::TableRebuild(include_str!("migrations/092_exchange_accounts.sql")),
    Migration::Plain(include_str!("migrations/093_files_inside_files.sql")),
    Migration::Plain(include_str!("migrations/094_contacts_read_again.sql")),
    Migration::Plain(include_str!("migrations/095_jmap_contacts.sql")),
    Migration::Plain(include_str!("migrations/096_jmap_contact_edits.sql")),
    Migration::Plain(include_str!("migrations/097_jmap_contacts_switch.sql")),
    Migration::Plain(include_str!("migrations/098_kept_contact_revisions.sql")),
    Migration::Plain(include_str!("migrations/099_folder_refusals.sql")),
    Migration::Plain(include_str!("migrations/100_exchange_mail.sql")),
    Migration::Plain(include_str!("migrations/101_messages_inside_files.sql")),
    Migration::Plain(include_str!("migrations/102_attached_messages_shown.sql")),
    Migration::Plain(include_str!("migrations/103_ledger_new_mail.sql")),
    Migration::Plain(include_str!("migrations/104_files_of_drafts.sql")),
    Migration::Plain(include_str!("migrations/105_reply_to.sql")),
    Migration::TableRebuild(include_str!("migrations/106_graph_mail.sql")),
    Migration::Plain(include_str!(
        "migrations/107_notification_preview_waited.sql"
    )),
    Migration::Plain(include_str!("migrations/108_graph_contacts.sql")),
    Migration::Plain(include_str!("migrations/109_pop3_retrieved_in.sql")),
    Migration::Plain(include_str!("migrations/110_gmail_history_threads.sql")),
    Migration::TableRebuild(include_str!("migrations/111_device_sign_in.sql")),
    Migration::Plain(include_str!("migrations/112_gmail_refused_changes.sql")),
    Migration::Plain(include_str!("migrations/113_folder_mail_rights.sql")),
    Migration::Plain(include_str!("migrations/114_message_id_floor.sql")),
    Migration::Plain(include_str!(
        "migrations/115_copied_authentication_results.sql"
    )),
    Migration::Plain(include_str!(
        "migrations/116_contacts_escaped_line_ends.sql"
    )),
    Migration::Plain(include_str!("migrations/117_unfinished_recipients.sql")),
    Migration::Plain(include_str!("migrations/118_draft_missing_files.sql")),
    Migration::Plain(include_str!("migrations/119_open_messages.sql")),
    Migration::Plain(include_str!("migrations/120_search_index_again.sql")),
    Migration::Plain(include_str!("migrations/121_contact_name_changes.sql")),
    Migration::Plain(include_str!("migrations/122_ignored_mail.sql")),
    Migration::Plain(include_str!("migrations/123_list_post.sql")),
    Migration::Plain(include_str!("migrations/124_text_readings.sql")),
    Migration::Plain(include_str!("migrations/125_read_only_here.sql")),
    Migration::Plain(include_str!("migrations/126_role_since.sql")),
    Migration::Plain(include_str!("migrations/127_list_columns.sql")),
    Migration::Plain(include_str!("migrations/128_refused_recipients.sql")),
    Migration::TableRebuild(include_str!("migrations/129_others_contacts.sql")),
];
pub const LATEST_VERSION: i64 = MIGRATIONS.len() as i64;

/// What the steps up to [`NEW_STORE_VERSION`] leave. A new store starts from
/// this: SQLite reads the whole schema again after each step that changes a
/// table. Later steps follow as in any store, so a new step leaves both alone.
/// Now and then the version can be set to the latest and the file written
/// again, which the test `a_new_store_is_the_one_its_steps_make` does.
const NEW_STORE: &str = include_str!("migrations/new_store.sql");
const NEW_STORE_VERSION: i64 = 128;

/// Data conversions SQL cannot express, run after a migration's SQL in the
/// same transaction.
fn convert(conn: &Connection, version: i64) -> Result<()> {
    match version {
        13 => super::repo::contact_entries::migrate(conn),
        19 => clean_snippets(conn),
        21 => find_verification_codes(conn),
        55 => sync_existing_snoozes(conn),
        82 => fetch_quoted_printable_bodies_now(conn),
        83 => recount_files(conn),
        89 => {
            list_sent_files(conn)?;
            recount_files(conn)
        }
        91 => rekey_labels(conn),
        94 | 95 => super::repo::contact_entries::read_again(conn),
        116 => super::repo::contact_entries::read_again_with_kept(conn),
        _ => Ok(()),
    }
}

/// Of the IMAP bodies queued to be read again, those of a quoted-printable
/// part that still read as quoted-printable are fetched again now instead of
/// when next opened, so their previews read right too. A part that is all of
/// its message's body could have been read with its own text as its header,
/// which left it undecoded.
fn fetch_quoted_printable_bodies_now(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("reads_as_quoted_printable", 1, flags, |ctx| {
        Ok(ctx
            .get::<Option<String>>(0)?
            .as_deref()
            .is_some_and(reads_as_quoted_printable))
    })?;
    let fetched = conn.execute_batch(
        "CREATE TEMP TABLE fetch_now AS
         SELECT m.id
         FROM bodies_to_read_again again
         JOIN messages m ON m.id = again.message_id
         JOIN accounts a ON a.id = m.account_id
         JOIN message_bodies body ON body.message_id = m.id
         WHERE a.mail_protocol = 'imap'
           AND m.body_state = 'cached'
           AND m.is_draft = 0
           AND m.raw_path IS NULL
           AND EXISTS (
             SELECT 1
             FROM json_each(
               CASE WHEN json_valid(m.mime_plan_json) THEN m.mime_plan_json END,
               '$.text_sections') AS part
             WHERE lower(json_extract(part.value, '$.transfer_encoding'))
                   = 'quoted-printable')
           AND (reads_as_quoted_printable(body.html_body)
                OR reads_as_quoted_printable(body.text_body));
         UPDATE messages SET body_state = 'none', mime_plan_json = NULL
         WHERE id IN (SELECT id FROM fetch_now);
         DELETE FROM bodies_to_read_again WHERE message_id IN (SELECT id FROM fetch_now);
         DROP TABLE fetch_now;",
    );
    conn.remove_function("reads_as_quoted_printable", 1)?;
    Ok(fetched?)
}

/// Whether text kept as decoded still reads as quoted-printable (RFC 2045
/// section 6.7): it has the escapes
/// [`crate::mime::looks_like_undecoded_quoted_printable`] looks for, or
/// several lines that end in a lone `=`, a soft line break that decoding
/// removes.
fn reads_as_quoted_printable(text: &str) -> bool {
    let soft_line_breaks = text
        .split('\n')
        .filter(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            line.ends_with('=') && !line.ends_with("==")
        })
        .count();
    soft_line_breaks >= 4 || crate::mime::looks_like_undecoded_quoted_printable(text)
}

/// Recounts the paperclip of each message whose stored files describe it as
/// it is, by the rule that leaves out only the images a body shows
/// ([`super::repo::is_a_file_part!`], the rule of 083 and 089, before
/// attachments held files of their own), and the conversations' file counts
/// with it. A JMAP message's files can describe a version it no longer is until
/// they're listed again, and a draft's files may be staged here instead.
fn recount_files(conn: &Connection) -> Result<()> {
    conn.execute_batch(concat!(
        "UPDATE messages SET has_attachments = EXISTS (
             SELECT 1 FROM attachments a WHERE a.message_id = messages.id AND ",
        super::repo::is_a_file_part!("a"),
        ")
         WHERE is_draft = 0
           AND EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = messages.id)
           AND (jmap_blob_id IS NULL OR jmap_attachments_blob_id IS jmap_blob_id
                OR body_state = 'cached')
           AND has_attachments IS NOT EXISTS (
               SELECT 1 FROM attachments a WHERE a.message_id = messages.id AND ",
        super::repo::is_a_file_part!("a"),
        ");
         UPDATE threads SET attachment_count = (
             SELECT COUNT(*) FROM messages m
             WHERE m.thread_id = threads.id AND m.has_attachments = 1)
         WHERE attachment_count IS NOT (
             SELECT COUNT(*) FROM messages m
             WHERE m.thread_id = threads.id AND m.has_attachments = 1);"
    ))?;
    Ok(())
}

/// Lists the files of each sent message without any, from the MIME snapshot
/// sending kept of it ([`crate::mime::attachments_of`]), as sending stores
/// them now. A message whose snapshot is gone or unreadable stays as it was.
fn list_sent_files(conn: &Connection) -> Result<()> {
    let sent: Vec<(i64, String)> = conn
        .prepare(
            "SELECT id, raw_path FROM messages m
             WHERE is_draft = 0 AND raw_path LIKE '%.outgoing.eml'
               AND NOT EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = m.id)",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut insert = conn.prepare(
        "INSERT INTO attachments (
           message_id, part_id, filename, mime_type, size, content_id, is_inline
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for (message_id, path) in sent {
        let Some(files) = std::fs::read(&path)
            .ok()
            .and_then(|raw| crate::mime::attachments_of(&raw).ok())
        else {
            continue;
        };
        for file in files {
            insert.execute(rusqlite::params![
                message_id,
                file.part_id,
                file.filename,
                file.mime_type,
                file.size,
                file.content_id,
                file.is_inline,
            ])?;
        }
    }
    Ok(())
}

/// Gives each label whose keyword its server refuses the keyword a new label
/// of its name gets: one with letters beyond ASCII, which no server takes, or
/// on JMAP one with `/` or `~`, which went into the JSON Pointer of the change
/// unescaped, and which Cyrus refuses too. Its queued changes carry the new
/// keyword, and mail of an IMAP or JMAP account that has the label here and a
/// copy on the server is labelled there again, as the server's copy is
/// without it.
fn rekey_labels(conn: &Connection) -> Result<()> {
    let mut labels = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT l.id, l.name, l.owner_account_id, l.keyword,
                    a.mail_protocol IS 'jmap'
             FROM labels l LEFT JOIN accounts a ON a.id = l.owner_account_id
             WHERE l.is_auto = 0 ORDER BY l.id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let keyword: String = row.get(3)?;
            let jmap: bool = row.get(4)?;
            if !super::repo::labels::is_atom(&keyword) || (jmap && keyword.contains(['/', '~'])) {
                labels.push((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ));
            }
        }
    }
    let now = crate::models::now_ms();
    for (id, name, owner_account_id) in labels {
        let keyword = super::repo::labels::unused_keyword(conn, &name, owner_account_id)?;
        conn.execute(
            "UPDATE labels SET keyword = ?2 WHERE id = ?1",
            rusqlite::params![id, keyword],
        )?;
        conn.execute(
            "UPDATE pending_actions SET payload = json_set(payload, '$.keyword', ?2)
             WHERE kind IN ('add_label', 'remove_label')
               AND json_extract(payload, '$.labelId') = ?1",
            rusqlite::params![id, keyword],
        )?;
        conn.execute(
            "INSERT INTO pending_actions (
               account_id, kind, message_id, thread_id, payload, created_at
             )
             SELECT m.account_id, 'add_label', m.id, m.thread_id,
                    json_object('labelId', ?1, 'keyword', ?2), ?4
             FROM message_labels ml
             JOIN messages m ON m.id = ml.message_id
             JOIN accounts a ON a.id = m.account_id
             WHERE ml.label_id = ?1 AND m.account_id IS ?3
               AND ((a.mail_protocol = 'imap' AND m.uid IS NOT NULL)
                    OR (a.mail_protocol = 'jmap' AND m.jmap_id IS NOT NULL))
               AND NOT EXISTS (
                 SELECT 1 FROM pending_actions queued
                 WHERE queued.message_id = m.id AND queued.kind = 'add_label'
                   AND queued.state IN ('pending', 'inflight')
                   AND json_extract(queued.payload, '$.labelId') = ?1
               )
             ORDER BY m.id",
            rusqlite::params![id, keyword, owner_account_id, now],
        )?;
    }
    Ok(())
}

/// Conversations snoozed before Flectar Mail Sync reach the user's other
/// devices too, like those snoozed since. The local mail account never syncs.
fn sync_existing_snoozes(conn: &Connection) -> Result<()> {
    let snoozes: Vec<(i64, i64, i64)> = conn
        .prepare(
            "SELECT s.thread_id, s.account_id, s.wake_at FROM snoozes s
             JOIN accounts a ON a.id = s.account_id
             WHERE a.mail_protocol <> 'local'
               AND NOT EXISTS (SELECT 1 FROM synced_snoozes ss WHERE ss.thread_id = s.thread_id)",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (thread_id, account_id, wake_at) in snoozes {
        let anchor = super::repo::snoozes::anchor(conn, thread_id)?.to_string();
        conn.execute(
            "INSERT INTO synced_snoozes (sync_id, account_id, anchor, wake_at, thread_id)
             VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4)",
            rusqlite::params![account_id, anchor, wake_at, thread_id],
        )?;
    }
    Ok(())
}

/// Finds the codes in received mail stored before codes were looked for,
/// the way new mail is read. Only mail whose subject or preview mentions a
/// code or a sign-in is read in full, so the upgrade stays quick.
fn find_verification_codes(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("may_hold_verification_code", 2, flags, |ctx| {
        Ok(crate::verification_code::mentioned(
            &ctx.get::<String>(0)?,
            &ctx.get::<String>(1)?,
        ))
    })?;
    conn.create_scalar_function("find_verification_code", 4, flags, |ctx| {
        Ok(super::repo::messages::find_verification_code(
            &ctx.get::<String>(0)?,
            ctx.get::<Option<String>>(1)?.as_deref(),
            ctx.get::<Option<String>>(2)?.as_deref(),
            &ctx.get::<String>(3)?,
        ))
    })?;
    let found = conn.execute_batch(
        "UPDATE messages SET verification_code = find_verification_code(
           subject,
           (SELECT text_body FROM message_bodies WHERE message_id = messages.id),
           (SELECT html_body FROM message_bodies WHERE message_id = messages.id),
           snippet)
         WHERE is_outgoing = 0 AND is_draft = 0
           AND may_hold_verification_code(subject, snippet);",
    );
    for (name, arguments) in [
        ("may_hold_verification_code", 2),
        ("find_verification_code", 4),
    ] {
        conn.remove_function(name, arguments)?;
    }
    Ok(found?)
}

/// Rewrites stored snippets the way new ones are made. SQLite calls back into
/// the snippet builders, so rows stream through without being loaded at once
/// and only the ones that change are written.
///
/// A Gmail snippet holding `&` may still be HTML-escaped. Every path that
/// stores a body-derived snippet also stores the body, so a message with a
/// body takes its snippet from it again, and one without can only hold
/// Gmail's snippet, which is safe to decode.
fn clean_snippets(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function("make_snippet", 1, flags, |ctx| {
        Ok(crate::mime::make_snippet(&ctx.get::<String>(0)?))
    })?;
    conn.create_scalar_function("make_html_snippet", 1, flags, |ctx| {
        Ok(crate::mime::make_html_snippet(&ctx.get::<String>(0)?))
    })?;
    conn.create_scalar_function("make_body_snippet", 2, flags, |ctx| {
        Ok(crate::mime::make_body_snippet(
            ctx.get::<Option<String>>(0)?.as_deref(),
            ctx.get::<Option<String>>(1)?.as_deref(),
        ))
    })?;
    let converted = conn.execute_batch(
        "UPDATE messages SET snippet = COALESCE(
           NULLIF((SELECT make_body_snippet(b.text_body, b.html_body)
                   FROM message_bodies b WHERE b.message_id = messages.id), ''),
           make_html_snippet(snippet))
         WHERE snippet LIKE '%&%'
           AND account_id IN (SELECT id FROM accounts WHERE mail_protocol = 'gmail');
         UPDATE threads SET snippet = COALESCE(
           (SELECT snippet FROM messages WHERE thread_id = threads.id ORDER BY date DESC LIMIT 1), '')
         WHERE snippet LIKE '%&%'
           AND account_id IN (SELECT id FROM accounts WHERE mail_protocol = 'gmail');
         UPDATE messages SET snippet = make_snippet(snippet) WHERE snippet <> make_snippet(snippet);
         UPDATE threads SET snippet = make_snippet(snippet) WHERE snippet <> make_snippet(snippet);",
    );
    for (name, arguments) in [
        ("make_snippet", 1),
        ("make_html_snippet", 1),
        ("make_body_snippet", 2),
    ] {
        conn.remove_function(name, arguments)?;
    }
    Ok(converted?)
}

pub fn run(conn: &mut Connection) -> Result<()> {
    upgrade_to(conn, LATEST_VERSION)
}

/// Bring a store to `version` and no further: the schema an older build
/// left a store at.
pub(crate) fn run_to(conn: &mut Connection, version: i64) -> Result<()> {
    upgrade_to(conn, version)
}

fn upgrade_to(conn: &mut Connection, latest: i64) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > LATEST_VERSION {
        return Err(CoreError::Other(format!(
            "mail database schema {version} requires a newer application; open this profile with a compatible version. Existing data has not been changed."
        )));
    }
    // A connection of the app's has it; one opened by itself, as tests do,
    // gets it with the schema whose triggers call it.
    super::add_search_text(conn)?;

    if version == 0 && latest >= NEW_STORE_VERSION && is_empty(conn)? {
        let tx = conn.transaction()?;
        tx.execute_batch(NEW_STORE)?;
        tx.pragma_update(None, "user_version", NEW_STORE_VERSION)?;
        tx.commit()?;
        tracing::info!(version = NEW_STORE_VERSION, "made a new mail db");
        return apply_steps(conn, NEW_STORE_VERSION, latest);
    }
    apply_steps(conn, version, latest)
}

fn is_empty(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sqlite_master)",
        [],
        |row| row.get(0),
    )?)
}

/// The steps after `version` up to `latest`.
fn apply_steps(conn: &mut Connection, version: i64, latest: i64) -> Result<()> {
    for (index, migration) in MIGRATIONS
        .iter()
        .enumerate()
        .take(latest as usize)
        .skip(version as usize)
    {
        let target = (index + 1) as i64;
        apply(conn, migration, target)?;
        tracing::info!(version = target, "applied mail db migration");
    }
    Ok(())
}

fn apply(conn: &mut Connection, migration: &Migration, target: i64) -> Result<()> {
    match migration {
        Migration::Plain(sql) => {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            convert(&tx, target)?;
            tx.pragma_update(None, "user_version", target)?;
            tx.commit()?;
            Ok(())
        }
        Migration::TableRebuild(sql) => rebuild(conn, sql, target),
    }
}

fn rebuild(conn: &mut Connection, sql: &str, target: i64) -> Result<()> {
    rebuild_tables(conn, "mail", target, |tx| {
        tx.execute_batch(sql)?;
        convert(tx, target)
    })
}

/// Applies schema step `target` of the `store` database with foreign-key
/// enforcement off, as SQLite's procedure for rebuilding a referenced table
/// requires: dropping the old table then neither cascades into nor is
/// blocked by the referencing rows. The step only commits when it introduced
/// no foreign-key violation.
pub(super) fn rebuild_tables(
    conn: &mut Connection,
    store: &str,
    target: i64,
    step: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    let enforced: bool = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    // The setting is ignored inside a transaction, so change it first.
    conn.pragma_update(None, "foreign_keys", false)?;
    let applied = (|| -> Result<()> {
        let tx = conn.transaction()?;
        // Compare instead of requiring zero so a violation left by an older
        // build elsewhere in the profile cannot block this upgrade.
        let before = foreign_key_violations(&tx)?;
        step(&tx)?;
        let after = foreign_key_violations(&tx)?;
        if after > before {
            return Err(CoreError::Other(format!(
                "{store} database migration {target} would orphan existing data; the profile has not been changed."
            )));
        }
        tx.pragma_update(None, "user_version", target)?;
        tx.commit()?;
        Ok(())
    })();
    let restored = conn.pragma_update(None, "foreign_keys", enforced);
    applied?;
    restored?;
    Ok(())
}

fn foreign_key_violations(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use std::collections::BTreeSet;

    fn fresh() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        run(&mut conn).unwrap();
        conn
    }

    /// A profile left at `version` by an older build.
    fn staged(version: i64) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        upgrade_to(&mut conn, version).unwrap();
        conn
    }

    /// A store made by every step up to `version`, as an older build made it.
    fn by_steps(version: i64) -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        crate::db::add_search_text(&conn).unwrap();
        apply_steps(&mut conn, 0, version).unwrap();
        conn
    }

    type Row = Vec<rusqlite::types::Value>;

    fn rows(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<Row>> {
        let mut statement = conn.prepare(sql)?;
        let columns = statement.column_count();
        statement
            .query_map([], |row| (0..columns).map(|at| row.get(at)).collect())?
            .collect()
    }

    /// The schema in its order, as type, name, table and SQL.
    fn schema(conn: &Connection) -> Vec<Row> {
        rows(
            conn,
            "SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY rowid",
        )
        .unwrap()
    }

    fn table_names(conn: &Connection) -> Vec<String> {
        conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// What [`NEW_STORE`] has to hold for `made`, a store at
    /// [`NEW_STORE_VERSION`]: its statements in their order, without what
    /// SQLite and the search tables make by themselves, and then its rows.
    fn new_store_file(made: &Connection) -> String {
        let objects: Vec<(String, String, Option<String>)> = made
            .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY rowid")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let is_virtual = |sql: &str| sql.starts_with("CREATE VIRTUAL TABLE");
        let search: Vec<&str> = objects
            .iter()
            .filter(|(_, _, sql)| sql.as_deref().is_some_and(is_virtual))
            .map(|(_, name, _)| name.as_str())
            .collect();
        let own: Vec<_> = objects
            .iter()
            .filter_map(|(kind, name, sql)| Some((kind.as_str(), name.as_str(), sql.as_deref()?)))
            .filter(|(kind, name, _)| {
                let of_search = search.iter().any(|table| {
                    name.strip_prefix(table)
                        .is_some_and(|rest| rest.starts_with('_'))
                });
                !name.starts_with("sqlite_") && !(*kind == "table" && of_search)
            })
            .collect();
        let mut file = format!(
            "-- The mail store as its first {NEW_STORE_VERSION} steps leave it, for a new store to start from.\n\
             -- Written by the test a_new_store_is_the_one_its_steps_make in migrations.rs.\n"
        );
        for (_, _, sql) in &own {
            file.push_str(sql);
            file.push_str(";\n");
        }
        for (_, table, _) in own
            .iter()
            .filter(|(kind, _, sql)| *kind == "table" && !is_virtual(sql))
        {
            let columns: Vec<String> = made
                .prepare(&format!("SELECT * FROM \"{table}\""))
                .unwrap()
                .column_names()
                .map(str::to_owned)
                .collect();
            let quoted: Vec<_> = columns
                .iter()
                .map(|name| format!("quote({name})"))
                .collect();
            let values = quoted.join(" || ', ' || ");
            let values: Vec<String> = made
                .prepare(&format!("SELECT {values} FROM \"{table}\""))
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            for values in values {
                let columns = columns.join(", ");
                file.push_str(&format!(
                    "INSERT INTO {table} ({columns}) VALUES ({values});\n"
                ));
            }
        }
        file
    }

    /// If this fails, a step up to [`NEW_STORE_VERSION`] was changed, or that
    /// version was, or a new SQLite writes its schema another way. With
    /// FLECTAR_WRITE_NEW_STORE=1 the test writes the file again. The next run
    /// then compares it.
    #[test]
    fn a_new_store_is_the_one_its_steps_make() {
        let stepped = by_steps(NEW_STORE_VERSION);
        if std::env::var_os("FLECTAR_WRITE_NEW_STORE").is_some() {
            let path = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/db/migrations/new_store.sql"
            );
            std::fs::write(path, new_store_file(&stepped)).unwrap();
            return;
        }
        let hint = "run this test with FLECTAR_WRITE_NEW_STORE=1 to write new_store.sql again";
        // The steps after the file have to leave the same store on both.
        for to in BTreeSet::from([NEW_STORE_VERSION, LATEST_VERSION]) {
            let (stepped, new) = (by_steps(to), staged(to));
            let (steps, file) = (schema(&stepped), schema(&new));
            for (steps, file) in steps.iter().zip(&file) {
                assert_eq!(steps, file, "the schema differs: {hint}");
            }
            assert_eq!(steps.len(), file.len(), "the schema differs: {hint}");
            for table in table_names(&stepped) {
                // A search table without its text can't be read as a whole, in
                // neither store. Its own tables are compared by themselves.
                let read = |conn| {
                    rows(conn, &format!("SELECT * FROM \"{table}\""))
                        .map_err(|error| error.to_string())
                };
                assert_eq!(read(&stepped), read(&new), "{table} differs: {hint}");
            }
            for conn in [&stepped, &new] {
                let version: i64 = conn
                    .pragma_query_value(None, "user_version", |row| row.get(0))
                    .unwrap();
                assert_eq!(version, to);
            }
        }
        assert_eq!(new_store_file(&stepped), NEW_STORE, "{hint}");
    }

    #[test]
    fn only_an_empty_store_without_a_version_starts_from_the_file() {
        // One with something in it goes through the steps, and here the
        // first can't make its table.
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE accounts (own TEXT)")
            .unwrap();
        assert!(run(&mut conn).is_err());
        assert_eq!(table_names(&conn), ["accounts"]);

        // One an older build made is not made anew.
        let mut conn = staged(NEW_STORE_VERSION - 1);
        conn.execute("DELETE FROM labels", []).unwrap();
        run(&mut conn).unwrap();
        let labels: i64 = conn
            .query_row("SELECT COUNT(*) FROM labels", [], |row| row.get(0))
            .unwrap();
        assert_eq!(labels, 0);
    }

    #[test]
    fn a_contacts_note_loses_the_stray_r_and_stays_as_the_server_has_it() {
        use crate::db::repo::{contact_entries, contacts};
        // As beta 1 left a profile, and the version before the step.
        for version in [80, 115] {
            let mut conn = staged(version);
            let card = |note: &str| {
                crate::carddav::vcard::Card::parse(format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ada\r\nFN:Ada\r\nTEL:111\r\nNOTE:{note}\r\nEND:VCARD\r\n"
            ))
            .unwrap()
            };
            let as_sent = r"NOTE:Code 1234\r\n\r\nRing four\r\nor her\nfor beer\r\n";
            let read = contact_entries::store(&conn, None, &card(&as_sent[5..])).unwrap();
            // Its note was edited here: the card has the edit already.
            let edited = contact_entries::store(&conn, None, &card(r"My other\nCall her")).unwrap();
            // As the note was read before.
            conn.execute(
                "UPDATE contact_entries SET notes = ?2 WHERE id = ?1",
                rusqlite::params![read, "Code 1234r\nr\nRing fourr\nor her\nfor beerr"],
            )
            .unwrap();

            let own_revision: i64 = conn
                .query_row(
                    "SELECT revision FROM contact_entries WHERE id = ?1",
                    [edited],
                    |row| row.get(0),
                )
                .unwrap();

            run(&mut conn).unwrap();

            let mut contact = contacts::get_record(&conn, read).unwrap().unwrap();
            assert_eq!(contact.notes, "Code 1234\n\nRing four\nor her\nfor beer");
            let own = contacts::get_record(&conn, edited).unwrap().unwrap();
            assert_eq!(own.notes, "My other\nCall her");
            assert_eq!(own.details.revision, own_revision);
            // Another field's edit leaves the server's note as it is.
            contact.details.phones[0].value = "222".into();
            contact_entries::save(&conn, &contact).unwrap();
            let document: String = conn
                .query_row(
                    "SELECT document FROM contact_entries WHERE id = ?1",
                    [read],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(document.contains("222"), "{document}");
            assert!(document.contains(as_sent), "{document}");
            // It runs once.
            let revision = || {
                contacts::get_record(&conn, read)
                    .unwrap()
                    .unwrap()
                    .details
                    .revision
            };
            let before = revision();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                LATEST_VERSION
            );
            contact_entries::read_again(&conn).unwrap();
            assert_eq!(revision(), before);
        }
    }

    fn application_tables(conn: &Connection) -> BTreeSet<String> {
        conn.prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'table'
               AND name NOT LIKE 'sqlite_%'
               AND name NOT LIKE 'messages_fts_%'
               AND name NOT LIKE 'attachment_files_fts_%'
               AND name NOT LIKE 'attachment_text_fts_%'
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    /// One account with two folders, a thread, and a message, written in the
    /// shape of whichever schema version `conn` is at.
    fn seed_mail_graph(conn: &Connection) {
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        if version >= 15 {
            conn.execute(
                "INSERT INTO accounts (
                   id, email, provider, auth_kind, mail_protocol, username, incoming_host,
                   incoming_port, smtp_host, smtp_port, created_at, settings_json
                 ) VALUES (1, 'me@test.dev', 'generic', 'password', 'imap', 'me', 'h', 993,
                           'h', 587, 0, '{}')",
                [],
            )
            .unwrap();
        } else {
            conn.execute(
                "INSERT INTO accounts (
                   id, email, provider, auth_kind, username, imap_host, imap_port,
                   smtp_host, smtp_port, created_at
                 ) VALUES (1, 'me@test.dev', 'imap', 'password', 'me', 'h', 993, 'h', 587, 0)",
                [],
            )
            .unwrap();
        }
        let folder_path = if version >= 14 { "path" } else { "imap_name" };
        conn.execute(
            &format!(
                "INSERT INTO folders (id, account_id, {folder_path}, role)
                 VALUES (1, 1, 'INBOX', 'inbox'), (2, 1, 'STARRED', NULL)"
            ),
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm) VALUES (1, 1, 'schema')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (
               id, account_id, thread_id, folder_id, uid, subject, from_addr,
               to_json, cc_json, date, snippet
             ) VALUES (
               1, 1, 1, 1, 7, 'Schema contract', 'sender@test.dev', '[]', '[]', 1,
               'freshprofileterm'
             )",
            [],
        )
        .unwrap();
    }

    #[test]
    fn fresh_schema_has_the_canonical_mail_contract() {
        let conn = fresh();
        let expected = [
            "accounts",
            "agent_activity",
            "agent_activity_actions",
            "agent_activity_labels",
            "agent_drafts",
            "ai_usage_events",
            "app_key_shares",
            "app_settings",
            "auto_replies",
            "attachment_files_fts",
            "attachment_messages",
            "attachment_text_fts",
            "attachments",
            "blocked_senders",
            "bodies_to_read_again",
            "contact_accounts",
            "contact_entries",
            "contact_values",
            "contact_photos",
            "carddav_addressbooks",
            "carddav_config",
            "carddav_objects",
            "contacts",
            "contact_learning_state",
            "copied_authentication_results",
            "cross_store_operations",
            "device_sync",
            "device_sync_local",
            "device_sync_mirror",
            "device_sync_outbox",
            "draft_attachments",
            "draft_missing_files",
            "drafts_meta",
            "ews_folders",
            "ews_sync_state",
            "folders",
            "gmail_history_threads",
            "gmail_labels",
            "gmail_sync_state",
            "html_bodies_to_read_again",
            "ignored_mail",
            "ignored_message_ids",
            "jmap_address_books",
            "jmap_card_books",
            "jmap_cards",
            "jmap_contact_accounts",
            "jmap_full_sync_stored",
            "jmap_sync_state",
            "labels",
            "link_services",
            "list_columns",
            "mail_rules",
            "mail_transfers",
            "message_bodies",
            "message_embeddings",
            "message_folders",
            "message_id_floor",
            "message_labels",
            "message_refs",
            "message_translations",
            "messages",
            "messages_fts",
            "messages_to_index_again",
            "mute_keywords",
            "notification_outbox",
            "oldest_first_lists",
            "open_message_parts",
            "open_messages",
            "pending_actions",
            "pop3_sync_state",
            "pop3_uidls",
            "read_only_here",
            "refused_recipients",
            "reply_reminders",
            "returned_receipts",
            "route_cache",
            "sender_identities",
            "server_rule_mirrors",
            "server_rules",
            "sign_in_arrivals",
            "sign_in_holds",
            "sign_in_shares",
            "snippets",
            "snoozes",
            "sync_failures",
            "synced_send_files_gone",
            "synced_sends",
            "synced_snoozes",
            "text_readings",
            "text_readings_kept_from",
            "text_repairs",
            "threads",
            "unfinished_recipients",
            "written_bodies",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        assert_eq!(application_tables(&conn), expected);
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            LATEST_VERSION
        );

        let index_columns = |name: &str| {
            conn.prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                .unwrap()
                .query_map([name], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(
            index_columns("idx_messages_thread_folder_account"),
            ["thread_id", "folder_id", "account_id"]
        );
        assert_eq!(index_columns("idx_messages_body_fetching"), ["id"]);
        assert_eq!(
            index_columns("idx_messages_pending_body_page"),
            ["folder_id", "date", "id"]
        );
        assert_eq!(
            index_columns("idx_messages_gmail_pending_body"),
            ["account_id", "date", "id"]
        );
        assert_eq!(
            index_columns("idx_messages_ews_pending_body"),
            ["account_id", "date", "id"]
        );
        assert_eq!(index_columns("idx_contacts_unfolded"), ["id"]);
        assert_eq!(
            index_columns("idx_threads_unread"),
            ["account_id", "starred_count"]
        );

        for forbidden in [
            "calendar_events",
            "calendars",
            "caldav_config",
            "calendar_connections",
        ] {
            assert!(!application_tables(&conn).contains(forbidden));
        }
        let seeded: i64 = conn
            .query_row("SELECT COUNT(*) FROM labels WHERE is_auto = 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(seeded, 4);

        let violations = conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_some();
        assert!(!violations);
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
    }

    #[test]
    fn pending_body_index_upgrade_includes_existing_rows_and_tracks_completion() {
        let mut conn = staged(10);
        seed_mail_graph(&conn);
        run(&mut conn).unwrap();
        let indexed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages INDEXED BY idx_messages_pending_body_page
                 WHERE uid IS NOT NULL AND body_state = 'none'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed, 1);
        conn.execute("UPDATE messages SET body_state = 'cached' WHERE id = 1", [])
            .unwrap();
        let indexed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages INDEXED BY idx_messages_pending_body_page
                 WHERE uid IS NOT NULL AND body_state = 'none'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed, 0);
    }

    #[test]
    fn jmap_attachment_listing_upgrade_keeps_what_header_sync_listed() {
        let mut conn = staged(16);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "UPDATE messages SET jmap_id = 'email-1', jmap_blob_id = 'blob-1', has_attachments = 1
             WHERE id = 1;
             INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date, has_attachments)
             VALUES (2, 1, 1, 1, 'Not on a JMAP server', 2, 1);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let markers = conn
            .prepare("SELECT id, jmap_attachments_blob_id FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<(i64, Option<String>)>>>()
            .unwrap();
        assert_eq!(markers, [(1, Some("blob-1".to_owned())), (2, None)]);
        let queued = |conn: &Connection| {
            conn.query_row(
                "SELECT COUNT(*) FROM messages INDEXED BY idx_messages_jmap_attachments_pending
                 WHERE has_attachments = 1 AND body_state <> 'cached'
                   AND jmap_blob_id IS NOT NULL AND jmap_attachments_blob_id IS NOT jmap_blob_id",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(queued(&conn), 0);
        conn.execute(
            "UPDATE messages SET jmap_blob_id = 'blob-2' WHERE id = 1",
            [],
        )
        .unwrap();
        assert_eq!(queued(&conn), 1);
        conn.execute("UPDATE messages SET body_state = 'cached' WHERE id = 1", [])
            .unwrap();
        assert_eq!(queued(&conn), 0);
    }

    #[test]
    fn mark_read_upgrade_keeps_the_choice() {
        for (stored, expected) in [
            ("false", crate::models::MarkRead::Never),
            ("true", crate::models::MarkRead::Immediately),
        ] {
            let mut conn = staged(36);
            conn.execute(
                "INSERT INTO app_settings (key, value) VALUES ('settings', ?1)",
                [format!(
                    "{{\"theme\":\"snow\",\"undoSendSeconds\":20,\"loadRemoteImages\":true,\"markReadOnOpen\":{stored}}}"
                )],
            )
            .unwrap();
            run(&mut conn).unwrap();
            let value: String = conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = 'settings'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!value.contains("markReadOnOpen"), "{value}");
            let settings = super::super::repo::settings::get(&conn).unwrap();
            assert_eq!(settings.mark_read, expected);
            assert_eq!(settings.theme, "snow");
        }
        // Settings that never stored it keep the default.
        let mut conn = staged(36);
        conn.execute(
            "INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"theme\":\"snow\",\"undoSendSeconds\":20,\"loadRemoteImages\":true}')",
            [],
        )
        .unwrap();
        run(&mut conn).unwrap();
        assert_eq!(
            super::super::repo::settings::get(&conn).unwrap().mark_read,
            crate::models::MarkRead::Immediately
        );
    }

    #[test]
    fn snippet_upgrade_puts_stored_previews_on_one_line() {
        let mut conn = staged(18);
        seed_mail_graph(&conn);
        conn.execute(
            "UPDATE messages SET snippet = '\nDear Partner,\r\n\n  As reported' WHERE id = 1",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE threads SET snippet = 'View this post\non the web' WHERE id = 1",
            [],
        )
        .unwrap();
        run(&mut conn).unwrap();
        let snippets: (String, String) = conn
            .query_row(
                "SELECT m.snippet, t.snippet FROM messages m JOIN threads t ON t.id = m.thread_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            snippets,
            (
                "Dear Partner, As reported".into(),
                "View this post on the web".into()
            )
        );
    }

    #[test]
    fn snippet_upgrade_decodes_only_escaped_gmail_snippets() {
        let mut conn = staged(18);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "UPDATE messages SET snippet = 'Fish &amp; chips' WHERE id = 1;
             INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (2, 'me@gmail.test', 'gmail', 'oauth2', 'gmail', 'me', 'h', 993,
                       'h', 587, 0, '{}');
             INSERT INTO folders (id, account_id, path, role) VALUES (3, 2, 'INBOX', 'inbox');
             INSERT INTO threads (id, account_id, snippet)
             VALUES (2, 2, 'Tom & Jerry <tj@example.com>'), (3, 2, 'It&#39;s here');
             INSERT INTO messages (
               id, account_id, thread_id, folder_id, subject, from_addr, to_json, cc_json,
               date, snippet
             ) VALUES
               (2, 2, 2, 3, 'Hydrated', 'a@test.dev', '[]', '[]', 1,
                'Tom & Jerry <tj@example.com>'),
               (3, 2, 3, 3, 'Headers only', 'a@test.dev', '[]', '[]', 1, 'It&#39;s here');
             INSERT INTO message_bodies (message_id, text_body)
             VALUES (2, 'Tom & Jerry <tj@example.com>');",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let snippets = |table: &str| -> Vec<String> {
            conn.prepare(&format!("SELECT snippet FROM {table} ORDER BY id"))
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(
            snippets("messages"),
            [
                "Fish &amp; chips",
                "Tom & Jerry <tj@example.com>",
                "It's here"
            ]
        );
        assert_eq!(
            snippets("threads"),
            ["", "Tom & Jerry <tj@example.com>", "It's here"]
        );
    }

    #[test]
    fn verification_code_upgrade_reads_stored_received_mail() {
        let mut conn = staged(20);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "UPDATE messages SET subject = 'Your Acme code',
               snippet = 'Your verification code is 482913' WHERE id = 1;
             INSERT INTO messages (
               id, account_id, thread_id, folder_id, subject, from_addr, to_json, cc_json,
               date, snippet, body_state, is_outgoing
             ) VALUES
               (2, 1, 1, 1, 'Please verify your device', 'a@test.dev', '[]', '[]', 2,
                'To complete the sign in, enter the', 'cached', 0),
               (3, 1, 1, 1, 'Re: Your Acme code', 'me@test.dev', '[]', '[]', 3,
                'Your verification code is 482913', 'none', 1),
               (4, 1, 1, 1, 'Weekly report', 'a@test.dev', '[]', '[]', 4,
                'Requests were up 18% in 2026', 'none', 0);
             INSERT INTO message_bodies (message_id, text_body) VALUES (2,
               'To complete the sign in, enter the verification code.
                Verification code: 551203');",
        )
        .unwrap();
        upgrade_to(&mut conn, 21).unwrap();
        let codes = conn
            .prepare("SELECT verification_code FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            codes,
            [
                Some("482913".to_owned()),
                Some("551203".to_owned()),
                None,
                None
            ]
        );
    }

    #[test]
    fn html_bodies_upgrade_notes_where_their_reading_starts() {
        let mut conn = staged(85);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO messages (
               id, account_id, thread_id, folder_id, subject, from_addr, to_json, cc_json,
               date, body_state
             ) VALUES
               (2, 1, 1, 1, 'html only', 'a@test.dev', '[]', '[]', 2, 'cached'),
               (3, 1, 1, 1, 'plain', 'a@test.dev', '[]', '[]', 3, 'cached');
             INSERT INTO message_bodies (message_id, text_body, html_body) VALUES
               (2, NULL, '<p>Hi</p>'),
               (3, 'Hi' || char(13, 10), NULL);",
        )
        .unwrap();

        upgrade_to(&mut conn, 86).unwrap();

        // Above every body kept, which the app reads, not the upgrade.
        let below: i64 = conn
            .query_row("SELECT below FROM html_bodies_to_read_again", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(below, 4);
        let text: Option<String> = conn
            .query_row(
                "SELECT text_body FROM message_bodies WHERE message_id = 2",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(text, None);
        // Without mail, there is nothing to read.
        let fresh_notes: i64 = fresh()
            .query_row(
                "SELECT COUNT(*) FROM html_bodies_to_read_again",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(fresh_notes, 0);
    }

    #[test]
    fn search_upgrade_notes_where_indexing_again_starts() {
        let mut conn = staged(119);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO attachments (id, message_id, filename) VALUES (1, 1, '十二月会议.pdf')",
        )
        .unwrap();
        let named = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT count(*) FROM attachment_files_fts WHERE attachment_files_fts MATCH ?1",
                [crate::search::starting("会议")],
                |row| row.get(0),
            )
            .unwrap()
        };

        upgrade_to(&mut conn, 120).unwrap();

        // The upgrade itself indexes nothing: the app does it afterwards.
        let below: i64 = conn
            .query_row("SELECT below FROM messages_to_index_again", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!((below, named(&conn)), (2, 0));
        // Files that come, and changes to their mail, are cut up from now on.
        conn.execute(
            "INSERT INTO attachments (id, message_id, filename) VALUES (2, 1, '新会议.pdf')",
            [],
        )
        .unwrap();
        assert_eq!(named(&conn), 1);
        conn.execute(
            "UPDATE attachments SET filename = '下次会议.pdf' WHERE id = 1",
            [],
        )
        .unwrap();
        assert_eq!(named(&conn), 2);
        conn.execute("UPDATE attachments SET filename = 'a.pdf'", [])
            .unwrap();
        assert_eq!(named(&conn), 0);
        conn.execute("UPDATE messages SET subject = '十二月会议'", [])
            .unwrap();
        assert_eq!(named(&conn), 2);
        // Without mail, there is nothing to index again.
        let fresh_notes: i64 = fresh()
            .query_row("SELECT COUNT(*) FROM messages_to_index_again", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(fresh_notes, 0);
    }

    #[test]
    fn authentication_upgrade_clears_every_result_and_code() {
        // From the schema of 0.1.0-beta.1, and from the one just before.
        for from in [80, 114] {
            authentication_upgrade_from(from);
        }
    }

    fn authentication_upgrade_from(from: i64) {
        let mut conn = staged(from);
        seed_mail_graph(&conn);
        // Account 1 is at some other server. Account 2 reads Gmail over
        // IMAP, 3 uses the Gmail API, and 4 and 5 read Microsoft mail over
        // IMAP. 5 reads it over Graph where the schema has that.
        conn.execute_batch(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES
               (2, 'b@test.dev', 'generic', 'password', 'imap', 'b', 'IMAP.Gmail.com', 993,
                'smtp.gmail.com', 587, 0, '{}'),
               (3, 'c@test.dev', 'gmail', 'oauth2', 'gmail', 'c', 'imap.gmail.com', 993,
                'smtp.gmail.com', 587, 0, '{}'),
               (4, 'd@test.dev', 'microsoft', 'oauth2', 'imap', 'd', 'outlook.office365.com',
                993, 'smtp.office365.com', 587, 0, '{}'),
               (5, 'e@test.dev', 'microsoft', 'oauth2', 'imap', 'e', '', 0, '', 0, 0, '{}');
             INSERT INTO account_authentication (account_id, messages, stamped)
             VALUES (1, 40, 40);
             INSERT INTO threads (id, account_id, subject_norm) VALUES
               (2, 2, 'b'), (3, 3, 'c'), (4, 4, 'd'), (5, 5, 'e');
             UPDATE messages SET sender_verification = 'domain', verification_code = '123456'
             WHERE id = 1;
             INSERT INTO messages (
               id, account_id, thread_id, subject, from_addr, to_json, cc_json, date,
               sender_verification, verification_code
             ) VALUES
               (2, 2, 2, 'b', 'a@test.dev', '[]', '[]', 2, 'domain', '123456'),
               (3, 3, 3, 'c', 'a@test.dev', '[]', '[]', 3, 'bimi', '123456'),
               (4, 4, 4, 'd', 'a@test.dev', '[]', '[]', 4, 'microsoft', '123456'),
               (5, 4, 4, 'e', 'a@test.dev', '[]', '[]', 5, 'brand', '123456'),
               (6, 5, 5, 'f', 'a@test.dev', '[]', '[]', 6, 'brand', '123456'),
               (7, 5, 5, 'g', 'a@test.dev', '[]', '[]', 7, 'domain', '123456'),
               (8, 3, 3, 'h', 'a@test.dev', '[]', '[]', 8, 'domain', '123456'),
               (9, 2, 2, 'i', 'a@test.dev', '[]', '[]', 9, '', '123456');",
        )
        .unwrap();

        if from >= 106 {
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'graph' WHERE id = 5",
                [],
            )
            .unwrap();
        }

        run(&mut conn).unwrap();

        let verified = |id: i64| -> (String, Option<String>) {
            conn.query_row(
                "SELECT sender_verification, verification_code FROM messages WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        for id in 1..=9 {
            assert_eq!(verified(id), (String::new(), None), "{id} from {from}");
        }
        assert!(!application_tables(&conn).contains("account_authentication"));
    }

    #[test]
    fn snooze_upgrade_shares_the_snoozes_made_before() {
        let mut conn = staged(30);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "UPDATE messages SET message_id = 'one@test.dev' WHERE id = 1;
             INSERT INTO messages (
               id, account_id, thread_id, folder_id, subject, from_addr, to_json, cc_json,
               date, snippet, message_id, is_draft
             ) VALUES (2, 1, 1, 1, 'Re: schema', 'me@test.dev', '[]', '[]', 2, '',
                       'draft@test.dev', 1);
             INSERT INTO snoozes (thread_id, account_id, wake_at) VALUES (1, 1, 4102444800000);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let (account, wake_at, anchor): (i64, i64, String) = conn
            .query_row(
                "SELECT account_id, wake_at, anchor FROM synced_snoozes WHERE thread_id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((account, wake_at), (1, 4102444800000));
        // Named by received mail, not by a draft only this device has.
        let anchor: serde_json::Value = serde_json::from_str(&anchor).unwrap();
        assert_eq!(anchor["messageId"], "one@test.dev");
    }

    #[test]
    fn jmap_full_sync_progress_upgrade_keeps_sync_states() {
        let mut conn = staged(17);
        seed_mail_graph(&conn);
        conn.execute(
            "INSERT INTO jmap_sync_state(account_id,mailbox_state,email_state)
             VALUES(1,'mailboxes','emails')",
            [],
        )
        .unwrap();
        run(&mut conn).unwrap();
        let states: (String, String, Option<String>) = conn
            .query_row(
                "SELECT mailbox_state,email_state,full_sync_state FROM jmap_sync_state",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(states, ("mailboxes".into(), "emails".into(), None));
        conn.execute(
            "INSERT INTO jmap_full_sync_stored(account_id,email_id) VALUES(1,'email-a')",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM accounts WHERE id=1", []).unwrap();
        let progress: i64 = conn
            .query_row("SELECT COUNT(*) FROM jmap_full_sync_stored", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(progress, 0);
    }

    #[test]
    fn relink_upgrade_flags_mail_an_earlier_switch_left() {
        let mut conn = staged(19);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (2, 'jmap@test.dev', 'generic', 'password', 'jmap', 'me', 'h', 993,
                       'h', 587, 0, '{}');
             INSERT INTO messages (id, account_id, thread_id, folder_id, uid, jmap_id,
                                   subject, date, is_outgoing)
             VALUES (2, 1, 1, 1, NULL, NULL, 'Left by a switch from JMAP', 1, 0),
                    (3, 1, 1, 1, NULL, NULL, 'Sent from this device', 1, 1),
                    (4, 1, 1, 1, NULL, NULL, 'Draft', 1, 0),
                    (5, 2, NULL, NULL, 9, NULL, 'Left by a switch to JMAP', 1, 0),
                    (6, 2, NULL, NULL, NULL, 'email-6', 'On the JMAP server', 1, 0),
                    (7, 2, NULL, NULL, NULL, NULL, 'Sent from this device', 1, 1);
             INSERT INTO drafts_meta (message_id) VALUES (4);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let waiting = conn
            .prepare(
                "SELECT id FROM messages INDEXED BY idx_messages_relink_pending
                 WHERE account_id IN (1, 2) AND relink_pending = 1",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(waiting, [2, 5]);
        let missing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM folders WHERE missing_on_server = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(missing, 0);
        assert!(
            conn.execute("UPDATE folders SET missing_on_server = 2 WHERE id = 2", [])
                .is_err()
        );
    }

    #[test]
    fn sender_identity_migration_preserves_account_ownership_and_seeds_primary() {
        let mut conn = staged(7);
        conn.execute(
            "INSERT INTO accounts (
               id,email,display_name,provider,auth_kind,username,imap_host,
               imap_port,smtp_host,smtp_port,created_at
             ) VALUES (1,'login@example.test','Login','gmail','oauth2','login',
                       '',993,'',465,123)",
            [],
        )
        .unwrap();

        run(&mut conn).unwrap();

        let row: (String, Option<String>, bool, bool, String) = conn
            .query_row(
                "SELECT email,display_name,is_primary,is_provider_default,
                        verification_status
                 FROM sender_identities WHERE account_id=1",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            row,
            (
                "login@example.test".into(),
                Some("Login".into()),
                true,
                true,
                "accepted".into(),
            )
        );
        let (source, delivery): (String, String) = conn
            .query_row(
                "SELECT source,delivery_status FROM sender_identities WHERE account_id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (source.as_str(), delivery.as_str()),
            ("provider", "unknown")
        );
    }

    #[test]
    fn contact_learning_migration_keeps_only_outgoing_suggestions() {
        let mut conn = staged(8);
        conn.execute(
            "INSERT INTO accounts (
               id,email,provider,auth_kind,username,imap_host,imap_port,
               smtp_host,smtp_port,created_at
             ) VALUES (1,'me@example.test','imap','password','me','h',993,'h',587,0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO contacts
               (id,email,name,send_count,recv_count,last_interacted,is_favorite,is_managed)
             VALUES
               (1,'saved@example.test','Saved',4,2,100,0,1),
               (2,'legacy@example.test','Legacy',0,9,200,0,0),
               (3,'dav@example.test','CardDAV',1,1,300,0,0),
               (4,'favorite@example.test','Favorite',2,1,400,1,0),
               (5,'sent@example.test','Sent',3,7,500,0,0),
               (6,'repaired@example.test','Repaired',0,4,600,0,0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO contact_accounts
               (contact_id,account_id,send_count,recv_count,last_interacted)
             VALUES
               (1,1,4,2,100),(2,1,0,9,200),(3,1,1,1,300),
               (4,1,2,1,400),(5,1,3,7,500),(6,1,2,4,600)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO carddav_addressbooks (id,account_id,url)
             VALUES (1,1,'https://dav.example.test/contacts/')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO carddav_objects
               (addressbook_id,contact_id,href,remote_exists,deleted)
             VALUES (1,3,'/contacts/dav.vcf',1,0)",
            [],
        )
        .unwrap();

        let before = crate::models::now_ms();
        // Migration 13 moves the profile columns checked here into entries.
        upgrade_to(&mut conn, 12).unwrap();
        let after = crate::models::now_ms();

        let contacts = conn
            .prepare(
                "SELECT id,send_count,recv_count,last_interacted,is_managed
                 FROM contacts ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            contacts,
            [
                (1, 4, 2, Some(100), true),
                (3, 1, 1, Some(300), false),
                (4, 2, 1, Some(400), true),
                (5, 3, 0, Some(500), false),
                (6, 2, 0, Some(600), false),
            ]
        );
        let account_affinity = conn
            .prepare(
                "SELECT contact_id,send_count,recv_count,last_interacted
                 FROM contact_accounts ORDER BY contact_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            account_affinity,
            [
                (1, 4, 2, Some(100)),
                (3, 1, 1, Some(300)),
                (4, 2, 1, Some(400)),
                (5, 3, 0, Some(500)),
                (6, 2, 0, Some(600)),
            ]
        );
        let boundaries: (i64, i64) = conn
            .query_row(
                "SELECT outgoing_since,incoming_since
                 FROM contact_learning_state WHERE account_id=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(boundaries.0, 0);
        assert!((before - 1_000..=after + 1_000).contains(&boundaries.1));

        conn.execute(
            "INSERT INTO accounts (
               id,email,provider,auth_kind,username,imap_host,imap_port,
               smtp_host,smtp_port,created_at
             ) VALUES (2,'new@example.test','imap','password','new','h',993,'h',587,0)",
            [],
        )
        .unwrap();
        let created: (i64, i64) = conn
            .query_row(
                "SELECT outgoing_since,incoming_since
                 FROM contact_learning_state WHERE account_id=2",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(created.0, 0);
        assert!((before - 1_000..=crate::models::now_ms() + 1_000).contains(&created.1));
    }

    #[test]
    fn folder_hierarchy_migration_preserves_existing_folders() {
        let mut conn = staged(9);
        conn.execute(
            "INSERT INTO accounts (
               id,email,provider,auth_kind,username,imap_host,imap_port,
               smtp_host,smtp_port,created_at
             ) VALUES (1,'me@example.test','imap','password','me','h',993,'h',587,0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders(id,account_id,imap_name,delimiter,role)
             VALUES(7,1,'Archive','/','archive')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO accounts (
               id,email,provider,auth_kind,mail_protocol,username,imap_host,imap_port,
               smtp_host,smtp_port,created_at
             ) VALUES (2,'jmap@example.test','imap','password','jmap','me','h',993,'h',587,0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders(id,account_id,imap_name,delimiter,role,jmap_id)
             VALUES(8,2,'Projects','/',NULL,'projects')",
            [],
        )
        .unwrap();

        run(&mut conn).unwrap();

        let hierarchy: (Option<i64>, bool) = conn
            .query_row(
                "SELECT parent_id,selectable FROM folders WHERE id=7",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(hierarchy, (None, true));
        let imap_rights: (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT a.can_create_top_level_mailbox, f.can_create_children,
                        f.can_rename, f.can_delete
                 FROM accounts a JOIN folders f ON f.account_id=a.id
                 WHERE a.id=1 AND f.id=7",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(imap_rights, (1, 1, 1, 1));
        let jmap_rights: (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT a.can_create_top_level_mailbox, f.can_create_children,
                        f.can_rename, f.can_delete
                 FROM accounts a JOIN folders f ON f.account_id=a.id
                 WHERE a.id=2 AND f.id=8",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(jmap_rights, (0, 0, 0, 0));
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            LATEST_VERSION
        );
    }

    #[test]
    fn fresh_schema_preserves_fts_contact_and_gmail_constraints() {
        let conn = fresh();
        seed_mail_graph(&conn);
        conn.execute(
            "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
             VALUES (1, 'Schema contract', 'sender@test.dev', '', 'freshprofileterm')",
            [],
        )
        .unwrap();
        let matches = |term: &str| {
            conn.query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                params![term],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(matches("freshprofileterm"), 1);
        conn.execute("DELETE FROM messages_fts WHERE rowid = 1", [])
            .unwrap();
        assert_eq!(matches("freshprofileterm"), 0);

        conn.execute(
            "INSERT INTO contacts (email) VALUES ('Person@Example.com')",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO contacts (email) VALUES ('person@example.com')",
                []
            )
            .is_err()
        );

        conn.execute(
            "INSERT INTO message_folders (message_id, folder_id) VALUES (1, 1), (1, 2)",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO message_folders (message_id, folder_id) VALUES (1, 2)",
                [],
            )
            .is_err()
        );
    }

    #[test]
    fn upgrade_splits_merged_provider_labels_by_account_without_losing_membership() {
        let mut conn = staged(6);
        seed_mail_graph(&conn);
        conn.execute(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, username, imap_host, imap_port,
               smtp_host, smtp_port, created_at
             ) VALUES (2, 'other@test.dev', 'gmail', 'oauth2', 'other', '', 993, '', 587, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE accounts SET provider = 'gmail', auth_kind = 'oauth2' WHERE id = 1",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, imap_name) VALUES (3, 2, 'Travel')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm) VALUES (2, 2, 'travel')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (
               id, account_id, thread_id, folder_id, uid, subject, from_addr,
               to_json, cc_json, date, snippet
             ) VALUES (2, 2, 2, 3, 8, 'Trip', 'sender@test.dev', '[]', '[]', 2, '')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO labels (id, name, color, keyword, position)
             VALUES (20, 'Travel', '#123456', 'Travel', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_labels (message_id, label_id) VALUES (1, 20), (2, 20)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gmail_labels (
               account_id, provider_id, name, kind, folder_id, local_label_id,
               background_color
             ) VALUES
               (1, 'Label_A', 'Travel', 'user', NULL, 20, '#111111'),
               (2, 'Label_B', 'Travel', 'user', 3, 20, '#222222')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pending_actions (
               account_id, kind, message_id, thread_id, payload, created_at
             ) VALUES (2, 'add_label', 2, 2, '{\"labelId\":20}', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO split_rules (id, name, query_json)
             VALUES (9, 'Travel mail', '{\"labels\":[20,999]}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (
               'settings',
               '{\"aiAutomationRules\":[
                  {\"id\":\"travel\",\"enabled\":true,\"actions\":[
                    {\"kind\":\"add_label\",\"value\":\"20\"}
                  ]},
                  {\"id\":\"read\",\"enabled\":true,\"actions\":[
                    {\"kind\":\"mark_read\",\"value\":\"\"}
                  ]}
                ]}'
             )",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, username, imap_host, imap_port,
               smtp_host, smtp_port, created_at
             ) VALUES (3, 'unlinked@test.dev', 'gmail', 'oauth2', 'unlinked', '', 993, '', 587, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pending_actions (
               account_id, kind, message_id, thread_id, payload, created_at
             ) VALUES (3, 'add_label', NULL, NULL, '{\"labelId\":20}', 2)",
            [],
        )
        .unwrap();

        run(&mut conn).unwrap();

        let bindings = conn
            .prepare(
                "SELECT gl.account_id, gl.local_label_id, l.owner_account_id, l.color
                   FROM gmail_labels gl JOIN labels l ON l.id = gl.local_label_id
                  WHERE gl.provider_id IN ('Label_A', 'Label_B')
                  ORDER BY gl.account_id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(bindings.len(), 2);
        assert_ne!(bindings[0].1, bindings[1].1);
        assert_eq!(bindings[0].0, bindings[0].2);
        assert_eq!(bindings[1].0, bindings[1].2);
        assert_eq!(bindings[0].3, "#111111");
        assert_eq!(bindings[1].3, "#222222");

        let memberships = conn
            .prepare(
                "SELECT m.account_id, ml.label_id
                   FROM message_labels ml JOIN messages m ON m.id = ml.message_id
                  ORDER BY m.account_id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(memberships, vec![(1, bindings[0].1), (2, bindings[1].1)]);
        let queued_label_id: i64 = conn
            .query_row(
                "SELECT json_extract(payload, '$.labelId') FROM pending_actions WHERE account_id = 2",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(queued_label_id, bindings[1].1);
        // Split rules made way for rules that show mail in a tab (050).
        let split_rules: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'split_rules')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!split_rules);
        let automation_states: String = conn
            .query_row(
                "SELECT json_extract(value, '$.aiAutomationRules')
                   FROM app_settings WHERE key = 'settings'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let automation_states: serde_json::Value =
            serde_json::from_str(&automation_states).unwrap();
        assert_eq!(automation_states[0]["enabled"], false);
        assert_eq!(automation_states[1]["enabled"], true);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE account_id = 3",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM message_labels", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert!(
            conn.prepare("PRAGMA foreign_key_check")
                .unwrap()
                .query([])
                .unwrap()
                .next()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn memory_upgrade_repairs_legacy_contacts_in_multiple_batches() {
        let mut conn = staged(3);
        seed_mail_graph(&conn);
        for id in 1..=600 {
            conn.execute(
                "INSERT INTO contacts(id, name, email, send_count)
                 VALUES(?1, 'Café', ?2, 1)",
                params![id, format!("person-{id}@example.com")],
            )
            .unwrap();
        }
        run(&mut conn).unwrap();
        crate::db::repo::contacts::backfill_folded(&conn).unwrap();
        let repaired: i64 = conn
            .query_row(
                "SELECT count(*) FROM contacts WHERE folded LIKE 'cafe person-%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(repaired, 600);
        let changes = conn.total_changes();
        run(&mut conn).unwrap();
        crate::db::repo::contacts::backfill_folded(&conn).unwrap();
        assert_eq!(conn.total_changes(), changes);
        assert_eq!(
            conn.query_row("SELECT count(*) FROM messages", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn attachment_upgrade_preserves_mail_and_reconciles_only_once() {
        let mut conn = staged(1);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO attachments(id,message_id,part_id,filename,mime_type,size,file_path)
             VALUES(42,1,'2','Café-budget.txt','text/plain',17,'/private/cached-copy');
             INSERT INTO jmap_sync_state(account_id,mailbox_state,email_state,identity_state)
             VALUES(1,'mailboxes-before','emails-before','identities-before');",
        )
        .unwrap();

        run(&mut conn).unwrap();
        let attachment: (i64, String, String, Option<String>) = conn
            .query_row(
                "SELECT message_id,part_id,file_path,jmap_blob_id FROM attachments WHERE id=42",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            attachment,
            (1, "2".into(), "/private/cached-copy".into(), None)
        );
        let metadata_matches = |term: &str| {
            conn.query_row(
                "SELECT count(*) FROM attachment_files_fts WHERE attachment_files_fts MATCH ?1",
                [term],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(metadata_matches("cafe"), 1);
        assert_eq!(metadata_matches("schema"), 1);
        let state: (String, Option<String>, String) = conn.query_row(
            "SELECT mailbox_state,email_state,identity_state FROM jmap_sync_state WHERE account_id=1",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        ).unwrap();
        assert_eq!(
            state,
            ("mailboxes-before".into(), None, "identities-before".into())
        );
        conn.execute_batch(
            "UPDATE jmap_sync_state SET email_state='emails-reconciled' WHERE account_id=1;
             UPDATE attachments SET jmap_blob_id='blob-1' WHERE id=42;
             INSERT INTO attachment_text_fts(rowid,content) VALUES(42,'indexed-content');",
        )
        .unwrap();
        // Opening an already-upgraded profile neither resets its cursor nor
        // rebuilds/drops downloaded attachment identities or their text index.
        run(&mut conn).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT email_state FROM jmap_sync_state WHERE account_id=1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "emails-reconciled"
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM attachment_text_fts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        conn.execute(
            "UPDATE attachments SET jmap_blob_id='blob-2' WHERE id=42",
            [],
        )
        .unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM attachment_text_fts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        conn.execute("DELETE FROM messages WHERE id=1", []).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM attachment_files_fts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }

    /// Row counts of every table with a foreign key to `accounts`.
    fn account_dependents(conn: &Connection) -> Vec<(String, i64)> {
        let tables = conn
            .prepare(
                "SELECT DISTINCT m.name FROM sqlite_master m
                 JOIN pragma_foreign_key_list(m.name) f
                 WHERE m.type = 'table' AND f.\"table\" = 'accounts'
                 ORDER BY m.name",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        tables
            .into_iter()
            .map(|table| {
                let count = conn
                    .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                (table, count)
            })
            .collect()
    }

    #[test]
    fn account_protocol_rebuild_keeps_every_referencing_row() {
        let mut conn = staged(13);
        seed_mail_graph(&conn);
        conn.execute_batch(
            r#"
            UPDATE accounts SET settings_json = '{"mailHistory":"oneYear"}' WHERE id = 1;
            INSERT INTO accounts (
              id, email, provider, auth_kind, mail_protocol, username, jmap_url,
              imap_host, imap_port, smtp_host, smtp_port, created_at, settings_json,
              sort_order, avatar_url, can_create_top_level_mailbox
            ) VALUES
              (2, 'legacy@example.test', 'imap', 'password', 'imap', 'legacy', '',
               'mail.example.test', 143, 'mail.example.test', 465, 2,
               '{"defaultSenderEmail":"alias@example.test","connection":{"imapSecurity":"auto","smtpSecurity":"auto","trustedCertificatePem":"PEM"}}',
               4, NULL, 1),
              (3, 'jmap@example.test', 'imap', 'password', 'jmap', 'jmap',
               'https://jmap.example.test', '', 0, '', 0, 3,
               '{"connection":{"imapSecurity":"starttls","smtpSecurity":"tls"}}', 3, NULL, 0),
              (4, 'person@gmail.com', 'gmail', 'oauth2', 'imap', 'person@gmail.com', '',
               'imap.gmail.com', 993, 'smtp.gmail.com', 465, 4, '{}', 2,
               'https://avatar.example.test/a.png', 1),
              (5, 'person@outlook.com', 'microsoft', 'oauth2', 'imap', 'person@outlook.com',
               '', 'outlook.office365.com', 993, 'smtp.office365.com', 587, 5,
               '{"connection":{"imapSecurity":"auto","smtpSecurity":"auto"}}', 1, NULL, 1);
            INSERT INTO folders (id, account_id, imap_name, role, jmap_id)
              VALUES (3, 3, 'Inbox', 'inbox', 'mailbox-a'), (4, 4, 'INBOX', 'inbox', NULL);
            INSERT INTO sender_identities (
              account_id, email, is_primary, is_provider_default, verification_status,
              last_synced_at
            ) VALUES (5, 'person@outlook.com', 1, 1, 'accepted', 0);
            INSERT INTO pending_actions (account_id, kind, payload, created_at)
              VALUES (4, 'star', '{}', 1);
            "#,
        )
        .unwrap();
        let dependents = account_dependents(&conn);
        assert!(dependents.iter().any(|(table, _)| table == "messages"));
        assert!(dependents.iter().all(|(table, _)| table != "accounts"));

        // Through the rebuild only: later migrations add tables of their own.
        for (index, migration) in MIGRATIONS.iter().enumerate().take(15).skip(13) {
            apply(&mut conn, migration, (index + 1) as i64).unwrap();
        }

        assert_eq!(account_dependents(&conn), dependents);
        let accounts = conn
            .prepare(
                "SELECT id, provider, mail_protocol, incoming_host, incoming_port,
                        settings_json, sort_order, avatar_url, can_create_top_level_mailbox
                 FROM accounts ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    serde_json::from_str::<serde_json::Value>(&row.get::<_, String>(5)?).unwrap(),
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, bool>(8)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let connection = |incoming: &str, smtp: &str, pem: &str| {
            serde_json::json!({
                "incomingSecurity": incoming,
                "smtpSecurity": smtp,
                "trustedCertificatePem": pem,
            })
        };
        assert_eq!(
            accounts,
            [
                (
                    1,
                    "generic".into(),
                    "imap".into(),
                    "h".into(),
                    993,
                    serde_json::json!({
                        "mailHistory": "oneYear",
                        "connection": connection("tls", "starttls", ""),
                    }),
                    0,
                    None,
                    true,
                ),
                (
                    2,
                    "generic".into(),
                    "imap".into(),
                    "mail.example.test".into(),
                    143,
                    serde_json::json!({
                        "defaultSenderEmail": "alias@example.test",
                        "connection": connection("starttls", "tls", "PEM"),
                    }),
                    4,
                    None,
                    true,
                ),
                (
                    3,
                    "generic".into(),
                    "jmap".into(),
                    "".into(),
                    0,
                    serde_json::json!({"connection": connection("starttls", "tls", "")}),
                    3,
                    None,
                    false,
                ),
                (
                    4,
                    "gmail".into(),
                    "gmail".into(),
                    "imap.gmail.com".into(),
                    993,
                    serde_json::json!({"connection": connection("tls", "tls", "")}),
                    2,
                    Some("https://avatar.example.test/a.png".into()),
                    true,
                ),
                (
                    5,
                    "microsoft".into(),
                    "imap".into(),
                    "outlook.office365.com".into(),
                    993,
                    serde_json::json!({"connection": connection("tls", "starttls", "")}),
                    1,
                    None,
                    true,
                ),
            ]
        );
        for (id, _, _, _, _, settings, _, _, _) in &accounts {
            let settings: crate::models::AccountSettings =
                serde_json::from_value(settings.clone()).unwrap();
            assert_eq!(
                settings.mail_history,
                if *id == 1 {
                    crate::models::MailHistory::OneYear
                } else {
                    crate::models::MailHistory::SixMonths
                }
            );
        }

        let enforced: bool = conn
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .unwrap();
        assert!(enforced);
        let paths = conn
            .prepare("SELECT path FROM folders ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(paths, ["INBOX", "STARRED", "Inbox", "INBOX"]);
        assert!(
            conn.execute(
                "INSERT INTO folders (account_id, path) VALUES (1, 'INBOX')",
                [],
            )
            .is_err(),
            "the per-account path stays unique"
        );

        conn.execute(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (6, 'new@example.test', 'generic', 'password', 'imap', 'new', 'h', 993,
                       'h', 587, 6, '{}')",
            [],
        )
        .unwrap();
        let learning: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM contact_learning_state WHERE account_id = 6",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(learning, 1, "the account trigger is recreated");
        conn.execute("DELETE FROM accounts WHERE id = 4", [])
            .unwrap();
        let orphans: i64 = conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM folders WHERE account_id = 4)
                      + (SELECT COUNT(*) FROM pending_actions WHERE account_id = 4)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            orphans, 0,
            "deletes still cascade through the rebuilt table"
        );
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
        assert_eq!(foreign_key_violations(&conn).unwrap(), 0);
    }

    #[test]
    fn account_rows_must_pair_provider_and_protocol() {
        let conn = fresh();
        let insert = |id: i64, provider: &str, auth: &str, protocol: &str| {
            conn.execute(
                "INSERT INTO accounts (
                   id, email, provider, auth_kind, mail_protocol, username, incoming_host,
                   incoming_port, smtp_host, smtp_port, created_at, settings_json
                 ) VALUES (?1, ?1 || '@example.test', ?2, ?3, ?4, 'me', 'h', 993, 'h', 465,
                           0, '{}')",
                params![id, provider, auth, protocol],
            )
        };
        for (id, provider, auth, protocol) in [
            (1, "generic", "password", "imap"),
            (2, "generic", "password", "jmap"),
            (3, "generic", "password", "pop3"),
            (4, "gmail", "oauth2", "gmail"),
            (5, "microsoft", "oauth2", "imap"),
            (6, "microsoft", "oauth2", "graph"),
        ] {
            insert(id, provider, auth, protocol).unwrap();
        }
        for (id, provider, auth, protocol) in [
            (10, "imap", "password", "imap"),
            (11, "generic", "password", "gmail"),
            (12, "gmail", "oauth2", "imap"),
            (13, "microsoft", "oauth2", "jmap"),
            (14, "microsoft", "oauth2", "pop3"),
            (15, "generic", "password", "smtp"),
            (16, "generic", "oauth2", "graph"),
            (17, "microsoft", "password", "graph"),
        ] {
            assert!(
                insert(id, provider, auth, protocol).is_err(),
                "{provider}/{protocol} must be rejected"
            );
        }
        assert!(
            conn.execute(
                "INSERT INTO accounts (
                   email, provider, auth_kind, mail_protocol, username, incoming_host,
                   incoming_port, smtp_host, smtp_port, created_at
                 ) VALUES ('none@example.test', 'generic', 'password', 'imap', 'me', 'h', 993,
                           'h', 465, 0)",
                [],
            )
            .is_err(),
            "settings are always written explicitly"
        );
    }

    #[test]
    fn graph_upgrade_preserves_existing_accounts_and_mail() {
        let mut conn = staged(105);
        seed_mail_graph(&conn);
        conn.execute_batch(
            r#"UPDATE messages SET reply_to = '[{"email":"team@example.test"}]' WHERE id = 1;
             INSERT INTO pending_actions (account_id, kind, message_id, thread_id, payload, created_at)
               VALUES (1, 'star', 1, 1, '{}', 1);
             INSERT INTO accounts (
                email, provider, auth_kind, mail_protocol, username, ews_url, incoming_host,
                incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES
                ('work@example.test', 'microsoft', 'oauth2', 'imap', 'me', '', 'imap', 993, 'smtp', 587, 1, '{}'),
                ('home@example.test', 'generic', 'password', 'exchange', 'me', 'https://home.test/EWS/Exchange.asmx', '', 0, '', 0, 2, '{}');
             CREATE TEMP TABLE old_accounts AS SELECT * FROM accounts;"#,
        )
        .unwrap();
        let before = account_dependents(&conn);
        upgrade_to(&mut conn, 106).unwrap();
        assert_eq!(account_dependents(&conn), before);
        assert_eq!(foreign_key_violations(&conn).unwrap(), 0);
        let lost: i64 = conn
            .query_row(
                "SELECT count(*) FROM (SELECT * FROM old_accounts EXCEPT SELECT * FROM accounts)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(lost, 0);
        let recipient: String = conn
            .query_row(
                "SELECT json_extract(m.reply_to, '$[0].email')
                 FROM pending_actions a JOIN messages m ON m.id = a.message_id
                 WHERE a.kind = 'star' AND m.uid = 7 AND m.graph_draft_key IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(recipient, "team@example.test");
        conn.prepare("SELECT * FROM directory_accounts").unwrap();
    }

    /// Step 129 makes room for the contacts that others share with an account.
    /// The account's own stay as they are, ids and all.
    #[test]
    fn others_contacts_upgrade_keeps_the_accounts_own() {
        let mut conn = staged(128);
        seed_mail_graph(&conn);
        conn.execute_batch(
            r#"INSERT INTO accounts (
                id, email, provider, auth_kind, mail_protocol, username, incoming_host,
                incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (2, 'work@test.dev', 'generic', 'password', 'jmap', 'me', '', 0, '', 0, 1, '{}');
             INSERT INTO contact_entries (
                id, document, name, email, phone, company, job_title, website, birthday,
                postal_address, notes, tags, folded
             ) VALUES
                (5, '', 'Ada', 'ada@test.dev', '', '', '', '', '', '', '', '', 'ada'),
                (6, '', 'Bob', 'bob@test.dev', '', '', '', '', '', '', '', '', 'bob'),
                (7, '', 'Cyd', 'cyd@test.dev', '', '', '', '', '', '', '', '', 'cyd');
             INSERT INTO jmap_contact_accounts (
                account_id, remote_account_id, book_state, card_state, available, last_error,
                last_synced_at, enabled
             ) VALUES (2, 'c', 'b2', 'k2', 0, 'offline', 20, 0), (1, 'b', 'b1', 'k1', 1, NULL, 10, 1);
             INSERT INTO jmap_address_books (
                id, account_id, remote_id, name, sort_order, is_default, is_subscribed, may_write
             ) VALUES
                (3, 1, 'b', 'Personal', 1, 1, 1, 1),
                (4, 1, 'c', 'Team', 2, 0, 0, 0),
                (8, 2, 'b', 'Work', 0, 1, 1, 1);
             INSERT INTO jmap_cards (
                id, account_id, remote_id, entry_id, card, last_error, dirty, deleted, revision,
                conflict_card, conflict_document, conflict_deleted, refused
             ) VALUES
                (11, 1, 'k', 5, '{"addressBookIds":{"b":true,"c":true}}', NULL, 1, 0, 3,
                 NULL, NULL, 0, 'too long'),
                (12, 1, NULL, 6, NULL, NULL, 1, 0, 1, NULL, NULL, 0, NULL),
                (13, 2, 'k', 7, 'broken', 'unreadable', 0, 1, 2, '{}', 'theirs', 1, NULL);
             INSERT INTO jmap_card_books (card_id, book_id) VALUES (11, 3), (11, 4), (12, 3), (13, 8);
             INSERT INTO carddav_addressbooks (account_id, url) VALUES (2, 'https://dav.test/b/');"#,
        )
        .unwrap();
        // `of` links an address book or a card, `x`, to its account's row.
        let own = |conn: &Connection, of: &str| {
            [
                "SELECT account_id, remote_account_id, book_state, card_state, available,
                        last_error, last_synced_at, enabled
                 FROM jmap_contact_accounts ORDER BY account_id"
                    .to_owned(),
                format!(
                    "SELECT a.account_id, x.id, remote_id, name, sort_order, is_default,
                            is_subscribed, may_write
                     FROM jmap_address_books x JOIN jmap_contact_accounts a ON {of} ORDER BY x.id"
                ),
                format!(
                    "SELECT a.account_id, x.id, remote_id, entry_id, card, x.last_error, dirty,
                            deleted, revision, conflict_card, conflict_document,
                            conflict_deleted, refused
                     FROM jmap_cards x JOIN jmap_contact_accounts a ON {of} ORDER BY x.id"
                ),
                "SELECT card_id, book_id FROM jmap_card_books ORDER BY card_id, book_id".to_owned(),
                "SELECT contact_id, account_id FROM directory_accounts ORDER BY contact_id"
                    .to_owned(),
                "SELECT * FROM contact_directory ORDER BY id".to_owned(),
            ]
            .map(|sql| rows(conn, &sql).unwrap())
        };
        let before = own(&conn, "a.account_id = x.account_id");
        assert_eq!(before.each_ref().map(Vec::len), [2, 3, 3, 4, 3, 3]);
        upgrade_to(&mut conn, 129).unwrap();
        assert_eq!(own(&conn, "a.id = x.contact_account_id"), before);
        assert_eq!(foreign_key_violations(&conn).unwrap(), 0);
        let count = |conn: &Connection, sql: &str| -> i64 {
            conn.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        for (card, named) in [(11, 2), (12, 0), (13, 0)] {
            let sql = format!("SELECT books_named FROM jmap_cards WHERE id = {card}");
            assert_eq!(count(&conn, &sql), named, "{card}");
        }
        let shared = "SELECT sum(shared_in) FROM carddav_addressbooks";
        assert_eq!(count(&conn, shared), 0);

        // Someone else's come beside them, whose ids there may be the same,
        // while an account has one place for its own.
        conn.execute_batch(
            "INSERT INTO jmap_contact_accounts (id, account_id, remote_account_id, owner_name)
               VALUES (9, 1, 'd', 'Dee');
             INSERT INTO jmap_address_books (contact_account_id, remote_id, name)
               VALUES (9, 'b', 'Clients');
             INSERT INTO jmap_cards (contact_account_id, remote_id) VALUES (9, 'k');",
        )
        .unwrap();
        let another = "INSERT INTO jmap_contact_accounts (account_id, remote_account_id)
                       VALUES (1, 'e')";
        assert!(conn.execute(another, []).is_err());
        // They go with the account, and what comes next has ids of its own.
        conn.execute("DELETE FROM accounts WHERE id = 1", [])
            .unwrap();
        for left in ["jmap_contact_accounts", "jmap_address_books", "jmap_cards"] {
            let sql = format!("SELECT count(*) FROM {left}");
            assert_eq!(count(&conn, &sql), 1, "{left}");
        }
        conn.execute_batch(
            "INSERT INTO jmap_cards (contact_account_id)
             SELECT id FROM jmap_contact_accounts",
        )
        .unwrap();
        assert_eq!(count(&conn, "SELECT max(id) FROM jmap_cards"), 15);
        assert_eq!(foreign_key_violations(&conn).unwrap(), 0);
    }

    #[test]
    fn device_sign_in_upgrade_keeps_accounts_and_takes_only_exchange_ones() {
        let mut conn = staged(110);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO pending_actions (account_id, kind, message_id, thread_id, payload, created_at)
               VALUES (1, 'star', 1, 1, '{}', 1);
             INSERT INTO accounts (
                email, provider, auth_kind, mail_protocol, username, ews_url, incoming_host,
                incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES
                ('work@example.test', 'microsoft', 'oauth2', 'graph', 'me', '', '', 0, '', 0, 1, '{}'),
                ('home@example.test', 'generic', 'oauth2', 'exchange', 'me', 'https://home.test/EWS/Exchange.asmx', '', 0, '', 0, 2, '{}');
             CREATE TEMP TABLE old_accounts AS SELECT * FROM accounts;",
        )
        .unwrap();
        let before = account_dependents(&conn);
        upgrade_to(&mut conn, 111).unwrap();
        assert_eq!(account_dependents(&conn), before);
        assert_eq!(foreign_key_violations(&conn).unwrap(), 0);
        let lost: i64 = conn
            .query_row(
                "SELECT count(*) FROM (SELECT * FROM old_accounts EXCEPT SELECT * FROM accounts)",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(lost, 0);
        conn.prepare("SELECT * FROM directory_accounts").unwrap();
        // A new account gets its sync id and contact learning state.
        conn.execute(
            "INSERT INTO accounts (
                email, provider, auth_kind, mail_protocol, username, ews_url, incoming_host,
                incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES ('ana@example.test', 'generic', 'device', 'exchange', 'ana@CORP.EXAMPLE.TEST',
                       'https://mail.example.test/EWS/Exchange.asmx', '', 0, '', 0, 3, '{}')",
            [],
        )
        .unwrap();
        let (sync_id, learning): (Option<String>, i64) = conn
            .query_row(
                "SELECT a.sync_id, (SELECT count(*) FROM contact_learning_state s WHERE s.account_id = a.id)
                 FROM accounts a WHERE a.email = 'ana@example.test'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(sync_id.map(|id| id.len()), Some(32));
        assert_eq!(learning, 1);
        assert!(
            conn.execute(
                "INSERT INTO accounts (
                    email, provider, auth_kind, mail_protocol, username, incoming_host,
                    incoming_port, smtp_host, smtp_port, created_at, settings_json
                 ) VALUES ('bob@example.test', 'generic', 'device', 'imap', 'bob', 'h', 993,
                           'h', 465, 4, '{}')",
                [],
            )
            .is_err(),
            "only Exchange accounts sign in with the computer's Kerberos"
        );
    }

    #[test]
    fn graph_contacts_upgrade_keeps_dav_credentials_settings_and_pending_work() {
        let mut conn = staged(107);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO carddav_config
                (account_id,base_url,username,principal_url,home_set_url,enabled,last_error,kind)
             VALUES (1,'https://dav.example/','me','/me','/books',0,'offline','google');
             INSERT INTO carddav_addressbooks (id,account_id,url,sync_token,is_default)
             VALUES (1,1,'https://dav.example/book','cursor',1);
             INSERT INTO carddav_objects (id,addressbook_id,href,etag,dirty,revision)
             VALUES (1,1,'contact.vcf','tag',1,3);",
        )
        .unwrap();
        run(&mut conn).unwrap();
        let config = crate::db::repo::carddav::get_config(&conn, 1)
            .unwrap()
            .unwrap();
        assert_eq!(config.kind, crate::models::CardDavKind::Google);
        assert!(!config.enabled);
        assert_eq!(config.last_error.as_deref(), Some("offline"));
        assert_eq!(config.principal_url.as_deref(), Some("/me"));
        assert_eq!(
            crate::db::repo::carddav::sync_state(&conn, 1)
                .unwrap()
                .1
                .as_deref(),
            Some("cursor")
        );
        let work = crate::db::repo::carddav::pending_uploads(&conn, 1).unwrap();
        assert_eq!(work[0].revision, 3);
        assert!(
            conn.execute("UPDATE carddav_config SET kind='unknown'", [])
                .is_err()
        );
        conn.execute("DELETE FROM accounts WHERE id=1", []).unwrap();
        assert!(
            crate::db::repo::carddav::get_config(&conn, 1)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn exchange_accounts_keep_their_web_services_address() {
        let mut conn = staged(91);
        seed_mail_graph(&conn);
        conn.execute(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, jmap_url,
               incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (2, 'jmap@example.test', 'generic', 'password', 'jmap', 'jmap',
                       'https://jmap.example.test', '', 0, '', 0, 2, '{}')",
            [],
        )
        .unwrap();
        let dependents = account_dependents(&conn);
        let before: Vec<(i64, Option<String>, String)> = conn
            .prepare("SELECT id, sync_id, jmap_url FROM accounts ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();

        upgrade_to(&mut conn, 92).unwrap();

        assert_eq!(account_dependents(&conn), dependents);
        let after: Vec<(i64, Option<String>, String, String)> = conn
            .prepare("SELECT id, sync_id, jmap_url, ews_url FROM accounts ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            after,
            before
                .into_iter()
                .map(|(id, sync_id, jmap_url)| (id, sync_id, jmap_url, String::new()))
                .collect::<Vec<_>>()
        );

        let insert = |id: i64, provider: &str, protocol: &str, ews_url: &str| {
            conn.execute(
                "INSERT INTO accounts (
                   id, email, provider, auth_kind, mail_protocol, username, ews_url,
                   incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                   settings_json
                 ) VALUES (?1, ?1 || '@example.test', ?2, 'password', ?3, 'me', ?4, '', 0,
                           '', 0, 0, '{}')",
                params![id, provider, protocol, ews_url],
            )
        };
        let ews = "https://mail.example.test/EWS/Exchange.asmx";
        insert(3, "generic", "exchange", ews).unwrap();
        for (id, provider, protocol, ews_url) in [
            (10, "generic", "exchange", ""),
            (11, "generic", "imap", ews),
            (12, "microsoft", "exchange", ews),
            (13, "gmail", "exchange", ews),
        ] {
            assert!(
                insert(id, provider, protocol, ews_url).is_err(),
                "{provider}/{protocol} with {ews_url:?} must be rejected"
            );
        }
        let (sync_id, learning): (Option<String>, i64) = conn
            .query_row(
                "SELECT sync_id, (SELECT COUNT(*) FROM contact_learning_state
                                  WHERE account_id = 3)
                 FROM accounts WHERE id = 3",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(sync_id.is_some(), "the sync id trigger is recreated");
        assert_eq!(learning, 1, "the contact learning trigger is recreated");
        conn.execute(
            "INSERT INTO contact_entries (
               id, document, name, email, phone, company, job_title, website, birthday,
               postal_address, notes, tags, folded
             ) VALUES (1, '{}', 'Ana', 'ana@example.test', '', '', '', '', '', '', '', '',
                       'ana')",
            [],
        )
        .unwrap();
        let directory: Vec<i64> = conn
            .prepare("SELECT account_id FROM directory_accounts ORDER BY account_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            directory,
            [1, 2, 3],
            "the directory view reads the new table"
        );
        let enforced: bool = conn
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .unwrap();
        assert!(enforced);
        assert_eq!(foreign_key_violations(&conn).unwrap(), 0);
    }

    #[test]
    fn upgrade_drops_search_entries_of_removed_mail() {
        let mut conn = staged(21);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
             VALUES (1, 'Schema contract', '', '', 'keptterm'),
                    (2, 'Removed account', '', '', 'leftoverterm')",
        )
        .unwrap();

        upgrade_to(&mut conn, 22).unwrap();

        let matches = |term: &str| {
            conn.query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                params![term],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(matches("keptterm"), 1);
        assert_eq!(matches("leftoverterm"), 0);
    }

    #[test]
    fn upgrade_downloads_again_gmail_text_decoded_twice() {
        let mut conn = staged(74);
        conn.execute_batch(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (1, 'me@gmail.example', 'gmail', 'oauth2', 'gmail', 'me', 'h', 993,
                       'h', 587, 0, '{}'),
                      (2, 'me@imap.example', 'generic', 'password', 'imap', 'me', 'h', 993,
                       'h', 587, 0, '{}');
             INSERT INTO folders (id, account_id, path, role)
               VALUES (1, 1, 'INBOX', 'inbox'), (2, 2, 'INBOX', 'inbox');
             INSERT INTO threads (id, account_id, subject_norm) VALUES (1, 1, 's'), (2, 2, 's');
             INSERT INTO messages (
               id, account_id, thread_id, folder_id, gm_msgid, uid, subject, from_addr, date,
               body_state, raw_path, is_draft
             ) VALUES
               (1, 1, 1, 1, 'g1', NULL, 'garbled', 'a@mail.example', 1, 'cached', NULL, 0),
               (2, 1, 1, 1, 'g2', NULL, 'ascii', 'a@mail.example', 2, 'cached', NULL, 0),
               (3, 1, 1, 1, 'g3', NULL, 'read whole', 'a@mail.example', 3, 'cached', '/m.eml', 0),
               (4, 1, 1, 1, 'g4', NULL, 'draft', 'a@mail.example', 4, 'cached', NULL, 1),
               (5, 1, 1, 1, 'g5', NULL, 'html', 'a@mail.example', 5, 'cached', NULL, 0),
               (6, 2, 2, 2, NULL, 6, 'imap', 'a@mail.example', 6, 'cached', NULL, 0);
             INSERT INTO message_bodies (message_id, text_body, html_body) VALUES
               (1, 'AtualizaÃ§Ãµes', NULL),
               (2, 'Thanks', '<p>Thanks</p>'),
               (3, 'Atualizações', NULL),
               (4, 'Atualizações', NULL),
               (5, NULL, '<p>Спасибо</p>'),
               (6, 'Atualizações', NULL);",
        )
        .unwrap();

        upgrade_to(&mut conn, 75).unwrap();

        let states = conn
            .prepare("SELECT id, body_state FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let again: Vec<i64> = states
            .iter()
            .filter(|(_, state)| state == "none")
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(again, [1, 5]);
        // The body kept shows until the new one arrives.
        let kept: String = conn
            .query_row(
                "SELECT text_body FROM message_bodies WHERE message_id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, "AtualizaÃ§Ãµes");
    }

    #[test]
    fn upgrade_reads_again_bodies_that_could_be_flowed() {
        let mut conn = staged(77);
        conn.execute_batch(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (1, 'me@imap.example', 'generic', 'password', 'imap', 'me', 'h', 993,
                       'h', 587, 0, '{}');
             INSERT INTO folders (id, account_id, path, role) VALUES (1, 1, 'INBOX', 'inbox');
             INSERT INTO threads (id, account_id, subject_norm) VALUES (1, 1, 's');
             INSERT INTO messages (
               id, account_id, thread_id, folder_id, uid, subject, from_addr, date,
               body_state, is_draft
             ) VALUES
               (1, 1, 1, 1, 1, 'crlf', 'a@mail.example', 1, 'cached', 0),
               (2, 1, 1, 1, 2, 'lf', 'a@mail.example', 2, 'cached', 0),
               (3, 1, 1, 1, 3, 'fixed', 'a@mail.example', 3, 'cached', 0),
               (4, 1, 1, 1, 4, 'draft', 'a@mail.example', 4, 'cached', 1),
               (5, 1, 1, 1, 5, 'html only', 'a@mail.example', 5, 'cached', 0),
               (6, 1, 1, 1, 6, 'not here yet', 'a@mail.example', 6, 'none', 0),
               (7, 1, 1, 1, 7, 'queued already', 'a@mail.example', 7, 'cached', 0);
             INSERT INTO message_bodies (message_id, text_body, html_body) VALUES
               (1, 'A paragraph that goes ' || char(13, 10) || 'on', NULL),
               (2, 'A paragraph that goes ' || char(10) || 'on', NULL),
               (3, 'Two' || char(13, 10) || 'lines', NULL),
               (4, 'A paragraph that goes ' || char(13, 10) || 'on', NULL),
               (5, NULL, '<p>Hi</p>'),
               (6, 'A paragraph that goes ' || char(13, 10) || 'on', NULL),
               (7, 'A paragraph that goes ' || char(13, 10) || 'on', NULL);
             INSERT INTO bodies_to_read_again (message_id) VALUES (7);",
        )
        .unwrap();

        upgrade_to(&mut conn, 78).unwrap();

        let again: Vec<i64> = conn
            .prepare("SELECT message_id FROM bodies_to_read_again ORDER BY message_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(again, [1, 2, 7]);
    }

    #[test]
    fn upgrade_reads_again_parts_that_are_all_of_a_body() {
        use serde_json::{Value, json};
        let text = |section: &str, inside: Option<u16>, encoding: &str| {
            let mut part = json!({
                "section": section, "kind": "html", "mime_type": "text/html",
                "charset": "utf-8", "transfer_encoding": encoding, "size": 10,
            });
            if let Some(inside) = inside {
                part["message"] = json!(inside);
            }
            part
        };
        let file = |section: &str, inside: Option<u16>| {
            let mut part = json!({
                "section": section, "filename": "a.pdf", "mime_type": "application/pdf",
                "size": 10, "content_id": null, "is_inline": false,
                "transfer_encoding": "base64",
            });
            if let Some(inside) = inside {
                part["message"] = json!(inside);
            }
            part
        };
        let shown = |section: &str| {
            json!({
                "section": section, "parent": null,
                "headers": {"from": [], "to": [], "cc": [], "subject": "Original",
                            "date": null, "date_iso": null},
            })
        };
        let plan = |version: u8, texts: Vec<Value>, files: Vec<Value>, messages: Vec<Value>| {
            Some(
                json!({
                    "version": version, "text_sections": texts, "attachments": files,
                    "messages": messages,
                })
                .to_string(),
            )
        };
        let qp = "quoted-printable";
        let one_part = |version| plan(version, vec![text("1", None, qp)], vec![], vec![]);
        // (message, account, body state, draft, plan)
        let messages = [
            (1, 1, "cached", 0, one_part(4)),
            // multipart/alternative.
            (
                2,
                1,
                "cached",
                0,
                plan(
                    4,
                    vec![text("1", None, qp), text("2", None, qp)],
                    vec![],
                    vec![],
                ),
            ),
            // One part in Base64.
            (
                3,
                1,
                "cached",
                0,
                plan(4, vec![text("1", None, "base64")], vec![], vec![]),
            ),
            // Text and a file.
            (
                4,
                1,
                "cached",
                0,
                plan(4, vec![text("1", None, qp)], vec![file("2", None)], vec![]),
            ),
            // A file alone, its body never read.
            (
                5,
                1,
                "none",
                0,
                plan(4, vec![], vec![file("1", None)], vec![]),
            ),
            // Text and a forwarded message of one part.
            (
                6,
                1,
                "cached",
                0,
                plan(
                    4,
                    vec![text("1", None, qp), text("2.1", Some(0), qp)],
                    vec![file("2", None)],
                    vec![shown("2")],
                ),
            ),
            // All a forwarded message, its parts numbered as its own.
            (
                7,
                1,
                "cached",
                0,
                plan(
                    4,
                    vec![text("1", Some(0), qp)],
                    vec![file("1", None), file("2", Some(0))],
                    vec![shown("1")],
                ),
            ),
            // A draft, Gmail read through its API, a plan under the current
            // rule, and no plan.
            (8, 1, "cached", 1, one_part(4)),
            (9, 2, "cached", 0, one_part(4)),
            (10, 1, "cached", 0, one_part(5)),
            (11, 1, "cached", 0, None),
            // A multipart of one forwarded message, numbered right.
            (
                12,
                1,
                "cached",
                0,
                plan(
                    4,
                    vec![text("1.1", Some(0), qp)],
                    vec![file("1", None), file("1.2", Some(0))],
                    vec![shown("1")],
                ),
            ),
            // Two more of one part, with only text kept.
            (13, 1, "cached", 0, one_part(4)),
            (14, 1, "cached", 0, one_part(4)),
        ];
        let mut conn = staged(81);
        conn.execute_batch(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (1, 'me@imap.example', 'generic', 'password', 'imap', 'me', 'h', 993,
                       'h', 587, 0, '{}'),
                      (2, 'me@gmail.example', 'gmail', 'oauth2', 'gmail', 'me', 'h', 993,
                       'h', 587, 0, '{}');
             INSERT INTO folders (id, account_id, path, role)
               VALUES (1, 1, 'INBOX', 'inbox'), (2, 2, 'INBOX', 'inbox');
             INSERT INTO threads (id, account_id, subject_norm) VALUES (1, 1, 's'), (2, 2, 's');",
        )
        .unwrap();
        for (id, account, state, draft, plan) in messages {
            conn.execute(
                "INSERT INTO messages (
                   id, account_id, thread_id, folder_id, uid, subject, from_addr, date,
                   body_state, is_draft, mime_plan_json
                 ) VALUES (?1, ?2, ?2, ?2, ?1, 's', 'a@mail.example', ?1, ?3, ?4, ?5)",
                params![id, account, state, draft, plan],
            )
            .unwrap();
        }
        // Text that still reads as quoted-printable, by its escapes or by its
        // soft line breaks, and text read right.
        let undecoded = Some("<p class=3D\"note\">Caf=C3=A9 =E2=80=94 the =E2=80=94 plan</p>");
        let soft_breaks = Some(
            "If you did=\r\n not ask for this, ignore this=\r\n email. The link=\r\n works for \
             an hour=\r\n and only once.",
        );
        let fine = Some("<p>Fine</p>");
        for (message, text, html) in [
            (1, None, undecoded),
            (2, None, undecoded),
            // Its part is Base64, so it waits to be opened.
            (3, None, undecoded),
            (6, None, fine),
            (7, None, fine),
            (13, soft_breaks, None),
            // A rule and Base64 padding end lines in `=` too.
            (14, Some("Signed\r\n=====\r\nQUJD=\r\nkey =\r\nend"), None),
        ] {
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body, html_body)
                 VALUES (?1, ?2, ?3)",
                params![message, text, html],
            )
            .unwrap();
        }
        // (attachment, message, section, downloaded)
        for (id, message, section, downloaded) in [
            (1, 4, "2", true),
            (2, 5, "1", true),
            (3, 6, "2", true),
            (4, 7, "1", true),
            (5, 7, "2", false),
            (6, 12, "1", true),
            (7, 12, "1.2", true),
        ] {
            conn.execute(
                "INSERT INTO attachments (id, message_id, filename, mime_type, imap_section, file_path)
                 VALUES (?1, ?2, 'a.pdf', 'application/pdf', ?3, ?4)",
                params![id, message, section, downloaded.then(|| format!("/kept/{id}"))],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO attachment_text_fts (rowid, content) VALUES (?1, 'found text')",
                [id],
            )
            .unwrap();
        }

        upgrade_to(&mut conn, 82).unwrap();

        let ids = |sql: &str| -> Vec<i64> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        // Those still quoted-printable are fetched again now, the others
        // when next opened.
        assert_eq!(
            ids("SELECT message_id FROM bodies_to_read_again ORDER BY message_id"),
            [3, 6, 7, 14]
        );
        assert_eq!(
            ids("SELECT id FROM messages WHERE body_state = 'none' ORDER BY id"),
            [1, 5, 13]
        );
        assert_eq!(
            ids("SELECT id FROM messages WHERE mime_plan_json IS NULL ORDER BY id"),
            [1, 11, 13]
        );
        assert_eq!(
            ids("SELECT id FROM attachments ORDER BY id"),
            [1, 2, 3, 6, 7]
        );
        assert_eq!(
            ids("SELECT id FROM attachments WHERE file_path IS NOT NULL ORDER BY id"),
            [1, 3, 7]
        );
        assert_eq!(
            ids("SELECT rowid FROM attachment_text_fts ORDER BY rowid"),
            [1, 3, 7]
        );
        // The bodies kept show until they are read again.
        assert_eq!(
            ids("SELECT message_id FROM message_bodies ORDER BY message_id"),
            [1, 2, 3, 6, 7, 13, 14]
        );
        let temporary: i64 = conn
            .query_row("SELECT COUNT(*) FROM temp.sqlite_master", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(temporary, 0);
    }

    /// Only a role that a folder gets after the update has a time.
    #[test]
    fn folders_keep_the_roles_they_have_without_a_time() {
        let mut conn = staged(125);
        crate::db::testutil::seed_account(&conn);
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
               VALUES (2, 1, 'Junk', 'spam'), (3, 1, 'Lists', NULL)",
            [],
        )
        .unwrap();
        upgrade_to(&mut conn, LATEST_VERSION).unwrap();
        let since = |conn: &Connection| -> Vec<Option<i64>> {
            let mut statement = conn
                .prepare("SELECT role_since FROM folders ORDER BY id")
                .unwrap();
            let rows = statement.query_map([], |row| row.get(0)).unwrap();
            rows.collect::<rusqlite::Result<_>>().unwrap()
        };
        conn.execute("UPDATE folders SET role = 'trash' WHERE id = 3", [])
            .unwrap();
        crate::db::repo::folders::note_roles(&conn).unwrap();
        assert!(matches!(since(&conn)[..], [None, None, Some(_)]));
    }

    #[test]
    fn a_rebuild_that_orphans_rows_changes_nothing() {
        let mut conn = fresh();
        seed_mail_graph(&conn);
        let version = LATEST_VERSION;
        let dependents = account_dependents(&conn);
        let error = rebuild(
            &mut conn,
            "CREATE TABLE accounts_copy (id INTEGER PRIMARY KEY);
             DROP VIEW directory_accounts;
             DROP TABLE accounts;
             ALTER TABLE accounts_copy RENAME TO accounts;",
            version + 1,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("would orphan existing data"),
            "{error}"
        );
        assert!(rebuild(&mut conn, "SELECT no_such_function();", version + 1).is_err());

        assert_eq!(
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            version
        );
        let enforced: bool = conn
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .unwrap();
        assert!(enforced);
        let accounts: i64 = conn
            .query_row("SELECT COUNT(*) FROM accounts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(accounts, 1);
        assert_eq!(account_dependents(&conn), dependents);
    }

    #[test]
    fn newer_profiles_are_rejected_without_mutation() {
        let mut conn = Connection::open_in_memory().unwrap();
        let newer = LATEST_VERSION + 1;
        conn.pragma_update(None, "user_version", newer).unwrap();
        let error = run(&mut conn).unwrap_err().to_string();
        assert!(error.contains("requires a newer application"));
        assert_eq!(
            conn.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            newer
        );
        assert!(application_tables(&conn).is_empty());
    }
    #[test]
    fn contact_upgrade_converts_every_saved_contact_and_pending_change() {
        let mut conn = staged(12);
        conn.execute_batch(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, imap_host,
                                   imap_port, smtp_host, smtp_port, created_at)
               VALUES (1, 'me@test.dev', 'imap', 'password', 'me', 'h', 993, 'h', 587, 0);
             INSERT INTO folders (id, account_id, imap_name, role) VALUES (1, 1, 'INBOX', 'inbox');",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO contacts(id,email,name,phone,company,is_managed,is_favorite,send_count) VALUES
               (1,'shared@example.test','Unsynced name','','',1,1,7),
               (2,'solo@example.test','Solo edited','555','',1,0,0),
               (3,'local@example.test','Local person','','Acme',1,0,0),
               (4,'gone@example.test','Gone','','',1,0,0),
               (5,'history@example.test','History','','',0,0,2),
               (6,'linked@example.test','Saved before sync','','',1,1,3);
             INSERT INTO carddav_addressbooks(id,account_id,url) VALUES
               (1,1,'https://dav.example/one/'),(2,1,'https://dav.example/two/');",
        )
        .unwrap();
        let card = |uid: &str, extra: &str| {
            format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:Server {uid}\r\n{extra}END:VCARD\r\n"
            )
        };
        let objects = [
            // One unsent edit shared by two cards cannot be assigned to either.
            (
                1,
                Some(1),
                "/shared.vcf",
                card("one", "EMAIL:shared@example.test\r\n"),
                1,
                0,
            ),
            (
                2,
                Some(1),
                "/shared.vcf",
                card("two", "EMAIL:shared@example.test\r\n"),
                1,
                0,
            ),
            (
                1,
                Some(2),
                "/solo.vcf",
                card(
                    "solo",
                    "EMAIL:solo@example.test\r\nTEL;TYPE=CELL:111\r\nTEL;TYPE=WORK,PREF:222\r\nX-CUSTOM:kept\r\n",
                ),
                1,
                0,
            ),
            (
                1,
                Some(4),
                "/gone.vcf",
                card("gone", "EMAIL:gone@example.test\r\n"),
                1,
                1,
            ),
            // A contact saved before the card that matched it was synced.
            (
                2,
                Some(6),
                "/linked.vcf",
                card("linked", "EMAIL:linked@example.test\r\n"),
                0,
                0,
            ),
            // The old directory hid cards without an email address.
            (1, None, "/hidden.vcf", card("hidden", "TEL:123\r\n"), 0, 0),
            (
                1,
                None,
                "/broken.vcf",
                "BEGIN:VCARD\r\nEND:VCARD\r\n".into(),
                0,
                0,
            ),
        ];
        for (book, contact, href, vcard, dirty, deleted) in objects {
            conn.execute(
                "INSERT INTO carddav_objects(addressbook_id,contact_id,href,etag,vcard_raw,dirty,deleted,owns_contact)
                 VALUES (?1,?2,?3,'v1',?4,?5,?6,?7)",
                params![book, contact, href, vcard, dirty, deleted, href != "/linked.vcf"],
            )
            .unwrap();
        }
        run(&mut conn).unwrap();

        use crate::db::repo::{carddav, contacts};
        use crate::models::ContactSync;
        let entries = contacts::list_records(&conn, "", 20).unwrap();
        let names = entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "Server linked",
                "Unsynced name",
                "Unsynced name",
                "Local person",
                "Server hidden",
                "Solo edited"
            ]
        );
        // Linked to a card, so it is that card's entry and not also local.
        assert!(entries[0].is_favorite);
        assert_eq!(entries[0].details.sync, ContactSync::Synced);
        for shared in &entries[1..3] {
            assert!(shared.is_favorite);
            assert_eq!(shared.details.sync, ContactSync::Conflict);
        }
        assert_eq!(entries[3].company, "Acme");
        assert_eq!(entries[3].details.sync, ContactSync::Local);
        assert_eq!(entries[4].phone, "123");
        assert_eq!(entries[4].details.sync, ContactSync::Synced);
        let solo = &entries[5];
        assert_eq!(solo.phone, "222");
        assert_eq!(solo.details.sync, ContactSync::Pending);
        let pending = carddav::pending_uploads(&conn, 1).unwrap();
        assert_eq!(pending.len(), 2);
        let solo_document = pending[0].document.as_deref().unwrap();
        assert!(solo_document.contains("UID:solo\r\nFN:Solo edited\r\n"));
        // The old version showed the first TEL, so the edit replaces that one.
        assert!(
            solo_document
                .contains("TEL;TYPE=CELL:555\r\nTEL;TYPE=WORK,PREF:222\r\nX-CUSTOM:kept\r\n")
        );
        assert!(pending[1].deleted);
        assert!(
            conn.query_row(
                "SELECT last_error IS NOT NULL FROM carddav_objects WHERE href='/broken.vcf'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );

        // Mail history keeps its counts; profile-only rows and columns are gone.
        let history = conn
            .prepare("SELECT email,send_count FROM contacts ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            history,
            [
                ("shared@example.test".into(), 7),
                ("history@example.test".into(), 2),
                ("linked@example.test".into(), 3)
            ]
        );
        assert!(
            !conn
                .prepare("SELECT name FROM pragma_table_info('contacts')")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .any(|name| name.unwrap() == "is_managed")
        );
        assert_eq!(entries[1].interactions, 21);
        let suggestions =
            contacts::list_record_page(&conn, "", None, false, true, None, 20).unwrap();
        assert_eq!(suggestions.records[0].email, "history@example.test");

        run(&mut conn).unwrap();
        assert_eq!(contacts::list_records(&conn, "", 20).unwrap().len(), 6);
        assert!(
            conn.prepare("PRAGMA foreign_key_check")
                .unwrap()
                .query([])
                .unwrap()
                .next()
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn file_recount_leaves_out_only_the_images_a_body_shows() {
        let mut conn = staged(82);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO threads (id, account_id, subject_norm, attachment_count)
             VALUES (2, 1, 'logo', 1);
             UPDATE threads SET attachment_count = 1 WHERE id = 1;
             INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date,
                                   has_attachments, is_draft, jmap_id, jmap_blob_id,
                                   jmap_attachments_blob_id)
             VALUES (2, 1, 1, 1, 'Inline file', 2, 0, 0, NULL, NULL, NULL),
                    (3, 1, 2, 1, 'Logo on a JMAP server', 3, 1, 0, 'e3', 'b3', 'b3'),
                    (4, 1, 1, 1, 'Files of an older version', 4, 1, 0, 'e4', 'b4', 'old'),
                    (5, 1, 1, 1, 'Draft', 5, 0, 1, NULL, NULL, NULL);
             INSERT INTO attachments (message_id, filename, mime_type, content_id, is_inline)
             VALUES (1, 'image001.png', 'image/png', 'image001.png@01DA', 1),
                    (2, 'notes.pdf', 'application/pdf', NULL, 1),
                    (3, 'logo.png', 'IMAGE/PNG', 'logo', 1),
                    (4, 'logo.png', 'image/png', 'logo', 1),
                    (5, 'photo.jpg', 'image/jpeg', NULL, 1);",
        )
        .unwrap();
        upgrade_to(&mut conn, 83).unwrap();
        let flags: Vec<(i64, bool)> = conn
            .prepare("SELECT id, has_attachments FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // A signature's logo stays no file, an inline file no body shows
        // becomes one, and a JMAP server's count gives way to the files
        // listed, unless they describe another version. Drafts keep theirs.
        assert_eq!(
            flags,
            [(1, false), (2, true), (3, false), (4, true), (5, false)]
        );
        let counts: Vec<(i64, i64)> = conn
            .prepare("SELECT id, attachment_count FROM threads ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(counts, [(1, 2), (2, 0)]);
    }

    #[test]
    fn sent_mail_lists_its_files_from_the_snapshot_sending_kept() {
        const SENT: &str = "From: me@test.dev\r\nTo: you@test.dev\r\nSubject: Report\r\n\
            MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
            --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nThe report.\r\n\
            --b\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--b--\r\n";
        let dir = tempfile::tempdir().unwrap();
        let snapshot = |id: i64| {
            dir.path()
                .join(format!("{id}.outgoing.eml"))
                .to_string_lossy()
                .into_owned()
        };
        for id in [2, 3, 5] {
            std::fs::write(snapshot(id), SENT).unwrap();
        }
        let mut conn = staged(88);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES (3, 1, 'Sent', 'sent');
             INSERT INTO threads (id, account_id, subject_norm) VALUES (2, 1, 'report');",
        )
        .unwrap();
        for (id, is_draft) in [(2, false), (3, false), (4, false), (5, true)] {
            conn.execute(
                "INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date,
                                       has_attachments, is_draft, is_outgoing, raw_path)
                 VALUES (?1, 1, 2, 3, 'Report', ?1, 0, ?2, 1, ?3)",
                params![id, is_draft, snapshot(id)],
            )
            .unwrap();
        }
        // What an IMAP server's copy of message 3 listed.
        conn.execute(
            "INSERT INTO attachments (message_id, part_id, filename, mime_type, is_inline)
             VALUES (3, '1', 'report.pdf', 'application/pdf', 0)",
            [],
        )
        .unwrap();
        upgrade_to(&mut conn, 89).unwrap();
        let files: Vec<(i64, String, String, Option<i64>)> = conn
            .prepare(
                "SELECT message_id, part_id, filename, size FROM attachments
                 ORDER BY message_id, id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // Listed from its snapshot as sending lists them, unless the server's
        // copy listed them already. A snapshot that is gone lists nothing,
        // and a draft still being sent keeps what the composer staged.
        assert_eq!(
            files,
            [
                (2, "0".to_owned(), "report.pdf".to_owned(), Some(9)),
                (3, "1".to_owned(), "report.pdf".to_owned(), None),
            ]
        );
        let flags: Vec<(i64, bool)> = conn
            .prepare("SELECT id, has_attachments FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            flags,
            [(1, false), (2, true), (3, true), (4, false), (5, false)]
        );
        let counts: Vec<(i64, i64)> = conn
            .prepare("SELECT id, attachment_count FROM threads ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(counts, [(1, 0), (2, 2)]);
    }

    /// The Gmail sync of an older version cleared the paperclip of a draft.
    #[test]
    fn drafts_with_files_get_their_paperclip_back() {
        let mut conn = staged(103);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO threads (id, account_id, subject_norm, attachment_count)
             VALUES (2, 1, 'synced', 0), (3, 1, 'no files', 0), (4, 1, 'received', 0);
             INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date,
                                   has_attachments, is_draft, jmap_id, jmap_blob_id,
                                   jmap_attachments_blob_id)
             VALUES (2, 1, 1, 1, 'Files from the composer', 2, 0, 1, NULL, NULL, NULL),
                    (3, 1, 2, 1, 'Files from sync', 3, 0, 1, NULL, NULL, NULL),
                    (4, 1, 3, 1, 'No files', 4, 0, 1, NULL, NULL, NULL),
                    (5, 1, 3, 1, 'A logo in the text', 5, 0, 1, NULL, NULL, NULL),
                    (6, 1, 3, 1, 'Files of an older version', 6, 0, 1, 'e6', 'b6', 'old'),
                    (7, 1, 4, 1, 'Received', 7, 0, 0, NULL, NULL, NULL);
             INSERT INTO draft_attachments (draft_id, file_path, filename)
             VALUES (2, '/staging/offer.pdf', 'offer.pdf'), (2, '/staging/plan.txt', 'plan.txt');
             INSERT INTO attachments (message_id, filename, mime_type, content_id, is_inline)
             VALUES (3, 'offer.pdf', 'application/pdf', NULL, 0),
                    (5, 'logo.png', 'image/png', 'logo', 1),
                    (6, 'offer.pdf', 'application/pdf', NULL, 0),
                    (7, 'offer.pdf', 'application/pdf', NULL, 0);",
        )
        .unwrap();
        upgrade_to(&mut conn, 104).unwrap();
        let pairs = |sql: &str| -> Vec<(i64, i64)> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        // Only drafts change: received mail had its recounts in 083 and 089.
        assert_eq!(
            pairs("SELECT id, has_attachments FROM messages ORDER BY id"),
            [(1, 0), (2, 1), (3, 1), (4, 0), (5, 0), (6, 0), (7, 0)]
        );
        assert_eq!(
            pairs("SELECT id, attachment_count FROM threads ORDER BY id"),
            [(1, 1), (2, 1), (3, 0), (4, 0)]
        );

        // The list shows the paperclip and the files.
        run(&mut conn).unwrap();
        let rows = super::super::repo::threads::get_message_summaries(&conn, &[2, 3]).unwrap();
        let files = rows
            .iter()
            .map(|row| (row.has_attachments, row.attachment_total))
            .collect::<Vec<_>>();
        assert_eq!(files, [(true, 2), (true, 1)]);
    }

    #[test]
    fn labels_whose_keywords_no_server_takes_get_new_ones() {
        let mut conn = staged(90);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO accounts (
               id, email, provider, auth_kind, mail_protocol, username, incoming_host,
               incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES
               (2, 'g@test.dev', 'gmail', 'oauth2', 'gmail', 'g', 'h', 993, 'h', 587, 0, '{}'),
               (3, 'j@test.dev', 'generic', 'password', 'jmap', 'j', 'h', 443, 'h', 587, 0, '{}');
             INSERT INTO folders (id, account_id, path, role) VALUES
               (3, 2, 'INBOX', 'inbox'), (4, 3, 'Inbox', 'inbox');
             INSERT INTO threads (id, account_id, subject_norm) VALUES
               (2, 2, 'gmail'), (3, 3, 'jmap');
             INSERT INTO messages (id, account_id, thread_id, folder_id, uid, jmap_id,
                                   subject, date) VALUES
               (2, 1, 1, 1, 8, NULL, 'On the server', 2),
               (3, 1, 1, 1, NULL, NULL, 'Only here', 3),
               (4, 2, 2, 3, NULL, NULL, 'Gmail', 4),
               (5, 3, 3, 4, NULL, 'M5', 'On the server', 5),
               (6, 3, 3, 4, NULL, NULL, 'Only here', 6);
             INSERT INTO labels (id, name, keyword, scope, owner_account_id) VALUES
               (10, '仕事', '仕事', 'account', 1),
               (11, 'Work', 'Work', 'account', 1),
               (12, 'Déjà', 'Déjà', 'account', 2),
               (13, 'Privé', 'Privé', 'global', NULL),
               (14, 'Ärger', 'Ärger', 'account', 3),
               (15, 'Work/Home', 'Work/Home', 'account', 3),
               (16, 'Home/Garden', 'Home/Garden', 'account', 1);
             INSERT INTO message_labels (message_id, label_id) VALUES
               (1, 10), (1, 11), (1, 13), (1, 16), (2, 10), (3, 10), (4, 12),
               (5, 14), (5, 15), (6, 14);
             INSERT INTO pending_actions (
               id, account_id, kind, message_id, thread_id, payload, state, created_at
             ) VALUES
               (1, 1, 'add_label', 2, 1, '{\"labelId\":10,\"keyword\":\"仕事\"}', 'pending', 0),
               (2, 1, 'remove_label', 1, 1, '{\"labelId\":11,\"keyword\":\"Work\"}', 'pending', 0),
               (3, 1, 'add_label', 1, 1, '{\"labelId\":10,\"keyword\":\"仕事\"}', 'failed', 0);",
        )
        .unwrap();
        upgrade_to(&mut conn, 91).unwrap();

        let keywords: Vec<(i64, String)> = conn
            .prepare("SELECT id, keyword FROM labels WHERE id >= 10 ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            keywords,
            [
                (10, "=e4=bb=95=e4=ba=8b".to_owned()),
                (11, "Work".to_owned()),
                (12, "d=c3=a9j=c3=a0".to_owned()),
                (13, "priv=c3=a9".to_owned()),
                (14, "=c3=84rger".to_owned()),
                // On JMAP, but not on IMAP, which takes a slash.
                (15, "work=2fhome".to_owned()),
                (16, "Home/Garden".to_owned()),
            ]
        );
        let actions: Vec<(i64, i64, String, i64, String, String)> = conn
            .prepare(
                "SELECT id, account_id, kind, message_id, payload, state
                 FROM pending_actions ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let work = r#"{"labelId":10,"keyword":"=e4=bb=95=e4=ba=8b"}"#;
        // The mail the servers have with a label here, but not the copy only
        // this device has, nor a Gmail or global label, which no server keeps
        // as a keyword. Mail already on its way there isn't queued twice.
        assert_eq!(
            actions,
            [
                (1, 1, "add_label".into(), 2, work.into(), "pending".into()),
                (
                    2,
                    1,
                    "remove_label".into(),
                    1,
                    r#"{"labelId":11,"keyword":"Work"}"#.into(),
                    "pending".into()
                ),
                (3, 1, "add_label".into(), 1, work.into(), "failed".into()),
                (4, 1, "add_label".into(), 1, work.into(), "pending".into()),
                (
                    5,
                    3,
                    "add_label".into(),
                    5,
                    r#"{"labelId":14,"keyword":"=c3=84rger"}"#.into(),
                    "pending".into()
                ),
                (
                    6,
                    3,
                    "add_label".into(),
                    5,
                    r#"{"labelId":15,"keyword":"work=2fhome"}"#.into(),
                    "pending".into()
                ),
            ]
        );
    }

    #[test]
    fn mail_in_scheduled_becomes_a_draft_at_home_there() {
        let mut conn = staged(84);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (3, 1, 'Scheduled', 'scheduled'), (4, 1, 'Projects', NULL);
             INSERT INTO threads (id, account_id, subject_norm, unread_count)
             VALUES (2, 1, 'later', 2);
             UPDATE threads SET unread_count = 1 WHERE id = 1;
             INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date,
                                   is_read, is_draft)
             VALUES (2, 1, 2, 3, 'Waiting', 2, 0, 0),
                    (3, 1, 2, 4, 'Waiting with a label', 3, 0, 0),
                    (4, 1, 1, 1, 'Waiting in the inbox too', 4, 1, 0);
             INSERT INTO message_folders (message_id, folder_id)
             VALUES (2, 3), (3, 3), (3, 4), (4, 1), (4, 3);",
        )
        .unwrap();
        upgrade_to(&mut conn, 85).unwrap();
        let messages: Vec<(i64, i64, bool)> = conn
            .prepare("SELECT id, folder_id, is_draft FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // A label leaves it at home in Scheduled, the inbox doesn't.
        assert_eq!(
            messages,
            [(1, 1, false), (2, 3, true), (3, 3, true), (4, 1, false)]
        );
        let counts: Vec<(i64, i64)> = conn
            .prepare("SELECT id, unread_count FROM threads ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(counts, [(1, 1), (2, 0)]);
    }

    #[test]
    fn sealed_deletions_leave_the_server_s_bare_ones_behind() {
        let mut conn = staged(71);
        conn.execute_batch(
            "INSERT INTO device_sync_mirror
               (record_id, seq, stamp_ms, stamp_counter, stamp_device, collection, schema, body)
             VALUES (x'01010101010101010101010101010101', 3, 5, 0,
                     x'07070707070707070707070707070707', 'pref', 1, '{}'),
                    (x'02020202020202020202020202020202', 4, 5, 0,
                     x'07070707070707070707070707070707', NULL, NULL, NULL),
                    (x'03030303030303030303030303030303', 5, NULL, NULL, NULL, NULL, NULL, NULL);",
        )
        .unwrap();
        upgrade_to(&mut conn, 72).unwrap();
        let rows: Vec<(Vec<u8>, i64, String, bool)> = conn
            .prepare("SELECT record_id, seq, collection, compacted FROM device_sync_mirror")
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, vec![(vec![1; 16], 3, "pref".to_owned(), false)]);
        // A deletion now names its collection and has a stamp of its own.
        assert!(
            conn.execute(
                "INSERT INTO device_sync_mirror (record_id, seq, stamp_ms, stamp_counter,
                   stamp_device, collection) VALUES (x'04040404040404040404040404040404', 6,
                   NULL, NULL, NULL, NULL)",
                [],
            )
            .is_err()
        );
    }

    #[test]
    fn issue_257_attached_messages_upgrade_marks_their_files_and_reads_bodies_again() {
        let mut conn = staged(101);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO messages (id, account_id, thread_id, folder_id, subject, date,
                                   body_state, is_draft)
             VALUES (2, 1, 1, 1, 'Fwd', 2, 'cached', 0),
                    (3, 1, 1, 1, 'Draft', 3, 'cached', 1),
                    (4, 1, 1, 1, 'Plain', 4, 'cached', 0);
             INSERT INTO attachments (id, message_id, part_id, imap_section, parent_id,
                                      filename, mime_type)
             VALUES (1, 2, '1', NULL, NULL, 'Fwd.eml', 'message/rfc822'),
                    (2, 2, '1.0', NULL, NULL, 'a.pdf', 'application/pdf'),
                    (3, 2, NULL, '3', NULL, 'Other.eml', 'MESSAGE/RFC822'),
                    (4, 2, NULL, '3.2', NULL, 'b.pdf', 'application/pdf'),
                    (5, 2, NULL, '4', NULL, 'c.pdf', 'application/pdf'),
                    (6, 2, '5', NULL, NULL, 'mail.msg', 'application/vnd.ms-outlook'),
                    (7, 2, '0', NULL, 6, 'Held.eml', 'message/rfc822'),
                    (8, 2, '0.0', NULL, 6, 'd.pdf', 'application/pdf'),
                    (9, 4, '1.1', NULL, NULL, 'e.pdf', 'application/pdf'),
                    (10, 3, '1', NULL, NULL, 'Kept.eml', 'message/rfc822');",
        )
        .unwrap();
        upgrade_to(&mut conn, 102).unwrap();
        let ids = |sql: &str| -> Vec<i64> {
            conn.prepare(sql)
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        // The files numbered after a message, by its part or its IMAP
        // section, and those of the message an Outlook message file holds.
        // A multipart's parts aren't inside a message.
        assert_eq!(
            ids("SELECT id FROM attachments WHERE inside_message = 1 ORDER BY id"),
            [2, 4, 8]
        );
        // A draft keeps what was written here.
        assert_eq!(
            ids("SELECT message_id FROM bodies_to_read_again ORDER BY message_id"),
            [2]
        );
    }

    #[test]
    fn gmail_history_upgrade_keeps_notification_preview_deadlines() {
        let mut conn = staged(109);
        seed_mail_graph(&conn);
        conn.execute(
            "INSERT INTO notification_outbox (
               account_id, message_id, notified_message_id, preview_deadline, created_at
             ) VALUES (1, 1, 1, 42, 0)",
            [],
        )
        .unwrap();
        upgrade_to(&mut conn, 110).unwrap();
        let deadline: i64 = conn
            .query_row(
                "SELECT preview_deadline FROM notification_outbox WHERE message_id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(deadline, 42);
        conn.execute(
            "INSERT INTO gmail_history_threads (account_id, thread_id) VALUES (1, 't1')",
            [],
        )
        .unwrap();
        assert_eq!(foreign_key_violations(&conn).unwrap(), 0);
        conn.execute("DELETE FROM accounts WHERE id = 1", [])
            .unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM gmail_history_threads", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn upgrade_reads_again_what_gmail_refused_to_change() {
        let mut conn = staged(111);
        seed_mail_graph(&conn);
        conn.execute_batch(
            "INSERT INTO accounts (
                id, email, provider, auth_kind, mail_protocol, username, incoming_host,
                incoming_port, smtp_host, smtp_port, created_at, settings_json
             ) VALUES (2, 'me@gmail.example', 'gmail', 'oauth2', 'gmail', 'me', '', 0, '', 0, 0, '{}');
             INSERT INTO messages (id, account_id, gm_msgid, gm_thrid, date) VALUES
               (11, 2, 'moved', 't1', 1),
               (12, 2, 'starred', 't1', 1),
               (13, 2, 'read', 't2', 1),
               (14, 2, 'done', 't3', 1),
               (15, 2, 'draft', 't4', 1),
               (16, 2, 'waiting', 't5', 1);
             INSERT INTO gmail_history_threads (account_id, thread_id, added)
               VALUES (2, 't2', '[\"new\"]');
             UPDATE messages SET gm_thrid = 'imap' WHERE id = 1;
             INSERT INTO pending_actions (account_id, kind, message_id, state, created_at) VALUES
               (2, 'move', 11, 'failed', 1),
               (2, 'star', 12, 'failed', 1),
               (2, 'mark_read', 13, 'failed', 1),
               (2, 'move', 14, 'done', 1),
               (2, 'save_draft', 15, 'failed', 1),
               (2, 'move', 16, 'pending', 1),
               (2, 'empty_trash', NULL, 'failed', 1),
               (1, 'move', 1, 'failed', 1);",
        )
        .unwrap();
        upgrade_to(&mut conn, 112).unwrap();
        let listed = crate::db::repo::gmail::history_threads(&conn, 2).unwrap();
        assert_eq!(
            listed,
            [
                ("t1".to_owned(), vec![]),
                ("t2".to_owned(), vec!["new".to_owned()]),
            ]
        );
        let elsewhere = crate::db::repo::gmail::history_threads(&conn, 1).unwrap();
        assert!(elsewhere.is_empty(), "{elsewhere:?}");
    }
}
