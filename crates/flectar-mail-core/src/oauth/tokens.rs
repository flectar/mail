//! Access-token lifecycle: hands out valid tokens, refreshing behind a mutex
//! when close to expiry. Refresh tokens live in the keyring; access tokens are
//! cached in memory only. They are deliberately NOT written to the keyring:
//! nothing ever reads them back (a restart just refreshes from the refresh
//! token), and a Microsoft access-token JWT is large enough to blow past the
//! Windows Credential Manager blob limit (~2560 bytes), which failed the whole
//! store with a "secure storage error" and left the account uncredentialed.

use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::error::{CoreError, Result};
use crate::models::Provider;
use crate::net::proxy::{Owner, SharedClient};
use crate::oauth::providers::{self, OAuthProviderConfig, for_provider};
use crate::oauth::redirect::OAuthRedirectBrokerHandle;
use base64::Engine;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
struct CachedToken {
    access_token: String,
    expires_at_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum MailGrant {
    Primary,
    GraphShared,
    GraphContacts,
    GraphDirectory,
    GraphFiles,
    ImapIdle,
    GraphSubmission(crate::SendPermission),
}

type MailTokenCache = HashMap<(i64, MailGrant), CachedToken>;

#[derive(Default)]
struct AccountRefreshLocks {
    /// The sign-in generation also changes when the provider reuses the refresh token.
    credentials: Mutex<u64>,
    imap_idle: Mutex<()>,
}

#[derive(Clone)]
pub struct TokenProvider {
    cache: Arc<Mutex<MailTokenCache>>,
    /// Serialize updates to each account's rotating refresh token. The IMAP
    /// watcher releases this lock during the scoped request so Graph can
    /// renew, then checks that its credentials still match before committing.
    refresh_locks: Arc<Mutex<HashMap<i64, Arc<AccountRefreshLocks>>>>,
    credentials: CredentialStoreHandle,
    oauth_platform: OAuthRedirectBrokerHandle,
    /// Where an account's address is read, which a platform refresh names
    /// so that the platform answers for that account and no other.
    accounts: Option<crate::db::Db>,
}

const PLATFORM_GOOGLE_PREFIX: &str = "flectar-platform-google-v1:";
/// What a Play services sign-in stores as its OAuth client. Play services
/// picks the client from the app's signing certificate and doesn't say which
/// it was. Nothing reads it back, since a refresh asks Play services again.
pub(crate) const PLATFORM_GOOGLE_CLIENT: &str = "flectar-platform-google";
const MAX_OAUTH_TOKEN_BYTES: usize = 256 * 1024;
const MAX_OAUTH_REGISTRATION_BYTES: usize = 64 * 1024;
const MAX_TOKEN_LIFETIME_SECONDS: i64 = 366 * 24 * 60 * 60;
const OAUTH_CREDENTIAL_VERSION: u8 = 1;
/// Fixed diagnostic used to recognize a confirmed rejection in device sync.
pub(crate) const TOKEN_REFRESH_REJECTED: &str = "OAuth provider rejected the token refresh";

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
struct OAuthCredentialBundle {
    version: u8,
    refresh_token: String,
    client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    /// Where an account without a provider renews its tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issuer: Option<TokenIssuer>,
}

/// Where an account that signs in at its organization's own sign-in page,
/// as an Exchange account with AD FS does (#809), renews its access tokens,
/// and what for.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct TokenIssuer {
    /// The token endpoint.
    pub token_url: String,
    /// The resource the tokens are for, as AD FS names a Web API.
    pub resource: String,
}

impl TokenIssuer {
    fn is_valid(&self) -> bool {
        url::Url::parse(&self.token_url).is_ok_and(|url| is_secure_url(&url))
            && self.token_url.len() <= 2048
            && !self.resource.trim().is_empty()
            && self.resource.len() <= 2048
            && !self.resource.chars().any(char::is_control)
    }
}

/// Whether `url` keeps what goes to it private: HTTPS, or plain HTTP to
/// this device, as for JMAP and CalDAV servers.
pub(crate) fn is_secure_url(url: &url::Url) -> bool {
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => return false,
    };
    url.scheme() == "https" || (url.scheme() == "http" && loopback)
}

pub(crate) fn validate_token_fields(
    access_token: &str,
    expires_in: Option<i64>,
    refresh_token: Option<&str>,
) -> Result<()> {
    let valid_token = |value: &str| {
        !value.is_empty()
            && value.len() <= MAX_OAUTH_TOKEN_BYTES
            && !value.chars().any(char::is_control)
    };
    if !valid_token(access_token) || refresh_token.is_some_and(|token| !valid_token(token)) {
        return Err(CoreError::Auth(
            "OAuth provider returned an invalid token".into(),
        ));
    }
    if expires_in.is_some_and(|seconds| !(1..=MAX_TOKEN_LIFETIME_SECONDS).contains(&seconds)) {
        return Err(CoreError::Auth(
            "OAuth provider returned an invalid token lifetime".into(),
        ));
    }
    Ok(())
}

fn token_expiry_ms(expires_in: Option<i64>) -> i64 {
    let usable_seconds = expires_in
        .unwrap_or(3600)
        .clamp(1, MAX_TOKEN_LIFETIME_SECONDS)
        .saturating_sub(60)
        .max(1);
    crate::models::now_ms().saturating_add(usable_seconds.saturating_mul(1000))
}

fn validate_oauth_credentials(credentials: &OAuthCredentialBundle) -> Result<()> {
    let valid = |value: &str, max_bytes: usize| {
        !value.trim().is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
    };
    if credentials.version != OAUTH_CREDENTIAL_VERSION
        || !valid(&credentials.refresh_token, MAX_OAUTH_TOKEN_BYTES)
        || !valid(&credentials.client_id, MAX_OAUTH_REGISTRATION_BYTES)
        || credentials
            .client_secret
            .as_deref()
            .is_some_and(|secret| !valid(secret, MAX_OAUTH_REGISTRATION_BYTES))
        || credentials
            .issuer
            .as_ref()
            .is_some_and(|issuer| !issuer.is_valid())
    {
        return Err(CoreError::Auth(
            "stored OAuth credentials are invalid; reconnect the account".into(),
        ));
    }
    Ok(())
}

fn is_missing_credential(error: &CoreError) -> bool {
    crate::accounts::credentials::is_missing(error)
}

/// The longest address a Play services marker keeps.
const MAX_PLATFORM_ACCOUNT_BYTES: usize = 320;

/// What a Play services sign-in stores in place of a refresh token: the
/// scopes it was granted and, when known, the Google account it was for,
/// spelled as Google reported it. That is how the device names the account,
/// which a stored address imported with other capitals or dots may not be.
/// A marker without an account, as sign-ins before it was kept wrote, still
/// reads.
pub fn platform_google_marker(
    scopes: &[&str],
    account: Option<&str>,
) -> std::result::Result<String, &'static str> {
    if scopes.is_empty() || scopes.iter().any(|scope| scope.contains('\n')) {
        return Err("invalid platform OAuth scopes");
    }
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let mut marker = format!(
        "{PLATFORM_GOOGLE_PREFIX}{}",
        engine.encode(scopes.join("\n"))
    );
    if let Some(account) = account {
        if !valid_platform_account(account) {
            return Err("invalid platform OAuth account");
        }
        // The base64url alphabet has no dot, so it can't be mistaken for
        // part of the scopes.
        marker.push('.');
        marker.push_str(&engine.encode(account));
    }
    Ok(marker)
}

