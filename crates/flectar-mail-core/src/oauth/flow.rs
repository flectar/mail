//! Authorization-code + PKCE flow over the localhost loopback redirect.
//! The browser is opened by the host via the `open_url` callback so this crate
//! remains independent of the UI toolkit and platform launcher.

use crate::error::{CoreError, Result};
use crate::models::Provider;
use crate::net::proxy::{Owner, SharedClient};
use crate::oauth::providers::{self, OAuthProviderConfig};
use crate::oauth::redirect::{
    LoopbackRedirectBroker, OAUTH_REDIRECT_TIMEOUT, OAuthRedirectBrokerHandle,
};
use crate::oauth::tokens::post_form;
use base64::Engine;
use sha2::Digest;

pub struct OAuthOutcome {
    pub email: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// The tenant a Microsoft account signed in from; see
    /// [`crate::models::AccountSettings::microsoft_tenant`].
    pub microsoft_tenant: Option<String>,
    pub access_token: String,
    pub expires_in: Option<i64>,
    pub refresh_token: Option<String>,
    pub client_id: String,
    pub client_secret: Option<String>,
    /// What Google granted, separated by spaces, where it said so. People can
    /// leave out single permissions on its page.
    pub granted: Option<String>,
}

impl OAuthOutcome {
    /// Whether the person left out the permission `scope`, a whole address.
    pub(crate) fn left_out(&self, scope: &str) -> bool {
        left_out(self.granted.as_deref(), scope)
    }
}

/// Whether `scope` isn't in what was `granted`. An answer that doesn't say
/// what was granted leaves nothing out (RFC 6749, section 5.1).
fn left_out(granted: Option<&str>, scope: &str) -> bool {
    granted.is_some_and(|granted| !granted.split_whitespace().any(|one| one == scope))
}

