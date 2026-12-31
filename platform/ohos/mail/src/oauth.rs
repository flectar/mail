//! Browser sign-in for Gmail and Outlook on OpenHarmony.
//!
//! Google has no HarmonyOS registration and rejects loopback redirects for
//! its Android client type, so Gmail uses the desktop registration and the
//! core's loopback listener. Microsoft's registration already carries the
//! iOS redirect `msauth.com.flectar.mail://auth`, which OpenHarmony claims in
//! `module.json5`; the ability hands that URI back to [`deliver_redirect`].
//!
//! The custom-scheme session keeps the same rules as the iOS broker: one
//! sign-in at a time, the state and redirect are checked once, and a callback
//! for an older or finished sign-in changes nothing.

use async_trait::async_trait;
use flectar_mail::flectar_mail_core::{
    error::{CoreError, Result},
    models::Provider,
    oauth::{
        loopback::AuthCode,
        redirect::{
            OAUTH_REDIRECT_TIMEOUT, OAuthRedirectBroker, OAuthRedirectGuard, OAuthRedirectSession,
            is_redirect_to, unexpected_redirect,
        },
    },
};
use std::{
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};
use tokio::sync::oneshot;

/// Microsoft's redirect for the app's iOS platform registration, which the
/// Android client registration also serves.
pub(super) const MICROSOFT_REDIRECT: &str = "msauth.com.flectar.mail://auth";

struct Pending {
    transaction: i64,
    guard: OAuthRedirectGuard,
    sender: oneshot::Sender<Result<AuthCode>>,
}

struct State {
    pending: Mutex<Option<Pending>>,
    next_transaction: std::sync::atomic::AtomicI64,
}

/// The window's one browser sign-in, reached by the ability's custom-scheme
/// callback. The headless background check runs in a process of its own and
/// has no ability callback, so it never owns a pending browser sign-in here.
pub(super) struct OhosOAuthBroker {
    state: Arc<State>,
    loopback: flectar_mail::flectar_mail_core::oauth::redirect::LoopbackRedirectBroker,
}

static BROKER: OnceLock<Arc<OhosOAuthBroker>> = OnceLock::new();

/// The custom-scheme callback the ability received.
pub(super) fn deliver_redirect(uri: &str) -> Result<()> {
    broker().deliver_redirect(uri)
}

/// The broker for this process, made on first use.
pub(super) fn broker() -> Arc<OhosOAuthBroker> {
    BROKER
        .get_or_init(|| {
            Arc::new(OhosOAuthBroker {
                state: Arc::new(State {
                    pending: Mutex::new(None),
                    next_transaction: std::sync::atomic::AtomicI64::new(1),
                }),
                loopback: Default::default(),
            })
        })
        .clone()
}

struct MicrosoftSession {
    state: Arc<State>,
    transaction: i64,
    receiver: Option<oneshot::Receiver<Result<AuthCode>>>,
}

impl OhosOAuthBroker {
    #[cfg(test)]
    fn new() -> Self {
        Self {
            state: Arc::new(State {
                pending: Mutex::new(None),
                next_transaction: std::sync::atomic::AtomicI64::new(1),
            }),
            loopback: Default::default(),
        }
    }

    /// The bundled Microsoft registration carries the iOS custom-scheme
    /// redirect. A registration entered in Settings may not, so it keeps the
    /// desktop loopback redirect. Settings can change after startup, so ask
    /// each time a sign-in begins.
    fn microsoft_uses_scheme(&self) -> bool {
        #[cfg(test)]
        {
            true
        }
        #[cfg(not(test))]
        {
            flectar_mail::flectar_mail_core::oauth::providers::uses_bundled_credentials(
                Provider::Microsoft,
            )
        }
    }

    fn begin_microsoft(&self, expected_state: &str) -> Result<MicrosoftSession> {
        let (sender, receiver) = oneshot::channel();
        let transaction = self
            .state
            .next_transaction
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut pending = self
            .state
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pending.is_some() {
            return Err(CoreError::Auth(
                "another browser authorization is already in progress".into(),
            ));
        }
        *pending = Some(Pending {
            transaction,
            guard: OAuthRedirectGuard::new(expected_state, OAUTH_REDIRECT_TIMEOUT),
            sender,
        });
        Ok(MicrosoftSession {
            state: Arc::clone(&self.state),
            transaction,
            receiver: Some(receiver),
        })
    }

    /// Take the custom-scheme callback the ability received. Only the current
    /// sign-in accepts it, and only after its redirect and state match. A
    /// refusal, such as Cancel on the page, ends the sign-in as well.
    pub(super) fn deliver_redirect(&self, uri: &str) -> Result<()> {
        if !is_redirect_to(uri, MICROSOFT_REDIRECT) {
            return Err(unexpected_redirect(uri, MICROSOFT_REDIRECT));
        }
        let mut pending = self
            .state
            .pending
            .lock()
            .map_err(|_| CoreError::Other("OAuth redirect lock is unavailable".into()))?;
        let response = pending
            .as_mut()
            .ok_or_else(|| CoreError::Auth("OAuth callback is expired or already used".into()))?;
        let answer = response.guard.accept(uri)?;
        let pending = pending
            .take()
            .ok_or_else(|| CoreError::Auth("OAuth callback is already used".into()))?;
        pending
            .sender
            .send(answer)
            .map_err(|_| CoreError::Auth("OAuth request is no longer active".into()))
    }
}

