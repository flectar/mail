//! What brings the workers that download older mail and message texts to look
//! again, and what doesn't. The clock moves only when a test moves it.

use super::sync_cycle_tests::deleted_mail_context;
use super::*;
use crate::error::LimitKind;
use crate::sync::outage::{Outage, at_this_moment, settle, until};
use crate::sync::rest::SETTLE;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::advance;

const OVER_A_MINUTE: Duration = Duration::from_secs(61);

#[derive(Debug, Clone, Copy)]
enum Worker {
    History,
    Texts,
}

const WORKERS: [Worker; 2] = [Worker::History, Worker::Texts];

/// A worker of an account whose server closes every connection: each that
/// comes says that the worker found something to download.
struct Running {
    server: Outage,
    dir: tempfile::TempDir,
    ctx: SyncCtx,
    config: AccountConfig,
    settings: watch::Sender<AccountSettings>,
    nudge: mpsc::Sender<()>,
    opened: FolderChecks,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
        tokio::time::resume();
    }
}

impl Running {
    /// The worker after its first look, on an account that `prepare` changed.
    async fn start(
        worker: Worker,
        something_waits: bool,
        prepare: impl FnOnce(&SyncCtx, &mut AccountConfig),
    ) -> Self {
        let server = Outage::start().await;
        let (dir, ctx, mut config, _) = deleted_mail_context(server.port).await;
        prepare(&ctx, &mut config);
        crate::db::testutil::store_settings(&ctx.db, &config).await;
        if something_waits {
            leave(worker, &ctx.db, config.id).await;
        }
        let (settings, settings_rx) = watch::channel(config.settings.clone());
        let (nudge, nudges) = mpsc::channel(1);
        tokio::time::pause();
        let (sync, account) = (ctx.clone(), config.clone());
        let opened = FolderChecks::default();
        let task = match worker {
            Worker::History => {
                let (pool_tx, _) = mpsc::channel(1);
                tokio::spawn(run_history_backfill(
                    sync,
                    account,
                    (nudges, opened.clone()),
                    pool_tx,
                    settings_rx,
                ))
            }
            Worker::Texts => tokio::spawn(run_backfill_pool(sync, account, nudges, settings_rx)),
        };
        nudge.try_send(()).unwrap();
        let running = Self {
            server,
            dir,
            ctx,
            config,
            settings,
            nudge,
            opened,
            task,
        };
        running.turns().await;
        running
    }

    /// Lets the worker do all it does at this moment, without a write.
    async fn turns(&self) {
        for _ in 0..50 {
            at_this_moment(self.ctx.db.read(|_| Ok(()))).await.unwrap();
        }
        settle().await;
    }

    async fn looks_after(&self, time: Duration) -> usize {
        advance(time).await;
        self.turns().await;
        self.server.connections()
    }

    /// Something to download that no one tells the worker of.
    async fn leave_unsaid(&self, worker: Worker) {
        at_this_moment(leave(worker, &self.unfollowed(), self.config.id)).await;
    }

    /// The same store, with a count of writes of its own.
    fn unfollowed(&self) -> Db {
        Db::open(&self.dir.path().join("mail.db")).unwrap()
    }
}

