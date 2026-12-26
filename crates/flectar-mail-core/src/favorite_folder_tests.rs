use super::*;

async fn core(temp: &tempfile::TempDir) -> Core {
    Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap()
}

/// Account 1 with an Inbox (folder 1) and folders at `paths`.
async fn folders<const N: usize>(core: &Core, paths: [&'static str; N]) -> [i64; N] {
    core.db
        .write(move |conn| {
            db::testutil::seed_account(conn);
            Ok(paths.map(|path| repo::folders::upsert(conn, 1, path, Some("/"), None).unwrap()))
        })
        .await
        .unwrap()
}

/// What account 1's settings have for its favorites.
async fn kept(core: &Core) -> std::collections::BTreeMap<String, i64> {
    core.db
        .read(|conn| Ok(repo::accounts::get_config(conn, 1)?.unwrap()))
        .await
        .unwrap()
        .settings
        .favorite_folders
}

/// Account 2, at an Exchange server, with the folder "Projects".
async fn exchange_folder(core: &Core) -> i64 {
    core.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, mail_protocol, username,
                   ews_url, incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                   settings_json)
                 VALUES (2, 'ex@test.dev', 'generic', 'password', 'exchange', 'ex',
                         'https://mail.example.test/EWS/Exchange.asmx', '', 0, '', 0, 0,
                         '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                [],
            )?;
            let id = repo::folders::upsert(conn, 2, "Projects", Some(" / "), None)?;
            conn.execute("UPDATE folders SET ews_id = 'pr' WHERE id = ?1", [id])?;
            Ok(id)
        })
        .await
        .unwrap()
}

/// A folder added to Favorites stays there in the order chosen, follows a
/// rename, and leaves when it is deleted or taken off (#1486).
#[tokio::test]
async fn favorite_folders_keep_their_order_and_follow_the_folder() {
    let temp = tempfile::tempdir().unwrap();
    let core = core(&temp).await;
    let [notes, ideas] = folders(&core, ["Notes", "Notes/Ideas"]).await;
    let inbox = 1;
    for folder in [inbox, notes, ideas, notes] {
        core.set_folder_favorite(folder, true).await.unwrap();
    }
    // Adding one already there leaves the order.
    let shown = || async { core.favorite_folders().await.unwrap() };
    assert_eq!(shown().await, [inbox, notes, ideas]);

    core.place_favorite_folder(ideas, Some(inbox))
        .await
        .unwrap();
    assert_eq!(shown().await, [ideas, inbox, notes]);
    core.place_favorite_folder(ideas, None).await.unwrap();
    assert_eq!(shown().await, [inbox, notes, ideas]);

    core.db
        .write(|conn| repo::folders::rename_tree(conn, 1, "Notes", "Jottings", "/"))
        .await
        .unwrap();
    assert_eq!(shown().await, [inbox, notes, ideas]);

    core.db
        .write(|conn| repo::folders::delete_tree(conn, 1, "Jottings", "/"))
        .await
        .unwrap();
    assert_eq!(shown().await, [inbox]);
    assert_eq!(kept(&core).await.len(), 1);

    core.set_folder_favorite(inbox, false).await.unwrap();
    assert!(shown().await.is_empty());
    assert!(core.set_folder_favorite(9_999, true).await.is_err());
}

/// Moving a favorite changes its own place alone, so two devices can each
/// move one. Without room between two others, all get new places.
#[tokio::test]
async fn moving_a_favorite_leaves_the_places_of_the_others() {
    let temp = tempfile::tempdir().unwrap();
    let core = core(&temp).await;
    let [a, b, c] = folders(&core, ["A", "B", "C"]).await;
    for folder in [a, b, c] {
        core.set_folder_favorite(folder, true).await.unwrap();
    }
    let before = kept(&core).await;
    core.place_favorite_folder(c, Some(b)).await.unwrap();
    let after = kept(&core).await;
    assert_eq!((after["A"], after["B"]), (before["A"], before["B"]));
    assert_eq!(core.favorite_folders().await.unwrap(), [a, c, b]);

    core.db
        .write(|conn| {
            let mut config = repo::accounts::get_config(conn, 1)?.unwrap();
            config.settings.favorite_folders = [("A", 7), ("B", 7), ("C", 7)]
                .map(|(path, place)| (path.to_owned(), place))
                .into();
            repo::accounts::set_settings(conn, 1, &config.settings)
        })
        .await
        .unwrap();
    core.place_favorite_folder(c, Some(b)).await.unwrap();
    assert_eq!(core.favorite_folders().await.unwrap(), [a, c, b]);
}

