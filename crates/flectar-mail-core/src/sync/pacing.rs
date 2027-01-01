//! When sync asks a server again (#251): after a failure, after the server
//! asked to wait, between checks for new mail, and when many accounts start
//! at once. Also how many connections an IMAP account opens for work in the
//! background, and how much of its server's quota an account spent lately.
//! And when work in the background signs in again after a server refused an
//! account's sign-in: a refused password or token doesn't start working by
//! itself, and servers lock accounts or ban addresses that keep failing.
//!
//! A failure such as a dropped connection is tried again soon, sooner than
//! most clients do, since it is usually the network. A server that asked to
//! wait gets at least the wait it named, and without one a wait that starts
//! at a minute and grows to an hour: Gmail's suspensions last from an hour to
//! a day, and asking again during one can make it longer. Every wait varies a
//! little, so accounts that failed together don't come back together.

use crate::connectivity::Returned;
use crate::error::{CoreError, LimitKind};
use crate::models::{AccountSettings, CheckInterval, now_ms};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

/// The first wait after a failure that isn't the server asking to wait.
const FAILURE_FIRST: Duration = Duration::from_secs(1);
/// The longest wait after such failures.
pub(crate) const FAILURE_MOST: Duration = Duration::from_secs(5 * 60);
/// How soon after a failed try something that wants the server, such as a
/// queued change or a check someone asks for, may have the next one.
pub(crate) const SOONEST: Duration = Duration::from_secs(5);
/// The longest wait before mail that couldn't reach its server is sent again.
const SEND_MOST: Duration = Duration::from_secs(30);
/// A message whose last try is longer ago than this starts over with the
/// first wait, as after a night's sleep. Longer than a try and its wait take.
const SEND_FORGOTTEN_MS: i64 = 10 * 60 * 1000;
/// The first wait when a server asked to wait without saying how long.
const LIMIT_FIRST: Duration = Duration::from_secs(60);
/// The longest wait for a server that keeps asking to wait.
const LIMIT_MOST: Duration = Duration::from_secs(60 * 60);
/// The longest wait a server can name: Gmail's longest suspension.
pub(crate) const NAMED_MOST: Duration = Duration::from_secs(24 * 60 * 60);
/// How much a wait varies either way.
const SPREAD: f64 = 0.25;
/// What a named wait may grow by, at most.
const NAMED_EXTRA_MOST: Duration = Duration::from_secs(30);

/// Connections an IMAP account opens for work in the background: two
/// download message bodies and one downloads older headers. The account's
/// own connection and the one that opens messages come on top.
const BULK_CONNECTIONS: usize = 3;
/// Accounts that download their older headers at the same time.
const HISTORY_TURNS: usize = 3;
static HISTORY_SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();

/// How long a server counts what a request cost against the account's
/// quota: Gmail limits the units a user spends in a minute.
const QUOTA_WINDOW: Duration = Duration::from_secs(60);

/// After a server refused an account's sign-in, work in the background signs
/// in again this much later, then twice as late each time it's refused, up
/// to [`REFUSED_MOST`]. The same sign-in won't work if tried again unchanged
/// (RFC 9051 7.1), and fail2ban bans an address after 5 failures in 10
/// minutes by default.
pub(crate) const REFUSED_FIRST: Duration = Duration::from_secs(5 * 60);
pub(crate) const REFUSED_MOST: Duration = Duration::from_secs(5 * 60 * 60);

/// Accounts that start together connect at once up to this many; the rest
/// take turns, see [`Turns`].
const FREE_STARTS: usize = 3;
/// An account that starts within this of the one before starts with it.
const START_TOGETHER: Duration = Duration::from_secs(5);

/// How long to wait before asking a server again, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Wait {
    pub duration: Duration,
    /// The server named the wait. A check someone asks for doesn't cut it
    /// short: asking again early would only count against the account.
    pub named: bool,
    /// The server asked to wait, named or not.
    pub limited: bool,
}

/// One account's backoff. Failures and requests to wait each grow their own
/// wait, and a success resets both.
#[derive(Debug, Clone, Default)]
pub(crate) struct Backoff {
    failures: u32,
    limits: u32,
}

impl Backoff {
    /// The account reached its server: the next failure starts over.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The wait after `error`.
    pub fn after(&mut self, error: &CoreError) -> Wait {
        self.after_with(error, rand::random::<f64>())
    }

    /// As [`Backoff::after`], with `random` in `[0, 1)` choosing the spread.
    pub(crate) fn after_with(&mut self, error: &CoreError, random: f64) -> Wait {
        match error {
            CoreError::RateLimited {
                retry_after: Some(named),
                ..
            } => {
                // A server that keeps naming short waits, or none at all,
                // still waits longer each time.
                let least = doubled(FAILURE_FIRST, FAILURE_MOST, self.limits);
                self.limits = self.limits.saturating_add(1);
                Wait {
                    duration: named_wait((*named).max(least), random),
                    named: true,
                    limited: true,
                }
            }
            CoreError::RateLimited { kind, .. } => {
                // Another session that holds the mailbox, or a sign-in too
                // soon after the last one, is over in minutes.
                let most = match kind {
                    LimitKind::Busy | LimitKind::LoginDelay => FAILURE_MOST,
                    LimitKind::Requests | LimitKind::Connections => LIMIT_MOST,
                };
                let wait = doubled(LIMIT_FIRST, most, self.limits);
                self.limits = self.limits.saturating_add(1);
                Wait {
                    duration: spread(wait, random),
                    named: false,
                    limited: true,
                }
            }
            _ => {
                let wait = doubled(FAILURE_FIRST, FAILURE_MOST, self.failures);
                self.failures = self.failures.saturating_add(1);
                Wait {
                    duration: spread(wait, random),
                    named: false,
                    limited: false,
                }
            }
        }
    }
}

/// When a worker tries again after its server failed it. The waits grow as
/// [`Backoff`]'s do. What wants the server meanwhile brings the next try
/// forward, to [`SOONEST`] after the last at best, and such a try leaves the
/// waits as they were: they grow with the time the server is away, not with
/// how much there is to do. Only reaching the server starts them over.
#[derive(Debug, Default)]
pub(crate) struct Retry {
    backoff: Backoff,
    last: Option<FailedTry>,
}

#[derive(Debug, Clone, Copy)]
struct FailedTry {
    at: Instant,
    /// When the next try is due, if nothing asks for one sooner.
    due: Instant,
    /// The server asked to wait.
    limited: bool,
}

