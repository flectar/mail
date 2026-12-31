use super::*;
use crate::config::Paths;

/// A core with account 1, me@test.dev, and a second account, 2.
async fn core() -> (tempfile::TempDir, Core) {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    core.db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            let account = repo::accounts::get_config(conn, 1)?.unwrap();
            repo::sender_identities::ensure_primary(conn, &account)?;
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username,
                 incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                 mail_protocol, settings_json)
                 SELECT 2, 'other@test.dev', provider, auth_kind, 'other', incoming_host,
                        incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                        settings_json
                 FROM accounts WHERE id = 1",
                [],
            )?;
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role) VALUES (2, 2, 'INBOX', 'inbox')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (temp, core)
}

/// A message in its own thread of `account`, from Pat to the user and Sam,
/// copied to Kim and Pat again, and blind-copied to Lee.
async fn message(core: &Core, account: i64, header_id: &str, automated: bool, text: &str) -> i64 {
    let (header_id, text) = (header_id.to_owned(), text.to_owned());
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO threads (account_id, subject_norm, unread_count, last_message_at)
                 VALUES (?1, 'lunch', 1, 1000)",
                [account],
            )?;
            let thread_id = conn.last_insert_rowid();
            let people = |list: &[(Option<&str>, &str)]| {
                serde_json::to_string(
                    &list
                        .iter()
                        .map(|(name, email)| Address {
                            name: name.map(str::to_owned),
                            email: (*email).to_owned(),
                        })
                        .collect::<Vec<_>>(),
                )
                .unwrap()
            };
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id,
                 subject, from_name, from_addr, to_json, cc_json, bcc_json, date, is_read,
                 is_automated, is_draft, is_outgoing)
                 VALUES (?1, ?2, ?2, ?1, ?3, 'RE: [EXT] Lunch  on Friday', ' Pat ',
                         'pat@example.com', ?4, ?5, ?6, 1765000000000, 0, ?7, 0, 0)",
                rusqlite::params![
                    thread_id,
                    account,
                    header_id,
                    people(&[(None, "ME@test.dev"), (Some("Sam"), "sam@example.com")]),
                    people(&[
                        (Some("Kim"), "kim@example.com"),
                        (None, "PAT@example.com"),
                        (None, "not an address"),
                    ]),
                    people(&[(Some("Lee"), "lee@example.com")]),
                    automated as i64,
                ],
            )?;
            let id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, ?2)",
                rusqlite::params![id, text],
            )?;
            Ok(id)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn an_event_from_a_message_takes_its_topic_people_notes_and_link() {
    let (_temp, core) = core().await;
    let id = message(
        &core,
        1,
        "CAF+x/y@mail.example",
        false,
        "Lunch on Friday at 1pm?\n\n-- \nPat\n\nOn Monday, Sam wrote:\n> Earlier",
    )
    .await;
    let event = core.event_from_message(id).await.unwrap();
    assert_eq!(event.account_id, 1);
    assert_eq!(event.title, "Lunch on Friday");
    let people = event
        .people
        .iter()
        .map(|person| (person.name.as_deref(), person.email.as_str()))
        .collect::<Vec<_>>();
    // The user and the Bcc aren't invited, and Pat only once.
    assert_eq!(
        people,
        [
            (Some("Pat"), "pat@example.com"),
            (Some("Sam"), "sam@example.com"),
            (Some("Kim"), "kim@example.com"),
        ]
    );
    assert_eq!(event.notes, "Lunch on Friday at 1pm?");
    assert_eq!(event.sent_at, 1_765_000_000_000);
    assert_eq!(event.link.as_deref(), Some("mid:CAF+x%2Fy@mail.example"));
}

#[tokio::test]
async fn an_event_from_a_message_invites_those_whose_mailbox_is_open_here() {
    let (_temp, core) = core().await;
    // Sam shares their mailbox with the user.
    core.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username,
                 incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                 mail_protocol, settings_json)
                 SELECT 3, 'sam@example.com', provider, auth_kind, username, incoming_host,
                        incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                        settings_json
                 FROM accounts WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, role) VALUES (3, 3, 'INBOX', 'inbox');",
            )?;
            crate::db::testutil::share_account(conn, 3);
            let sams = repo::accounts::get_config(conn, 3)?.unwrap();
            repo::sender_identities::ensure_primary(conn, &sams)
        })
        .await
        .unwrap();
    let invited = async |account| {
        let id = message(&core, account, "", false, "Lunch?").await;
        let event = core.event_from_message(id).await.unwrap();
        event
            .people
            .into_iter()
            .map(|person| person.email)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        invited(1).await,
        ["pat@example.com", "sam@example.com", "kim@example.com"]
    );
    // The user handles Sam's own mail for them.
    assert_eq!(invited(3).await, ["pat@example.com", "kim@example.com"]);
}

