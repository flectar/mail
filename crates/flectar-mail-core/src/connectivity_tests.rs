//! What signs of the system wake, on a clock that only the tests move.
use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::models::{AuthKind, MailProtocol, Provider};
use crate::sync::engine::AccountHandle;
use crate::sync::outage::{settle, settle_with, until};
use std::sync::atomic::{AtomicU8, Ordering};
use tokio::sync::mpsc;

fn addresses(last: u8) -> Addresses {
    Addresses {
        v4: (last != 0).then(|| Ipv4Addr::new(198, 51, 100, last).into()),
        v6: None,
    }
}

fn available(available: bool) -> Report {
    Report {
        available: Some(available),
        ..Report::default()
    }
}

/// A device whose address ends in `address`, or that has none at 0.
struct Device {
    connectivity: Arc<Connectivity>,
    address: Arc<AtomicU8>,
    front: watch::Sender<bool>,
    woken: mpsc::UnboundedReceiver<(Verdict, bool)>,
}

impl Device {
    async fn start(address: u8) -> Self {
        let connectivity = Arc::new(Connectivity::default());
        let address = Arc::new(AtomicU8::new(address));
        let (front, in_front) = watch::channel(true);
        let (wake, woken) = mpsc::unbounded_channel();
        let (running, now) = (connectivity.clone(), address.clone());
        tokio::spawn(async move {
            running
                .run(
                    in_front,
                    move || addresses(now.load(Ordering::SeqCst)),
                    move |verdict, unmetered| {
                        let _ = wake.send((verdict, unmetered));
                    },
                )
                .await;
        });
        tokio::task::yield_now().await;
        Self {
            connectivity,
            address,
            front,
            woken,
        }
    }

    fn report(&self, report: Report) {
        self.connectivity.report(report, false, false);
    }

    /// The device joins the network where its address ends in `address`, or
    /// leaves it at 0.
    fn joins(&self, address: u8) {
        self.address.store(address, Ordering::SeqCst);
        self.report(available(address != 0));
    }

    /// What wakes the accounts within `seconds`.
    async fn within(&mut self, seconds: u64) -> Vec<Verdict> {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        std::iter::from_fn(|| self.woken.try_recv().ok())
            .map(|(verdict, _)| verdict)
            .collect()
    }
}

#[tokio::test(start_paused = true)]
async fn the_network_s_return_wakes_the_accounts_within_seconds() {
    let mut device = Device::start(1).await;
    device.joins(0);
    assert_eq!(device.within(60).await, []);
    device.joins(1);
    assert_eq!(device.within(2).await, [Verdict::Returned]);
    // Nothing goes on by itself.
    assert_eq!(device.within(24 * 3600).await, []);
}

#[tokio::test(start_paused = true)]
async fn an_app_started_without_a_network_hears_of_the_first() {
    let mut device = Device::start(0).await;
    device.joins(1);
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}

#[tokio::test(start_paused = true)]
async fn another_network_counts_as_a_return_and_the_rest_as_a_change() {
    let mut device = Device::start(1).await;
    // The same as before, such as a route more.
    device.joins(1);
    assert_eq!(device.within(400).await, [Verdict::Changed]);
    // Another address.
    device.joins(2);
    assert_eq!(device.within(400).await, [Verdict::Returned]);
    // The same address on another network, by the system's own number.
    let on = |network| Report {
        network: Some(network),
        ..available(true)
    };
    device.report(on(7));
    assert_eq!(device.within(400).await, [Verdict::Changed]);
    device.report(on(8));
    assert_eq!(device.within(400).await, [Verdict::Returned]);
    // Away and back between two looks.
    device.report(available(false));
    device.report(available(true));
    assert_eq!(device.within(400).await, [Verdict::Returned]);
}

/// A first address of another kind leaves the connections there are alone.
#[test]
fn an_address_more_is_no_return() {
    let v6 = Some(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2).into());
    let more = Addresses { v6, ..addresses(1) };
    assert!(!more.lost(addresses(1)));
    assert!(addresses(1).lost(more));
}

/// A service that manages none of the computer's connections says that there
/// is no network, though there is one.
#[tokio::test(start_paused = true)]
async fn a_system_that_never_saw_a_network_is_not_believed() {
    let mut device = Device::start(1).await;
    device.report(available(false));
    assert_eq!(device.within(400).await, [Verdict::Changed]);
}

