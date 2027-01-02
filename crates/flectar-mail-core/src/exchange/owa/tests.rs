use super::*;
use crate::graph::test_server::{MockGraph, Request, Response, endpoint};
use settings::Limits;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Gives out sessions of the stand-in server, and notes what was rejected.
struct Page {
    session: Session,
    rejected: Mutex<Vec<Option<String>>>,
    admitted: AtomicBool,
    trial: bool,
    dir: tempfile::TempDir,
    file: PathBuf,
}

#[async_trait::async_trait]
impl SignIn for Page {
    async fn session(&self, rejected: Option<&str>) -> Result<Session> {
        let mut seen = self.rejected.lock().unwrap();
        seen.push(rejected.map(str::to_owned));
        Ok(self.session.clone())
    }

    fn admitted(&self, _: &Session) -> bool {
        self.admitted.load(Ordering::SeqCst)
    }

    fn admit(&self, _: &Session) {
        self.admitted.store(true, Ordering::SeqCst);
    }

    fn trial(&self) -> Option<&Path> {
        self.trial.then_some(self.file.as_path())
    }
}

/// A client whose mailbox is known to be open.
async fn client(answers: Vec<Response>) -> (Client, MockGraph, Arc<Page>) {
    client_of(answers, true, false).await
}

async fn client_of(
    answers: Vec<Response>,
    admitted: bool,
    trial: bool,
) -> (Client, MockGraph, Arc<Page>) {
    let server = MockGraph::start(answers).await;
    let dir = tempfile::tempdir().unwrap();
    let page = Arc::new(Page {
        session: Session {
            origin: endpoint(&server.token).unwrap(),
            token: server.token.clone(),
            anchor: Some("PUID:1@tenant".into()),
        },
        rejected: Mutex::default(),
        admitted: admitted.into(),
        trial,
        file: dir.path().join(settings::TRIAL_FILE),
        dir,
    });
    (Client::new(Owner::App, page.clone()), server, page)
}

fn answer(messages: Value) -> Response {
    Response::json(json!({ "Body": { "ResponseMessages": { "Items": messages } } }))
}

fn success(mut message: Value) -> Value {
    message["ResponseClass"] = "Success".into();
    message["ResponseCode"] = "NoError".into();
    message
}

fn failure(code: &str) -> Value {
    json!({ "ResponseClass": "Error", "ResponseCode": code, "MessageText": "words", "Items": null })
}

fn folder(id: &str, parent: &str, name: &str, class: &str, known: Option<&str>) -> Value {
    json!({
        "__type": "Folder:#Exchange", "FolderId": { "Id": id }, "ParentFolderId": { "Id": parent },
        "DisplayName": name, "FolderClass": class, "DistinguishedFolderId": known, "UnreadCount": 3,
    })
}

fn body(request: &Request) -> &Value {
    &request.body["Body"]
}

#[test]
fn tokens_go_only_to_outlook_on_the_web() {
    let session = |origin: &str| Session::new(origin, "secret".into(), None);
    for origin in [
        "https://outlook.office.com",
        "https://outlook.cloud.microsoft/mail/",
    ] {
        let session = session(origin).unwrap();
        assert!(!format!("{session:?}").contains("secret"));
        assert!(!session.origin.ends_with('/'));
    }
    for origin in [
        "http://outlook.office.com",
        "https://outlook.office.com.example.com",
        "https://outlook.office.com:8443",
        "https://user@outlook.office.com",
        "https://example.com",
        "",
    ] {
        assert!(session(origin).is_err(), "{origin}");
    }
}

/// The settings of a mailbox, with `more` beside its address.
fn configured(more: Value) -> Response {
    let mut answer = json!({ "SessionSettings": {
        "UserDisplayName": "Ana", "UserEmailAddress": "Ana@example.com",
    } });
    let members = more.as_object().unwrap().clone();
    answer.as_object_mut().unwrap().extend(members);
    Response::json(answer)
}

fn empty_folder_list() -> Response {
    let root = json!({ "Folders": [], "IncludesLastItemInRange": true });
    answer(json!([success(json!({ "RootFolder": root }))]))
}

