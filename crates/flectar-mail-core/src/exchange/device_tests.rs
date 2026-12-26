//! Signing in with the computer's Kerberos sign-in, against a fake Exchange
//! server and a stand-in for the system's Kerberos whose tokens are words.

use super::device::{Device, Failure, Handshake, System};
use super::test_server::{Accepted, CERT, FakeExchange, Setup};
use super::*;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use sha2::{Digest as _, Sha256};
use std::collections::VecDeque;

const PRINCIPAL: &str = "ana@EXAMPLE.TEST";

/// A stand-in for the computer's Kerberos. Its handshakes send `tokens`
/// in turn, the first one unasked and each next one in answer to the
/// server's. The server's `proof` proves it, and `more` asks for the next
/// token. Any other token of the server's doesn't check out.
struct FakeSystem {
    failure: Option<Failure>,
    tokens: Vec<&'static str>,
    begun: Mutex<Vec<Begun>>,
}

/// What a sign-in began with.
#[derive(Debug, PartialEq, Eq)]
struct Begun {
    principal: String,
    host: String,
    application_data: Option<Vec<u8>>,
}

impl FakeSystem {
    fn new(tokens: &[&'static str]) -> Arc<Self> {
        Arc::new(Self {
            failure: None,
            tokens: tokens.to_vec(),
            begun: Mutex::new(Vec::new()),
        })
    }

    fn failing(failure: Failure) -> Arc<Self> {
        Arc::new(Self {
            failure: Some(failure),
            tokens: Vec::new(),
            begun: Mutex::new(Vec::new()),
        })
    }

    fn begun(&self) -> usize {
        lock(&self.begun).len()
    }
}

impl System for FakeSystem {
    fn begin(
        &self,
        principal: &str,
        host: &str,
        application_data: Option<&[u8]>,
    ) -> std::result::Result<Box<dyn Handshake>, Failure> {
        lock(&self.begun).push(Begun {
            principal: principal.to_owned(),
            host: host.to_owned(),
            application_data: application_data.map(<[u8]>::to_vec),
        });
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        Ok(Box::new(FakeHandshake {
            tokens: self
                .tokens
                .iter()
                .map(|token| token.as_bytes().to_vec())
                .collect(),
            proven: false,
        }))
    }
}

struct FakeHandshake {
    tokens: VecDeque<Vec<u8>>,
    proven: bool,
}

impl Handshake for FakeHandshake {
    fn step(&mut self, token: Option<&[u8]>) -> std::result::Result<Option<Vec<u8>>, Failure> {
        match token {
            None | Some(b"more") => Ok(self.tokens.pop_front()),
            Some(b"proof") => {
                self.proven = true;
                Ok(self.tokens.pop_front())
            }
            Some(other) => Err(Failure::Other(format!(
                "the server's {} didn't check out",
                String::from_utf8_lossy(other)
            ))),
        }
    }