fn valid_platform_account(account: &str) -> bool {
    !account.trim().is_empty()
        && account.len() <= MAX_PLATFORM_ACCOUNT_BYTES
        && !account.chars().any(char::is_control)
}

/// Whether a stored OAuth bundle holds a Play services marker instead of a
/// refresh token: it names no account and works only where it was made.
pub(crate) fn is_platform_managed(bundle: &str) -> bool {
    serde_json::from_str::<OAuthCredentialBundle>(bundle)
        .is_ok_and(|bundle| bundle.refresh_token.starts_with(PLATFORM_GOOGLE_PREFIX))
}

/// What a Play services marker holds.
#[derive(Debug, PartialEq, Eq)]
struct PlatformGrant {
    scopes: Vec<String>,
    /// The Google account as Google spelled it, if the sign-in kept it.
    account: Option<String>,
}

fn platform_google_grant(marker: &str) -> Option<PlatformGrant> {
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let encoded = marker.strip_prefix(PLATFORM_GOOGLE_PREFIX)?;
    let (encoded_scopes, encoded_account) = match encoded.split_once('.') {
        Some((scopes, account)) => (scopes, Some(account)),
        None => (encoded, None),
    };
    let decoded = String::from_utf8(engine.decode(encoded_scopes).ok()?).ok()?;
    let scopes = decoded
        .split('\n')
        .filter(|scope| !scope.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if scopes.is_empty() {
        return None;
    }
    let account = match encoded_account {
        Some(encoded) => {
            let account = String::from_utf8(engine.decode(encoded).ok()?).ok()?;
            Some(valid_platform_account(&account).then_some(account)?)
        }
        None => None,
    };
    Some(PlatformGrant { scopes, account })
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

fn imap_scope_granted(scope: Option<&str>) -> bool {
    // An omitted scope means the server issued what was requested. Microsoft
    // can return the permission by name or with its Outlook resource prefix.
    scope.is_none_or(|scopes| {
        scopes.split_ascii_whitespace().any(|scope| {
            matches!(
                scope,
                providers::MS_IMAP_SCOPE
                    | "IMAP.AccessAsUser.All"
                    | "https://outlook.office365.com/IMAP.AccessAsUser.All"
            )
        })
    })
}

impl TokenProvider {
    pub fn new(
        credentials: CredentialStoreHandle,
        oauth_platform: OAuthRedirectBrokerHandle,
    ) -> Self {
        Self {
            cache: Arc::default(),
            refresh_locks: Arc::default(),
            credentials,
            oauth_platform,
            accounts: None,
        }
    }

    /// Read each account's address from `db`, which a refresh through the
    /// platform needs.
    pub fn with_accounts(mut self, db: crate::db::Db) -> Self {
        self.accounts = Some(db);
        self
    }

    /// The address of the account with id `account_id`, which a platform
    /// refresh asks the platform for.
    async fn platform_account(&self, account_id: i64) -> Result<String> {
        let db = self.accounts.clone().ok_or_else(|| {
            CoreError::Auth(
                "platform-managed Google authorization needs the account's address".into(),
            )
        })?;
        db.read(move |conn| crate::db::repo::accounts::get(conn, account_id))
            .await?
            .map(|account| account.email)
            .filter(|email| !email.trim().is_empty())
            .ok_or_else(|| CoreError::NotFound(format!("account {account_id}")))
    }

    /// The address an interactive Google sign-in for account `account_id`
    /// names: Google's spelling from a Play services sign-in when it kept
    /// one, as a refresh names it, otherwise `stored`. Credentials that
    /// can't be read name `stored` too, since signing in again repairs them.
    pub(crate) async fn google_login_hint(&self, account_id: i64, stored: &str) -> String {
        match self
            .oauth_credentials(account_id, Some(Provider::Gmail))
            .await
        {
            Ok(bundle) => platform_google_grant(&bundle.refresh_token)
                .and_then(|grant| grant.account)
                .unwrap_or_else(|| stored.to_owned()),
            Err(_) => stored.to_owned(),
        }
    }

    /// Drop a provider-rejected access token. The next request performs a
    /// refresh-token grant behind the account's single-flight lock.
    pub async fn invalidate(&self, account_id: i64) {
        self.cache
            .lock()
            .await
            .retain(|(owner, _), _| *owner != account_id);
    }

    /// Drop `rejected` while it's still the account's cached access token.
    /// Shared mailboxes sign in with their Outlook account's token, so one
    /// rejected token can fail several connections at once. The first one
    /// refreshes it, and the rest take the new token instead of refreshing
    /// again.
    pub async fn invalidate_rejected(&self, account_id: i64, rejected: &str) {
        self.cache
            .lock()
            .await
            .retain(|(owner, _), token| *owner != account_id || token.access_token != rejected);
    }

    /// Discard only the IMAP watcher's access token if the server rejected it.
    pub(crate) async fn invalidate_rejected_imap_token(&self, account_id: i64, rejected: &str) {
        let mut cache = self.cache.lock().await;
        let key = (account_id, MailGrant::ImapIdle);
        if cache
            .get(&key)
            .is_some_and(|token| token.access_token == rejected)
        {
            cache.remove(&key);
        }
    }

    /// Remove all in-memory secrets and synchronization state for an account
    /// before its durable credentials are deleted.
    pub async fn forget_account(&self, account_id: i64) {
        let locks = self.refresh_locks.lock().await.get(&account_id).cloned();
        let _refresh_guard = match locks.as_ref() {
            Some(locks) => Some(locks.credentials.lock().await),
            None => None,
        };
        self.cache
            .lock()
            .await
            .retain(|(owner, _), _| *owner != account_id);
        self.refresh_locks.lock().await.remove(&account_id);
    }

    /// Store initial tokens after the auth-code exchange.
    pub async fn store_initial(
        &self,
        account_id: i64,
        access_token: String,
        expires_in: Option<i64>,
        refresh_token: Option<String>,
        client_id: String,
        client_secret: Option<String>,
    ) -> Result<()> {
        validate_token_fields(&access_token, expires_in, refresh_token.as_deref())?;
        let locks = self.account_refresh_locks(account_id).await;
        let mut generation = locks.credentials.lock().await;
        let client_secret = client_secret.filter(|secret| !secret.trim().is_empty());
        let bundle = match refresh_token {
            Some(refresh_token) => OAuthCredentialBundle {
                version: OAUTH_CREDENTIAL_VERSION,
                refresh_token,
                client_id,
                client_secret,
                issuer: None,
            },
            None => {
                let existing = self
                    .oauth_credentials(account_id, None)
                    .await
                    .map_err(|error| {
                        if is_missing_credential(&error) {
                            CoreError::Auth(
                                "OAuth provider did not return a refresh token; reconnect and grant offline access"
                                    .into(),
                            )
                        } else {
                            error
                        }
                    })?;
                if existing.client_id != client_id || existing.client_secret != client_secret {
                    return Err(CoreError::Auth(
                        "OAuth provider did not return a refresh token for the active app registration; reconnect and grant offline access"
                            .into(),
                    ));
                }
                existing
            }
        };
        validate_oauth_credentials(&bundle)?;
        self.store_oauth_credentials(account_id, &bundle).await?;
        *generation = generation.wrapping_add(1);
        self.remove_legacy_oauth_credentials(account_id).await;
        let expires_at_ms = token_expiry_ms(expires_in);
        let mut cache = self.cache.lock().await;
        cache.retain(|(owner, _), _| *owner != account_id);
        cache.insert(
            (account_id, MailGrant::Primary),
            CachedToken {
                access_token,
                expires_at_ms,
            },
        );
        Ok(())
    }

    /// Store the tokens of a sign-in at an organization's own sign-in page,
    /// which `issuer` renews.
    pub async fn store_issued(
        &self,
        account_id: i64,
        access_token: String,
        expires_in: Option<i64>,
        refresh_token: String,
        client_id: String,
        issuer: TokenIssuer,
    ) -> Result<()> {
        validate_token_fields(&access_token, expires_in, Some(&refresh_token))?;
        let locks = self.account_refresh_locks(account_id).await;
        let mut generation = locks.credentials.lock().await;
        let bundle = OAuthCredentialBundle {
            version: OAUTH_CREDENTIAL_VERSION,
            refresh_token,
            client_id,
            client_secret: None,
            issuer: Some(issuer),
        };
        validate_oauth_credentials(&bundle)?;
        self.store_oauth_credentials(account_id, &bundle).await?;
        *generation = generation.wrapping_add(1);
        let mut cache = self.cache.lock().await;
        cache.retain(|(owner, _), _| *owner != account_id);
        cache.insert(
            (account_id, MailGrant::Primary),
            CachedToken {
                access_token,
                expires_at_ms: token_expiry_ms(expires_in),
            },
        );
        Ok(())
    }

    /// A valid access token, refreshed if less than 5 minutes remain.
    pub async fn access_token(&self, account_id: i64, provider: Provider) -> Result<String> {
        self.cached_mail_token(
            account_id,
            MailGrant::Primary,
            provider,
            for_provider(provider),
        )
        .await
    }

    /// The mailbox protocol is fixed for the lifetime of the account. Its
    /// cached access token always belongs to that protocol's resource.
    pub(crate) async fn graph_mail_token(&self, account_id: i64) -> Result<String> {
        self.cached_mail_token(
            account_id,
            MailGrant::Primary,
            Provider::Microsoft,
            Some(&providers::GRAPH_MAIL),
        )
        .await
    }

    /// IMAP, direct Graph delivery and draft uploads require distinct grants.
    pub(crate) async fn graph_submission_token(
        &self,
        account_id: i64,
        permission: crate::SendPermission,
    ) -> Result<String> {
        self.cached_mail_token(
            account_id,
            MailGrant::GraphSubmission(permission),
            Provider::Microsoft,
            Some(&providers::MICROSOFT),
        )
        .await
    }

    pub(crate) async fn has_submission_token(
        &self,
        account_id: i64,
        permission: crate::SendPermission,
    ) -> bool {
        self.cache
            .lock()
            .await
            .get(&(account_id, MailGrant::GraphSubmission(permission)))
            .is_some_and(|token| token.expires_at_ms - crate::models::now_ms() > 5 * 60 * 1000)
    }

    pub(crate) async fn forget_graph_contacts(&self, account_id: i64) {
        self.cache
            .lock()
            .await
            .remove(&(account_id, MailGrant::GraphContacts));
    }

    pub(crate) async fn forget_graph_directory(&self, account_id: i64) {
        let locks = self.account_refresh_locks(account_id).await;
        let _guard = locks.credentials.lock().await;
        self.cache
            .lock()
            .await
            .remove(&(account_id, MailGrant::GraphDirectory));
    }

    /// The token for the account's OneDrive in Files, which asks for it with
    /// every request while the view is open.
    pub(crate) async fn graph_files_token(&self, account_id: i64) -> Result<String> {
        self.cached_mail_token(account_id, MailGrant::GraphFiles, Provider::Microsoft, None)
            .await
    }

    pub(crate) async fn forget_graph_files(&self, account_id: i64) {
        let locks = self.account_refresh_locks(account_id).await;
        let _guard = locks.credentials.lock().await;
        self.cache
            .lock()
            .await
            .remove(&(account_id, MailGrant::GraphFiles));
    }

    pub(crate) async fn shared_graph_token(&self, owner: i64) -> Result<String> {
        self.cached_mail_token(
            owner,
            MailGrant::GraphShared,
            Provider::Microsoft,
            Some(&providers::GRAPH_SHARED),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn cache_test_shared_graph_token(&self, owner: i64, token: &str) {
        self.cache.lock().await.insert(
            (owner, MailGrant::GraphShared),
            CachedToken {
                access_token: token.to_owned(),
                expires_at_ms: token_expiry_ms(Some(3600)),
            },
        );
    }

    async fn cached_access_token(&self, account_id: i64, grant: MailGrant) -> Option<String> {
        // The optional watcher can reuse the token up to the provider expiry
        // buffer already applied by token_expiry_ms.
        let margin_ms = if grant == MailGrant::ImapIdle {
            0
        } else {
            5 * 60 * 1000
        };
        self.cache
            .lock()
            .await
            .get(&(account_id, grant))
            .filter(|token| token.expires_at_ms - crate::models::now_ms() > margin_ms)
            .map(|token| token.access_token.clone())
    }

    async fn cached_mail_token(
        &self,
        account_id: i64,
        grant: MailGrant,
        provider: Provider,
        config: Option<&OAuthProviderConfig>,
    ) -> Result<String> {
        if let Some(token) = self.cached_access_token(account_id, grant).await {
            return Ok(token);
        }

        let locks = self.account_refresh_locks(account_id).await;
        if grant == MailGrant::ImapIdle {
            return self
                .imap_idle_token(account_id, &locks, |oauth| async move {
                    Self::request_scoped(
                        account_id,
                        &providers::MICROSOFT,
                        providers::MS_IMAP_SCOPE,
                        &oauth,
                    )
                    .await
                })
                .await;
        }

        let _refresh_guard = locks.credentials.lock().await;
        // Another caller may have refreshed while this task waited for the
        // account lock. Recheck before touching the provider.
        if let Some(token) = self.cached_access_token(account_id, grant).await {
            return Ok(token);
        }
        let refreshed = match grant {
            MailGrant::GraphDirectory => {
                self.refresh_scoped(account_id, provider, providers::MS_DIRECTORY_SCOPE)
                    .await?
            }
            MailGrant::GraphContacts => {
                self.refresh_scoped(account_id, provider, providers::MS_CONTACTS_SCOPE)
                    .await?
            }
            MailGrant::GraphFiles => {
                self.refresh_scoped(account_id, provider, providers::MS_FILES_SCOPE)
                    .await?
            }
            MailGrant::GraphSubmission(permission) => {
                self.refresh_scoped(account_id, provider, &permission.scopes().join(" "))
                    .await?
            }
            _ => self.refresh(account_id, provider, config).await?,
        };
        self.cache
            .lock()
            .await
            .insert((account_id, grant), refreshed.clone());
        Ok(refreshed.access_token)
    }

    async fn imap_idle_token<F>(
        &self,
        account_id: i64,
        locks: &Arc<AccountRefreshLocks>,
        request: impl FnOnce(OAuthCredentialBundle) -> F,
    ) -> Result<String>
    where
        F: Future<Output = Result<TokenResponse>>,
    {
        let _imap_guard = locks.imap_idle.lock().await;
        if let Some(token) = self
            .cached_access_token(account_id, MailGrant::ImapIdle)
            .await
        {
            return Ok(token);
        }
        let (oauth, generation) = {
            let generation = locks.credentials.lock().await;
            self.check_imap_refresh_account(account_id, locks).await?;
            let oauth = self
                .oauth_credentials(account_id, Some(Provider::Microsoft))
                .await?;
            (oauth, *generation)
        };

        // The provider call has a hard deadline in post_form. Graph and
        // interactive sign-in can proceed while the server replies.
        let response = request(oauth.clone()).await;

        let current_generation = locks.credentials.lock().await;
        self.check_imap_refresh_account(account_id, locks).await?;
        let current = self
            .oauth_credentials(account_id, Some(Provider::Microsoft))
            .await?;
        if *current_generation != generation || current != oauth {
            // A new sign-in or a concurrent refresh superseded this request.
            // Ignore the obsolete result, including any failure it returned.
            return Err(CoreError::Network(
                "OAuth credentials changed during IMAP token refresh".into(),
            ));
        }
        let response = response?;
        if !imap_scope_granted(response.scope.as_deref()) {
            return Err(CoreError::NeedsReauth);
        }
        let refreshed = self
            .finish_scoped_refresh(account_id, oauth, response)
            .await?;
        self.cache
            .lock()
            .await
            .insert((account_id, MailGrant::ImapIdle), refreshed.clone());
        Ok(refreshed.access_token)
    }

    async fn check_imap_refresh_account(
        &self,
        account_id: i64,
        locks: &Arc<AccountRefreshLocks>,
    ) -> Result<()> {
        if self
            .refresh_locks
            .lock()
            .await
            .get(&account_id)
            .is_some_and(|current| Arc::ptr_eq(current, locks))
        {
            Ok(())
        } else {
            Err(CoreError::NotFound(format!("account {account_id}")))
        }
    }

    /// Mint a token for optional features, such as a Microsoft calendar,
    /// without replacing the cached mail token or changing its audience.
    ///
    /// The refresh token may be rotated by this grant; the new one is persisted
    /// (it stays multi-resource, so mail refresh keeps working). A rejected
    /// grant usually means the extra scope was never consented, surfaced as
    /// `NeedsReauth` so the caller can trigger incremental consent.
    pub async fn access_token_for_scope(
        &self,
        account_id: i64,
        provider: Provider,
        scope: &str,
    ) -> Result<String> {
        // Frequently reused optional tokens have independent, narrow grants.
        let grant = match scope {
            providers::MS_DIRECTORY_SCOPE => Some(MailGrant::GraphDirectory),
            providers::MS_CONTACTS_SCOPE => Some(MailGrant::GraphContacts),
            providers::MS_IMAP_SCOPE => Some(MailGrant::ImapIdle),
            _ => None,
        };
        if provider == Provider::Microsoft
            && let Some(grant) = grant
        {
            return self
                .cached_mail_token(account_id, grant, provider, None)
                .await;
        }
        let locks = self.account_refresh_locks(account_id).await;
        let _refresh_guard = locks.credentials.lock().await;
        Ok(self
            .refresh_scoped(account_id, provider, scope)
            .await?
            .access_token)
    }

    /// The caller holds the account's refresh lock.
    async fn refresh_scoped(
        &self,
        account_id: i64,
        provider: Provider,
        scope: &str,
    ) -> Result<CachedToken> {
        let cfg =
            for_provider(provider).ok_or_else(|| CoreError::Auth("not an oauth account".into()))?;
        let oauth = self.oauth_credentials(account_id, Some(provider)).await?;
        let response = Self::request_scoped(account_id, cfg, scope, &oauth).await?;
        self.finish_scoped_refresh(account_id, oauth, response)
            .await
    }

    async fn request_scoped(
        account_id: i64,
        cfg: &OAuthProviderConfig,
        scope: &str,
        oauth: &OAuthCredentialBundle,
    ) -> Result<TokenResponse> {
        #[cfg(test)]
        if let Some(granted) = crate::graph::test_server::granted(&oauth.refresh_token, scope) {
            return Ok(TokenResponse {
                access_token: granted?,
                expires_in: Some(3600),
                refresh_token: None,
                scope: None,
            });
        }

        let mut form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), oauth.refresh_token.clone()),
            ("client_id".to_string(), oauth.client_id.clone()),
            // offline_access keeps a (rotated) refresh token coming back.
            ("scope".to_string(), format!("{scope} offline_access")),
        ];
        if let Some(cs) = oauth.client_secret.clone() {
            form.push(("client_secret".to_string(), cs));
        }

        let body = post_form(Owner::Account(account_id), cfg.token_url, &form).await?;
        serde_json::from_str(&body).map_err(|_| refresh_response_error(&body, true))
    }

    /// The caller holds the account's credentials lock.
    async fn finish_scoped_refresh(
        &self,
        account_id: i64,
        mut oauth: OAuthCredentialBundle,
        tok: TokenResponse,
    ) -> Result<CachedToken> {
        validate_token_fields(
            &tok.access_token,
            tok.expires_in,
            tok.refresh_token.as_deref(),
        )?;

        // Do NOT overwrite Slot::AccessToken (that is the mail token, a
        // different audience). Only persist the rotated refresh token.
        if let Some(rt) = tok.refresh_token {
            oauth.refresh_token = rt;
            self.store_oauth_credentials(account_id, &oauth).await?;
        }
        Ok(CachedToken {
            access_token: tok.access_token,
            expires_at_ms: token_expiry_ms(tok.expires_in),
        })
    }

    async fn refresh(
        &self,
        account_id: i64,
        provider: Provider,
        config: Option<&OAuthProviderConfig>,
    ) -> Result<CachedToken> {
        let Some(cfg) = config else {
            // An account without a provider renews where its sign-in did.
            let oauth = self.oauth_credentials(account_id, None).await?;
            return self.refresh_issued(account_id, oauth).await;
        };
        let mut oauth = self.oauth_credentials(account_id, Some(provider)).await?;
        #[cfg(test)]
        if let Some(granted) = crate::graph::test_server::granted(&oauth.refresh_token, "") {
            return Ok(CachedToken {
                access_token: granted?,
                expires_at_ms: token_expiry_ms(Some(3600)),
            });
        }

        if provider == Provider::Gmail
            && let Some(grant) = platform_google_grant(&oauth.refresh_token)
        {
            let scope_refs = grant.scopes.iter().map(String::as_str).collect::<Vec<_>>();
            // Name the account: without one, the platform answers for
            // whichever account it picks, which with two Google accounts on
            // the device can be the other one. Google's own spelling from
            // the sign-in comes first, as the device names the account so.
            let account = match grant.account {
                Some(account) => account,
                None => self.platform_account(account_id).await?,
            };
            let result = self
                .oauth_platform
                .authorize_platform(provider, &scope_refs, Some(&account), false)
                .await
                .ok_or_else(|| {
                    CoreError::Auth("platform-managed Google authorization is unavailable".into())
                })??;
            validate_token_fields(&result.access_token, result.expires_in, None)?;
            return Ok(CachedToken {
                access_token: result.access_token,
                expires_at_ms: token_expiry_ms(result.expires_in),
            });
        }

        let mut form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), oauth.refresh_token.clone()),
            ("client_id".to_string(), oauth.client_id.clone()),
        ];
        // The Microsoft refresh token may cover both Outlook and Graph
        // resources. Ask explicitly for the mail scopes so the resulting
        // access token has the mailbox's original audience even after incremental consent.
        if provider == Provider::Microsoft {
            form.push(("scope".to_string(), cfg.scopes.join(" ")));
        }
        if let Some(cs) = oauth.client_secret.clone() {
            form.push(("client_secret".to_string(), cs));
        }

        let body = post_form(Owner::Account(account_id), cfg.token_url, &form).await?;
        let tok: TokenResponse =
            serde_json::from_str(&body).map_err(|_| refresh_response_error(&body, false))?;
        validate_token_fields(
            &tok.access_token,
            tok.expires_in,
            tok.refresh_token.as_deref(),
        )?;

        if let Some(rt) = tok.refresh_token {
            oauth.refresh_token = rt;
            self.store_oauth_credentials(account_id, &oauth).await?;
        }
        Ok(CachedToken {
            access_token: tok.access_token,
            expires_at_ms: token_expiry_ms(tok.expires_in),
        })
    }

    /// Renew the access token of an account whose sign-in names its issuer.
    async fn refresh_issued(
        &self,
        account_id: i64,
        mut oauth: OAuthCredentialBundle,
    ) -> Result<CachedToken> {
        let issuer = oauth
            .issuer
            .clone()
            .ok_or_else(|| CoreError::Auth("not an oauth account".into()))?;
        let form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), oauth.refresh_token.clone()),
            ("client_id".to_string(), oauth.client_id.clone()),
            ("resource".to_string(), issuer.resource),
        ];
        let body = post_form(Owner::Account(account_id), &issuer.token_url, &form).await?;
        let tok: TokenResponse =
            serde_json::from_str(&body).map_err(|_| refresh_response_error(&body, false))?;
        validate_token_fields(
            &tok.access_token,
            tok.expires_in,
            tok.refresh_token.as_deref(),
        )?;
        // AD FS hands out a new refresh token only when it would last
        // longer than the one kept.
        if let Some(rt) = tok.refresh_token {
            oauth.refresh_token = rt;
            self.store_oauth_credentials(account_id, &oauth).await?;
        }
        Ok(CachedToken {
            access_token: tok.access_token,
            expires_at_ms: token_expiry_ms(tok.expires_in),
        })
    }

    async fn oauth_credentials(
        &self,
        account_id: i64,
        provider: Option<Provider>,
    ) -> Result<OAuthCredentialBundle> {
        match credentials::load_async(self.credentials.clone(), account_id, Slot::OAuthBundle).await
        {
            Ok(encoded) => {
                let bundle: OAuthCredentialBundle =
                    serde_json::from_str(&encoded).map_err(|_| {
                        CoreError::Auth(
                            "stored OAuth credentials are invalid; reconnect the account".into(),
                        )
                    })?;
                validate_oauth_credentials(&bundle)?;
                return Ok(bundle);
            }
            Err(error) if is_missing_credential(&error) => {}
            Err(error) => return Err(error),
        }

        // Migrate accounts created before OAuth credentials were committed as
        // one value. Missing legacy registration entries use the app's current
        // provider registration, matching the previous behavior.
        let refresh_token =
            credentials::load_async(self.credentials.clone(), account_id, Slot::RefreshToken)
                .await?;
        let (client_id, fallback_client_secret) = match credentials::load_async(
            self.credentials.clone(),
            account_id,
            Slot::OAuthClientId,
        )
        .await
        {
            Ok(client_id) if !client_id.trim().is_empty() => (client_id, None),
            Ok(_) => {
                let provider = provider.ok_or_else(|| {
                    CoreError::Auth("OAuth account registration is missing".into())
                })?;
                crate::oauth::providers::resolve_credentials(provider)?
            }
            Err(error) if is_missing_credential(&error) => {
                let provider = provider.ok_or_else(|| {
                    CoreError::Auth("OAuth account registration is missing".into())
                })?;
                crate::oauth::providers::resolve_credentials(provider)?
            }
            Err(error) => return Err(error),
        };
        let client_secret = match credentials::load_async(
            self.credentials.clone(),
            account_id,
            Slot::OAuthClientSecret,
        )
        .await
        {
            Ok(secret) if !secret.trim().is_empty() => Some(secret),
            Ok(_) => fallback_client_secret,
            Err(error) if is_missing_credential(&error) => fallback_client_secret,
            Err(error) => return Err(error),
        };
        let bundle = OAuthCredentialBundle {
            version: OAUTH_CREDENTIAL_VERSION,
            refresh_token,
            client_id,
            client_secret,
            issuer: None,
        };
        validate_oauth_credentials(&bundle)?;
        self.store_oauth_credentials(account_id, &bundle).await?;
        self.remove_legacy_oauth_credentials(account_id).await;
        Ok(bundle)
    }

    async fn store_oauth_credentials(
        &self,
        account_id: i64,
        bundle: &OAuthCredentialBundle,
    ) -> Result<()> {
        let encoded = serde_json::to_string(bundle)?;
        credentials::store_async(
            self.credentials.clone(),
            account_id,
            Slot::OAuthBundle,
            encoded,
        )
        .await
    }

    async fn remove_legacy_oauth_credentials(&self, account_id: i64) {
        for slot in [
            Slot::RefreshToken,
            Slot::OAuthClientId,
            Slot::OAuthClientSecret,
        ] {
            if let Err(error) =
                credentials::delete_async(self.credentials.clone(), account_id, slot).await
            {
                tracing::warn!(
                    account_id,
                    slot = %slot.key(),
                    %error,
                    "could not remove migrated OAuth credential"
                );
            }
        }
    }

    async fn account_refresh_locks(&self, account_id: i64) -> Arc<AccountRefreshLocks> {
        self.refresh_locks
            .lock()
            .await
            .entry(account_id)
            .or_default()
            .clone()
    }
}

