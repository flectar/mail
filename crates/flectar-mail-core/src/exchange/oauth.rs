//! Signing in to Exchange Server through the organization's sign-in page:
//! OAuth 2.0 with Active Directory Federation Services (AD FS), which
//! Exchange Server 2019 CU13 and later support (#809).
//!
//! Exchange names the sign-in page in its Bearer challenge
//! ([`Client::oauth_challenges`]), and AD FS lists its endpoints in its
//! OpenID Connect discovery document. The browser signs in with the
//! authorization code flow and PKCE (RFC 7636) and comes back to a loopback
//! address (RFC 8252 7.3). AD FS matches redirect addresses whole, port
//! included, so Flectar Mail's are fixed, and the organization's
//! administrator registers them with [`CLIENT_ID`] once. The tokens are for
//! the Exchange server, which AD FS knows as a Web API named by the
//! server's address.
//!
//! The browser trusts the sign-in page's certificate as the system does,
//! so requests to AD FS from here do too. Certificates imported for the
//! account are for its Exchange server.

use super::{Client, auth};
use crate::error::{CoreError, Result};
use crate::net::proxy::{Owner, SharedClient};
use crate::oauth::redirect::{OAUTH_REDIRECT_TIMEOUT, OAuthRedirectBrokerHandle};
use crate::oauth::tokens::{
    TokenIssuer, is_secure_url, post_form, token_response_error, validate_token_fields,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::Digest as _;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use url::Url;

/// Flectar Mail's client identifier at AD FS, as the organization's
/// administrator registers it, a native client application.
pub const CLIENT_ID: &str = "fa62b17e-b98d-4785-ad25-f26d8ed11119";

/// The ports of the redirect addresses registered with [`CLIENT_ID`],
/// `http://127.0.0.1:23614/` and `http://127.0.0.1:29341/`, the second for
/// when another program has the first. IANA assigns neither, and both are
/// below the ranges systems take ports for outgoing connections from.
pub const REDIRECT_PORTS: [u16; 2] = [23614, 29341];

/// What a sign-in asks for besides the Exchange server: a refresh token,
/// which keeps the account signed in, and the user's identity, the scopes
/// Microsoft has administrators grant clients of Exchange.
const SCOPE: &str = "openid offline_access";

/// The most AD FS's discovery document may take. It's a few kilobytes.
const MAX_DISCOVERY_BYTES: usize = 256 * 1024;

/// Where an Exchange server's users sign in, and what for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issuer {
    /// The page the browser opens.
    pub authorization_endpoint: Url,
    /// Where codes and refresh tokens turn into access tokens.
    pub token_endpoint: Url,
    /// What the tokens are for: the Exchange server's address with a slash,
    /// `https://mail.example.com/`, the identifier of the Web API Microsoft
    /// has administrators register for Exchange.
    pub resource: String,
}

impl Issuer {
    /// Where the account's access tokens are renewed.
    pub fn renewal(&self) -> TokenIssuer {
        TokenIssuer {
            token_url: self.token_endpoint.to_string(),
            resource: self.resource.clone(),
        }
    }
}

/// The tokens of a sign-in.
pub struct Granted {
    pub access_token: String,
    pub expires_in: Option<i64>,
    pub refresh_token: String,
}

impl fmt::Debug for Granted {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Granted")
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

/// The access token of a sign-in being checked. It isn't renewed: a server
/// that turns down a token it just got won't take any.
#[derive(Default)]
pub struct SignInToken(Mutex<Option<String>>);

impl SignInToken {
    pub fn set(&self, token: String) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(token);
    }
}

#[async_trait::async_trait]
impl super::Tokens for SignInToken {
    async fn access_token(&self, rejected: Option<&str>) -> Result<String> {
        let token = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match token {
            Some(token) if rejected != Some(token.as_str()) => Ok(token),
            Some(_) => Err(CoreError::Auth(
                "the Exchange server turned down the sign-in from the organization's sign-in page, which its administrator can look into".into(),
            )),
            None => Err(CoreError::Auth("not signed in yet".into())),
        }
    }
}

