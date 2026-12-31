//! What this device's system tells of its network and its sleep, and the
//! accounts it wakes. The timers of the mail workers wait for minutes after
//! failures, and stand still while a computer sleeps, so without a word from
//! the system new mail is late after the lid opens or the network returns.
//!
//! The app passes on what the system reports ([`Core::network_report`],
//! [`Core::device_woke`]), which can be much and often: a system tells of
//! each address and route by itself. So a moment after the last sign this
//! module compares the network with how it was, and tells two cases apart:
//!
//! - The network is back or another one ([`Verdict::Returned`]): connections
//!   made before it may be dead without a sign, so every account checks its
//!   own, and looks for mail.
//! - Something else about it changed ([`Verdict::Changed`]): only what
//!   couldn't reach its server tries again. What works is left alone.
//!
//! Nothing runs here while the system reports nothing.

use crate::Core;
use crate::calendar_subscriptions::THIS_DEVICE;
use crate::db::repo;
use crate::error::CoreError;
use crate::events::CoreEvent;
use crate::models::{CheckInterval, now_ms};
use crate::net::slept;
use crate::sync::engine::SyncCmd;
use crate::sync::pacing;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

/// How long after a sign the network is looked at, as signs come in bursts
/// while a connection is made.
const SETTLE: Duration = Duration::from_secs(1);
/// After a sign, a device that has no network looks again this often, twice
/// as late each time, for systems that tell of an address before it can be
/// used. Then only the next sign has it look.
const LOOK_FIRST: Duration = Duration::from_secs(2);
const LOOKS: u32 = 5;
/// The time between two times that the accounts are woken: twice as long each
/// time while a connection comes and goes, and from the start again once it
/// was quiet for [`QUIET`].
const GAP_FIRST: Duration = Duration::from_secs(5);
const GAP_MOST: Duration = Duration::from_secs(5 * 60);
const QUIET: Duration = Duration::from_secs(5 * 60);
/// An app out of the front for this long comes back as from sleep, where the
/// system stops it meanwhile.
const AWAY: Duration = Duration::from_secs(60);

/// What the system says of the network now. `None` is what it doesn't tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Report {
    /// Whether there is a network.
    pub available: Option<bool>,
    /// Whether it costs by the byte, such as a phone's mobile data.
    pub metered: Option<bool>,
    /// The system's own number for the network in use.
    pub network: Option<u64>,
}

/// What a look at the network found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Verdict {
    Changed,
    Returned,
}

/// The addresses the device's connections leave from. None of a kind while
/// no route leads out over it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Addresses {
    v4: Option<IpAddr>,
    v6: Option<IpAddr>,
}

impl Addresses {
    /// The ones in use now, by the routes to an address of the ranges for
    /// documentation (RFC 5737, RFC 3849). Connecting a UDP socket sends
    /// nothing: it only picks the route.
    pub(crate) fn now() -> Self {
        let towards = |from: IpAddr, to: IpAddr| {
            let socket = UdpSocket::bind((from, 0)).ok()?;
            socket.connect((to, 9)).ok()?;
            let address = socket.local_addr().ok()?.ip();
            (!address.is_unspecified() && !address.is_loopback()).then_some(address)
        };
        Self {
            v4: towards(
                Ipv4Addr::UNSPECIFIED.into(),
                Ipv4Addr::new(192, 0, 2, 1).into(),
            ),
            v6: towards(
                Ipv6Addr::UNSPECIFIED.into(),
                Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1).into(),
            ),
        }
    }

    fn any(self) -> bool {
        self.v4.is_some() || self.v6.is_some()
    }

    /// Whether one in use `before` no longer is, so its connections are dead.
    fn lost(self, before: Self) -> bool {
        (before.v4.is_some() && before.v4 != self.v4)
            || (before.v6.is_some() && before.v6 != self.v6)
    }
}

/// What the system told since the last look.
#[derive(Debug, Clone, Copy, Default)]
struct Signs {
    /// What it said last, kept from one look to the next.
    available: Option<bool>,
    network: Option<u64>,
    /// It said before that there is a network, so its word that there is
    /// none counts. Some that manage only part of a computer's connections
    /// always say so.
    was_available: bool,
    /// The network went away in between, though it may be back.
    gone: bool,
    woke: bool,
    /// Downloads that waited for an unmetered connection may go on.
    unmetered: bool,
}

