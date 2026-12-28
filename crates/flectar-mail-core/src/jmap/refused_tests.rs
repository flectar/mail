//! Recipients that the server refuses though it took the message, and says so
//! only in the submission's `deliveryStatus` (#1839).

use super::*;
use crate::models::{PartlyRefused, RefusedRecipient};

const ALICE: &str = "alice@mail.example";
const BOSS: &str = "boss@mail.example";
const NO_SUCH_USER: &str = "550 5.1.1 Mailbox does not exist.";

type Replies = Vec<(&'static str, &'static str)>;

/// Everyone that the draft of [`with_draft`] goes to, or only Boss.
fn everyone() -> Replies {
    vec![(ALICE, NO_SUCH_USER), (BOSS, NO_SUCH_USER)]
}

fn boss_alone() -> Replies {
    vec![(BOSS, "452 4.4.5 Try again later.")]
}

/// A server that keeps track of where Email `E1` is and refuses these.
fn refusing(refused: Replies) -> MockJmap {
    MockJmap {
        places: draft_e1(),
        refuse_recipients: Arc::new(std::sync::Mutex::new(refused)),
        ..MockJmap::default()
    }
}

async fn run(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock) {
    execute_actions(ctx, config, &mock.connected).await.unwrap();
}

async fn send_now(ctx: &SyncCtx, draft: i64) -> i64 {
    send_of(ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await
}

async fn untold(ctx: &SyncCtx) -> Vec<PartlyRefused> {
    ctx.db
        .read(|conn| repo::refused_recipients::untold(conn))
        .await
        .unwrap()
}

async fn last_error(ctx: &SyncCtx, send: i64) -> String {
    ctx.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT last_error FROM pending_actions WHERE id = ?1",
                [send],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

fn is_the_servers_draft(mock: &Mock) {
    let place = mock.places.lock().unwrap()["E1"].clone();
    assert_eq!(place["mailboxIds"], json!({"drafts-remote": true}));
    assert_eq!(place["keywords"]["$draft"], true);
}

/// The message is a draft in Drafts, here and on the server, and its send
/// ended with the server's reason.
async fn is_a_draft_again(ctx: &SyncCtx, mock: &Mock, draft: i64, send: i64) {
    let (state, _, payload) = action(ctx, send).await;
    assert_eq!(state, "failed");
    assert!(payload.get("jmapSubmissionAccepted").is_none());
    assert!(payload.get("uncertain").is_none());
    assert_eq!(
        last_error(ctx, send).await,
        format!("smtp error: {NO_SUCH_USER}")
    );
    is_the_servers_draft(mock);
    assert!(is_draft(ctx, draft).await);
    assert_eq!(
        folder_role_of(ctx, draft).await.as_deref(),
        Some(roles::DRAFTS)
    );
    assert!(untold(ctx).await.is_empty());
}

/// The message went out, without Boss.
async fn went_to_alice_alone(ctx: &SyncCtx, draft: i64) {
    assert!(!is_draft(ctx, draft).await);
    assert_eq!(
        folder_role_of(ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
    let boss = RefusedRecipient {
        email: BOSS.into(),
        reason: "452 4.4.5 Try again later.".into(),
    };
    assert_eq!(
        untold(ctx).await,
        [PartlyRefused {
            message_id: draft,
            recipients: vec![boss.clone()]
        }]
    );
    let shown = ctx
        .db
        .read(move |conn| Ok(repo::messages::detail(conn, draft)?.refused_recipients));
    assert_eq!(shown.await.unwrap(), [boss]);
}

#[tokio::test]
async fn a_message_refused_to_everyone_is_a_draft_again_and_goes_out_when_sent_again() {
    let (_dir, ctx, config, mock, draft) = with_draft(refusing(everyone())).await;
    reader_identity(&ctx, &config).await;
    let refused = Arc::clone(&mock.refuse_recipients);
    let send = send_now(&ctx, draft).await;
    ctx.db
        .write(|conn| {
            repo::reply_reminders::set(conn, 1, "plans@mail.example", now_ms() + 86_400_000)
        })
        .await
        .unwrap();
    run(&ctx, &config, &mock).await;
    assert_eq!(mock.submissions.lock().unwrap().len(), 1);
    is_a_draft_again(&ctx, &mock, draft, send).await;
    // Nothing of a finished send is left.
    let (reminders, sender, contacts) = ctx
        .db
        .read(|conn| {
            let identities = repo::sender_identities::list(conn, 1)?;
            let contacts: i64 =
                conn.query_row("SELECT count(*) FROM contacts", [], |row| row.get(0))?;
            Ok((repo::reply_reminders::all(conn)?, identities, contacts))
        })
        .await
        .unwrap();
    assert!(reminders.is_empty());
    let unknown = SenderDeliveryStatus::Unknown;
    assert!(sender.iter().all(|one| one.delivery_status == unknown));
    assert_eq!(contacts, 0);
    // Nothing sends it again by itself.
    run(&ctx, &config, &mock).await;
    assert_eq!(mock.submissions.lock().unwrap().len(), 1);

    // The user does, with nothing asked about a second copy, though the draft
    // is the same Email. Refused again, it says so again.
    let again = send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(mock.submissions.lock().unwrap().len(), 2);
    is_a_draft_again(&ctx, &mock, draft, again).await;

    refused.lock().unwrap().clear();
    let last = send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(mock.submissions.lock().unwrap().len(), 3);
    assert_eq!(action(&ctx, last).await.0, "done");
    assert!(!is_draft(&ctx, draft).await);
}

#[tokio::test]
async fn a_message_refused_to_one_of_two_goes_out_and_names_the_other() {
    let (_dir, ctx, config, mock, draft) = with_draft(refusing(boss_alone())).await;
    let send = send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(state, "done");
    assert_eq!(payload["jmapSubmissionAccepted"], true);
    assert_eq!(mock.submissions.lock().unwrap().len(), 1);
    went_to_alice_alone(&ctx, draft).await;
}

/// The look comes with the submission, in one request.
#[tokio::test]
async fn the_request_that_submits_also_asks_whom_the_server_refused() {
    let (_dir, ctx, config, mock, draft) = with_draft(refusing(boss_alone())).await;
    send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    let calls = mock.calls.lock().unwrap();
    let submitted = calls
        .iter()
        .position(|(method, _)| method == "EmailSubmission/set")
        .unwrap();
    let beside = calls[submitted..]
        .iter()
        .take(3)
        .map(|(method, _)| &**method);
    assert_eq!(
        beside.collect::<Vec<_>>(),
        [
            "EmailSubmission/set",
            "EmailSubmission/query",
            "EmailSubmission/get"
        ]
    );
}

/// A server that says nothing of the recipients, one whose look fails and one
/// whose answer makes no sense: the message went out, as far as anyone knows.
#[tokio::test]
async fn a_look_that_shows_nothing_leaves_a_message_sent() {
    type Look = fn() -> std::result::Result<Value, Value>;
    let broken: [Option<Look>; 4] = [
        None,
        Some(|| Err(json!({"type": "serverFail"}))),
        Some(|| Ok(json!({"list": "none"}))),
        Some(|| {
            Ok(json!({
                "accountId": "mail-account", "state": "s", "notFound": [],
                "list": [{"id": "S1", "undoStatus": "final", "deliveryStatus": null}]
            }))
        }),
    ];
    for broken_look in broken {
        let refused = if broken_look.is_some() {
            everyone()
        } else {
            Vec::new()
        };
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            broken_look,
            ..refusing(refused)
        })
        .await;
        let send = send_now(&ctx, draft).await;
        run(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, send).await.0, "done");
        assert!(!is_draft(&ctx, draft).await);
        assert_eq!(mock.submissions.lock().unwrap().len(), 1);
        assert!(untold(&ctx).await.is_empty());
        mock.task.abort();
    }
}

/// The app ended, or lost the connection, after the server took the message
/// and before the send noted what became of it. The next try finds that
/// submission and doesn't make another.
#[tokio::test]
async fn a_try_after_one_that_ended_early_reads_its_submission() {
    for (refused, all) in [(everyone(), true), (boss_alone(), false)] {
        let (_dir, ctx, config, mock, draft) = with_draft(refusing(refused.clone())).await;
        let to = [ALICE, BOSS].map(|email| {
            let reply = refused.iter().find(|(refused, _)| *refused == email);
            let status = match reply {
                Some((_, reply)) => json!({"delivered": "no", "smtpReply": reply}),
                None => json!({"delivered": "yes", "smtpReply": "250 2.1.5 OK"}),
            };
            (email.to_owned(), status)
        });
        mock.submissions.lock().unwrap().push(json!({
            "id": "S1", "emailId": "E1", "identityId": "identity-1",
            "envelope": {"rcptTo": [{"email": ALICE}, {"email": BOSS}]},
            "undoStatus": "final", "sendAt": "2026-11-08T10:00:00Z",
            "deliveryStatus": to.into_iter().collect::<serde_json::Map<_, _>>()
        }));
        mock.places.lock().unwrap().insert(
            "E1".into(),
            json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}}),
        );
        let send = send_of(
            &ctx,
            draft,
            json!({"jmapPreparedEmailId": "E1", "jmapRefusedBefore": []}),
        )
        .await;
        run(&ctx, &config, &mock).await;
        assert!(mock.calls("EmailSubmission/set").is_empty());
        if all {
            assert_eq!(action(&ctx, send).await.0, "failed");
            assert!(is_draft(&ctx, draft).await);
            is_the_servers_draft(&mock);
        } else {
            assert_eq!(action(&ctx, send).await.0, "done");
            went_to_alice_alone(&ctx, draft).await;
        }
        mock.task.abort();
    }
}

