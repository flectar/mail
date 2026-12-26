use super::*;
use crate::Core;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::auto_replies::tests::{Request, server};
use crate::config::Paths;
use crate::db::repo::server_rules::Mirror;
use crate::models::{MailRule, ServerRulesState};
use crate::server_rules::GoAhead;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn size(op: RuleOp, kb: &str, negate: bool) -> RuleCondition {
    RuleCondition {
        field: RuleField::Size,
        header: String::new(),
        op,
        value: kb.into(),
        negate,
    }
}

fn from(value: &str) -> RuleCondition {
    RuleCondition {
        field: RuleField::From,
        header: String::new(),
        op: RuleOp::Is,
        value: value.into(),
        negate: false,
    }
}

fn labels(add: &[&str], remove: &[&str], files_away: bool) -> Labels {
    Labels {
        add: add.iter().map(|label| (*label).to_owned()).collect(),
        remove: remove.iter().map(|label| (*label).to_owned()).collect(),
        files_away,
    }
}

fn rule(id: i64, conditions: Vec<RuleCondition>, labels: Labels) -> Rule {
    Rule {
        id,
        match_all: true,
        conditions,
        labels: Ok(labels),
        stop: false,
    }
}

fn here(rule_id: i64, why: RuleHereWhy) -> RuleHere {
    RuleHere { rule_id, why }
}

#[test]
fn sizes_go_to_gmail_as_the_app_compares_them() {
    let wanted = compile(&[
        rule(
            1,
            vec![size(RuleOp::Over, "5000", false)],
            labels(&["STARRED"], &[], false),
        ),
        // Any of them will do: a filter each.
        Rule {
            match_all: false,
            ..rule(
                2,
                vec![
                    size(RuleOp::Under, "10", false),
                    // Not over 20 KB is at most 20 KB.
                    size(RuleOp::Over, "20", true),
                ],
                labels(&[], &["UNREAD"], false),
            )
        },
        // Not under 1 KB is at least 1 KB.
        rule(
            3,
            vec![size(RuleOp::Under, "1", true)],
            labels(&["Label_7"], &["INBOX"], true),
        ),
    ]);
    assert_eq!(
        wanted.items,
        vec![
            json!({
                "criteria": { "size": 5_120_000, "sizeComparison": "larger" },
                "action": { "addLabelIds": ["STARRED"] },
            }),
            json!({
                "criteria": { "size": 10_240, "sizeComparison": "smaller" },
                "action": { "removeLabelIds": ["UNREAD"] },
            }),
            json!({
                "criteria": { "size": 20_481, "sizeComparison": "smaller" },
                "action": { "removeLabelIds": ["UNREAD"] },
            }),
            json!({
                "criteria": { "size": 1_023, "sizeComparison": "larger" },
                "action": { "addLabelIds": ["Label_7"], "removeLabelIds": ["INBOX"] },
            }),
        ]
    );
    assert_eq!(wanted.on_server, vec![1, 2, 3]);
    assert!(wanted.here.is_empty());
    assert!(wanted.digest.is_some());
}

#[test]
fn rules_after_one_that_files_mail_away_stay_in_the_app() {
    let wanted = compile(&[
        rule(
            1,
            vec![size(RuleOp::Over, "100", false)],
            labels(&[], &["INBOX"], true),
        ),
        // Gmail would label mail the rule above filed away.
        rule(
            2,
            vec![size(RuleOp::Over, "200", false)],
            labels(&["STARRED"], &[], false),
        ),
        rule(
            3,
            vec![size(RuleOp::Over, "300", false)],
            labels(&["STARRED"], &[], false),
        ),
    ]);
    assert_eq!(wanted.on_server, vec![1]);
    assert_eq!(
        wanted.here,
        vec![here(2, RuleHereWhy::Order), here(3, RuleHereWhy::After)]
    );

    // Stopping ends them as well.
    let wanted = compile(&[
        Rule {
            stop: true,
            ..rule(
                1,
                vec![size(RuleOp::Over, "100", false)],
                labels(&["STARRED"], &[], false),
            )
        },
        rule(
            2,
            vec![size(RuleOp::Over, "200", false)],
            labels(&[], &["UNREAD"], false),
        ),
    ]);
    assert_eq!(wanted.on_server, vec![1]);
    assert_eq!(wanted.here, vec![here(2, RuleHereWhy::Order)]);
}