#[cfg(test)]
mod platform_marker_tests {
    use super::*;

    #[test]
    fn platform_google_marker_round_trips_scopes() {
        let marker = platform_google_marker(&["openid", "scope/a"], None).unwrap();
        assert_eq!(
            platform_google_grant(&marker).unwrap(),
            PlatformGrant {
                scopes: vec!["openid".to_owned(), "scope/a".to_owned()],
                account: None,
            }
        );
    }

    #[test]
    fn platform_google_marker_keeps_the_account_as_google_spelled_it() {
        let marker =
            platform_google_marker(&["openid", "scope/a"], Some("john.doe@gmail.com")).unwrap();
        assert_eq!(
            platform_google_grant(&marker).unwrap(),
            PlatformGrant {
                scopes: vec!["openid".to_owned(), "scope/a".to_owned()],
                account: Some("john.doe@gmail.com".to_owned()),
            }
        );
        assert!(platform_google_marker(&["openid"], Some("a\nb@gmail.com")).is_err());
        // A marker whose account part is damaged is no marker at all.
        assert!(platform_google_grant(&format!("{marker}!")).is_none());
    }
}

/// Bounded OAuth form POST. Gmail's REST provider already brings in reqwest;
/// using it here gives token exchange robust HTTP framing, connection pooling,
/// proxy support and a hard deadline instead of waiting forever on a silent
/// identity endpoint. It goes through the proxy of `owner`: the account whose
/// token is refreshed, or the app while an account signs in.
pub async fn post_form(owner: Owner, url: &str, form: &[(String, String)]) -> Result<String> {
    const MAX_OAUTH_RESPONSE_BODY_BYTES: usize = 1024 * 1024;
    static HTTP: SharedClient = SharedClient::new(|builder| {
        builder
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("Flectar-Mail/", env!("CARGO_PKG_VERSION")))
    });
    let http = HTTP.get(owner).map_err(|error| {
        CoreError::Network(format!("OAuth HTTP client configuration failed: {error}"))
    })?;
    let response = http.post(url).form(form).send().await.map_err(|error| {
        if error.is_timeout() || error.is_connect() {
            CoreError::Offline
        } else {
            CoreError::Network(format!("OAuth token request failed: {error}"))
        }
    })?;
    let status = response.status();
    let body = crate::http_body::text(
        response,
        MAX_OAUTH_RESPONSE_BODY_BYTES,
        "OAuth token response",
    )
    .await?;
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        return Err(CoreError::Network(format!(
            "OAuth token service returned {status}"
        )));
    }
    if token_error_is_transient(&body) {
        return Err(CoreError::Network(
            "OAuth token service is temporarily unavailable".into(),
        ));
    }
    Ok(body)
}