/// A server that refuses everyone, and the connection to it ends when the
/// message should come back to Drafts.
fn cut_at_the_move() -> MockJmap {
    MockJmap {
        cut_at: Arc::new(std::sync::Mutex::new(Some("Email/set"))),
        imported: Some(Arc::default()),
        ..refusing(everyone())
    }
}

/// The Emails that the server has in Sent.
fn in_sent(mock: &Mock) -> Vec<String> {
    let places = mock.places.lock().unwrap();
    let sent = places
        .iter()
        .filter(|(_, place)| place["mailboxIds"]["sent-remote"] == true);
    sent.map(|(id, _)| id.clone()).collect()
}

async fn read_mail(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock) {
    let (_tell, mut wake) = mpsc::channel(1);
    sends_tests::pass(ctx, config, mock, &mut wake)
        .await
        .unwrap();
}

/// The message and the server's `E2` are all that is here, and it is a draft.
async fn is_one_draft(ctx: &SyncCtx, draft: i64) {
    assert!(is_draft(ctx, draft).await);
    let role = folder_role_of(ctx, draft).await;
    assert_eq!(role.as_deref(), Some(roles::DRAFTS));
    assert_eq!(messages(ctx).await, 2);
}

async fn messages(ctx: &SyncCtx) -> i64 {
    let messages = ctx
        .db
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM messages", [], |row| row.get(0))?));
    messages.await.unwrap()
}