pub(crate) fn random_string(len: usize) -> String {
    use rand::Rng;
    let mut rng = rand::rng();
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    (0..len)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

#[derive(serde::Deserialize)]
struct ExchangeResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct OAuthIdentity {
    email: String,
    display_name: Option<String>,
    avatar_url: Option<String>,
}

fn valid_google_avatar_url(value: &str) -> Option<String> {
    let url = url::Url::parse(value).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    (url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (host == "googleusercontent.com" || host.ends_with(".googleusercontent.com")))
    .then(|| url.into())
}

pub async fn authorize(
    provider: Provider,
    open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
) -> Result<OAuthOutcome> {
    authorize_with(provider, &[], None, open_url).await
}

/// Like `authorize` but with additional scopes (incremental consent, e.g.
/// Google Calendar) and a login hint so re-consent lands on the right account.
pub async fn authorize_with(
    provider: Provider,
    extra_scopes: &[&str],
    login_hint: Option<&str>,
    open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
) -> Result<OAuthOutcome> {
    authorize_with_broker(
        provider,
        extra_scopes,
        login_hint,
        std::sync::Arc::new(LoopbackRedirectBroker::default()),
        open_url,
    )
    .await
}

pub async fn authorize_with_broker(
    provider: Provider,
    extra_scopes: &[&str],
    login_hint: Option<&str>,
    redirects: OAuthRedirectBrokerHandle,
    open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
) -> Result<OAuthOutcome> {
    let cfg = providers::for_provider(provider)
        .ok_or_else(|| CoreError::Auth("provider does not use oauth".into()))?;
    authorize_mail(provider, cfg, extra_scopes, login_hint, redirects, open_url).await
}

pub(crate) async fn authorize_mail(
    provider: Provider,
    cfg: &OAuthProviderConfig,
    extra_scopes: &[&str],
    login_hint: Option<&str>,
    redirects: OAuthRedirectBrokerHandle,
    open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
) -> Result<OAuthOutcome> {
    authorize_mail_with_stage(
        provider,
        cfg,
        extra_scopes,
        login_hint,
        redirects,
        open_url,
        |_| {},
    )
    .await
}

#[derive(Clone, Copy)]
pub(crate) enum AuthorizationStage {
    Callback,
    CodeExchange,
    Identity,
}

/// Report each stage after browser launch without passing callback or token
/// data to the observer.
pub(crate) async fn authorize_mail_with_stage(
    provider: Provider,
    cfg: &OAuthProviderConfig,
    extra_scopes: &[&str],
    login_hint: Option<&str>,
    redirects: OAuthRedirectBrokerHandle,
    open_url: impl FnOnce(String) -> std::result::Result<(), String> + Send,
    mut on_stage: impl FnMut(AuthorizationStage) + Send,
) -> Result<OAuthOutcome> {
    let mut scopes = cfg.scopes.to_vec();
    for extra in extra_scopes {
        if !scopes.contains(extra) {
            scopes.push(extra);
        }
    }

    // Google does not support custom-scheme or loopback browser redirects for
    // Android OAuth clients. The Android broker uses AuthorizationClient and
    // returns a Play-Services-managed access token instead. Play services
    // finds the OAuth client from the app's package and signing certificate,
    // so no client ID is needed or sent.
    //
    // With a login hint the platform authorizes that account only; without
    // one, as when an account is added, the person picks the account.
    if let Some(result) =
        authorize_platform_interactively(&*redirects, provider, &scopes, login_hint).await
    {
        let token = result?;
        let identity = google_identity_from_access_token(&token.access_token).await?;
        // The platform doesn't say whose token it returned, so its owner
        // comes from Google. A token for another account goes no further.
        platform_identity_matches(login_hint, &identity.email)?;
        // The marker keeps Google's spelling of the account, which is how
        // the device names it for every refresh after this one.
        let marker = crate::oauth::tokens::platform_google_marker(&scopes, Some(&identity.email))
            .map_err(|error| CoreError::Auth(error.to_string()))?;
        return Ok(OAuthOutcome {
            email: identity.email,
            display_name: identity.display_name,
            avatar_url: identity.avatar_url,
            microsoft_tenant: None,
            access_token: token.access_token,
            expires_in: token.expires_in,
            refresh_token: Some(marker),
            client_id: crate::oauth::tokens::PLATFORM_GOOGLE_CLIENT.to_owned(),
            client_secret: None,
            granted: None,
        });
    }

    let (client_id, client_secret) = crate::oauth::providers::resolve_credentials(provider)?;

    let verifier = random_string(64);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    let state = random_string(32);
    let nonce = random_string(32);

    // Begin listening before the browser opens. Mobile brokers can receive a
    // redirect almost immediately when an existing provider session skips UI.
    let redirect_session = redirects.begin(provider, &state).await?;
    let redirect_uri = redirect_session.redirect_uri().to_owned();

    let scopes = scopes.join(" ");
    let mut auth_url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&nonce={}&code_challenge={}&code_challenge_method=S256",
        cfg.auth_url,
        urlencode(&client_id),
        urlencode(&redirect_uri),
        urlencode(&scopes),
        urlencode(&state),
        urlencode(&nonce),
        urlencode(&challenge),
    );
    if provider == Provider::Gmail {
        // A grant widened for one feature keeps what others were granted: Drive asked for
        // after Calendar keeps Calendar, and the other way round.
        auth_url.push_str("&access_type=offline&prompt=consent&include_granted_scopes=true");
    }
    if let Some(hint) = login_hint {
        auth_url.push_str(&format!("&login_hint={}", urlencode(hint)));
    } else if provider == Provider::Microsoft {
        // Without a hint, an active Microsoft SSO session signs in silently as
        // whoever it belongs to - the user never sees a login page. Force the
        // account picker so signing in is an explicit, visible choice.
        auth_url.push_str("&prompt=select_account");
    }

    tracing::info!(
        ?provider,
        scopes = %scopes,
        "oauth: opening browser for sign-in"
    );
    open_url(auth_url)
        .map_err(|error| CoreError::Auth(format!("could not open sign-in browser: {error}")))?;

    on_stage(AuthorizationStage::Callback);
    let code = redirect_session
        .wait(OAUTH_REDIRECT_TIMEOUT)
        .await
        .inspect_err(|e| {
            tracing::warn!(?provider, category = e.code(), "oauth: no usable callback")
        })?;
    tracing::info!(?provider, "oauth: authorization code received");
    if code.state.as_deref() != Some(state.as_str()) {
        tracing::warn!(?provider, "oauth: state mismatch on callback");
        return Err(CoreError::Auth("oauth state mismatch".into()));
    }

    let mut form = vec![
        ("grant_type".to_string(), "authorization_code".to_string()),
        ("code".to_string(), code.code),
        ("redirect_uri".to_string(), redirect_uri),
        ("client_id".to_string(), client_id.clone()),
        ("code_verifier".to_string(), verifier),
    ];
    if let Some(cs) = client_secret.as_ref() {
        form.push(("client_secret".to_string(), cs.clone()));
    }
    // Microsoft issues single-resource access tokens. When the consent spans
    // more than one resource (e.g. the Graph Teams scope added at sign-in
    // alongside the outlook.office.com mail scopes), redeem the code
    // explicitly for the MAIL resource so the returned token's audience is
    // unambiguous. The refresh token stays multi-resource, so the extra
    // consented scopes are redeemed on demand later (see
    // `TokenProvider::access_token_for_scope`). Google has no such constraint
    // and is left to return a token covering every granted scope.
    if provider == Provider::Microsoft && !extra_scopes.is_empty() {
        form.push(("scope".to_string(), cfg.scopes.join(" ")));
    }

    on_stage(AuthorizationStage::CodeExchange);
    let body = post_form(Owner::App, cfg.token_url, &form)
        .await
        .inspect_err(|e| {
            tracing::warn!(
                ?provider,
                category = e.code(),
                "oauth: token endpoint unreachable"
            );
        })?;
    let tok = parse_exchange_response(provider, &body)
        .inspect_err(|error| tracing::warn!(?provider, %error, "oauth: token exchange rejected"))?;
    super::tokens::validate_token_fields(
        &tok.access_token,
        tok.expires_in,
        tok.refresh_token.as_deref(),
    )?;
    tracing::info!(
        ?provider,
        has_refresh_token = tok.refresh_token.is_some(),
        expires_in = ?tok.expires_in,
        "oauth: token exchange succeeded"
    );

    // Microsoft grants all it was asked for, and names it in other words.
    let granted = tok.scope.filter(|_| provider == Provider::Gmail);
    if left_out(granted.as_deref(), providers::GMAIL_SCOPE) {
        return Err(CoreError::Auth(
            "Google didn't let this app reach your mail; sign in again and allow access to Gmail on Google's page"
                .into(),
        ));
    }

    let id_token = tok.id_token.as_deref().ok_or_else(|| {
        CoreError::Auth(format!(
            "{} did not return an identity token",
            provider.as_str()
        ))
    })?;
    on_stage(AuthorizationStage::Identity);
    let verified = super::id_token::verify(provider, id_token, &client_id, &nonce).await?;
    let microsoft_tenant = verified.tenant;
    // Microsoft profile photos require a separate Graph token and are
    // deliberately left to the initials fallback. Google picture claims are
    // provider-scoped again before they reach the UI image loader.
    let identity = OAuthIdentity {
        email: verified.email,
        display_name: verified.display_name,
        avatar_url: verified
            .avatar_url
            .and_then(|url| valid_google_avatar_url(&url)),
    };

    if tok.refresh_token.is_none() {
        let message = match provider {
            Provider::Gmail => {
                "Google did not return an offline refresh token; revoke Flectar Mail access and reconnect"
            }
            Provider::Microsoft => {
                "Microsoft did not return an offline refresh token; reconnect and grant access"
            }
            Provider::Generic => unreachable!(),
        };
        return Err(CoreError::Auth(message.into()));
    }

    Ok(OAuthOutcome {
        email: identity.email,
        display_name: identity.display_name,
        avatar_url: identity.avatar_url,
        microsoft_tenant,
        access_token: tok.access_token,
        expires_in: tok.expires_in,
        refresh_token: tok.refresh_token,
        client_id,
        client_secret,
        granted,
    })
}

