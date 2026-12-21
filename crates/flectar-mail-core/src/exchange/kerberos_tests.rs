//! Kerberos sign-in against a fake Exchange server and a test KDC on a
//! loopback port. Each test has a realm of its own, as tickets and the
//! servers Kerberos gave up on are kept for the whole run.

use super::kerberos::{KDCS_FROM_DNS, TEST_KDCS};
use super::test_server::{FakeExchange, Setup};
use super::*;
use crate::net::proxy::{AccountOverride, Manual, ManualProxy, ProxyKind, set_account};
use negotiate_auth::testing::TestKdc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The fake server's service principal name.
const SPN: &str = "HTTP/localhost";

/// A test KDC that listens for `realm`, and counts the messages it gets.
struct Kdc {
    kdc: Arc<TestKdc>,
    messages: Arc<AtomicUsize>,
}

impl Kdc {
    /// A KDC of `realm` that knows `user` with `password`, and issues
    /// tickets for `service`.
    async fn start(realm: &str, user: &str, password: &str, service: &str) -> Self {
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let kdc = Arc::new(TestKdc::new(realm, user, password, service, since_epoch).unwrap());
        let messages = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (answering, counting) = (Arc::clone(&kdc), Arc::clone(&messages));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (kdc, messages) = (Arc::clone(&answering), Arc::clone(&counting));
                tokio::spawn(async move {
                    let mut length = [0; 4];
                    while stream.read_exact(&mut length).await.is_ok() {
                        let mut message = vec![0; u32::from_be_bytes(length) as usize];
                        stream.read_exact(&mut message).await.unwrap();
                        messages.fetch_add(1, Ordering::SeqCst);
                        let reply = kdc.answer(&message);
                        let mut framed = (reply.len() as u32).to_be_bytes().to_vec();
                        framed.extend_from_slice(&reply);
                        stream.write_all(&framed).await.unwrap();
                    }
                });
            }
        });
        lock(&TEST_KDCS).push((realm.to_owned(), port));
        Self { kdc, messages }
    }

    fn messages(&self) -> usize {
        self.messages.load(Ordering::SeqCst)
    }
}

/// A server that offers Negotiate and NTLM and takes the tickets of `kdc`.
async fn server(kdc: &Kdc, setup: Setup) -> FakeExchange {
    FakeExchange::start(Setup {
        kerberos: Some(Arc::clone(&kdc.kdc)),
        ..setup
    })
    .await
}

fn client(server: &FakeExchange, user: &str, password: &str) -> Client {
    Client::new(
        &Endpoint {
            url: server.url(),
            trusted_certificate_pem: super::test_server::CERT.into(),
            owner: Owner::App,
        },
        Credentials {
            user: user.into(),
            password: password.into(),
        },
    )
    .unwrap()
}

fn steps(expected: &[(usize, &str)]) -> Vec<(usize, String)> {
    expected
        .iter()
        .map(|(connection, authorization)| (*connection, (*authorization).to_owned()))
        .collect()
}

#[tokio::test]
async fn signs_in_with_a_ticket_in_one_round_trip() {
    let kdc = Kdc::start("K1.EXAMPLE.TEST", "ana", "s3cret", SPN).await;
    let server = server(
        &kdc,
        Setup {
            persistent_auth: Some("true"),
            ..Setup::ntlm()
        },
    )
    .await;
    let first = client(&server, "ana@k1.example.test", "s3cret");
    first.check_sign_in().await.unwrap();
    // The server says the connection stays signed in, so the next request
    // goes without a ticket.
    first.check_sign_in().await.unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Negotiate ticket"), (1, "")])
    );
    // PREAUTH_REQUIRED, the password's AS-REQ, then the TGS-REQ.
    assert_eq!(kdc.messages(), 3);

    // Another client of the account takes the ticket already held.
    let second = client(&server, "ana@k1.example.test", "s3cret");
    second.check_sign_in().await.unwrap();
    assert_eq!(kdc.messages(), 3);
    assert_eq!(
        server.steps()[3..],
        steps(&[(2, ""), (2, "Negotiate ticket")])
    );
}

#[tokio::test]
async fn each_request_carries_a_ticket_unless_the_server_keeps_the_sign_in() {
    let kdc = Kdc::start("K2.EXAMPLE.TEST", "ana", "s3cret", SPN).await;
    let server = server(&kdc, Setup::ntlm()).await;
    let client = client(&server, "ana@k2.example.test", "s3cret");
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Negotiate ticket"), (1, "Negotiate ticket")])
    );
    assert_eq!(kdc.messages(), 3);
}