    fn proven(&self) -> bool {
        self.proven
    }
}

/// A server set up as `setup`, which answers each Negotiate token as
/// `answers` says, by its text, and turns down any other.
async fn server(answers: Vec<(&'static str, Accepted)>, setup: Setup) -> FakeExchange {
    FakeExchange::start(Setup {
        negotiate: Some(Arc::new(move |token: &[u8]| {
            answers
                .iter()
                .find(|(expected, _)| expected.as_bytes() == token)
                .map_or(Accepted::Refused, |(_, answer)| answer.clone())
        })),
        ..setup
    })
    .await
}

fn client(server: &FakeExchange, system: &Arc<FakeSystem>) -> Client {
    let endpoint = Endpoint {
        url: server.url(),
        trusted_certificate_pem: CERT.into(),
        owner: Owner::App,
    };
    let system: Arc<dyn System> = system.clone();
    Client::with_device(&endpoint, Device::with_system(PRINCIPAL, system)).unwrap()
}

fn steps(expected: &[(usize, &str)]) -> Vec<(usize, String)> {
    expected
        .iter()
        .map(|(connection, authorization)| (*connection, (*authorization).to_owned()))
        .collect()
}

/// The application data of the channel bindings of a connection to the
/// fake server (RFC 5929 4.1).
fn application_data() -> Vec<u8> {
    let certificate = CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap();
    let mut data = b"tls-server-end-point:".to_vec();
    data.extend_from_slice(&Sha256::digest(&certificate));
    data
}

/// Answers that take the ticket in one leg, with the token that proves
/// the server.
fn one_leg() -> Vec<(&'static str, Accepted)> {
    vec![("ticket", Accepted::Done(b"proof".to_vec()))]
}

#[tokio::test]
async fn signs_in_with_a_ticket_bound_to_the_connection_for_each_request() {
    let server = server(one_leg(), Setup::ntlm()).await;
    let system = FakeSystem::new(&["ticket"]);
    let client = client(&server, &system);
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    // The first request asks how to sign in. Each request then goes with a
    // ticket of its own, as the server doesn't keep the sign-in.
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Negotiate ticket"), (1, "Negotiate ticket")])
    );
    let begun = lock(&system.begun);
    assert_eq!(begun.len(), 2);
    for begun in begun.iter() {
        assert_eq!(
            begun,
            &Begun {
                principal: PRINCIPAL.into(),
                host: "localhost".into(),
                application_data: Some(application_data()),
            }
        );
    }
    let seen = server.seen();
    assert!(seen[0].body.is_empty());
    assert!(seen[1].body.contains("<m:GetFolder>"), "{}", seen[1].body);
}

#[tokio::test]
async fn a_server_that_keeps_the_sign_in_takes_one_ticket_per_connection() {
    let server = server(
        one_leg(),
        Setup {
            persistent_auth: Some("true"),
            ..Setup::ntlm()
        },
    )
    .await;
    let system = FakeSystem::new(&["ticket"]);
    let client = client(&server, &system);
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Negotiate ticket"), (1, "")])
    );
    assert_eq!(system.begun(), 1);
}

#[tokio::test]
async fn takes_an_answer_without_the_servers_last_token() {
    let server = server(
        one_leg(),
        Setup {
            mutual: false,
            ..Setup::ntlm()
        },
    )
    .await;
    client(&server, &FakeSystem::new(&["ticket"]))
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(server.steps(), steps(&[(1, ""), (1, "Negotiate ticket")]));
}

#[tokio::test]
async fn refuses_an_answer_whose_last_token_doesnt_prove_the_server() {
    let forged = vec![("ticket", Accepted::Done(b"forged".to_vec()))];
    let server = server(forged, Setup::ntlm()).await;
    let client = client(&server, &FakeSystem::new(&["ticket"]));
    let error = client.check_sign_in().await.unwrap_err();
    let CoreError::Exchange(message) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        message,
        "localhost couldn't prove it's the server your organization's domain knows, \
         so Flectar Mail didn't connect"
    );
    // A request that mustn't run twice may have run.
    let nothing = || -> crate::smtp::BeforeEnd { Box::pin(async { Ok(()) }) };
    let error = client
        .call_once(soap::GET_INBOX, 64 * 1024, &nothing)
        .await
        .unwrap_err();
    let CoreError::SendUncertain(message) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        message,
        "localhost took the request, but couldn't prove it's the server your \
         organization's domain knows"
    );
}

#[tokio::test]
async fn signs_in_over_another_leg_when_the_server_asks() {
    let two_legs = vec![
        ("ticket", Accepted::Continue(b"more".to_vec())),
        ("mic", Accepted::Done(b"proof".to_vec())),
    ];
    let server = server(two_legs, Setup::ntlm()).await;
    client(&server, &FakeSystem::new(&["ticket", "mic"]))
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Negotiate ticket"), (1, "Negotiate mic")])
    );
}

