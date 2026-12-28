use super::*;
use tokio::sync::oneshot;

async fn test_core() -> (tempfile::TempDir, Paths, Core) {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(temp.path());
    let credentials = Arc::new(credentials::DevelopmentFileCredentialStore::new(
        paths.data_dir.join("test-credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(paths.clone(), credentials)
        .await
        .unwrap();
    core.db
        .write(|conn| {
            for (id, email) in [(1, "one@mail.example"), (2, "two@mail.example")] {
                conn.execute(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                                           incoming_host, incoming_port, smtp_host, smtp_port,
                                           created_at, mail_protocol, settings_json)
                     VALUES (?1, ?2, 'microsoft', 'oauth2', ?2,
                             'imap.mail.example', 993, 'smtp.mail.example', 587, 1, 'graph',
                             '{\"push\":false,\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                    rusqlite::params![id, email],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    (temp, paths, core)
}

async fn switches(db: &Db, account_id: i64) -> (bool, bool) {
    db.read(move |conn| {
        let settings = repo::accounts::get_config(conn, account_id)?
            .unwrap()
            .settings;
        Ok((settings.graph_idle, settings.push))
    })
    .await
    .unwrap()
}

async fn mock_grant(core: &Core, account_id: i64) {
    let refresh = format!("synthetic-idle-test-grant-{account_id}");
    graph::test_server::grant(&refresh, sync::graph_idle::IMAP_SCOPE, Some("test-imap"));
    core.tokens
        .store_initial(
            account_id,
            "test-graph".into(),
            Some(3600),
            Some(refresh),
            "test-client".into(),
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn allowed_imap_permission_persists_when_the_store_reopens() {
    let (_temp, paths, core) = test_core().await;
    mock_grant(&core, 1).await;
    core.set_push_with_consent(1, true, |_| panic!("permission already granted"))
        .await
        .unwrap();

    drop(core);
    let reloaded = Db::open(&paths.db_file()).unwrap();
    assert_eq!(switches(&reloaded, 1).await, (true, true));
    assert_eq!(switches(&reloaded, 2).await, (false, false));
}

#[tokio::test]
async fn a_failed_permission_exchange_does_not_change_settings_or_reveal_details() {
    let (_temp, _paths, core) = test_core().await;
    let intent = core.begin_push_intent(1);
    let error = core
        .set_push_after_consent(1, true, intent, |_, _| async {
            let rejected = CoreError::Auth("private failure details".into());
            Err(graph_idle_consent_error(
                "permission exchange",
                rejected.code(),
            ))
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Outlook inbox alerts: permission exchange (auth)"
    );
    assert_eq!(switches(&core.db, 1).await, (false, false));
}

#[tokio::test]
async fn an_ignored_write_fails_at_save_before_readback() {
    let (_temp, _paths, core) = test_core().await;
    mock_grant(&core, 1).await;
    core.db
        .write(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER ignore_idling BEFORE UPDATE OF settings_json ON accounts
                 WHEN OLD.id = 1 BEGIN SELECT RAISE(IGNORE); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let error = core
        .set_push_with_consent(1, true, |_| panic!("permission already granted"))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Outlook inbox alerts: save (not_found)");
    assert_eq!(switches(&core.db, 1).await, (false, false));
}

#[tokio::test]
async fn a_write_that_does_not_stick_has_a_distinct_readback_error() {
    let (_temp, _paths, core) = test_core().await;
    mock_grant(&core, 1).await;
    core.db
        .write(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER revert_idling AFTER UPDATE OF settings_json ON accounts
                 WHEN OLD.id = 1 AND json_extract(NEW.settings_json, '$.graphIdle') = 1
                 BEGIN UPDATE accounts SET settings_json = OLD.settings_json WHERE id = OLD.id; END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let error = core
        .set_push_with_consent(1, true, |_| panic!("permission already granted"))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Outlook inbox alerts: readback (other)");
    assert_eq!(switches(&core.db, 1).await, (false, false));
}

#[tokio::test]
async fn disabling_while_consent_is_pending_takes_precedence_for_that_account() {
    let (_temp, _paths, core) = test_core().await;
    let intent = core.begin_push_intent(1);
    let worker = core.clone();
    let (opened, wait_opened) = oneshot::channel();
    let (approved, wait_approved) = oneshot::channel();
    let pending = tokio::spawn(async move {
        worker
            .set_push_after_consent(1, true, intent, |_, _| async {
                opened.send(()).unwrap();
                wait_approved.await.unwrap();
                Ok(())
            })
            .await
    });
    wait_opened.await.unwrap();

    mock_grant(&core, 2).await;
    core.set_push_with_consent(2, true, |_| panic!("permission already granted"))
        .await
        .unwrap();
    core.set_push_with_consent(1, false, |_| panic!("disabling needs no consent"))
        .await
        .unwrap();
    approved.send(()).unwrap();
    pending.await.unwrap().unwrap();
    assert_eq!(switches(&core.db, 1).await, (false, false));
    assert_eq!(switches(&core.db, 2).await, (true, true));
}

#[tokio::test]
async fn late_poll_of_first_click_does_not_override_the_second() {
    let (_temp, _paths, core) = test_core().await;
    mock_grant(&core, 1).await;
    let first = core.set_push_with_consent(1, true, |_| panic!("outdated click"));
    let second = core.set_push_with_consent(1, false, |_| panic!("disabling needs no consent"));
    second.await.unwrap();
    first.await.unwrap();
    assert_eq!(switches(&core.db, 1).await, (false, false));
}

#[tokio::test]
async fn consent_is_rejected_if_the_account_number_now_belongs_to_another_row() {
    let (_temp, _paths, core) = test_core().await;
    let intent = core.begin_push_intent(1);
    let error = core
        .set_push_after_consent(1, true, intent, |_, _| async {
            core.db
                .write(|conn| {
                    conn.execute("UPDATE accounts SET created_at = 2 WHERE id = 1", [])?;
                    Ok(())
                })
                .await?;
            Ok(())
        })
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "Outlook inbox alerts: save (not_found)");
    assert_eq!(switches(&core.db, 1).await, (false, false));
}

#[tokio::test]
async fn removing_an_account_invalidates_its_pending_consent() {
    let (_temp, _paths, core) = test_core().await;
    let intent = core.begin_push_intent(1);
    let worker = core.clone();
    let (opened, wait_opened) = oneshot::channel();
    let (approved, wait_approved) = oneshot::channel();
    let pending = tokio::spawn(async move {
        worker
            .set_push_after_consent(1, true, intent, |_, _| async {
                opened.send(()).unwrap();
                wait_approved.await.unwrap();
                Ok(())
            })
            .await
    });
    wait_opened.await.unwrap();
    core.remove_account(1).await.unwrap();
    approved.send(()).unwrap();
    pending.await.unwrap().unwrap();
    assert!(
        core.db
            .read(|conn| repo::accounts::get_config(conn, 1))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(switches(&core.db, 2).await, (false, false));
}

#[tokio::test]
async fn a_new_tenant_stops_the_running_imap_listener() {
    let (_temp, _paths, core) = test_core().await;
    let (account, settings) = core
        .db
        .write(|conn| {
            let account = repo::accounts::get(conn, 1)?.unwrap();
            let mut cfg = repo::accounts::get_config(conn, 1)?.unwrap();
            cfg.settings.microsoft_tenant = Some("first".into());
            cfg.settings.graph_idle = true;
            cfg.settings.push = true;
            repo::accounts::set_settings(conn, 1, &cfg.settings)?;
            Ok((account, cfg.settings))
        })
        .await
        .unwrap();
    let (worker, settings) = AccountHandle::for_test_settings(1, settings);
    core.handles.write().await.insert(1, worker);
    core.store_sign_in(
        &account,
        oauth::flow::OAuthOutcome {
            email: account.email.clone(),
            display_name: None,
            avatar_url: None,
            microsoft_tenant: Some("second".into()),
            access_token: "test-only".into(),
            expires_in: Some(3600),
            refresh_token: Some("synthetic-tenant-refresh".into()),
            client_id: "test-client".into(),
            client_secret: None,
            granted: None,
        },
    )
    .await
    .unwrap();
    assert!(settings.has_changed().unwrap());
    assert!(!settings.borrow().graph_idle);
    assert_eq!(switches(&core.db, 1).await, (false, true));
}