/// The new version of the draft took the place of `E1` on the server.
fn is_saved_anew(mock: &Mock) {
    let places = mock.places.lock().unwrap();
    assert!(places["E1"].is_null());
    assert_eq!(places["E-uploaded-1"], draft_in("drafts-remote"));
}

/// Everyone was refused, and the connection ended when the message should come
/// back to Drafts. The person hears at once what the server said. A sync before
/// the draft is saved doesn't take it for sent, also when the server has
/// deleted the submission since.
#[tokio::test]
async fn a_connection_lost_at_the_move_back_leaves_a_draft_that_is_saved_anew() {
    for forgotten in [false, true] {
        let (_dir, core, ctx, config, mock, draft) =
            sends_tests::core_with_mail(cut_at_the_move()).await;
        let send = send_now(&ctx, draft).await;
        let (told, ()) = tokio::join!(core.wait_for_send(send), run(&ctx, &config, &mock));
        let told = told.unwrap_err().to_string();
        assert_eq!(told, format!("smtp error: {NO_SUCH_USER}"));
        assert_eq!(in_sent(&mock), ["E1"]);
        if forgotten {
            mock.submissions.lock().unwrap().clear();
        }
        read_mail(&ctx, &config, &mock).await;
        is_one_draft(&ctx, draft).await;

        run(&ctx, &config, &mock).await;
        is_saved_anew(&mock);
        read_mail(&ctx, &config, &mock).await;
        is_one_draft(&ctx, draft).await;
        assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
        mock.task.abort();
    }
}

