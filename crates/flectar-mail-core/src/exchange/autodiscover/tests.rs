//! The search against scripted servers, and its requests against a fake
//! Exchange server.

use super::pox::SETTINGS;
use super::*;
use crate::exchange::test_server::{CERT, FakeExchange, Reply as Sent, Setup};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How a scripted Autodiscover address behaves.
#[derive(Clone)]
enum At {
    /// It asks to sign in and answers with this document.
    Answers(String),
    /// It asks to sign in and turns the password down.
    Rejects,
    /// It sends every request on to this address.
    Redirects(&'static str),
    /// It asks to sign in in a way the app doesn't support.
    Unsupported,
    /// It answers with a web page.
    Page,
}

/// Servers that answer as scripted, and log what they're asked.
#[derive(Default)]
struct Script {
    /// What each Autodiscover address does. Others can't be reached.
    at: HashMap<String, At>,
    /// Where the plain HTTP GET of a domain's address is sent on to.
    redirects: HashMap<String, &'static str>,
    /// The host each domain's SRV record names.
    srv: HashMap<String, &'static str>,
    /// `probe`, `post` or `get`, the address, and for a post the address
    /// asked about.
    log: Mutex<Vec<String>>,
}

impl Script {
    fn at(mut self, url: &str, at: At) -> Self {
        self.at.insert(url.to_owned(), at);
        self
    }

    fn redirect(mut self, url: &str, location: &'static str) -> Self {
        self.redirects.insert(url.to_owned(), location);
        self
    }

