use super::*;
use crate::Core;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::auto_replies::tests::{Request, server};
use crate::config::Paths;
use crate::models::{MailRule, ServerRulesState};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn condition(field: RuleField, op: RuleOp, value: &str) -> RuleCondition {
    RuleCondition {
        field,
        header: String::new(),
        op,
        value: value.into(),
        negate: false,
    }
}

fn from(address: &str) -> RuleCondition {
    condition(RuleField::From, RuleOp::Is, address)
}

fn rule(id: i64, conditions: Vec<RuleCondition>, actions: Vec<Action>) -> Rule {
    Rule {
        id,
        name: format!("Rule {id}"),
        match_all: true,
        conditions,
        actions,
        stop: false,
    }
}

fn here(rule_id: i64, why: RuleHereWhy) -> RuleHere {
    RuleHere { rule_id, why }
}

fn bills() -> Action {
    Action::File(Some(Target::Imap {
        path: vec!["Bills".into()],
        well_known: None,
    }))
}

#[test]
fn whole_addresses_go_to_inbox_rules() {
    let (planned, here_now) = compile(&[
        rule(1, vec![from(" news@example.com ")], vec![bills()]),
        Rule {
            match_all: false,
            ..rule(
                2,
                vec![
                    condition(RuleField::ToOrCc, RuleOp::Is, "team@example.com"),
                    from("boss@example.com"),
                ],
                vec![Action::MarkRead],
            )
        },
    ]);
    assert!(here_now.is_empty());
    assert_eq!(planned.len(), 2);
    let folders = [Some("bills-id".to_owned()), None];
    assert_eq!(
        items(&planned, &folders),
        vec![
            json!({
                "displayName": "Flectar Mail: Rule 1",
                "isEnabled": true,
                "conditions": {
                    "fromAddresses": [{ "emailAddress": { "address": "news@example.com" } }],
                },
                // Filing mail away ends the rules, as in the app.
                "actions": { "moveToFolder": "bills-id", "stopProcessingRules": true },
            }),
            json!({
                "displayName": "Flectar Mail: Rule 2",
                "isEnabled": true,
                "conditions": {
                    "sentToAddresses": [{ "emailAddress": { "address": "team@example.com" } }],
                },
                "actions": { "markAsRead": true },
            }),
            // Each with a name of its own.
            json!({
                "displayName": "Flectar Mail: Rule 2 (2)",
                "isEnabled": true,
                "conditions": {
                    "fromAddresses": [{ "emailAddress": { "address": "boss@example.com" } }],
                },
                "actions": { "markAsRead": true },
            }),
        ]
    );
}

#[test]
fn what_inbox_rules_match_another_way_stays_in_the_app() {
    let star = || vec![Action::Not(RuleHereWhy::Unsupported)];
    for (conditions, match_all, actions, why) in [
        // Part of an address, a name, or one field of two.
        (
            vec![condition(RuleField::From, RuleOp::Contains, "@example.com")],
            true,
            vec![bills()],
            RuleHereWhy::Address,
        ),
        (
            vec![from("Alex")],
            true,
            vec![bills()],
            RuleHereWhy::Address,
        ),
        (
            vec![condition(RuleField::To, RuleOp::Is, "me@example.com")],
            true,
            vec![bills()],
            RuleHereWhy::Address,
        ),
        (
            vec![condition(RuleField::Subject, RuleOp::Contains, "invoice")],
            true,
            vec![bills()],
            RuleHereWhy::Text,
        ),
        (
            vec![condition(RuleField::Attachments, RuleOp::Exists, "")],
            true,
            vec![bills()],
            RuleHereWhy::Attachments,
        ),
        (
            vec![condition(RuleField::Size, RuleOp::Over, "100")],
            true,
            vec![bills()],
            RuleHereWhy::Size,
        ),
        // How Microsoft combines conditions isn't written down.
        (
            vec![from("a@example.com"), from("b@example.com")],
            true,
            vec![bills()],
            RuleHereWhy::Combined,
        ),
        (
            vec![RuleCondition {
                negate: true,
                ..from("a@example.com")
            }],
            true,
            vec![bills()],
            RuleHereWhy::Unsupported,
        ),
        (
            vec![from("a@example.com")],
            true,
            star(),
            RuleHereWhy::Unsupported,
        ),
        (
            vec![from("a@example.com")],
            true,
            vec![Action::Not(RuleHereWhy::Label)],
            RuleHereWhy::Label,
        ),
        (
            vec![from("a@example.com")],
            true,
            vec![Action::File(None)],
            RuleHereWhy::Folder,
        ),
    ] {
        let (planned, here_now) = compile(&[
            Rule {
                match_all,
                ..rule(1, conditions, actions)
            },
            rule(2, vec![from("c@example.com")], vec![Action::MarkRead]),
        ]);
        assert!(planned.is_empty());
        assert_eq!(here_now, vec![here(1, why), here(2, RuleHereWhy::After)]);
    }

    // A rule that only shows mail in a tab changes nothing in the mailbox,
    // so the next can still go there.
    let (planned, here_now) = compile(&[
        rule(
            1,
            vec![condition(RuleField::Subject, RuleOp::Contains, "news")],
            vec![],
        ),
        rule(2, vec![from("c@example.com")], vec![Action::MarkRead]),
    ]);
    assert_eq!(here_now, vec![here(1, RuleHereWhy::Text)]);
    assert_eq!(
        planned.iter().map(|rule| rule.id).collect::<Vec<_>>(),
        vec![2]
    );
}