/// The person corrects the address and sends again before the draft is saved.
/// That goes out once, and nothing of the first message stays in Sent.
#[tokio::test]
async fn a_message_corrected_after_a_lost_connection_goes_out_once() {
    for forgotten in [false, true] {
        let (_dir, core, ctx, config, mock, draft) =
            sends_tests::core_with_mail(cut_at_the_move()).await;
        let send = send_now(&ctx, draft).await;
        let (told, ()) = tokio::join!(core.wait_for_send(send), run(&ctx, &config, &mock));
        told.unwrap_err();
        mock.refuse_recipients.lock().unwrap().clear();
        if forgotten {
            mock.submissions.lock().unwrap().clear();
        }
        let address = |email: &str| crate::models::Address {
            name: None,
            email: email.into(),
        };
        let saved = core.save_draft(crate::models::SaveDraftArgs {
            draft_id: Some(draft),
            account_id: 1,
            from: Some(address("reader@mail.example")),
            to: vec![address("carol@mail.example")],
            subject: "Plans".into(),
            body_text: "See you there.".into(),
            mode: "new".into(),
            ..Default::default()
        });
        assert_eq!(saved.await.unwrap(), draft);
        let queued = core.queue_send(crate::models::QueueSendArgs {
            draft_id: draft,
            send_at: None,
            remind_at: None,
        });
        let again = queued.await.unwrap().action_id;
        ctx.db
            .write(|conn| Ok(conn.execute("UPDATE pending_actions SET not_before = 0", [])?))
            .await
            .unwrap();
        run(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, again).await.0, "done");
        assert_eq!(in_sent(&mock), ["E-uploaded-1"]);
        assert!(mock.places.lock().unwrap()["E1"].is_null());
        let submitted = mock.calls("EmailSubmission/set");
        assert_eq!(submitted.len(), 2);
        let created = submitted[1]["create"].as_object().unwrap();
        assert!(created.values().all(|one| one["emailId"] == "E-uploaded-1"));

        read_mail(&ctx, &config, &mock).await;
        sends_tests::shows_as_sent(&ctx, draft).await;
        assert_eq!(messages(&ctx).await, 2);
        mock.task.abort();
    }
}

/// An agent's draft gives way to what the user did to it in another app, but
/// the send that failed is no such thing.
#[tokio::test]
async fn an_agents_draft_stays_after_a_lost_connection() {
    let (_dir, ctx, config, mock, draft) = with_draft(cut_at_the_move()).await;
    ctx.db
        .write(move |conn| repo::agent_drafts::record(conn, draft, "Test agent"))
        .await
        .unwrap();
    let send = send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "failed");
    run(&ctx, &config, &mock).await;
    is_saved_anew(&mock);
    assert!(is_draft(&ctx, draft).await);
}

/// There are this many messages here, and no address was learned.
async fn shows(ctx: &SyncCtx, wanted: i64) {
    assert_eq!(messages(ctx).await, wanted);
    let learned = ctx.db.read(|conn| {
        let mut learned = conn.prepare("SELECT email FROM contacts")?;
        let learned = learned.query_map([], |row| row.get::<_, String>(0))?;
        Ok(learned.collect::<rusqlite::Result<Vec<_>>>()?)
    });
    assert_eq!(learned.await.unwrap(), [""; 0]);
}

/// Drafts of an account that protects its mail stay on this device. What is in
/// Sent goes, never shows here, and the draft lets go of it.
#[tokio::test]
async fn a_draft_that_stays_on_this_device_leaves_nothing_in_sent() {
    let (_dir, _core, ctx, config, mock, draft) =
        sends_tests::core_with_mail(cut_at_the_move()).await;
    let protects = ctx.db.write(|conn| {
        let mut config = repo::accounts::get_config(conn, 1)?.unwrap();
        config.settings.security.sign_by_default = true;
        assert!(!config.uploads_drafts());
        repo::accounts::set_settings(conn, 1, &config.settings)
    });
    protects.await.unwrap();
    let send = send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "failed");
    mock.submissions.lock().unwrap().clear();
    assert_eq!(in_sent(&mock), ["E1"]);
    read_mail(&ctx, &config, &mock).await;
    shows(&ctx, 2).await;

    run(&ctx, &config, &mock).await;
    assert!(mock.places.lock().unwrap()["E1"].is_null());
    assert!(mock.calls("Email/import").is_empty());
    read_mail(&ctx, &config, &mock).await;
    shows(&ctx, 2).await;
    assert!(is_draft(&ctx, draft).await);
    let remote = ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, draft)?.unwrap().jmap_id));
    assert_eq!(remote.await.unwrap(), None);
}