#[tokio::test]
async fn mail_from_a_list_or_a_program_invites_nobody_and_long_notes_stop_at_a_line() {
    let (_temp, core) = core().await;
    let line = "Doors open at seven. ".repeat(20);
    let text = std::iter::repeat_n(line.trim_end(), 40)
        .collect::<Vec<_>>()
        .join("\n");
    let id = message(&core, 1, "", true, &text).await;
    let event = core.event_from_message(id).await.unwrap();
    assert!(event.people.is_empty());
    assert_eq!(event.link, None);
    assert!(event.notes.chars().count() <= EVENT_NOTES_LIMIT + 2);
    assert!(event.notes.ends_with(".\n…"), "{}", event.notes);
}

#[tokio::test]
async fn a_message_link_finds_the_message_in_the_event_s_account_first() {
    let (_temp, core) = core().await;
    let elsewhere = message(&core, 2, "same@mail.example", false, "Hi").await;
    let here = message(&core, 1, "same@mail.example", false, "Hi").await;
    let only_elsewhere = message(&core, 2, "a/b@mail.example", false, "Hi").await;
    let found = |link: &'static str, account| {
        let core = &core;
        async move {
            core.message_for_link(link, account)
                .await
                .unwrap()
                .map(|found| found.message_id)
        }
    };
    assert_eq!(found("mid:same@mail.example", 1).await, Some(here));
    assert_eq!(found("mid:same@mail.example", 2).await, Some(elsewhere));
    assert_eq!(
        found("mid:a%2Fb@mail.example", 1).await,
        Some(only_elsewhere)
    );
    assert_eq!(found("mid:gone@mail.example", 1).await, None);
    assert_eq!(found("https://example.com", 1).await, None);
}