fn refresh_response_error(body: &str, scoped: bool) -> CoreError {
    if token_error_requires_reauth(body) {
        return CoreError::NeedsReauth;
    }
    if token_error_is_transient(body) {
        return CoreError::Network("OAuth token service is temporarily unavailable".into());
    }
    let (rejected, invalid) = if scoped {
        (
            "OAuth provider rejected the scoped token request",
            "scoped token request failed",
        )
    } else {
        (
            TOKEN_REFRESH_REJECTED,
            "token refresh returned an invalid response",
        )
    };
    token_response_error(body, rejected, invalid)
}

pub(crate) fn token_response_error(body: &str, rejected: &str, invalid: &str) -> CoreError {
    // Only fixed codes leave this boundary. Even a short ASCII value in the
    // provider's error field could contain sensitive data.
    const KNOWN_CODES: &[&str] = &[
        "invalid_request",
        "invalid_client",
        "invalid_grant",
        "unauthorized_client",
        "unsupported_grant_type",
        "invalid_scope",
        "redirect_uri_mismatch",
        "interaction_required",
        "consent_required",
        "invalid_resource",
    ];
    let response: Option<serde_json::Value> = serde_json::from_str(body).ok();
    let code = response.as_ref().and_then(|value| value["error"].as_str());
    let message = match code.filter(|code| !code.is_empty()) {
        Some(code) if KNOWN_CODES.contains(&code) => format!("{rejected} ({code})"),
        Some(_) => rejected.into(),
        None => invalid.into(),
    };
    CoreError::Auth(message)
}