/// The person deletes the draft before the connection is back. The message that
/// nobody got goes from Sent and never shows here.
#[tokio::test]
async fn a_draft_deleted_after_a_lost_connection_leaves_nothing_in_sent() {
    let (_dir, core, ctx, config, mock, draft) =
        sends_tests::core_with_mail(cut_at_the_move()).await;
    send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    mock.submissions.lock().unwrap().clear();
    core.delete_draft(draft).await.unwrap();
    assert_eq!(in_sent(&mock), ["E1"]);
    read_mail(&ctx, &config, &mock).await;
    shows(&ctx, 1).await;

    run(&ctx, &config, &mock).await;
    assert!(mock.places.lock().unwrap()["E1"].is_null());
    read_mail(&ctx, &config, &mock).await;
    shows(&ctx, 1).await;
}

/// The server refuses the save that should bring the draft back, for good. The
/// draft stays in Drafts here, and not where the Email is that nobody got.
#[tokio::test]
async fn a_draft_whose_save_is_refused_stays_in_drafts() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        refuse_imports: true,
        ..cut_at_the_move()
    })
    .await;
    send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    for _ in 0..MAX_REFUSALS {
        ctx.db
            .write(|conn| Ok(conn.execute("UPDATE pending_actions SET not_before = 0", [])?))
            .await
            .unwrap();
        run(&ctx, &config, &mock).await;
    }
    let save = ctx.db.read(|conn| {
        Ok(conn.query_row(
            "SELECT state FROM pending_actions WHERE kind = 'save_draft'",
            [],
            |row| row.get::<_, String>(0),
        )?)
    });
    assert_eq!(save.await.unwrap(), "failed");
    assert_eq!(in_sent(&mock), ["E1"]);
    assert!(is_draft(&ctx, draft).await);
    let role = folder_role_of(&ctx, draft).await;
    assert_eq!(role.as_deref(), Some(roles::DRAFTS));
}

/// A message that waited in Scheduled is a draft in Drafts here at once.
#[tokio::test]
async fn a_connection_lost_after_a_refused_release_leaves_a_draft() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        max_delayed_send: 30 * 86_400,
        refuse_recipients: Arc::default(),
        ..cut_at_the_move()
    })
    .await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(mock.places.lock().unwrap()["E1"], waiting());
    {
        let no = json!({"delivered": "no", "smtpReply": NO_SUCH_USER});
        let mut submissions = mock.submissions.lock().unwrap();
        submissions[0]["undoStatus"] = json!("final");
        submissions[0]["deliveryStatus"] = json!({ALICE: no, BOSS: no});
    }
    crate::jmap::held::reconcile(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "failed");
    assert!(is_draft(&ctx, draft).await);
    let role = folder_role_of(&ctx, draft).await;
    assert_eq!(role.as_deref(), Some(roles::DRAFTS));
    run(&ctx, &config, &mock).await;
    is_saved_anew(&mock);
}

/// The app ended right after it learned that everyone was refused. The next
/// start brings the message back and sends nothing, also when the server has
/// deleted the submission since.
#[tokio::test]
async fn a_start_after_everyone_was_refused_sends_nothing() {
    for forgotten in [false, true] {
        let (_dir, ctx, config, mock, draft) = with_draft(refusing(everyone())).await;
        if !forgotten {
            mock.submissions.lock().unwrap().push(json!({
                "id": "S1", "emailId": "E1", "undoStatus": "final",
                "envelope": {"rcptTo": [{"email": ALICE}]}, "sendAt": "2026-11-08T10:00:00Z",
                "deliveryStatus": {ALICE: {"delivered": "no", "smtpReply": NO_SUCH_USER}}
            }));
        }
        mock.places.lock().unwrap().insert(
            "E1".into(),
            json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}}),
        );
        let payload = json!({"jmapPreparedEmailId": "E1", "jmapRefusedBefore": []});
        let send = send_of(&ctx, draft, payload).await;
        ctx.db
            .write(move |conn| {
                repo::actions::note_refused_to_all(conn, send)?;
                repo::actions::set_state(conn, send, "inflight", None)?;
                repo::actions::recover_inflight(conn)
            })
            .await
            .unwrap();
        run(&ctx, &config, &mock).await;
        assert!(mock.calls("EmailSubmission/set").is_empty());
        assert_eq!(action(&ctx, send).await.0, "failed");
        assert!(is_draft(&ctx, draft).await);
        is_the_servers_draft(&mock);
        mock.task.abort();
    }
}