impl Retry {
    /// The worker reached its server: the next failure starts over.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A try failed with `error`. Returns when the next is due.
    pub fn failed(&mut self, error: &CoreError) -> Instant {
        self.failed_with(error, rand::random::<f64>())
    }

    /// As [`Retry::failed`], with `random` in `[0, 1)` choosing the spread.
    fn failed_with(&mut self, error: &CoreError, random: f64) -> Instant {
        let at = Instant::now();
        let limited = matches!(error, CoreError::RateLimited { .. });
        let due = match self.last {
            // This try came before its time, so the wait it cut short goes on.
            Some(last) if last.due > at && last.limited == limited => last.due.max(at + SOONEST),
            _ => at + self.backoff.after_with(error, random).duration,
        };
        self.last = Some(FailedTry { at, due, limited });
        due
    }

    /// The device slept for `missed`, which counts as waited.
    pub fn count_sleep(&mut self, missed: Duration) {
        if let Some(last) = &mut self.last {
            last.at = earlier(last.at, missed);
            last.due = earlier(last.due, missed);
        }
    }

    /// Something wants the server before the next try, `planned` for then.
    /// Returns when to try instead, which is now unless the last try failed
    /// a moment ago.
    pub fn sooner(&self, planned: Instant) -> Instant {
        let now = Instant::now();
        match self.last {
            Some(last) => planned.min(now.max(last.at + SOONEST)),
            None => now,
        }
    }
}

/// `at`, moved forward by `missed`, the time a device slept that its timers
/// don't count.
pub(crate) fn earlier(at: Instant, missed: Duration) -> Instant {
    at.checked_sub(missed).unwrap_or_else(Instant::now)
}

/// `first`, doubled `times` times, at most `most`.
pub(crate) fn doubled(first: Duration, most: Duration, times: u32) -> Duration {
    first
        .checked_mul(1u32.checked_shl(times.min(31)).unwrap_or(u32::MAX))
        .map_or(most, |wait| wait.min(most))
}

/// `wait`, longer or shorter by up to a quarter.
pub(crate) fn spread(wait: Duration, random: f64) -> Duration {
    wait.mul_f64(1.0 - SPREAD + 2.0 * SPREAD * random.clamp(0.0, 1.0))
}

/// The wait a server named, never shorter, and longer by up to a tenth (at
/// most 30 s), so accounts it stopped together don't return together.
fn named_wait(named: Duration, random: f64) -> Duration {
    let named = named.min(NAMED_MOST);
    let extra = named.mul_f64(0.1).min(NAMED_EXTRA_MOST);
    named + extra.mul_f64(random.clamp(0.0, 1.0))
}

/// The time to the next check, varied by up to 5% either way and by at
/// least 1 s and at most 30 s, as Thunderbird varies its check timers, so
/// accounts on one server don't check together.
pub(crate) fn varied(interval: Duration) -> Duration {
    varied_with(interval, rand::random::<f64>())
}

pub(crate) fn varied_with(interval: Duration, random: f64) -> Duration {
    let spread = interval
        .mul_f64(0.05)
        .clamp(Duration::from_secs(1), Duration::from_secs(30))
        .min(interval / 2);
    let random = random.clamp(0.0, 1.0);
    (interval - spread) + spread.mul_f64(2.0 * random)
}

/// How long the account `index` places down a start waits before its first
/// connection, so a start with many accounts doesn't open every connection
/// at once. The first few go at once, the rest 2 s apart, for at most half a
/// minute.
pub(crate) fn start_delay_with(index: usize, random: f64) -> Duration {
    const STEP: Duration = Duration::from_secs(2);
    const MOST: Duration = Duration::from_secs(30);
    let steps = index.saturating_sub(FREE_STARTS - 1);
    if steps == 0 {
        return Duration::ZERO;
    }
    let steps = u32::try_from(steps).unwrap_or(u32::MAX);
    STEP.saturating_mul(steps).min(MOST) + Duration::from_secs(1).mul_f64(random.clamp(0.0, 1.0))
}

/// How long an account waits between checks for new mail, or `None` when
/// it checks only when asked. `app` is the interval Settings chose for every
/// account.
pub(crate) fn check_interval(settings: &AccountSettings, app: Duration) -> Option<Duration> {
    match settings.check_interval {
        CheckInterval::App => Some(app),
        CheckInterval::Minutes(minutes) => {
            Some(Duration::from_secs(u64::from(minutes.clamp(1, 60)) * 60))
        }
        CheckInterval::Manual => None,
    }
}

/// Whether the server tells the account of new mail as it arrives (IMAP
/// IDLE, JMAP's event source, Exchange's streaming notifications). An
/// account that checks only when asked doesn't listen either.
pub(crate) fn push(settings: &AccountSettings) -> bool {
    settings.push && settings.check_interval != CheckInterval::Manual
}

/// A wait the server asked for, which every connection of the account keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pause {
    pub until: Instant,
    /// The same moment in milliseconds since the Unix epoch, for the app.
    pub until_ms: i64,
    /// The server named the wait, so a check someone asks for doesn't end it.
    pub named: bool,
    /// Who asked to wait, and what they said.
    pub reason: String,
    /// How long the device had slept when `until` was worked out.
    slept: Duration,
}

impl Pause {
    pub(crate) fn after(wait: Wait, reason: String) -> Self {
        let millis = i64::try_from(wait.duration.as_millis()).unwrap_or(i64::MAX);
        Self {
            until: Instant::now() + wait.duration,
            until_ms: now_ms().saturating_add(millis),
            named: wait.named,
            reason,
            slept: crate::net::slept(),
        }
    }

    /// The time the device slept since counts as waited, which the timers
    /// miss.
    fn count_sleep(&mut self) {
        let slept = crate::net::slept();
        let missed = slept.saturating_sub(self.slept);
        if !missed.is_zero() {
            self.until = earlier(self.until, missed);
            self.slept = slept;
        }
    }
}

/// What sync keeps about each account's server while the app runs: when it
/// asked to be left alone until, and how many connections it takes.
#[derive(Default)]
pub struct Pace {
    accounts: Mutex<HashMap<i64, Arc<AccountPace>>>,
    /// When the last account started, and the turns of those that started
    /// with it.
    starts: Mutex<Option<(Instant, Turns)>>,
    /// How many accounts download message bodies ahead right now.
    body_downloads: Arc<AtomicUsize>,
    /// Counts the times each account was woken because the network came
    /// back, for its workers that hold a connection. Kept when the account is
    /// forgotten, as those that run go on listening.
    returns: Mutex<HashMap<i64, watch::Sender<u64>>>,
    /// Counts the times someone asked for a check of each account, for its
    /// push connection.
    asks: Mutex<HashMap<i64, watch::Sender<u64>>>,
    /// Counts the times the network came back, for what connects only when
    /// asked or has no account.
    network_returns: watch::Sender<u64>,
}