/// Find where the users of `client`'s server sign in. `owner`'s proxy
/// reaches AD FS.
pub async fn find_issuer(client: &Client, owner: Owner) -> Result<Issuer> {
    let server = &client.server.authority;
    let offered = client.oauth_challenges().await?;
    let page = auth::offered(&offered, "Bearer")
        .and_then(|bearer| bearer.param("authorization_uri"))
        .ok_or_else(|| {
            CoreError::Exchange(format!(
                "{server} doesn't offer signing in through the organization's sign-in page. Its administrator can turn it on, or sign in with a password"
            ))
        })?;
    let authority = adfs_authority(page, server)?;
    let (authorization_endpoint, token_endpoint) = discover(&authority, owner).await?;
    Ok(Issuer {
        authorization_endpoint,
        token_endpoint,
        resource: resource_of(&client.server.url),
    })
}

/// Sign in in the browser, which `open_url` opens, and come back to the
/// first of `ports` that's free. `owner`'s proxy reaches AD FS.
pub async fn sign_in(
    issuer: &Issuer,
    ports: &[u16],
    redirects: &OAuthRedirectBrokerHandle,
    owner: Owner,
    open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
) -> Result<Granted> {
    let verifier = crate::oauth::flow::random_string(64);
    let challenge = URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    let state = crate::oauth::flow::random_string(32);
    // The listener is up before the browser opens.
    let session = redirects.begin_loopback(ports, &state).await?;
    let redirect_uri = session.redirect_uri().to_owned();
    open_url(authorization_url(issuer, &redirect_uri, &state, &challenge))
        .map_err(|error| CoreError::Auth(format!("could not open sign-in browser: {error}")))?;
    let code = session.wait(OAUTH_REDIRECT_TIMEOUT).await?;
    if code.state.as_deref() != Some(state.as_str()) {
        return Err(CoreError::Auth("oauth state mismatch".into()));
    }
    let form = [
        ("grant_type", "authorization_code"),
        ("code", code.code.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("client_id", CLIENT_ID),
        ("code_verifier", verifier.as_str()),
        ("resource", issuer.resource.as_str()),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()));
    let body = post_form(owner, issuer.token_endpoint.as_str(), &form).await?;
    granted(&body)
}

/// The tokens of an answer of AD FS's token endpoint, which must hold a
/// refresh token: without one the account would sign in again each hour.
fn granted(body: &str) -> Result<Granted> {
    #[derive(serde::Deserialize)]
    struct Answer {
        access_token: String,
        #[serde(default)]
        expires_in: Option<i64>,
        #[serde(default)]
        refresh_token: Option<String>,
    }
    let answer: Answer = serde_json::from_str(body).map_err(|_| {
        token_response_error(
            body,
            "the organization's sign-in server turned down the sign-in",
            "the organization's sign-in server answered in a way Flectar Mail can't read",
        )
    })?;
    validate_token_fields(
        &answer.access_token,
        answer.expires_in,
        answer.refresh_token.as_deref(),
    )?;
    let refresh_token = answer.refresh_token.ok_or_else(|| {
        CoreError::Auth(
            "the organization's sign-in server didn't let Flectar Mail stay signed in. Its administrator can allow it".into(),
        )
    })?;
    Ok(Granted {
        access_token: answer.access_token,
        expires_in: answer.expires_in,
        refresh_token,
    })
}

/// Whether `page`, the sign-in page a Bearer challenge names, is one of
/// AD FS, where accounts sign in through the organization's sign-in page.
pub(super) fn is_adfs_page(page: &str) -> bool {
    adfs_authority(page, "").is_ok()
}