/// Compares the network with how it was.
#[derive(Debug)]
struct Judge {
    online: bool,
    addresses: Addresses,
    /// The device had an address once, and none since it woke: that there is
    /// a network is what the system said before the sleep.
    had_address: bool,
    woken: bool,
    network: Option<u64>,
    /// What the accounts are still to be woken for.
    owed: Option<Verdict>,
}

impl Judge {
    fn new(addresses: Addresses) -> Self {
        Self {
            online: addresses.any(),
            addresses,
            had_address: addresses.any(),
            woken: false,
            network: None,
            owed: None,
        }
    }

    /// Look at the network: what to wake the accounts for, once there is one.
    fn look(&mut self, signs: Signs, addresses: Addresses) -> Option<Verdict> {
        self.had_address |= addresses.any();
        self.woken = (self.woken || signs.woke) && self.had_address && !addresses.any();
        let online = match signs.available {
            Some(true) => !self.woken,
            Some(false) if signs.was_available => false,
            _ => addresses.any(),
        };
        let another =
            self.network.is_some() && signs.network.is_some() && self.network != signs.network;
        let found = if signs.woke
            || signs.gone
            || another
            || !self.online
            || (online && addresses.lost(self.addresses))
        {
            Verdict::Returned
        } else {
            Verdict::Changed
        };
        self.owed = self.owed.max(Some(found));
        self.online = online;
        self.network = signs.network.or(self.network);
        if !online {
            return None;
        }
        self.addresses = addresses;
        self.owed
    }
}

/// How far apart the accounts are woken.
#[derive(Debug, Default)]
struct Spacing {
    /// When they were last, by a clock that counts sleep, and the time from
    /// then to the next.
    last: Option<(Duration, Duration)>,
}

impl Spacing {
    /// How long the next waking still waits at `now`.
    fn left(&self, now: Duration) -> Duration {
        self.last
            .map_or(Duration::ZERO, |(at, gap)| (at + gap).saturating_sub(now))
    }

    fn woken(&mut self, now: Duration) {
        let gap = match self.last {
            Some((at, gap)) if now.saturating_sub(at) < gap + QUIET => (gap * 2).min(GAP_MOST),
            _ => GAP_FIRST,
        };
        self.last = Some((now, gap));
    }
}

/// The device's network as the system reports it.
#[derive(Default)]
pub(crate) struct Connectivity {
    signs: Mutex<Signs>,
    told: Notify,
}

impl Connectivity {
    fn signs(&self) -> MutexGuard<'_, Signs> {
        self.signs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(&self, report: Report, unmetered: bool, metered_moved: bool) {
        // One that tells only what it told before is no sign.
        if report.available.is_none() && report.network.is_none() && !metered_moved {
            return;
        }
        let mut signs = self.signs();
        if let Some(available) = report.available {
            signs.gone |= !available && signs.available == Some(true);
            signs.was_available |= available;
            signs.available = Some(available);
        }
        signs.network = report.network.or(signs.network);
        signs.unmetered |= unmetered;
        drop(signs);
        self.told.notify_one();
    }

    fn woke(&self) {
        self.signs().woke = true;
        self.told.notify_one();
    }

    /// What was told since the last call.
    fn take(&self) -> Signs {
        let mut signs = self.signs();
        let taken = *signs;
        signs.gone = false;
        signs.woke = false;
        signs.unmetered = false;
        taken
    }

    /// Wait for signs, and have `wake` wake the accounts for what they mean,
    /// while the app is in front. `wake` also learns whether downloads that
    /// waited for an unmetered connection may go on.
    async fn run(
        &self,
        mut front: watch::Receiver<bool>,
        addresses: impl Fn() -> Addresses,
        mut wake: impl FnMut(Verdict, bool),
    ) {
        let started = Instant::now();
        // Goes on while the device sleeps.
        let clock = || started.elapsed() + slept();
        let mut judge = Judge::new(addresses());
        let (mut returns, mut changes) = (Spacing::default(), Spacing::default());
        let mut look_at: Option<Instant> = None;
        let mut looks = 0;
        let mut unmetered = false;
        let mut left_front = (!*front.borrow_and_update()).then(clock);
        loop {
            let look = async {
                match look_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = self.told.notified() => {
                    looks = 0;
                    let at = Instant::now() + SETTLE;
                    look_at = Some(look_at.map_or(at, |planned| planned.min(at)));
                    continue;
                }
                moved = front.changed() => {
                    if moved.is_err() {
                        return;
                    }
                    if !*front.borrow_and_update() {
                        left_front.get_or_insert_with(clock);
                    } else if let Some(left) = left_front.take() {
                        if clock().saturating_sub(left) >= AWAY {
                            self.signs().woke = true;
                        }
                        // What was told meanwhile waited for this.
                        looks = 0;
                        look_at = Some(Instant::now() + SETTLE);
                    }
                    continue;
                }
                () = look, if left_front.is_none() => {}
            }
            look_at = None;
            let signs = self.take();
            unmetered |= signs.unmetered;
            let Some(verdict) = judge.look(signs, addresses()) else {
                if looks < LOOKS {
                    look_at = Some(Instant::now() + LOOK_FIRST * 2u32.pow(looks));
                    looks += 1;
                }
                continue;
            };
            let spacing = match verdict {
                Verdict::Returned => &mut returns,
                Verdict::Changed => &mut changes,
            };
            let left = spacing.left(clock());
            if !left.is_zero() {
                look_at = Some(Instant::now() + left);
                continue;
            }
            spacing.woken(clock());
            judge.owed = None;
            tracing::info!(kind = ?verdict, "network: waking the accounts");
            wake(verdict, std::mem::take(&mut unmetered));
        }
    }
}