/// An account downloads message bodies ahead while this is held.
pub(crate) struct BodyDownload(Arc<AtomicUsize>);

impl Drop for BodyDownload {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl std::fmt::Debug for Pace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pace").finish_non_exhaustive()
    }
}

impl Pace {
    pub(crate) fn account(&self, account_id: i64) -> Arc<AccountPace> {
        lock(&self.accounts)
            .entry(account_id)
            .or_insert_with(|| Arc::new(AccountPace::new()))
            .clone()
    }

    /// An account starts to download message bodies ahead.
    pub(crate) fn start_body_download(&self) -> BodyDownload {
        self.body_downloads.fetch_add(1, Ordering::Relaxed);
        BodyDownload(Arc::clone(&self.body_downloads))
    }

    /// Whether a check of an account runs, also one that doesn't show yet.
    pub(crate) fn checks_run(&self) -> bool {
        let accounts = lock(&self.accounts);
        accounts
            .values()
            .any(|account| lock(&account.state).check.is_some())
    }

    /// Whether an account downloads message bodies ahead right now.
    pub(crate) fn bodies_download(&self) -> bool {
        self.body_downloads.load(Ordering::Relaxed) > 0
    }

    /// The account was removed, or now uses another server.
    pub(crate) fn forget(&self, account_id: i64) {
        self.checked(account_id);
        lock(&self.accounts).remove(&account_id);
    }

    /// A check of the account is over, however it ended, so the next account
    /// that waits for its turn can have it.
    pub(crate) fn checked(&self, account_id: i64) {
        let account = self.account(account_id);
        account.check_ends();
        let slots = std::mem::take(&mut lock(&account.state).slots);
        for (turns, index) in slots {
            turns.0.send_modify(|through| through[index] = true);
        }
    }

    /// The account goes now. It counts as through once its next check is over.
    pub(crate) fn goes(&self, turns: &Turns, account_id: i64) {
        let index = turns.add();
        let account = self.account(account_id);
        lock(&account.state).slots.push((turns.clone(), index));
    }

    /// Tells each time from now on that the network came back for the
    /// account.
    pub(crate) fn returned(&self, account_id: i64) -> Returned {
        Returned(
            lock(&self.returns)
                .entry(account_id)
                .or_default()
                .subscribe(),
        )
    }

    /// Tells each time from now on that someone asked for a check of the
    /// account.
    pub(crate) fn asked(&self, account_id: i64) -> Returned {
        Returned(lock(&self.asks).entry(account_id).or_default().subscribe())
    }

    /// Someone asked for a check of the account, or a phone checks for mail
    /// in the background, where no push connection opens before the app is in
    /// front.
    pub(crate) fn note_asked(&self, account_id: i64) {
        lock(&self.asks)
            .entry(account_id)
            .or_default()
            .send_modify(|count| *count += 1);
    }

    /// Tells each time from now on that the network came back, before any
    /// account has its turn.
    pub(crate) fn network_returned(&self) -> Returned {
        Returned(self.network_returns.subscribe())
    }

    /// The network came back.
    pub(crate) fn note_network_return(&self) {
        self.network_returns.send_modify(|count| *count += 1);
    }

    /// The network came back, and it is the account's turn to check its
    /// connections.
    pub(crate) fn note_return(&self, account_id: i64) {
        lock(&self.returns)
            .entry(account_id)
            .or_default()
            .send_modify(|count| *count += 1);
    }

    /// The account's worker starts: it waits its turn before it first
    /// connects when many accounts start together.
    pub(crate) fn starting(&self, account_id: i64) {
        let now = Instant::now();
        let mut starts = lock(&self.starts);
        let turns = match starts.take() {
            Some((last, turns)) if now.duration_since(last) < START_TOGETHER => turns,
            _ => Turns::default(),
        };
        let turn = turns.next(now);
        self.goes(&turns, account_id);
        *starts = Some((now, turns));
        lock(&self.account(account_id).state).start = (turn.at > now).then_some(turn);
    }
}

/// Accounts that connect one after the other: the first few at once, and each
/// other one as soon as one of those ahead of it is through with its check. An
/// account whose server is slow, or never answers, holds the next one up no
/// longer than [`start_delay_with`] says. Has for each account whether it is
/// through.
#[derive(Clone, Default)]
pub(crate) struct Turns(Arc<watch::Sender<Vec<bool>>>);

impl Turns {
    /// The turn of the next account, for accounts that began at `began`.
    pub(crate) fn next(&self, began: Instant) -> Turn {
        let index = self.0.borrow().len();
        Turn {
            at: began + start_delay_with(index, rand::random::<f64>()),
            index,
            through: self.0.subscribe(),
        }
    }

    fn add(&self) -> usize {
        let mut index = 0;
        self.0.send_modify(|through| {
            index = through.len();
            through.push(false);
        });
        index
    }
}

/// When an account has its turn among [`Turns`].
pub(crate) struct Turn {
    /// The latest it comes.
    at: Instant,
    /// How many are ahead of it.
    index: usize,
    through: watch::Receiver<Vec<bool>>,
}

impl Turn {
    /// Returns once the turn came. Can be dropped and called again.
    pub(crate) async fn comes(&mut self) {
        let index = self.index;
        let came = self.through.wait_for(|through| {
            let ahead = through.iter().take(index).filter(|through| !**through);
            ahead.count() < FREE_STARTS
        });
        let _ = tokio::time::timeout_at(self.at, came).await;
    }
}

/// One account's share of [`Pace`].
pub(crate) struct AccountPace {
    state: Mutex<PaceState>,
    bulk: Arc<Semaphore>,
    /// How many wait for one of them.
    bulk_waits: AtomicUsize,
    /// Tells when [`Self::bulk_wanted`] may have become true.
    bulk_asked: Notify,
}