/// Another device may have sent the message, and this one finds that it did. It
/// says whom the server refused, as nobody else may.
#[tokio::test]
async fn a_send_that_checks_first_names_whom_the_server_refused() {
    let (_dir, ctx, config, mock, draft) = with_draft(refusing(boss_alone())).await;
    mock.submissions.lock().unwrap().push(json!({
        "id": "S1", "emailId": "E1", "undoStatus": "final",
        "envelope": {"rcptTo": [{"email": ALICE}, {"email": BOSS}]},
        "sendAt": "2026-11-08T10:00:00Z",
        "deliveryStatus": {
            ALICE: {"delivered": "yes", "smtpReply": "250 2.1.5 OK"},
            BOSS: {"delivered": "no", "smtpReply": "452 4.4.5 Try again later."}
        }
    }));
    mock.places.lock().unwrap().insert(
        "E1".into(),
        json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}}),
    );
    let payload = json!({"jmapPreparedEmailId": "E1", "checkFirst": true});
    let send = send_of(&ctx, draft, payload).await;
    run(&ctx, &config, &mock).await;
    assert!(mock.calls("EmailSubmission/set").is_empty());
    assert_eq!(action(&ctx, send).await.0, "done");
    went_to_alice_alone(&ctx, draft).await;
}

/// The server has two Emails of the message outside Drafts. Everyone was
/// refused on the first, but the second went out.
#[tokio::test]
async fn a_copy_that_nobody_got_does_not_hide_one_that_went_out() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_sent("E-old"), plans_sent("E-new")],
        ..MockJmap::default()
    })
    .await;
    mock.submissions.lock().unwrap().push(json!({
        "id": "S0", "emailId": "E-old", "undoStatus": "final",
        "envelope": {"rcptTo": [{"email": ALICE}]}, "sendAt": "2026-11-08T10:00:00Z",
        "deliveryStatus": {ALICE: {"delivered": "no", "smtpReply": NO_SUCH_USER}}
    }));
    send_of(&ctx, draft, json!({"checkFirst": true})).await;
    run(&ctx, &config, &mock).await;
    assert!(mock.calls("EmailSubmission/set").is_empty());
}

/// The try before ended before it handed the message over, beside a submission
/// of an earlier send that everyone was refused on.
#[tokio::test]
async fn a_try_after_one_that_submitted_nothing_submits() {
    let (_dir, ctx, config, mock, draft) = with_draft(refusing(Vec::new())).await;
    mock.submissions.lock().unwrap().push(json!({
        "id": "S0", "emailId": "E1", "undoStatus": "final",
        "envelope": {"rcptTo": [{"email": ALICE}]}, "sendAt": "2026-11-08T10:00:00Z",
        "deliveryStatus": {ALICE: {"delivered": "no", "smtpReply": NO_SUCH_USER}}
    }));
    let payload = json!({"jmapPreparedEmailId": "E1", "jmapRefusedBefore": ["S0"]});
    let send = send_of(&ctx, draft, payload).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    assert_eq!(action(&ctx, send).await.0, "done");
}

/// The answer to a send was lost, and the server refused everyone. A new send
/// of the draft isn't stopped as one that would arrive twice.
#[tokio::test]
async fn a_send_after_one_refused_unseen_asks_nothing() {
    let (_dir, ctx, config, mock, draft) = with_draft(refusing(everyone())).await;
    mock.submissions.lock().unwrap().push(json!({
        "id": "S1", "emailId": "E1", "undoStatus": "final",
        "envelope": {"rcptTo": [{"email": ALICE}]}, "sendAt": "2026-11-08T10:00:00Z",
        "deliveryStatus": {ALICE: {"delivered": "no", "smtpReply": NO_SUCH_USER}}
    }));
    mock.places.lock().unwrap().insert(
        "E1".into(),
        json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}}),
    );
    mock.refuse_recipients.lock().unwrap().clear();
    let send = send_now(&ctx, draft).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    assert_eq!(action(&ctx, send).await.0, "done");
}

/// The server doesn't let the Email out of Sent. The draft is kept as one of
/// its own, which no sync takes for the message in Sent.
#[tokio::test]
async fn a_draft_whose_email_stays_in_sent_lets_go_of_it() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        refuse_updates: true,
        ..refusing(everyone())
    })
    .await;
    mock.places.lock().unwrap().insert(
        "E1".into(),
        json!({"mailboxIds": {"sent-remote": true}, "keywords": {}}),
    );
    let send = send_now(&ctx, draft).await;
    mock.submissions.lock().unwrap().push(json!({
        "id": "S0", "emailId": "E1", "undoStatus": "final",
        "envelope": {"rcptTo": [{"email": ALICE}]}, "sendAt": "2026-11-08T10:00:00Z",
        "deliveryStatus": {ALICE: {"delivered": "no", "smtpReply": NO_SUCH_USER}}
    }));
    run(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "failed");
    assert!(is_draft(&ctx, draft).await);
    let remote = ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, draft)?.unwrap().jmap_id));
    assert_eq!(remote.await.unwrap(), None);
}

