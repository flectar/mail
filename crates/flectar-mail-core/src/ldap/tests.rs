use super::test_server::{Directory, PASSWORD, answer, done, entry};
use super::*;
use crate::db::{repo, testutil};
use crate::sieve::test_server::CERT;
use tokio::net::TcpListener;

/// An account that trusts the test certificate.
fn account() -> AccountConfig {
    let conn = testutil::conn();
    testutil::seed_account(&conn);
    let mut account = repo::accounts::get_config(&conn, 1).unwrap().unwrap();
    account.settings.connection.trusted_certificate_pem = CERT.into();
    account
}

fn server(port: u16, starttls: bool) -> DirectoryServer {
    DirectoryServer {
        host: "127.0.0.1".into(),
        port,
        starttls,
        base: "dc=example".into(),
        user: "cn=reader,dc=example".into(),
        password: PASSWORD.into(),
    }
}

async fn found(directory: &Directory) -> Found {
    search(&account(), &server(directory.port, false), "ann")
        .await
        .unwrap()
}

fn person_at(address: &str) -> Vec<u8> {
    entry(&[("mail", address)])
}

#[test]
fn requests_are_written_as_the_standard_says() {
    // An anonymous sign-in, as every LDAP library writes it.
    assert_eq!(bind_request("", ""), [0x60, 7, 2, 1, 3, 4, 0, 0x80, 0]);
    let long = bind_request(&"a".repeat(300), "");
    assert_eq!(long[..4], [0x60, 0x82, 1, 0x35]);
    assert_eq!(long[7..11], [4, 0x82, 1, 0x2c]);
}

#[test]
fn what_people_type_is_only_text_in_the_filter() {
    for typed in [
        "ann",
        "*",
        "a*b",
        ")(uid=*",
        "\\2a",
        "Nowak (HR) & Łoś",
        "a\0b",
    ] {
        let request = search_request("dc=example", typed);
        let mut fields = Reader(Reader(&request).expect(SEARCH_REQUEST).unwrap());
        assert_eq!(fields.expect(OCTET_STRING).unwrap(), b"dc=example");
        for tag in [ENUMERATED, ENUMERATED, INTEGER, INTEGER, BOOLEAN] {
            fields.expect(tag).unwrap();
        }
        let mut both = Reader(fields.expect(FILTER_AND).unwrap());
        assert_eq!(both.expect(FILTER_PRESENT).unwrap(), b"mail");
        let mut any = Reader(both.expect(FILTER_OR).unwrap());
        assert!(both.0.is_empty());
        for attribute in SEARCHED {
            let mut begins = Reader(any.expect(FILTER_SUBSTRINGS).unwrap());
            let name = begins.expect(OCTET_STRING).unwrap();
            assert_eq!(name, attribute.as_bytes());
            let mut pieces = Reader(begins.expect(SEQUENCE).unwrap());
            assert_eq!(pieces.expect(INITIAL).unwrap(), typed.as_bytes());
            assert!(pieces.0.is_empty() && begins.0.is_empty(), "{typed}");
        }
        assert!(any.0.is_empty(), "{typed}");
    }
}

#[tokio::test]
async fn a_search_has_a_limit_of_people_and_of_time() {
    let mut everybody: Vec<_> = (0..30)
        .map(|number| person_at(&format!("u{number}@example.org")))
        .collect();
    everybody.push(done(0));
    let directory = Directory::start(false, everybody).await;
    let found_among_many = found(&directory).await;
    assert_eq!(found_among_many.people.len(), 21);
    assert!(found_among_many.more);

    let asked = directory.asked();
    let (tag, search) = asked.last().unwrap();
    assert_eq!(*tag, SEARCH_REQUEST);
    let mut fields = Reader(search);
    for tag in [OCTET_STRING, ENUMERATED, ENUMERATED] {
        fields.expect(tag).unwrap();
    }
    assert_eq!(fields.expect(INTEGER).unwrap(), [21]);
    assert_eq!(fields.expect(INTEGER).unwrap(), [10]);

    // A server's own limits can be lower.
    for (code, more) in [(0, false), (3, true), (4, true), (11, true)] {
        let answers = vec![person_at("ann@example.org"), done(code)];
        let limited = found(&Directory::start(false, answers).await).await;
        assert_eq!((limited.people.len(), limited.more), (1, more), "{code}");
    }
}