#[test]
fn rule_names_stay_on_one_line_and_short() {
    assert_eq!(name("Bills\nand more"), "Flectar Mail: Bills and more");
    assert_eq!(
        name(&"x".repeat(500)).chars().count(),
        PREFIX.len() + MOST_NAME_CHARS
    );
}

/// A core with a Microsoft account, id 1, whose IMAP folders are Bills,
/// INBOX/Receipts, Archive, Deleted Items and Junk Email, and Old/Gone,
/// which Graph doesn't know.
async fn outlook_core(directory: &tempfile::TempDir) -> Core {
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
            conn.execute_batch(
                "UPDATE accounts SET provider = 'microsoft', auth_kind = 'oauth2' WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, delimiter, role) VALUES
                   (2, 1, 'Bills', '/', NULL), (3, 1, 'INBOX/Receipts', '/', NULL),
                   (4, 1, 'Archive', '/', 'archive'), (5, 1, 'Deleted Items', '/', 'trash'),
                   (6, 1, 'Junk Email', '/', 'spam'), (7, 1, 'Old/Gone', '/', NULL);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core
}

fn mail_rule(name: &str, conditions: Vec<RuleCondition>, actions: Vec<RuleAction>) -> MailRule {
    MailRule {
        id: 0,
        account_id: Some(1),
        name: name.into(),
        enabled: true,
        match_all: true,
        conditions,
        actions,
        stop: false,
    }
}

async fn store(core: &Core, rules: Vec<MailRule>) -> Vec<i64> {
    core.db
        .write(move |conn| {
            conn.execute("DELETE FROM mail_rules", [])?;
            rules
                .iter()
                .map(|rule| Ok(repo::rules::save(conn, rule, 1)?.id))
                .collect()
        })
        .await
        .unwrap()
}

/// How the Graph stand-in answers.
const ANSWERS: u8 = 0;
/// Refuses the token, as without the permissions.
const REFUSES_TOKEN: u8 = 1;
/// Denies access, as an organization's policy can.
const DENIES: u8 = 2;

/// A Graph stand-in that keeps inbox rules as Graph does, with one of the
/// user's own, which stops the rules, and answers as `mode` says. Its
/// Deleted Items has a name of another language than IMAP's.
async fn graph(mode: Arc<AtomicU8>) -> (String, Arc<Mutex<Vec<Value>>>, Arc<Mutex<Vec<Request>>>) {
    let rules = Arc::new(Mutex::new(vec![json!({
        "id": "theirs",
        "displayName": "Junk filter",
        "sequence": 3,
        "isEnabled": true,
        "conditions": { "subjectContains": ["lottery"] },
        "actions": { "delete": true, "stopProcessingRules": true },
    })]));
    let kept = Arc::clone(&rules);
    let made = AtomicUsize::new(0);
    let (origin, requests) = server(move |(method, target, body)| {
        match mode.load(Ordering::SeqCst) {
            REFUSES_TOKEN => return (401, json!({ "error": { "message": "Unauthorized" } })),
            DENIES => return (403, json!({ "error": { "message": "Access is denied." } })),
            _ => {}
        }
        let mut rules = kept.lock().unwrap();
        let path = "/v1.0/me/mailFolders/inbox/messageRules";
        let folders = |list: Value| (200, json!({ "value": list }));
        match (method.as_str(), target.as_str()) {
            ("GET", target) if target == path => (200, json!({ "value": *rules })),
            ("POST", target) if target == path => {
                let mut rule: Value = serde_json::from_str(body).unwrap();
                rule["id"] = json!(format!("R{}", made.fetch_add(1, Ordering::SeqCst)));
                rule["hasError"] = json!(false);
                rules.push(rule.clone());
                (201, rule)
            }
            ("DELETE", target) => {
                let id = target.strip_prefix(&format!("{path}/")).unwrap();
                rules.retain(|rule| rule["id"] != id);
                (200, json!({}))
            }
            ("GET", "/v1.0/me/mailFolders?$top=100&$select=id,displayName") => folders(json!([
                { "id": "inbox-id", "displayName": "Posteingang" },
                { "id": "bills-id", "displayName": "Bills" },
                { "id": "archive-id", "displayName": "Archive" },
                { "id": "deleted-id", "displayName": "Gelöschte Elemente" },
                { "id": "junk-id", "displayName": "Junk Email" },
                { "id": "old-id", "displayName": "Old" },
                { "id": "work", "displayName": "Work" },
                { "id": "literal", "displayName": "Work / Notes" },
            ])),
            ("GET", "/v1.0/me/mailFolders/work/childFolders?$top=100&$select=id,displayName") => {
                folders(json!([{ "id": "child", "displayName": "Notes" }]))
            }
            ("GET", "/v1.0/me/mailFolders/inbox/childFolders?$top=100&$select=id,displayName") => {
                folders(json!([{ "id": "receipts-id", "displayName": "Receipts" }]))
            }
            ("GET", "/v1.0/me/mailFolders/old-id/childFolders?$top=100&$select=id,displayName") => {
                folders(json!([]))
            }
            ("GET", "/v1.0/me/mailFolders/deleteditems?$select=id") => {
                (200, json!({ "id": "deleted-id" }))
            }
            (method, target) => panic!("unexpected {method} {target}"),
        }
    })
    .await;
    (origin, rules, requests)
}

async fn put_to(
    core: &Core,
    origin: &str,
    allowed: bool,
    replace: bool,
) -> crate::models::ServerRules {
    let go = GoAhead {
        replace,
        ..GoAhead::default()
    };
    try_put_to(core, origin, allowed, go).await.unwrap()
}

async fn try_put_to(
    core: &Core,
    origin: &str,
    allowed: bool,
    go: GoAhead,
) -> Result<crate::models::ServerRules> {
    let mut mirror = core
        .db
        .read(|conn| repo::server_rules::mirror(conn, 1))
        .await
        .unwrap();
    mirror.allowed |= allowed;
    let rules = core.db.read(|conn| resolve(conn, 1)).await.unwrap();
    let graph = mirror
        .allowed
        .then(|| Graph::new(Owner::App, &format!("{origin}/v1.0"), "token".into()).unwrap());
    super::mirror(&core.sync_ctx(), 1, &rules, graph, &mirror, go).await
}

fn ours(rules: &Mutex<Vec<Value>>) -> Vec<Value> {
    let mut ours = rules
        .lock()
        .unwrap()
        .iter()
        .filter(|rule| rule["id"] != "theirs")
        .cloned()
        .collect::<Vec<_>>();
    ours.sort_by_key(|rule| rule["sequence"].as_i64());
    ours
}

#[tokio::test]
async fn graph_rules_distinguish_a_literal_separator_from_a_child_folder() {
    let directory = tempfile::tempdir().unwrap();
    let core = outlook_core(&directory).await;
    let (origin, rules, requests) = graph(Arc::new(AtomicU8::new(ANSWERS))).await;
    core.db
        .write(|conn| {
            conn.execute_batch(
                "UPDATE accounts SET mail_protocol = 'graph' WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, delimiter, ews_id, parent_id) VALUES
                   (8, 1, 'Work', ' / ', 'work', NULL),
                   (9, 1, 'Work / Notes', ' / ', 'literal', NULL),
                   (10, 1, 'Work / Notes [child]', ' / ', 'child', 8);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let file = |folder| {
        mail_rule(
            "Notes",
            vec![from("notes@example.com")],
            vec![RuleAction::Move { folder }],
        )
    };
    for (folder, expected) in [(9, "literal"), (10, "child")] {
        let ids = store(&core, vec![file(folder)]).await;
        let checked = put_to(&core, &origin, true, false).await;
        assert_eq!(checked.on_server, ids);
        assert_eq!(ours(&rules)[0]["actions"]["moveToFolder"], expected);
    }

    // A rename changes the displayed path but leaves the server rule alone.
    let before = ours(&rules);
    core.db
        .write(|conn| {
            conn.execute("UPDATE folders SET path = 'Work / Ideas' WHERE id = 10", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        put_to(&core, &origin, false, false).await.state,
        ServerRulesState::Runs
    );
    assert_eq!(ours(&rules), before);

    // Bills exists on the server, but this local row has no server ID.
    let ids = store(&core, vec![file(2)]).await;
    let checked = put_to(&core, &origin, true, false).await;
    assert_eq!(checked.here, vec![here(ids[0], RuleHereWhy::Folder)]);
    assert!(ours(&rules).is_empty());
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|(_, target, _)| target.contains("/messageRules"))
    );
}

#[tokio::test]
async fn inbox_rules_follow_the_rules_after_the_users_own() {
    let directory = tempfile::tempdir().unwrap();
    let core = outlook_core(&directory).await;
    let mode = Arc::new(AtomicU8::new(ANSWERS));
    let (origin, rules, requests) = graph(Arc::clone(&mode)).await;
    let ids = store(
        &core,
        vec![
            mail_rule(
                "News",
                vec![from("news@example.com")],
                vec![RuleAction::Move { folder: 2 }],
            ),
            mail_rule(
                "Receipts",
                vec![condition(RuleField::ToOrCc, RuleOp::Is, "shop@example.com")],
                vec![RuleAction::Move { folder: 3 }, RuleAction::MarkRead],
            ),
            mail_rule(
                "Spam",
                vec![from("spam@example.com")],
                vec![RuleAction::Junk],
            ),
            mail_rule(
                "Old",
                vec![from("old@example.com")],
                vec![RuleAction::Trash],
            ),
            mail_rule(
                "Invoices",
                vec![condition(RuleField::Subject, RuleOp::Contains, "invoice")],
                vec![RuleAction::Move { folder: 2 }],
            ),
            mail_rule(
                "Later",
                vec![from("later@example.com")],
                vec![RuleAction::Archive],
            ),
        ],
    )
    .await;

    // Until the user lets the app change the mailbox's settings, Microsoft
    // hears nothing.
    let checked = put_to(&core, &origin, false, false).await;
    assert_eq!(checked.state, ServerRulesState::Allow);
    assert!(requests.lock().unwrap().is_empty());

    let checked = put_to(&core, &origin, true, false).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(checked.on_server, ids[..4].to_vec());
    assert_eq!(
        checked.here,
        vec![
            here(ids[4], RuleHereWhy::Text),
            here(ids[5], RuleHereWhy::After)
        ]
    );
    let made = ours(&rules);
    assert_eq!(
        made.iter()
            .map(|rule| (
                rule["displayName"].as_str().unwrap(),
                rule["sequence"].as_i64().unwrap(),
                rule["actions"]["moveToFolder"].as_str().unwrap(),
            ))
            .collect::<Vec<_>>(),
        vec![
            // After the user's own rule, third.
            ("Flectar Mail: News", 4, "bills-id"),
            // The Inbox by the name Graph knows it by in any language.
            ("Flectar Mail: Receipts", 5, "receipts-id"),
            ("Flectar Mail: Spam", 6, "junk-id"),
            // Deleted Items, though named in another language there.
            ("Flectar Mail: Old", 7, "deleted-id"),
        ]
    );
    assert_eq!(made[1]["actions"]["markAsRead"], json!(true));
    assert!(
        made.iter()
            .all(|rule| rule["actions"]["stopProcessingRules"] == json!(true))
    );
    let mirror = || async {
        core.db
            .read(|conn| repo::server_rules::mirror(conn, 1))
            .await
            .unwrap()
    };
    let kept = mirror().await;
    assert_eq!(kept.ids, vec!["R0", "R1", "R2", "R3"]);
    assert!(kept.allowed && !kept.writing);

    // Again, only reading.
    let before = requests.lock().unwrap().len();
    assert_eq!(
        put_to(&core, &origin, false, false).await.state,
        ServerRulesState::Runs
    );
    assert!(
        requests.lock().unwrap()[before..]
            .iter()
            .all(|(method, ..)| method == "GET")
    );

    // A rule of the user's that comes to run after the app's moves those
    // back to the end.
    rules.lock().unwrap()[0]["sequence"] = json!(10);
    assert_eq!(
        put_to(&core, &origin, false, false).await.state,
        ServerRulesState::Runs
    );
    let sequences = ours(&rules)
        .iter()
        .map(|rule| rule["sequence"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(sequences, vec![11, 12, 13, 14]);

    // Turned off in Outlook, the app's rules wait for the user.
    let first = ours(&rules)[0]["id"].clone();
    rules
        .lock()
        .unwrap()
        .iter_mut()
        .filter(|rule| rule["id"] == first)
        .for_each(|rule| rule["isEnabled"] = json!(false));
    let checked = put_to(&core, &origin, false, false).await;
    assert_eq!(checked.state, ServerRulesState::Changed);
    assert!(checked.on_server.is_empty());
    assert_eq!(ours(&rules)[0]["isEnabled"], json!(false));
    let checked = put_to(&core, &origin, false, true).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    let made = ours(&rules);
    assert_eq!(made.len(), 4);
    assert!(made.iter().all(|rule| rule["isEnabled"] == json!(true)));
    assert_eq!(rules.lock().unwrap()[0]["id"], "theirs");

    // A folder Graph doesn't know keeps its rule, and those after it, here.
    store(
        &core,
        vec![
            mail_rule(
                "Old",
                vec![from("old@example.com")],
                vec![RuleAction::Move { folder: 7 }],
            ),
            mail_rule(
                "Read",
                vec![from("read@example.com")],
                vec![RuleAction::MarkRead],
            ),
        ],
    )
    .await;
    let rule_ids = core
        .db
        .read(|conn| repo::rules::enabled_for(conn, 1))
        .await
        .unwrap()
        .into_iter()
        .map(|rule| rule.id)
        .collect::<Vec<_>>();
    let checked = put_to(&core, &origin, false, false).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert!(checked.on_server.is_empty());
    assert_eq!(
        checked.here,
        vec![
            here(rule_ids[0], RuleHereWhy::Folder),
            here(rule_ids[1], RuleHereWhy::After)
        ]
    );
    assert!(ours(&rules).is_empty());

    // A refused token asks for the permissions again, which a sign-in keeps
    // asking for.
    store(
        &core,
        vec![mail_rule(
            "Read",
            vec![from("read@example.com")],
            vec![RuleAction::MarkRead],
        )],
    )
    .await;
    mode.store(REFUSES_TOKEN, Ordering::SeqCst);
    let checked = put_to(&core, &origin, false, false).await;
    assert_eq!(checked.state, ServerRulesState::Allow);
    assert!(mirror().await.allowed);
    // A mailbox that denies the app access fails, rather than ask again.
    mode.store(DENIES, Ordering::SeqCst);
    let failed = try_put_to(&core, &origin, false, GoAhead::default()).await;
    assert!(matches!(failed, Err(CoreError::Other(text)) if text.contains("Access is denied")));
}

#[tokio::test]
async fn inbox_rules_wait_beside_the_users_own_that_go_on_after_moving_mail() {
    let directory = tempfile::tempdir().unwrap();
    let core = outlook_core(&directory).await;
    let (origin, rules, _requests) = graph(Arc::new(AtomicU8::new(ANSWERS))).await;
    let ids = store(
        &core,
        vec![mail_rule(
            "News",
            vec![from("news@example.com")],
            vec![RuleAction::Move { folder: 2 }],
        )],
    )
    .await;
    assert_eq!(
        put_to(&core, &origin, true, false).await.state,
        ServerRulesState::Runs
    );
    assert_eq!(ours(&rules).len(), 1);
    // The user's own rule moves mail and lets the rules after it run, so
    // Outlook would run the app's on mail the app never sees.
    rules.lock().unwrap()[0]["actions"] = json!({ "moveToFolder": "old-id" });
    let checked = put_to(&core, &origin, false, false).await;
    assert_eq!(checked.state, ServerRulesState::Alongside);
    assert!(ours(&rules).is_empty());
    let go = GoAhead {
        alongside: true,
        ..GoAhead::default()
    };
    let checked = try_put_to(&core, &origin, false, go).await.unwrap();
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(checked.on_server, ids);
    assert_eq!(ours(&rules).len(), 1);
    // A rule that turns off doesn't count.
    rules.lock().unwrap()[0]["isEnabled"] = json!(false);
    assert_eq!(
        put_to(&core, &origin, false, false).await.state,
        ServerRulesState::Runs
    );
}