#[test]
fn what_gmail_matches_another_way_stays_in_the_app() {
    // Addresses and other text, attachments, two sizes at once.
    for (conditions, match_all, why) in [
        (vec![from("news@example.com")], true, RuleHereWhy::Text),
        (
            vec![RuleCondition {
                field: RuleField::Attachments,
                op: RuleOp::Exists,
                ..from("")
            }],
            true,
            RuleHereWhy::Attachments,
        ),
        (
            vec![
                size(RuleOp::Over, "10", false),
                size(RuleOp::Under, "20", false),
            ],
            true,
            RuleHereWhy::Combined,
        ),
        (
            vec![size(RuleOp::Over, "10", false), from("news@example.com")],
            false,
            RuleHereWhy::Text,
        ),
        // Larger than Gmail counts, or a size every message has.
        (
            vec![size(RuleOp::Over, "9999999", false)],
            true,
            RuleHereWhy::Unsupported,
        ),
        (
            vec![size(RuleOp::Under, "0", true)],
            true,
            RuleHereWhy::Unsupported,
        ),
    ] {
        let wanted = compile(&[
            Rule {
                match_all,
                ..rule(1, conditions, labels(&["STARRED"], &[], false))
            },
            rule(
                2,
                vec![size(RuleOp::Over, "1", false)],
                labels(&["STARRED"], &[], false),
            ),
        ]);
        assert!(wanted.items.is_empty());
        assert_eq!(wanted.digest, None);
        assert_eq!(wanted.here, vec![here(1, why), here(2, RuleHereWhy::After)]);
    }

    // Actions a filter can't take.
    let wanted = compile(&[Rule {
        labels: Err(RuleHereWhy::Unsupported),
        ..rule(1, vec![size(RuleOp::Over, "1", false)], Labels::default())
    }]);
    assert_eq!(wanted.here, vec![here(1, RuleHereWhy::Unsupported)]);
}

#[test]
fn a_rule_that_changes_nothing_on_gmail_lets_the_next_go_there() {
    // It only shows mail in a tab, which the app does.
    let wanted = compile(&[
        rule(1, vec![from("news@example.com")], Labels::default()),
        rule(
            2,
            vec![size(RuleOp::Over, "1", false)],
            labels(&["STARRED"], &[], false),
        ),
        // Nothing for Gmail to do, but the rule runs there.
        rule(3, vec![size(RuleOp::Over, "2", false)], Labels::default()),
    ]);
    assert_eq!(wanted.here, vec![here(1, RuleHereWhy::Text)]);
    assert_eq!(wanted.on_server, vec![2, 3]);
    assert_eq!(wanted.items.len(), 1);
}

/// A core with a Gmail account, id 1, signed in, with a label Bills, which
/// is folder 5 and label 6, and Trash and Spam.
async fn gmail_core(directory: &tempfile::TempDir) -> Core {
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
                "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail',
                                     auth_kind = 'oauth2' WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, role) VALUES
                   (2, 1, 'TRASH', 'trash'), (3, 1, 'SPAM', 'spam'),
                   (4, 1, '[Gmail]/Archive', 'archive'), (5, 1, 'Bills', NULL),
                   (7, 1, 'Taxes', NULL);
                 INSERT INTO labels (id, name, color, keyword, position, scope,
                                     owner_account_id, origin)
                   VALUES (6, 'Bills', '#6b7280', 'Bills', 0, 'account', 1, 'provider'),
                          (8, 'Taxes', '#6b7280', 'Taxes', 1, 'account', 1, 'provider');
                 INSERT INTO gmail_labels (account_id, provider_id, name, kind, folder_id,
                                           local_label_id)
                   VALUES (1, 'Label_1', 'Bills', 'user', 5, 6),
                          (1, 'Label_2', 'Taxes', 'user', 7, 8),
                          (1, 'TRASH', 'TRASH', 'system', 2, NULL),
                          (1, 'SPAM', 'SPAM', 'system', 3, NULL);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core.sync_ctx()
        .tokens
        .store_initial(
            1,
            "access".into(),
            Some(3600),
            Some("refresh".into()),
            "client".into(),
            None,
        )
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

