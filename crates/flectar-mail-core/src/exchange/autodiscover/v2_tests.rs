//! The Autodiscover v2 search against scripted servers, and its request
//! against a local HTTPS server.

use super::Reply;
use super::v2::*;
use crate::error::{CoreError, Result};
use crate::exchange::test_server::{CERT, acceptor};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

const EWS: &str = "https://mail.example.com/EWS/Exchange.asmx";

/// Servers that answer as scripted, and log the addresses they're asked.
#[derive(Default)]
struct Script {
    /// The answer at each address. Others can't be reached.
    at: HashMap<String, Answer>,
    log: Mutex<Vec<String>>,
}

#[derive(Clone)]
enum Answer {
    Json(String),
    Redirect(String),
    Page,
}

impl Script {
    fn at(mut self, url: &str, answer: Answer) -> Self {
        self.at.insert(url.to_owned(), answer);
        self
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Transport for Script {
    async fn get(&self, url: &Url) -> Result<Reply> {
        self.log.lock().unwrap().push(url.to_string());
        match self.at.get(url.as_str()) {
            None => Err(CoreError::Network(format!("connect {url}: refused"))),
            Some(Answer::Json(json)) => Ok(Reply::Answer(json.clone())),
            Some(Answer::Redirect(location)) => Ok(Reply::Redirect(location.clone())),
            Some(Answer::Page) => Ok(Reply::Other),
        }
    }
}

/// The Autodiscover v2 address of `host` for ana@example.com.
fn at(host: &str) -> String {
    format!("https://{host}/autodiscover/autodiscover.json?Email=ana%40example.com&Protocol=EWS")
}

fn ews(url: &str) -> Answer {
    Answer::Json(format!(r#"{{"Protocol":"EWS","Url":"{url}"}}"#))
}

#[tokio::test]
async fn asks_the_domain_then_its_autodiscover_host() {
    let script = Script::default()
        .at(&at("example.com"), Answer::Page)
        .at(&at("autodiscover.example.com"), ews(EWS));
    let found = discover_with(" ana@example.com ", &script).await.unwrap();
    assert_eq!(found.as_deref(), Some(EWS));
    assert_eq!(
        script.log(),
        [at("example.com"), at("autodiscover.example.com")]
    );
}

#[tokio::test]
async fn the_first_answer_ends_the_search() {
    let script = Script::default().at(&at("example.com"), ews(EWS)).at(
        &at("autodiscover.example.com"),
        ews("https://other.example.com/EWS/Exchange.asmx"),
    );
    let found = discover_with("ana@example.com", &script).await.unwrap();
    assert_eq!(found.as_deref(), Some(EWS));
    assert_eq!(script.log(), [at("example.com")]);
}

#[tokio::test]
async fn no_answer_finds_nothing() {
    let script = Script::default().at(&at("example.com"), Answer::Page);
    assert_eq!(
        discover_with("ana@example.com", &script).await.unwrap(),
        None
    );
    assert_eq!(
        script.log(),
        [at("example.com"), at("autodiscover.example.com")]
    );
}

#[tokio::test]
async fn redirects_are_followed_to_https_autodiscover_v2_addresses() {
    let hosted = "https://autodiscover.hoster.net/autodiscover/autodiscover.json?Email=ana%40example.com&Protocol=EWS&RedirectCount=1";
    let script = Script::default()
        .at(&at("example.com"), Answer::Redirect(hosted.into()))
        .at(hosted, ews("https://mail.hoster.net/EWS/Exchange.asmx"));
    let found = discover_with("ana@example.com", &script).await.unwrap();
    assert_eq!(
        found.as_deref(),
        Some("https://mail.hoster.net/EWS/Exchange.asmx")
    );
    assert_eq!(script.log(), [at("example.com"), hosted.to_owned()]);
}

#[tokio::test]
async fn redirects_elsewhere_are_not_followed() {
    for location in [
        "http://autodiscover.example.com/autodiscover/autodiscover.json?Email=ana%40example.com&Protocol=EWS",
        "https://www.example.com/",
        "https://autodiscover.example.com/autodiscover/autodiscover.xml",
    ] {
        let script = Script::default()
            .at(&at("example.com"), Answer::Redirect(location.into()))
            .at(location, ews(EWS));
        assert_eq!(
            discover_with("ana@example.com", &script).await.unwrap(),
            None,
            "{location}"
        );
        assert_eq!(
            script.log(),
            [at("example.com"), at("autodiscover.example.com")],
            "{location}"
        );
    }
}

#[tokio::test]
async fn redirects_stop_after_ten() {
    let mut script = Script::default();
    let mut from = at("example.com");
    for hop in 1..=11 {
        let to = format!(
            "https://autodiscover.example.com/autodiscover/autodiscover.json/v1.0/ana@example.com?Protocol=EWS&Hop={hop}"
        );
        script = script.at(&from, Answer::Redirect(to.clone()));
        from = to;
    }
    script = script.at(&from, ews(EWS));
    assert_eq!(
        discover_with("ana@example.com", &script).await.unwrap(),
        None
    );
    // The first host, the ten addresses it sent the request on to, and
    // the second host.
    assert_eq!(script.log().len(), 12);
}

#[tokio::test]
async fn answers_that_name_no_ews_address_go_on_to_the_next_host() {
    for answer in [
        r#"{"Protocol":"AutodiscoverV1","Url":"https://mail.example.com/api"}"#,
        r#"{"Protocol":"EWS","Url":"http://mail.example.com/EWS/Exchange.asmx"}"#,
        r#"{"Protocol":"EWS","Url":"https://ana:s3cret@mail.example.com/EWS/Exchange.asmx"}"#,
        r#"{"ErrorCode":"InternalServerError","ErrorMessage":"Failed to find the mailbox"}"#,
        "<html><body>Welcome</body></html>",
    ] {
        let script = Script::default()
            .at(&at("example.com"), Answer::Json(answer.into()))
            .at(&at("autodiscover.example.com"), ews(EWS));
        let found = discover_with("ana@example.com", &script).await.unwrap();
        assert_eq!(found.as_deref(), Some(EWS), "{answer}");
    }
}

#[test]
fn an_answer_names_the_ews_address_whatever_the_case_of_its_protocol() {
    assert_eq!(
        web_services(&format!(r#"{{"Protocol":"ews","Url":" {EWS} "}}"#)).as_deref(),
        Some(EWS)
    );
}

#[tokio::test]
async fn an_address_without_a_domain_is_refused() {
    let script = Script::default();
    let error = discover_with("ana", &script).await.unwrap_err();
    assert!(matches!(error, CoreError::Exchange(_)), "{error:?}");
    assert!(script.log().is_empty());
}

/// A local HTTPS server that answers one request with `answer` and gives
/// back the request's head, or nothing when TLS failed.
async fn answering(answer: String) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let request = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let Ok(mut tls) = acceptor().accept(tcp).await else {
            return String::new();
        };
        let mut seen = Vec::new();
        let mut buffer = [0; 1024];
        while !seen.ends_with(b"\r\n\r\n") {
            let read = tls.read(&mut buffer).await.unwrap();
            assert!(read > 0);
            seen.extend_from_slice(&buffer[..read]);
        }
        tls.write_all(answer.as_bytes()).await.unwrap();
        tls.shutdown().await.unwrap();
        String::from_utf8(seen).unwrap()
    });
    (port, request)
}

fn local(port: u16) -> Url {
    Url::parse(&format!(
        "https://localhost:{port}/autodiscover/autodiscover.json?Email=ana%40example.com&Protocol=EWS"
    ))
    .unwrap()
}

#[tokio::test]
async fn asks_with_a_get_without_credentials_and_reads_the_answer() {
    let json = format!(r#"{{"Protocol":"EWS","Url":"{EWS}"}}"#);
    let (port, request) = answering(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
        json.len()
    ))
    .await;
    let reply = Wire::new(CERT).unwrap().get(&local(port)).await.unwrap();
    let Reply::Answer(answer) = reply else {
        panic!("{reply:?}");
    };
    assert_eq!(web_services(&answer).as_deref(), Some(EWS));
    let request = request.await.unwrap();
    assert!(
        request.starts_with(
            "GET /autodiscover/autodiscover.json?Email=ana%40example.com&Protocol=EWS HTTP/1.1\r\n"
        ),
        "{request}"
    );
    let head = request.to_ascii_lowercase();
    assert!(
        head.contains("\r\naccept: application/json\r\n"),
        "{request}"
    );
    assert!(!head.contains("authorization"), "{request}");
}

#[tokio::test]
async fn gives_a_redirect_back_unfollowed() {
    let (port, request) = answering(
        "HTTP/1.1 302 Found\r\nLocation: https://autodiscover.hoster.net/autodiscover/autodiscover.json?Email=ana%40example.com&Protocol=EWS\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .into(),
    )
    .await;
    let reply = Wire::new(CERT).unwrap().get(&local(port)).await.unwrap();
    let Reply::Redirect(location) = reply else {
        panic!("{reply:?}");
    };
    assert_eq!(
        location,
        "https://autodiscover.hoster.net/autodiscover/autodiscover.json?Email=ana%40example.com&Protocol=EWS"
    );
    request.await.unwrap();
}

#[tokio::test]
async fn checks_the_certificate_against_those_imported() {
    let (port, _request) = answering("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".into()).await;
    let error = Wire::new("").unwrap().get(&local(port)).await.unwrap_err();
    assert!(matches!(error, CoreError::Tls(_)), "{error:?}");
}