/// What a mailbox's requests were for, and how the first of them ended.
async fn first_request(answers: Vec<Response>, trial: bool) -> (Vec<String>, Result<Vec<u8>>) {
    let (client, mut server, _) = client_of(answers, false, trial).await;
    let first = client.call("FindFolder", json!({}), ITEMS_LIMIT).await;
    let asked = server.finish().await.into_iter().map(|request| {
        let action = request.path.split("action=").nth(1).unwrap();
        action.split('&').next().unwrap().to_owned()
    });
    (asked.collect(), first)
}

/// Nothing is asked of a mailbox before its settings left it open, and
/// nobody can tell that of one yet.
#[tokio::test]
async fn a_mailbox_whose_limits_nobody_can_tell_stays_closed() {
    const SETTINGS: &str = "GetOwaUserConfiguration";
    let (asked, first) = first_request(vec![configured(json!({}))], false).await;
    assert_eq!(asked, [SETTINGS]);
    let error = first.unwrap_err().to_string();
    assert!(error.contains("can't tell whether"), "{error}");
    // One for a trial opens it.
    let all = || configured(json!({ "PolicySettings": { "PrintEnabled": true } }));
    let answers = vec![configured(json!({})), all(), empty_folder_list()];
    let (asked, first) = first_request(answers, true).await;
    first.unwrap();
    assert_eq!(asked, [SETTINGS, SETTINGS, "FindFolder"]);
}

#[tokio::test]
async fn a_limited_mailbox_stays_closed_in_a_trial_too() {
    let limited = || configured(json!({ "Policy": { "ConditionalAccessPolicy": "ReadOnly" } }));
    let open = || configured(json!({}));
    for (answers, trial) in [
        (vec![limited()], false),
        (vec![limited(), open()], true),
        // Only the second answer says so.
        (vec![open(), limited()], true),
    ] {
        let expected = answers.len();
        let (asked, first) = first_request(answers, trial).await;
        assert_eq!(asked.len(), expected, "{asked:?}");
        let error = first.unwrap_err().to_string();
        assert!(error.contains("Your organization limits"), "{error}");
    }
}

/// What a trial finds out is in its file, also that an answer didn't come, and
/// any other build writes none.
#[tokio::test]
async fn a_trial_writes_down_what_both_answers_say_of_limits() {
    let first = || configured(json!({ "Policy": { "PrintEnabled": true } }));
    let all = || configured(json!({ "Policy": { "DownloadEnabled": false } }));
    let refused = || Response {
        status: 500,
        body: json!({ "Body": { "ExceptionName": "ErrorInvalidRequest" } }),
    };
    for (answers, trial, opens, said) in [
        (vec![first()], false, false, None),
        (
            vec![first(), all(), empty_folder_list()],
            true,
            true,
            Some("Policy.DownloadEnabled = false"),
        ),
        // There may be a limit in what didn't come.
        (vec![first(), refused()], true, false, Some("no answer (")),
        (vec![refused()], true, false, Some("not asked for")),
    ] {
        let (client, mut server, page) = client_of(answers, false, trial).await;
        let answer = client.call("FindFolder", json!({}), ITEMS_LIMIT).await;
        assert_eq!(answer.is_ok(), opens, "{answer:?}");
        server.finish().await;
        let Some(said) = said else {
            assert_eq!(std::fs::read_dir(page.dir.path()).unwrap().count(), 0);
            continue;
        };
        let text = std::fs::read_to_string(&page.file).unwrap();
        let first = text.contains("Policy.PrintEnabled = true");
        assert_eq!(first, said != "not asked for", "{text}");
        assert!(text.contains(said), "{text}");
        assert!(!text.to_lowercase().contains("ana"), "{text}");
    }
}

/// Settings that aren't understood open nothing either.
#[tokio::test]
async fn settings_that_are_not_understood_open_nothing() {
    for answer in [json!({}), json!({ "SessionSettings": null }), json!([])] {
        let answers = vec![Response::json(answer), configured(json!({}))];
        let (asked, first) = first_request(answers, true).await;
        assert_eq!(asked.len(), 2);
        assert!(matches!(first, Err(CoreError::Exchange(_))), "{first:?}");
    }
}

/// They are read once for each token.
#[tokio::test]
async fn the_settings_are_read_once_for_a_token() {
    let answers = vec![
        configured(json!({})),
        configured(json!({})),
        empty_folder_list(),
        empty_folder_list(),
    ];
    let (client, mut server, _) = client_of(answers, false, true).await;
    for _ in 0..2 {
        client
            .call("FindFolder", json!({}), ITEMS_LIMIT)
            .await
            .unwrap();
    }
    assert_eq!(server.finish().await.len(), 4);
}