#[tokio::test]
async fn actions_become_label_changes_as_the_app_makes_them() {
    let directory = tempfile::tempdir().unwrap();
    let core = gmail_core(&directory).await;
    let over = || vec![size(RuleOp::Over, "1", false)];
    let ids = store(
        &core,
        vec![
            mail_rule(
                "Bills",
                over(),
                vec![
                    RuleAction::Move { folder: 5 },
                    RuleAction::MarkRead,
                    RuleAction::ShowIn {
                        tab: "other".into(),
                    },
                ],
            ),
            mail_rule("Archive", over(), vec![RuleAction::Archive]),
            mail_rule("Trash", over(), vec![RuleAction::Move { folder: 2 }]),
            mail_rule(
                "Label",
                over(),
                vec![RuleAction::Label { label: 6 }, RuleAction::Star],
            ),
            mail_rule("Spam", over(), vec![RuleAction::Junk]),
            mail_rule(
                "Two labels",
                over(),
                vec![
                    RuleAction::Move { folder: 5 },
                    RuleAction::Label { label: 8 },
                ],
            ),
            mail_rule("Spam folder", over(), vec![RuleAction::Move { folder: 3 }]),
            mail_rule("Gone", over(), vec![RuleAction::Move { folder: 99 }]),
        ],
    )
    .await;
    let rules = core
        .db
        .read(|conn| {
            Ok(repo::rules::enabled_for(conn, 1)?
                .into_iter()
                .map(|rule| labels_of(conn, &rule.actions))
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(ids.len(), rules.len());
    assert_eq!(
        rules,
        vec![
            Ok(labels(&["Label_1"], &["INBOX", "UNREAD"], true)),
            Ok(labels(&[], &["INBOX"], true)),
            Ok(labels(&["TRASH"], &[], true)),
            Ok(labels(&["Label_1", "STARRED"], &[], false)),
            Err(RuleHereWhy::Unsupported),
            Err(RuleHereWhy::Unsupported),
            Err(RuleHereWhy::Unsupported),
            Err(RuleHereWhy::Folder),
        ]
    );

    fn labels_of(
        conn: &Connection,
        actions: &[RuleAction],
    ) -> std::result::Result<Labels, RuleHereWhy> {
        super::labels(conn, 1, actions).unwrap()
    }
}

/// How the Gmail stand-in answers a new filter.
const MAKES: u8 = 0;
/// Refuses it.
const REFUSES: u8 = 1;
/// Makes it, but the answer is lost.
const LOSES: u8 = 2;

/// A Gmail stand-in that keeps filters as Gmail does, answering a new
/// filter as `mode` says.
async fn gmail(mode: Arc<AtomicU8>) -> (String, Arc<Mutex<Vec<Value>>>, Arc<Mutex<Vec<Request>>>) {
    let filters = Arc::new(Mutex::new(Vec::<Value>::new()));
    let kept = Arc::clone(&filters);
    let made = AtomicUsize::new(0);
    let (origin, requests) = server(move |(method, target, body)| {
        let mut filters = kept.lock().unwrap();
        let path = "/gmail/v1/users/me/settings/filters";
        match method.as_str() {
            "GET" => {
                assert_eq!(target, path);
                // Gmail leaves the list out when there are no filters.
                if filters.is_empty() {
                    (200, json!({}))
                } else {
                    (200, json!({ "filter": *filters }))
                }
            }
            "POST" if mode.load(Ordering::SeqCst) == REFUSES => (
                400,
                json!({ "error": { "message": "Filter doesn't have any actions" } }),
            ),
            "POST" => {
                assert_eq!(target, path);
                let mut filter: Value = serde_json::from_str(body).unwrap();
                if filters.iter().any(|kept| {
                    kept["criteria"] == filter["criteria"] && kept["action"] == filter["action"]
                }) {
                    return (
                        400,
                        json!({ "error": {
                            "message": "Filter already exists",
                            "errors": [{ "reason": "failedPrecondition" }],
                        } }),
                    );
                }
                filter["id"] = json!(format!("F{}", made.fetch_add(1, Ordering::SeqCst)));
                filters.push(filter.clone());
                if mode.swap(MAKES, Ordering::SeqCst) == LOSES {
                    return (503, json!({ "error": { "message": "Backend Error" } }));
                }
                (200, filter)
            }
            "DELETE" => {
                let id = target.strip_prefix(&format!("{path}/")).unwrap();
                filters.retain(|filter| filter["id"] != id);
                (200, json!({}))
            }
            other => panic!("unexpected {other}"),
        }
    })
    .await;
    (origin, filters, requests)
}

async fn put_to(
    core: &Core,
    origin: &str,
    mirror: Option<Mirror>,
    replace: bool,
) -> crate::models::ServerRules {
    try_put_to(core, origin, mirror, replace).await.unwrap()
}

async fn try_put_to(
    core: &Core,
    origin: &str,
    mirror: Option<Mirror>,
    replace: bool,
) -> Result<crate::models::ServerRules> {
    let ctx = core.sync_ctx();
    let config = core
        .db
        .read(|conn| repo::accounts::get_config(conn, 1))
        .await
        .unwrap()
        .unwrap();
    let mirror = match mirror {
        Some(mirror) => mirror,
        None => core
            .db
            .read(|conn| repo::server_rules::mirror(conn, 1))
            .await
            .unwrap(),
    };
    let wanted = core.db.read(|conn| wanted(conn, 1)).await.unwrap();
    let mut filters = mirror.allowed.then(|| {
        Filters::new(crate::sync::gmail::Filters::with_base(ctx.clone(), config, origin).unwrap())
    });
    let go = GoAhead {
        replace,
        ..GoAhead::default()
    };
    super::super::put_wanted(&ctx, 1, filters.as_mut(), &mirror, wanted, go).await
}

async fn mirror(core: &Core) -> Mirror {
    core.db
        .read(|conn| repo::server_rules::mirror(conn, 1))
        .await
        .unwrap()
}

#[tokio::test]
async fn filters_follow_the_rules_once_the_user_allows_it() {
    let directory = tempfile::tempdir().unwrap();
    let core = gmail_core(&directory).await;
    let mode = Arc::new(AtomicU8::new(MAKES));
    let (origin, filters, requests) = gmail(Arc::clone(&mode)).await;
    let ids = store(
        &core,
        vec![
            mail_rule(
                "Large",
                vec![size(RuleOp::Over, "5000", false)],
                vec![RuleAction::Label { label: 6 }],
            ),
            mail_rule(
                "News",
                vec![from("news@example.com")],
                vec![RuleAction::Archive],
            ),
        ],
    )
    .await;

    // Until the user lets the app change Gmail settings, Gmail hears nothing.
    let checked = put_to(&core, &origin, None, false).await;
    assert_eq!(checked.state, ServerRulesState::Allow);
    assert!(checked.on_server.is_empty());
    assert!(requests.lock().unwrap().is_empty());

    let allowed = Mirror {
        allowed: true,
        ..Mirror::default()
    };
    let checked = put_to(&core, &origin, Some(allowed), false).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(checked.on_server, vec![ids[0]]);
    assert_eq!(checked.here, vec![here(ids[1], RuleHereWhy::Text)]);
    let made = filters.lock().unwrap().clone();
    assert_eq!(
        made,
        vec![json!({
            "id": "F0",
            "criteria": { "size": 5_120_000, "sizeComparison": "larger" },
            "action": { "addLabelIds": ["Label_1"] },
        })]
    );
    let kept = mirror(&core).await;
    assert!(kept.allowed && !kept.writing);
    assert_eq!(kept.ids, vec!["F0".to_owned()]);
    assert!(kept.kept.is_some() && kept.wanted.is_some());

    // Again, nothing changes.
    let before = requests.lock().unwrap().len();
    assert_eq!(
        put_to(&core, &origin, None, false).await.state,
        ServerRulesState::Runs
    );
    let requests_now = requests.lock().unwrap()[before..].to_vec();
    assert!(requests_now.iter().all(|(method, ..)| method == "GET"));

    // A changed rule replaces its filter, and the user's own stay.
    filters.lock().unwrap().push(json!({
        "id": "theirs",
        "criteria": { "from": "boss@example.com" },
        "action": { "addLabelIds": ["IMPORTANT"] },
    }));
    store(
        &core,
        vec![mail_rule(
            "Large",
            vec![size(RuleOp::Over, "9000", false)],
            vec![RuleAction::Label { label: 6 }],
        )],
    )
    .await;
    assert_eq!(
        put_to(&core, &origin, None, false).await.state,
        ServerRulesState::Runs
    );
    let ids_now = filters
        .lock()
        .unwrap()
        .iter()
        .map(|filter| filter["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(ids_now, vec!["theirs".to_owned(), "F1".to_owned()]);
    assert_eq!(mirror(&core).await.ids, vec!["F1".to_owned()]);

    // Deleted in Gmail, the filter isn't made again until the user says so.
    filters
        .lock()
        .unwrap()
        .retain(|filter| filter["id"] != "F1");
    let checked = put_to(&core, &origin, None, false).await;
    assert_eq!(checked.state, ServerRulesState::Changed);
    assert!(checked.on_server.is_empty());
    assert_eq!(filters.lock().unwrap().len(), 1);
    let checked = put_to(&core, &origin, None, true).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(filters.lock().unwrap().len(), 2);

    // A write cut short, after the old filter went, is still the app's own.
    store(
        &core,
        vec![mail_rule(
            "Large",
            vec![size(RuleOp::Over, "1", false)],
            vec![RuleAction::Star],
        )],
    )
    .await;
    mode.store(REFUSES, Ordering::SeqCst);
    assert!(try_put_to(&core, &origin, None, false).await.is_err());
    assert!(mirror(&core).await.writing);
    assert_eq!(filters.lock().unwrap().len(), 1);
    mode.store(MAKES, Ordering::SeqCst);
    let checked = put_to(&core, &origin, None, false).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    let made = filters.lock().unwrap().clone();
    assert_eq!(made.len(), 2);
    assert_eq!(made[1]["action"], json!({ "addLabelIds": ["STARRED"] }));
    assert!(!mirror(&core).await.writing);
}

#[tokio::test]
async fn no_rules_for_gmail_leave_nothing_to_allow() {
    let directory = tempfile::tempdir().unwrap();
    let core = gmail_core(&directory).await;
    let (origin, _filters, requests) = gmail(Arc::new(AtomicU8::new(MAKES))).await;
    let ids = store(
        &core,
        vec![mail_rule(
            "News",
            vec![from("news@example.com")],
            vec![RuleAction::Archive],
        )],
    )
    .await;
    let checked = put_to(&core, &origin, None, false).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(checked.here, vec![here(ids[0], RuleHereWhy::Text)]);
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_filter_just_like_one_wanted_stands_in_for_it_and_stays() {
    let directory = tempfile::tempdir().unwrap();
    let core = gmail_core(&directory).await;
    let (origin, filters, _requests) = gmail(Arc::new(AtomicU8::new(MAKES))).await;
    // The user made this one in Gmail, or another device did.
    filters.lock().unwrap().push(json!({
        "id": "theirs",
        "criteria": { "size": 5_120_000, "sizeComparison": "larger" },
        "action": { "addLabelIds": ["Label_1"] },
    }));
    store(
        &core,
        vec![mail_rule(
            "Large",
            vec![size(RuleOp::Over, "5000", false)],
            vec![RuleAction::Label { label: 6 }],
        )],
    )
    .await;
    let allowed = Mirror {
        allowed: true,
        ..Mirror::default()
    };
    let checked = put_to(&core, &origin, Some(allowed), false).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(filters.lock().unwrap().len(), 1);
    let kept = mirror(&core).await;
    assert_eq!(kept.ids, vec!["theirs".to_owned()]);
    assert_eq!(kept.shared, vec!["theirs".to_owned()]);

    // Once the rule changes, the app makes its own, and theirs stays.
    store(
        &core,
        vec![mail_rule(
            "Large",
            vec![size(RuleOp::Over, "9000", false)],
            vec![RuleAction::Label { label: 6 }],
        )],
    )
    .await;
    let checked = put_to(&core, &origin, None, false).await;
    assert_eq!(checked.state, ServerRulesState::Runs);
    let ids = filters
        .lock()
        .unwrap()
        .iter()
        .map(|filter| filter["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["theirs".to_owned(), "F0".to_owned()]);
    let kept = mirror(&core).await;
    assert_eq!(kept.ids, vec!["F0".to_owned()]);
    assert!(kept.shared.is_empty());
}

#[tokio::test]
async fn filters_wait_beside_the_users_own_that_skip_the_inbox() {
    let directory = tempfile::tempdir().unwrap();
    let core = gmail_core(&directory).await;
    let (origin, filters, _requests) = gmail(Arc::new(AtomicU8::new(MAKES))).await;
    store(
        &core,
        vec![mail_rule(
            "Large",
            vec![size(RuleOp::Over, "5000", false)],
            vec![RuleAction::Star],
        )],
    )
    .await;
    let allowed = Mirror {
        allowed: true,
        ..Mirror::default()
    };
    assert_eq!(
        put_to(&core, &origin, Some(allowed), false).await.state,
        ServerRulesState::Runs
    );
    assert_eq!(filters.lock().unwrap().len(), 1);
    // The user adds a filter that skips the Inbox, whose mail the app never
    // sees, but Gmail would star too.
    filters.lock().unwrap().push(json!({
        "id": "theirs",
        "criteria": { "from": "news@example.com" },
        "action": { "removeLabelIds": ["INBOX"] },
    }));
    let checked = put_to(&core, &origin, None, false).await;
    assert_eq!(checked.state, ServerRulesState::Alongside);
    assert!(checked.on_server.is_empty());
    assert_eq!(filters.lock().unwrap().len(), 1);
    assert_eq!(
        put_to(&core, &origin, None, false).await.state,
        ServerRulesState::Alongside
    );
    // Once the user says so, they run there anyway.
    let ctx = core.sync_ctx();
    let config = core
        .db
        .read(|conn| repo::accounts::get_config(conn, 1))
        .await
        .unwrap()
        .unwrap();
    let mut remote =
        Filters::new(crate::sync::gmail::Filters::with_base(ctx.clone(), config, &origin).unwrap());
    let go = GoAhead {
        alongside: true,
        ..GoAhead::default()
    };
    let wanted = core.db.read(|conn| wanted(conn, 1)).await.unwrap();
    let checked =
        super::super::put_wanted(&ctx, 1, Some(&mut remote), &mirror(&core).await, wanted, go)
            .await
            .unwrap();
    assert_eq!(checked.state, ServerRulesState::Runs);
    assert_eq!(filters.lock().unwrap().len(), 2);
    assert!(mirror(&core).await.alongside);
    assert_eq!(
        put_to(&core, &origin, None, false).await.state,
        ServerRulesState::Runs
    );
}

#[tokio::test]
async fn a_filter_made_without_an_answer_is_still_the_apps() {
    let directory = tempfile::tempdir().unwrap();
    let core = gmail_core(&directory).await;
    let mode = Arc::new(AtomicU8::new(LOSES));
    let (origin, filters, _requests) = gmail(Arc::clone(&mode)).await;
    store(
        &core,
        vec![mail_rule(
            "Large",
            vec![size(RuleOp::Over, "5000", false)],
            vec![RuleAction::Star],
        )],
    )
    .await;
    let allowed = Mirror {
        allowed: true,
        ..Mirror::default()
    };
    assert!(
        try_put_to(&core, &origin, Some(allowed), false)
            .await
            .is_err()
    );
    assert_eq!(filters.lock().unwrap().len(), 1);
    let cut_short = mirror(&core).await;
    assert!(cut_short.writing && cut_short.pending.is_some());
    assert!(cut_short.ids.is_empty());
    // The next write finds it the app's, and the rule's next change
    // replaces it.
    assert_eq!(
        put_to(&core, &origin, None, false).await.state,
        ServerRulesState::Runs
    );
    let kept = mirror(&core).await;
    assert_eq!(kept.ids.len(), 1);
    assert!(kept.shared.is_empty());
    store(
        &core,
        vec![mail_rule(
            "Large",
            vec![size(RuleOp::Over, "9000", false)],
            vec![RuleAction::Star],
        )],
    )
    .await;
    put_to(&core, &origin, None, false).await;
    let made = filters.lock().unwrap().clone();
    assert_eq!(made.len(), 1);
    assert_eq!(made[0]["criteria"]["size"], json!(9_216_000));
}

#[test]
fn two_rules_that_make_one_filter_make_it_once() {
    let wanted = compile(&[
        rule(
            1,
            vec![size(RuleOp::Over, "5000", false)],
            labels(&["STARRED"], &[], false),
        ),
        rule(
            2,
            vec![size(RuleOp::Over, "5000", false)],
            labels(&["STARRED"], &[], false),
        ),
    ]);
    assert_eq!(wanted.items.len(), 1);
    assert_eq!(wanted.on_server, vec![1, 2]);
}
