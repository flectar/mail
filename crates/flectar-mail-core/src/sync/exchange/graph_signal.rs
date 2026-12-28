//! An optional, read-only IMAP signal. Graph keeps syncing independently.
use super::push;
use crate::accounts::providers::MICROSOFT;
use crate::error::{CoreError, Result};
use crate::events::{GraphIdleReporter, GraphIdleState as State};
use crate::imap::{self, ImapCredentials};
use crate::models::{AccountConfig, AccountSettings, Provider};
use crate::sync::{engine::SyncCtx, graph_idle, pacing};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

fn enabled(settings: &AccountSettings, signed_in: bool, foreground: bool) -> bool {
    foreground && signed_in && settings.graph_idle && pacing::push(settings)
}

async fn connect(
    ctx: &SyncCtx,
    config: &AccountConfig,
    wake: mpsc::Sender<graph_idle::Check>,
    report: &GraphIdleReporter,
) -> Result<()> {
    report.set(State::Connecting);
    let token = ctx
        .tokens
        .access_token_for_scope(config.id, Provider::Microsoft, graph_idle::IMAP_SCOPE)
        .await?;
    let session = imap::connect_as(
        config.proxy_owner(),
        MICROSOFT.incoming_host,
        MICROSOFT.incoming_port,
        ImapCredentials::XOAuth2 {
            user: config.email.clone(),
            access_token: token.clone(),
        },
        &MICROSOFT.connection(),
    )
    .await;
    if matches!(session, Err(CoreError::Auth(_) | CoreError::NeedsReauth)) {
        ctx.tokens
            .invalidate_rejected_imap_token(config.id, &token)
            .await;
    }
    drop(token);
    graph_idle::watch_inbox_ready(session?, wake, || report.set(State::Listening)).await
}

const INITIAL: Duration = Duration::from_secs(30);

struct Retry {
    wait: Duration,
    until: Option<Instant>,
    blocked: Option<State>,
    // A server-specified delay survives manual toggles.
    limit: Option<Instant>,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            wait: INITIAL,
            until: None,
            blocked: None,
            limit: None,
        }
    }
}

impl Retry {
    fn reset(&mut self) {
        self.wait = INITIAL;
        self.until = None;
        self.blocked = None;
    }

    fn deadline(&self) -> Instant {
        self.limit.max(self.until).unwrap_or_else(Instant::now)
    }

    fn failed(&mut self, result: &Result<()>, elapsed: Duration) -> State {
        let now = Instant::now();
        match result {
            Err(CoreError::NeedsReauth | CoreError::Auth(_)) => {
                self.blocked = Some(State::Permission)
            }
            Err(error) if graph_idle::is_idle_unavailable(error) => {
                self.blocked = Some(State::Unsupported)
            }
            Err(CoreError::ImapRefused(reply)) if imap::refused_mailbox(reply) => {
                self.blocked = Some(State::Permission);
            }
            Err(CoreError::RateLimited {
                retry_after: Some(delay),
                ..
            }) => {
                self.limit = now.checked_add(*delay);
            }
            _ => {}
        }
        if let Some(state) = self.blocked {
            return state;
        }
        let delay = if elapsed >= Duration::from_secs(60) {
            self.wait = INITIAL;
            Duration::from_secs(2)
        } else {
            let delay = self.wait;
            self.wait = (delay * 2).min(Duration::from_secs(1800));
            delay
        };
        self.until = Some(now + pacing::spread(delay, rand::random()));
        State::Retrying
    }
}

fn relay(shared: &push::Shared, wake: &mpsc::Sender<()>) {
    push::inbox(shared);
    let _ = wake.try_send(());
}

