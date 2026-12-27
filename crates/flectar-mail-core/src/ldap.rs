//! One search in an LDAP directory (RFC 4511): a connection, a sign-in and
//! the people found. The protocol's messages are BER, and the few forms a
//! search needs of it are written and read here.

#[cfg(test)]
pub(crate) mod test_server;
#[cfg(test)]
mod tests;

use crate::{
    directory_server::DirectoryServer,
    error::{CoreError, Result},
    graph::directory::{LIMIT, User},
    http_body::single_line_excerpt,
    models::AccountConfig,
    net::{proxy, timeouts, tls},
};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_rustls::client::TlsStream;

/// How many people a search asks for: one more than are shown tells whether
/// there are others.
const MOST_PEOPLE: usize = LIMIT + 1;
/// For the whole search, and what the server is told to spend on it at most.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Bound for one message of the server. A person takes a few hundred bytes.
const MAX_MESSAGE: usize = 256 * 1024;

/// How many characters of a refusal's reason are shown.
const MOST_WORDS: usize = 200;

const BOOLEAN: u8 = 0x01;
const INTEGER: u8 = 0x02;
const OCTET_STRING: u8 = 0x04;
const ENUMERATED: u8 = 0x0a;
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;

const BIND_REQUEST: u8 = 0x60;
const BIND_RESPONSE: u8 = 0x61;
const SEARCH_REQUEST: u8 = 0x63;
const SEARCH_ENTRY: u8 = 0x64;
const SEARCH_DONE: u8 = 0x65;
const SEARCH_REFERENCE: u8 = 0x73;
const EXTENDED_REQUEST: u8 = 0x77;
const EXTENDED_RESPONSE: u8 = 0x78;
/// The name of an extended request, and the password of a sign-in.
const CONTEXT_0: u8 = 0x80;
const START_TLS: &[u8] = b"1.3.6.1.4.1.1466.20037";

const FILTER_AND: u8 = 0xa0;
const FILTER_OR: u8 = 0xa1;
const FILTER_SUBSTRINGS: u8 = 0xa4;
const FILTER_PRESENT: u8 = 0x87;
/// What a value begins with, in a substrings filter.
const INITIAL: u8 = 0x80;

/// Where the typed text can begin a value.
const SEARCHED: [&str; 5] = ["cn", "displayName", "givenName", "sn", "mail"];
/// Active Directory names a person in `displayName` and their department in
/// `department`. Other servers often have only `cn` and `ou`.
const WANTED: [&str; 8] = [
    "displayName",
    "cn",
    "givenName",
    "sn",
    "mail",
    "title",
    "department",
    "ou",
];

pub(crate) struct Found {
    pub(crate) people: Vec<User>,
    /// The server stopped before it had gone through everybody.
    pub(crate) more: bool,
}

/// Who has an address in the directory and a name or address that begins
/// with `query`. The connection goes through `account`'s proxy and trusts the
/// certificates imported for it, as those to its mail servers do.
pub(crate) async fn search(
    account: &AccountConfig,
    server: &DirectoryServer,
    query: &str,
) -> Result<Found> {
    let timeout = timeouts::stretch(TIMEOUT, account.settings.connection.server_timeout());
    let searching = async {
        let mut stream = connect(account, server).await?;
        if !server.user.is_empty() {
            sign_in(&mut stream, server).await?;
        }
        send(&mut stream, 3, &search_request(&server.base, query)).await?;
        read_people(&mut stream).await
    };
    tokio::time::timeout(timeout, searching)
        .await
        .unwrap_or_else(|_| {
            Err(CoreError::Network(format!(
                "the LDAP server took longer than {} seconds",
                timeout.as_secs()
            )))
        })
}

/// An encrypted connection, or none. A server that refuses STARTTLS gets
/// nothing after its refusal.
async fn connect(
    account: &AccountConfig,
    server: &DirectoryServer,
) -> Result<TlsStream<TcpStream>> {
    let (host, port) = (server.host.as_str(), server.port);
    let scheme = if server.starttls { "ldap" } else { "ldaps" };
    let mut tcp = proxy::connect_for(proxy::Owner::Account(account.id), scheme, host, port)
        .await
        .map_err(lost)?;
    if server.starttls {
        let request = nested(EXTENDED_REQUEST, &[value(CONTEXT_0, START_TLS)]);
        send(&mut tcp, 1, &request).await?;
        let (code, words) = outcome(&expect(&mut tcp, EXTENDED_RESPONSE).await?)?;
        if code != 0 {
            return Err(CoreError::Tls(refusal("STARTTLS", code, &words)));
        }
    }
    let connection = &account.settings.connection;
    let connector = tls::connector(
        &connection.trusted_certificate_pem,
        &connection.certificate_exceptions,
        &connection.dhe_servers,
        host,
        port,
    )?;
    tls::handshake(&connector, tcp, host)
        .await
        .map_err(|error| tls::handshake_error("LDAP", host, port, &error))
}

