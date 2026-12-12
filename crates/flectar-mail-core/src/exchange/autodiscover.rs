//! Exchange Autodiscover (POX): the address's EWS endpoint from its domain.
//!
//! The client posts one XML request to the domain's Autodiscover endpoint,
//! which answers with the Exchange server's settings:
//! <https://learn.microsoft.com/en-us/exchange/client-developer/web-service-reference/pox-autodiscover-request-for-exchange-services>

use futures::StreamExt;
use std::{future::Future, pin::Pin, time::Duration};

use crate::error::{CoreError, Result};
use crate::net::proxy::{self, Owner};
use crate::xml_tree::tree;

/// The response schema the request asks for.
const RESPONSE_SCHEMA: &str =
    "http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a";
const REQUEST_SCHEMA: &str =
    "http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006";
/// Bound for any one Autodiscover request.
const TIMEOUT: Duration = Duration::from_secs(10);
/// Autodiscover answers are a few kilobytes.
const MAX_BYTES: usize = 256 * 1024;
/// Candidate URLs and redirects tried before giving up.
const MAX_ATTEMPTS: usize = 8;

/// The EWS endpoint Autodiscover named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EwsEndpoint {
    /// The EWS URL, such as `https://owa.example.com/EWS/Exchange.asmx`.
    pub(crate) url: String,
    /// The endpoint's host.
    pub(crate) host: String,
    /// The endpoint's port, 443 unless the URL names another.
    pub(crate) port: u16,
}

impl EwsEndpoint {
    /// The endpoint at `url`, or `None` when it isn't an HTTPS URL to a host.
    pub(crate) fn from_url(url: &str) -> Option<Self> {
        let parsed = url::Url::parse(url.trim()).ok()?;
        if parsed.scheme() != "https"
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return None;
        }
        let host = match parsed.host()? {
            url::Host::Domain(domain) if domain.contains('.') => domain.to_owned(),
            _ => return None,
        };
        Some(Self {
            url: parsed.to_string(),
            host,
            port: parsed.port_or_known_default()?,
        })
    }
}

/// The address's domain, lowercased ASCII, when it can have one.
fn domain_of(address: &str) -> Option<String> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    if local.is_empty() || local.contains(char::is_whitespace) {
        return None;
    }
    let url::Host::Domain(domain) = url::Host::parse(domain.trim().trim_end_matches('.')).ok()?
    else {
        return None;
    };
    domain.contains('.').then_some(domain)
}

/// The Autodiscover URLs tried for `address`, the endpoint under
/// `autodiscover` first as Outlook asks it, then the domain's own.
pub(crate) fn candidate_urls(address: &str) -> Vec<String> {
    let Some(domain) = domain_of(address) else {
        return Vec::new();
    };
    vec![
        format!("https://autodiscover.{domain}/autodiscover/autodiscover.xml"),
        format!("https://{domain}/autodiscover/autodiscover.xml"),
    ]
}

/// Whether `host` belongs with `domain`: the same host, a subdomain of it, or
/// a domain it is a subdomain of. A redirect off the address's site is not
/// followed, so the sign-in never goes to an unrelated server.
fn same_site(domain: &str, host: &str) -> bool {
    let domain = domain.trim_end_matches('.');
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case(domain)
        || host
            .to_ascii_lowercase()
            .ends_with(&format!(".{}", domain.to_ascii_lowercase()))
        || domain
            .to_ascii_lowercase()
            .ends_with(&format!(".{}", host.to_ascii_lowercase()))
}

/// The request asking for `address`'s settings.
pub(crate) fn request_xml(address: &str) -> String {
    let address = quick_xml::escape::escape(address.trim());
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <Autodiscover xmlns=\"{REQUEST_SCHEMA}\">\
         <Request>\
         <EMailAddress>{address}</EMailAddress>\
         <AcceptableResponseSchema>{RESPONSE_SCHEMA}</AcceptableResponseSchema>\
         </Request>\
         </Autodiscover>"
    )
}

/// What one Autodiscover answer says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// The EWS endpoint to use.
    Ews(EwsEndpoint),
    /// The server moved the request to another URL.
    Redirect(String),
    /// The server could not answer for this address.
    Error {
        code: Option<String>,
        message: Option<String>,
    },
}