#[tokio::test]
async fn a_silent_server_is_given_up() {
    for (server_timeout, seconds) in [(None, 10), (Some(60), 20)] {
        let directory = Directory::start(false, Vec::new()).await;
        let mut account = account();
        account.settings.connection.server_timeout_secs = server_timeout;
        let server = server(directory.port, false);
        let started = tokio::time::Instant::now();
        // The clock runs by itself only once the server has the search.
        let (found, ()) = tokio::join!(search(&account, &server, "ann"), async {
            while directory.searches() == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            tokio::time::pause();
        });
        let waited = started.elapsed().as_secs();
        tokio::time::resume();
        assert!(matches!(found, Err(CoreError::Network(_))));
        assert_eq!(waited, seconds);
    }
}

#[tokio::test]
async fn an_answer_over_the_limit_is_refused_unread() {
    let over = [SEQUENCE, 0x83, 4, 0, 1];
    assert!(matches!(
        read_message(&mut &over[..]).await,
        Err(CoreError::ResponseTooLarge { .. })
    ));
    // One at the limit is read, and this one ends too soon.
    let at_the_limit = [SEQUENCE, 0x83, 4, 0, 0];
    assert!(matches!(
        read_message(&mut &at_the_limit[..]).await,
        Err(CoreError::Network(_))
    ));
}

#[test]
fn a_refusals_reason_is_short_and_on_one_line() {
    let refused = |words: &str| {
        let refused = answer(BIND_RESPONSE, 49, words);
        outcome(Reader(&refused).expect(BIND_RESPONSE).unwrap()).unwrap()
    };
    assert_eq!(refused(" data\n 52e\0"), (49, "data 52e".into()));
    assert_eq!(refused(&"a".repeat(1000)).1.chars().count(), 201);
}

#[test]
fn a_damaged_or_nested_answer_is_an_error() {
    let whole = entry(&[("mail", "ann@example.org")]);
    let content = &whole[2..];
    assert_eq!(
        person(content).unwrap().mail.as_deref(),
        Some("ann@example.org")
    );
    for cut in 0..content.len() {
        assert!(person(&content[..cut]).is_err(), "{cut}");
    }
    // A length of more than four bytes, and one that is left open.
    assert!(Reader(&[4, 0x85, 1, 1, 1, 1, 1]).next().is_err());
    assert!(Reader(&[4, 0x80]).next().is_err());

    let deep = (0..1000).fold(Vec::new(), |inner, _| value(SEQUENCE, &inner));
    let attribute = nested(SEQUENCE, &[text("mail"), nested(SET, &[deep])]);
    let nested_value = [text("uid=1"), nested(SEQUENCE, &[attribute])].concat();
    assert!(person(&nested_value).is_err());
}

#[tokio::test]
async fn a_refused_starttls_ends_the_connection_before_the_name_and_password() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let serving = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let first = read_message(&mut stream).await.unwrap();
        let refused = answer(EXTENDED_RESPONSE, 2, "unsupported operation");
        send(&mut stream, 1, &refused).await.unwrap();
        let mut rest = Vec::new();
        stream.read_to_end(&mut rest).await.unwrap();
        (first, rest)
    });
    let Err(error) = search(&account(), &server(port, true), "ann").await else {
        panic!("searched without encryption");
    };
    assert!(matches!(error, CoreError::Tls(_)), "{error}");
    let ((tag, request), rest) = serving.await.unwrap();
    assert_eq!(
        (tag, request),
        (EXTENDED_REQUEST, value(CONTEXT_0, START_TLS))
    );
    assert!(rest.is_empty(), "{rest:?}");
}
