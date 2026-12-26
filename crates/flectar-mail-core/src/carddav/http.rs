//! Bounded HTTP transport for CardDAV's WebDAV methods.

pub use crate::caldav::DavAuth;
use crate::caldav::origins::Origins;
use crate::error::{CoreError, Result};
use crate::http_body;
use crate::net::proxy::Owner;
use crate::net::retry_after::NamedWait;

const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_URL_BYTES: usize = 16 * 1024;

pub fn validated_url(value: &str) -> Result<url::Url> {
    if value.len() > MAX_URL_BYTES {
        return Err(super::err("server URL is too long"));
    }
    let url = url::Url::parse(value).map_err(|e| super::err(format!("invalid server URL: {e}")))?;
    let loopback = match url
        .host()
        .ok_or_else(|| super::err("server URL has no host"))?
    {
        url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    };
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(super::err(
            "CardDAV credentials require HTTPS (plain HTTP is allowed only on loopback)",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(super::err(
            "CardDAV URLs cannot contain credentials or fragments",
        ));
    }
    Ok(url)
}

#[derive(Debug, Clone, Default)]
pub struct DavResponse {
    pub status: u16,
    pub etag: Option<String>,
    pub body: String,
    /// Where the server put what a POST created (RFC 5995).
    pub location: Option<String>,
}

impl DavResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    async fn request(
        &self,
        method: &str,
        url: &str,
        depth: Option<&str>,
        headers: &[(&str, &str)],
        content_type: Option<&str>,
        body: Option<String>,
    ) -> Result<DavResponse>;

    /// Let requests go to the origin of `home_set_url` too, which the server
    /// named as the account's home set, or refuse to.
    fn follow_home_set(&self, _home_set_url: &str) -> Result<()> {
        Err(super::err(
            "address-book href changed origin; refusing to forward credentials",
        ))
    }
}

pub struct HttpTransport {
    client: reqwest::Client,
    auth: DavAuth,
    origins: Origins,
    wait: NamedWait,
}

impl HttpTransport {
    /// Requests go through the proxy of `owner`, and `auth` only ever goes to
    /// the origin of `base_url`, and to the home set's once discovery follows
    /// it there.
    pub fn new(owner: Owner, auth: DavAuth, base_url: &str) -> Result<Self> {
        let base_url = validated_url(base_url)?;
        let client = crate::net::proxy::http_builder(owner)
            .user_agent("flectar-mail-carddav/0.1")
            .timeout(std::time::Duration::from_secs(45))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() >= 5 {
                    attempt.error("too many CardDAV redirects")
                } else if attempt
                    .previous()
                    .last()
                    .is_none_or(|from| from.origin() != attempt.url().origin())
                {
                    attempt.error("CardDAV redirect changed origin")
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .map_err(|e| super::err(format!("HTTP client: {e}")))?;
        Ok(Self {
            client,
            auth,
            origins: Origins::new(base_url),
            wait: NamedWait::default(),
        })
    }

    /// The transport of a saved connection, whose home set discovery found
    /// at `home_set_url`. One that may not be there is left out.
    pub fn with_home_set(self, home_set_url: &str) -> Self {
        if let Ok(home_set) = validated_url(home_set_url) {
            self.origins.follow_home_set(&home_set);
        }
        self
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
        if self.origins.follow_home_set(&validated_url(home_set_url)?) {
            return Ok(());
        }
        Err(super::err(
            "address-book href changed origin; refusing to forward credentials",
        ))
    }

    async fn request(
        &self,
        method: &str,
        url: &str,
        depth: Option<&str>,
        headers: &[(&str, &str)],
        content_type: Option<&str>,
        body: Option<String>,
    ) -> Result<DavResponse> {
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| super::err(format!("invalid HTTP method {method}")))?;
        let url = validated_url(url)?;
        if !self.origins.include(&url) {
            return Err(super::err(
                "CardDAV URL changed origin; refusing to forward credentials",
            ));
        }
        if let Some(wait) = self.wait.goes_on() {
            return Err(wait);
        }
        let mut request = match &self.auth {
            DavAuth::Bearer(token) => self.client.request(method, url).bearer_auth(token),
            DavAuth::Basic(username, password) => self
                .client
                .request(method, url)
                .basic_auth(username, Some(password)),
        };
        if let Some(depth) = depth {
            request = request.header("Depth", depth);
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(body) = body {
            request = request
                .header(
                    "Content-Type",
                    content_type.unwrap_or("application/xml; charset=utf-8"),
                )
                .body(body);
        }
        let response = request.send().await.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                CoreError::Offline
            } else {
                // The address holds the contact's path.
                super::err(format!("request failed: {}", e.without_url()))
            }
        })?;
        let status = response.status().as_u16();
        if status == 401 {
            return Err(CoreError::NeedsReauth);
        }
        if let Some(wait) = self.wait.asked_by(&response) {
            return Err(wait);
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let etag = header("etag");
        let location = header("location");
        let body = http_body::text(response, MAX_BODY_BYTES, "CardDAV response body").await?;
        Ok(DavResponse {
            status,
            etag,
            body,
            location,
        })
    }
}

