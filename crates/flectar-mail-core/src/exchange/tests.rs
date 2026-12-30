//! The client against a fake Exchange server.

use super::test_server::{CERT, FakeExchange, Reply, SERVER_BUSY, Setup, channel_bindings};
use super::*;
use crate::net::proxy::test_proxy::{Kind, TestProxy};
use crate::net::proxy::{AccountOverride, Manual, ManualProxy, ProxyKind, set_account};
use std::sync::Arc;

fn credentials() -> Credentials {
    Credentials {
        user: "EXAMPLE\\ana".into(),
        password: "s3cret".into(),
    }
}

fn endpoint(url: &str) -> Endpoint {
    Endpoint {
        url: url.into(),
        trusted_certificate_pem: CERT.into(),
        owner: Owner::App,
    }
}

fn client(server: &FakeExchange, user: &str, password: &str) -> Client {
    let credentials = Credentials {
        user: user.into(),
        password: password.into(),
    };
    Client::new(&endpoint(&server.url()), credentials).unwrap()
}

/// What the server should have seen, as `FakeExchange::steps` tells it.
fn steps(expected: &[(usize, &str)]) -> Vec<(usize, String)> {
    expected
        .iter()
        .map(|(connection, authorization)| (*connection, (*authorization).to_owned()))
        .collect()
}

#[tokio::test]
async fn signs_in_with_ntlm_once_per_connection() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let client = client(&server, "EXAMPLE\\ana", "s3cret");
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    // The first request asks how to sign in. NTLM's first message goes
    // without the request and its last one with it, and then the
    // connection is signed in.
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "NTLM 1"), (1, "NTLM 3"), (1, "")])
    );
    let seen = server.seen();
    assert!(seen[0].body.is_empty() && seen[1].body.is_empty());
    assert!(seen[2].body.contains("<m:GetFolder>"), "{}", seen[2].body);
    assert_eq!(seen[3].body, seen[2].body);
    // The last message names the user, carries a MIC, and is bound to the
    // server's name and to the certificate of this TLS connection, which
    // Extended Protection checks.
    let ntlm = seen[2].ntlm.as_ref().unwrap();
    assert_eq!(
        (ntlm.user.as_str(), ntlm.domain.as_str()),
        ("ana", "EXAMPLE")
    );
    assert!(ntlm.mic);
    assert_eq!(ntlm.target_name.as_deref(), Some("HTTP/localhost"));
    assert_eq!(ntlm.channel_bindings, Some(channel_bindings()));
    let host = format!("localhost:{}", server.port);
    for request in &seen {
        assert_eq!(request.path, "/EWS/Exchange.asmx");
        // Every POST states its length, even an empty one (RFC 9110 8.6).
        assert_eq!(request.content_length, Some(request.body.len()));
        assert_eq!(request.host.as_deref(), Some(host.as_str()));
        assert!(
            request
                .user_agent
                .as_deref()
                .unwrap()
                .starts_with("Flectar-Mail/")
        );
        assert_eq!(request.basic, None);
    }
    // Only HTTP/1.1 is offered, as Windows signs in HTTP/1.1 connections.
    assert_eq!(server.alpn(), [Some(b"http/1.1".to_vec())]);
}

#[tokio::test]
async fn signs_in_again_on_each_new_connection() {
    let server = FakeExchange::start(Setup {
        close_after_answer: true,
        ..Setup::ntlm()
    })
    .await;
    let client = client(&server, "ana@example.com", "s3cret");
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    // The server closed the first connection after its answer, so the
    // second request signs in on a new one, knowing how by now.
    assert_eq!(
        server.steps(),
        steps(&[
            (1, ""),
            (1, "NTLM 1"),
            (1, "NTLM 3"),
            (2, "NTLM 1"),
            (2, "NTLM 3")
        ])
    );
    // A user principal name goes with an empty domain, and each
    // connection's sign-in is bound to it.
    let ntlm = server.seen()[4].ntlm.clone().unwrap();
    assert_eq!(
        (ntlm.user.as_str(), ntlm.domain.as_str()),
        ("ana@example.com", "")
    );
    assert_eq!(ntlm.channel_bindings, Some(channel_bindings()));
}

#[tokio::test]
async fn signs_in_again_when_the_server_asks_on_a_kept_connection() {
    let server = FakeExchange::start(Setup {
        keep_sign_in: false,
        ..Setup::ntlm()
    })
    .await;
    let client = client(&server, "EXAMPLE\\ana", "s3cret");
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    assert_eq!(
        server.steps(),
        steps(&[
            (1, ""),
            (1, "NTLM 1"),
            (1, "NTLM 3"),
            (1, ""),
            (1, "NTLM 1"),
            (1, "NTLM 3")
        ])
    );
}