/// A copy that wasn't thrown away comes first, wherever it is, then one in the
/// open account. A draft can have the Message-ID of a message that went out,
/// and is never what a link means.
#[tokio::test]
async fn a_message_link_leaves_trash_and_spam_for_last_and_drafts_out() {
    let (_temp, core) = core().await;
    let id = "same@mail.example";
    let mut copies = Vec::new();
    for account in [1, 1, 1, 2] {
        copies.push(message(&core, account, id, false, "Hi").await);
    }
    let [draft, trashed, kept, elsewhere] = copies[..] else {
        unreachable!()
    };
    core.db
        .write(move |conn| {
            conn.execute_batch(&format!(
                "INSERT INTO folders (id, account_id, path, role) VALUES (9, 1, 'Trash', 'trash');
                 INSERT INTO folders (id, account_id, path, parent_id) VALUES (10, 1, 'Trash/Old', 9);
                 UPDATE messages SET is_draft = 1 WHERE id = {draft};
                 UPDATE messages SET folder_id = 10 WHERE id = {trashed};"
            ))?;
            Ok(())
        })
        .await
        .unwrap();
    let found = |account| {
        let core = &core;
        async move {
            let found = core.messages_for_link("mid:same@mail.example", account);
            let found = found.await.unwrap().into_iter();
            found.map(|found| found.message_id).collect::<Vec<_>>()
        }
    };
    assert_eq!(found(0).await, [kept, elsewhere, trashed]);
    assert_eq!(found(2).await, [elsewhere, kept, trashed]);
    // Mail that is kept on this device alone has a link as well.
    core.db
        .write(move |conn| {
            conn.execute_batch(&format!(
                "UPDATE accounts
                 SET mail_protocol = 'local', email = NULL, provider = NULL, auth_kind = NULL,
                     username = NULL, incoming_host = NULL, incoming_port = NULL,
                     smtp_host = NULL, smtp_port = NULL, settings_json = NULL
                 WHERE id = 2;
                 UPDATE messages SET is_draft = 1 WHERE id = {kept};"
            ))?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(found(1).await, [elsewhere, trashed]);
}

/// What "Copy link" and agents get.
#[tokio::test]
async fn messages_have_a_link_unless_they_are_drafts_or_have_no_message_id() {
    let (_temp, core) = core().await;
    let id = message(&core, 1, "a/b@mail.example", false, "Hi").await;
    let detail = core.stored_message(id).await.unwrap();
    let thread = detail.thread_id;
    let links = || async {
        let row = core.get_message_summary(id).await.unwrap().unwrap();
        let detail = core.stored_message(id).await.unwrap();
        let thread = core.get_thread_summary(thread).await.unwrap().unwrap();
        [row.link, detail.link, thread.link]
    };
    let link = Some("mid:a%2Fb@mail.example".to_owned());
    assert_eq!(links().await, [link.clone(), link.clone(), link.clone()]);
    // A conversation's is that of its newest message, but not of a draft.
    let answer = message(&core, 1, "answer@mail.example", false, "Hi").await;
    let change = |sql: String| core.db.write(move |conn| Ok(conn.execute_batch(&sql)?));
    change(format!(
        "UPDATE messages SET thread_id = {thread}, date = date + 1, is_draft = 1 WHERE id = {answer}"
    ))
    .await
    .unwrap();
    assert_eq!(links().await[2], link);
    change(format!(
        "UPDATE messages SET is_draft = 0 WHERE id = {answer}"
    ))
    .await
    .unwrap();
    assert_eq!(links().await[2].as_deref(), Some("mid:answer@mail.example"));
    change("UPDATE messages SET message_id = NULL".into())
        .await
        .unwrap();
    assert_eq!(links().await, [None, None, None]);
    change(format!(
        "UPDATE messages SET message_id = 'draft@mail.example', is_draft = 1 WHERE id = {id}"
    ))
    .await
    .unwrap();
    assert_eq!(links().await, [None, None, None]);
}

#[tokio::test]
async fn an_event_keeps_its_link_to_the_message_and_refuses_other_links() {
    let (_temp, core) = core().await;
    let args = |url: &str| CreateEventArgs {
        account_id: 0,
        calendar_id: None,
        summary: "Lunch".into(),
        description: None,
        location: None,
        join_url: None,
        starts_at: 1_000,
        ends_at: 3_601_000,
        all_day: false,
        attendees: Vec::new(),
        url: Some(url.to_owned()),
    };
    let event = core
        .create_event(args(" mid:CAF+x%2Fy@mail.example "))
        .await
        .unwrap();
    assert_eq!(event.url.as_deref(), Some("mid:CAF+x%2Fy@mail.example"));
    let stored = core
        .calendar_db
        .read(move |conn| Ok(repo::calendar::get(conn, event.id)?.unwrap()))
        .await
        .unwrap();
    assert_eq!(stored.url.as_deref(), Some("mid:CAF+x%2Fy@mail.example"));
    assert!(
        core.create_event(args("javascript:alert(1)"))
            .await
            .is_err()
    );
    assert!(
        core.create_event(args("https://example.com/menu"))
            .await
            .is_ok()
    );
}

#[test]
fn a_calendar_s_copy_of_an_event_keeps_its_message_link() {
    let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nDTSTART:20261210T090000Z\r\n\
               URL:mid:abc%2Fdef@mail.example\r\nSUMMARY:Lunch\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = calendar::parse_ics(raw).remove(0);
    assert_eq!(event.url.as_deref(), Some("mid:abc%2Fdef@mail.example"));
    let other = raw.replace("mid:abc%2Fdef@mail.example", "ftp://example.com/x");
    assert_eq!(calendar::parse_ics(&other).remove(0).url, None);
}

#[tokio::test]
async fn a_server_copy_without_a_url_keeps_the_message_link() {
    let (_temp, core) = core().await;
    let urls = core
        .calendar_db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO calendar_connections (id, account_id, kind, base_url)
                 VALUES (1, 1, 'generic', 'https://dav.test/');
                 INSERT INTO calendars (id, account_id, connection_id, url)
                 VALUES (1, 1, 1, 'https://dav.test/cal/');",
            )?;
            let copy = |url: Option<&str>| crate::calendar::IcsEvent {
                uid: "lunch@test".into(),
                summary: Some("Lunch".into()),
                starts_at_ms: 1_000,
                url: url.map(str::to_owned),
                ..Default::default()
            };
            let mut urls = Vec::new();
            // The message's link, a copy without it, a web page the server
            // gives instead, and a copy without that.
            for url in [
                Some("mid:abc@mail.example"),
                None,
                Some("https://example.com/menu"),
                None,
            ] {
                repo::calendar::upsert_remote(conn, 1, 1, "/cal/lunch.ics", "e", "", &copy(url))?;
                urls.push(conn.query_row(
                    "SELECT url FROM calendar_events WHERE caldav_href = '/cal/lunch.ics'",
                    [],
                    |row| row.get::<_, Option<String>>(0),
                )?);
            }
            Ok(urls)
        })
        .await
        .unwrap();
    let link = Some("mid:abc@mail.example".to_owned());
    assert_eq!(
        urls,
        [
            link.clone(),
            link,
            Some("https://example.com/menu".to_owned()),
            None
        ]
    );
}
