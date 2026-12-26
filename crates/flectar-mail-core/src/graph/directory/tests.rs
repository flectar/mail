use super::*;
use crate::{
    accounts::credentials::DevelopmentFileCredentialStore,
    carddav::vcard,
    config::Paths,
    db::testutil,
    graph::test_server::{MockGraph, Response, grant},
    models::{MailProtocol, PERSONAL_MICROSOFT_TENANT},
};
use serde_json::{Value, json};

fn response(status: u16) -> Response {
    Response {
        status,
        body: json!({"error":{"message":"private result"}}),
    }
}

async fn fixture(replies: Vec<Response>) -> (tempfile::TempDir, Core, MockGraph) {
    let dir = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(dir.path()), credentials)
        .await
        .unwrap();
    core.db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute(
                "UPDATE accounts SET provider='microsoft', auth_kind='oauth2',
                     mail_protocol='graph', username=email",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let graph = MockGraph::start(replies).await;
    let refresh = vcard::new_uid();
    core.tokens
        .store_initial(
            1,
            "mail-token".into(),
            Some(3600),
            Some(refresh.clone()),
            "oauth-client".into(),
            None,
        )
        .await
        .unwrap();
    grant(&refresh, "", None);
    grant(&refresh, MS_DIRECTORY_SCOPE, Some(&graph.token));
    (dir, core, graph)
}

async fn enable(core: &Core) {
    core.set_company_directory(1, true, |_| panic!("already consented"))
        .await
        .unwrap();
}

#[test]
fn only_signed_in_work_or_school_mailboxes_are_eligible() {
    let c = testutil::conn();
    testutil::seed_account(&c);
    assert!(eligible(&c, 1).is_err());
    c.execute(
        "UPDATE accounts SET provider='microsoft',auth_kind='oauth2'",
        [],
    )
    .unwrap();
    let mut a = eligible(&c, 1).unwrap();
    assert_eq!(a.mail_protocol, MailProtocol::Imap);
    assert!(!a.settings.company_directory);
    a.mail_protocol = MailProtocol::Graph;
    assert!(a.can_search_company_directory());
    a.settings.connection.oauth_login_email = Some("owner@test.dev".into());
    assert!(!a.can_search_company_directory());
    a.settings.connection.oauth_login_email = None;
    a.email = "me@outlook.com".into();
    assert!(!a.can_search_company_directory());
    a.email = "corp@custom.test".into();
    a.settings.microsoft_tenant = Some(PERSONAL_MICROSOFT_TENANT.into());
    assert!(!a.can_search_company_directory());
    a.settings.microsoft_tenant = Some("work".into());
    a.settings.company_directory = true;
    repo::accounts::set_settings(&c, 1, &a.settings).unwrap();
    repo::accounts::set_microsoft_tenant(&c, 1, Some("new tenant")).unwrap();
    assert!(!eligible(&c, 1).unwrap().settings.company_directory);
}

#[test]
fn only_a_single_bounded_search_term_is_sent_as_an_odata_literal() {
    for s in [
        "",
        " a ",
        "fred;alice",
        "Fred <x@test.dev>",
        "x, y",
        "\"part of a quoted address",
        "ab\u{202e}c",
        "x\r\ny",
        &"a".repeat(129),
    ] {
        assert!(!searchable(s));
    }
    assert!(searchable("李明"));
    let url = search_url(" O'Neil & 李+#% ").unwrap();
    assert_eq!(url.path(), "/v1.0/users");
    let pairs = url.query_pairs().collect::<HashMap<_, _>>();
    assert_eq!(pairs.len(), 3);
    assert_eq!(pairs["$top"], "20");
    assert_eq!(
        pairs["$filter"],
        "startswith(displayName,'O''Neil & 李+#%') or startswith(givenName,'O''Neil & 李+#%') or startswith(surname,'O''Neil & 李+#%') or startswith(mail,'O''Neil & 李+#%')"
    );
    assert!(!url.as_str().contains('#'));
}