#[tokio::test]
async fn servers_that_offer_only_negotiate_get_ntlm_under_its_name() {
    let server = FakeExchange::start(Setup {
        offers: vec!["Negotiate"],
        ..Setup::ntlm()
    })
    .await;
    client(&server, "EXAMPLE\\ana", "s3cret")
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Negotiate 1"), (1, "Negotiate 3")])
    );
}

#[tokio::test]
async fn a_wrong_password_is_turned_down_once() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let error = client(&server, "EXAMPLE\\ana", "wrong")
        .check_sign_in()
        .await
        .unwrap_err();
    // Sync shows Sign-in required for this error. Nothing here tries the
    // password again, which would count towards the account's lockout.
    assert!(matches!(error, CoreError::Auth(_)), "{error:?}");
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "NTLM 1"), (1, "NTLM 3")])
    );
}

#[tokio::test]
async fn signs_in_with_basic_only_when_the_server_offers_nothing_else() {
    let server = FakeExchange::start(Setup {
        offers: vec![r#"Basic realm="mail.example.com""#],
        ..Setup::ntlm()
    })
    .await;
    let basic = client(&server, "EXAMPLE\\ana", "s3cret");
    basic.check_sign_in().await.unwrap();
    basic.check_sign_in().await.unwrap();
    // Basic goes with every request, once the server asked for it.
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Basic"), (1, "Basic")])
    );
    assert_eq!(
        server.seen()[1].basic.as_deref(),
        Some("EXAMPLE\\ana:s3cret")
    );

    let refusing = FakeExchange::start(Setup {
        offers: vec!["Basic"],
        ..Setup::ntlm()
    })
    .await;
    let error = client(&refusing, "EXAMPLE\\ana", "wrong")
        .check_sign_in()
        .await
        .unwrap_err();
    assert!(matches!(error, CoreError::Auth(_)), "{error:?}");
}

#[tokio::test]
async fn names_ways_of_signing_in_it_lacks_and_sends_no_password() {
    let server = FakeExchange::start(Setup {
        offers: vec![r#"Bearer authorization_uri="https://login.example.com/""#],
        ..Setup::ntlm()
    })
    .await;
    let error = client(&server, "ana@example.com", "s3cret")
        .check_sign_in()
        .await
        .unwrap_err();
    let CoreError::Exchange(message) = error else {
        panic!("{error:?}");
    };
    assert!(message.contains("(Bearer)"), "{message}");
    assert_eq!(server.steps(), steps(&[(1, "")]));
}

#[tokio::test]
async fn a_server_that_signs_in_only_at_ad_fs_points_to_the_organizations_sign_in_page() {
    let server = FakeExchange::start(Setup {
        offers: vec![
            r#"Bearer authorization_uri="https://adfs.example.com/adfs/oauth2/authorize/""#,
        ],
        ..Setup::ntlm()
    })
    .await;
    let error = client(&server, "ana@example.com", "s3cret")
        .check_sign_in()
        .await
        .unwrap_err();
    let CoreError::Exchange(message) = error else {
        panic!("{error:?}");
    };
    assert!(
        message.ends_with("sign in through your organization instead of with a password"),
        "{message}"
    );
    assert_eq!(server.steps(), steps(&[(1, "")]));
}

#[tokio::test]
async fn trusts_a_certificate_imported_for_the_account() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let untrusting = Client::new(
        &Endpoint {
            trusted_certificate_pem: String::new(),
            ..endpoint(&server.url())
        },
        credentials(),
    )
    .unwrap();
    let error = untrusting.check_sign_in().await.unwrap_err();
    let CoreError::Tls(message) = error else {
        panic!("{error:?}");
    };
    assert!(message.contains("import it for this account"), "{message}");
    assert!(server.seen().is_empty());
    client(&server, "EXAMPLE\\ana", "s3cret")
        .check_sign_in()
        .await
        .unwrap();
}

#[tokio::test]
async fn connects_through_the_accounts_http_proxy() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let proxy = TestProxy::start(Kind::Http, server.port, None).await;
    set_account(
        9_809,
        Some(AccountOverride::Own(Manual::new(
            &ManualProxy {
                kind: ProxyKind::Http,
                host: "127.0.0.1".into(),
                port: proxy.port,
                user: String::new(),
                bypass: String::new(),
            },
            None,
        ))),
    );
    let client = Client::new(
        &Endpoint {
            owner: Owner::Account(9_809),
            ..endpoint("https://exchange.example.test/EWS/Exchange.asmx")
        },
        credentials(),
    )
    .unwrap();
    let error = client.check_sign_in().await.unwrap_err();
    set_account(9_809, None);
    // The tunnel reached the fake server, whose certificate names
    // localhost, and TLS checked it for the Exchange server's name.
    assert_eq!(proxy.asked(), ["exchange.example.test:443"]);
    let CoreError::Tls(message) = error else {
        panic!("{error:?}");
    };
    assert!(
        message.contains("server name shown on its certificate"),
        "{message}"
    );
}