#[tokio::test]
async fn sends_its_last_token_after_a_401_that_proved_the_server() {
    // The server's 401 carries its AP-REP and mechListMIC, which complete
    // the client's side, and the client's mechListMIC goes on.
    let mic_asked = vec![
        ("ticket", Accepted::Continue(b"proof".to_vec())),
        ("mic", Accepted::Done(b"done".to_vec())),
    ];
    let server = server(mic_asked, Setup::ntlm()).await;
    client(&server, &FakeSystem::new(&["ticket", "mic"]))
        .check_sign_in()
        .await
        .unwrap();
    assert_eq!(
        server.steps(),
        steps(&[(1, ""), (1, "Negotiate ticket"), (1, "Negotiate mic")])
    );
}

#[tokio::test]
async fn a_turned_down_ticket_says_so_and_never_tries_ntlm() {
    let server = server(Vec::new(), Setup::ntlm()).await;
    let system = FakeSystem::new(&["ticket"]);
    let client = client(&server, &system);
    let error = client.check_sign_in().await.unwrap_err();
    let CoreError::Auth(message) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        message,
        format!(
            "localhost:{} turned down the Kerberos sign-in for {PRINCIPAL}",
            server.port
        )
    );
    // The next request asks again how to sign in.
    client.check_sign_in().await.unwrap_err();
    let steps_seen = server.steps();
    assert!(
        steps_seen
            .iter()
            .all(|(_, authorization)| !authorization.contains("NTLM")),
        "{steps_seen:?}"
    );
    assert_eq!(
        steps_seen
            .iter()
            .filter(|(_, authorization)| authorization.is_empty())
            .count(),
        2,
        "{steps_seen:?}"
    );
}

#[tokio::test]
async fn a_401_whose_token_doesnt_check_out_says_why() {
    let garbled = vec![("ticket", Accepted::Continue(b"garbled".to_vec()))];
    let server = server(garbled, Setup::ntlm()).await;
    let error = client(&server, &FakeSystem::new(&["ticket"]))
        .check_sign_in()
        .await
        .unwrap_err();
    let CoreError::Auth(message) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        message,
        format!(
            "localhost:{} turned down the Kerberos sign-in for {PRINCIPAL} \
             (the server's garbled didn't check out)",
            server.port
        )
    );
}

#[tokio::test]
async fn a_server_that_asks_for_legs_without_end_is_turned_down() {
    let endless = ["ticket", "a", "b", "c"]
        .into_iter()
        .map(|token| (token, Accepted::Continue(b"more".to_vec())))
        .collect();
    let server = server(endless, Setup::ntlm()).await;
    let error = client(&server, &FakeSystem::new(&["ticket", "a", "b", "c"]))
        .check_sign_in()
        .await
        .unwrap_err();
    assert!(matches!(error, CoreError::Auth(_)), "{error:?}");
    assert_eq!(
        server.steps(),
        steps(&[
            (1, ""),
            (1, "Negotiate ticket"),
            (1, "Negotiate a"),
            (1, "Negotiate b")
        ])
    );
}

#[tokio::test]
async fn a_server_without_negotiate_is_turned_away_before_any_ticket() {
    let server = server(
        Vec::new(),
        Setup {
            offers: vec!["NTLM"],
            ..Setup::ntlm()
        },
    )
    .await;
    let system = FakeSystem::new(&["ticket"]);
    let error = client(&server, &system).check_sign_in().await.unwrap_err();
    let CoreError::Exchange(message) = error else {
        panic!("{error:?}");
    };
    assert_eq!(
        message,
        "localhost doesn't take Kerberos sign-ins. Connect with your password instead"
    );
    assert_eq!(server.steps(), steps(&[(1, "")]));
    assert_eq!(system.begun(), 0);
}