fn parse_exchange_response(provider: Provider, body: &str) -> Result<ExchangeResponse> {
    serde_json::from_str(body).map_err(|_| {
        if let Some(code) = refused_keys(body) {
            // Microsoft asks a web app for a secret, which Sign-in settings
            // has no field for, and a desktop app for none.
            let check = if provider == Provider::Microsoft {
                "check the client ID, and that the app is registered as a desktop app"
            } else {
                "check the client ID and the client secret in Sign-in settings"
            };
            return CoreError::Auth(format!(
                "the provider turned down the app keys ({code}); {check}"
            ));
        }
        super::tokens::token_response_error(
            body,
            "OAuth provider rejected the token exchange",
            "token exchange returned an invalid response",
        )
    })
}

/// The error code of a refusal that the client ID or secret causes. Google
/// calls a missing secret an invalid request, and names it in the description.
fn refused_keys(body: &str) -> Option<&'static str> {
    let answer: serde_json::Value = serde_json::from_str(body).ok()?;
    match answer["error"].as_str()? {
        "invalid_client" => Some("invalid_client"),
        "unauthorized_client" => Some("unauthorized_client"),
        "invalid_request"
            if answer["error_description"]
                .as_str()
                .is_some_and(|text| text.contains("client_secret")) =>
        {
            Some("invalid_request")
        }
        _ => None,
    }
}