async fn sign_in(stream: &mut TlsStream<TcpStream>, server: &DirectoryServer) -> Result<()> {
    send(stream, 2, &bind_request(&server.user, &server.password)).await?;
    match outcome(&expect(stream, BIND_RESPONSE).await?)? {
        (0, _) => Ok(()),
        (code, words) => Err(CoreError::Auth(refusal("the sign-in", code, &words))),
    }
}

async fn read_people(stream: &mut TlsStream<TcpStream>) -> Result<Found> {
    let mut people = Vec::new();
    while people.len() < MOST_PEOPLE {
        match read_message(stream).await? {
            (SEARCH_ENTRY, content) => people.push(person(&content)?),
            // Another server would have to be asked.
            (SEARCH_REFERENCE, _) => {}
            (SEARCH_DONE, content) => {
                return match outcome(&content)? {
                    (0, _) => Ok(Found {
                        people,
                        more: false,
                    }),
                    // Its time or its number of people ran out.
                    (3 | 4 | 11, _) => Ok(Found { people, more: true }),
                    (32, _) => Err(CoreError::NotFound("the base DN on the LDAP server".into())),
                    (code, words) => Err(CoreError::Other(refusal("the search", code, &words))),
                };
            }
            _ => return Err(invalid()),
        }
    }
    Ok(Found { people, more: true })
}

fn bind_request(user: &str, password: &str) -> Vec<u8> {
    const VERSION: u8 = 3;
    nested(
        BIND_REQUEST,
        &[
            value(INTEGER, &[VERSION]),
            text(user),
            value(CONTEXT_0, password.as_bytes()),
        ],
    )
}

/// The filter goes out in its binary form, where the typed text has a length
/// and needs no escaping: a `*` or a bracket in it is only a character.
fn search_request(base: &str, query: &str) -> Vec<u8> {
    const WHOLE_SUBTREE: u8 = 2;
    const NEVER_FOLLOW_ALIASES: u8 = 0;
    const WITH_VALUES: u8 = 0;
    let begins = |attribute: &str| {
        let beginning = nested(SEQUENCE, &[value(INITIAL, query.as_bytes())]);
        nested(FILTER_SUBSTRINGS, &[text(attribute), beginning])
    };
    nested(
        SEARCH_REQUEST,
        &[
            text(base),
            value(ENUMERATED, &[WHOLE_SUBTREE]),
            value(ENUMERATED, &[NEVER_FOLLOW_ALIASES]),
            value(INTEGER, &[MOST_PEOPLE as u8]),
            value(INTEGER, &[TIMEOUT.as_secs() as u8]),
            value(BOOLEAN, &[WITH_VALUES]),
            nested(
                FILTER_AND,
                &[
                    value(FILTER_PRESENT, b"mail"),
                    nested(FILTER_OR, &SEARCHED.map(begins)),
                ],
            ),
            nested(SEQUENCE, &WANTED.map(text)),
        ],
    )
}

/// The first value of each attribute that is wanted.
fn person(entry: &[u8]) -> Result<User> {
    let mut entry = Reader(entry);
    entry.expect(OCTET_STRING)?;
    let mut attributes = Reader(entry.expect(SEQUENCE)?);
    let mut person = User::default();
    let mut common_name = None;
    let mut unit = None;
    while !attributes.0.is_empty() {
        let mut attribute = Reader(attributes.expect(SEQUENCE)?);
        let name = String::from_utf8_lossy(attribute.expect(OCTET_STRING)?).to_ascii_lowercase();
        let mut values = Reader(attribute.expect(SET)?);
        if values.0.is_empty() {
            continue;
        }
        // These attributes are text, so a value that isn't is none.
        let value = std::str::from_utf8(values.expect(OCTET_STRING)?)
            .ok()
            .map(str::to_owned);
        match name.as_str() {
            "displayname" => person.display_name = value,
            "cn" => common_name = value,
            "givenname" => person.given_name = value,
            "sn" => person.surname = value,
            "mail" => person.mail = value,
            "title" => person.job_title = value,
            "department" => person.department = value,
            "ou" => unit = value,
            _ => {}
        }
    }
    person.display_name = person.display_name.or(common_name);
    person.department = person.department.or(unit);
    Ok(person)
}

