use crate::{
    error::{CoreError, Result},
    models::Provider,
    oauth::loopback::{AuthCode, LoopbackServer},
};
use async_trait::async_trait;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Give people enough time to finish account selection, consent, and MFA.
pub const OAUTH_REDIRECT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Access token returned by a platform authorization service such as Google
/// Play Services. Native mobile authorization does not expose a reusable
/// refresh token to the application; the platform must be asked for a fresh
/// access token when this one expires.
pub struct PlatformAuthorization {
    pub access_token: String,
    pub expires_in: Option<i64>,
}

/// What a platform authorization fails with when the platform can't use
/// the account it named: one that isn't on the device, is spelled otherwise
/// there, or isn't signed in. An interactive request then lets the person
/// pick.
pub const PLATFORM_ACCOUNT_UNAVAILABLE: &str = "this device can't use this Google account; check that it's signed in on the device, or sign in again";

/// Whether `error` says the account a platform authorization named can't
/// be used there.
pub fn is_platform_account_unavailable(error: &CoreError) -> bool {
    matches!(error, CoreError::Auth(message) if message == PLATFORM_ACCOUNT_UNAVAILABLE)
}

#[async_trait]
pub trait OAuthRedirectSession: Send {
    fn redirect_uri(&self) -> &str;
    async fn wait(self: Box<Self>, timeout: Duration) -> Result<AuthCode>;
}