/// Whether `message` is a refresh rejection from [`token_response_error`],
/// with or without a recognized code.
pub(crate) fn is_refresh_rejection(message: &str) -> bool {
    message
        .strip_prefix(TOKEN_REFRESH_REJECTED)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(" ("))
}

fn token_error_requires_reauth(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "invalid_grant",
        "interaction_required",
        "consent_required",
        "aadsts65001",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn token_error_is_transient(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("temporarily_unavailable") || lower.contains("server_error")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(desktop)]
    #[tokio::test]
    async fn initial_oauth_tokens_persist_in_development_container_store() {
        let directory = tempfile::tempdir().unwrap();
        let credentials: CredentialStoreHandle =
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                directory.path().join("credentials.json"),
            ));
        let provider = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );

        provider
            .store_initial(
                17,
                "access-token".into(),
                Some(3600),
                Some("refresh-token".into()),
                "oauth-client".into(),
                None,
            )
            .await
            .unwrap();

        let encoded = credentials::load_async(credentials.clone(), 17, Slot::OAuthBundle)
            .await
            .unwrap();
        let bundle: OAuthCredentialBundle = serde_json::from_str(&encoded).unwrap();
        assert_eq!(bundle.version, OAUTH_CREDENTIAL_VERSION);
        assert_eq!(bundle.refresh_token, "refresh-token");
        assert_eq!(bundle.client_id, "oauth-client");
        assert!(bundle.client_secret.is_none());
        assert!(
            credentials::load_async(credentials.clone(), 17, Slot::RefreshToken)
                .await
                .is_err()
        );
        assert_eq!(
            provider.access_token(17, Provider::Gmail).await.unwrap(),
            "access-token"
        );
    }

    /// Shared mailboxes sign in with their Outlook account's token. When
    /// one server rejects it, the connections that used it drop it once.
    #[cfg(desktop)]
    #[tokio::test]
    async fn a_rejected_token_is_dropped_only_while_still_cached() {
        let directory = tempfile::tempdir().unwrap();
        let credentials: CredentialStoreHandle =
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                directory.path().join("credentials.json"),
            ));
        let provider = TokenProvider::new(
            credentials,
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        provider
            .store_initial(
                17,
                "fresh".into(),
                Some(3600),
                Some("refresh-token".into()),
                "oauth-client".into(),
                None,
            )
            .await
            .unwrap();

        // Another connection refreshed the token this one was refused with.
        provider.invalidate_rejected(17, "stale").await;
        assert_eq!(
            provider
                .access_token(17, Provider::Microsoft)
                .await
                .unwrap(),
            "fresh"
        );
        provider.invalidate_rejected(17, "fresh").await;
        assert!(
            !provider
                .cache
                .lock()
                .await
                .contains_key(&(17, MailGrant::Primary))
        );
    }

    async fn microsoft_token_provider(
        directory: &std::path::Path,
        refresh_token: &str,
    ) -> TokenProvider {
        let credentials: CredentialStoreHandle = Arc::new(
            credentials::DevelopmentFileCredentialStore::new(directory.join("credentials.json")),
        );
        let provider = TokenProvider::new(
            credentials,
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        provider
            .store_initial(
                17,
                "initial-graph-token".into(),
                Some(3600),
                Some(refresh_token.into()),
                "test-client".into(),
                None,
            )
            .await
            .unwrap();
        provider
    }

    #[test]
    fn explicit_scopes_must_grant_imap() {
        assert!(imap_scope_granted(None));
        assert!(imap_scope_granted(Some(providers::MS_IMAP_SCOPE)));
        assert!(imap_scope_granted(Some("IMAP.AccessAsUser.All")));
        assert!(imap_scope_granted(Some(
            "https://outlook.office365.com/IMAP.AccessAsUser.All offline_access"
        )));
        assert!(!imap_scope_granted(Some("")));
        assert!(!imap_scope_granted(Some(
            "https://graph.microsoft.com/IMAP.AccessAsUser.All offline_access"
        )));
        assert!(!imap_scope_granted(Some("Mail.ReadWrite offline_access")));
    }

    #[tokio::test]
    async fn imap_idle_reuses_until_expiry_and_invalidates_only_its_rejected_token() {
        let directory = tempfile::tempdir().unwrap();
        let refresh = "imap-idle-cache-test-refresh";
        let provider = microsoft_token_provider(directory.path(), refresh).await;
        let scope = providers::MS_IMAP_SCOPE;
        let get_imap = || provider.access_token_for_scope(17, Provider::Microsoft, scope);
        let grant = |token: Option<&str>| crate::graph::test_server::grant(refresh, scope, token);

        grant(Some("first-imap-token"));
        assert_eq!(get_imap().await.unwrap(), "first-imap-token");
        // A new grant would now fail, so this token can only come from cache.
        grant(None);
        assert_eq!(get_imap().await.unwrap(), "first-imap-token");
        provider
            .cache
            .lock()
            .await
            .get_mut(&(17, MailGrant::ImapIdle))
            .unwrap()
            .expires_at_ms = 0;
        assert!(matches!(get_imap().await, Err(CoreError::NeedsReauth)));
        grant(Some("second-imap-token"));
        assert_eq!(get_imap().await.unwrap(), "second-imap-token");

        provider
            .invalidate_rejected_imap_token(17, "first-imap-token")
            .await;
        grant(None);
        assert_eq!(get_imap().await.unwrap(), "second-imap-token");
        provider
            .invalidate_rejected_imap_token(17, "second-imap-token")
            .await;
        assert!(matches!(get_imap().await, Err(CoreError::NeedsReauth)));
        assert_eq!(
            provider.graph_mail_token(17).await.unwrap(),
            "initial-graph-token"
        );
    }

    #[tokio::test]
    async fn pending_imap_refresh_allows_graph_and_cannot_overwrite_a_new_sign_in() {
        use tokio::sync::oneshot;
        use tokio::time::{Duration, timeout};

        let directory = tempfile::tempdir().unwrap();
        let old_refresh = "imap-idle-race-test-refresh";
        let provider = microsoft_token_provider(directory.path(), old_refresh).await;
        provider.invalidate(17).await;
        crate::graph::test_server::grant(old_refresh, "", Some("refreshed-graph-token"));
        crate::graph::test_server::grant(old_refresh, providers::MS_IMAP_SCOPE, None);

        let (started, requesting) = oneshot::channel();
        let (reply, response) = oneshot::channel();
        let worker = provider.clone();
        let imap = tokio::spawn(async move {
            let locks = worker.account_refresh_locks(17).await;
            worker
                .imap_idle_token(17, &locks, |_| async move {
                    started.send(()).unwrap();
                    response.await.unwrap();
                    Ok(TokenResponse {
                        access_token: "obsolete-imap-token".into(),
                        expires_in: Some(3600),
                        refresh_token: Some("obsolete-rotation".into()),
                        scope: Some(providers::MS_IMAP_SCOPE.into()),
                    })
                })
                .await
        });
        requesting.await.unwrap();

        // The IMAP request hasn't returned, and Graph has to refresh.
        assert_eq!(
            timeout(Duration::from_secs(10), provider.graph_mail_token(17))
                .await
                .unwrap()
                .unwrap(),
            "refreshed-graph-token"
        );
        // A sign-in can retain the same stored refresh token.
        provider
            .store_initial(
                17,
                "new-sign-in-token".into(),
                Some(3600),
                None,
                "test-client".into(),
                None,
            )
            .await
            .unwrap();
        reply.send(()).unwrap();
        assert!(matches!(imap.await.unwrap(), Err(CoreError::Network(_))));

        // A later refresh uses the retained credentials and doesn't pick up
        // the stale IMAP response or its refresh token.
        crate::graph::test_server::grant(
            old_refresh,
            providers::MS_IMAP_SCOPE,
            Some("new-imap-token"),
        );
        crate::graph::test_server::grant("obsolete-rotation", providers::MS_IMAP_SCOPE, None);
        assert_eq!(
            provider
                .access_token_for_scope(17, Provider::Microsoft, providers::MS_IMAP_SCOPE)
                .await
                .unwrap(),
            "new-imap-token"
        );
        assert_eq!(
            provider.graph_mail_token(17).await.unwrap(),
            "new-sign-in-token"
        );
    }

    #[cfg(desktop)]
    #[tokio::test]
    async fn legacy_oauth_entries_migrate_to_one_atomic_bundle() {
        let directory = tempfile::tempdir().unwrap();
        let credentials: CredentialStoreHandle =
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                directory.path().join("credentials.json"),
            ));
        credentials::store_async(
            credentials.clone(),
            23,
            Slot::RefreshToken,
            "legacy-refresh".into(),
        )
        .await
        .unwrap();
        credentials::store_async(
            credentials.clone(),
            23,
            Slot::OAuthClientId,
            "legacy-client".into(),
        )
        .await
        .unwrap();
        credentials::store_async(
            credentials.clone(),
            23,
            Slot::OAuthClientSecret,
            "legacy-secret".into(),
        )
        .await
        .unwrap();
        let provider = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );

        let bundle = provider
            .oauth_credentials(23, Some(Provider::Gmail))
            .await
            .unwrap();
        assert_eq!(bundle.refresh_token, "legacy-refresh");
        assert_eq!(bundle.client_id, "legacy-client");
        assert_eq!(bundle.client_secret.as_deref(), Some("legacy-secret"));
        assert!(
            credentials::load_async(credentials.clone(), 23, Slot::OAuthBundle)
                .await
                .is_ok()
        );
        for slot in [
            Slot::RefreshToken,
            Slot::OAuthClientId,
            Slot::OAuthClientSecret,
        ] {
            assert!(
                credentials::load_async(credentials.clone(), 23, slot)
                    .await
                    .is_err()
            );
        }
    }

    /// A platform that answers every request with a token, and keeps what
    /// it was asked for.
    #[derive(Default)]
    struct RecordingPlatform {
        asked: std::sync::Mutex<Vec<(Option<String>, bool)>>,
    }

    #[async_trait::async_trait]
    impl crate::oauth::redirect::OAuthRedirectBroker for RecordingPlatform {
        async fn begin(
            &self,
            _provider: Provider,
            _expected_state: &str,
        ) -> Result<Box<dyn crate::oauth::redirect::OAuthRedirectSession>> {
            panic!("a platform refresh opens no browser")
        }

        async fn authorize_platform(
            &self,
            _provider: Provider,
            _scopes: &[&str],
            account: Option<&str>,
            interactive: bool,
        ) -> Option<Result<crate::oauth::redirect::PlatformAuthorization>> {
            self.asked
                .lock()
                .unwrap()
                .push((account.map(str::to_owned), interactive));
            Some(Ok(crate::oauth::redirect::PlatformAuthorization {
                access_token: "platform-access".into(),
                expires_in: Some(3600),
            }))
        }
    }

    /// Two Gmail accounts whose tokens come from the platform.
    async fn platform_accounts(
        directory: &std::path::Path,
        with_accounts: bool,
    ) -> (TokenProvider, Arc<RecordingPlatform>) {
        let db = crate::db::Db::open(&directory.join("mail.db")).unwrap();
        db.write(|conn| {
            for (id, email) in [(7, "first@gmail.com"), (8, "second@gmail.com")] {
                conn.execute(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                     incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                     mail_protocol, settings_json)
                     VALUES (?1, ?2, 'gmail', 'oauth2', ?2, 'imap.gmail.com', 993,
                     'smtp.gmail.com', 465, 0, 'gmail',
                     '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                    rusqlite::params![id, email],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let credentials: CredentialStoreHandle = Arc::new(
            credentials::DevelopmentFileCredentialStore::new(directory.join("credentials.json")),
        );
        let platform = Arc::new(RecordingPlatform::default());
        let mut provider = TokenProvider::new(credentials, platform.clone());
        if with_accounts {
            provider = provider.with_accounts(db);
        }
        let marker = platform_google_marker(&["https://mail.google.com/", "email"], None).unwrap();
        for id in [7, 8] {
            provider
                .store_initial(
                    id,
                    "signed-in-access".into(),
                    Some(3600),
                    Some(marker.clone()),
                    PLATFORM_GOOGLE_CLIENT.into(),
                    None,
                )
                .await
                .unwrap();
            provider.invalidate(id).await;
        }
        (provider, platform)
    }

    // With two Google accounts on the device, a refresh that named none
    // could come back with the other account's token.
    #[tokio::test]
    async fn a_platform_refresh_names_the_account_it_is_for() {
        let directory = tempfile::tempdir().unwrap();
        let (provider, platform) = platform_accounts(directory.path(), true).await;

        assert_eq!(
            provider.access_token(8, Provider::Gmail).await.unwrap(),
            "platform-access"
        );
        assert_eq!(
            provider.access_token(7, Provider::Gmail).await.unwrap(),
            "platform-access"
        );
        assert_eq!(
            *platform.asked.lock().unwrap(),
            vec![
                (Some("second@gmail.com".to_owned()), false),
                (Some("first@gmail.com".to_owned()), false),
            ]
        );
    }

    // A stored address imported with other capitals isn't how the device
    // names the account: the spelling Google reported at sign-in is.
    #[tokio::test]
    async fn a_platform_refresh_names_the_account_as_google_spelled_it() {
        let directory = tempfile::tempdir().unwrap();
        let (provider, platform) = platform_accounts(directory.path(), false).await;
        let marker = platform_google_marker(
            &["https://mail.google.com/", "email"],
            Some("first@gmail.com"),
        )
        .unwrap();
        provider
            .store_initial(
                7,
                "signed-in-access".into(),
                Some(3600),
                Some(marker),
                PLATFORM_GOOGLE_CLIENT.into(),
                None,
            )
            .await
            .unwrap();
        provider.invalidate(7).await;

        // No address store is attached, so the name can only come from the
        // marker.
        assert_eq!(
            provider.access_token(7, Provider::Gmail).await.unwrap(),
            "platform-access"
        );
        assert_eq!(
            *platform.asked.lock().unwrap(),
            vec![(Some("first@gmail.com".to_owned()), false)]
        );
    }

    // Signing in again names the account as a refresh does: Google's
    // spelling when the sign-in kept it, the stored address otherwise.
    #[tokio::test]
    async fn a_google_sign_in_again_names_the_account_as_a_refresh_does() {
        let directory = tempfile::tempdir().unwrap();
        let (provider, _platform) = platform_accounts(directory.path(), false).await;
        let marker = platform_google_marker(
            &["https://mail.google.com/", "email"],
            Some("john.doe@gmail.com"),
        )
        .unwrap();
        provider
            .store_initial(
                7,
                "signed-in-access".into(),
                Some(3600),
                Some(marker),
                PLATFORM_GOOGLE_CLIENT.into(),
                None,
            )
            .await
            .unwrap();

        assert_eq!(
            provider.google_login_hint(7, "John.Doe@gmail.com").await,
            "john.doe@gmail.com"
        );
        // A marker without an account, as older sign-ins wrote.
        assert_eq!(
            provider.google_login_hint(8, "Second@gmail.com").await,
            "Second@gmail.com"
        );
        // Nothing stored, as when the credentials were lost.
        assert_eq!(
            provider.google_login_hint(9, "third@gmail.com").await,
            "third@gmail.com"
        );
    }

    // Without the account's address there is nothing to name, so the
    // platform is not asked at all.
    #[tokio::test]
    async fn a_platform_refresh_without_the_address_asks_nobody() {
        let directory = tempfile::tempdir().unwrap();
        let (provider, platform) = platform_accounts(directory.path(), false).await;

        assert!(provider.access_token(7, Provider::Gmail).await.is_err());
        assert!(platform.asked.lock().unwrap().is_empty());
    }

    #[cfg(desktop)]
    #[tokio::test]
    async fn missing_refresh_token_never_creates_or_mixes_registrations() {
        let directory = tempfile::tempdir().unwrap();
        let credentials: CredentialStoreHandle =
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                directory.path().join("credentials.json"),
            ));
        let provider = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );

        assert!(
            provider
                .store_initial(
                    31,
                    "access-one".into(),
                    Some(3600),
                    None,
                    "client-one".into(),
                    None,
                )
                .await
                .is_err()
        );
        assert!(
            credentials::load_async(credentials.clone(), 31, Slot::OAuthBundle)
                .await
                .is_err()
        );

        provider
            .store_initial(
                31,
                "access-two".into(),
                Some(3600),
                Some("refresh-one".into()),
                "client-one".into(),
                None,
            )
            .await
            .unwrap();
        provider
            .store_initial(
                31,
                "access-three".into(),
                Some(3600),
                None,
                "client-one".into(),
                None,
            )
            .await
            .unwrap();
        assert!(
            provider
                .store_initial(
                    31,
                    "access-four".into(),
                    Some(3600),
                    None,
                    "different-client".into(),
                    None,
                )
                .await
                .is_err()
        );
        let bundle = provider
            .oauth_credentials(31, Some(Provider::Gmail))
            .await
            .unwrap();
        assert_eq!(bundle.refresh_token, "refresh-one");
        assert_eq!(bundle.client_id, "client-one");
    }

    #[test]
    fn provider_tokens_and_lifetimes_are_hard_bounded() {
        assert!(validate_token_fields("access", Some(3600), Some("refresh")).is_ok());
        assert!(validate_token_fields("", Some(3600), None).is_err());
        assert!(validate_token_fields("access\nheader", Some(3600), None).is_err());
        assert!(validate_token_fields("access", Some(0), None).is_err());
        assert!(
            validate_token_fields("access", Some(MAX_TOKEN_LIFETIME_SECONDS + 1), None).is_err()
        );
        assert!(
            validate_token_fields(&"x".repeat(MAX_OAUTH_TOKEN_BYTES + 1), Some(3600), None)
                .is_err()
        );
    }

    #[test]
    fn microsoft_consent_and_rotated_grant_errors_require_reauth() {
        assert!(token_error_requires_reauth(
            r#"{"error":"invalid_grant","error_description":"AADSTS700082"}"#
        ));
        assert!(token_error_requires_reauth(
            r#"{"error":"interaction_required","error_description":"AADSTS65001"}"#
        ));
        assert!(!token_error_requires_reauth(
            r#"{"error":"invalid_client"}"#
        ));
    }

    #[test]
    fn refresh_errors_do_not_include_the_response() {
        let rejection = r#"{"error":"invalid_client","error_description":"fictional-value"}"#;
        assert_eq!(
            refresh_response_error(rejection, false).to_string(),
            "auth failed: OAuth provider rejected the token refresh (invalid_client)"
        );
        assert_eq!(
            refresh_response_error(rejection, true).to_string(),
            "auth failed: OAuth provider rejected the scoped token request (invalid_client)"
        );
        assert_eq!(
            refresh_response_error(r#"{"error":"invalid_resource"}"#, false).to_string(),
            "auth failed: OAuth provider rejected the token refresh (invalid_resource)"
        );
        let unknown = r#"{"error":"fictional_value","error_description":"reader@example.test"}"#;
        assert_eq!(
            refresh_response_error(unknown, false).to_string(),
            format!("auth failed: {TOKEN_REFRESH_REJECTED}")
        );
        let invalid = r#"{"refresh_token":"fictional-value""#;
        assert!(
            matches!(refresh_response_error(invalid, false), CoreError::Auth(message) if message == "token refresh returned an invalid response")
        );
    }

    #[test]
    fn device_sync_recognizes_every_refresh_rejection() {
        let refresh_message = |body, scoped| match refresh_response_error(body, scoped) {
            CoreError::Auth(message) => message,
            error => panic!("{error}"),
        };
        for body in [
            r#"{"error":"invalid_client"}"#,
            r#"{"error":"fictional_value"}"#,
        ] {
            assert!(is_refresh_rejection(&refresh_message(body, false)));
        }
        // A scoped request is not the sign-in device sync checks, and a page
        // that isn't JSON came from something in between.
        assert!(!is_refresh_rejection(&refresh_message(
            r#"{"error":"invalid_client"}"#,
            true
        )));
        assert!(!is_refresh_rejection(&refresh_message(
            "<html><title>Sign in to the network</title>",
            false
        )));
    }

    #[test]
    fn provider_outages_are_retryable() {
        assert!(token_error_is_transient(
            r#"{"error":"temporarily_unavailable"}"#
        ));
        assert!(token_error_is_transient(r#"{"error":"server_error"}"#));
        assert!(!token_error_is_transient(r#"{"error":"invalid_client"}"#));
    }
}