/// A folder the server left out of its list, and one whose account this
/// device hasn't read yet, keep their place until they are here (#1486).
#[tokio::test]
async fn a_favorite_waits_for_a_folder_that_is_not_here() {
    let temp = tempfile::tempdir().unwrap();
    let core = core(&temp).await;
    let [notes, work] = folders(&core, ["Notes", "Work"]).await;
    let exchange = exchange_folder(&core).await;
    for folder in [notes, exchange, work] {
        core.set_folder_favorite(folder, true).await.unwrap();
    }
    core.db
        .write(|conn| {
            conn.execute("DELETE FROM folders WHERE path = 'Notes'", [])?;
            repo::ews::place_folders(conn, 2, &[]).map(|_| ())
        })
        .await
        .unwrap();
    assert_eq!(core.favorite_folders().await.unwrap(), [work]);
    // Another change meanwhile keeps them.
    core.set_folder_favorite(1, true).await.unwrap();

    let [notes, exchange] = core
        .db
        .write(|conn| {
            Ok([
                repo::folders::upsert(conn, 1, "Notes", Some("/"), None)?,
                repo::folders::upsert(conn, 2, "Projects", Some(" / "), None)?,
            ])
        })
        .await
        .unwrap();
    assert_eq!(
        core.favorite_folders().await.unwrap(),
        [notes, exchange, work, 1]
    );
}

/// The Inbox stays a favorite where a protocol spells its name another way.
#[tokio::test]
async fn an_inbox_is_a_favorite_under_any_name() {
    let temp = tempfile::tempdir().unwrap();
    let core = core(&temp).await;
    let [] = folders(&core, []).await;
    core.set_folder_favorite(1, true).await.unwrap();
    core.db
        .write(|conn| {
            conn.execute("UPDATE folders SET path = 'Posteingang' WHERE id = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(core.favorite_folders().await.unwrap(), [1]);
    core.set_folder_favorite(1, false).await.unwrap();
    assert!(core.favorite_folders().await.unwrap().is_empty());
}

/// Mail kept on this device can be favorited, and the favorite follows a
/// rename (#1486).
#[tokio::test]
async fn local_folders_can_be_favorited_and_follow_renames() {
    let temp = tempfile::tempdir().unwrap();
    let core = core(&temp).await;
    let notes = core.create_device_folder("Notes".into()).await.unwrap();
    core.set_folder_favorite(notes, true).await.unwrap();
    core.rename_folder(notes, "Jottings".into()).await.unwrap();
    assert_eq!(core.favorite_folders().await.unwrap(), [notes]);
    let settings = core.get_settings().await.unwrap();
    assert!(settings.device_favorite_folders.contains_key("Jottings"));
    core.delete_folder(notes).await.unwrap();
    let settings = core.get_settings().await.unwrap();
    assert!(settings.device_favorite_folders.is_empty());
}

/// A JMAP or Exchange folder renamed on the server keeps its favorite
/// (#1486).
#[tokio::test]
async fn remote_renames_keep_the_favorite() {
    let temp = tempfile::tempdir().unwrap();
    let core = core(&temp).await;
    let [] = folders(&core, []).await;
    let notes = core
        .db
        .write(|conn| repo::folders::upsert_jmap(conn, 1, "notes", "Notes", None))
        .await
        .unwrap();
    let exchange = exchange_folder(&core).await;
    core.set_folder_favorite(notes, true).await.unwrap();
    core.set_folder_favorite(exchange, true).await.unwrap();
    core.db
        .write(|conn| {
            repo::folders::upsert_jmap(conn, 1, "notes", "Jottings", None)?;
            repo::ews::place_folders(
                conn,
                2,
                &[repo::ews::PlacedFolder {
                    ews_id: "pr".into(),
                    path: "Work".into(),
                    role: None,
                    parent_id: None,
                }],
            )
            .map(|_| ())
        })
        .await
        .unwrap();
    assert_eq!(core.favorite_folders().await.unwrap(), [notes, exchange]);
    assert!(kept(&core).await.contains_key("Jottings"));
}