#[tokio::test(start_paused = true)]
async fn waking_waits_for_the_network() {
    let mut device = Device::start(1).await;
    device.connectivity.woke();
    assert_eq!(device.within(2).await, [Verdict::Returned]);

    // The network is there a while after the device woke, and nothing tells.
    tokio::time::sleep(Duration::from_secs(3600)).await;
    device.address.store(0, Ordering::SeqCst);
    device.connectivity.woke();
    assert_eq!(device.within(5).await, []);
    device.address.store(1, Ordering::SeqCst);
    assert_eq!(device.within(10).await, [Verdict::Returned]);
}

/// That there is a network is what the system said before the sleep, so the
/// accounts wait for an address.
#[tokio::test(start_paused = true)]
async fn waking_does_not_take_the_network_from_before_for_granted() {
    let mut device = Device::start(1).await;
    device.joins(1);
    device.within(3600).await;
    device.address.store(0, Ordering::SeqCst);
    device.connectivity.woke();
    assert_eq!(device.within(5).await, []);
    device.address.store(1, Ordering::SeqCst);
    assert_eq!(device.within(10).await, [Verdict::Returned]);

    // Where no address was ever found, the system's word counts.
    let mut device = Device::start(0).await;
    device.report(available(true));
    device.within(3600).await;
    device.connectivity.woke();
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}

/// A connection that comes and goes every few seconds wakes the accounts ever
/// less often, and its last return is never lost.
#[tokio::test(start_paused = true)]
async fn a_flapping_network_wakes_the_accounts_ever_less_often() {
    let mut device = Device::start(1).await;
    let mut woken = 0;
    for _ in 0..360 {
        device.joins(0);
        woken += device.within(4).await.len();
        device.joins(1);
        woken += device.within(6).await.len();
    }
    // An hour of it: 5, 10, 20 seconds and so on to five minutes.
    assert!((10..=20).contains(&woken), "{woken}");
    device.joins(0);
    device.within(5).await;
    device.joins(1);
    assert_eq!(device.within(301).await, [Verdict::Returned]);

    // After a quiet time a return wakes them at once again, and time asleep
    // is quiet too.
    device.within(1).await;
    crate::net::sleep_for(Duration::from_secs(8 * 3600));
    device.connectivity.woke();
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}

#[tokio::test(start_paused = true)]
async fn an_app_behind_others_waits_until_it_is_in_front() {
    let mut device = Device::start(1).await;
    device.front.send_replace(false);
    device.joins(0);
    device.joins(2);
    assert_eq!(device.within(30).await, []);
    device.front.send_replace(true);
    assert_eq!(device.within(2).await, [Verdict::Returned]);

    // Back after a moment, nothing happened. After longer, the system may
    // have ended its connections.
    device.within(600).await;
    device.front.send_replace(false);
    device.within(10).await;
    device.front.send_replace(true);
    assert_ne!(device.within(400).await, [Verdict::Returned]);
    device.front.send_replace(false);
    device.within(1).await;
    crate::net::sleep_for(Duration::from_secs(300));
    device.within(1).await;
    device.front.send_replace(true);
    assert_eq!(device.within(2).await, [Verdict::Returned]);
}

/// A core whose accounts have the states given, and what their workers are
/// told.
async fn core(
    states: &[&'static str],
) -> (
    tempfile::TempDir,
    Core,
    Vec<i64>,
    mpsc::UnboundedReceiver<(i64, SyncCmd, Instant)>,
) {
    let directory = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.path().join("credentials.json"),
    ));
    let core =
        Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
            .await
            .unwrap();
    let (told, heard) = mpsc::unbounded_channel();
    let mut ids = Vec::new();
    for (number, state) in states.iter().copied().enumerate() {
        let id = core
            .db
            .write(move |conn| {
                let id = repo::accounts::insert(
                    conn,
                    &repo::accounts::NewAccount {
                        email: &format!("me{number}@example.test"),
                        display_name: None,
                        avatar_url: None,
                        provider: Provider::Generic,
                        auth_kind: AuthKind::Password,
                        mail_protocol: MailProtocol::Imap,
                        username: "me",
                        jmap_url: "",
                        jmap_account_id: None,
                        ews_url: "",
                        incoming_host: "127.0.0.1",
                        incoming_port: 1,
                        smtp_host: "127.0.0.1",
                        smtp_port: 1,
                    },
                    &crate::db::testutil::account_settings(),
                )?;
                repo::accounts::set_sync_state(conn, id, state)?;
                Ok(id)
            })
            .await
            .unwrap();
        let (tx, mut rx) = mpsc::channel(8);
        core.handles
            .write()
            .await
            .insert(id, AccountHandle::for_test(id, tx));
        let told = told.clone();
        tokio::spawn(async move {
            while let Some(command) = rx.recv().await {
                let _ = told.send((id, command, Instant::now()));
            }
        });
        ids.push(id);
    }
    (directory, core, ids, heard)
}