#[tokio::test]
async fn takes_a_success_without_the_ap_rep() {
    let kdc = Kdc::start("K3.EXAMPLE.TEST", "ana", "s3cret", SPN).await;
    let server = server(
        &kdc,
        Setup {
            mutual: false,
            ..Setup::ntlm()
        },
    )
    .await;
    client(&server, "ana@k3.example.test", "s3cret")
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(server.steps(), steps(&[(1, ""), (1, "Negotiate ticket")]));
}

#[tokio::test]
async fn refuses_an_answer_whose_ap_rep_answers_another_ticket() {
    let kdc = Kdc::start("K4.EXAMPLE.TEST", "ana", "s3cret", SPN).await;
    let server = server(
        &kdc,
        Setup {
            replay_ap_rep: true,
            ..Setup::ntlm()
        },
    )
    .await;
    let client = client(&server, "ana@k4.example.test", "s3cret");
    client.check_sign_in().await.unwrap();
    // The second ticket's authenticator has a time of its own, which the
    // first AP-REP doesn't give back.
    let error = client.check_sign_in().await.unwrap_err();
    let CoreError::Exchange(message) = error else {
        panic!("{error:?}");
    };
    assert!(message.contains("didn't prove"), "{message}");
}

#[tokio::test]
async fn a_wrong_password_ends_the_sign_in_without_trying_ntlm() {
    let kdc = Kdc::start("K5.EXAMPLE.TEST", "ana", "s3cret", SPN).await;
    let server = server(&kdc, Setup::ntlm()).await;
    let error = client(&server, "ana@k5.example.test", "wrong")
        .check_sign_in()
        .await
        .unwrap_err();
    let CoreError::Auth(message) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        message,
        "the domain K5.EXAMPLE.TEST rejected the password for ana@k5.example.test"
    );
    // The password went to the KDC once, and nowhere else.
    assert_eq!(server.steps(), steps(&[(1, "")]));
    assert_eq!(kdc.messages(), 2);
}

#[tokio::test]
async fn ntlm_signs_in_when_no_kdc_is_found() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let first = client(&server, "ana@k6.example.test", "s3cret");
    first.check_sign_in().await.unwrap();
    // NTLM goes on the same connection, as nothing of Kerberos went out.
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "NTLM 1"), (1, "NTLM 3")])
    );
    // Kerberos waits a while before it's tried there again.
    assert!(!super::kerberos::eligible(
        "ana@k6.example.test",
        &first.server
    ));
}

#[tokio::test]
async fn a_server_without_ntlm_says_why_kerberos_couldnt_sign_in() {
    let server = FakeExchange::start(Setup {
        offers: vec!["Negotiate"],
        ntlm: false,
        ..Setup::ntlm()
    })
    .await;
    let error = client(&server, "ana@k11.example.test", "s3cret")
        .check_sign_in()
        .await
        .unwrap_err();
    let CoreError::Exchange(message) = error else {
        panic!("{error:?}");
    };
    assert!(
        message.ends_with(
            "turned down NTLM sign-in. Its administrator may have turned NTLM off, \
             and Kerberos couldn't sign in there (no KDC found for K11.EXAMPLE.TEST)"
        ),
        "{message}"
    );
}

#[tokio::test]
async fn a_password_ntlm_rejects_after_kerberos_couldnt_sign_in_says_both() {
    let server = FakeExchange::start(Setup::ntlm()).await;
    let error = client(&server, "ana@k12.example.test", "wrong")
        .check_sign_in()
        .await
        .unwrap_err();
    let CoreError::Auth(message) = error else {
        panic!("{error:?}");
    };
    assert!(
        message.ends_with(
            "rejected the user name and password for ana@k12.example.test, \
             and Kerberos couldn't sign in there (no KDC found for K12.EXAMPLE.TEST)"
        ),
        "{message}"
    );
}

#[tokio::test]
async fn ntlm_signs_in_when_the_kdc_has_no_ticket_for_the_server() {
    let kdc = Kdc::start(
        "K7.EXAMPLE.TEST",
        "ana",
        "s3cret",
        "HTTP/other.example.test",
    )
    .await;
    let server = server(&kdc, Setup::ntlm()).await;
    client(&server, "ana@k7.example.test", "s3cret")
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "NTLM 1"), (1, "NTLM 3")])
    );
    // PREAUTH_REQUIRED, the AS-REQ, and the TGS-REQ it refused.
    assert_eq!(kdc.messages(), 3);
}

