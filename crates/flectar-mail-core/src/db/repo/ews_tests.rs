use super::*;
use crate::db::repo::actions;
use crate::db::testutil;
use crate::models::roles;

/// Exchange account 1, with no folders yet.
fn account() -> Connection {
    let conn = testutil::conn();
    conn.execute(
        "INSERT INTO accounts (id, email, provider, auth_kind, mail_protocol, username, ews_url,
           incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json)
         VALUES (1, 'me@example.test', 'generic', 'password', 'exchange', 'me',
                 'https://mail.example.test/EWS/Exchange.asmx', '', 0, '', 0, 0,
                 '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
        [],
    )
    .unwrap();
    conn
}

fn placed(
    ews_id: &str,
    path: &str,
    role: Option<&'static str>,
    parent: Option<&str>,
) -> PlacedFolder {
    PlacedFolder {
        ews_id: ews_id.into(),
        path: path.into(),
        role,
        parent_id: parent.map(Into::into),
    }
}

/// A folder as (path, role, ews id, parent's path).
type Folder = (String, Option<String>, Option<String>, Option<String>);

/// The account's folders.
fn folders(conn: &Connection) -> Vec<Folder> {
    conn.prepare(
        "SELECT f.path, f.role, f.ews_id, p.path FROM folders f
         LEFT JOIN folders p ON p.id = f.parent_id
         WHERE f.account_id = 1 ORDER BY f.path",
    )
    .unwrap()
    .query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

fn folder_id(conn: &Connection, ews_id: &str) -> i64 {
    by_ews_id(conn, 1, ews_id).unwrap().unwrap()
}

/// A message in its own thread in `folder`, with the id `ews_id` on the
/// server unless it's only here; its id.
fn message(conn: &Connection, folder: i64, ews_id: Option<&str>, date: i64) -> i64 {
    conn.execute(
        "INSERT INTO threads (account_id, subject_norm, unread_count, last_message_at)
         VALUES (1, 'hello', 1, ?1)",
        params![date],
    )
    .unwrap();
    let thread_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO messages (thread_id, account_id, folder_id, subject, from_addr, date,
           is_read, is_automated, is_draft, is_outgoing, ews_id, size, raw_path)
         VALUES (?1, 1, ?2, 'Hello', 'ana@example.test', ?3, 0, 0, 0, 0, ?4, 1000,
                 '/mail/' || ?1 || '.ews.eml')",
        params![thread_id, folder, date, ews_id],
    )
    .unwrap();
    conn.last_insert_rowid()
}

fn exists(conn: &Connection, message_id: i64) -> bool {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE id = ?1)",
        params![message_id],
        |row| row.get(0),
    )
    .unwrap()
}

fn queue_star(conn: &Connection, message_id: i64) {
    actions::enqueue(
        conn,
        1,
        "star",
        Some(message_id),
        None,
        &serde_json::json!({}),
        None,
    )
    .unwrap();
}

#[test]
fn the_folder_tree_and_its_state_are_kept() {
    let conn = account();
    assert_eq!(folder_state(&conn, 1).unwrap(), None);
    set_folder_state(&conn, 1, Some("tree-1")).unwrap();
    set_folder_state(&conn, 1, Some("tree-2")).unwrap();
    assert_eq!(folder_state(&conn, 1).unwrap().as_deref(), Some("tree-2"));

    let folder = |id: &str, parent: &str, name: &str, mail: bool| TreeFolder {
        ews_id: id.into(),
        parent_id: Some(parent.into()),
        name: name.into(),
        mail,
        hidden: false,
    };
    change_tree(
        &conn,
        1,
        &[
            folder("a", "root", "Inbox", true),
            folder("b", "root", "Calendar", false),
        ],
        &[],
        true,
    )
    .unwrap();
    change_tree(
        &conn,
        1,
        &[folder("a", "root", "Postvak IN", true)],
        &["b".into()],
        false,
    )
    .unwrap();
    assert_eq!(
        tree(&conn, 1).unwrap(),
        vec![folder("a", "root", "Postvak IN", true)]
    );
    // A listing of every folder replaces the tree.
    change_tree(
        &conn,
        1,
        &[folder("c", "root", "Projects", true)],
        &[],
        true,
    )
    .unwrap();
    assert_eq!(
        tree(&conn, 1).unwrap(),
        vec![folder("c", "root", "Projects", true)]
    );
}