#[test]
fn a_limit_is_known_by_its_name() {
    let limits = |value: Value| {
        let answer = json!({ "SessionSettings": { "UserEmailAddress": "no address" }, "A": value });
        let settings = Settings::read(answer.to_string().as_bytes()).unwrap();
        assert_eq!(settings.address, None);
        settings.limits
    };
    for (name, value) in [
        ("OfflineEnabledWeb", json!(false)),
        ("OfflineEnabled", json!("Off")),
        ("DirectFileAccessOnPrivateComputersEnabled", json!(false)),
        ("Conditional_Access-Policy", json!("ReadOnly")),
    ] {
        assert_eq!(limits(json!({ name: value })), Limits::Limited, "{name}");
    }
    for (name, value) in [
        ("OfflineEnabledWeb", json!(true)),
        ("OfflineEnabledWeb", json!(null)),
        ("DirectFileAccessOnPublicComputersEnabled", json!(false)),
        ("AttachmentsOfflineEnabledWin", json!(false)),
    ] {
        assert_eq!(limits(json!({ name: value })), Limits::CantTell, "{name}");
    }
    for off in [
        json!("Off"),
        json!("none"),
        json!(0),
        json!(false),
        json!(null),
        json!(""),
    ] {
        let limits = limits(json!({ "ConditionalAccessPolicy": off }));
        assert_eq!(limits, Limits::CantTell, "{off}");
    }
    for on in [
        json!("ReadOnly"),
        json!("ReadOnlyPlusAttachmentsBlocked"),
        json!("a word of tomorrow"),
        json!(1),
        json!(true),
        json!(["ReadOnly"]),
        json!({ "Mode": 2 }),
    ] {
        let limits = limits(json!([{ "IsConditionalAccessOn": on }]));
        assert_eq!(limits, Limits::Limited, "{on}");
    }
    let settings = |limits| Settings {
        address: None,
        limits,
        partial: false,
    };
    assert!(settings(Limits::Free).admit(false).is_ok());
    assert!(settings(Limits::CantTell).admit(false).is_err());
    assert!(settings(Limits::Limited).admit(true).is_err());
}

/// A mailbox is free only once all three limits are there and leave the way
/// open. One that is missing never counts as open.
#[test]
fn a_mailbox_is_free_only_when_all_three_limits_say_so() {
    let open = settings::Said {
        any_computer: Some(true),
        offline: Some(true),
        files: Some(true),
    };
    assert_eq!(open.limits(), Limits::Free);
    let each = |value| {
        [
            settings::Said {
                any_computer: value,
                ..open
            },
            settings::Said {
                offline: value,
                ..open
            },
            settings::Said {
                files: value,
                ..open
            },
        ]
    };
    for missing in each(None) {
        assert_eq!(missing.limits(), Limits::CantTell, "{missing:?}");
    }
    for closed in each(Some(false)) {
        assert_eq!(closed.limits(), Limits::Limited, "{closed:?}");
    }
    // And no answer says it yet, whatever it holds.
    let all = json!({
        "SessionSettings": {}, "ConditionalAccessPolicy": "Off", "OfflineEnabledWeb": true,
        "DirectFileAccessOnPrivateComputersEnabled": true,
    });
    let settings = Settings::read(all.to_string().as_bytes()).unwrap();
    assert_eq!(settings.limits, Limits::CantTell);
}