async fn google_identity_from_access_token(access_token: &str) -> Result<OAuthIdentity> {
    const MAX_USERINFO_BODY_BYTES: usize = 1024 * 1024;
    #[derive(serde::Deserialize)]
    struct UserInfo {
        email: String,
        email_verified: bool,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        picture: Option<String>,
    }

    // Signing in belongs to no account yet, so it takes the app's proxy.
    static HTTP: SharedClient = SharedClient::new(|builder| {
        builder
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
    });
    let http = HTTP
        .get(Owner::App)
        .map_err(|error| CoreError::Network(format!("Google identity HTTP client: {error}")))?;
    let response = http
        .get("https://openidconnect.googleapis.com/v1/userinfo")
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|error| CoreError::Network(format!("Google identity request failed: {error}")))?;
    if !response.status().is_success() {
        return Err(CoreError::Auth(format!(
            "Google identity request was rejected (HTTP {})",
            response.status()
        )));
    }
    let body = crate::http_body::bytes(
        response,
        MAX_USERINFO_BODY_BYTES,
        "Google identity response",
    )
    .await?;
    let info: UserInfo = serde_json::from_slice(&body).map_err(|error| {
        CoreError::Auth(format!("Google identity response was invalid: {error}"))
    })?;
    if !info.email_verified {
        return Err(CoreError::Auth(
            "Google did not verify the mailbox email address".into(),
        ));
    }
    let email = super::id_token::valid_mailbox(&info.email)
        .ok_or_else(|| CoreError::Auth("Google did not return the mailbox email address".into()))?;
    Ok(OAuthIdentity {
        email,
        display_name: info
            .name
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty() && name.chars().count() <= 512),
        avatar_url: info
            .picture
            .filter(|url| url.len() <= 4 * 1024)
            .and_then(|url| valid_google_avatar_url(&url)),
    })
}

/// Ask the platform for a token interactively, for the account `login_hint`
/// names if there is one. When the platform can't use that account, as one
/// removed from the device or stored with a spelling the device doesn't
/// know, the person picks the account once instead, so that signing in
/// again doesn't name the same unusable account each time. The caller's
/// identity check then refuses a token for any other account.
async fn authorize_platform_interactively(
    redirects: &dyn crate::oauth::redirect::OAuthRedirectBroker,
    provider: Provider,
    scopes: &[&str],
    login_hint: Option<&str>,
) -> Option<Result<crate::oauth::redirect::PlatformAuthorization>> {
    let result = redirects
        .authorize_platform(provider, scopes, login_hint, true)
        .await;
    match result {
        Some(Err(error))
            if login_hint.is_some()
                && crate::oauth::redirect::is_platform_account_unavailable(&error) =>
        {
            tracing::info!(
                ?provider,
                "oauth: the named account isn't usable on this device; asking the person to pick"
            );
            redirects
                .authorize_platform(provider, scopes, None, true)
                .await
        }
        other => other,
    }
}

/// Whether a platform token whose owner Google reports as `signed_in` may
/// be used for the account at `expected`, if the request named one.
fn platform_identity_matches(expected: Option<&str>, signed_in: &str) -> Result<()> {
    match expected {
        Some(expected) if !crate::accounts::same_mailbox(expected, signed_in) => {
            Err(CoreError::Auth(format!(
                "signed in as {signed_in} but this account is {expected}"
            )))
        }
        _ => Ok(()),
    }
}