#[test]
fn folders_take_their_places_and_keep_their_rows() {
    let conn = account();
    // The Drafts a draft saved before the first sync made, with the draft.
    conn.execute(
        "INSERT INTO folders (id, account_id, path, delimiter, role) VALUES (7, 1, 'Drafts', '/', 'drafts')",
        [],
    )
    .unwrap();
    let draft = message(&conn, 7, None, 1000);
    let (removed, moved) = place_folders(
        &conn,
        1,
        &[
            placed("in", "Inbox", Some(roles::INBOX), None),
            placed("dr", "Concepten", Some(roles::DRAFTS), None),
            placed("pr", "Projects", None, None),
            placed("q1", "Projects / Q1", None, Some("pr")),
        ],
    )
    .unwrap();
    assert_eq!(removed, Removed::default());
    assert!(moved.is_empty());
    assert_eq!(
        folders(&conn),
        vec![
            (
                "Concepten".into(),
                Some("drafts".into()),
                Some("dr".into()),
                None
            ),
            (
                "Inbox".into(),
                Some("inbox".into()),
                Some("in".into()),
                None
            ),
            ("Projects".into(), None, Some("pr".into()), None),
            (
                "Projects / Q1".into(),
                None,
                Some("q1".into()),
                Some("Projects".into())
            ),
        ]
    );
    // The server's Drafts took over the row, and the draft with it.
    assert_eq!(folder_id(&conn, "dr"), 7);
    let (delimiter, can_rename): (String, bool) = conn
        .query_row(
            "SELECT delimiter, can_rename FROM folders WHERE id = 7",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((delimiter.as_str(), can_rename), (DELIMITER, false));
    assert!(exists(&conn, draft));

    // Folders that swap names keep their rows.
    let projects = folder_id(&conn, "pr");
    let q1 = folder_id(&conn, "q1");
    place_folders(
        &conn,
        1,
        &[
            placed("in", "Inbox", Some(roles::INBOX), None),
            placed("dr", "Concepten", Some(roles::DRAFTS), None),
            placed("q1", "Projects", None, None),
            placed("pr", "Q1", None, None),
        ],
    )
    .unwrap();
    assert_eq!(folder_id(&conn, "pr"), projects);
    assert_eq!(folder_id(&conn, "q1"), q1);
    assert_eq!(
        folders(&conn)
            .into_iter()
            .map(|(path, _, ews_id, parent)| (path, ews_id.unwrap(), parent))
            .collect::<Vec<_>>(),
        vec![
            ("Concepten".into(), "dr".into(), None),
            ("Inbox".into(), "in".into(), None),
            ("Projects".into(), "q1".into(), None),
            ("Q1".into(), "pr".into(), None),
        ]
    );
}

#[test]
fn a_folder_whose_path_is_taken_gets_the_end_of_its_id() {
    let conn = account();
    place_folders(
        &conn,
        1,
        &[
            placed("a", "Notes", None, None),
            placed("AAMkAD+xy/Z12345678==", "Notes", None, None),
            placed("BBMkAD-12345678", "Notes", None, None),
        ],
    )
    .unwrap();
    let path = |ews_id: &str| -> String {
        conn.query_row(
            "SELECT path FROM folders WHERE ews_id = ?1",
            params![ews_id],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(path("a"), "Notes");
    assert_eq!(path("AAMkAD+xy/Z12345678=="), "Notes [12345678]");
    assert_eq!(path("BBMkAD-12345678"), "Notes [12345678] 2");
}

#[test]
fn choices_follow_folder_ids_through_a_swap_and_a_display_suffix_change() {
    let conn = account();
    let place = |one, two| {
        place_folders(
            &conn,
            1,
            &[placed("a", one, None, None), placed("b", two, None, None)],
        )
        .unwrap();
    };
    place("Work", "Notes");
    let settings = || {
        crate::db::repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings
    };
    let mut choices = settings();
    choices.hidden_folders.insert("Work".into());
    choices.unsynced_folders.insert("Notes".into());
    crate::db::repo::accounts::set_settings(&conn, 1, &choices).unwrap();

    place("Notes", "Work");
    assert_eq!(settings().hidden_folders, ["Notes".into()].into());
    assert_eq!(settings().unsynced_folders, ["Work".into()].into());
    place("Notes", "Notes");
    assert_eq!(settings().unsynced_folders, ["Notes [b]".into()].into());
    place("Work", "Notes");
    assert_eq!(settings().hidden_folders, choices.hidden_folders);
    assert_eq!(settings().unsynced_folders, choices.unsynced_folders);
}

#[test]
fn new_and_renamed_folders_do_not_inherit_choices_from_deleted_folders() {
    let conn = account();
    place_folders(
        &conn,
        1,
        &[
            placed("a", "Work", None, None),
            placed("b", "Lists", None, None),
            placed("c", "Notes", None, None),
        ],
    )
    .unwrap();
    let settings = || {
        crate::db::repo::accounts::get_config(&conn, 1)
            .unwrap()
            .unwrap()
            .settings
    };
    let mut choices = settings();
    choices.hidden_folders = ["Work".into(), "Lists".into()].into();
    choices.unsynced_folders = ["Lists".into(), "Notes".into()].into();
    choices.favorite_folders.insert("Lists".into(), 1);
    crate::db::repo::accounts::set_settings(&conn, 1, &choices).unwrap();
    place_folders(
        &conn,
        1,
        &[
            placed("c", "Work", None, None),
            placed("new", "Lists", None, None),
        ],
    )
    .unwrap();
    let kept = settings();
    assert!(kept.hidden_folders.is_empty());
    assert_eq!(kept.unsynced_folders, ["Work".into()].into());
    assert_eq!(kept.favorite_folders, choices.favorite_folders);
}

#[test]
fn a_folder_back_on_the_server_takes_over_the_one_its_mail_kept() {
    let conn = account();
    // A folder no longer on the server stays while mail only this device
    // has is in it.
    conn.execute(
        "INSERT INTO folders (id, account_id, path, missing_on_server) VALUES (9, 1, 'Notes', 1)",
        [],
    )
    .unwrap();
    let local = message(&conn, 9, None, 1000);
    place_folders(&conn, 1, &[placed("n", "Notes", None, None)]).unwrap();
    assert_eq!(folder_id(&conn, "n"), 9);
    let missing: bool = conn
        .query_row(
            "SELECT missing_on_server FROM folders WHERE id = 9",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!missing);
    assert!(exists(&conn, local));
}

#[test]
fn a_folder_gone_from_the_server_goes_with_its_mail() {
    let conn = account();
    place_folders(
        &conn,
        1,
        &[
            placed("in", "Inbox", Some(roles::INBOX), None),
            placed("dr", "Drafts", Some(roles::DRAFTS), None),
            placed("old", "Old", None, None),
            placed("tmp", "Temp", None, None),
        ],
    )
    .unwrap();
    let old = folder_id(&conn, "old");
    let tmp = folder_id(&conn, "tmp");
    let gone = message(&conn, old, Some("m1"), 1000);
    let starred = message(&conn, old, Some("m2"), 1000);
    queue_star(&conn, starred);
    let temporary = message(&conn, tmp, Some("m3"), 1000);
    // A draft written here, never on the server.
    let draft = message(&conn, tmp, None, 1000);
    conn.execute(
        "INSERT INTO drafts_meta (message_id) VALUES (?1)",
        params![draft],
    )
    .unwrap();

    let (removed, moved) = place_folders(
        &conn,
        1,
        &[
            placed("in", "Inbox", Some(roles::INBOX), None),
            placed("dr", "Drafts", Some(roles::DRAFTS), None),
        ],
    )
    .unwrap();
    // The server's mail went, files and all, and work queued on it with it.
    assert!(!exists(&conn, gone) && !exists(&conn, starred) && !exists(&conn, temporary));
    assert_eq!(removed.thread_ids.len(), 3);
    assert_eq!(removed.paths.len(), 3);
    let state: String = conn
        .query_row("SELECT state FROM pending_actions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(state, "cancelled");
    // The draft moved to Drafts, and the folders went.
    assert_eq!(moved.len(), 1);
    let drafts = folder_id(&conn, "dr");
    assert_eq!(
        conn.query_row(
            "SELECT folder_id FROM messages WHERE id = ?1",
            params![draft],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        drafts
    );
    assert_eq!(
        folders(&conn)
            .into_iter()
            .map(|(path, ..)| path)
            .collect::<Vec<_>>(),
        vec!["Drafts", "Inbox"]
    );
}

#[test]
fn a_listing_removes_the_mail_it_did_not_meet() {
    let conn = account();
    place_folders(&conn, 1, &[placed("in", "Inbox", Some(roles::INBOX), None)]).unwrap();
    let inbox = folder_id(&conn, "in");
    set_item_state(&conn, inbox, "items-1").unwrap();
    let met = message(&conn, inbox, Some("m1"), 1000);
    let missed = message(&conn, inbox, Some("m2"), 1000);
    let waiting = message(&conn, inbox, Some("m3"), 1000);
    queue_star(&conn, waiting);
    let local = message(&conn, inbox, None, 1000);

    begin_listing(&conn, inbox, Some(500)).unwrap();
    let folder = synced_folders(&conn, 1).unwrap().remove(0);
    assert_eq!(
        (folder.item_state, folder.listing, folder.history_from),
        (None, true, Some(500))
    );
    let kept = super::message(&conn, 1, "m1").unwrap().unwrap();
    assert!(keep_message(&conn, &kept, inbox, true, false).unwrap());

    let removed = finish_listing(&conn, inbox).unwrap();
    assert_eq!(removed.paths.len(), 1);
    assert!(exists(&conn, met) && exists(&conn, waiting) && exists(&conn, local));
    assert!(!exists(&conn, missed));
    let unlisted: i64 = conn
        .query_row("SELECT SUM(ews_unlisted) FROM messages", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(unlisted, 0);
    assert!(!synced_folders(&conn, 1).unwrap()[0].listing);
}

#[test]
fn work_on_its_way_to_the_server_keeps_a_message_as_it_is() {
    let conn = account();
    place_folders(
        &conn,
        1,
        &[
            placed("in", "Inbox", Some(roles::INBOX), None),
            placed("ar", "Archive", None, None),
        ],
    )
    .unwrap();
    let inbox = folder_id(&conn, "in");
    let archive = folder_id(&conn, "ar");
    let id = message(&conn, inbox, Some("m1"), 1000);
    let kept = super::message(&conn, 1, "m1").unwrap().unwrap();
    assert_eq!((kept.id, kept.size, kept.is_read), (id, Some(1000), false));

    assert!(set_read(&conn, &kept, true).unwrap());
    let kept = super::message(&conn, 1, "m1").unwrap().unwrap();
    assert!(!set_read(&conn, &kept, true).unwrap());

    queue_star(&conn, id);
    assert!(!keep_message(&conn, &kept, archive, false, true).unwrap());
    assert!(!set_read(&conn, &kept, false).unwrap());
    assert_eq!(remove_message(&conn, &kept).unwrap(), Removed::default());
    let now = super::message(&conn, 1, "m1").unwrap().unwrap();
    assert_eq!(
        (now.folder_id, now.is_read, now.is_starred),
        (Some(inbox), true, false)
    );

    conn.execute("UPDATE pending_actions SET state = 'done'", [])
        .unwrap();
    assert!(keep_message(&conn, &now, archive, false, true).unwrap());
    let moved = super::message(&conn, 1, "m1").unwrap().unwrap();
    assert_eq!(
        (moved.folder_id, moved.is_read, moved.is_starred),
        (Some(archive), false, true)
    );
    let removed = remove_message(&conn, &moved).unwrap();
    assert_eq!(removed.thread_ids, vec![moved.thread_id.unwrap()]);
    assert_eq!(removed.paths, vec![moved.raw_path.unwrap()]);
    assert!(super::message(&conn, 1, "m1").unwrap().is_none());
}

#[test]
fn messages_are_known_by_their_ids_on_the_server() {
    let conn = account();
    place_folders(&conn, 1, &[placed("in", "Inbox", Some(roles::INBOX), None)]).unwrap();
    let inbox = folder_id(&conn, "in");
    let id = message(&conn, inbox, None, 1000);
    set_message_id(&conn, id, "m1").unwrap();
    assert_eq!(
        known_ids(&conn, 1, &["m1".into(), "m2".into()]).unwrap(),
        HashSet::from(["m1".to_owned()])
    );
    // One message per id on the server, as many as like without one.
    message(&conn, inbox, None, 1000);
    message(&conn, inbox, None, 1000);
    assert!(
        conn.execute(
            "UPDATE messages SET ews_id = 'm1' WHERE id <> ?1 AND ews_id IS NULL",
            params![id],
        )
        .is_err()
    );
}

#[test]
fn bodies_download_ahead_inbox_first_newest_first() {
    let conn = account();
    place_folders(
        &conn,
        1,
        &[
            placed("in", "Inbox", Some(roles::INBOX), None),
            placed("pr", "Projects", None, None),
            placed("ju", "Junk", Some(roles::SPAM), None),
            placed("lo", "Left out", None, None),
        ],
    )
    .unwrap();
    let [inbox, projects, junk, left_out] =
        ["in", "pr", "ju", "lo"].map(|ews_id| folder_id(&conn, ews_id));
    let old_inbox = message(&conn, inbox, Some("a"), 2000);
    let new_inbox = message(&conn, inbox, Some("b"), 3000);
    let project = message(&conn, projects, Some("c"), 4000);
    message(&conn, junk, Some("d"), 5000);
    message(&conn, left_out, Some("e"), 5000);
    // Here already, only here, too old, too large, or failed a minute ago.
    let cached = message(&conn, inbox, Some("f"), 6000);
    conn.execute(
        "UPDATE messages SET body_state = 'cached' WHERE id = ?1",
        params![cached],
    )
    .unwrap();
    message(&conn, inbox, None, 6000);
    message(&conn, inbox, Some("g"), 100);
    let large = message(&conn, inbox, Some("h"), 6000);
    conn.execute(
        "UPDATE messages SET size = 30000000 WHERE id = ?1",
        params![large],
    )
    .unwrap();
    let failed = message(&conn, projects, Some("i"), 6000);
    crate::db::repo::sync_failures::record_content_at(
        &conn,
        failed,
        Some(now_ms() + 60_000),
        "the server couldn't write it out",
        now_ms(),
    )
    .unwrap();

    let queue =
        body_download_queue(&conn, 1, Some(1000), 25_000_000, 10, &[left_out], true).unwrap();
    assert_eq!(
        queue
            .iter()
            .map(|queued| queued.message_id)
            .collect::<Vec<_>>(),
        vec![new_inbox, old_inbox, project]
    );
    assert_eq!(queue[0].size, 1000);
    let first =
        body_download_queue(&conn, 1, Some(1000), 25_000_000, 1, &[left_out], true).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].message_id, new_inbox);
}