/// A server that holds mail checks the recipients when it takes the message.
#[tokio::test]
async fn a_scheduled_message_refused_to_everyone_is_a_draft_again_at_once() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        max_delayed_send: 30 * 86_400,
        ..refusing(everyone())
    })
    .await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    run(&ctx, &config, &mock).await;
    is_a_draft_again(&ctx, &mock, draft, send).await;
}

#[tokio::test]
async fn a_scheduled_message_names_whom_the_server_refused_at_once_and_only_once() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        max_delayed_send: 30 * 86_400,
        ..refusing(boss_alone())
    })
    .await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "pending");
    assert_eq!(untold(&ctx).await.len(), 1);
    ctx.db
        .write(move |conn| repo::refused_recipients::told(conn, draft))
        .await
        .unwrap();

    // Released: the user heard of Boss already.
    mock.submissions.lock().unwrap()[0]["undoStatus"] = json!("final");
    crate::jmap::held::reconcile(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "done");
    assert!(!is_draft(&ctx, draft).await);
    assert!(untold(&ctx).await.is_empty());
}

/// Called off, the message goes to nobody, and nobody is named any more.
#[tokio::test]
async fn a_cancelled_message_names_nobody() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        max_delayed_send: 30 * 86_400,
        ..refusing(boss_alone())
    })
    .await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    run(&ctx, &config, &mock).await;
    assert_eq!(untold(&ctx).await.len(), 1);
    ctx.db
        .write(move |conn| repo::actions::request_unsend(conn, send, now_ms()))
        .await
        .unwrap();
    run(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "cancelled");
    assert!(untold(&ctx).await.is_empty());
}

/// A server that checks the recipients only once it lets the message go.
#[tokio::test]
async fn a_message_refused_at_its_release_is_a_draft_again_or_names_the_others() {
    for (refused, all) in [(everyone(), true), (boss_alone(), false)] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            max_delayed_send: 30 * 86_400,
            ..refusing(Vec::new())
        })
        .await;
        let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
        run(&ctx, &config, &mock).await;
        assert_eq!(mock.places.lock().unwrap()["E1"], waiting());
        {
            let mut submissions = mock.submissions.lock().unwrap();
            submissions[0]["undoStatus"] = json!("final");
            submissions[0]["deliveryStatus"] = [ALICE, BOSS]
                .into_iter()
                .map(|email| {
                    let status = match refused.iter().find(|(refused, _)| *refused == email) {
                        Some((_, reply)) => json!({"delivered": "no", "smtpReply": reply}),
                        None => json!({"delivered": "yes", "smtpReply": "250 2.1.5 OK"}),
                    };
                    (email.to_owned(), status)
                })
                .collect::<serde_json::Map<_, _>>()
                .into();
        }
        crate::jmap::held::reconcile(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        if all {
            is_a_draft_again(&ctx, &mock, draft, send).await;
        } else {
            assert_eq!(action(&ctx, send).await.0, "done");
            went_to_alice_alone(&ctx, draft).await;
        }
        mock.task.abort();
    }
}

/// A mailbox shared with the user, from which they may send.
#[tokio::test]
async fn a_send_from_a_shared_mailbox_reads_whom_the_server_refused() {
    for (refused, all) in [(everyone(), true), (boss_alone(), false)] {
        let (_dir, ctx, mut config, mock, draft) = with_draft(MockJmap {
            shared: true,
            ..refusing(refused)
        })
        .await;
        config.settings.connection.oauth_login_email = Some("reader@mail.example".into());
        let send = send_now(&ctx, draft).await;
        run(&ctx, &config, &mock).await;
        let looks = mock.calls("EmailSubmission/get");
        assert!(looks.iter().all(|look| look["accountId"] == "mail-account"));
        if all {
            is_a_draft_again(&ctx, &mock, draft, send).await;
        } else {
            went_to_alice_alone(&ctx, draft).await;
        }
        mock.task.abort();
    }
}