#[tokio::test]
async fn a_busy_server_asks_to_wait_and_keeps_the_connection() {
    let server = FakeExchange::start(Setup {
        answer: Arc::new(|_| Reply::new(500, SERVER_BUSY)),
        ..Setup::ntlm()
    })
    .await;
    let client = client(&server, "EXAMPLE\\ana", "s3cret");
    for _ in 0..2 {
        let error = client.check_sign_in().await.unwrap_err();
        let CoreError::RateLimited {
            kind, retry_after, ..
        } = error
        else {
            panic!("{error:?}");
        };
        assert_eq!(kind, LimitKind::Requests);
        assert_eq!(retry_after, Some(Duration::from_millis(297_749)));
    }
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "NTLM 1"), (1, "NTLM 3"), (1, "")])
    );
}

#[tokio::test]
async fn creating_a_folder_needs_a_complete_answer() {
    use super::changes::FolderRef;
    const NO_ID: &str = r#"<Envelope><Body><CreateFolderResponse><ResponseMessages>
        <CreateFolderResponseMessage ResponseClass="Success">
          <ResponseCode>NoError</ResponseCode><Folders><Folder/></Folders>
        </CreateFolderResponseMessage>
    </ResponseMessages></CreateFolderResponse></Body></Envelope>"#;
    let server = FakeExchange::start(Setup {
        answer: Arc::new(|_| Reply::new(200, NO_ID)),
        ..Setup::ntlm()
    })
    .await;
    let result = client(&server, "EXAMPLE\\ana", "s3cret")
        .create_folder(FolderRef::Distinguished("msgfolderroot"), "Plans")
        .await;
    assert!(matches!(result, Err(CoreError::Exchange(reason)) if reason.contains("without an id")));
}

#[tokio::test]
async fn explains_http_failures() {
    async fn failure(answer: fn(&str) -> Reply) -> CoreError {
        let server = FakeExchange::start(Setup {
            answer: Arc::new(answer),
            ..Setup::ntlm()
        })
        .await;
        client(&server, "EXAMPLE\\ana", "s3cret")
            .check_sign_in()
            .await
            .unwrap_err()
    }
    let error = failure(|_| Reply::new(503, "").header("Retry-After", "120")).await;
    assert!(
        matches!(error, CoreError::RateLimited { kind: LimitKind::Busy, retry_after: Some(wait), .. } if wait == Duration::from_secs(120)),
        "{error:?}"
    );
    let error = failure(|_| Reply::new(503, "")).await;
    assert!(matches!(error, CoreError::Network(_)), "{error:?}");
    let error = failure(|_| Reply::new(404, "<html>Not found</html>")).await;
    assert!(
        matches!(&error, CoreError::Exchange(message) if message.contains("no Exchange Web Services")),
        "{error:?}"
    );
    let error = failure(|_| Reply::new(403, "")).await;
    assert!(
        matches!(&error, CoreError::Exchange(message) if message.contains("403 Forbidden")),
        "{error:?}"
    );
    let error =
        failure(|_| Reply::new(302, "").header("Location", "https://sso.example.com/login")).await;
    assert!(
        matches!(&error, CoreError::Exchange(message) if message.contains("https://sso.example.com/login")),
        "{error:?}"
    );
    // A sign-in page where the answer should be.
    let error = failure(|_| Reply::new(200, "<html><body>Sign in</body></html>")).await;
    assert!(
        matches!(&error, CoreError::Exchange(message) if message.contains("Check the server address")),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_address_that_doesnt_ask_to_sign_in_is_no_exchange_server() {
    // A web server without sign-in, as at a mistyped address.
    let server = FakeExchange::start(Setup {
        offers: Vec::new(),
        answer: Arc::new(|_| Reply::new(404, "Not found")),
        ..Setup::ntlm()
    })
    .await;
    let error = client(&server, "EXAMPLE\\ana", "s3cret")
        .check_sign_in()
        .await
        .unwrap_err();
    assert!(
        matches!(&error, CoreError::Exchange(message) if message.contains("no Exchange Web Services")),
        "{error:?}"
    );
    // The first request, without the password, was the only one.
    assert_eq!(server.steps(), steps(&[(1, "")]));
}

#[tokio::test]
async fn a_request_that_went_out_is_not_sent_again() {
    let server = FakeExchange::start(Setup {
        answer: Arc::new(|_| Reply::hang_up()),
        ..Setup::ntlm()
    })
    .await;
    let error = client(&server, "EXAMPLE\\ana", "s3cret")
        .call(soap::GET_INBOX, 64 * 1024)
        .await
        .unwrap_err();
    assert!(matches!(error, CoreError::Network(_)), "{error:?}");
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "NTLM 1"), (1, "NTLM 3")])
    );
}