    fn srv(mut self, domain: &str, host: &'static str) -> Self {
        self.srv.insert(domain.to_owned(), host);
        self
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Transport for Script {
    async fn probe(&self, url: &Url) -> Result<Probe> {
        self.log.lock().unwrap().push(format!("probe {url}"));
        match self.at.get(url.as_str()) {
            None => Err(CoreError::Network(format!("connect {url}: refused"))),
            Some(At::Answers(_) | At::Rejects) => Ok(Probe::SignIn),
            Some(At::Redirects(location)) => Ok(Probe::Redirect((*location).to_owned())),
            Some(At::Unsupported) => Ok(Probe::Unsupported(unsupported(url))),
            Some(At::Page) => Ok(Probe::Other),
        }
    }

    async fn post(&self, url: &Url, body: &str) -> Result<Reply> {
        let asked = body
            .split_once("<EMailAddress>")
            .and_then(|(_, rest)| rest.split_once('<'))
            .map_or("", |(address, _)| address);
        self.log.lock().unwrap().push(format!("post {url} {asked}"));
        match self.at.get(url.as_str()) {
            None => Err(CoreError::Network(format!("connect {url}: refused"))),
            Some(At::Answers(answer)) => Ok(Reply::Answer(answer.clone())),
            Some(At::Rejects) => Err(CoreError::Auth(format!(
                "{} rejected the user name and password for ana",
                url.host_str().unwrap()
            ))),
            Some(At::Redirects(location)) => Ok(Reply::Redirect((*location).to_owned())),
            Some(At::Unsupported) => Err(unsupported(url)),
            Some(At::Page) => Ok(Reply::Other),
        }
    }

    async fn redirect(&self, url: &Url) -> Option<String> {
        self.log.lock().unwrap().push(format!("get {url}"));
        self.redirects
            .get(url.as_str())
            .map(|location| (*location).to_owned())
    }

    async fn srv_host(&self, domain: &str) -> Option<String> {
        self.srv.get(domain).map(|host| (*host).to_owned())
    }
}

fn unsupported(url: &Url) -> CoreError {
    CoreError::Exchange(format!(
        "{} asks for a way of signing in Flectar Mail doesn't support (Bearer)",
        url.host_str().unwrap()
    ))
}

/// A search for `address` with `script`'s servers, where the user answers
/// `agree`: what it found, and the domains the user was asked about.
async fn search(
    script: &Script,
    address: &str,
    agree: bool,
) -> (Result<Option<Found>>, Vec<String>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&asked);
    let confirm = move |site: String| -> BoxFuture<'static, bool> {
        kept.lock().unwrap().push(site);
        Box::pin(async move { agree })
    };
    let found = discover_with(address, script, &confirm).await;
    let asked = asked.lock().unwrap().clone();
    (found, asked)
}

fn settings(ews_url: &str) -> At {
    At::Answers(SETTINGS.replace("https://mail.Contoso.com/ews/exchange.asmx", ews_url))
}

fn redirect_addr(address: &str) -> At {
    At::Answers(format!(
        r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006"><Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a"><Account><Action>redirectAddr</Action><RedirectAddr>{address}</RedirectAddr></Account></Response></Autodiscover>"#
    ))
}

fn redirect_url(url: &str) -> At {
    At::Answers(format!(
        r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006"><Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a"><Account><Action>redirectUrl</Action><RedirectUrl>{url}</RedirectUrl></Account></Response></Autodiscover>"#
    ))
}

const APEX: &str = "https://example.com/autodiscover/autodiscover.xml";
const HOST: &str = "https://autodiscover.example.com/autodiscover/autodiscover.xml";
const HTTP: &str = "http://autodiscover.example.com/autodiscover/autodiscover.xml";
const EWS: &str = "https://mail.example.com/EWS/Exchange.asmx";

fn found(ews_url: &str) -> Option<Found> {
    Some(Found {
        ews_url: ews_url.to_owned(),
        display_name: Some("User Display Name".into()),
        address: Some("user@Contoso.com".into()),
    })
}

#[tokio::test]
async fn asks_the_domain_then_its_autodiscover_host() {
    let script = Script::default().at(APEX, At::Page).at(HOST, settings(EWS));
    let (result, asked) = search(&script, "ana@Example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
    // Servers in the address's own domain are asked without a question,
    // and nothing after the first answer is.
    assert!(asked.is_empty());
    assert_eq!(
        script.log(),
        [
            format!("post {APEX} ana@Example.com"),
            format!("post {HOST} ana@Example.com"),
        ]
    );
}

#[tokio::test]
async fn redirects_within_the_domain_are_followed_without_a_question() {
    let mail = "https://mail.example.com/Autodiscover/Autodiscover.xml";
    let script = Script::default()
        .at(APEX, At::Redirects(mail))
        .at(mail, settings(EWS));
    let (result, asked) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
    assert!(asked.is_empty());
}

#[tokio::test]
async fn the_plain_http_redirect_and_the_srv_record_come_last() {
    let hoster = "https://autodiscover.hoster.net/autodiscover/autodiscover.xml";
    let script = Script::default()
        .redirect(HTTP, hoster)
        .at(hoster, settings(EWS));
    let (result, asked) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
    // The server elsewhere is asked first whether it takes sign-ins, then
    // the user, and then it gets the password.
    assert_eq!(asked, ["hoster.net"]);
    assert_eq!(
        script.log(),
        [
            format!("post {APEX} ana@example.com"),
            format!("post {HOST} ana@example.com"),
            format!("get {HTTP}"),
            format!("probe {hoster}"),
            format!("post {hoster} ana@example.com"),
        ]
    );

    let srv = "https://mail.hoster.net/autodiscover/autodiscover.xml";
    let script = Script::default()
        .srv("example.com", "mail.hoster.net")
        .at(srv, settings(EWS));
    let (result, asked) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
    assert_eq!(asked, ["hoster.net"]);
}

#[tokio::test]
async fn a_domain_the_user_turns_down_never_gets_the_password() {
    let hoster = "https://autodiscover.hoster.net/autodiscover/autodiscover.xml";
    let script = Script::default()
        .redirect(HTTP, hoster)
        .at(hoster, settings(EWS));
    let (result, asked) = search(&script, "ana@example.com", false).await;
    assert_eq!(result.unwrap(), None);
    assert_eq!(asked, ["hoster.net"]);
    assert!(
        !script
            .log()
            .iter()
            .any(|line| line.starts_with("post https://autodiscover.hoster.net"))
    );
}

#[tokio::test]
async fn the_user_is_asked_only_about_servers_that_take_sign_ins_and_only_once() {
    let page = "https://www.hoster.net/autodiscover/autodiscover.xml";
    let script = Script::default().redirect(HTTP, page).at(page, At::Page);
    let (result, asked) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), None);
    assert!(asked.is_empty());