/// What the file of a trial gets names nobody.
#[test]
fn a_trial_notes_the_fields_about_limits_and_no_one() {
    let answer = json!({
        "SessionSettings": { "UserEmailAddress": "ana@example.com", "UserDisplayName": "Ana" },
        "AttachmentPolicy": {
            "DownloadEnabled": false, "Mode": "ReadOnly", "PolicyName": "Ana's rule",
            "AllowedTypes": [".ana"], "ana@example.com": 3, "Empty": "", "Level": 99,
        },
        "SharedAccess": { "Ana": { "Enabled": true }, "ManagerNumber": 4930123456u64, "Mode": -1 },
    });
    let mut fields = settings::about_limits(answer.to_string().as_bytes());
    fields.sort();
    assert_eq!(
        fields,
        [
            "AttachmentPolicy.? = 3",
            "AttachmentPolicy.? = an empty text",
            "AttachmentPolicy.AllowedTypes = a list of 1",
            "AttachmentPolicy.AllowedTypes = another text",
            "AttachmentPolicy.DownloadEnabled = false",
            "AttachmentPolicy.Level = 99",
            "AttachmentPolicy.Mode = ReadOnly",
            "AttachmentPolicy.PolicyName = another text",
            "SharedAccess.?.Enabled = true",
            "SharedAccess.ManagerNumber = another number",
            "SharedAccess.Mode = another number",
        ]
    );
}

#[test]
fn a_build_opens_nothing_it_can_t_tell_of_by_itself() {
    assert!(!settings::trial());
}