#[tokio::test]
async fn answers_over_the_limit_are_refused() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let error = client(&server, "EXAMPLE\\ana", "s3cret")
        .call(soap::GET_INBOX, 100)
        .await
        .unwrap_err();
    assert!(
        matches!(error, CoreError::ResponseTooLarge { max_bytes: 100, .. }),
        "{error:?}"
    );
}

#[test]
fn needs_an_https_address() {
    for url in [
        "http://mail.example.com/EWS/Exchange.asmx",
        "mail.example.com",
        "https://",
        "https://ana:s3cret@mail.example.com/EWS/Exchange.asmx",
        "https://ana@mail.example.com/EWS/Exchange.asmx",
    ] {
        assert!(
            matches!(
                Client::new(&endpoint(url), credentials()),
                Err(CoreError::Exchange(_))
            ),
            "{url}"
        );
    }
    let server = Server::new(&endpoint(
        "https://[2001:db8::1]:8443/EWS/Exchange.asmx?a=1",
    ))
    .unwrap();
    assert_eq!(server.host, "2001:db8::1");
    assert_eq!(server.authority, "[2001:db8::1]:8443");
    assert_eq!(server.target, "/EWS/Exchange.asmx?a=1");
    let server = Server::new(&endpoint("https://mail.example.com:443/EWS/Exchange.asmx")).unwrap();
    assert_eq!(server.authority, "mail.example.com");
    // NTLM names the server as IIS's Extended Protection expects, without
    // the port.
    assert_eq!(server.spn, "HTTP/mail.example.com");
    // No DNS name is longer than 253 characters.
    let host = |len: usize| format!("{}example.com", "a.".repeat((len - 11) / 2));
    let address = |host: &str| endpoint(&format!("https://{host}/EWS/Exchange.asmx"));
    let longest = host(253);
    assert_eq!(longest.len(), 253);
    assert_eq!(Server::new(&address(&longest)).unwrap().host, longest);
    assert!(Server::new(&address(&format!("a{longest}"))).is_err());
}

#[test]
fn typed_addresses_are_completed() {
    for (typed, url) in [
        (
            " mail.example.com ",
            "https://mail.example.com/EWS/Exchange.asmx",
        ),
        (
            "https://mail.example.com/",
            "https://mail.example.com/EWS/Exchange.asmx",
        ),
        (
            "mail.example.com:8443",
            "https://mail.example.com:8443/EWS/Exchange.asmx",
        ),
        (
            "mail.example.com/ews/exchange.asmx",
            "https://mail.example.com/ews/exchange.asmx",
        ),
        (
            "https://mail.example.com/EWS/Exchange.asmx",
            "https://mail.example.com/EWS/Exchange.asmx",
        ),
    ] {
        assert_eq!(web_services_url(typed).unwrap(), url, "{typed}");
    }
    assert!(matches!(web_services_url("  "), Err(CoreError::Auth(_))));
    for typed in [
        "http://mail.example.com",
        "https://",
        "mail example com",
        "ana@mail.example.com",
    ] {
        assert!(
            matches!(web_services_url(typed), Err(CoreError::Exchange(_))),
            "{typed}"
        );
    }
}

#[test]
fn credentials_never_show_the_password() {
    let shown = format!("{:?}", credentials());
    assert!(shown.contains("EXAMPLE\\\\ana"), "{shown}");
    assert!(!shown.contains("s3cret"), "{shown}");
}

#[tokio::test]
async fn a_failure_tells_whether_a_connection_was_made() {
    let (closed, _port_in_use) = crate::net::closed_loopback_port();
    let url = format!("https://127.0.0.1:{closed}/EWS/Exchange.asmx");
    let client = Client::new(&endpoint(&url), credentials()).unwrap();
    let error = client.check_sign_in().await.unwrap_err();
    assert!(error.never_connected(), "{error:?}");
    assert_eq!(error.code(), "network");

    let server = FakeExchange::start(Setup::ntlm()).await;
    let untrusted = Endpoint {
        trusted_certificate_pem: String::new(),
        ..endpoint(&server.url())
    };
    let client = Client::new(&untrusted, credentials()).unwrap();
    let error = client.check_sign_in().await.unwrap_err();
    assert!(!error.never_connected(), "{error:?}");
}