    // A second domain isn't asked about after the first.
    let first = "https://autodiscover.first.net/autodiscover/autodiscover.xml";
    let second = "https://autodiscover.second.net/autodiscover/autodiscover.xml";
    let script = Script::default()
        .redirect(HTTP, first)
        .at(
            first,
            At::Answers("<Autodiscover><Response/></Autodiscover>".into()),
        )
        .srv("example.com", "autodiscover.second.net")
        .at(second, settings(EWS));
    let (result, asked) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), None);
    assert_eq!(asked, ["first.net"]);
    assert!(
        !script
            .log()
            .iter()
            .any(|line| line.starts_with(&format!("post {second}")))
    );
}

#[tokio::test]
async fn another_address_is_asked_about_in_its_own_domain_without_a_question() {
    let sub = "https://contoso.net/autodiscover/autodiscover.xml";
    let script = Script::default()
        .at(HOST, redirect_addr("ana@contoso.net"))
        .at(sub, settings(EWS));
    let (result, asked) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
    assert!(asked.is_empty());
    assert_eq!(
        script.log(),
        [
            format!("post {APEX} ana@example.com"),
            format!("post {HOST} ana@example.com"),
            format!("post {sub} ana@contoso.net"),
        ]
    );

    // Addresses that send the search back stop it.
    let script = Script::default()
        .at(HOST, redirect_addr("ana@contoso.net"))
        .at(sub, redirect_addr("ANA@example.com"));
    let (result, _) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), None);
}

#[tokio::test]
async fn redirect_url_answers_go_to_https_and_ask_about_other_domains() {
    let other = "https://autodiscover.hoster.net/autodiscover/autodiscover.xml";
    let script = Script::default()
        .at(HOST, redirect_url(other))
        .at(other, settings(EWS));
    let (result, asked) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
    assert_eq!(asked, ["hoster.net"]);

    let plain = "http://autodiscover.hoster.net/autodiscover/autodiscover.xml";
    let script = Script::default()
        .at(HOST, redirect_url(plain))
        .at(plain, settings(EWS));
    let (result, _) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), None);
    assert!(!script.log().iter().any(|line| line.contains("http://autodiscover.hoster.net") && line.starts_with("post")));
}

#[tokio::test]
async fn redirects_go_only_to_https_autodiscover_addresses() {
    let script = Script::default()
        .at(
            APEX,
            At::Redirects("http://example.com/autodiscover/autodiscover.xml"),
        )
        .at(HOST, At::Redirects("https://www.example.com/"))
        .redirect(HTTP, "http://autodiscover.example.com/elsewhere");
    let (result, _) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), None);
    assert_eq!(
        script.log(),
        [
            format!("post {APEX} ana@example.com"),
            format!("post {HOST} ana@example.com"),
            format!("get {HTTP}"),
        ]
    );
}

#[tokio::test]
async fn redirects_stop_after_ten() {
    let hop = |n: usize| format!("https://mail{n}.example.com/autodiscover/autodiscover.xml");
    let mut script = Script::default();
    let hops: Vec<&'static str> = (0..=11).map(|n| &*hop(n).leak()).collect();
    script = script.at(APEX, At::Redirects(hops[0]));
    for n in 0..11 {
        script = script.at(hops[n], At::Redirects(hops[n + 1]));
    }
    script = script.at(hops[11], settings(EWS));
    let (result, _) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), None);
    let posts = script
        .log()
        .iter()
        .filter(|line| line.starts_with("post https://mail"))
        .count();
    assert_eq!(posts, 10);
}