#[async_trait]
pub trait OAuthRedirectBroker: Send + Sync {
    async fn begin(
        &self,
        provider: Provider,
        expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>>;

    /// Begin a browser sign-in that comes back to `http://127.0.0.1:PORT/`
    /// at the first of `ports` that's free, for an identity server that
    /// matches redirect addresses whole, port included, as AD FS does.
    async fn begin_loopback(
        &self,
        _ports: &[u16],
        _expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>> {
        Err(CoreError::Auth(
            "this device can't sign in through an organization's sign-in page yet".into(),
        ))
    }

    /// Use a platform-native authorization API when one exists. `None` means
    /// this broker only supports browser redirects. A non-interactive request
    /// must return `NeedsReauth` rather than opening account or consent UI.
    ///
    /// `account` is the address of the account the token is for. With one,
    /// the platform must authorize that account and no other. Without one,
    /// which only an interactive request for a new account may send, the
    /// person picks the account, even when the app already holds a grant
    /// from another one.
    async fn authorize_platform(
        &self,
        _provider: Provider,
        _scopes: &[&str],
        _account: Option<&str>,
        _interactive: bool,
    ) -> Option<Result<PlatformAuthorization>> {
        None
    }

    /// Forward a browser callback that could not reach the local listener.
    ///
    /// This is useful when the browser and application run in different
    /// network namespaces, as can happen with containers and remote desktops.
    fn submit_redirect(&self, _uri: &str) -> Result<()> {
        Err(CoreError::Auth(
            "pasted browser callbacks are not supported on this platform".into(),
        ))
    }
}

pub type OAuthRedirectBrokerHandle = Arc<dyn OAuthRedirectBroker>;

/// Single-use, expiring verifier shared by redirect brokers. A rejected
/// callback does not consume the transaction, but the first one with the
/// sign-in's state does, so browser retries cannot redeem the same request
/// twice.
pub struct OAuthRedirectGuard {
    expected_state: String,
    expires_at: Instant,
    consumed: bool,
}

impl OAuthRedirectGuard {
    pub fn new(expected_state: impl Into<String>, lifetime: Duration) -> Self {
        Self {
            expected_state: expected_state.into(),
            expires_at: Instant::now() + lifetime,
            consumed: false,
        }
    }

    /// The provider's answer in `uri`: its code, or why the sign-in ends
    /// without one. The outer error is for a callback that isn't an answer to
    /// this sign-in, which goes on waiting.
    pub fn accept(&mut self, uri: &str) -> Result<Result<AuthCode>> {
        if self.consumed {
            return Err(CoreError::Auth(
                "OAuth callback is expired or already used".into(),
            ));
        }
        if Instant::now() >= self.expires_at {
            return Err(CoreError::Auth("OAuth callback has expired".into()));
        }
        let uri = url::Url::parse(uri)
            .map_err(|_| CoreError::Auth("OAuth redirect URI is invalid".into()))?;
        let mut code = None;
        let mut state = None;
        let mut error = None;
        for (key, value) in uri.query_pairs() {
            match key.as_ref() {
                "code" => code = Some(value.into_owned()),
                "state" => state = Some(value.into_owned()),
                "error" => error = Some(value.into_owned()),
                _ => {}
            }
        }
        // The state comes first: any page or app can open such an address, and
        // only the provider's answer may end the sign-in.
        if state.as_deref() != Some(self.expected_state.as_str()) {
            return Err(CoreError::Auth("oauth state mismatch".into()));
        }
        self.consumed = true;
        Ok(answer(error, code, state))
    }
}

/// What a provider's redirect calls its errors, in RFC 6749 (section 4.1.2.1)
/// and OpenID Connect Core (section 3.1.2.6), and Google's own two.
const ERRORS: &[&str] = &[
    "invalid_request",
    "unauthorized_client",
    "access_denied",
    "unsupported_response_type",
    "invalid_scope",
    "server_error",
    "temporarily_unavailable",
    "interaction_required",
    "login_required",
    "account_selection_required",
    "consent_required",
    "invalid_request_uri",
    "invalid_request_object",
    "request_not_supported",
    "request_uri_not_supported",
    "registration_not_supported",
    "admin_policy_enforced",
    "org_internal",
];

/// The provider's `error` in its redirect, by name only where it is a known
/// one: an address can hold any words. The window looks for the code at the
/// end, so it stays there.
fn refused(error: &str) -> CoreError {
    CoreError::Auth(match error {
        "access_denied" => format!("access wasn't allowed on the sign-in page: {error}"),
        error if ERRORS.contains(&error) => format!("oauth error: {error}"),
        _ => "the sign-in page returned an error".to_owned(),
    })
}

/// The provider's answer to a sign-in, from a redirect with its state. An
/// error beside a code is an error.
pub(super) fn answer(
    error: Option<String>,
    code: Option<String>,
    state: Option<String>,
) -> Result<AuthCode> {
    match (error, code) {
        (Some(error), _) => Err(refused(&error)),
        (None, Some(code)) => Ok(AuthCode { code, state }),
        (None, None) => Err(CoreError::Auth(
            "the sign-in page came back without an answer; try again".into(),
        )),
    }
}

#[derive(Default)]
pub struct LoopbackRedirectBroker {
    pending: Arc<Mutex<Option<PendingRedirect>>>,
}

struct PendingRedirect {
    redirect_uri: String,
    expected_state: String,
    guard: OAuthRedirectGuard,
    sender: Option<tokio::sync::oneshot::Sender<Result<AuthCode>>>,
}

struct LoopbackRedirectSession {
    redirect_uri: String,
    server: LoopbackServer,
    manual_redirect: tokio::sync::oneshot::Receiver<Result<AuthCode>>,
    expected_state: String,
    pending: Arc<Mutex<Option<PendingRedirect>>>,
}

impl LoopbackRedirectBroker {
    /// Wait for the redirect to `redirect_uri` on `server`, or for one
    /// pasted from the browser.
    fn listen(
        &self,
        server: LoopbackServer,
        redirect_uri: String,
        expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>> {
        let (sender, manual_redirect) = tokio::sync::oneshot::channel();
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| CoreError::Auth("OAuth callback state is unavailable".into()))?;
        if pending.is_some() {
            return Err(CoreError::Auth(
                "another browser authorization is already in progress".into(),
            ));
        }
        *pending = Some(PendingRedirect {
            redirect_uri: redirect_uri.clone(),
            expected_state: expected_state.to_owned(),
            guard: OAuthRedirectGuard::new(expected_state, OAUTH_REDIRECT_TIMEOUT),
            sender: Some(sender),
        });
        Ok(Box::new(LoopbackRedirectSession {
            redirect_uri,
            server,
            manual_redirect,
            expected_state: expected_state.to_owned(),
            pending: self.pending.clone(),
        }))
    }
}

#[async_trait]
impl OAuthRedirectBroker for LoopbackRedirectBroker {
    async fn begin(
        &self,
        provider: Provider,
        expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>> {
        let server = LoopbackServer::bind().await?;
        let redirect_uri = match provider {
            Provider::Gmail => server.ipv4_redirect_uri(),
            Provider::Microsoft => server.localhost_redirect_uri(),
            Provider::Generic => return Err(CoreError::Auth("provider does not use oauth".into())),
        };
        self.listen(server, redirect_uri, expected_state)
    }

    async fn begin_loopback(
        &self,
        ports: &[u16],
        expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>> {
        for &port in ports {
            match LoopbackServer::bind_ipv4(port).await {
                Ok(server) => {
                    let redirect_uri = server.ipv4_redirect_uri();
                    return self.listen(server, redirect_uri, expected_state);
                }
                Err(error) => {
                    tracing::debug!(port, %error, "oauth: loopback port unavailable");
                }
            }
        }
        let ports = ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(" or ");
        Err(CoreError::Auth(format!(
            "the sign-in page can only come back to Flectar Mail at port {ports} of this device, and other programs are using it. Close them and try again"
        )))
    }

    fn submit_redirect(&self, uri: &str) -> Result<()> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| CoreError::Auth("OAuth callback state is unavailable".into()))?;
        let pending = pending
            .as_mut()
            .ok_or_else(|| CoreError::Auth("no browser authorization is in progress".into()))?;
        if !same_redirect_endpoint(uri, &pending.redirect_uri) {
            return Err(CoreError::Auth(
                "paste the complete localhost address from the final browser page".into(),
            ));
        }
        let answer = pending.guard.accept(uri)?;
        let sender = pending
            .sender
            .take()
            .ok_or_else(|| CoreError::Auth("OAuth callback is expired or already used".into()))?;
        sender
            .send(answer)
            .map_err(|_| CoreError::Auth("browser authorization is no longer active".into()))
    }
}

#[async_trait]
impl OAuthRedirectSession for LoopbackRedirectSession {
    fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    async fn wait(mut self: Box<Self>, timeout: Duration) -> Result<AuthCode> {
        tokio::select! {
            result = self.server.wait_for_code(&self.expected_state, timeout) => result,
            result = tokio::time::timeout(timeout, &mut self.manual_redirect) => {
                result
                    .map_err(|_| CoreError::Auth("sign-in timed out".into()))?
                    .map_err(|_| CoreError::Auth("browser authorization is no longer active".into()))?
            }
        }
    }
}

impl Drop for LoopbackRedirectSession {
    fn drop(&mut self) {
        let Ok(mut pending) = self.pending.lock() else {
            return;
        };
        if pending
            .as_ref()
            .is_some_and(|pending| pending.expected_state == self.expected_state)
        {
            *pending = None;
        }
    }
}

/// What a callback to an address of the app's own did.
#[derive(Debug, Eq, PartialEq)]
pub enum Delivered {
    /// It ended the sign-in that waits for it, well or not.
    Answered,
    /// It belongs to a sign-in that ended with the process that began it.
    CutOff,
}

/// Browser sign-ins that come back to an address of the app's own, which the
/// system hands to the app. One waits at a time.
///
/// The system can end the app while the browser is in front. What a callback
/// needs is gone then, so `record` keeps the state of the sign-in on the
/// device, and the next process can say why it didn't work. If it closes only the
/// window, the sign-in ends with the window, and a late answer is refused
/// without a word.
pub struct AppRedirects {
    waiting: Arc<Mutex<Option<Waiting>>>,
    record: PathBuf,
}

struct Waiting {
    redirect_uri: String,
    guard: OAuthRedirectGuard,
    sender: tokio::sync::oneshot::Sender<Result<AuthCode>>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Record {
    state: String,
    expires_at_ms: u64,
}

struct AppRedirectSession {
    waiting: Arc<Mutex<Option<Waiting>>>,
    record: PathBuf,
    redirect_uri: String,
    expected_state: String,
    answer: tokio::sync::oneshot::Receiver<Result<AuthCode>>,
}

impl AppRedirects {
    pub fn new(record: PathBuf) -> Self {
        Self {
            waiting: Arc::default(),
            record,
        }
    }

    pub fn begin(
        &self,
        redirect_uri: String,
        expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.is_some() {
            return Err(CoreError::Auth(
                "another browser authorization is already in progress".into(),
            ));
        }
        write_record(&self.record, expected_state)?;
        let (sender, answer) = tokio::sync::oneshot::channel();
        *waiting = Some(Waiting {
            redirect_uri: redirect_uri.clone(),
            guard: OAuthRedirectGuard::new(expected_state, OAUTH_REDIRECT_TIMEOUT),
            sender,
        });
        Ok(Box::new(AppRedirectSession {
            waiting: self.waiting.clone(),
            record: self.record.clone(),
            redirect_uri,
            expected_state: expected_state.to_owned(),
            answer,
        }))
    }

    /// Take a callback the system handed to the app. The state says whether it is
    /// the answer to the sign-in that waits. Its address must then be the one
    /// the provider was sent (RFC 8252, section 8.10), in whatever escapes, or
    /// the sign-in ends without its code.
    pub fn deliver(&self, uri: &str) -> Result<Delivered> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(current) = waiting.as_mut() else {
            return self.cut_off(uri);
        };
        let mut answer = current.guard.accept(uri)?;
        if !same_app_address(uri, &current.redirect_uri) {
            answer = Err(unexpected_redirect(uri, &current.redirect_uri));
        }
        if let Some(current) = waiting.take() {
            current
                .sender
                .send(answer)
                .map_err(|_| CoreError::Auth("browser authorization is no longer active".into()))?;
        }
        Ok(Delivered::Answered)
    }

    /// Whether `uri` answers the sign-in of the process before this one, once.
    fn cut_off(&self, uri: &str) -> Result<Delivered> {
        let over = || CoreError::Auth("OAuth callback is expired or already used".into());
        let record = std::fs::read(&self.record).map_err(|_| over())?;
        let record: Record = serde_json::from_slice(&record).map_err(|_| over())?;
        let left = Duration::from_millis(record.expires_at_ms.saturating_sub(now_ms()));
        // Only the provider knows the state, so nothing else brings this up.
        let _ = OAuthRedirectGuard::new(record.state, left).accept(uri)?;
        let _ = std::fs::remove_file(&self.record);
        Ok(Delivered::CutOff)
    }
}

/// Whether two addresses of the app's own are the same but for their escapes
/// and what follows the path. The hash in Microsoft's holds `/`, `+` and `=`,
/// which can come back as they are or escaped.
fn same_app_address(candidate: &str, expected: &str) -> bool {
    let (Ok(candidate), Ok(expected)) = (url::Url::parse(candidate), url::Url::parse(expected))
    else {
        return false;
    };
    let path =
        |uri: &url::Url| percent_encoding::percent_decode_str(uri.path()).collect::<Vec<_>>();
    candidate.scheme() == expected.scheme()
        && candidate.host_str() == expected.host_str()
        && path(&candidate) == path(&expected)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_millis() as u64)
}

fn write_record(path: &Path, state: &str) -> Result<()> {
    let record = serde_json::to_vec(&Record {
        state: state.to_owned(),
        expires_at_ms: now_ms().saturating_add(OAUTH_REDIRECT_TIMEOUT.as_millis() as u64),
    })?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let written = path.with_extension("tmp");
    std::fs::write(&written, record)?;
    std::fs::rename(written, path)?;
    Ok(())
}

#[async_trait]
impl OAuthRedirectSession for AppRedirectSession {
    fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    async fn wait(mut self: Box<Self>, timeout: Duration) -> Result<AuthCode> {
        tokio::time::timeout(timeout, &mut self.answer)
            .await
            .map_err(|_| CoreError::Auth("sign-in timed out".into()))?
            .map_err(|_| CoreError::Auth("browser authorization is no longer active".into()))?
    }
}

/// However the sign-in ends, by Cancel as well, the next one can begin.
impl Drop for AppRedirectSession {
    fn drop(&mut self) {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting
            .as_ref()
            .is_none_or(|waiting| waiting.guard.expected_state == self.expected_state)
        {
            *waiting = None;
            let _ = std::fs::remove_file(&self.record);
        }
    }
}

/// Whether the provider's answer in `uri` came back to `redirect_uri`, an
/// address in a scheme of the app's own. The two have to be the same
/// (RFC 8252, section 8.10), but Microsoft adds a slash to a redirect address
/// without a path.
pub fn is_redirect_to(uri: &str, redirect_uri: &str) -> bool {
    let address = uri.split(['?', '#']).next().unwrap_or_default();
    address == redirect_uri
        || (address.strip_suffix('/') == Some(redirect_uri)
            && url::Url::parse(redirect_uri).is_ok_and(|redirect| redirect.path().is_empty()))
}

/// The error for an answer at another address than `redirect_uri`. The log
/// gets what differs, but no part of the address, which can hold anything.
pub fn unexpected_redirect(uri: &str, redirect_uri: &str) -> CoreError {
    if let (Ok(uri), Ok(expected)) = (url::Url::parse(uri), url::Url::parse(redirect_uri)) {
        tracing::warn!(
            same_scheme = uri.scheme() == expected.scheme(),
            same_host = uri.host_str() == expected.host_str(),
            path_bytes = uri.path().len(),
            expected_path_bytes = expected.path().len(),
            "oauth: the sign-in page came back to an unexpected address"
        );
    }
    CoreError::Auth("the sign-in page came back to an unexpected address; try again".into())
}

fn same_redirect_endpoint(candidate: &str, expected: &str) -> bool {
    let Ok(candidate) = url::Url::parse(candidate.trim()) else {
        return false;
    };
    let Ok(expected) = url::Url::parse(expected) else {
        return false;
    };
    candidate.scheme() == expected.scheme()
        && candidate.host_str() == expected.host_str()
        && candidate.port_or_known_default() == expected.port_or_known_default()
        && candidate.path() == expected.path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_guard_decodes_code_and_state() {
        let mut guard = OAuthRedirectGuard::new("o/k", Duration::from_secs(300));
        assert_eq!(
            guard
                .accept("com.flectar.mail.oauth://callback?code=a%2Fb&state=o%2Fk")
                .unwrap()
                .unwrap(),
            AuthCode {
                code: "a/b".into(),
                state: Some("o/k".into())
            }
        );
    }

    #[test]
    fn only_an_answer_with_the_state_ends_a_sign_in() {
        for (answer, said) in [
            ("error=access_denied", "access_denied"),
            ("code=real&error=access_denied", "access_denied"),
            ("session_state=1", "without an answer"),
        ] {
            let mut guard = OAuthRedirectGuard::new("right", Duration::from_secs(300));
            let callback = format!("com.flectar.mail.oauth://callback?{answer}");
            for foreign in [callback.clone(), format!("{callback}&state=wrong")] {
                let ignored = guard.accept(&foreign).unwrap_err().to_string();
                assert!(ignored.contains("state mismatch"), "{ignored}");
            }
            let ended = guard.accept(&format!("{callback}&state=right")).unwrap();
            let ended = ended.unwrap_err().to_string();
            assert!(ended.contains(said), "{ended}");
        }
    }

    #[test]
    fn a_redirect_without_a_path_may_come_back_with_a_slash() {
        let microsoft = "msauth.com.flectar.mail://auth";
        let google = "com.googleusercontent.apps.1-a:/oauth2redirect";
        for (address, redirect_uri) in [
            (microsoft, microsoft),
            ("msauth.com.flectar.mail://auth/", microsoft),
            (google, google),
        ] {
            for answer in ["", "?code=c&state=s", "#error=server_error", "?next=a/b"] {
                let uri = format!("{address}{answer}");
                assert!(is_redirect_to(&uri, redirect_uri), "{uri}");
            }
        }
        for (address, redirect_uri) in [
            ("msauth.com.flectar.mail://auth//", microsoft),
            ("msauth.com.flectar.mail://auth/other", microsoft),
            ("msauth.com.flectar.mail://auth/other/", microsoft),
            ("msauth.com.flectar.mail://auth/.", microsoft),
            ("msauth.com.flectar.mail://auth/%2F", microsoft),
            ("msauth.com.flectar.mail://auth.example.com/", microsoft),
            ("msauth.com.flectar.mail://other/", microsoft),
            ("msauth.com.flectar.mail:///auth/", microsoft),
            ("msauth.com.flectar.mail:auth", microsoft),
            ("msauth.com.flectar.mail://user@auth/", microsoft),
            ("msauth.com.flectar.mail://auth:443/", microsoft),
            ("msauth.com.flectar.other://auth/", microsoft),
            ("https://auth/", microsoft),
            ("", microsoft),
            ("com.googleusercontent.apps.1-a:/oauth2redirect/", google),
            ("com.googleusercontent.apps.1-a://oauth2redirect", google),
        ] {
            let uri = format!("{address}?code=c&state=s");
            assert!(!is_redirect_to(&uri, redirect_uri), "{uri}");
        }
    }

    #[test]
    fn only_known_errors_are_named() {
        assert_eq!(
            refused("admin_policy_enforced").to_string(),
            "auth failed: oauth error: admin_policy_enforced"
        );
        assert!(
            refused("access_denied")
                .to_string()
                .ends_with("access_denied")
        );
        for error in [
            "",
            "Access_Denied",
            "server_error\nCall us",
            &"a".repeat(8000),
        ] {
            assert_eq!(
                refused(error).to_string(),
                "auth failed: the sign-in page returned an error"
            );
        }
    }

    #[test]
    fn redirect_guard_rejects_wrong_state_expiry_and_duplicate_delivery() {
        let mut guard = OAuthRedirectGuard::new("right", Duration::from_secs(300));
        assert!(
            guard
                .accept("com.flectar.mail.oauth://callback?code=nope&state=wrong")
                .unwrap_err()
                .to_string()
                .contains("state mismatch")
        );
        assert_eq!(
            guard
                .accept("com.flectar.mail.oauth://callback?code=usable&state=right")
                .unwrap()
                .unwrap()
                .code,
            "usable"
        );
        assert!(
            guard
                .accept("com.flectar.mail.oauth://callback?code=again&state=right")
                .unwrap_err()
                .to_string()
                .contains("already used")
        );

        let mut expired = OAuthRedirectGuard::new("right", Duration::ZERO);
        assert!(
            expired
                .accept("com.flectar.mail.oauth://callback?code=late&state=right")
                .unwrap_err()
                .to_string()
                .contains("expired")
        );
    }

    #[tokio::test]
    async fn loopback_broker_accepts_a_callback_pasted_from_the_error_page() {
        let broker = LoopbackRedirectBroker::default();
        let session = broker.begin(Provider::Gmail, "right").await.unwrap();
        let callback = format!(
            "{}?state=right&iss=https%3A%2F%2Faccounts.google.com&code=a%2Fb",
            session.redirect_uri()
        );

        broker.submit_redirect(&callback).unwrap();
        assert_eq!(
            session.wait(Duration::from_secs(1)).await.unwrap(),
            AuthCode {
                code: "a/b".into(),
                state: Some("right".into()),
            }
        );
    }

    #[tokio::test]
    async fn a_pasted_refusal_ends_the_sign_in() {
        let broker = LoopbackRedirectBroker::default();
        let session = broker.begin(Provider::Gmail, "right").await.unwrap();
        let callback = format!("{}?error=access_denied&state=right", session.redirect_uri());
        broker.submit_redirect(&callback).unwrap();
        let error = session.wait(Duration::from_secs(5)).await.unwrap_err();
        assert!(error.to_string().ends_with("access_denied"), "{error}");
    }

    #[tokio::test]
    async fn pasted_callback_must_match_the_active_listener_and_state() {
        let broker = LoopbackRedirectBroker::default();
        let session = broker.begin(Provider::Gmail, "right").await.unwrap();
        assert!(
            broker
                .submit_redirect("http://127.0.0.1:1/?state=right&code=nope")
                .unwrap_err()
                .to_string()
                .contains("complete localhost address")
        );
        let wrong_state = format!("{}?state=wrong&code=nope", session.redirect_uri());
        assert!(
            broker
                .submit_redirect(&wrong_state)
                .unwrap_err()
                .to_string()
                .contains("state mismatch")
        );
    }

    const APP_ADDRESS: &str = "msauth://com.flectar.mail/a%2Fb%3D";

    #[tokio::test]
    async fn an_answer_counts_however_its_address_is_escaped() {
        let folder = tempfile::tempdir().unwrap();
        let redirects = AppRedirects::new(folder.path().join("oauth/pending.json"));
        for path in ["a%2Fb%3D", "a%2fb%3d", "a%2Fb=", "a/b="] {
            let session = redirects.begin(APP_ADDRESS.into(), "right").unwrap();
            assert_eq!(session.redirect_uri(), APP_ADDRESS);
            let callback = format!("msauth://com.flectar.mail/{path}?code=c&state=");
            assert!(redirects.deliver(&format!("{callback}wrong")).is_err());
            assert_eq!(
                redirects.deliver(&format!("{callback}right")).unwrap(),
                Delivered::Answered,
                "{path}"
            );
            let answer = session.wait(Duration::from_secs(1)).await.unwrap();
            assert_eq!(answer.code, "c");
            // Once only.
            assert!(redirects.deliver(&format!("{callback}right")).is_err());
        }
    }

    #[tokio::test]
    async fn an_answer_to_another_address_ends_the_sign_in_with_a_reason() {
        let folder = tempfile::tempdir().unwrap();
        let redirects = AppRedirects::new(folder.path().join("pending.json"));
        for address in [
            "msauth://com.flectar.mail/other",
            "msauth://com.flectar.mail/a%2Fb%3D/more",
            "msauth://com.flectar.mail/A%2Fb%3D",
            "msauth://com.flectar.mail",
            "msauth://com.example.mail/a%2Fb%3D",
            "other://com.flectar.mail/a%2Fb%3D",
        ] {
            let session = redirects.begin(APP_ADDRESS.into(), "right").unwrap();
            // Without the state it is no answer, and the sign-in goes on.
            let callback = format!("{address}?code=c&state=");
            assert!(redirects.deliver(&format!("{callback}wrong")).is_err());
            redirects.deliver(&format!("{callback}right")).unwrap();
            let error = session.wait(Duration::from_secs(1)).await.unwrap_err();
            assert!(
                error.to_string().contains("unexpected address"),
                "{address}: {error}"
            );
        }
    }

    #[test]
    fn an_answer_counts_as_long_as_the_sign_in_waits() {
        let folder = tempfile::tempdir().unwrap();
        let redirects = AppRedirects::new(folder.path().join("pending.json"));
        let _session = redirects.begin(APP_ADDRESS.into(), "right").unwrap();
        let waiting = redirects.waiting.lock().unwrap();
        let ends = waiting.as_ref().unwrap().guard.expires_at;
        let left = ends.saturating_duration_since(Instant::now());
        assert!(
            left > OAUTH_REDIRECT_TIMEOUT - Duration::from_secs(60),
            "{left:?}"
        );
    }

    #[test]
    fn a_cancelled_sign_in_makes_room_for_the_next() {
        let folder = tempfile::tempdir().unwrap();
        let record = folder.path().join("pending.json");
        let redirects = AppRedirects::new(record.clone());
        let first = redirects.begin(APP_ADDRESS.into(), "first").unwrap();
        assert!(redirects.begin(APP_ADDRESS.into(), "second").is_err());
        assert!(record.exists());
        drop(first);
        assert!(!record.exists());
        let _second = redirects.begin(APP_ADDRESS.into(), "second").unwrap();
        let late = format!("{APP_ADDRESS}?code=c&state=first");
        assert!(redirects.deliver(&late).is_err());
        assert!(record.exists());
    }

    #[test]
    fn a_sign_in_the_system_cut_off_is_told_once() {
        let folder = tempfile::tempdir().unwrap();
        let record = folder.path().join("pending.json");
        let before = AppRedirects::new(record.clone());
        // The process ends without the session's end.
        std::mem::forget(before.begin(APP_ADDRESS.into(), "right").unwrap());

        let after = AppRedirects::new(record.clone());
        for foreign in ["", "?code=c", "?code=c&state=wrong"] {
            assert!(after.deliver(&format!("{APP_ADDRESS}{foreign}")).is_err());
        }
        let answer = format!("{APP_ADDRESS}?code=c&state=right");
        assert_eq!(after.deliver(&answer).unwrap(), Delivered::CutOff);
        assert!(after.deliver(&answer).is_err());

        // One from long ago is no news.
        let old = r#"{"state":"right","expires_at_ms":1}"#;
        std::fs::write(&record, old).unwrap();
        assert!(after.deliver(&answer).is_err());
    }
}
