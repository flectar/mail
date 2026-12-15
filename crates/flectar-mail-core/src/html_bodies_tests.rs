use super::*;
use crate::Paths;
use crate::db::testutil;

// As a shipping notice is kept: sanitized HTML, without a plain part.
const HTML: &str = "<html><head></head><body><div>Your order</div><div>has shipped</div>\
    <p>Your verification code is 482913</p></body></html>";
// As it reads now.
const READ: &str = "Your order\nhas shipped\nYour verification code is 482913\n";
// As a head left open was kept: holding the body as well.
const DOUBLED: &str = "<html><head><title>Receipt</title>\n<p>Total 12.00</p></head>\
    <body><p>Total 12.00</p></body></html>";
const PLAIN: &str = "Your order has shipped\r\nYour verification code is 482913\r\n";

/// What mail-parser 0.11 made of [`HTML`], its blocks run together.
fn joined() -> String {
    mail_parser::decoders::html::html_to_text(HTML)
}

/// A received message from a confirmed sender in conversation `thread_id`,
/// kept with `text` and `html`, and its preview and search terms from them.
fn seed(
    conn: &Connection,
    id: i64,
    thread_id: i64,
    is_draft: bool,
    text: Option<&str>,
    html: &str,
) {
    let snippet = crate::mime::make_snippet(text.unwrap_or(&joined()));
    conn.execute(
        "INSERT OR IGNORE INTO threads (id, account_id, subject_norm, snippet)
         VALUES (?1, 1, 'order', ?2)",
        params![thread_id, snippet],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages (
           id, account_id, thread_id, folder_id, subject, from_addr, to_json, cc_json,
           date, snippet, is_draft, sender_verification, body_state, embedding_state
         ) VALUES (?1, 1, ?2, 1, 'Your Acme code', 'a@test.dev', '[]', '[]', ?1, ?3,
                   ?4, 'domain', 'cached', 'done')",
        params![id, thread_id, snippet, is_draft],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO message_bodies (message_id, text_body, html_body) VALUES (?1, ?2, ?3)",
        params![id, text, html],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
         VALUES (?1, 'Your Acme code', 'a@test.dev', '', ?2)",
        params![id, text.unwrap_or(&snippet)],
    )
    .unwrap();
}

/// Starts the reading above every body kept, as step 086 does.
fn start(conn: &Connection) {
    conn.execute(
        "INSERT INTO html_bodies_to_read_again (below)
         SELECT message_id + 1 FROM message_bodies ORDER BY message_id DESC LIMIT 1",
        [],
    )
    .unwrap();
}

/// Reads the bodies again until none is left, as the loop does while the
/// foreground isn't busy. The conversations each batch changed.
fn drain(conn: &mut Connection) -> Vec<Vec<i64>> {
    let mut changed = Vec::new();
    loop {
        let ids = next_listed(conn).unwrap().unwrap();
        if ids.is_empty() {
            return changed;
        }
        let listed = kept_bodies(conn, ids).unwrap();
        changed.push(store_read(conn, read_listed(listed)).unwrap());
    }
}

/// Where the reading stands, while it goes on.
fn below(conn: &Connection) -> Option<i64> {
    conn.query_row("SELECT below FROM html_bodies_to_read_again", [], |row| {
        row.get(0)
    })
    .optional()
    .unwrap()
}

type Stored = (Option<String>, String, String, String, Option<String>);