#[tokio::test]
async fn the_systems_failures_say_what_to_do() {
    let cases = [
        (
            Failure::NoTicket,
            "Auth",
            "This device has no Kerberos sign-in for ana@EXAMPLE.TEST. Sign in with \
             the account's password instead",
        ),
        (
            Failure::Expired,
            "Auth",
            "This computer's Kerberos sign-in has expired. Sign in to your \
             organization again on this computer, then try again",
        ),
        (
            Failure::Unreachable,
            "Network",
            "Couldn't reach your organization's domain controller. Connect to its \
             network or VPN, then try again",
        ),
        (
            Failure::UnknownServer,
            "Exchange",
            "Your organization's domain has no Kerberos sign-in for localhost. \
             Connect with your password, or ask its admin to set one up",
        ),
        (
            Failure::Other("Matching credential not found".into()),
            "Auth",
            "This computer's Kerberos couldn't sign in to localhost (Matching \
             credential not found)",
        ),
    ];
    for (failure, kind, expected) in cases {
        let server = server(Vec::new(), Setup::ntlm()).await;
        let error = client(&server, &FakeSystem::failing(failure))
            .check_sign_in()
            .await
            .unwrap_err();
        let (seen_kind, message) = match error {
            CoreError::Auth(message) => ("Auth", message),
            CoreError::Network(message) => ("Network", message),
            CoreError::Exchange(message) => ("Exchange", message),
            error => panic!("{error:?}"),
        };
        assert_eq!((seen_kind, message.as_str()), (kind, expected));
        // Nothing but the question of how to sign in went out.
        assert_eq!(server.steps(), steps(&[(1, "")]));
    }
}

/// Signing in with the computer's Kerberos sign-in against a real KDC and a
/// server that takes its tickets, such as Exchange or Samba's KDC behind an
/// acceptor that signs in as IIS does. Opt-in: the default ticket cache
/// holds a ticket for FLECTAR_KERBEROS_TEST_PRINCIPAL, which signs in to
/// the web services FLECTAR_KERBEROS_TEST_URL names, and
/// FLECTAR_KERBEROS_TEST_CERT names a certificate to trust, as a PEM file,
/// when the server's isn't. With FLECTAR_KERBEROS_TEST_EXPIRED set, the
/// ticket has run out, and the sign-in says so.
#[tokio::test]
#[ignore = "needs a ticket from a KDC and a server that takes it"]
async fn real_server_takes_the_computers_ticket() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} isn't set"));
    let principal = var("FLECTAR_KERBEROS_TEST_PRINCIPAL");
    let endpoint = Endpoint {
        url: var("FLECTAR_KERBEROS_TEST_URL"),
        trusted_certificate_pem: std::env::var("FLECTAR_KERBEROS_TEST_CERT")
            .map(|path| std::fs::read_to_string(path).unwrap())
            .unwrap_or_default(),
        owner: Owner::App,
    };
    // A ticket that ran out still counts as held, so signing in again
    // there can bring it back.
    assert!(super::device::holds(&principal));
    let client = Client::with_device_sign_in(&endpoint, &principal).unwrap();
    if std::env::var_os("FLECTAR_KERBEROS_TEST_EXPIRED").is_some() {
        assert_eq!(super::device::account(), None);
        let error = client.check_sign_in().await.unwrap_err();
        let CoreError::Auth(message) = error else {
            panic!("{error:?}");
        };
        assert!(message.contains("sign-in has expired"), "{message}");
        return;
    }
    assert_eq!(
        super::device::account().as_deref(),
        Some(principal.as_str())
    );
    client.check_sign_in().await.unwrap();
    client.check_sign_in().await.unwrap();
    // Nobody else the computer holds no ticket for.
    let error = Client::with_device_sign_in(&endpoint, "nobody@CORP.EXAMPLE.TEST")
        .unwrap()
        .check_sign_in()
        .await
        .unwrap_err();
    let CoreError::Auth(message) = error else {
        panic!("{error:?}");
    };
    assert!(
        message.starts_with("This device has no Kerberos sign-in for nobody@"),
        "{message}"
    );
}