#[cfg(test)]
pub type MockRequest = (
    String,
    String,
    Vec<(String, String)>,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[cfg(test)]
pub struct MockTransport {
    pub responses: std::sync::Mutex<std::collections::VecDeque<DavResponse>>,
    pub seen: std::sync::Mutex<Vec<MockRequest>>,
}

#[cfg(test)]
impl MockTransport {
    pub fn new(responses: Vec<DavResponse>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses.into()),
            seen: Default::default(),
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
        headers: &[(&str, &str)],
        content_type: Option<&str>,
        body: Option<String>,
    ) -> Result<DavResponse> {
        self.seen.lock().unwrap().push((
            method.into(),
            url.into(),
            headers
                .iter()
                .map(|(name, value)| ((*name).into(), (*value).into()))
                .collect(),
            content_type.map(str::to_owned),
            body,
            depth.map(str::to_owned),
        ));
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| super::err("mock transport exhausted"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
    async fn a_failed_request_keeps_its_address_out_of_the_error() {
        let (url, _server, _other) = servers("").await;
        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, &url).unwrap();
        let contact = format!("{url}books/me/ada.vcf?sync=hidden");
        let request = transport.request("GET", &contact, None, &[], None, None);
        assert_eq!(
            request.await.err().unwrap().to_string(),
            "carddav error: request failed: error sending request"
        );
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
                .request("PROPFIND", &refused, None, &[], None, None)
                .await
                .is_err()
        );
        assert!(nothing_arrived(&other).await);

        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, "https://contacts.icloud.com/")
            .unwrap()
            .with_home_set("https://p52-contacts.icloud.com/123/");
        assert!(transport.reaches("https://contacts.icloud.com/123/principal/"));
        assert!(transport.reaches("https://p52-contacts.icloud.com/123/home/a/"));
        assert!(!transport.reaches("https://p53-contacts.icloud.com/123/home/a/"));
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
                .request("PROPFIND", &url, None, &[], None, None)
                .await
                .is_err()
        );
        server.await.unwrap();
        assert!(nothing_arrived(&other).await);
    }

    /// The wait a server names holds for every request that follows.
    #[tokio::test]
    async fn a_server_that_named_a_wait_gets_no_further_request() {
        let (url, server, _other) = servers(
            "HTTP/1.1 503 Busy\r\nRetry-After: 60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, &url).unwrap();
        for _ in 0..2 {
            let answer = transport.request("PROPFIND", &url, None, &[], None, None);
            let Err(CoreError::RateLimited { retry_after, .. }) = answer.await else {
                panic!("the server asked to wait");
            };
            let wait = retry_after.unwrap().as_secs_f64();
            assert!((50.0..=60.0).contains(&wait), "{wait}");
        }
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_server_error_without_a_wait_is_an_answer() {
        let (url, _server, _other) =
            servers("HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        let auth = DavAuth::Basic("me".into(), "secret".into());
        let transport = HttpTransport::new(Owner::App, auth, &url).unwrap();
        let answer = transport.request("PROPFIND", &url, None, &[], None, None);
        assert_eq!(answer.await.unwrap().status, 503);
    }
}