pub(crate) fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::redirect::{
        OAuthRedirectBroker, OAuthRedirectSession, PlatformAuthorization,
    };

    /// A platform sign-in service that turns every request down, and keeps
    /// the accounts it was asked for. With `named_unavailable` it can't use
    /// any account a request names. With `expected` it checks the provider
    /// and scopes of each request.
    #[derive(Default)]
    struct RefusingPlatform {
        asked_for: std::sync::Mutex<Vec<Option<String>>>,
        named_unavailable: bool,
        expected: Option<(Provider, &'static [&'static str])>,
    }

    #[async_trait::async_trait]
    impl OAuthRedirectBroker for RefusingPlatform {
        async fn begin(
            &self,
            _provider: Provider,
            _expected_state: &str,
        ) -> Result<Box<dyn OAuthRedirectSession>> {
            panic!("a platform sign-in opens no browser")
        }

        async fn authorize_platform(
            &self,
            provider: Provider,
            scopes: &[&str],
            account: Option<&str>,
            interactive: bool,
        ) -> Option<Result<PlatformAuthorization>> {
            assert!(interactive);
            if let Some((expected_provider, expected_scopes)) = self.expected {
                assert_eq!(provider, expected_provider);
                assert_eq!(scopes, expected_scopes);
            }
            self.asked_for
                .lock()
                .unwrap()
                .push(account.map(str::to_owned));
            if self.named_unavailable && account.is_some() {
                return Some(Err(CoreError::Auth(
                    crate::oauth::redirect::PLATFORM_ACCOUNT_UNAVAILABLE.into(),
                )));
            }
            Some(Err(CoreError::Auth("refused by the platform".into())))
        }
    }

    // Play services finds the Google client from the app's signing
    // certificate, so a missing client ID must not stop the request first.
    #[tokio::test]
    async fn platform_sign_in_asks_the_platform_without_a_client_id() {
        let error = authorize_with_broker(
            Provider::Gmail,
            &[],
            None,
            std::sync::Arc::new(RefusingPlatform {
                expected: Some((Provider::Gmail, providers::GOOGLE.scopes)),
                ..Default::default()
            }),
            |_| panic!("a platform sign-in opens no browser"),
        )
        .await
        .err()
        .expect("the platform refused");
        assert!(
            matches!(&error, CoreError::Auth(message) if message == "refused by the platform"),
            "{error}"
        );
    }

    // Adding an account names none, so the person picks one. Signing an
    // account in again names it, so no other account can answer.
    #[tokio::test]
    async fn platform_sign_in_names_the_account_it_is_for() {
        for hint in [None, Some("reader@example.test")] {
            let platform = std::sync::Arc::new(RefusingPlatform::default());
            let _ = authorize_with_broker(Provider::Gmail, &[], hint, platform.clone(), |_| {
                panic!("a platform sign-in opens no browser")
            })
            .await;
            // Any other refusal is final: the platform is asked once.
            assert_eq!(
                platform.asked_for.lock().unwrap().clone(),
                vec![hint.map(str::to_owned)]
            );
        }
    }

    // An account the device doesn't know by its stored name, or one removed
    // from the device, would otherwise ask for the same account each time
    // the person signs in again. The person picks once instead.
    #[tokio::test]
    async fn platform_sign_in_lets_the_person_pick_when_the_named_account_is_unusable() {
        let platform = std::sync::Arc::new(RefusingPlatform {
            named_unavailable: true,
            ..Default::default()
        });
        let error = authorize_with_broker(
            Provider::Gmail,
            &[],
            Some("John.Doe@gmail.com"),
            platform.clone(),
            |_| panic!("a platform sign-in opens no browser"),
        )
        .await
        .err()
        .expect("the platform refused");
        assert_eq!(
            platform.asked_for.lock().unwrap().clone(),
            vec![Some("John.Doe@gmail.com".to_owned()), None]
        );
        assert!(
            matches!(&error, CoreError::Auth(message) if message == "refused by the platform"),
            "{error}"
        );

        // Adding an account names none, so there is nothing to retry.
        let platform = std::sync::Arc::new(RefusingPlatform {
            named_unavailable: true,
            ..Default::default()
        });
        let _ = authorize_with_broker(Provider::Gmail, &[], None, platform.clone(), |_| {
            panic!("a platform sign-in opens no browser")
        })
        .await;
        assert_eq!(platform.asked_for.lock().unwrap().clone(), vec![None]);
    }

    #[test]
    fn a_platform_token_for_another_account_is_refused() {
        assert!(platform_identity_matches(None, "other@example.test").is_ok());
        assert!(
            platform_identity_matches(Some("reader@example.test"), "Reader@Example.test").is_ok()
        );
        // Google's own spellings of one Gmail address are the same account.
        assert!(
            platform_identity_matches(Some("john.doe@gmail.com"), "johndoe@googlemail.com").is_ok()
        );
        let error = platform_identity_matches(Some("reader@example.test"), "other@example.test")
            .unwrap_err();
        assert!(matches!(error, CoreError::Auth(_)), "{error}");
    }

    // Exercise the same entry point as the account chooser. Stop before a
    // browser opens, so a change to the requested resource fails offline.
    #[tokio::test]
    async fn adding_outlook_requests_only_graph_mail_and_sign_in_scopes() {
        use crate::accounts::credentials::DevelopmentFileCredentialStore;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let core = crate::Core::start_mail_ui_with_platform(
            crate::config::Paths::for_tests(dir.path()),
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
            Arc::new(RefusingPlatform {
                expected: Some((Provider::Microsoft, providers::GRAPH_MAIL.scopes)),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let result = core
            .start_oauth_with_calendar(Provider::Microsoft, false, |_| panic!("unexpected browser"))
            .await;
        assert!(
            matches!(result, Err(CoreError::Auth(message)) if message == "refused by the platform")
        );
        assert!(core.list_accounts().await.unwrap().is_empty());
    }

    #[test]
    fn exchange_errors_do_not_include_the_response() {
        for (body, expected) in [
            (
                r#"{"access_token":"fictional-value","expires_in":"invalid"}"#,
                "auth failed: token exchange returned an invalid response",
            ),
            (
                r#"{"error":"redirect_uri_mismatch","error_description":"reader@example.test"}"#,
                "auth failed: OAuth provider rejected the token exchange (redirect_uri_mismatch)",
            ),
            (
                r#"{"error":"fictional_value"}"#,
                "auth failed: OAuth provider rejected the token exchange",
            ),
        ] {
            let error = parse_exchange_response(Provider::Gmail, body).err();
            assert_eq!(error.unwrap().to_string(), expected);
        }
    }

    #[test]
    fn refused_app_keys_say_where_to_look() {
        for body in [
            r#"{"error":"invalid_client","error_description":"reader@example.test"}"#,
            r#"{"error":"unauthorized_client"}"#,
            r#"{"error":"invalid_request","error_description":"client_secret is missing."}"#,
        ] {
            let error = |provider| {
                let error = parse_exchange_response(provider, body).err().unwrap();
                error.to_string()
            };
            let google = error(Provider::Gmail);
            assert!(
                google.contains("client ID and the client secret"),
                "{google}"
            );
            assert!(!google.contains("reader@example.test"), "{google}");
            let microsoft = error(Provider::Microsoft);
            assert!(microsoft.contains("as a desktop app"), "{microsoft}");
            assert!(!microsoft.contains("client secret"), "{microsoft}");
        }
        let other = r#"{"error":"invalid_request","error_description":"code is missing."}"#;
        assert_eq!(
            parse_exchange_response(Provider::Gmail, other)
                .err()
                .unwrap()
                .to_string(),
            "auth failed: OAuth provider rejected the token exchange (invalid_request)"
        );
    }

    #[test]
    fn a_permission_the_answer_does_not_name_is_left_out() {
        let calendar = providers::GOOGLE_CALENDAR_SCOPE;
        let mail = providers::GMAIL_SCOPE;
        let both = format!("openid {calendar} {mail}");
        assert!(!left_out(Some(&both), mail));
        assert!(!left_out(Some(&both), calendar));
        assert!(left_out(Some(mail), calendar));
        // A narrower calendar permission isn't the one that was asked for.
        let narrower = format!("{mail} {calendar}.readonly");
        assert!(left_out(Some(&narrower), calendar));
        assert!(!left_out(None, mail));
    }

    #[test]
    fn google_identity_rejects_untrusted_picture_hosts() {
        assert!(valid_google_avatar_url("https://example.com/tracker.png").is_none());
        assert!(valid_google_avatar_url("https://lh3.googleusercontent.com/a/profile").is_some());
        assert!(
            valid_google_avatar_url("https://user:secret@lh3.googleusercontent.com/a").is_none()
        );
    }
}