#[async_trait]
impl OAuthRedirectBroker for OhosOAuthBroker {
    async fn begin(
        &self,
        provider: Provider,
        expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>> {
        match provider {
            Provider::Gmail => self.loopback.begin(provider, expected_state).await,
            Provider::Microsoft if self.microsoft_uses_scheme() => {
                Ok(Box::new(self.begin_microsoft(expected_state)?))
            }
            Provider::Microsoft => self.loopback.begin(provider, expected_state).await,
            Provider::Generic => Err(CoreError::Auth("provider does not use oauth".into())),
        }
    }

    /// A callback that arrived outside the custom scheme, such as one pasted
    /// from the browser's error page.
    fn submit_redirect(&self, uri: &str) -> Result<()> {
        if is_redirect_to(uri, MICROSOFT_REDIRECT) {
            self.deliver_redirect(uri)
        } else {
            self.loopback.submit_redirect(uri)
        }
    }
}

#[async_trait]
impl OAuthRedirectSession for MicrosoftSession {
    fn redirect_uri(&self) -> &str {
        MICROSOFT_REDIRECT
    }

    async fn wait(mut self: Box<Self>, timeout: Duration) -> Result<AuthCode> {
        let receiver = self
            .receiver
            .take()
            .ok_or_else(|| CoreError::Auth("sign-in already finished".into()))?;
        let result = match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CoreError::Auth("sign-in callback was cancelled".into())),
            Err(_) => Err(CoreError::Auth("sign-in timed out".into())),
        };
        self.forget();
        result
    }
}

impl MicrosoftSession {
    fn forget(&self) {
        if let Ok(mut pending) = self.state.pending.lock()
            && pending
                .as_ref()
                .is_some_and(|pending| pending.transaction == self.transaction)
        {
            pending.take();
        }
    }
}

impl Drop for MicrosoftSession {
    fn drop(&mut self) {
        if self.receiver.is_some() {
            self.forget();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn microsoft_callback_needs_the_current_state_and_redirect() {
        let broker = OhosOAuthBroker::new();
        let session = broker.begin(Provider::Microsoft, "right").await.unwrap();
        assert_eq!(session.redirect_uri(), MICROSOFT_REDIRECT);

        assert!(
            broker
                .deliver_redirect("msauth.com.flectar.mail://other?code=x&state=right")
                .is_err(),
            "a different redirect must not count"
        );
        assert!(
            broker
                .deliver_redirect("msauth.com.flectar.mail://auth?code=x&state=wrong")
                .is_err(),
            "a different state must not count"
        );
        broker
            .deliver_redirect("msauth.com.flectar.mail://auth?code=right&state=right")
            .unwrap();
        let code = session.wait(Duration::from_secs(1)).await.unwrap();
        assert_eq!(code.code, "right");
        assert_eq!(code.state.as_deref(), Some("right"));
    }

    #[tokio::test]
    async fn microsofts_slash_behind_the_redirect_is_accepted() {
        let broker = OhosOAuthBroker::new();
        let session = broker.begin(Provider::Microsoft, "right").await.unwrap();
        // The code is redeemed with the address as it is registered.
        assert_eq!(session.redirect_uri(), MICROSOFT_REDIRECT);
        for refused in [
            "msauth.com.flectar.mail://auth/?code=x&state=wrong",
            "msauth.com.flectar.mail://auth//?code=x&state=right",
            "msauth.com.flectar.mail://auth/other?code=x&state=right",
        ] {
            assert!(broker.deliver_redirect(refused).is_err(), "{refused}");
        }
        broker
            .deliver_redirect("msauth.com.flectar.mail://auth/?code=right&state=right")
            .unwrap();
        let code = session.wait(Duration::from_secs(1)).await.unwrap();
        assert_eq!(code.code, "right");
    }

    #[tokio::test]
    async fn a_refusal_ends_only_its_own_sign_in() {
        let broker = OhosOAuthBroker::new();
        let session = broker.begin(Provider::Microsoft, "right").await.unwrap();
        let refusal = "msauth.com.flectar.mail://auth?error=access_denied";
        assert!(broker.deliver_redirect(refusal).is_err());
        assert!(
            broker
                .deliver_redirect(&format!("{refusal}&state=wrong"))
                .is_err()
        );
        broker
            .deliver_redirect(&format!("{refusal}&state=right"))
            .unwrap();
        let error = session.wait(Duration::from_secs(1)).await.unwrap_err();
        assert!(error.to_string().ends_with("access_denied"), "{error}");
    }

    #[tokio::test]
    async fn one_microsoft_sign_in_at_a_time() {
        let broker = OhosOAuthBroker::new();
        let _first = broker.begin(Provider::Microsoft, "one").await.unwrap();
        assert!(broker.begin(Provider::Microsoft, "two").await.is_err());
    }

    #[tokio::test]
    async fn a_callback_after_the_flow_ended_is_ignored() {
        let broker = OhosOAuthBroker::new();
        let session = broker.begin(Provider::Microsoft, "state").await.unwrap();
        drop(session);
        assert!(
            broker
                .deliver_redirect("msauth.com.flectar.mail://auth?code=x&state=state")
                .is_err()
        );
    }

    #[tokio::test]
    async fn pasted_microsoft_callbacks_take_the_custom_scheme() {
        let broker = OhosOAuthBroker::new();
        let session = broker.begin(Provider::Microsoft, "state").await.unwrap();
        broker
            .submit_redirect("msauth.com.flectar.mail://auth?code=pasted&state=state")
            .unwrap();
        assert_eq!(
            session.wait(Duration::from_secs(1)).await.unwrap().code,
            "pasted"
        );
    }
}