#[test]
fn types_come_first() {
    let ids = json!([typed("ItemId", json!({ "Id": "x\"", "A": 1 })), true]);
    let text = envelope("GetItem", json!({ "A": ids }));
    assert!(serde_json::from_str::<Value>(&text).is_ok(), "{text}");
    assert!(
        text.starts_with(r#"{"__type":"GetItemJsonRequest:#Exchange""#),
        "{text}"
    );
    assert!(
        text.contains(r#""Body":{"__type":"GetItemRequest:#Exchange""#),
        "{text}"
    );
    assert!(
        text.contains(r#"{"__type":"ItemId:#Exchange","A":1,"Id":"x\""}"#),
        "{text}"
    );
}

#[tokio::test]
async fn reads_every_page_of_the_folders() {
    let mut hidden = folder("h", "in", "Hidden", "IPF.Note", None);
    hidden["ExtendedProperty"] =
        json!([{ "ExtendedFieldURI": { "PropertyTag": "0x10f4" }, "Value": "True" }]);
    let page = |folders: Value, last: bool| {
        answer(json!([success(json!({
            "RootFolder": { "Folders": folders, "IncludesLastItemInRange": last }
        }))]))
    };
    let (client, mut server, _) = client(vec![
        page(
            json!([
                folder("in", "root", "Posteingang", "IPF.Note", Some("inbox")),
                hidden
            ]),
            false,
        ),
        page(
            json!([
                folder(
                    "cal",
                    "root",
                    "Kalender",
                    "IPF.Appointment",
                    Some("calendar")
                ),
                folder("x", "root", "Notes", "IPF.Notebook", None),
                folder("p", "root", "Projekte", "", None),
            ]),
            true,
        ),
    ])
    .await;
    let tree = client.folders().await.unwrap();
    let seen: Vec<_> = tree
        .folders
        .iter()
        .map(|f| (f.ews_id.as_str(), f.mail, f.hidden))
        .collect();
    assert_eq!(
        seen,
        [
            ("in", true, false),
            ("h", true, true),
            ("cal", false, false),
            ("x", false, false),
            ("p", true, false)
        ]
    );
    assert_eq!(tree.known["inbox"], "in");
    assert_eq!(tree.known["msgfolderroot"], "root");
    assert_eq!(tree.unread["in"], 3);
    let requests = server.finish().await;
    assert_eq!(body(&requests[1])["Paging"]["Offset"], 2);
    assert!(
        requests[0]
            .path
            .contains("/owa/service.svc?action=FindFolder")
    );
    let headers = requests[0].headers.to_ascii_lowercase();
    assert!(headers.contains("x-anchormailbox: puid:1@tenant"));
    assert!(headers.contains("immutableid"));
}

#[tokio::test]
async fn an_unfinished_folder_list_is_an_error() {
    for root in [
        json!({ "Folders": [], "IncludesLastItemInRange": false }),
        json!({ "Folders": [] }),
        json!({ "Folders": [], "IncludesLastItemInRange": true }),
        json!({}),
    ] {
        let (client, _server, _) = client(vec![answer(json!([success(
            json!({ "RootFolder": root })
        )]))])
        .await;
        assert!(matches!(
            client.folders().await,
            Err(CoreError::Exchange(_))
        ));
    }
}

#[tokio::test]
async fn reads_the_changes_of_a_folder() {
    let changes = json!([
        { "ChangeType": "Create", "Item": { "__type": "Message:#Exchange", "ItemId": { "Id": "a" }, "DateTimeReceived": "2026-12-01T10:00:00Z" } },
        { "ChangeType": "Update", "Item": { "__type": "MeetingRequest:#Exchange", "ItemId": { "Id": "b" } } },
        { "ChangeType": "Create", "Item": { "__type": "Contact:#Exchange", "ItemId": { "Id": "c" } } },
        { "ChangeType": "ReadFlagChange", "ItemId": { "Id": "d" }, "IsRead": true },
        { "ChangeType": "ReadFlagChange", "ItemId": { "Id": "u" } },
        { "ChangeType": "Delete", "ItemId": { "Id": "e" } },
    ]);
    let (client, mut server, _) = client(vec![
        answer(json!([success(json!({
            // Only the last page says whether it is.
            "SyncState": "s2", "Changes": { "Changes": changes }
        }))])),
        answer(json!([failure("ErrorInvalidSyncStateData")])),
    ])
    .await;
    let page = client
        .item_changes("in", Some("s1"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((page.state.as_str(), page.last), ("s2", false));
    assert_eq!(
        page.changes,
        [
            ItemChange::Created {
                id: "a".into(),
                kind: ItemKind::Message,
                received_ms: Some(1_796_119_200_000)
            },
            ItemChange::Updated {
                id: "b".into(),
                kind: ItemKind::Message,
                received_ms: None
            },
            ItemChange::Created {
                id: "c".into(),
                kind: ItemKind::Other,
                received_ms: None
            },
            ItemChange::ReadChanged {
                id: "d".into(),
                read: true
            },
            ItemChange::ReadChanged {
                id: "u".into(),
                read: false
            },
            ItemChange::Deleted { id: "e".into() },
        ]
    );
    let problem = client.item_changes("in", None).await.unwrap().unwrap_err();
    assert_eq!(problem.code(), "ErrorInvalidSyncStateData");
    let requests = server.finish().await;
    assert_eq!(body(&requests[0])["SyncState"], "s1");
    assert_eq!(body(&requests[1]).get("SyncState"), None);
}

#[tokio::test]
async fn changes_it_does_not_understand_are_an_error() {
    for message in [
        json!({ "SyncState": "s", "IncludesLastItemInRange": true, "Changes": { "Changes": [{ "ChangeType": "New", "ItemId": { "Id": "a" } }] } }),
        json!({ "SyncState": "s", "IncludesLastItemInRange": true, "Changes": { "Changes": [{ "ChangeType": "Delete" }] } }),
        json!({ "SyncState": "s", "IncludesLastItemInRange": true, "Changes": "none" }),
        json!({ "SyncState": "s", "Changes": null }),
        json!({ "IncludesLastItemInRange": true }),
    ] {
        let (client, _server, _) = client(vec![answer(json!([success(message)]))]).await;
        let result = client.item_changes("in", Some("s")).await;
        assert!(matches!(result, Err(CoreError::Exchange(_))), "{result:?}");
    }
}

#[tokio::test]
async fn reads_items_and_the_problem_of_one() {
    let good = json!({
        "__type": "Message:#Exchange", "ItemId": { "Id": "a", "ChangeKey": "k" }, "ParentFolderId": { "Id": "in" },
        "Subject": "Grüße", "Size": 1234, "IsRead": true, "IsDraft": true, "HasAttachments": true, "Importance": "High",
        "Flag": { "FlagStatus": "Flagged" }, "InternetMessageId": "<a@example.com>",
        "From": { "Mailbox": { "Name": "Ana", "EmailAddress": "ana@example.com", "RoutingType": "SMTP" } },
        "ToRecipients": [
            { "Name": "Bob", "EmailAddress": "bob@example.com", "RoutingType": "SMTP" },
            { "Name": "Eva", "EmailAddress": "/O=ORG/CN=EVA", "RoutingType": "EX", "SmtpEmailAddress": "eva@example.com" },
            { "Name": "Gone", "EmailAddress": "/O=ORG/CN=GONE", "RoutingType": "EX" },
        ],
        "ExtendedProperty": [
            { "ExtendedFieldURI": { "PropertyTag": "0x7d" }, "Value": "Message-ID: <a@example.com>\r\nList-Id: x\r\n\r\n" },
            { "ExtendedFieldURI": { "PropertyTag": "0xe07" }, "Value": "257" },
        ],
    });
    let (client, _server, _) = client(vec![answer(json!([
        success(json!({ "Items": [good] })),
        failure("ErrorItemNotFound")
    ]))])
    .await;
    let mut items = client
        .items(ItemKind::Message, &["a".into(), "b".into()])
        .await
        .unwrap();
    assert_eq!(
        items.pop().unwrap().unwrap_err().code(),
        "ErrorItemNotFound"
    );
    let item = items.pop().unwrap().unwrap();
    assert_eq!(item.subject.as_deref(), Some("Grüße"));
    assert_eq!(item.graph_draft_key.as_deref(), Some("k"));
    assert!(item.is_read && item.flagged() && item.has_attachments);
    assert_eq!(item.from.as_ref().unwrap().email, "ana@example.com");
    let to: Vec<_> = item.to.iter().map(|a| a.email.as_str()).collect();
    assert_eq!(to, ["bob@example.com", "eva@example.com"]);
    assert!(!item.receipt_answered());
    assert_eq!(item.headers().message_id.as_deref(), Some("a@example.com"));
}

#[tokio::test]
async fn fewer_answers_than_items_are_an_error() {
    let (client, _server, _) = client(vec![answer(json!([failure("ErrorItemNotFound")]))]).await;
    let ids = ["a".to_owned(), "b".to_owned()];
    assert!(client.items(ItemKind::Message, &ids).await.is_err());
}

#[tokio::test]
async fn reads_the_mime_content() {
    let raw = b"Subject: x\r\n\r\n\xff body";
    let (client, _server, _) = client(vec![
        answer(json!([success(
            json!({ "Items": [{ "MimeContent": { "Value": BASE64.encode(raw) } }] })
        )])),
        answer(json!([failure("ErrorItemNotFound")])),
        answer(json!([success(json!({ "Items": [{}] }))])),
        answer(json!([success(
            json!({ "Items": [{ "MimeContent": { "Value": "%" } }] })
        )])),
    ])
    .await;
    assert_eq!(client.mime("a").await.unwrap().unwrap(), raw);
    assert_eq!(
        client.mime("a").await.unwrap().unwrap_err().code(),
        "ErrorItemNotFound"
    );
    assert!(client.mime("a").await.unwrap().is_err());
    assert!(client.mime("a").await.unwrap().is_err());
}

#[tokio::test]
async fn a_rejected_token_is_replaced_once() {
    let status = |status| Response {
        status,
        body: json!({}),
    };
    let done = answer(json!([failure("ErrorItemNotFound")]));
    let (first, _server, page) = client(vec![status(440), done]).await;
    assert!(first.mime("a").await.unwrap().is_err());
    let token = page.session.token.clone();
    assert_eq!(*page.rejected.lock().unwrap(), [None, Some(token)]);

    // A redirect leads to the sign-in page and isn't followed.
    let (second, _server, _) = client(vec![status(302), status(401)]).await;
    assert!(matches!(
        second.mime("a").await,
        Err(CoreError::NeedsReauth)
    ));
}

#[tokio::test]
async fn waits_when_told_to_and_keeps_words_out_of_errors() {
    let (client, _server, _) = client(vec![
        Response {
            status: 429,
            body: json!({}),
        },
        Response {
            status: 500,
            body: json!({ "Body": { "ExceptionName": "OwaSerializationException", "FaultMessage": "ana@example.com" } }),
        },
        Response {
            status: 500,
            body: "<html>ana@example.com</html>".into(),
        },
    ])
    .await;
    let Err(CoreError::RateLimited { retry_after, .. }) = client.mime("a").await else {
        panic!("no limit");
    };
    assert_eq!(retry_after, Some(std::time::Duration::from_secs(37)));
    let turned_down = client.mime("a").await.unwrap_err().to_string();
    assert!(
        turned_down.contains("OwaSerializationException"),
        "{turned_down}"
    );
    assert!(!turned_down.contains("ana@"), "{turned_down}");
    assert!(
        !client
            .mime("a")
            .await
            .unwrap_err()
            .to_string()
            .contains("ana@")
    );
}

/// Reads a real mailbox and prints counts only. It needs the token of a page
/// that is signed in, in `FLECTAR_OWA_TOKEN`, with `FLECTAR_OWA_ORIGIN` and
/// `FLECTAR_OWA_ANCHOR`.
#[tokio::test]
#[ignore = "reads a real mailbox"]
async fn live_read_only() {
    let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let token = var("FLECTAR_OWA_TOKEN").expect("a token");
    let origin = var("FLECTAR_OWA_ORIGIN").expect("an origin");
    let dir = tempfile::tempdir().unwrap();
    let page = Page {
        session: Session::new(&origin, token, var("FLECTAR_OWA_ANCHOR")).unwrap(),
        rejected: Mutex::default(),
        admitted: false.into(),
        trial: true,
        file: dir.path().join(settings::TRIAL_FILE),
        dir,
    };
    let client = Client::new(Owner::App, Arc::new(page));
    let tree = client.folders().await.unwrap();
    let mail = tree.folders.iter().filter(|f| f.mail && !f.hidden).count();
    let mut known: Vec<_> = tree.known.keys().map(String::as_str).collect();
    known.sort_unstable();
    println!(
        "folders {}, with mail {mail}, known {known:?}",
        tree.folders.len()
    );

    let inbox = &tree.known["inbox"];
    let (mut state, mut changes) = (None, Vec::new());
    loop {
        let page = client
            .item_changes(inbox, state.as_deref())
            .await
            .unwrap()
            .unwrap();
        state = Some(page.state);
        changes.extend(page.changes);
        if page.last {
            break;
        }
    }
    let again = client
        .item_changes(inbox, state.as_deref())
        .await
        .unwrap()
        .unwrap();
    println!(
        "inbox {} changes, then {}",
        changes.len(),
        again.changes.len()
    );
    let ids: Vec<_> = changes
        .iter()
        .filter_map(|change| match change {
            ItemChange::Created {
                id,
                kind: ItemKind::Message,
                ..
            } => Some(id.clone()),
            _ => None,
        })
        .take(super::super::mail::BATCH)
        .collect();
    let items: Vec<_> = client.items(ItemKind::Message, &ids).await.unwrap();
    let items: Vec<_> = items.into_iter().map(|item| item.unwrap()).collect();
    println!(
        "items {}, with sender {}, date {}, delivery headers {}, flags {}, message id {}",
        items.len(),
        items.iter().filter(|i| i.from.is_some()).count(),
        items.iter().filter(|i| i.received_ms.is_some()).count(),
        items
            .iter()
            .filter(|i| i.transport_headers.is_some())
            .count(),
        items.iter().filter(|i| i.message_flags.is_some()).count(),
        items
            .iter()
            .filter(|i| i.headers().message_id.is_some())
            .count(),
    );
    for id in ids.iter().take(3) {
        let mime = client.mime(id).await.unwrap().unwrap();
        println!(
            "message of {} bytes, parsed {}",
            mime.len(),
            crate::mime::parse_header_block(&mime).is_ok()
        );
    }
}

#[tokio::test]
async fn changes_need_leave() {
    let (client, _server, _) = client(vec![]).await;
    let read = [("a".to_owned(), crate::exchange::changes::Marks::READ)];
    assert!(matches!(
        client.mark_items(&read).await,
        Err(CoreError::ExchangeRefused(_))
    ));
    let moved = client.move_items(&["a".into()], "in").await;
    assert!(matches!(moved, Err(CoreError::ExchangeRefused(_))));
}

#[tokio::test]
async fn unread_mail_that_came_later_is_left_out() {
    let item =
        |id: &str, received: &str| json!({ "ItemId": { "Id": id }, "DateTimeReceived": received });
    let page = |items: Value, last: bool| {
        let mut root = json!({ "Items": items });
        if last {
            root["IncludesLastItemInRange"] = true.into();
        }
        answer(json!([success(json!({ "RootFolder": root }))]))
    };
    let (client, mut server, _) = client(vec![
        page(json!([item("new", "2026-12-03T10:00:00Z")]), false),
        page(json!([item("old", "2026-12-01T10:00:00Z")]), true),
    ])
    .await;
    let before = crate::exchange::mail::date_ms("2026-12-02T00:00:00Z").unwrap();
    let ids = client
        .unread_before("in", before, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ids, ["old"]);
    let requests = server.finish().await;
    assert_eq!(body(&requests[1])["Paging"]["Offset"], 200);
}