/// The AD FS service the sign-in page `page`, which `server` named, is part
/// of: the address its endpoints are under, `https://adfs.example.com/adfs/`.
fn adfs_authority(page: &str, server: &str) -> Result<Url> {
    let Some(mut url) = Url::parse(page)
        .ok()
        .filter(|url| is_secure_url(url) && url.username().is_empty() && url.password().is_none())
    else {
        return Err(CoreError::Exchange(format!(
            "{server} named a sign-in page that isn't a secure address"
        )));
    };
    // AD FS serves everything under /adfs/. Other pages, as Microsoft
    // Entra ID's for Exchange with hybrid modern authentication, take what
    // Flectar Mail can't send yet.
    if !url.path().to_ascii_lowercase().starts_with("/adfs/") {
        return Err(CoreError::Exchange(format!(
            "{server} signs in at {}, which Flectar Mail can't use for Exchange Server yet. Sign in with a password",
            url.host_str().unwrap_or_default()
        )));
    }
    url.set_path("/adfs/");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// The authorization and token endpoints AD FS at `authority` lists in its
/// discovery document, which must be on the same server.
async fn discover(authority: &Url, owner: Owner) -> Result<(Url, Url)> {
    #[derive(serde::Deserialize)]
    struct Document {
        authorization_endpoint: String,
        token_endpoint: String,
    }
    static HTTP: SharedClient = SharedClient::new(|builder| {
        builder
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(crate::net::proxy::USER_AGENT)
    });
    let host = authority.host_str().unwrap_or_default();
    let url = authority
        .join(".well-known/openid-configuration")
        .map_err(|_| CoreError::Exchange(format!("{host} has no sign-in settings")))?;
    let http = HTTP
        .get(owner)
        .map_err(|error| CoreError::Network(format!("couldn't set up a connection: {error}")))?;
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|error| CoreError::Network(format!("couldn't reach {host}: {error}")))?;
    let status = response.status();
    if !status.is_success() {
        return Err(CoreError::Exchange(format!(
            "{host} answered {status} when asked for its sign-in settings"
        )));
    }
    let body =
        crate::http_body::bytes(response, MAX_DISCOVERY_BYTES, "AD FS sign-in settings").await?;
    let unlisted = || CoreError::Exchange(format!("{host} didn't list its sign-in endpoints"));
    let document: Document = serde_json::from_slice(&body).map_err(|_| unlisted())?;
    let endpoint = |listed: &str| {
        Url::parse(listed)
            .ok()
            .filter(|url| same_server(url, authority) && url.username().is_empty())
            .ok_or_else(unlisted)
    };
    Ok((
        endpoint(&document.authorization_endpoint)?,
        endpoint(&document.token_endpoint)?,
    ))
}

/// The page the browser opens to sign in.
fn authorization_url(issuer: &Issuer, redirect_uri: &str, state: &str, challenge: &str) -> String {
    use crate::oauth::flow::urlencode;
    let parameters = [
        ("client_id", CLIENT_ID),
        ("response_type", "code"),
        ("redirect_uri", redirect_uri),
        ("resource", issuer.resource.as_str()),
        ("scope", SCOPE),
        ("state", state),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
    ]
    .map(|(name, value)| format!("{name}={}", urlencode(value)))
    .join("&");
    let endpoint = &issuer.authorization_endpoint;
    let separator = if endpoint.query().is_some() { '&' } else { '?' };
    format!("{endpoint}{separator}{parameters}")
}

/// What tokens for the server at `url` are for: its address with a slash.
fn resource_of(url: &Url) -> String {
    format!("{}/", url.origin().ascii_serialization())
}