/// A message's text, HTML, preview, semantic index state and code.
fn stored(conn: &Connection, id: i64) -> Stored {
    conn.query_row(
        "SELECT b.text_body, b.html_body, m.snippet, m.embedding_state, m.verification_code
         FROM messages m JOIN message_bodies b ON b.message_id = m.id WHERE m.id = ?1",
        [id],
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
    .unwrap()
}

#[test]
fn a_body_reads_again_where_it_was_read_from_its_html() {
    let joined = joined();
    assert_eq!(
        joined,
        "Your orderhas shippedYour verification code is 482913\n"
    );
    let changed = |text: &str| Some((Some(text.to_owned()), None));
    // Without text, with blank text, or with what mail-parser made of it.
    assert_eq!(read_again(None, HTML, false), changed(READ));
    assert_eq!(read_again(Some(" \r\n"), HTML, false), changed(READ));
    assert_eq!(read_again(Some(&joined), HTML, false), changed(READ));
    // As it reads now, as a plain part, or as other text.
    assert_eq!(read_again(Some(READ), HTML, false), None);
    assert_eq!(read_again(Some(PLAIN), HTML, false), None);
    assert_eq!(
        read_again(Some("Your order has shipped"), HTML, false),
        None
    );
    // A head that held the body loses it, and text read from both does too.
    let doubled_text = crate::mime::html_to_text(DOUBLED);
    assert_eq!(doubled_text, "Total 12.00\nTotal 12.00\n");
    let repaired = "<html><head><title>Receipt</title>\n</head>\
        <body><p>Total 12.00</p></body></html>";
    assert_eq!(
        read_again(Some(&doubled_text), DOUBLED, false),
        Some((Some("Total 12.00\n".to_owned()), Some(repaired.to_owned())))
    );
    assert_eq!(
        read_again(Some(PLAIN), DOUBLED, false),
        Some((None, Some(repaired.to_owned())))
    );
}

#[test]
fn listed_bodies_are_stored_as_downloaded_bodies_are() {
    let mut conn = testutil::conn();
    testutil::seed_account(&conn);
    let joined = joined();
    let doubled_text = crate::mime::html_to_text(DOUBLED);
    // 2 was downloaded ahead in its parts and 3 read whole, neither with a
    // plain part. 4 has one, 5 is a draft, 6's head held its body, and 7's
    // line of plain text is not what its HTML gave.
    seed(&conn, 2, 2, false, None, HTML);
    seed(&conn, 3, 2, false, Some(&joined), HTML);
    seed(&conn, 4, 3, false, Some(PLAIN), HTML);
    seed(&conn, 5, 3, true, None, HTML);
    seed(&conn, 6, 4, false, Some(&doubled_text), DOUBLED);
    seed(&conn, 7, 3, false, Some("Your order has shipped"), HTML);
    start(&conn);

    // One batch, newest first, changed the conversations of 6, then 3 and 2.
    assert_eq!(drain(&mut conn), [vec![4, 2]]);
    assert_eq!(below(&conn), Some(2));

    let read_snippet = "Your order has shipped Your verification code is 482913";
    for id in [2, 3] {
        assert_eq!(
            stored(&conn, id),
            (
                Some(READ.to_owned()),
                HTML.to_owned(),
                read_snippet.to_owned(),
                "pending".to_owned(),
                Some("482913".to_owned())
            ),
            "message {id}"
        );
    }
    let unchanged = |text: Option<&str>| -> Stored {
        (
            text.map(str::to_owned),
            HTML.to_owned(),
            crate::mime::make_snippet(text.unwrap_or(&joined)),
            "done".to_owned(),
            None,
        )
    };
    assert_eq!(stored(&conn, 4), unchanged(Some(PLAIN)));
    assert_eq!(stored(&conn, 5), unchanged(None));
    assert_eq!(stored(&conn, 7), unchanged(Some("Your order has shipped")));
    assert_eq!(
        stored(&conn, 6),
        (
            Some("Total 12.00\n".to_owned()),
            "<html><head><title>Receipt</title>\n</head>\
             <body><p>Total 12.00</p></body></html>"
                .to_owned(),
            "Total 12.00".to_owned(),
            "pending".to_owned(),
            None
        )
    );
    let thread_snippet = |id: i64| -> String {
        conn.query_row("SELECT snippet FROM threads WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .unwrap()
    };
    assert_eq!(
        [2, 3, 4].map(thread_snippet),
        [
            read_snippet.to_owned(),
            crate::mime::make_snippet(PLAIN),
            "Total 12.00".to_owned()
        ]
    );
    let matching = |terms: &str| -> Vec<i64> {
        conn.prepare("SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?1 ORDER BY rowid")
            .unwrap()
            .query_map([terms], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert_eq!(matching("shipped"), [2, 3, 4, 7]);
    assert_eq!(matching("orderhas"), [5]);
}

#[test]
fn gmail_text_a_tag_stripper_gave_reads_again() {
    // As a Google Scholar alert is kept: sanitized HTML, no plain part.
    let html = "<html><head><style>.gse_alrt_title{text-decoration:none}</style></head>\
        <body><p>Fish &amp; chips</p><p>Your verification code is 482913</p></body></html>";
    let stripped = tag_stripped_text(html);
    assert_eq!(
        stripped,
        ".gse_alrt_title{text-decoration:none} Fish &amp; chips Your verification code is 482913"
    );
    let plain = "Fish & chips\r\nYour verification code is 482913\r\n";
    assert_eq!(read_again(Some(&stripped), html, false), None);
    let mut conn = testutil::conn();
    testutil::seed_account(&conn);
    conn.execute_batch(
        "INSERT INTO accounts (
           id, email, provider, auth_kind, mail_protocol, username, incoming_host,
           incoming_port, smtp_host, smtp_port, created_at, settings_json
         ) VALUES (2, 'me@gmail.test', 'gmail', 'oauth2', 'gmail', 'me', 'h', 993,
                   'h', 587, 0, '{}');
         INSERT INTO folders (id, account_id, path, role) VALUES (3, 2, 'INBOX', 'inbox');
         INSERT INTO threads (id, account_id, subject_norm) VALUES (1, 1, 'code');",
    )
    .unwrap();
    // 2 is read again. 3 has a plain part, 4 is a draft, 5 was read whole
    // from its original, 6 was kept before Gmail had it, and 1 is IMAP mail.
    for (id, account_id, thread_id, gm_msgid, raw_path, is_draft, is_outgoing, text) in [
        (1, 1, 1, None, None, false, false, stripped.as_str()),
        (2, 2, 2, Some("g2"), None, false, false, stripped.as_str()),
        (3, 2, 3, Some("g3"), None, false, false, plain),
        (4, 2, 3, Some("g4"), None, true, false, stripped.as_str()),
        (
            5,
            2,
            3,
            Some("g5"),
            Some("/mail/gmail-g5.eml"),
            false,
            false,
            stripped.as_str(),
        ),
        (6, 2, 3, None, None, false, true, stripped.as_str()),
    ] {
        let folder_id = if account_id == 1 { 1 } else { 3 };
        conn.execute(
            "INSERT OR IGNORE INTO threads (id, account_id, subject_norm, snippet)
             VALUES (?1, 2, 'code', ?2)",
            params![thread_id, stripped],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (
               id, account_id, thread_id, folder_id, subject, from_addr, to_json, cc_json,
               date, snippet, gm_msgid, raw_path, is_draft, is_outgoing,
               sender_verification, body_state, embedding_state
             ) VALUES (?1, ?2, ?3, ?4, 'Your Acme code', 'a@test.dev', '[]', '[]', ?1,
                       ?5, ?6, ?7, ?8, ?9, 'domain', 'cached', 'done')",
            params![
                id,
                account_id,
                thread_id,
                folder_id,
                crate::mime::make_snippet(text),
                gm_msgid,
                raw_path,
                is_draft,
                is_outgoing
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_bodies (message_id, text_body, html_body) VALUES (?1, ?2, ?3)",
            params![id, text, html],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
             VALUES (?1, 'Your Acme code', 'a@test.dev', '', ?2)",
            params![id, text],
        )
        .unwrap();
    }
    start(&conn);

    assert_eq!(drain(&mut conn), [vec![2]]);
    let read = |id: i64| -> (String, String, String, Option<String>) {
        conn.query_row(
            "SELECT b.text_body, m.snippet, m.embedding_state, m.verification_code
             FROM messages m JOIN message_bodies b ON b.message_id = m.id WHERE m.id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
    };
    let read_snippet = "Fish & chips Your verification code is 482913";
    assert_eq!(
        read(2),
        (
            "Fish & chips\nYour verification code is 482913\n".to_owned(),
            read_snippet.to_owned(),
            "pending".to_owned(),
            Some("482913".to_owned())
        )
    );
    assert_eq!(
        read(3),
        (
            plain.to_owned(),
            crate::mime::make_snippet(plain),
            "done".to_owned(),
            None
        )
    );
    for id in [1, 4, 5, 6] {
        assert_eq!(
            read(id),
            (stripped.clone(), stripped.clone(), "done".to_owned(), None),
            "message {id}"
        );
    }
    let thread_snippet = |id: i64| -> String {
        conn.query_row("SELECT snippet FROM threads WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .unwrap()
    };
    assert_eq!(thread_snippet(2), read_snippet);
    assert_eq!(thread_snippet(3), stripped);
    let matching = |terms: &str| -> Vec<i64> {
        conn.prepare("SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?1 ORDER BY rowid")
            .unwrap()
            .query_map([terms], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert_eq!(matching("decoration"), [1, 4, 5, 6]);
    assert_eq!(matching("amp"), [1, 4, 5, 6]);
    assert_eq!(matching("chips"), [1, 2, 3, 4, 5, 6]);
}

#[test]
fn a_body_stored_after_it_was_read_stays_as_stored() {
    let mut conn = testutil::conn();
    testutil::seed_account(&conn);
    seed(&conn, 2, 2, false, None, HTML);
    start(&conn);
    let listed_now = kept_bodies(&conn, next_listed(&conn).unwrap().unwrap()).unwrap();
    let read = read_listed(listed_now);
    // The message is downloaded again meanwhile, with a plain part.
    repo::messages::store_body(&conn, 2, Some(PLAIN), Some(HTML), None, false, None).unwrap();

    assert_eq!(store_read(&mut conn, read).unwrap(), Vec::<i64>::new());
    assert_eq!(below(&conn), Some(2));
    assert_eq!(stored(&conn, 2).0.as_deref(), Some(PLAIN));
}

#[test]
fn a_batch_holds_sixteen_bodies_or_about_a_megabyte_of_html() {
    let conn = testutil::conn();
    testutil::seed_account(&conn);
    for id in 1..=20 {
        seed(&conn, id, 1, false, None, HTML);
    }
    start(&conn);
    let ids = |listed: Vec<Listed>| -> Vec<i64> {
        listed.into_iter().map(|listed| listed.message_id).collect()
    };
    let first = kept_bodies(&conn, next_listed(&conn).unwrap().unwrap()).unwrap();
    assert_eq!(ids(first), (5..=20).rev().collect::<Vec<_>>());

    // Two large ones pass a megabyte, and the batch ends with the second.
    let large = format!("<p>{}</p>", "news ".repeat(120_000));
    for id in [21, 22, 23] {
        seed(&conn, id, 1, false, None, &large);
    }
    conn.execute("UPDATE html_bodies_to_read_again SET below = 24", [])
        .unwrap();
    let first = kept_bodies(&conn, next_listed(&conn).unwrap().unwrap()).unwrap();
    assert_eq!(ids(first), [23, 22]);
}

#[tokio::test]
async fn the_reading_waits_while_an_account_syncs() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            seed(conn, 2, 2, false, None, HTML);
            start(conn);
            conn.execute("UPDATE accounts SET sync_state = 'syncing'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut events = core.bus.subscribe();

    assert_eq!(core.read_html_bodies_again(true).await.unwrap(), Turn::Busy);
    // Between looks, the reading goes on.
    assert_eq!(
        core.read_html_bodies_again(false).await.unwrap(),
        Turn::Read
    );
    // Other work at startup may tell of every list changing, naming none.
    let changed = loop {
        match events.try_recv().unwrap() {
            CoreEvent::MailUpdated { thread_ids } if !thread_ids.is_empty() => break thread_ids,
            _ => {}
        }
    };
    assert_eq!(changed, [2]);
    assert_eq!(core.read_html_bodies_again(true).await.unwrap(), Turn::Done);
    let (text, below) = core
        .db
        .read(|conn| Ok((stored(conn, 2).0, below(conn))))
        .await
        .unwrap();
    assert_eq!(text.as_deref(), Some(READ));
    // Done, the reading leaves no trace.
    assert_eq!(below, None);
}