#[tokio::test]
async fn ntlm_signs_in_on_a_new_connection_when_the_server_turns_the_ticket_down() {
    let kdc = Kdc::start("K8.EXAMPLE.TEST", "ana", "s3cret", SPN).await;
    // A server that knows another KDC's key, as one set up with the wrong
    // account behind its name would.
    let other = Kdc::start("K8.OTHER.TEST", "ana", "s3cret", SPN).await;
    let server = server(&other, Setup::ntlm()).await;
    let first = client(&server, "ana@k8.example.test", "s3cret");
    first.check_sign_in().await.unwrap();
    assert_eq!(
        server.steps(),
        steps(&[
            (1, ""),
            (1, "Negotiate ticket"),
            (2, "NTLM 1"),
            (2, "NTLM 3")
        ])
    );
    assert_eq!(kdc.messages(), 3);
    // Other clients of the server sign in with NTLM for a while.
    client(&server, "ana@k8.example.test", "s3cret")
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(
        server.steps()[4..],
        steps(&[(3, ""), (3, "NTLM 1"), (3, "NTLM 3")])
    );
}

#[tokio::test]
async fn a_netbios_domain_signs_in_with_ntlm() {
    let kdc = Kdc::start("K9.EXAMPLE.TEST", "ana", "s3cret", SPN).await;
    let server = server(&kdc, Setup::ntlm()).await;
    client(&server, "K9\\ana", "s3cret")
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "NTLM 1"), (1, "NTLM 3")])
    );
    assert_eq!(kdc.messages(), 0);
}

#[tokio::test]
async fn a_proxy_in_the_way_leaves_kerberos_out() {
    let server = Server::new(&Endpoint {
        url: "https://mail.k10.example.test/EWS/Exchange.asmx".into(),
        trusted_certificate_pem: String::new(),
        owner: Owner::Account(10_809),
    })
    .unwrap();
    assert!(super::kerberos::eligible("ana@k10.example.test", &server));
    set_account(
        10_809,
        Some(AccountOverride::Own(Manual::new(
            &ManualProxy {
                kind: ProxyKind::Http,
                host: "127.0.0.1".into(),
                port: 3128,
                user: String::new(),
                bypass: String::new(),
            },
            None,
        ))),
    );
    let eligible = super::kerberos::eligible("ana@k10.example.test", &server);
    set_account(10_809, None);
    assert!(!eligible);
}

/// Kerberos with a real KDC and a server that takes its tickets, such as
/// Exchange or Samba's KDC behind an acceptor that signs in as IIS does.
/// Opt-in: FLECTAR_KERBEROS_TEST_URL names the web services,
/// FLECTAR_KERBEROS_TEST_USER and FLECTAR_KERBEROS_TEST_PASSWORD a user
/// principal name and its password, and FLECTAR_KERBEROS_TEST_CERT a
/// certificate to trust, as a PEM file, when the server's isn't. DNS finds
/// the KDCs, as in the app, unless FLECTAR_KERBEROS_TEST_KDC names a realm
/// and the loopback port of its KDC as `REALM=88`.
#[tokio::test]
#[ignore = "needs a KDC and a server that takes its tickets"]
async fn real_server_takes_a_ticket() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} isn't set"));
    match std::env::var("FLECTAR_KERBEROS_TEST_KDC") {
        Ok(kdc) => {
            let (realm, port) = kdc
                .split_once('=')
                .map(|(realm, port)| (realm.to_owned(), port.parse().unwrap()))
                .unwrap();
            lock(&TEST_KDCS).push((realm, port));
        }
        Err(_) => KDCS_FROM_DNS.store(true, Ordering::SeqCst),
    }
    let certificate = std::env::var("FLECTAR_KERBEROS_TEST_CERT")
        .map(|path| std::fs::read_to_string(path).unwrap())
        .unwrap_or_default();
    let user = var("FLECTAR_KERBEROS_TEST_USER");
    let client = Client::new(
        &Endpoint {
            url: var("FLECTAR_KERBEROS_TEST_URL"),
            trusted_certificate_pem: certificate,
            owner: Owner::App,
        },
        Credentials {
            user: user.clone(),
            password: var("FLECTAR_KERBEROS_TEST_PASSWORD"),
        },
    )
    .unwrap();
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    // Kerberos signed in: had it given up, NTLM would have, and the server
    // would be left to it for a while.
    assert!(super::kerberos::eligible(&user, &client.server));
}