#[tokio::test]
async fn explicit_probe_then_lookup_never_imports_or_uses_mail_token() {
    let (_dir, core, mut graph) = fixture(vec![
        Response::json(json!({"value":[{"id":"me"}]})),
        Response::json(json!({"value":[
            {
                "id": "a", "mail": "ada@test.dev", "displayName": "Ada\r\n Lovelace",
                "givenName": "Ada", "surname": "Lovelace\r\n",
                "jobTitle": "Analyst", "department": "Math"
            },
            {"id":"b","mail":"ADA@test.dev"},
            {"id":"c","mail":null,"userPrincipalName":"login@test.dev"},
            {"id":"d","mail":"x@test.dev\r\nBcc: other@test.dev"},
            {"id":"../unsafe","mail":"bob@test.dev","jobTitle":null}
        ],"@odata.nextLink":"https://other.invalid/private"})),
        Response::json(json!({"responses":[
            {"status":200,"id":"0","body":"-_8"},
            {"status":200,"id":"1","body":"aGVsbG8="},
            {"status":200,"id":"0","body":"aGVsbG8="}
        ]})),
    ])
    .await;
    assert!(core.search_company_directory(1, "ada").await.is_err());
    enable(&core).await;
    let matches = core.search_company_directory(1, "ad").await.unwrap();
    assert!(matches.more);
    assert_eq!(matches.people.len(), 2);
    assert_eq!(matches.people[0].name, "Ada Lovelace");
    let ada = &matches.people[0];
    assert_eq!((&*ada.given, &*ada.surname), ("Ada", "Lovelace"));
    assert_eq!(matches.people[1].given, "");
    assert_eq!(matches.people[0].department, "Math");
    assert_eq!(matches.people[0].job_title, "Analyst");
    assert_eq!(matches.people[1].job_title, "");
    let photos = core.company_directory_photos(&matches).await.unwrap();
    assert_eq!(photos, vec![(0, vec![251, 255])]);
    let reqs = graph.finish().await;
    assert_eq!(reqs.len(), 3);
    assert!(reqs[0].path.starts_with("/v1.0/users?"));
    assert!(!reqs[0].path.contains("filter"));
    assert!(reqs[1].path.contains("startswith"));
    assert_eq!(reqs[2].path, "/v1.0/$batch");
    assert_eq!(
        reqs[2].body["requests"],
        json!([{"id":"0","method":"GET","url":"/users/a/photos/48x48/$value"}])
    );
    assert!(
        reqs.iter()
            .all(|r| r.headers.contains(&format!("Bearer {}", graph.token)))
    );
    assert_eq!(core.tokens.graph_mail_token(1).await.unwrap(), "mail-token");
    assert!(
        core.list_contacts("ada".into(), Some(1), 10)
            .await
            .unwrap()
            .is_empty()
    );
    core.set_company_directory(1, false, |_| panic!())
        .await
        .unwrap();
    assert!(core.search_company_directory(1, "ada").await.is_err());
    assert!(core.company_directory_photos(&matches).await.is_err());
}

#[tokio::test]
async fn refusal_does_not_save_consent_or_expose_private_details() {
    let (_dir, core, mut graph) = fixture(vec![response(403)]).await;
    let result = core.set_company_directory(1, true, |_| panic!()).await;
    assert!(matches!(result, Err(CoreError::Auth(_))));
    assert!(!result.unwrap_err().to_string().contains("private result"));
    assert!(core.directory_owner(1).await.is_err());
    assert_eq!(graph.finish().await.len(), 1);
}

#[tokio::test]
async fn invalid_token_is_refreshed_once_and_throttling_is_shared() {
    let (_dir, core, mut graph) = fixture(vec![
        Response::json(json!({"value":[]})),
        response(401),
        response(429),
    ])
    .await;
    enable(&core).await;
    for query in ["foo", "bar"] {
        assert!(matches!(
            core.search_company_directory(1, query).await,
            Err(CoreError::RateLimited { .. })
        ));
    }
    let reqs = graph.finish().await;
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[1].path, reqs[2].path);
    assert!(reqs[1].path.contains("foo"));
}

#[tokio::test]
async fn batch_limits_are_per_request_and_missing_photos_are_harmless() {
    let (_dir, core, mut graph) = fixture(vec![
        Response::json(json!({"value":[]})),
        Response::json(json!({"value":[
            {"id":"a","mail":"a@test.dev"},
            {"id":"b","mail":"b@test.dev"}
        ]})),
        Response::json(json!({"responses":[
            {"status":429,"id":"1","headers":{"Retry-After":"83"}},
            {"status":404,"id":"0","body":Value::Null}
        ]})),
    ])
    .await;
    enable(&core).await;
    let matches = core.search_company_directory(1, "aa").await.unwrap();
    assert!(
        core.company_directory_photos(&matches)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        core.search_company_directory(1, "bb").await,
        Err(CoreError::RateLimited { retry_after: Some(wait), .. }) if wait.as_secs() > 80
    ));
    assert_eq!(graph.finish().await.len(), 3);
}

#[tokio::test]
async fn incomplete_or_oversized_results_never_become_suggestions() {
    let (_dir, core, mut graph) = fixture(vec![
        Response::json(json!({"value":[]})),
        Response::json(json!({"value":"private search text"})),
        Response::json(json!({"value":[{"displayName":"x".repeat(MAX_PAGE)}]})),
        response(401),
        response(401),
    ])
    .await;
    enable(&core).await;
    assert!(core.search_company_directory(1, "x").await.is_err());
    let Err(error) = core
        .search_company_directory(1, "private search text")
        .await
    else {
        panic!("malformed result accepted");
    };
    assert!(!error.to_string().contains("private"));
    assert!(matches!(
        core.search_company_directory(1, "oversized").await,
        Err(CoreError::ResponseTooLarge { .. })
    ));
    assert!(matches!(
        core.search_company_directory(1, "expired").await,
        Err(CoreError::NeedsReauth)
    ));
    assert_eq!(graph.finish().await.len(), 5);
    assert_eq!(core.tokens.graph_mail_token(1).await.unwrap(), "mail-token");
}

#[test]
fn the_first_page_bounds_results_even_when_the_server_ignores_top() {
    let values = (0..30)
        .map(|i| json!({"mail":format!("u{i}@test.dev")}))
        .collect::<Vec<_>>();
    let page: Page = serde_json::from_value(json!({"value":values})).unwrap();
    let result = page.matches(
        1,
        OwnerIdentity {
            email: "owner@test.dev".into(),
            tenant: None,
        },
    );
    assert!(result.more);
    assert_eq!(result.people.len(), LIMIT);
    assert!(result.people[0].name.is_empty());
    assert_eq!(result.people[0].email, "u0@test.dev");
}
