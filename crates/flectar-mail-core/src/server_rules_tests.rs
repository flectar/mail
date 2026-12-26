use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::models::{MailRule, RuleCondition, RuleField, RuleOp};
use crate::sieve::script;
use crate::sieve::test_server::{Keeper, server_at};

/// A core with a generic IMAP account, id 1, with Lists and Trash folders.
async fn core(directory: &tempfile::TempDir) -> Core {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    core.db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role) VALUES
                   (2, 1, 'Lists', NULL), (3, 1, 'Trash', 'trash'),
                   (4, 1, 'Envoy&AOk-', NULL)",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core
}

fn rule(
    account_id: Option<i64>,
    name: &str,
    condition: RuleCondition,
    actions: Vec<RuleAction>,
) -> MailRule {
    MailRule {
        id: 0,
        account_id,
        name: name.into(),
        enabled: true,
        match_all: true,
        conditions: vec![condition],
        actions,
        stop: false,
    }
}

fn condition(field: RuleField, op: RuleOp, value: &str) -> RuleCondition {
    RuleCondition {
        field,
        header: String::new(),
        op,
        value: value.into(),
        negate: false,
    }
}

/// Stores `rules` without telling the server, and gives their ids.
async fn store(core: &Core, rules: Vec<MailRule>) -> Vec<i64> {
    core.db
        .write(move |conn| {
            rules
                .iter()
                .map(|rule| Ok(repo::rules::save(conn, rule, 1)?.id))
                .collect()
        })
        .await
        .unwrap()
}

async fn mirror_to(
    core: &Core,
    keeper: &Keeper,
    answer: Option<&ServerRulesAnswer>,
) -> ServerRules {
    let mut session = sieve::open(&server_at(keeper.port), "me", "secret", &sieve::USEFUL)
        .await
        .unwrap()
        .unwrap();
    let checked = mirror(&core.sync_ctx(), 1, &mut session, answer)
        .await
        .unwrap();
    let _ = session.logout().await;
    checked
}

#[tokio::test]
async fn the_rules_the_server_runs_as_the_app_does_go_there() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let ids = store(
        &core,
        vec![
            rule(
                Some(1),
                "Lists",
                condition(RuleField::MailingList, RuleOp::Exists, ""),
                vec![RuleAction::Move { folder: 2 }],
            ),
            // For every account, into each one's Trash.
            rule(
                None,
                "Spam",
                condition(RuleField::Subject, RuleOp::Contains, "lottery"),
                vec![RuleAction::Trash],
            ),
            rule(
                Some(1),
                "Pattern",
                condition(RuleField::Subject, RuleOp::Matches, "^re:"),
                vec![RuleAction::Star],
            ),
            rule(
                Some(1),
                "Later",
                condition(RuleField::Subject, RuleOp::Contains, "x"),
                vec![RuleAction::MarkRead],
            ),
        ],
    )
    .await;
    let keeper = Keeper::start("fileinto imap4flags include vacation").await;
    let checked = mirror_to(&core, &keeper, None).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(checked.on_server, ids[..2]);
    assert_eq!(
        checked.here,
        [
            RuleHere {
                rule_id: ids[2],
                why: RuleHereWhy::Pattern
            },
            RuleHere {
                rule_id: ids[3],
                why: RuleHereWhy::After
            },
        ]
    );
    assert_eq!(keeper.active().as_deref(), Some(script::NAME));
    let text = keeper.script(script::NAME).unwrap();
    assert!(text.contains("# Rule: Lists\r\nif exists \"List-Id\" {\r\n  fileinto \"Lists\";"));
    assert!(text.contains(
        "# Rule: Spam\r\nif header :contains \"subject\" \"lottery\" {\r\n  fileinto \"Trash\";"
    ));
    assert!(!text.contains("Pattern"));
    // Kept, with the digest of what this device wrote.
    assert_eq!(core.server_rules().await.unwrap(), vec![checked.clone()]);
    let written = core
        .db
        .read(|conn| repo::server_rules::written(conn, 1))
        .await
        .unwrap();
    assert_eq!(written, script::read(&text).rules.map(|rules| rules.digest));

    // Nothing changed, nothing to write.
    let changes = keeper.changes().len();
    mirror_to(&core, &keeper, None).await;
    assert_eq!(keeper.changes().len(), changes);

    // A folder renamed, and the rule goes again.
    core.db
        .write(|conn| {
            conn.execute("UPDATE mail_rules SET actions_json = '[{\"kind\":\"move\",\"folder\":4}]' WHERE name = 'Lists'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    mirror_to(&core, &keeper, None).await;
    assert!(
        keeper
            .script(script::NAME)
            .unwrap()
            .contains("fileinto \"Envoyé\";")
    );
}

#[tokio::test]
async fn rules_another_device_put_on_the_server_stay_until_the_user_replaces_them() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let keeper = Keeper::start("fileinto imap4flags include vacation").await;
    // Another device's rules.
    let theirs = crate::sieve::rules::Section {
        text: "# Rules\r\n# Rule: Theirs\r\nif true {\r\n  stop;\r\n}\r\n# End of rules\r\n".into(),
        needs: vec![],
        digest: "other".into(),
    };
    keeper.put(
        script::NAME,
        &script::generate(&Default::default(), &[], Some(&theirs), None),
        true,
    );
    store(
        &core,
        vec![rule(
            Some(1),
            "Mine",
            condition(RuleField::Subject, RuleOp::Contains, "x"),
            vec![RuleAction::Star],
        )],
    )
    .await;
    let checked = mirror_to(&core, &keeper, None).await;
    assert_eq!(checked.state, ServerRulesState::Others);
    assert!(checked.on_server.is_empty());
    assert!(keeper.changes().is_empty());

    let checked = mirror_to(&core, &keeper, Some(&ServerRulesAnswer::ReplaceOthers)).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert!(
        keeper
            .script(script::NAME)
            .unwrap()
            .contains("# Rule: Mine\r\n")
    );
    // Now this device's own, so its later changes go without asking.
    store(
        &core,
        vec![rule(
            Some(1),
            "More",
            condition(RuleField::Subject, RuleOp::Contains, "y"),
            vec![RuleAction::MarkRead],
        )],
    )
    .await;
    let checked = mirror_to(&core, &keeper, None).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(checked.on_server.len(), 2);
}

#[tokio::test]
async fn rules_wait_to_run_before_the_users_own_script() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let keeper = Keeper::start("fileinto imap4flags include vacation").await;
    keeper.put("roundcube", "require \"fileinto\";\r\n", true);
    store(
        &core,
        vec![rule(
            Some(1),
            "Mine",
            condition(RuleField::Subject, RuleOp::Contains, "x"),
            vec![RuleAction::Star],
        )],
    )
    .await;
    let checked = mirror_to(&core, &keeper, None).await;
    assert_eq!(
        checked.state,
        ServerRulesState::RunBefore("roundcube".into())
    );
    assert_eq!(keeper.active().as_deref(), Some("roundcube"));
    let answer = ServerRulesAnswer::RunBefore("roundcube".into());
    let checked = mirror_to(&core, &keeper, Some(&answer)).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(keeper.active().as_deref(), Some(script::NAME));
}