/// The code of an answer, 0 for success, and the server's words.
fn outcome(answer: &[u8]) -> Result<(u32, String)> {
    let mut answer = Reader(answer);
    let code = number(answer.expect(ENUMERATED)?)?;
    answer.expect(OCTET_STRING)?;
    let words = String::from_utf8_lossy(answer.expect(OCTET_STRING)?);
    // Active Directory ends its words with a zero.
    let words = words.trim_end_matches('\0');
    Ok((code, single_line_excerpt(words, MOST_WORDS)))
}

async fn send(stream: &mut (impl AsyncWrite + Unpin), id: u8, operation: &[u8]) -> Result<()> {
    let mut content = value(INTEGER, &[id]);
    content.extend_from_slice(operation);
    let message = value(SEQUENCE, &content);
    stream.write_all(&message).await.map_err(lost)?;
    stream.flush().await.map_err(lost)
}

async fn expect(stream: &mut (impl AsyncRead + Unpin), tag: u8) -> Result<Vec<u8>> {
    match read_message(stream).await? {
        (found, content) if found == tag => Ok(content),
        _ => Err(invalid()),
    }
}

/// The next answer: what it is and its content. Not a byte after it is read,
/// so that none sent before the encryption counts as encrypted.
async fn read_message(stream: &mut (impl AsyncRead + Unpin)) -> Result<(u8, Vec<u8>)> {
    if stream.read_u8().await.map_err(lost)? != SEQUENCE {
        return Err(invalid());
    }
    let first = stream.read_u8().await.map_err(lost)?;
    let length = if first < 0x80 {
        usize::from(first)
    } else {
        let mut bytes = vec![0; usize::from(first & 0x7f)];
        stream.read_exact(&mut bytes).await.map_err(lost)?;
        number(&bytes)? as usize
    };
    if length > MAX_MESSAGE {
        return Err(CoreError::ResponseTooLarge {
            context: "LDAP answer",
            max_bytes: MAX_MESSAGE,
        });
    }
    let mut content = vec![0; length];
    stream.read_exact(&mut content).await.map_err(lost)?;
    let mut message = Reader(&content);
    message.expect(INTEGER)?;
    let (tag, answer) = message.next()?;
    Ok((tag, answer.to_vec()))
}

/// The values in a part of a message, one after another. A value's own parts
/// are read only where a caller names them, so no nesting goes deeper.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn next(&mut self) -> Result<(u8, &'a [u8])> {
        let [tag, first, rest @ ..] = self.0 else {
            return Err(invalid());
        };
        let (length, rest) = if *first < 0x80 {
            (usize::from(*first), rest)
        } else {
            let (bytes, rest) = rest
                .split_at_checked(usize::from(first & 0x7f))
                .ok_or_else(invalid)?;
            (number(bytes)? as usize, rest)
        };
        let (content, rest) = rest.split_at_checked(length).ok_or_else(invalid)?;
        self.0 = rest;
        Ok((*tag, content))
    }

    fn expect(&mut self, tag: u8) -> Result<&'a [u8]> {
        match self.next()? {
            (found, content) if found == tag => Ok(content),
            _ => Err(invalid()),
        }
    }
}

fn number(bytes: &[u8]) -> Result<u32> {
    if bytes.is_empty() || bytes.len() > 4 {
        return Err(invalid());
    }
    Ok(bytes
        .iter()
        .fold(0, |number, byte| (number << 8) | u32::from(*byte)))
}

fn value(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = content.len();
    let mut out = vec![tag];
    if length < 0x80 {
        out.push(length as u8);
    } else {
        let bytes = length.to_be_bytes();
        let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
        out.push(0x80 | (bytes.len() - zeros) as u8);
        out.extend_from_slice(&bytes[zeros..]);
    }
    out.extend_from_slice(content);
    out
}

fn nested(tag: u8, parts: &[Vec<u8>]) -> Vec<u8> {
    value(tag, &parts.concat())
}

fn text(content: &str) -> Vec<u8> {
    value(OCTET_STRING, content.as_bytes())
}

fn lost(error: std::io::Error) -> CoreError {
    CoreError::Network(format!("LDAP: {error}"))
}

fn invalid() -> CoreError {
    CoreError::Network("the LDAP server gave an answer that can't be read".into())
}

/// Some servers give only the code.
fn refusal(what: &str, code: u32, words: &str) -> String {
    let refusal = format!("the LDAP server refused {what} (code {code})");
    if words.is_empty() {
        refusal
    } else {
        format!("{refusal}: {words}")
    }
}