fn same_server(url: &Url, other: &Url) -> bool {
    url.scheme() == other.scheme()
        && url.host() == other.host()
        && url.port_or_known_default() == other.port_or_known_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issuer() -> Issuer {
        Issuer {
            authorization_endpoint: Url::parse("https://adfs.example.com/adfs/oauth2/authorize/")
                .unwrap(),
            token_endpoint: Url::parse("https://adfs.example.com/adfs/oauth2/token/").unwrap(),
            resource: "https://mail.example.com/".into(),
        }
    }

    #[test]
    fn the_sign_in_page_names_its_ad_fs_service() {
        let authority = adfs_authority(
            "https://adfs.example.com/adfs/oauth2/authorize/",
            "mail.example.com",
        )
        .unwrap();
        assert_eq!(authority.as_str(), "https://adfs.example.com/adfs/");
        let authority = adfs_authority(
            "https://ADFS.example.com:8443/ADFS/oauth2/authorize?x=1#y",
            "mail.example.com",
        )
        .unwrap();
        assert_eq!(authority.as_str(), "https://adfs.example.com:8443/adfs/");

        // Microsoft Entra ID's page, as Exchange with hybrid modern
        // authentication names it, isn't one.
        let error = adfs_authority(
            "https://login.windows.net/common/oauth2/authorize",
            "mail.example.com",
        )
        .unwrap_err();
        assert!(error.to_string().contains("login.windows.net"), "{error}");
        for insecure in [
            "http://adfs.example.com/adfs/oauth2/authorize/",
            "https://user@adfs.example.com/adfs/oauth2/authorize/",
            "not a page",
        ] {
            let error = adfs_authority(insecure, "mail.example.com").unwrap_err();
            assert!(
                error.to_string().contains("isn't a secure address"),
                "{error}"
            );
        }
        // Plain HTTP goes no further than this device.
        assert!(adfs_authority("http://127.0.0.1:8080/adfs/oauth2/authorize/", "x").is_ok());
    }

    #[test]
    fn the_browser_asks_for_a_code_for_the_exchange_server() {
        let url = authorization_url(
            &issuer(),
            "http://127.0.0.1:23614/",
            "the-state",
            "the-challenge",
        );
        let url = Url::parse(&url).unwrap();
        assert_eq!(url.path(), "/adfs/oauth2/authorize/");
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        let expected = [
            ("client_id", CLIENT_ID),
            ("response_type", "code"),
            ("redirect_uri", "http://127.0.0.1:23614/"),
            ("resource", "https://mail.example.com/"),
            ("scope", "openid offline_access"),
            ("state", "the-state"),
            ("code_challenge", "the-challenge"),
            ("code_challenge_method", "S256"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(pairs, expected);
        // Spaces are %20, as every server reads them.
        assert!(url.as_str().contains("scope=openid%20offline_access"));
    }

    #[test]
    fn tokens_are_for_the_server_at_its_address() {
        let url = Url::parse("https://Mail.Example.com/EWS/Exchange.asmx").unwrap();
        assert_eq!(resource_of(&url), "https://mail.example.com/");
        let url = Url::parse("https://mail.example.com:8443/EWS/Exchange.asmx").unwrap();
        assert_eq!(resource_of(&url), "https://mail.example.com:8443/");
    }

    #[test]
    fn a_sign_in_keeps_its_refresh_token() {
        let granted = granted(
            r#"{"access_token":"a.b.c","token_type":"bearer","expires_in":3600,"refresh_token":"r","refresh_token_expires_in":28800,"id_token":"i"}"#,
        )
        .unwrap();
        assert_eq!(granted.access_token, "a.b.c");
        assert_eq!(granted.expires_in, Some(3600));
        assert_eq!(granted.refresh_token, "r");
        assert!(!format!("{granted:?}").contains("a.b.c"));

        let error = granted_error(r#"{"access_token":"a.b.c","expires_in":3600}"#);
        assert!(error.contains("stay signed in"), "{error}");
        let error = granted_error(
            r#"{"error":"invalid_grant","error_description":"MSIS9612: secret words"}"#,
        );
        assert!(error.contains("(invalid_grant)"), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    fn granted_error(body: &str) -> String {
        granted(body).unwrap_err().to_string()
    }
}