struct PaceState {
    /// How waits grow while the server keeps asking to wait.
    limits: Backoff,
    pause: Option<Pause>,
    /// Messages whose last try reached no server, by action: how many tries
    /// in a row, and when the last one was by the wall clock, which goes on
    /// while the device sleeps.
    unsent: HashMap<i64, (u32, i64)>,
    /// Messages someone wanted back while a try was under way.
    wanted_back: HashSet<i64>,
    /// Connections allowed for background work, and permits to retire when
    /// they come back.
    bulk_allowed: usize,
    bulk_owed: usize,
    /// The account's first connection waits for it.
    start: Option<Turn>,
    /// Where the account counts as through once its check is over.
    slots: Vec<(Turns, usize)>,
    /// The check of the account that runs.
    check: Option<Check>,
    /// What the account's requests cost in the last [`QUOTA_WINDOW`] and
    /// when each went out, oldest first.
    spent: VecDeque<(Instant, u32)>,
    /// Sign-ins the server refused since the last that worked, and when work
    /// in the background may sign in again.
    refusals: u32,
    sign_in_again: Option<Instant>,
}

struct Check {
    began: Instant,
    /// The account shows as syncing.
    shows: bool,
}

impl AccountPace {
    fn new() -> Self {
        Self {
            state: Mutex::new(PaceState {
                limits: Backoff::default(),
                pause: None,
                unsent: HashMap::new(),
                wanted_back: HashSet::new(),
                bulk_allowed: BULK_CONNECTIONS,
                bulk_owed: 0,
                start: None,
                slots: Vec::new(),
                check: None,
                spent: VecDeque::new(),
                refusals: 0,
                sign_in_again: None,
            }),
            bulk: Arc::new(Semaphore::new(BULK_CONNECTIONS)),
            bulk_waits: AtomicUsize::new(0),
            bulk_asked: Notify::new(),
        }
    }

    /// A check of the account begins, or goes on with another pass. Returns
    /// when it began.
    pub(crate) fn check_begins(&self) -> Instant {
        let mut state = lock(&self.state);
        let check = state.check.get_or_insert_with(|| Check {
            began: Instant::now(),
            shows: false,
        });
        check.began
    }

    pub(crate) fn check_ends(&self) {
        lock(&self.state).check = None;
    }

    /// When the check that runs began, unless it shows already.
    pub(crate) fn hidden_check(&self) -> Option<Instant> {
        let state = lock(&self.state);
        let hidden = state.check.as_ref().filter(|check| !check.shows);
        hidden.map(|check| check.began)
    }

    /// The check that began at `began` shows from now on. Returns whether it
    /// still runs and didn't show before.
    pub(crate) fn show_check(&self, began: Instant) -> bool {
        let mut state = lock(&self.state);
        let hidden = |check: &&mut Check| check.began == began && !check.shows;
        match state.check.as_mut().filter(hidden) {
            Some(check) => {
                check.shows = true;
                true
            }
            None => false,
        }
    }

    /// The server asked to wait, with `error`: every connection of the
    /// account waits as long. Too many connections also leaves the account
    /// one fewer for work in the background, until the app starts again, as
    /// Evolution does.
    pub(crate) fn limited(&self, error: &CoreError) -> Pause {
        self.limited_with(error, rand::random::<f64>())
    }

    pub(crate) fn limited_with(&self, error: &CoreError, random: f64) -> Pause {
        let mut state = lock(&self.state);
        if let Some(pause) = &mut state.pause {
            pause.count_sleep();
        }
        let mut pause = Pause::after(state.limits.after_with(error, random), error.to_string());
        if let Some(current) = state
            .pause
            .as_ref()
            .filter(|pause| pause.until > Instant::now())
            && current.until > pause.until
        {
            pause = Pause {
                named: current.named || pause.named,
                ..current.clone()
            };
        }
        state.pause = Some(pause.clone());
        if matches!(
            error,
            CoreError::RateLimited {
                kind: LimitKind::Connections,
                ..
            }
        ) {
            self.fewer_connections(&mut state);
        }
        pause
    }

    /// Sync reached the server: waits start over.
    pub(crate) fn reached(&self) {
        let mut state = lock(&self.state);
        state.limits.reset();
        state.pause = None;
    }

    /// The server answered a request of the account: when it next asks to
    /// wait, the wait starts over from the first. A wait it asked for
    /// meanwhile, of the account's other tasks, goes on.
    pub(crate) fn answered(&self) {
        lock(&self.state).limits.reset();
    }

    /// The wait the server asked for, while it lasts.
    pub(crate) fn paused(&self) -> Option<Pause> {
        let mut state = lock(&self.state);
        if let Some(pause) = &mut state.pause {
            pause.count_sleep();
            if pause.until <= Instant::now() {
                state.pause = None;
            }
        }
        state.pause.clone()
    }

    /// The message of `action` couldn't reach the server it goes out through:
    /// how long it waits before it's sent again. Short at first, as the
    /// network is often back a moment after a device wakes, then longer each
    /// time.
    pub(crate) fn send_unreached(&self, action: i64) -> Duration {
        self.send_unreached_with(action, now_ms(), rand::random::<f64>())
    }

    pub(crate) fn send_unreached_with(&self, action: i64, now: i64, random: f64) -> Duration {
        let mut state = lock(&self.state);
        state
            .unsent
            .retain(|_, (_, last)| (0..SEND_FORGOTTEN_MS).contains(&(now - *last)));
        let (tries, last) = state.unsent.entry(action).or_insert((0, now));
        let wait = doubled(FAILURE_FIRST, SEND_MOST, *tries);
        *tries = tries.saturating_add(1);
        *last = now;
        // The longest wait doesn't vary, so it's never a shorter one.
        if wait == SEND_MOST {
            wait
        } else {
            spread(wait, random)
        }
    }

    /// The message of `action` reached the server it goes out through,
    /// whatever came of it, or was taken back: its waits start over.
    pub(crate) fn forget_send(&self, action: i64) {
        let mut state = lock(&self.state);
        state.unsent.remove(&action);
        state.wanted_back.remove(&action);
    }

    /// Someone wants the message of `action` back while a try is under way,
    /// which nothing can stop: it gets no other try.
    pub(crate) fn want_send_back(&self, action: i64) {
        lock(&self.state).wanted_back.insert(action);
    }

    /// Whether the last try of `action` reached no server and it may be tried
    /// again.
    pub(crate) fn is_send_unreached(&self, action: i64) -> bool {
        let state = lock(&self.state);
        state.unsent.contains_key(&action) && !state.wanted_back.contains(&action)
    }

    /// The messages whose last try reached no server and that may be tried
    /// again.
    pub(crate) fn unreached_sends(&self) -> Vec<i64> {
        let state = lock(&self.state);
        state
            .unsent
            .keys()
            .filter(|action| !state.wanted_back.contains(action))
            .copied()
            .collect()
    }

