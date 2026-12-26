use super::*;

/// A folder added to Favorites stays there in the order chosen, follows a
/// rename, and leaves when it is deleted or taken off (#1486).
#[tokio::test]
async fn favorite_folders_keep_their_order_and_follow_the_folder() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let (notes, ideas) = core
        .db
        .write(|conn| {
            db::testutil::seed_account(conn);
            let folder = |path: &str, role: Option<&str>| {
                repo::folders::upsert(conn, 1, path, Some("/"), role)
            };
            Ok((folder("Notes", None)?, folder("Notes/Ideas", None)?))
        })
        .await
        .unwrap();
    let inbox = 1;

    core.set_folder_favorite(inbox, true).await.unwrap();
    core.set_folder_favorite(notes, true).await.unwrap();
    core.set_folder_favorite(ideas, true).await.unwrap();
    // Adding one already there leaves the order.
    core.set_folder_favorite(notes, true).await.unwrap();
    let paths = || async {
        core.favorite_folders()
            .await
            .unwrap()
            .into_iter()
            .map(|favorite| favorite.path)
            .collect::<Vec<_>>()
    };
    assert_eq!(paths().await, ["INBOX", "Notes", "Notes/Ideas"]);

    core.move_favorite_folder(ideas, 0).await.unwrap();
    assert_eq!(paths().await, ["Notes/Ideas", "INBOX", "Notes"]);

    core.db
        .write(|conn| repo::folders::rename_tree(conn, 1, "Notes", "Jottings", "/"))
        .await
        .unwrap();
    assert_eq!(paths().await, ["Jottings/Ideas", "INBOX", "Jottings"]);

    core.db
        .write(|conn| repo::folders::delete_tree(conn, 1, "Jottings", "/"))
        .await
        .unwrap();
    assert_eq!(paths().await, ["INBOX"]);

    core.set_folder_favorite(inbox, false).await.unwrap();
    assert!(paths().await.is_empty());
    assert!(core.set_folder_favorite(9_999, true).await.is_err());
}

/// Mail kept on this device can be favorited, and the favorite follows a
/// rename (#1486).
#[tokio::test]
async fn local_folders_can_be_favorited_and_follow_renames() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let notes = core.create_device_folder("Notes".into()).await.unwrap();
    core.set_folder_favorite(notes, true).await.unwrap();
    let favorites = core.favorite_folders().await.unwrap();
    assert_eq!(favorites.len(), 1);
    assert_eq!(favorites[0].account, models::LOCAL_MAIL_FAVORITE_KEY);
    assert_eq!(favorites[0].path, "Notes");

    core.rename_folder(notes, "Jottings".into()).await.unwrap();
    assert_eq!(core.favorite_folders().await.unwrap()[0].path, "Jottings");
}

/// A JMAP or Exchange folder renamed on the server keeps its favorite
/// (#1486).
#[tokio::test]
async fn remote_renames_keep_the_favorite() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    let notes = core
        .db
        .write(|conn| {
            db::testutil::seed_account(conn);
            repo::folders::upsert_jmap(conn, 1, "notes", "Notes", None)
        })
        .await
        .unwrap();
    core.set_folder_favorite(notes, true).await.unwrap();
    core.db
        .write(|conn| repo::folders::upsert_jmap(conn, 1, "notes", "Jottings", None).map(|_| ()))
        .await
        .unwrap();
    assert_eq!(core.favorite_folders().await.unwrap()[0].path, "Jottings");

    let exchange = core
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, mail_protocol, username, ews_url,
                   incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json)
                 VALUES (2, 'ex@test.dev', 'generic', 'password', 'exchange', 'ex',
                         'https://mail.example.test/EWS/Exchange.asmx', '', 0, '', 0, 0,
                         '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                [],
            )?;
            let id = repo::folders::upsert(conn, 2, "Projects", Some(" / "), None)?;
            conn.execute(
                "UPDATE folders SET ews_id = 'pr' WHERE id = ?1",
                rusqlite::params![id],
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    core.set_folder_favorite(exchange, true).await.unwrap();
    core.db
        .write(|conn| {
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
    let paths = core
        .favorite_folders()
        .await
        .unwrap()
        .into_iter()
        .map(|favorite| favorite.path)
        .collect::<Vec<_>>();
    assert_eq!(paths, ["Jottings", "Work"]);
}

/// Favorites of accounts that left this device do not fill the 100 (#1486).
#[tokio::test]
async fn favorites_of_gone_accounts_do_not_fill_the_limit() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
        .await
        .unwrap();
    core.db
        .write(|conn| {
            db::testutil::seed_account(conn);
            Ok(())
        })
        .await
        .unwrap();
    core.update_settings(|settings| {
        settings.favorite_folders = (0..100)
            .map(|index| models::FavoriteFolder {
                account: "gone@example.com".into(),
                path: format!("Folder {index}"),
            })
            .collect();
    })
    .await
    .unwrap();
    core.set_folder_favorite(1, true).await.unwrap();
    let favorites = core.favorite_folders().await.unwrap();
    assert_eq!(favorites.len(), 1);
    assert_eq!(favorites[0].path, "INBOX");
}