/// Leaves something for `worker` to download.
async fn leave(worker: Worker, db: &Db, account_id: i64) {
    db.write(move |conn| {
        match worker {
            Worker::History => {
                repo::folders::upsert(conn, account_id, "Projects", Some("/"), None)?;
            }
            Worker::Texts => {
                conn.execute(
                    "INSERT INTO threads (account_id, subject_norm, last_message_at)
                     VALUES (?1, 'waits', ?2)",
                    [account_id, now_ms()],
                )?;
                conn.execute(
                    "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id,
                                           subject, from_addr, date, body_state)
                     SELECT last_insert_rowid(), ?1, id, 5, 'waits', 'Waits', 'a@example.test',
                            ?2, 'none'
                     FROM folders WHERE account_id = ?1 AND role = 'inbox'",
                    [account_id, now_ms()],
                )?;
            }
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_worker_with_nothing_left_waits_for_a_write() {
    for worker in WORKERS {
        let running = Running::start(worker, false, |_, _| ()).await;
        running.leave_unsaid(worker).await;
        for _ in 0..10 {
            assert_eq!(running.looks_after(OVER_A_MINUTE).await, 0, "{worker:?}");
        }
        at_this_moment(running.ctx.db.write(|_| Ok(())))
            .await
            .unwrap();
        // The worker has to hear of it before its wait can pass.
        settle().await;
        advance(SETTLE + Duration::from_millis(2)).await;
        until(|| running.server.connections() > 0).await;
    }
}

/// Many writes bring a look a minute, and the first after a long rest brings
/// one soon.
#[tokio::test(start_paused = true)]
async fn many_writes_bring_one_look_a_minute() {
    let (written, mut writes) = watch::channel(0_u64);
    let looks = Arc::new(AtomicUsize::new(0));
    let (_nudge, mut nudges) = mpsc::channel(1);
    let settings = crate::db::testutil::account_settings();
    let (_settings, mut settings_rx) = watch::channel(settings);
    let counted = looks.clone();
    let worker = tokio::spawn(async move {
        let rest = Rest::UntilChanged { retry_at: None };
        while rest.over(&mut nudges, &mut settings_rx, &mut writes).await {
            writes.mark_unchanged();
            counted.fetch_add(1, Ordering::SeqCst);
        }
    });
    settle().await;
    let looks = || looks.load(Ordering::SeqCst);
    advance(Duration::from_secs(3_600)).await;
    settle().await;
    assert_eq!(looks(), 0);

    for second in 0..=300 {
        written.send_modify(|writes| *writes += 1);
        advance(Duration::from_secs(1)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        if second == 6 {
            assert_eq!(looks(), 1);
        }
    }
    assert_eq!(looks(), 5);
    worker.abort();
}

#[tokio::test]
async fn a_worker_goes_on_once_the_network_is_not_metered() {
    for worker in WORKERS {
        let costly = Arc::new(AtomicBool::new(true));
        let probe = costly.clone();
        let running = Running::start(worker, true, |ctx, _| {
            ctx.metered.set_pause(true);
            ctx.metered
                .set_probe(Arc::new(move || probe.load(Ordering::SeqCst)));
        })
        .await;
        assert_eq!(running.looks_after(OVER_A_MINUTE).await, 0, "{worker:?}");
        costly.store(false, Ordering::SeqCst);
        advance(OVER_A_MINUTE).await;
        until(|| running.server.connections() > 0).await;
    }
}

#[tokio::test]
async fn a_worker_goes_on_after_a_wait_the_server_asked_for() {
    for worker in WORKERS {
        let running = Running::start(worker, true, |ctx, config| {
            ctx.pace
                .account(config.id)
                .limited(&CoreError::RateLimited {
                    service: "mail.example.test".into(),
                    kind: LimitKind::Requests,
                    retry_after: Some(Duration::from_secs(300)),
                    detail: "slow down".into(),
                });
        })
        .await;
        for _ in 0..4 {
            assert_eq!(running.looks_after(OVER_A_MINUTE).await, 0, "{worker:?}");
        }
        let pace = running.ctx.pace.account(running.config.id);
        while pace.paused().is_some() {
            advance(Duration::from_secs(10)).await;
        }
        advance(OVER_A_MINUTE).await;
        until(|| running.server.connections() > 0).await;
    }
}

#[tokio::test]
async fn a_worker_goes_on_once_the_account_signs_in_again() {
    for worker in WORKERS {
        let running = Running::start(worker, true, |ctx, config| {
            ctx.pace.account(config.id).sign_in_refused();
        })
        .await;
        let soon = Duration::from_secs(1);
        assert_eq!(running.looks_after(soon).await, 0, "{worker:?}");
        running.ctx.pace.account(running.config.id).signed_in();
        advance(OVER_A_MINUTE).await;
        until(|| running.server.connections() > 0).await;
    }
}

/// As long as something is left and no connection works, a worker tries each
/// minute, so also after the network came back.
#[tokio::test]
async fn a_worker_without_a_connection_tries_each_minute() {
    for worker in WORKERS {
        let running = Running::start(worker, true, |_, _| ()).await;
        until(|| running.server.connections() > 0).await;
        for _ in 0..3 {
            let before = running.looks_after(Duration::ZERO).await;
            advance(OVER_A_MINUTE).await;
            until(|| running.server.connections() > before).await;
        }
    }
}

#[tokio::test]
async fn changed_settings_wake_a_worker_with_nothing_left() {
    for worker in WORKERS {
        let running = Running::start(worker, true, |_, config| match worker {
            Worker::History => {
                config.settings.unsynced_folders.insert("Projects".into());
            }
            Worker::Texts => config.settings.download = DownloadPolicy::Headers,
        })
        .await;
        for _ in 0..3 {
            assert_eq!(running.looks_after(OVER_A_MINUTE).await, 0, "{worker:?}");
        }
        let mut config = running.config.clone();
        config.settings.unsynced_folders.clear();
        config.settings.download = DownloadPolicy::Messages;
        let store = running.unfollowed();
        at_this_moment(crate::db::testutil::store_settings(&store, &config)).await;
        running.settings.send(config.settings.clone()).unwrap();
        until(|| running.server.connections() > 0).await;
    }
}

/// A folder left out gets its older mail once someone opened it, but no longer
/// after it synced and was left out again.
#[tokio::test]
async fn an_opened_folder_gets_its_older_mail_until_it_is_left_out_again() {
    let running = Running::start(Worker::History, true, |_, config| {
        config.settings.unsynced_folders.insert("Projects".into());
    })
    .await;
    let account_id = running.config.id;
    let projects = at_this_moment(running.ctx.db.write(move |conn| {
        let folders = repo::folders::list(conn, Some(account_id))?;
        let projects = folders.iter().find(|f| f.path == "Projects").unwrap().id;
        repo::folders::set_backfill(conn, projects, Some(10), false)?;
        Ok(projects)
    }))
    .await
    .unwrap();
    for _ in 0..3 {
        assert_eq!(running.looks_after(OVER_A_MINUTE).await, 0);
    }
    running.opened.lock().unwrap().insert(projects);
    running.nudge.try_send(()).unwrap();
    until(|| running.server.connections() > 0).await;

    let store = running.unfollowed();
    for left_out in [false, true] {
        let mut config = running.config.clone();
        if !left_out {
            config.settings.unsynced_folders.clear();
        }
        let before = running.looks_after(Duration::ZERO).await;
        at_this_moment(crate::db::testutil::store_settings(&store, &config)).await;
        running.settings.send(config.settings).unwrap();
        if !left_out {
            until(|| running.server.connections() > before).await;
        }
    }
    let before = running.looks_after(OVER_A_MINUTE).await;
    for _ in 0..3 {
        assert_eq!(running.looks_after(OVER_A_MINUTE).await, before);
    }
}

/// A header that failed gets its next try at its time, without a write.
#[tokio::test]
async fn a_header_that_failed_wakes_the_worker_when_its_time_comes() {
    let running = Running::start(Worker::History, false, |_, _| ()).await;
    let retry_at = now_ms() + 2_000;
    let account_id = running.config.id;
    at_this_moment(running.ctx.db.write(move |conn| {
        let inbox = repo::folders::list(conn, Some(account_id))?.remove(0);
        repo::sync_failures::record_header(conn, inbox.id, 5, Some(retry_at), "cut short", None)?;
        Ok(())
    }))
    .await
    .unwrap();
    // This look finds that its time hasn't come.
    let seen = running.looks_after(OVER_A_MINUTE).await;
    assert!(seen == 0 || now_ms() >= retry_at);
    let started = std::time::Instant::now();
    while running.server.connections() == 0 {
        assert!(started.elapsed() < Duration::from_secs(60), "no new try");
        running.looks_after(Duration::from_secs(10)).await;
    }
    assert!(now_ms() >= retry_at);
}