/// Reads one Autodiscover answer, or `None` when the text isn't one.
pub(crate) fn parse(xml: &str) -> Option<Answer> {
    let root = tree(xml)?;
    if !root.name().eq_ignore_ascii_case("Autodiscover") {
        return None;
    }
    let response = root.children("Response").next()?;
    if let Some(redirect) = response.child_text("RedirectUrl") {
        return Some(Answer::Redirect(redirect.to_owned()));
    }
    if let Some(error) = response.children("Error").next() {
        return Some(Answer::Error {
            code: error.attribute("Code").map(str::to_owned),
            message: error.attribute("Message").map(str::to_owned),
        });
    }
    for account in response.children("Account") {
        for protocol in account.children("Protocol") {
            let kind = protocol.child_text("Type").unwrap_or_default();
            // The EWS URL is what the client needs; some servers name only
            // their Exchange host, whose endpoint is the standard one.
            let endpoint = protocol
                .child_text("EwsUrl")
                .and_then(EwsEndpoint::from_url)
                .or_else(|| {
                    if !kind.eq_ignore_ascii_case("EXCH") {
                        return None;
                    }
                    let server = protocol.child_text("Server")?;
                    let url = if server.starts_with("https://") {
                        server.to_owned()
                    } else {
                        format!("https://{server}/EWS/Exchange.asmx")
                    };
                    EwsEndpoint::from_url(&url)
                });
            if let Some(endpoint) = endpoint {
                return Some(Answer::Ews(endpoint));
            }
        }
    }
    Some(Answer::Error {
        code: None,
        message: None,
    })
}

/// One Autodiscover answer as the transport delivered it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// The response body.
    Body(String),
    /// Where the server moved the request; credentials are sent there anew.
    Redirect(String),
    /// The server refused the sign-in.
    Denied,
    /// Nothing usable came back.
    None,
}

/// Posts one request to one URL. Tests replace it.
pub(crate) type Post<'a> = Box<
    dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Reply> + Send + 'a>> + Send + Sync + 'a,
>;

/// The EWS endpoint for `address`, from the first Autodiscover answer that
/// names one. `post` sends the request to a URL and returns what came back.
pub(crate) async fn discover_ews(address: &str, post: &Post<'_>) -> Result<EwsEndpoint> {
    let Some(domain) = domain_of(address) else {
        return Err(CoreError::Auth(
            "enter a valid email address to find the Exchange server".into(),
        ));
    };
    discover_urls(candidate_urls(address), &domain, address, post).await
}

/// The endpoint from the first answer to one of `urls` that names one,
/// staying on `domain` when the server redirects.
async fn discover_urls(
    mut urls: Vec<String>,
    domain: &str,
    address: &str,
    post: &Post<'_>,
) -> Result<EwsEndpoint> {
    let body = request_xml(address);
    let mut refused = false;
    let mut last_error: Option<String> = None;
    for _ in 0..MAX_ATTEMPTS {
        let Some(url) = urls.first().cloned() else {
            break;
        };
        urls.remove(0);
        match post(url, body.clone()).await {
            Reply::Body(xml) => match parse(&xml) {
                Some(Answer::Ews(endpoint)) => return Ok(endpoint),
                Some(Answer::Redirect(next)) => match redirect_url(&next, domain) {
                    Some(url) => urls.insert(0, url),
                    None => {
                        last_error = Some(format!(
                            "the server redirected to {next}, outside the address's domain"
                        ));
                    }
                },
                Some(Answer::Error { code, message }) => {
                    last_error = Some(match (code, message) {
                        (Some(code), Some(message)) => format!("{message} ({code})"),
                        (Some(code), None) => format!("the server answered with error {code}"),
                        (None, Some(message)) => message,
                        (None, None) => "the server named no Exchange server".into(),
                    });
                }
                None => {
                    last_error =
                        Some("the server answered with something that isn't Autodiscover".into());
                }
            },
            Reply::Redirect(next) => match redirect_url(&next, domain) {
                Some(url) => urls.insert(0, url),
                None => {
                    last_error = Some(format!(
                        "the server redirected to {next}, outside the address's domain"
                    ));
                }
            },
            Reply::Denied => refused = true,
            Reply::None => {}
        }
    }
    if refused {
        return Err(CoreError::Auth(format!(
            "Exchange refused the sign-in for {address}; enter the server by hand"
        )));
    }
    Err(CoreError::Network(match last_error {
        Some(error) => format!("Exchange Autodiscover failed: {error}"),
        None => "Exchange Autodiscover found no server; enter it by hand".into(),
    }))
}