    /// Someone asked for a check: a wait sync chose ends, one the server
    /// named goes on. Returns the wait that goes on.
    pub(crate) fn asked(&self) -> Option<Pause> {
        let pause = self.paused()?;
        if pause.named {
            return Some(pause);
        }
        lock(&self.state).pause = None;
        None
    }

    /// The turn that the account's first connection still waits for. Asking
    /// for a check ends the wait.
    pub(crate) fn take_start(&self) -> Option<Turn> {
        let start = lock(&self.state).start.take();
        start.filter(|start| start.at > Instant::now())
    }

    /// A request of the account went out that costs `units` of its
    /// server's quota.
    pub(crate) fn spend(&self, units: u32) {
        let now = Instant::now();
        let mut state = lock(&self.state);
        forget_spent(&mut state.spent, now);
        state.spent.push_back((now, units));
    }

    /// When `units` more keep what the account spent in the last minute
    /// within `ceiling`: now, or once enough of it is a minute old. Work in
    /// the background waits for it, so it only spends what the rest leaves.
    pub(crate) fn room_at(&self, units: u32, ceiling: u32) -> Instant {
        let now = Instant::now();
        let mut state = lock(&self.state);
        forget_spent(&mut state.spent, now);
        let (units, ceiling) = (u64::from(units), u64::from(ceiling));
        let mut spent: u64 = state.spent.iter().map(|(_, cost)| u64::from(*cost)).sum();
        if spent + units <= ceiling {
            return now;
        }
        for (at, cost) in &state.spent {
            spent -= u64::from(*cost);
            if spent + units <= ceiling {
                return *at + QUOTA_WINDOW;
            }
        }
        // More than the ceiling on its own: once nothing else counts.
        state.spent.back().map_or(now, |(at, _)| *at + QUOTA_WINDOW)
    }

    /// The server refused the account's sign-in, as with a password changed
    /// elsewhere or access taken back: work in the background waits before it
    /// signs in again, longer each time.
    pub(crate) fn sign_in_refused(&self) {
        let mut state = lock(&self.state);
        let wait = doubled(REFUSED_FIRST, REFUSED_MOST, state.refusals);
        state.refusals = state.refusals.saturating_add(1);
        state.sign_in_again = Some(Instant::now() + wait);
    }

    /// The account signed in, or got new credentials: work in the background
    /// may sign in whenever it needs.
    pub(crate) fn signed_in(&self) {
        let mut state = lock(&self.state);
        state.refusals = 0;
        state.sign_in_again = None;
    }

    /// Whether work in the background waits before it signs in again, after
    /// the server refused the account's sign-in.
    pub(crate) fn waits_to_sign_in(&self) -> bool {
        lock(&self.state)
            .sign_in_again
            .is_some_and(|again| again > Instant::now())
    }

    /// Whether work in the background may sign in now. After a refusal only
    /// one may try once the wait is over: it takes the turn, and the rest wait
    /// for how that goes, so the account's connections don't all fail at once.
    pub(crate) fn may_sign_in(&self) -> bool {
        let mut state = lock(&self.state);
        match state.sign_in_again {
            None => true,
            Some(again) if again > Instant::now() => false,
            Some(_) => {
                // Until this try says how it went.
                let wait = doubled(
                    REFUSED_FIRST,
                    REFUSED_MOST,
                    state.refusals.saturating_sub(1),
                );
                state.sign_in_again = Some(Instant::now() + wait);
                true
            }
        }
    }

    fn fewer_connections(&self, state: &mut PaceState) {
        if state.bulk_allowed <= 1 {
            return;
        }
        state.bulk_allowed -= 1;
        if self.bulk.forget_permits(1) == 0 {
            state.bulk_owed += 1;
            self.bulk_asked.notify_one();
        }
        tracing::info!(
            allowed = state.bulk_allowed,
            "the server refused a connection for having too many; opening fewer"
        );
    }

    /// Connections the account may open for background work right now.
    pub(crate) fn bulk_allowed(&self) -> usize {
        lock(&self.state).bulk_allowed
    }

    /// A connection for work in the background, such as downloading message
    /// bodies. Waits while the account has as many open as it may.
    pub(crate) async fn bulk(self: &Arc<Self>) -> BulkPermit {
        let permit = match self.bulk.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let _waits = BulkWait::new(&self.bulk_waits);
                self.bulk_asked.notify_one();
                self.bulk
                    .clone()
                    .acquire_owned()
                    .await
                    .expect("connection budgets are never closed")
            }
        };
        BulkPermit {
            permit: Some(permit),
            _history: None,
            pace: Arc::clone(self),
        }
    }

    /// Whether a background connection that is between two pieces of work has
    /// to close: another one waits for its place, or the account has more open
    /// than it may.
    pub(crate) fn bulk_wanted(&self) -> bool {
        self.bulk_waits.load(Ordering::Relaxed) > 0 || lock(&self.state).bulk_owed > 0
    }

    /// Waits until [`Self::bulk_wanted`]. Only the download of message bodies
    /// may wait here, as one that waits takes the word from another.
    pub(crate) async fn until_bulk_wanted(&self) {
        while !self.bulk_wanted() {
            self.bulk_asked.notified().await;
        }
    }

    /// A connection for downloading older headers: one of the turns all
    /// accounts share, so a start with many accounts doesn't download every
    /// account's history at once, and one of the account's own background
    /// connections.
    pub(crate) async fn history(self: &Arc<Self>) -> BulkPermit {
        let slot = HISTORY_SLOTS
            .get_or_init(|| Arc::new(Semaphore::new(HISTORY_TURNS)))
            .clone()
            .acquire_owned()
            .await
            .expect("history turns are never closed");
        let mut permit = self.bulk().await;
        permit._history = Some(slot);
        permit
    }
}

/// Counts one that waits for a background connection's place, until it has it
/// or gives up.
struct BulkWait<'a>(&'a AtomicUsize);

impl<'a> BulkWait<'a> {
    fn new(waits: &'a AtomicUsize) -> Self {
        waits.fetch_add(1, Ordering::Relaxed);
        Self(waits)
    }
}

impl Drop for BulkWait<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A background connection's place in its account's budget, held while the
/// connection is open.
pub(crate) struct BulkPermit {
    permit: Option<OwnedSemaphorePermit>,
    _history: Option<OwnedSemaphorePermit>,
    pace: Arc<AccountPace>,
}