#[tokio::test]
async fn a_rejected_password_is_the_answer_only_when_no_server_answers() {
    let script = Script::default()
        .at(APEX, At::Rejects)
        .at(HOST, settings(EWS));
    let (result, _) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));

    let script = Script::default()
        .at(APEX, At::Unsupported)
        .at(HOST, At::Rejects)
        .srv("example.com", "autodiscover.example.com");
    let (result, _) = search(&script, "ana@example.com", true).await;
    let Err(CoreError::Auth(message)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(
        message,
        "autodiscover.example.com rejected the user name and password for ana"
    );
    // The server that turned the password down doesn't get it again.
    let posts = script
        .log()
        .iter()
        .filter(|line| line.starts_with(&format!("post {HOST}")))
        .count();
    assert_eq!(posts, 1);
}

#[tokio::test]
async fn a_way_of_signing_in_the_app_lacks_or_a_server_error_is_told() {
    let script = Script::default().at(HOST, At::Unsupported);
    let (result, _) = search(&script, "ana@example.com", true).await;
    let Err(CoreError::Exchange(message)) = result else {
        panic!("{result:?}");
    };
    assert!(message.contains("(Bearer)"), "{message}");

    let error = At::Answers(
        r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006"><Response><Error><ErrorCode>500</ErrorCode><Message>The email address cannot be found.</Message></Error></Response></Autodiscover>"#.into(),
    );
    let script = Script::default().at(APEX, error.clone());
    let (result, _) = search(&script, "ana@example.com", true).await;
    let Err(CoreError::Exchange(message)) = result else {
        panic!("{result:?}");
    };
    assert_eq!(
        message,
        "example.com couldn't give the settings: The email address cannot be found. (Autodiscover error 500)"
    );
    // MS-OXDSCLI 3.1.5.5: the next address is asked.
    let script = Script::default().at(APEX, error).at(HOST, settings(EWS));
    let (result, _) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
}

#[tokio::test]
async fn settings_without_web_services_dont_end_the_search() {
    let imap = At::Answers(
        r#"<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006"><Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a"><Account><AccountType>email</AccountType><Action>settings</Action><Protocol><Type>IMAP</Type><Server>imap.example.com</Server><Port>993</Port></Protocol></Account></Response></Autodiscover>"#.into(),
    );
    let script = Script::default().at(APEX, imap).at(HOST, settings(EWS));
    let (result, _) = search(&script, "ana@example.com", true).await;
    assert_eq!(result.unwrap(), found(EWS));
}

#[tokio::test]
async fn an_address_without_a_domain_is_refused() {
    let script = Script::default();
    let (result, _) = search(&script, "ana", true).await;
    assert!(matches!(result, Err(CoreError::Exchange(_))), "{result:?}");
    assert!(script.log().is_empty());
}

fn credentials(password: &str) -> Credentials {
    Credentials {
        user: "EXAMPLE\\ana".into(),
        password: password.into(),
    }
}

#[tokio::test]
async fn posts_sign_in_with_ntlm_and_carry_the_request() {
    let mut setup = Setup::ntlm();
    setup.answer = Arc::new(|_| Sent::new(200, SETTINGS));
    let server = FakeExchange::start(setup).await;
    let credentials = credentials("s3cret");
    let wire = Wire::new(&credentials, CERT).unwrap();
    let url = Url::parse(&server.autodiscover_url()).unwrap();
    let body = pox::request("ana@example.com");
    let Reply::Answer(answer) = wire.post(&url, &body).await.unwrap() else {
        panic!("no answer");
    };
    assert_eq!(answer, SETTINGS);
    assert_eq!(
        server.steps(),
        [
            (1, String::new()),
            (1, "NTLM 1".into()),
            (1, "NTLM 3".into())
        ]
    );
    let seen = server.seen();
    assert_eq!(seen[2].path, "/autodiscover/autodiscover.xml");
    assert_eq!(seen[2].body, body);
    assert_eq!(
        seen[2].content_type.as_deref(),
        Some("text/xml; charset=utf-8")
    );
    assert_eq!(seen[2].ntlm.as_ref().unwrap().user, "ana");
}