/// Tells one worker that the network came back, or as [`pacing::Pace::asked`]
/// that someone wants a check.
pub(crate) struct Returned(pub(crate) watch::Receiver<u64>);

impl Returned {
    /// Once the network came back since the last look.
    pub(crate) async fn wait(&mut self) {
        if self.0.changed().await.is_err() {
            std::future::pending().await
        }
    }

    /// Whether the network came back since the last look.
    pub(crate) fn take(&mut self) -> bool {
        let returned = self.0.has_changed().unwrap_or(false);
        self.0.mark_unchanged();
        returned
    }
}

/// An account to wake.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asleep {
    id: i64,
    /// Its last pass couldn't reach the server.
    offline: bool,
    /// Its server refused its sign-in, which another network doesn't change.
    refused: bool,
    /// It checks for new mail only when asked.
    only_when_asked: bool,
}

impl Core {
    /// The system told of the network: at the start, and whenever something
    /// about it changed. Whether it is metered holds from here on, before
    /// any account is woken.
    pub fn network_report(&self, report: Report) {
        let moved = report
            .metered
            .is_some_and(|metered| self.metered.set(metered));
        let unmetered = moved && report.metered == Some(false) && self.metered.pauses();
        self.connectivity.report(report, unmetered, moved);
    }

    /// The device woke from sleep.
    pub fn device_woke(&self) {
        self.connectivity.woke();
    }

    /// Wakes the accounts when the network came back or changed.
    pub(crate) async fn connectivity_loop(self) {
        let connectivity = Arc::clone(&self.connectivity);
        let mut returning: Option<tokio::task::JoinHandle<()>> = None;
        connectivity
            .run(
                crate::foreground::watch(),
                Addresses::now,
                |verdict, unmetered| {
                    let core = self.clone();
                    match verdict {
                        Verdict::Returned => {
                            // Accounts of the last time that still wait for
                            // their turn get it now.
                            if let Some(previous) = returning.take() {
                                previous.abort();
                            }
                            returning = Some(crate::tasks::spawn(async move {
                                core.wake_accounts(true, unmetered).await;
                            }));
                        }
                        Verdict::Changed => {
                            crate::tasks::spawn(async move {
                                core.wake_accounts(false, unmetered).await
                            });
                        }
                    }
                },
            )
            .await;
    }