fn drained(heard: &mut mpsc::UnboundedReceiver<(i64, SyncCmd, Instant)>) -> Vec<(i64, Instant)> {
    std::iter::from_fn(|| heard.try_recv().ok())
        .map(|(id, command, at)| {
            assert!(matches!(command, SyncCmd::NetworkBack), "{command:?}");
            (id, at)
        })
        .collect()
}

#[tokio::test]
async fn a_change_wakes_only_accounts_that_are_offline() {
    let (_directory, core, ids, mut heard) =
        core(&["idle", "offline", "needs_reauth", "idle"]).await;
    let mut offline = core.pace.returned(ids[1]);
    let mut idle = core.pace.returned(ids[0]);
    let mut any = core.pace.network_returned();
    let mut events = core.bus.subscribe();
    core.wake_accounts(false, false).await;
    assert!(matches!(events.try_recv(), Ok(CoreEvent::NetworkBack)));
    until(|| !heard.is_empty()).await;
    settle().await;
    let woken = drained(&mut heard);
    assert_eq!(
        woken.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [ids[1]]
    );
    assert!(offline.take() && !offline.take());
    assert!(!idle.take() && !any.take());
}

/// The calendars this device subscribed to belong to no account.
#[tokio::test]
async fn a_return_wakes_the_calendars_published_on_the_web() {
    let (_directory, core, _ids, _heard) = core(&[]).await;
    let mut nudges = core.cal_tasks.watch(THIS_DEVICE).await;
    core.wake_accounts(true, false).await;
    assert!(nudges.try_recv().is_err(), "it subscribes to none");
    core.calendar_db
        .write(|conn| {
            conn.execute(
                "INSERT INTO calendar_connections (account_id, kind, base_url, last_error)
                 VALUES (0, 'subscription', '', 'offline')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core.wake_accounts(false, false).await;
    assert!(nudges.try_recv().is_ok());
}

/// Many accounts don't connect in the same second, and those that are
/// offline go first.
#[tokio::test]
async fn a_return_wakes_many_accounts_in_turns() {
    let (_directory, core, ids, mut heard) = core(&[
        "idle", "idle", "idle", "idle", "idle", "idle", "idle", "offline",
    ])
    .await;
    let before = crate::net::proxy::generation();
    let mut returned = core.pace.network_returned();
    let mut last = core.pace.returned(ids[6]);
    tokio::time::pause();
    let waking = tokio::spawn({
        let core = core.clone();
        async move { core.wake_accounts(true, false).await }
    });
    // The first go at once. A timer due now fires at the next millisecond.
    let mut woken = Vec::new();
    let started = std::time::Instant::now();
    while woken.len() < 3 && started.elapsed() < Duration::from_secs(60) {
        settle_with(&core.db).await;
        tokio::time::advance(Duration::from_millis(2)).await;
        woken.extend(drained(&mut heard));
    }
    settle_with(&core.db).await;
    woken.extend(drained(&mut heard));
    // What people open doesn't wait for the account's turn.
    assert!(returned.take() && !last.take());
    // New requests get new connections.
    assert!(crate::net::proxy::generation() > before);
    assert_eq!(woken.len(), 3, "{woken:?}");
    assert_eq!(woken[0].0, ids[7]);
    for _ in 0..30 {
        tokio::time::advance(Duration::from_millis(500)).await;
        settle_with(&core.db).await;
        let now = drained(&mut heard);
        assert!(now.len() <= 1, "{now:?}");
        woken.extend(now);
    }
    assert_eq!(woken.len(), ids.len());
    waking.await.unwrap();
}

/// A device that slept can have missed mail without being offline for the
/// app. Agents hear so at once of each account that then checks, and not of
/// the others, which would stay at catching up.
#[tokio::test]
async fn once_the_network_is_back_no_sync_from_before_counts() {
    let (_directory, core, ids, mut heard) = core(&[
        "idle",
        "idle",
        "idle",
        "idle",
        "idle",
        "syncing",
        "offline",
        "needs_reauth",
        "idle",
    ])
    .await;
    let (last, refused, manual) = (ids[5], ids[7], ids[8]);
    core.db
        .write(move |conn| {
            let mut settings = repo::accounts::get_config(conn, manual)?.unwrap().settings;
            settings.check_interval = CheckInterval::Manual;
            repo::accounts::set_settings(conn, manual, &settings)
        })
        .await
        .unwrap();
    let moments = || {
        ids.iter()
            .map(|id| core.sync_baseline.of(*id))
            .collect::<Vec<_>>()
    };
    let before = moments();
    std::thread::sleep(Duration::from_millis(5));
    // Another network wakes only the account that is offline.
    core.wake_accounts(false, false).await;
    until(|| !heard.is_empty()).await;
    assert_eq!(moments(), before);

    let mut its_turn = core.pace.returned(last);
    tokio::time::pause();
    let waking = tokio::spawn({
        let core = core.clone();
        async move { core.wake_accounts(true, false).await }
    });
    until(|| core.sync_baseline.of(last) > before[5]).await;
    assert!(!its_turn.take());
    for (at, id) in ids.iter().enumerate() {
        let noted = core.sync_baseline.of(*id) > before[at];
        assert_eq!(noted, ![refused, manual].contains(id), "account {at}");
    }
    let noted = moments();
    for _ in 0..30 {
        tokio::time::advance(Duration::from_millis(500)).await;
        settle_with(&core.db).await;
    }
    waking.await.unwrap();
    assert!(its_turn.take());
    drained(&mut heard);
    // Its turn doesn't move the moment, as its check may be through by then.
    assert_eq!(moments(), noted);
}

/// For each account that is through with its check another one goes, before
/// its time.
#[tokio::test]
async fn an_account_that_is_through_after_a_return_lets_another_go() {
    let (_directory, core, ids, mut heard) = core(&["offline"; 5]).await;
    tokio::time::pause();
    let waking = tokio::spawn({
        let core = core.clone();
        async move { core.wake_accounts(true, false).await }
    });
    let mut woken = Vec::new();
    for (through, id) in ids.iter().take(3).enumerate() {
        let started = std::time::Instant::now();
        while woken.len() < 3 + through && started.elapsed() < Duration::from_secs(60) {
            settle_with(&core.db).await;
            tokio::time::advance(Duration::from_millis(2)).await;
            woken.extend(drained(&mut heard));
        }
        settle_with(&core.db).await;
        woken.extend(drained(&mut heard));
        assert_eq!(woken.len(), 3 + through, "{woken:?}");
        core.pace.checked(*id);
    }
    waking.await.unwrap();
}

/// From mobile data every pass must know already that it costs.
#[tokio::test]
async fn whether_it_is_metered_holds_before_an_account_wakes() {
    let (_directory, core, _ids, mut heard) = core(&["idle"]).await;
    core.metered.set_pause(true);
    assert!(!core.downloads_wait());
    core.network_report(Report {
        available: Some(true),
        metered: Some(true),
        network: Some(2),
    });
    assert!(core.downloads_wait());
    assert!(drained(&mut heard).is_empty());
}

#[tokio::test]
async fn mail_that_reached_no_server_goes_out_at_once() {
    let (_directory, core, ids, _heard) = core(&["idle"]).await;
    let account = ids[0];
    let in_an_hour = now_ms() + 3_600_000;
    let (waiting, scheduled) = core
        .db
        .write(move |conn| {
            let send = |conn: &rusqlite::Connection| {
                conn.execute(
                    "INSERT INTO pending_actions
                        (account_id, kind, payload, state, not_before, created_at)
                     VALUES (?1, 'send', '{}', 'pending', ?2, 0)",
                    rusqlite::params![account, in_an_hour],
                )?;
                Ok::<_, CoreError>(conn.last_insert_rowid())
            };
            Ok((send(conn)?, send(conn)?))
        })
        .await
        .unwrap();
    core.pace.account(account).send_unreached(waiting);
    assert!(core.expedite_unreached_sends(account).await);
    let due = core
        .db
        .read(move |conn| {
            let due = |id: i64| {
                conn.query_row(
                    "SELECT not_before FROM pending_actions WHERE id = ?1",
                    [id],
                    |row| row.get::<_, i64>(0),
                )
            };
            Ok((due(waiting)?, due(scheduled)?))
        })
        .await
        .unwrap();
    assert!(due.0 <= now_ms());
    // One set for later stays so.
    assert_eq!(due.1, in_an_hour);
}

#[test]
fn a_server_that_refused_the_sign_in_is_left_alone() {
    assert!(!may_try_again(CoreError::NeedsReauth.code()));
    assert!(may_try_again(&CoreError::Offline.to_string()));
    assert!(may_try_again(
        &CoreError::CalDav("no answer in time".into()).to_string()
    ));
}