/// A redirect worth following: HTTPS to a host on the address's site.
fn redirect_url(url: &str, domain: &str) -> Option<String> {
    let endpoint = EwsEndpoint::from_url(url)?;
    same_site(domain, &endpoint.host).then_some(endpoint.url)
}

/// Finds `address`'s Exchange server over HTTPS, signing in as `username`.
pub(crate) async fn discover(address: &str, username: &str, password: &str) -> Result<EwsEndpoint> {
    let post = autodiscover_post(username, password)?;
    discover_ews(address, &post).await
}

/// The transport that posts Autodiscover requests with `username`'s sign-in.
fn autodiscover_post(username: &str, password: &str) -> Result<Post<'static>> {
    let client = proxy::http_builder(Owner::App)
        // Redirects are followed by hand, so credentials go only to the
        // endpoint that answers.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .user_agent(concat!("Flectar-Mail/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| CoreError::Network(format!("Autodiscover client: {error}")))?;
    let username = username.to_owned();
    let password = password.to_owned();
    Ok(Box::new(move |url, body| {
        let client = client.clone();
        let username = username.clone();
        let password = password.clone();
        Box::pin(async move { post_autodiscover(&client, &url, &body, &username, &password).await })
    }))
}

/// Sends one Autodiscover request with the account's sign-in.
async fn post_autodiscover(
    client: &reqwest::Client,
    url: &str,
    body: &str,
    username: &str,
    password: &str,
) -> Reply {
    let Ok(response) = client
        .post(url)
        .basic_auth(username, Some(password))
        .header(reqwest::header::CONTENT_TYPE, "text/xml; charset=utf-8")
        .body(body.to_owned())
        .send()
        .await
    else {
        return Reply::None;
    };
    if response.status().is_redirection() {
        let Some(next) = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|location| location.to_str().ok())
            .and_then(|location| url::Url::parse(url).ok()?.join(location).ok())
        else {
            return Reply::None;
        };
        return Reply::Redirect(next.to_string());
    }
    if matches!(
        response.status(),
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        return Reply::Denied;
    }
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|length| length > MAX_BYTES as u64)
    {
        return Reply::None;
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return Reply::None;
        };
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_BYTES {
            return Reply::None;
        }
    }
    match String::from_utf8(bytes) {
        Ok(body) => Reply::Body(body),
        Err(_) => Reply::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    /// A fake server answering one reply per request, and the URLs it was
    /// asked.
    fn post(replies: Vec<Reply>) -> (Post<'static>, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let asked_in_post = Arc::clone(&asked);
        let replies = Mutex::new(VecDeque::from(replies));
        let post: Post<'static> = Box::new(move |url, _body| {
            asked_in_post.lock().unwrap().push(url);
            let reply = replies.lock().unwrap().pop_front().unwrap_or(Reply::None);
            Box::pin(async move { reply })
        });
        (post, asked)
    }

    #[test]
    fn the_request_asks_for_the_address_in_the_outlook_schema() {
        let xml = request_xml(" user@example.com ");
        assert!(xml.contains("<EMailAddress>user@example.com</EMailAddress>"));
        assert!(xml.contains(RESPONSE_SCHEMA));
    }

    #[test]
    fn candidate_urls_follow_the_address_domain() {
        assert_eq!(
            candidate_urls("User@Example.COM."),
            [
                "https://autodiscover.example.com/autodiscover/autodiscover.xml",
                "https://example.com/autodiscover/autodiscover.xml"
            ]
        );
        assert!(candidate_urls("not-an-address").is_empty());
        assert!(candidate_urls("@example.com").is_empty());
        assert!(candidate_urls("user@localhost").is_empty());
    }

    #[test]
    fn an_answer_with_an_ews_url_names_the_endpoint() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
            <Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006">
              <Response xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a">
                <Account>
                  <AccountType>email</AccountType>
                  <Protocol>
                    <Type>EXCH</Type>
                    <Server>owa.example.com</Server>
                    <EwsUrl>https://owa.example.com/EWS/Exchange.asmx</EwsUrl>
                  </Protocol>
                </Account>
              </Response>
            </Autodiscover>"#;
        let Some(Answer::Ews(endpoint)) = parse(xml) else {
            panic!("an EWS endpoint was expected");
        };
        assert_eq!(endpoint.host, "owa.example.com");
        assert_eq!(endpoint.port, 443);
        assert_eq!(endpoint.url, "https://owa.example.com/EWS/Exchange.asmx");
    }

    #[test]
    fn a_server_without_an_ews_url_uses_the_standard_endpoint() {
        let xml = r#"<Autodiscover><Response><Account><Protocol>
            <Type>EXCH</Type><Server>mail.example.com</Server>
            </Protocol></Account></Response></Autodiscover>"#;
        let Some(Answer::Ews(endpoint)) = parse(xml) else {
            panic!("an EWS endpoint was expected");
        };
        assert_eq!(endpoint.url, "https://mail.example.com/EWS/Exchange.asmx");
    }

    #[test]
    fn a_non_https_ews_url_is_refused() {
        let xml = r#"<Autodiscover><Response><Account><Protocol>
            <Type>EXCH</Type><EwsUrl>http://owa.example.com/EWS/Exchange.asmx</EwsUrl>
            </Protocol></Account></Response></Autodiscover>"#;
        assert_eq!(
            parse(xml),
            Some(Answer::Error {
                code: None,
                message: None
            })
        );
        assert_eq!(
            EwsEndpoint::from_url("http://owa.example.com/EWS/Exchange.asmx"),
            None
        );
    }

    #[test]
    fn redirects_and_errors_are_read() {
        let redirect = r#"<Autodiscover><Response><RedirectUrl>https://autodiscover.example.net/autodiscover/autodiscover.xml</RedirectUrl></Response></Autodiscover>"#;
        assert_eq!(
            parse(redirect),
            Some(Answer::Redirect(
                "https://autodiscover.example.net/autodiscover/autodiscover.xml".into()
            ))
        );
        let error = r#"<Autodiscover><Response><Error Code="600" Message="Invalid Request"/></Response></Autodiscover>"#;
        assert_eq!(
            parse(error),
            Some(Answer::Error {
                code: Some("600".into()),
                message: Some("Invalid Request".into())
            })
        );
    }

    #[test]
    fn redirects_stay_on_the_address_site() {
        assert!(same_site("example.com", "autodiscover.example.com"));
        assert!(same_site("corp.example.com", "example.com"));
        assert!(!same_site("example.com", "autodiscover.example.net"));
        assert!(!same_site("example.com", "example.com.evil.net"));
    }

    #[test]
    fn a_document_that_is_not_autodiscover_is_not_read() {
        assert_eq!(parse("<html><body>Forbidden</body></html>"), None);
        assert_eq!(parse("not xml"), None);
    }

    #[tokio::test]
    async fn discovery_tries_the_candidates_in_order_and_follows_a_redirect() {
        let (post, asked) = post(vec![
            Reply::None,
            Reply::Redirect("https://mail.example.com/autodiscover/autodiscover.xml".into()),
            Reply::Body(
                r#"<Autodiscover><Response><Account><Protocol><Type>EXCH</Type>
                <EwsUrl>https://owa.example.com/EWS/Exchange.asmx</EwsUrl>
                </Protocol></Account></Response></Autodiscover>"#
                    .into(),
            ),
        ]);
        let endpoint = discover_ews("user@example.com", &post)
            .await
            .expect("the redirect answers");
        assert_eq!(endpoint.host, "owa.example.com");
        assert_eq!(
            *asked.lock().unwrap(),
            [
                "https://autodiscover.example.com/autodiscover/autodiscover.xml",
                "https://example.com/autodiscover/autodiscover.xml",
                "https://mail.example.com/autodiscover/autodiscover.xml",
            ]
        );
    }

    #[tokio::test]
    async fn a_redirect_off_the_address_domain_is_not_followed() {
        let (post, asked) = post(vec![Reply::Redirect(
            "https://autodiscover.example.net/autodiscover/autodiscover.xml".into(),
        )]);
        discover_ews("user@example.com", &post)
            .await
            .expect_err("no endpoint");
        assert!(
            !asked
                .lock()
                .unwrap()
                .iter()
                .any(|url| url.contains("example.net")),
            "credentials must not go to another site"
        );
    }

    #[tokio::test]
    async fn a_refused_sign_in_says_to_enter_the_server() {
        let (post, _) = post(vec![Reply::Denied, Reply::Denied]);
        let error = discover_ews("user@example.com", &post)
            .await
            .expect_err("no endpoint");
        assert!(
            matches!(error, CoreError::Auth(message) if message.contains("enter the server by hand"))
        );
    }

    /// Reads one HTTP request, head and body, from a socket.
    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request).to_string();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if request.len() >= end + 4 + length {
                    break;
                }
            }
            if read == 0 {
                break;
            }
        }
        String::from_utf8_lossy(&request).to_string()
    }

    /// Serves one raw HTTP response on a local socket, and returns its port
    /// and what was asked of it.
    async fn serve_once(response: String) -> (u16, Arc<Mutex<String>>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(String::new()));
        let seen_in_server = Arc::clone(&seen);
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            *seen_in_server.lock().unwrap() = read_request(&mut socket).await;
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.ok();
        });
        (port, seen)
    }

    /// The whole path over a real socket: the HTTP client, the request body,
    /// the sign-in header and the answer's XML.
    #[tokio::test]
    async fn a_live_request_reaches_the_server_and_is_read() {
        use base64::Engine as _;
        let body = r#"<Autodiscover><Response><Account><Protocol><Type>EXCH</Type>
            <EwsUrl>https://owa.example.com/EWS/Exchange.asmx</EwsUrl>
            </Protocol></Account></Response></Autodiscover>"#;
        let (port, seen) = serve_once(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
        .await;

        let post = autodiscover_post("user@example.com", "secret").unwrap();
        let endpoint = discover_urls(
            vec![format!(
                "http://127.0.0.1:{port}/autodiscover/autodiscover.xml"
            )],
            "example.com",
            "user@example.com",
            &post,
        )
        .await
        .expect("the local server answers");
        assert_eq!(endpoint.host, "owa.example.com");

        let request = seen.lock().unwrap().clone();
        assert!(request.starts_with("POST /autodiscover/autodiscover.xml "));
        let authorization = request
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
            .expect("the sign-in header goes with the request");
        assert_eq!(
            authorization.split_once(':').unwrap().1.trim(),
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode("user@example.com:secret")
            )
        );
        assert!(request.contains("<EMailAddress>user@example.com</EMailAddress>"));
    }

    /// A redirect's location is made absolute, and a refused sign-in is told
    /// apart, over a real socket.
    #[tokio::test]
    async fn a_live_redirect_and_refusal_come_back_as_replies() {
        let post = autodiscover_post("user@example.com", "secret").unwrap();

        let (port, _) = serve_once(
            "HTTP/1.1 302 Found\r\nLocation: /next.xml\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        )
        .await;
        let reply = post(
            format!("http://127.0.0.1:{port}/autodiscover/autodiscover.xml"),
            request_xml("user@example.com"),
        )
        .await;
        assert_eq!(
            reply,
            Reply::Redirect(format!("http://127.0.0.1:{port}/next.xml"))
        );

        let (port, _) = serve_once(
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"exchange\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        )
        .await;
        let reply = post(
            format!("http://127.0.0.1:{port}/autodiscover/autodiscover.xml"),
            request_xml("user@example.com"),
        )
        .await;
        assert_eq!(reply, Reply::Denied);
    }
}