impl Drop for BulkPermit {
    fn drop(&mut self) {
        let mut state = lock(&self.pace.state);
        if state.bulk_owed > 0
            && let Some(permit) = self.permit.take()
        {
            state.bulk_owed -= 1;
            permit.forget();
        }
    }
}

/// Drops what was spent a [`QUOTA_WINDOW`] or more before `now`.
fn forget_spent(spent: &mut VecDeque<(Instant, u32)>, now: Instant) {
    while spent
        .front()
        .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= QUOTA_WINDOW)
    {
        spent.pop_front();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limited(retry_after: Option<Duration>) -> CoreError {
        CoreError::RateLimited {
            service: "imap.example.com".into(),
            kind: LimitKind::Requests,
            retry_after,
            detail: "NO [LIMIT] Rate limit hit.".into(),
        }
    }

    fn too_many_connections() -> CoreError {
        CoreError::RateLimited {
            service: "imap.example.com".into(),
            kind: LimitKind::Connections,
            retry_after: None,
            detail: "NO [UNAVAILABLE] Maximum number of connections from user+IP exceeded".into(),
        }
    }

    #[test]
    fn failures_double_from_a_second_to_five_minutes() {
        let mut backoff = Backoff::default();
        let failure = CoreError::Network("connection reset".into());
        let waits: Vec<u64> = (0..12)
            .map(|_| backoff.after_with(&failure, 0.5).duration.as_secs())
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
        backoff.reset();
        assert_eq!(backoff.after_with(&failure, 0.5).duration, FAILURE_FIRST);
    }

    #[tokio::test(start_paused = true)]
    async fn a_try_brought_forward_leaves_the_waits_as_they_were() {
        let failure = CoreError::Network("connection refused".into());
        let mut retry = Retry::default();
        let start = Instant::now();
        // Nothing failed yet, so whatever wants the server gets it at once.
        assert_eq!(retry.sooner(start + Duration::from_secs(900)), start);
        // Seven tries that each came when they were due.
        for seconds in [1, 2, 4, 8, 16, 32, 64] {
            let due = retry.failed_with(&failure, 0.5);
            assert_eq!(due, Instant::now() + Duration::from_secs(seconds));
            tokio::time::advance(Duration::from_secs(seconds)).await;
        }
        let due = retry.failed_with(&failure, 0.5);
        let failed = Instant::now();
        assert_eq!(due, failed + Duration::from_secs(128));

        // A command has a try five seconds after the last at best, and what
        // comes later gets no other.
        assert_eq!(retry.sooner(due), failed + SOONEST);
        tokio::time::advance(Duration::from_secs(3)).await;
        assert_eq!(retry.sooner(due), failed + SOONEST);
        // Ten commands in a minute, each of whose tries fails: the wait that
        // was planned goes on.
        for _ in 0..10 {
            tokio::time::advance(Duration::from_secs(6)).await;
            assert_eq!(retry.sooner(due), Instant::now());
            assert_eq!(retry.failed_with(&failure, 0.5), due);
        }
        // Just before it ends, the next try leaves the server a moment too.
        tokio::time::advance(due - Instant::now() - Duration::from_secs(1)).await;
        let next = retry.failed_with(&failure, 0.5);
        assert_eq!(next, Instant::now() + SOONEST);
        // Once it is over, the next is as long as if nothing had asked.
        tokio::time::advance(SOONEST).await;
        let next = retry.failed_with(&failure, 0.5);
        assert_eq!(next, Instant::now() + Duration::from_secs(256));

        retry.reset();
        assert_eq!(retry.sooner(next), Instant::now());
        let next = retry.failed_with(&failure, 0.5);
        assert_eq!(next, Instant::now() + FAILURE_FIRST);
        // A command never puts a try off.
        assert_eq!(retry.sooner(next), next);
    }

    #[test]
    fn waits_vary_by_a_quarter_either_way() {
        let failure = CoreError::Network("connection reset".into());
        let mut low = Backoff::default();
        let mut high = Backoff::default();
        for _ in 0..4 {
            low.after_with(&failure, 0.0);
            high.after_with(&failure, 0.999_999);
        }
        assert_eq!(
            low.after_with(&failure, 0.0).duration,
            Duration::from_secs(12)
        );
        assert!(high.after_with(&failure, 0.999_999).duration > Duration::from_millis(19_999));
    }

    #[test]
    fn sends_that_reach_no_server_wait_from_a_second_to_half_a_minute() {
        let pace = Pace::default();
        let account = pace.account(1);
        let wait = |action, now, random| account.send_unreached_with(action, now, random);
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            assert_eq!(wait(1, 0, 0.5), Duration::from_secs(seconds));
        }
        // The longest wait is never cut short.
        assert_eq!([wait(1, 0, 0.0), wait(1, 0, 1.0)], [SEND_MOST; 2]);

        // Another message has waits of its own.
        assert!(!account.is_send_unreached(2));
        assert_eq!(wait(2, 0, 0.5), FAILURE_FIRST);
        account.forget_send(2);
        assert!(account.is_send_unreached(1) && !account.is_send_unreached(2));
        assert_eq!(wait(2, 0, 0.5), FAILURE_FIRST);

        // The waits start over a while after the last try, and when the clock
        // was set back.
        assert_eq!(wait(1, SEND_FORGOTTEN_MS - 1, 0.5), SEND_MOST);
        assert_eq!(wait(1, 2 * SEND_FORGOTTEN_MS, 0.5), FAILURE_FIRST);
        assert_eq!(wait(1, 0, 0.5), FAILURE_FIRST);
    }

    #[test]
    fn unnamed_limits_start_at_a_minute_and_grow_to_an_hour() {
        let mut backoff = Backoff::default();
        let waits: Vec<u64> = (0..9)
            .map(|_| backoff.after_with(&limited(None), 0.5).duration.as_secs())
            .collect();
        assert_eq!(waits, [60, 120, 240, 480, 960, 1920, 3600, 3600, 3600]);
        let wait = backoff.after_with(&limited(None), 0.5);
        assert!(wait.limited && !wait.named);
    }

    #[test]
    fn a_mailbox_in_use_is_tried_again_at_least_every_five_minutes() {
        for kind in [LimitKind::Busy, LimitKind::LoginDelay] {
            let busy = CoreError::RateLimited {
                service: "pop.example.com".into(),
                kind,
                retry_after: None,
                detail: "-ERR [IN-USE] Mailbox locked".into(),
            };
            let mut backoff = Backoff::default();
            let waits: Vec<u64> = (0..5)
                .map(|_| backoff.after_with(&busy, 0.5).duration.as_secs())
                .collect();
            assert_eq!(waits, [60, 120, 240, 300, 300], "{kind:?}");
        }
    }

    #[test]
    fn a_named_wait_is_never_cut_short() {
        let mut backoff = Backoff::default();
        let wait = backoff.after_with(&limited(Some(Duration::from_secs(165))), 0.0);
        assert_eq!(wait.duration, Duration::from_secs(165));
        assert!(wait.named && wait.limited);
        // Longer by up to a tenth, and at most 30 s.
        assert_eq!(
            backoff
                .after_with(&limited(Some(Duration::from_secs(100))), 0.999_999)
                .duration
                .as_secs(),
            109
        );
        assert!(
            backoff
                .after_with(&limited(Some(Duration::from_secs(3600))), 0.999_999)
                .duration
                <= Duration::from_secs(3630)
        );
        // A day at most.
        assert_eq!(
            backoff
                .after_with(&limited(Some(Duration::from_secs(10 * 86_400))), 0.0)
                .duration,
            NAMED_MOST
        );
    }

    #[test]
    fn short_named_waits_still_grow() {
        // A server that answers every request with "Retry-After: 0".
        let mut backoff = Backoff::default();
        let waits: Vec<u64> = (0..10)
            .map(|_| {
                backoff
                    .after_with(&limited(Some(Duration::ZERO)), 0.0)
                    .duration
                    .as_secs()
            })
            .collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300]);
    }

    #[test]
    fn limits_and_failures_grow_apart() {
        let mut backoff = Backoff::default();
        backoff.after_with(&limited(None), 0.5);
        backoff.after_with(&limited(None), 0.5);
        let failure = CoreError::Network("connection reset".into());
        assert_eq!(backoff.after_with(&failure, 0.5).duration, FAILURE_FIRST);
        assert_eq!(
            backoff.after_with(&limited(None), 0.5).duration,
            Duration::from_secs(240)
        );
    }

    #[test]
    fn check_timers_vary_by_five_percent_within_a_second_and_half_a_minute() {
        let five = Duration::from_secs(300);
        assert_eq!(varied_with(five, 0.0), Duration::from_secs(285));
        assert_eq!(varied_with(five, 0.5), five);
        assert!(varied_with(five, 0.999_999) < Duration::from_secs(315));
        // At least a second either way, and at most 30 s.
        assert_eq!(
            varied_with(Duration::from_secs(10), 0.0),
            Duration::from_secs(9)
        );
        assert_eq!(
            varied_with(Duration::from_secs(3600), 0.0),
            Duration::from_secs(3570)
        );
    }

    #[test]
    fn many_accounts_start_two_seconds_apart_for_at_most_half_a_minute() {
        assert_eq!(start_delay_with(0, 0.9), Duration::ZERO);
        assert_eq!(start_delay_with(2, 0.9), Duration::ZERO);
        assert_eq!(start_delay_with(3, 0.0), Duration::from_secs(2));
        assert_eq!(start_delay_with(5, 0.5), Duration::from_millis(6_500));
        assert_eq!(start_delay_with(40, 0.0), Duration::from_secs(30));
    }

    #[test]
    fn accounts_check_at_their_own_interval_or_the_apps() {
        let app = Duration::from_secs(5 * 60);
        let mut settings = crate::db::testutil::account_settings();
        assert_eq!(check_interval(&settings, app), Some(app));
        assert!(push(&settings));
        settings.check_interval = CheckInterval::Minutes(30);
        assert_eq!(
            check_interval(&settings, app),
            Some(Duration::from_secs(1800))
        );
        settings.check_interval = CheckInterval::Minutes(0);
        assert_eq!(
            check_interval(&settings, app),
            Some(Duration::from_secs(60))
        );
        // Only when asked: no timer, and no push either.
        settings.check_interval = CheckInterval::Manual;
        assert_eq!(check_interval(&settings, app), None);
        assert!(!push(&settings));
        settings.check_interval = CheckInterval::App;
        settings.push = false;
        assert!(!push(&settings));
    }

    #[tokio::test(start_paused = true)]
    async fn every_connection_of_an_account_keeps_the_servers_wait() {
        let pace = Pace::default();
        let account = pace.account(7);
        assert_eq!(account.paused(), None);
        let pause = account.limited_with(&limited(Some(Duration::from_secs(120))), 0.0);
        assert!(pause.named);
        assert_eq!(
            pause.reason,
            "imap.example.com asked to wait: NO [LIMIT] Rate limit hit."
        );
        // Another connection of the same account sees it.
        assert_eq!(pace.account(7).paused(), Some(pause.clone()));
        assert_eq!(pace.account(8).paused(), None);
        // A check someone asks for doesn't end a wait the server named.
        assert_eq!(account.asked(), Some(pause.clone()));
        // A shorter wait asked for later doesn't end it early either.
        let later = account.limited_with(&limited(None), 0.0);
        assert_eq!(later.until, pause.until);
        assert!(later.named);
        tokio::time::advance(Duration::from_secs(121)).await;
        assert_eq!(account.paused(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_check_someone_asks_for_ends_a_wait_sync_chose() {
        let account = Pace::default().account(1);
        let pause = account.limited_with(&limited(None), 0.5);
        assert!(!pause.named);
        assert_eq!(pause.until, Instant::now() + Duration::from_secs(60));
        assert_eq!(account.asked(), None);
        assert_eq!(account.paused(), None);
        // The wait still grows the next time: only reaching the server
        // starts it over.
        let pause = account.limited_with(&limited(None), 0.5);
        assert_eq!(pause.until, Instant::now() + Duration::from_secs(120));
        account.reached();
        assert_eq!(account.paused(), None);
        let pause = account.limited_with(&limited(None), 0.5);
        assert_eq!(pause.until, Instant::now() + Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn too_many_connections_leaves_one_fewer_down_to_one() {
        let account = Pace::default().account(1);
        assert_eq!(account.bulk_allowed(), BULK_CONNECTIONS);
        // All three in use: the one to retire goes when it comes back.
        let permits = vec![
            account.bulk().await,
            account.bulk().await,
            account.bulk().await,
        ];
        account.limited_with(&too_many_connections(), 0.0);
        assert_eq!(account.bulk_allowed(), 2);
        assert!(account.bulk_wanted(), "one more is open than may be");
        drop(permits);
        assert!(!account.bulk_wanted());
        let _first = account.bulk().await;
        let _second = account.bulk().await;
        assert!(
            tokio::time::timeout(Duration::from_secs(1), account.bulk())
                .await
                .is_err()
        );
        assert!(!account.bulk_wanted(), "the one that waited gave up");
        let mut waiting = Box::pin(account.bulk());
        {
            let mut wanted = Box::pin(account.until_bulk_wanted());
            assert!(futures::poll!(&mut wanted).is_pending());
            assert!(futures::poll!(&mut waiting).is_pending());
            assert!(futures::poll!(&mut wanted).is_ready());
        }
        assert!(account.bulk_wanted());
        drop(waiting);
        drop((_first, _second));
        account.limited_with(&too_many_connections(), 0.0);
        account.limited_with(&too_many_connections(), 0.0);
        assert_eq!(account.bulk_allowed(), 1);
        let _only = account.bulk().await;
        assert!(
            tokio::time::timeout(Duration::from_secs(1), account.bulk())
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_accounts_of_a_start_go_at_once_and_the_rest_take_turns() {
        let pace = Pace::default();
        for id in 0..5 {
            pace.starting(id);
        }
        for id in 0..3 {
            assert!(pace.account(id).take_start().is_none(), "account {id}");
        }
        let fourth = pace.account(3).take_start().expect("the fourth waits");
        let fifth = pace.account(4).take_start().expect("the fifth waits");
        assert!(fourth.at >= Instant::now() + Duration::from_secs(2));
        assert!(fifth.at >= Instant::now() + Duration::from_secs(4));
        // Taken once.
        assert!(pace.account(3).take_start().is_none());
        // An account added later starts at once.
        tokio::time::advance(START_TOGETHER).await;
        pace.starting(9);
        assert!(pace.account(9).take_start().is_none());
    }

    /// Ten accounts whose checks take `check` each, but for the `silent` ones,
    /// which never end. Returns when each began, and sees that no more than
    /// three check at once unless their time came.
    async fn starts_of_ten(check: Duration, silent: &'static [i64]) -> Vec<Duration> {
        let pace = Arc::new(Pace::default());
        let began = Instant::now();
        (0..10).for_each(|id| pace.starting(id));
        let checking = Arc::new(AtomicUsize::new(0));
        let accounts = (0..10).map(|id| {
            let (pace, checking) = (pace.clone(), checking.clone());
            tokio::spawn(async move {
                if let Some(mut turn) = pace.account(id).take_start() {
                    turn.comes().await;
                    let others = checking.load(Ordering::Relaxed);
                    assert!(others < FREE_STARTS || Instant::now() >= turn.at, "{id}");
                }
                let went = began.elapsed();
                checking.fetch_add(1, Ordering::Relaxed);
                if !silent.contains(&id) {
                    tokio::time::sleep(check).await;
                    checking.fetch_sub(1, Ordering::Relaxed);
                    pace.checked(id);
                    // A later check of it is nobody's turn.
                    pace.checked(id);
                }
                went
            })
        });
        let accounts: Vec<_> = accounts.collect();
        let mut went = Vec::new();
        for account in accounts {
            went.push(account.await.unwrap());
        }
        went
    }

    #[tokio::test(start_paused = true)]
    async fn an_account_goes_once_one_ahead_of_it_is_through() {
        let went = starts_of_ten(Duration::from_millis(500), &[]).await;
        let expected = [0, 0, 0, 500, 500, 500, 1000, 1000, 1000, 1500];
        for (went, expected) in went.iter().zip(expected.map(Duration::from_millis)) {
            assert!(*went >= expected, "{went:?} {expected:?}");
            assert!(*went < expected + Duration::from_millis(20), "{went:?}");
        }
    }

    /// One that never answers takes a place, and the others have two left.
    #[tokio::test(start_paused = true)]
    async fn an_account_that_never_answers_holds_nobody_up_longer() {
        let went = starts_of_ten(Duration::from_millis(500), &[1]).await;
        assert!(went[9] < Duration::from_millis(2_100), "{went:?}");
        let went = starts_of_ten(Duration::from_millis(500), &[0, 1, 2]).await;
        for (index, went) in went.into_iter().enumerate() {
            assert!(went <= start_delay_with(index, 1.0) + Duration::from_millis(2));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn background_work_spends_what_the_last_minute_left() {
        let pace = Pace::default();
        let account = pace.account(1);
        let start = Instant::now();
        assert_eq!(account.room_at(60, 2_000), start);
        // Every task of the account counts toward the same minute.
        pace.account(1).spend(1_500);
        tokio::time::advance(Duration::from_secs(10)).await;
        account.spend(400);
        assert_eq!(account.room_at(60, 2_000), Instant::now());
        account.spend(100);
        // 2,000 spent: room comes when the first 1,500 is a minute old.
        assert_eq!(account.room_at(60, 2_000), start + QUOTA_WINDOW);
        assert_eq!(pace.account(2).room_at(60, 2_000), Instant::now());
        tokio::time::advance(Duration::from_secs(50)).await;
        assert_eq!(account.room_at(60, 2_000), Instant::now());
        // Nothing older than a minute counts.
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(account.room_at(1_999, 2_000), Instant::now());
    }

    #[tokio::test(start_paused = true)]
    async fn a_cost_over_the_ceiling_waits_for_an_empty_minute() {
        let account = Pace::default().account(1);
        account.spend(20);
        let last = Instant::now();
        assert_eq!(account.room_at(3_000, 2_000), last + QUOTA_WINDOW);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_sign_in_is_tried_again_ever_later_and_once_at_a_time() {
        let account = Pace::default().account(1);
        assert!(account.may_sign_in() && !account.waits_to_sign_in());
        account.sign_in_refused();
        assert!(account.waits_to_sign_in());
        assert!(!account.may_sign_in());
        tokio::time::advance(REFUSED_FIRST).await;
        // One connection takes the turn; the rest wait for how it goes.
        assert!(account.may_sign_in());
        assert!(!account.may_sign_in());
        // Refused again: twice as long.
        account.sign_in_refused();
        tokio::time::advance(REFUSED_FIRST).await;
        assert!(account.waits_to_sign_in());
        tokio::time::advance(REFUSED_FIRST).await;
        assert!(account.may_sign_in());
        // A sign-in that works, or new credentials, end the wait.
        account.sign_in_refused();
        account.signed_in();
        assert!(account.may_sign_in() && account.may_sign_in());
        assert!(!account.waits_to_sign_in());
        // Five hours at most.
        for _ in 0..20 {
            account.sign_in_refused();
        }
        tokio::time::advance(REFUSED_MOST).await;
        assert!(account.may_sign_in());
    }
}
