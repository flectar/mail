//! LDAP directories for tests, over TLS with the test certificate.

use super::*;
use crate::sieve::test_server::acceptor;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

/// The one that signs in.
pub(crate) const PASSWORD: &str = "ldap-secret";

/// What a directory was sent: what it is and its content.
type Asked = Arc<Mutex<Vec<(u8, Vec<u8>)>>>;

pub(crate) struct Directory {
    pub(crate) port: u16,
    asked: Asked,
}

impl Directory {
    /// One that gives `answers` to every search, and none if there are none.
    /// It encrypts from the start, or after a STARTTLS.
    pub(crate) async fn start(starttls: bool, answers: Vec<Vec<u8>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Asked::default();
        let log = asked.clone();
        tokio::spawn(async move {
            loop {
                let (mut tcp, _) = listener.accept().await.unwrap();
                if starttls {
                    let request = read_message(&mut tcp).await.unwrap();
                    assert_eq!(request.0, EXTENDED_REQUEST);
                    log.lock().unwrap().push(request);
                    let accepted = answer(EXTENDED_RESPONSE, 0, "");
                    send(&mut tcp, 1, &accepted).await.unwrap();
                }
                let mut stream = acceptor().accept(tcp).await.unwrap();
                while let Ok(request) = read_message(&mut stream).await {
                    let replies = match &request {
                        (BIND_REQUEST, content) if content.ends_with(PASSWORD.as_bytes()) => {
                            vec![answer(BIND_RESPONSE, 0, "")]
                        }
                        (BIND_REQUEST, _) => {
                            vec![answer(BIND_RESPONSE, 49, "Invalid credentials\0")]
                        }
                        _ => answers.clone(),
                    };
                    log.lock().unwrap().push(request);
                    for reply in &replies {
                        // The app hangs up once it has enough people.
                        if send(&mut stream, 1, reply).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self { port, asked }
    }

    pub(crate) fn asked(&self) -> Vec<(u8, Vec<u8>)> {
        self.asked.lock().unwrap().clone()
    }

    pub(crate) fn searches(&self) -> usize {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .filter(|(tag, _)| *tag == SEARCH_REQUEST)
            .count()
    }
}

pub(crate) fn answer(tag: u8, code: u8, words: &str) -> Vec<u8> {
    nested(tag, &[value(ENUMERATED, &[code]), text(""), text(words)])
}

/// The end of a search, with its code.
pub(crate) fn done(code: u8) -> Vec<u8> {
    answer(SEARCH_DONE, code, "")
}

pub(crate) fn entry(attributes: &[(&str, &str)]) -> Vec<u8> {
    let attributes: Vec<_> = attributes
        .iter()
        .map(|(name, content)| nested(SEQUENCE, &[text(name), nested(SET, &[text(content)])]))
        .collect();
    nested(
        SEARCH_ENTRY,
        &[text("uid=1,dc=example"), nested(SEQUENCE, &attributes)],
    )
}

/// That some of the people are on another server.
pub(crate) fn reference() -> Vec<u8> {
    nested(SEARCH_REFERENCE, &[text("ldap://other.example.org")])
}