/// A Gmail or Microsoft server that refuses the app's token.
struct Refusing;

impl Remote for Refusing {
    async fn held(&mut self, _ids: &[String], _pending: Option<&Value>) -> Result<Held> {
        Err(CoreError::NeedsReauth)
    }

    async fn remove(&mut self, _id: &str) -> Result<()> {
        unreachable!("nothing is held")
    }

    async fn add(&mut self, _item: &Value, _index: usize) -> Result<(String, bool)> {
        unreachable!("nothing is written")
    }
}

#[tokio::test]
async fn a_refused_server_asks_the_user_to_allow_the_rules_again() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let ctx = core.sync_ctx();
    let allowed = Mirror {
        allowed: true,
        ids: vec!["kept".into()],
        ..Mirror::default()
    };
    save_mirror(&ctx, 1, &allowed).await.unwrap();
    let wanted = || Wanted {
        items: vec![serde_json::json!({ "criteria": {} })],
        digest: Some("d".into()),
        on_server: vec![7],
        here: vec![],
    };
    let go = GoAhead::default();
    let checked = put_wanted(&ctx, 1, Some(&mut Refusing), &allowed, wanted(), go)
        .await
        .unwrap();
    assert_eq!(checked.state, ServerRulesState::Allow);
    assert!(checked.on_server.is_empty());
    // The app keeps asking for the permission when the user signs in again.
    let mirror = core
        .db
        .read(|conn| repo::server_rules::mirror(conn, 1))
        .await
        .unwrap();
    assert_eq!(mirror, allowed);

    // What the app made there before keeps asking, though no rule needs it.
    let none = Wanted {
        here: vec![RuleHere {
            rule_id: 7,
            why: RuleHereWhy::Text,
        }],
        ..Wanted::default()
    };
    let checked = put_wanted(&ctx, 1, None::<&mut Refusing>, &mirror, none, go)
        .await
        .unwrap();
    assert_eq!(checked.state, ServerRulesState::Allow);
    let nothing = Mirror::default();
    let checked = put_wanted(&ctx, 1, None::<&mut Refusing>, &nothing, wanted(), go)
        .await
        .unwrap();
    assert_eq!(checked.state, ServerRulesState::Allow);
    let checked = put_wanted(
        &ctx,
        1,
        None::<&mut Refusing>,
        &nothing,
        Wanted::default(),
        go,
    )
    .await
    .unwrap();
    assert_eq!(checked.state, ServerRulesState::Runs);
}