pub(super) async fn run(
    ctx: SyncCtx,
    config: AccountConfig,
    mut settings: watch::Receiver<AccountSettings>,
    mut signed_in: watch::Receiver<bool>,
    wake: mpsc::Sender<()>,
    shared: push::Shared,
    report: GraphIdleReporter,
) {
    let mut foreground = crate::foreground::watch();
    let mut retry = Retry::default();
    loop {
        let signed = *signed_in.borrow_and_update();
        let front = *foreground.borrow_and_update();
        let active = enabled(&settings.borrow_and_update(), signed, true);
        if !active {
            retry.reset();
        }
        if !active || !front || retry.blocked.is_some() {
            report.set(retry.blocked.unwrap_or(State::Paused));
            tokio::select! {
                // A watch channel coalesces a fast off/on pair. Do not keep
                // a permanent denial latched after an explicit settings update.
                r=settings.changed()=>{
                    if r.is_err(){return}
                    if retry.blocked.is_some() { retry.reset(); }
                },
                r=signed_in.changed()=>{
                    if r.is_err(){return}
                    retry.reset();
                },
                r=foreground.changed()=>if r.is_err(){return},
                _=wake.closed()=>return,
            }
            continue;
        }
        let (tx, mut rx) = mpsc::channel(1);
        let deadline = retry.deadline();
        if deadline > Instant::now() {
            report.set(State::Retrying);
        }
        let attempt = async {
            tokio::time::sleep_until(deadline).await;
            let started = Instant::now();
            let result = connect(&ctx, &config, tx, &report).await;
            (result, started.elapsed())
        };
        tokio::pin!(attempt);
        loop {
            tokio::select! {
                _=wake.closed()=>return,
                r=settings.changed()=>if r.is_err(){return},
                r=signed_in.changed()=>if r.is_err(){return},
                r=foreground.changed()=>if r.is_err(){return},
                Some(_) = rx.recv()=>relay(&shared, &wake),
                (result, elapsed)=&mut attempt=>{
                    // A final arrival and an error can be ready in the same poll.
                    if rx.try_recv().is_ok() {
                        relay(&shared, &wake);
                    }
                    let state = retry.failed(&result, elapsed);
                    report.set(state);
                    // Never include a provider response, OAuth value or mailbox.
                    tracing::debug!(account_id=config.id, ?state, "IMAP ended; Graph continues");
                    break;
                }
            }
            if !enabled(
                &settings.borrow(),
                *signed_in.borrow(),
                *foreground.borrow(),
            ) {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CheckInterval;
    #[test]
    fn graph_idle_needs_local_opt_in_push_sign_in_and_foreground() {
        let mut s = AccountSettings::new(crate::accounts::providers::GRAPH.connection());
        assert!(!enabled(&s, true, true));
        let legacy = serde_json::to_value(&s).unwrap();
        assert!(legacy.get("graphIdle").is_none());
        s.graph_idle = true;
        assert!(enabled(&s, true, true));
        assert!(!enabled(&s, false, true));
        assert!(!enabled(&s, true, false));
        s.push = false;
        assert!(!enabled(&s, true, true));
        s.push = true;
        s.check_interval = CheckInterval::Manual;
        assert!(!enabled(&s, true, true));
    }

    #[test]
    fn denial_waits_for_reactivation_and_only_local_backoff_resets() {
        let mut retry = Retry::default();
        let network = Err(CoreError::Network(String::new()));
        assert_eq!(retry.failed(&network, Duration::ZERO), State::Retrying);
        assert!(retry.deadline() > Instant::now());
        assert_eq!(
            retry.failed(&Err(CoreError::NeedsReauth), Duration::ZERO),
            State::Permission
        );
        assert_eq!(retry.blocked, Some(State::Permission));
        retry.reset();
        let denied = Err(CoreError::ImapRefused("NO [NOPERM] forbidden".into()));
        assert_eq!(retry.failed(&denied, Duration::ZERO), State::Permission);
        retry.reset();
        let temporary = Err(CoreError::ImapRefused("NO [UNAVAILABLE] later".into()));
        assert_eq!(retry.failed(&temporary, Duration::ZERO), State::Retrying);
        retry.reset();
        assert!(retry.blocked.is_none() && retry.deadline() <= Instant::now());
        let limit = Instant::now() + Duration::from_secs(120);
        retry.limit = Some(limit);
        retry.reset();
        assert_eq!(retry.deadline(), limit);
    }

    #[test]
    fn a_full_channel_retains_the_pending_inbox_and_full_sync_wins() {
        let shared = push::Shared::default();
        let (tx, mut rx) = mpsc::channel(1);
        relay(&shared, &tx);
        relay(&shared, &tx);
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
        let pending = push::take(&shared);
        assert_eq!(pending, super::super::Scope::Inbox);
        assert_eq!(
            pending.and(super::super::Scope::Everything),
            super::super::Scope::Everything
        );
    }
}
