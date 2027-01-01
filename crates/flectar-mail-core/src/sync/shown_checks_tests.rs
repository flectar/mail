//! When an account shows that it checks its mail. The clock moves only when a
//! test moves it.

use super::sync_cycle_tests::deleted_mail_context;
use super::*;
use crate::sync::outage::{at_this_moment, settle_with};
use std::time::Duration;
use tokio::time::Instant;

/// A worker whose one check, of two passes, began just now.
struct Checked {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    account_id: i64,
    events: tokio::sync::broadcast::Receiver<CoreEvent>,
    began: Instant,
    worker: tokio::task::JoinHandle<()>,
}

impl Checked {
    /// The account showed `state` before, and the check takes `millis`.
    ///
    /// The runtime's timers go off at whole milliseconds since it started. So
    /// the check begins at one, or each timer would be up to one late.
    async fn start(state: &'static str, millis: u64) -> Self {
        let whole = Instant::now();
        // The store needs its time.
        tokio::time::resume();
        let (dir, ctx, config, _) = deleted_mail_context(1).await;
        let account_id = config.id;
        ctx.db
            .write(move |conn| repo::accounts::set_sync_state(conn, account_id, state))
            .await
            .unwrap();
        let events = ctx.bus.subscribe();
        tokio::time::pause();
        let past = whole.elapsed().subsec_nanos() % 1_000_000;
        tokio::time::advance(Duration::from_nanos(u64::from(1_000_000 - past))).await;
        let began = Instant::now();
        let check = Duration::from_millis(millis);
        let sync = ctx.clone();
        let worker = showing_checks(ctx.clone(), account_id, async move {
            set_state(&sync, account_id, "syncing").await;
            tokio::time::sleep_until(began + check / 2).await;
            set_state(&sync, account_id, "syncing").await;
            tokio::time::sleep_until(began + check).await;
            set_state(&sync, account_id, "idle").await;
            std::future::pending().await
        });
        let checked = Self {
            _dir: dir,
            ctx,
            account_id,
            events,
            began,
            worker: tokio::spawn(worker),
        };
        settle_with(&checked.ctx.db).await;
        checked
    }

    /// What the account told of since the last call, `millis` after the check
    /// began.
    async fn told_by(&mut self, millis: u64) -> Vec<String> {
        let at = self.began + Duration::from_millis(millis);
        tokio::time::advance(at - Instant::now()).await;
        settle_with(&self.ctx.db).await;
        let mut told = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            let CoreEvent::AccountState {
                sync_state,
                checked_for_ms,
                ..
            } = event
            else {
                panic!("{event:?}");
            };
            let ran = if sync_state == "syncing" { millis } else { 0 };
            assert_eq!(u64::from(checked_for_ms), ran);
            told.push(sync_state);
        }
        let account_id = self.account_id;
        let stored = self
            .ctx
            .db
            .read(move |conn| repo::accounts::sync_state(conn, account_id));
        let stored = at_this_moment(stored).await.unwrap().unwrap();
        assert!(told.last().is_none_or(|told| *told == stored), "{stored}");
        told
    }

    /// Whether work in the background waits.
    async fn holds_others_up(&self) -> bool {
        let pace = self.ctx.pace.clone();
        let busy = self
            .ctx
            .db
            .read(move |conn| repo::messages::foreground_busy(conn, &pace));
        at_this_moment(busy).await.unwrap()
    }
}

impl Drop for Checked {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

const NOTHING: [&str; 0] = [];

#[tokio::test(start_paused = true)]
async fn an_account_at_rest_shows_no_check_that_is_over_soon() {
    for takes in [200, 300] {
        let mut account = Checked::start("idle", takes).await;
        assert_eq!(account.told_by(199).await, NOTHING);
        assert!(account.holds_others_up().await);
        for millis in [200, 299, 300, 301, 2000] {
            assert_eq!(account.told_by(millis).await, NOTHING, "{takes} {millis}");
        }
        assert!(!account.holds_others_up().await);
    }
}

#[tokio::test(start_paused = true)]
async fn an_account_at_rest_shows_a_long_check_after_a_moment() {
    let mut account = Checked::start("idle", 500).await;
    assert_eq!(account.told_by(299).await, NOTHING);
    assert_eq!(account.told_by(300).await, ["syncing"]);
    assert_eq!(account.told_by(499).await, NOTHING);
    assert_eq!(account.told_by(500).await, ["idle"]);
    assert_eq!(account.told_by(2000).await, NOTHING);
}

#[tokio::test(start_paused = true)]
async fn an_account_that_is_not_at_rest_shows_a_check_at_once() {
    for state in ["offline", "needs_reauth", "throttled"] {
        let mut account = Checked::start(state, 200).await;
        assert_eq!(account.told_by(0).await, ["syncing"], "{state}");
        assert_eq!(account.told_by(199).await, NOTHING, "{state}");
        assert_eq!(account.told_by(200).await, ["idle"], "{state}");
        assert_eq!(account.told_by(2000).await, NOTHING, "{state}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_worker_that_was_stopped_shows_no_check() {
    let mut account = Checked::start("idle", 500).await;
    assert_eq!(account.told_by(200).await, NOTHING);
    account.worker.abort();
    assert_eq!(account.told_by(2000).await, NOTHING);
    assert!(!account.holds_others_up().await);
}