#[tokio::test]
async fn a_probe_leaves_its_connection_and_way_of_signing_in_to_the_post() {
    let mut setup = Setup::ntlm();
    setup.answer = Arc::new(|_| Sent::new(200, SETTINGS));
    let server = FakeExchange::start(setup).await;
    let credentials = credentials("s3cret");
    let wire = Wire::new(&credentials, CERT).unwrap();
    let url = Url::parse(&server.autodiscover_url()).unwrap();
    assert!(matches!(wire.probe(&url).await.unwrap(), Probe::SignIn));
    assert_eq!(server.steps(), [(1, String::new())]);
    let body = pox::request("ana@example.com");
    assert!(matches!(
        wire.post(&url, &body).await.unwrap(),
        Reply::Answer(_)
    ));
    assert_eq!(
        server.steps(),
        [
            (1, String::new()),
            (1, "NTLM 1".into()),
            (1, "NTLM 3".into())
        ]
    );
}

#[tokio::test]
async fn redirects_and_refusals_come_back_as_they_are() {
    // A server that sends requests on, without asking to sign in.
    let mut setup = Setup::ntlm();
    setup.offers = Vec::new();
    setup.answer = Arc::new(|_| {
        Sent::new(302, "").header(
            "Location",
            "https://mail.example.com/autodiscover/autodiscover.xml",
        )
    });
    let server = FakeExchange::start(setup).await;
    let right = credentials("s3cret");
    let wire = Wire::new(&right, CERT).unwrap();
    let url = Url::parse(&server.autodiscover_url()).unwrap();
    let Probe::Redirect(location) = wire.probe(&url).await.unwrap() else {
        panic!("no redirect");
    };
    assert_eq!(
        location,
        "https://mail.example.com/autodiscover/autodiscover.xml"
    );
    let Reply::Redirect(location) = wire.post(&url, "<Autodiscover/>").await.unwrap() else {
        panic!("no redirect");
    };
    assert_eq!(
        location,
        "https://mail.example.com/autodiscover/autodiscover.xml"
    );
    // Neither request carried the body or credentials.
    assert!(
        server
            .seen()
            .iter()
            .all(|seen| seen.body.is_empty() && seen.authorization.is_empty())
    );

    // A wrong password.
    let server = FakeExchange::start(Setup::ntlm()).await;
    let wrong = credentials("wrong");
    let wire = Wire::new(&wrong, CERT).unwrap();
    let url = Url::parse(&server.autodiscover_url()).unwrap();
    let error = wire.post(&url, "<Autodiscover/>").await.unwrap_err();
    assert!(matches!(error, CoreError::Auth(_)), "{error:?}");

    // A way of signing in the app doesn't support.
    let mut setup = Setup::ntlm();
    setup.offers = vec!["Bearer"];
    let server = FakeExchange::start(setup).await;
    let wire = Wire::new(&right, CERT).unwrap();
    let url = Url::parse(&server.autodiscover_url()).unwrap();
    let Probe::Unsupported(CoreError::Exchange(message)) = wire.probe(&url).await.unwrap() else {
        panic!("not unsupported");
    };
    assert!(message.ends_with("(Bearer)"), "{message}");
}

#[tokio::test]
async fn the_plain_http_get_gives_its_redirect_unfollowed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let request = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut buffer = [0; 1024];
        while !seen.ends_with(b"\r\n\r\n") {
            let read = tcp.read(&mut buffer).await.unwrap();
            assert!(read > 0);
            seen.extend_from_slice(&buffer[..read]);
        }
        tcp.write_all(
            b"HTTP/1.1 302 Found\r\nLocation: https://autodiscover.hoster.net/autodiscover/autodiscover.xml\r\nContent-Length: 0\r\n\r\n",
        )
        .await
        .unwrap();
        String::from_utf8(seen).unwrap()
    });
    let credentials = credentials("s3cret");
    let wire = Wire::new(&credentials, CERT).unwrap();
    let url = Url::parse(&format!(
        "http://127.0.0.1:{port}/autodiscover/autodiscover.xml"
    ))
    .unwrap();
    assert_eq!(
        wire.redirect(&url).await.as_deref(),
        Some("https://autodiscover.hoster.net/autodiscover/autodiscover.xml")
    );
    let request = request.await.unwrap();
    assert!(
        request.starts_with("GET /autodiscover/autodiscover.xml HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(
        !request.to_ascii_lowercase().contains("authorization"),
        "{request}"
    );
}
