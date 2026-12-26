//! Thin HTTP layer for WebDAV verbs. The `Transport` trait is the seam that
//! makes discovery/sync/push unit-testable against canned responses.

use crate::error::{CoreError, LimitKind, Result};
use crate::http_body;
use crate::net::proxy::Owner;
use crate::net::retry_after::NamedWait;

use super::origins::Origins;

const MAX_DAV_RESPONSE_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_DAV_URL_BYTES: usize = 16 * 1024;

pub(super) fn validated_dav_url(value: &str) -> Result<url::Url> {
    if value.len() > MAX_DAV_URL_BYTES {
        return Err(CoreError::CalDav("calendar URL is too long".into()));
    }
    let url = url::Url::parse(value)
        .map_err(|error| CoreError::CalDav(format!("invalid calendar URL: {error}")))?;
    let loopback = match url
        .host()
        .ok_or_else(|| CoreError::CalDav("calendar URL has no host".into()))?
    {
        url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    };
    let transport_is_safe = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !transport_is_safe {
        return Err(CoreError::CalDav(
            "calendar credentials require HTTPS (plain HTTP is allowed only on loopback)".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(CoreError::CalDav(
            "calendar URLs cannot contain credentials or fragments".into(),
        ));
    }
    Ok(url)
}

#[derive(Clone)]
pub enum DavAuth {
    Bearer(String),
    Basic(String, String),
}

impl std::fmt::Debug for DavAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bearer(_) => formatter
                .debug_tuple("Bearer")
                .field(&"[REDACTED]")
                .finish(),
            Self::Basic(_, _) => formatter
                .debug_tuple("Basic")
                .field(&"[REDACTED]")
                .field(&"[REDACTED]")
                .finish(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DavResponse {
    pub status: u16,
    pub etag: Option<String>,
    pub body: String,
    /// The DAV header: the WebDAV and CalDAV features the server supports,
    /// such as calendar-auto-schedule (RFC 6638 §2).
    pub dav: Option<String>,
}

impl DavResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// One WebDAV request. `depth` adds a Depth header when Some; `extra` carries
/// conditional headers (If-Match / If-None-Match).
#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    async fn request(
        &self,
        method: &str,
        url: &str,
        depth: Option<&str>,
        extra: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<DavResponse>;

    /// Let requests go to the origin of `home_set_url` too, which the server
    /// named as the account's home set, or refuse to.
    fn follow_home_set(&self, _home_set_url: &str) -> Result<()> {
        Err(CoreError::CalDav(
            "calendar href changed origin; refusing to forward credentials".into(),
        ))
    }
}

pub struct HttpTransport {
    client: reqwest::Client,
    auth: DavAuth,
    /// Boxed, as it is several times the size of the others.
    origins: Box<Origins>,
    wait: NamedWait,
}

impl HttpTransport {
    /// Bind credentials to the origin of `base_url`, and to the home set's
    /// once discovery follows it there. Other server-provided hrefs, persisted
    /// calendar URLs, and redirects can never forward them elsewhere.
    /// Requests go through the proxy of `owner`.
    pub fn new(owner: Owner, auth: DavAuth, base_url: &str) -> Result<Self> {
        let base_url = validated_dav_url(base_url)?;
        let client = crate::net::proxy::http_builder(owner)
            .user_agent("flectar-mail-caldav/0.1")
            .timeout(std::time::Duration::from_secs(45))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() > 5 {
                    attempt.error("too many CalDAV redirects")
                } else if attempt
                    .previous()
                    .last()
                    .is_none_or(|from| from.origin() != attempt.url().origin())
                {
                    attempt.error("CalDAV redirect changed origin")
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .map_err(|e| CoreError::CalDav(format!("http client: {e}")))?;
        Ok(Self {
            client,
            auth,
            origins: Box::new(Origins::new(base_url)),
            wait: NamedWait::default(),
        })
    }

    /// The transport of a saved connection, whose home set discovery found
    /// at `home_set_url`. One that may not be there is left out.
    pub fn with_home_set(self, home_set_url: &str) -> Self {
        if let Ok(home_set) = validated_dav_url(home_set_url) {
            self.origins.follow_home_set(&home_set);
        }
        self
    }

    /// The server's word to wait, while the wait it named goes on. No
    /// request goes out until it is over.
    pub(crate) fn asked_to_wait(&self) -> Option<CoreError> {
        self.wait.goes_on()
    }

    /// Whether a request to `url` would go out.
    #[cfg(test)]
    pub(crate) fn reaches(&self, url: &str) -> bool {
        self.origins.include(&url::Url::parse(url).unwrap())
    }
}

#[async_trait::async_trait]
impl Transport for HttpTransport {
    fn follow_home_set(&self, home_set_url: &str) -> Result<()> {
        if self
            .origins
            .follow_home_set(&validated_dav_url(home_set_url)?)
        {
            return Ok(());
        }
        Err(CoreError::CalDav(
            "calendar href changed origin; refusing to forward credentials".into(),
        ))
    }

    async fn request(
        &self,
        method: &str,
        url: &str,
        depth: Option<&str>,
        extra: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<DavResponse> {
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| CoreError::CalDav(format!("bad method {method}")))?;
        let url = validated_dav_url(url)?;
        if !self.origins.include(&url) {
            return Err(CoreError::CalDav(
                "calendar URL changed origin; refusing to forward credentials".into(),
            ));
        }
        if let Some(wait) = self.wait.goes_on() {
            return Err(wait);
        }
        // A calendar object is stored as iCalendar (RFC 4791 §5.3.2); every
        // other body is a WebDAV XML request.
        let content_type = if method == reqwest::Method::PUT {
            "text/calendar; charset=utf-8"
        } else {
            "application/xml; charset=utf-8"
        };
        let mut req = self.client.request(method, url);
        req = match &self.auth {
            DavAuth::Bearer(token) => req.bearer_auth(token),
            DavAuth::Basic(user, pass) => req.basic_auth(user, Some(pass)),
        };
        if let Some(d) = depth {
            req = req.header("Depth", d);
        }
        for (k, v) in extra {
            req = req.header(*k, *v);
        }
        if let Some(b) = body {
            req = req.header("Content-Type", content_type).body(b);
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                CoreError::Offline
            } else {
                CoreError::CalDav(format!("request: {}", e.without_url()))
            }
        })?;
        let status = resp.status().as_u16();
        if status == 401 {
            return Err(CoreError::NeedsReauth);
        }
        if let Some(wait) = self.wait.asked_by(&resp) {
            return Err(wait);
        }
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let dav = resp
            .headers()
            .get_all("dav")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .collect::<Vec<_>>();
        let dav = (!dav.is_empty()).then(|| dav.join(", "));
        let body =
            http_body::text(resp, MAX_DAV_RESPONSE_BODY_BYTES, "CalDAV response body").await?;
        if status == 403 && crate::carddav::google::over_calendar_limit(&body) {
            return Err(CoreError::RateLimited {
                service: "Google".into(),
                kind: LimitKind::Requests,
                retry_after: None,
                detail: "HTTP 403".into(),
            });
        }
        Ok(DavResponse {
            status,
            etag,
            body,
            dav,
        })
    }
}

/// Canned-response transport for tests: pops responses in order and records
/// every request it saw.
#[cfg(test)]
use std::collections::HashMap;

#[cfg(test)]
pub struct MockTransport {
    pub responses: std::sync::Mutex<std::collections::VecDeque<DavResponse>>,
    pub seen: std::sync::Mutex<Vec<(String, String, Option<String>)>>, // (method, url, body)
    pub headers_seen: std::sync::Mutex<Vec<HashMap<String, String>>>,
}

#[cfg(test)]
impl MockTransport {
    pub fn new(responses: Vec<DavResponse>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses.into()),
            seen: std::sync::Mutex::new(Vec::new()),
            headers_seen: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl Transport for MockTransport {
    fn follow_home_set(&self, _home_set_url: &str) -> Result<()> {
        Ok(())
    }

    async fn request(
        &self,
        method: &str,
        url: &str,
        depth: Option<&str>,
        extra: &[(&str, &str)],
        body: Option<String>,
    ) -> Result<DavResponse> {
        self.seen
            .lock()
            .unwrap()
            .push((method.to_string(), url.to_string(), body));
        let mut headers: HashMap<String, String> = extra
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if let Some(d) = depth {
            headers.insert("Depth".into(), d.to_string());
        }
        self.headers_seen.lock().unwrap().push(headers);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| CoreError::CalDav("mock transport exhausted".into()))
    }
}

#[cfg(test)]
mod url_tests {
    use super::*;

    #[test]
    fn dav_credentials_require_a_safe_url() {
        assert!(validated_dav_url("https://dav.example.test/cal/").is_ok());
        assert!(validated_dav_url("http://127.0.0.1:8080/cal/").is_ok());
        assert!(validated_dav_url("http://[::1]:8080/cal/").is_ok());
        for unsafe_url in [
            "http://dav.example.test/cal/",
            "ftp://dav.example.test/cal/",
            "https://user:secret@dav.example.test/cal/",
            "https://dav.example.test/cal/#private",
        ] {
            assert!(validated_dav_url(unsafe_url).is_err(), "{unsafe_url}");
        }
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// The Content-Type header a `method` request with a body goes out with.
    async fn content_type_of(method: &str) -> Option<String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/cal/event.ics", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\nbody") {
                let mut chunk = [0; 1024];
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the request ended early");
                request.extend_from_slice(&chunk[..read]);
            }
            let response = "HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, &url).unwrap();
        transport
            .request(method, &url, None, &[], Some("body".into()))
            .await
            .unwrap();
        server.await.unwrap().lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-type")
                .then(|| value.trim().to_owned())
        })
    }

    #[tokio::test]
    async fn events_are_sent_as_icalendar_and_queries_as_xml() {
        assert_eq!(
            content_type_of("PUT").await.as_deref(),
            Some("text/calendar; charset=utf-8")
        );
        for method in ["PROPFIND", "REPORT"] {
            assert_eq!(
                content_type_of(method).await.as_deref(),
                Some("application/xml; charset=utf-8"),
                "{method}"
            );
        }
    }

    /// Two servers: one that answers its first request with `answer`, whose
    /// `{other}` is the second's address, and one nothing may reach.
    async fn servers(
        answer: &'static str,
    ) -> (String, tokio::task::JoinHandle<()>, tokio::net::TcpListener) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let answer = answer.replace(
            "{other}",
            &format!("http://{}/", other.local_addr().unwrap()),
        );
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                let mut chunk = [0; 1024];
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the request ended early");
                request.extend_from_slice(&chunk[..read]);
            }
            stream.write_all(answer.as_bytes()).await.unwrap();
        });
        (url, server, other)
    }

    async fn nothing_arrived(other: &tokio::net::TcpListener) -> bool {
        let wait = std::time::Duration::from_millis(100);
        tokio::time::timeout(wait, other.accept()).await.is_err()
    }

    #[tokio::test]
    async fn the_password_stays_with_the_server_and_its_home_set() {
        let (url, _server, other) = servers("").await;
        let refused = format!("http://{}/", other.local_addr().unwrap());
        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, &url)
            .unwrap()
            .with_home_set(&refused);
        assert!(transport.follow_home_set(&refused).is_err());
        assert!(
            transport
                .request("PROPFIND", &refused, None, &[], None)
                .await
                .is_err()
        );
        assert!(nothing_arrived(&other).await);

        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, "https://caldav.icloud.com/")
            .unwrap()
            .with_home_set("https://p52-caldav.icloud.com/123/");
        assert!(transport.reaches("https://caldav.icloud.com/123/principal/"));
        assert!(transport.reaches("https://p52-caldav.icloud.com/123/home/a/"));
        assert!(!transport.reaches("https://p53-caldav.icloud.com/123/home/a/"));
        assert!(!transport.reaches("https://icloud.com/"));
    }

    #[tokio::test]
    async fn a_redirect_never_leaves_its_server() {
        let (url, server, other) = servers(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {other}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, &url).unwrap();
        assert!(
            transport
                .request("PROPFIND", &url, None, &[], None)
                .await
                .is_err()
        );
        server.await.unwrap();
        assert!(nothing_arrived(&other).await);
    }
}