/// A server that keeps what the app puts there, in memory, and tells what
/// the user's own do.
#[derive(Default)]
struct Kept {
    items: Vec<(String, Value)>,
    made: usize,
    theirs_file_away: bool,
    misordered: bool,
    /// Fail the next add, after making the item.
    lose_next: bool,
}

impl Remote for Kept {
    async fn held(&mut self, ids: &[String], _pending: Option<&Value>) -> Result<Held> {
        let held = self
            .items
            .iter()
            .filter(|(id, _)| ids.contains(id))
            .collect::<Vec<_>>();
        Ok(Held {
            ids: held.iter().map(|(id, _)| id.clone()).collect(),
            kept: digest(&Value::Array(
                held.iter().map(|(_, item)| item.clone()).collect(),
            )),
            theirs_file_away: self.theirs_file_away,
            misordered: self.misordered,
        })
    }

    async fn remove(&mut self, id: &str) -> Result<()> {
        self.items.retain(|(kept, _)| kept != id);
        Ok(())
    }

    async fn add(&mut self, item: &Value, _index: usize) -> Result<(String, bool)> {
        self.made += 1;
        let id = format!("K{}", self.made);
        self.items.push((id.clone(), item.clone()));
        if std::mem::take(&mut self.lose_next) {
            return Err(CoreError::Network("lost".into()));
        }
        Ok((id, true))
    }
}

#[tokio::test]
async fn a_write_cut_short_is_finished_next_time() {
    let directory = tempfile::tempdir().unwrap();
    let core = core(&directory).await;
    let ctx = core.sync_ctx();
    let mirror = || async {
        core.db
            .read(|conn| repo::server_rules::mirror(conn, 1))
            .await
            .unwrap()
    };
    let wanted = || Wanted {
        items: vec![serde_json::json!({ "a": 1 }), serde_json::json!({ "b": 2 })],
        digest: Some("two".into()),
        on_server: vec![7],
        here: vec![],
    };
    let mut server = Kept::default();
    let allowed = Mirror {
        allowed: true,
        ..Mirror::default()
    };
    let go = GoAhead::default();
    assert_eq!(
        put(&ctx, 1, &mut server, &allowed, &wanted(), go)
            .await
            .unwrap(),
        Put::Runs
    );
    assert_eq!(server.items.len(), 2);
    // The same rules again, as replacing changes made elsewhere writes them,
    // and the write stops halfway.
    server.lose_next = true;
    let written = Mirror {
        writing: true,
        ..mirror().await
    };
    assert!(
        put(&ctx, 1, &mut server, &written, &wanted(), go)
            .await
            .is_err()
    );
    let cut_short = mirror().await;
    assert!(cut_short.writing);
    // The same rules once more: the write is finished, not taken for done.
    assert_eq!(
        put(&ctx, 1, &mut server, &cut_short, &wanted(), go)
            .await
            .unwrap(),
        Put::Runs
    );
    let done = mirror().await;
    assert!(!done.writing);
    assert_eq!(done.ids.len(), 2);
    assert!(
        done.ids
            .iter()
            .all(|id| server.items.iter().any(|(kept, _)| kept == id))
    );
    // The one made without an answer stays on this stand-in, which has no
    // way to find it, as Gmail's filters and Outlook's names do.
    server.items.retain(|(id, _)| done.ids.contains(id));

    // Rules out of their place are written again.
    let before = server.made;
    server.misordered = true;
    put(&ctx, 1, &mut server, &done, &wanted(), go)
        .await
        .unwrap();
    assert_eq!(server.made, before + 2);
    server.misordered = false;

    // Beside the user's own filters that file mail away, the app's step
    // aside until the user says otherwise.
    server.theirs_file_away = true;
    let now = mirror().await;
    assert_eq!(
        put(&ctx, 1, &mut server, &now, &wanted(), go)
            .await
            .unwrap(),
        Put::Alongside
    );
    assert!(server.items.is_empty());
    let now = mirror().await;
    assert_eq!(
        put(&ctx, 1, &mut server, &now, &wanted(), go)
            .await
            .unwrap(),
        Put::Alongside
    );
    let go_ahead = GoAhead {
        alongside: true,
        ..GoAhead::default()
    };
    assert_eq!(
        put(&ctx, 1, &mut server, &now, &wanted(), go_ahead)
            .await
            .unwrap(),
        Put::Runs
    );
    assert_eq!(server.items.len(), 2);
    let now = mirror().await;
    assert!(now.alongside);
    assert_eq!(
        put(&ctx, 1, &mut server, &now, &wanted(), go)
            .await
            .unwrap(),
        Put::Runs
    );
}