    /// Have every account check its connection and look for mail, or only
    /// those that couldn't reach their server unless `returned`. A few go at
    /// once and the rest in turns, as at the start: one more for each that is
    /// through with its check.
    pub(crate) async fn wake_accounts(&self, returned: bool, unmetered: bool) {
        if returned {
            self.pace.note_network_return();
            // The proxy may be another one here, and kept connections dead.
            crate::net::proxy::system_changed();
        }
        self.bus.emit(CoreEvent::NetworkBack);
        self.pictures_after_return();
        self.device_sync_network(returned);
        // It may be metered again since.
        let unmetered = unmetered && !self.metered.is_metered();
        if unmetered {
            self.prefetch.notify_one();
        }
        if self.calendars_to_wake(THIS_DEVICE, returned).await {
            self.cal_tasks.network_back(THIS_DEVICE).await;
        }
        let accounts = match self.accounts_to_wake().await {
            Ok(accounts) => accounts,
            Err(error) => {
                tracing::warn!(%error, "network: the accounts couldn't be read");
                return;
            }
        };
        if returned {
            // Agents hear that the accounts catch up before the first turn,
            // as the device may have slept. Only of those that then check.
            for account in &accounts {
                if !account.refused && !account.only_when_asked {
                    self.sync_baseline.returned(account.id);
                }
            }
        }
        let started = Instant::now();
        let turns = pacing::Turns::default();
        for account in accounts {
            let checks = returned || account.offline;
            let id = account.id;
            let sends = self.expedite_unreached_sends(id).await;
            let calendars = self.calendars_to_wake(id, returned).await;
            let contacts = self.contacts_to_wake(id, returned).await;
            let resumes = unmetered && !account.refused;
            if !(checks || sends || calendars || contacts || resumes) {
                continue;
            }
            turns.next(started).comes().await;
            self.pace.goes(&turns, id);
            if checks {
                self.pace.note_return(id);
            }
            if let Some(handle) = self.handles.read().await.get(&id) {
                if checks {
                    handle.send(SyncCmd::NetworkBack);
                } else if sends {
                    handle.wake_sender();
                }
                if resumes {
                    handle.send(SyncCmd::SyncNow { complete: None });
                }
            }
            if calendars {
                self.cal_tasks.network_back(id).await;
            }
            if contacts && let Some(handle) = self.card_handles.read().await.get(&id) {
                handle.network_back();
            }
        }
    }

    /// The accounts with a server, those that are offline first.
    async fn accounts_to_wake(&self) -> crate::error::Result<Vec<Asleep>> {
        self.db
            .read(|conn| {
                let mut accounts = Vec::new();
                for (id, state) in repo::accounts::sync_states(conn)? {
                    let config = repo::accounts::get_config(conn, id)?;
                    accounts.push(Asleep {
                        id,
                        offline: state == "offline",
                        refused: state == "needs_reauth",
                        only_when_asked: config.is_some_and(|config| {
                            config.settings.check_interval == CheckInterval::Manual
                        }),
                    });
                }
                accounts.sort_by_key(|account| !account.offline);
                Ok(accounts)
            })
            .await
    }

    /// Make the account's messages that reached no server due now. Whether
    /// there are any.
    pub(crate) async fn expedite_unreached_sends(&self, account_id: i64) -> bool {
        let actions = self.pace.account(account_id).unreached_sends();
        if actions.is_empty() {
            return false;
        }
        self.db
            .write(move |conn| repo::actions::expedite_waiting(conn, &actions, now_ms()))
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(account_id, %error, "network: waiting mail couldn't be hurried");
                false
            })
    }

    /// Whether the account's calendars are to sync: all when the network
    /// came back, else those that couldn't, but none whose servers all refused
    /// the sign-in. Those that asked to wait sit the check out. Changes that
    /// waited for the network are due now.
    async fn calendars_to_wake(&self, account_id: i64, returned: bool) -> bool {
        if !self.cal_tasks.is_running(account_id).await {
            return false;
        }
        let wake = self
            .calendar_db
            .read(move |conn| {
                Ok(repo::caldav::account_connections(conn, account_id)?
                    .iter()
                    .filter(|connection| connection.enabled)
                    .any(|connection| match connection.last_error.as_deref() {
                        Some(error) => may_try_again(error),
                        None => returned,
                    }))
            })
            .await
            .unwrap_or(false);
        if wake {
            let offline = CoreError::Offline.to_string();
            let hurried = self
                .calendar_db
                .write(move |conn| {
                    repo::actions::expedite_offline_calendar(conn, account_id, &offline, now_ms())
                })
                .await;
            if let Err(error) = hurried {
                tracing::warn!(account_id, %error, "network: waiting calendar changes couldn't be hurried");
            }
        }
        wake
    }

    /// As [`Self::calendars_to_wake`], for the contacts the account syncs
    /// apart from its mail.
    async fn contacts_to_wake(&self, account_id: i64, returned: bool) -> bool {
        self.db
            .read(move |conn| repo::carddav::get_config(conn, account_id))
            .await
            .ok()
            .flatten()
            .is_some_and(|config| {
                config.enabled
                    && match config.last_error.as_deref() {
                        Some(error) => may_try_again(error),
                        None => returned,
                    }
            })
    }
}

/// Whether a calendar or contacts server whose last sync ended with `error`
/// may be asked again once the network changed: not after it refused the
/// sign-in, which another network doesn't change. Whether one that asked to
/// wait is, its task knows.
fn may_try_again(error: &str) -> bool {
    error != CoreError::NeedsReauth.code()
}

#[cfg(test)]
#[path = "connectivity_tests.rs"]
mod tests;
