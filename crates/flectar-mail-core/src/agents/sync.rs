//! How far sync got for each account, so that agents know when a list of
//! mail can miss mail that is still on the server (#1025). Only what the app
//! stored is read: a call from an agent never starts a sync or asks a server.

use crate::Core;
use crate::db::repo;
use crate::error::Result;
use crate::models::{AccountSettings, MailProtocol, now_ms, roles};
use crate::sync::{engine, pacing};
use chrono::NaiveDate;
use rusqlite::Connection;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long a complete sync counts at least, also for an account that checks
/// more often: a check can take a while, and one can fail.
const COUNTS_FOR: Duration = Duration::from_secs(15 * 60);

/// What an agent is told about an account's sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSyncState {
    /// A recent sync, since the start of the app, since the last change to
    /// what the account syncs and since sync last stopped, stored the new mail
    /// of its Inbox. Each folder of the call that syncs has the mail of the
    /// account's history window, but its newest mail can come a little later
    /// than that of the Inbox.
    /// Mail older than the window (see `AgentSync::history_from`) can be only
    /// on the server.
    UpToDate,
    /// Sync has more to get: no sync was complete lately, since the app
    /// started, since the account began to sync other mail or since it was
    /// offline, waiting or without a sign-in, a folder of the
    /// call is still on its first download, or sync did not read all the
    /// conversations that Gmail named as changed.
    CatchingUp,
    /// No folder of the call syncs, because this device leaves them out or the
    /// server turned them down, so sync never completes them.
    NotSynced,
    /// The server turned down the sign-in. Sync stops until the user signs in
    /// again.
    NeedsSignIn,
    /// The last check could not get the mail, for example without a network.
    Offline,
    /// The server asked the app to wait before it checks again.
    Waiting,
}

impl AgentSyncState {
    /// The name that agents read.
    pub fn name(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::CatchingUp => "catching_up",
            Self::NotSynced => "not_synced",
            Self::NeedsSignIn => "needs_sign_in",
            Self::Offline => "offline",
            Self::Waiting => "waiting",
        }
    }
}

/// An account's sync, as an agent is told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSync {
    pub account_id: i64,
    pub state: AgentSyncState,
    /// When the last complete sync of the Inbox started, in milliseconds
    /// since the epoch, as `Account::caught_up_at`. `None` before the first
    /// one, and for the mail on this device.
    pub last_complete_sync: Option<i64>,
    /// The start of the account's mail history window: sync downloads only
    /// the mail from this date on. `None` when it downloads all the mail.
    pub history_from: Option<NaiveDate>,
    /// The folders of the call that don't sync, because this device leaves
    /// them out or the server turned them down (#979). Their mail can be out
    /// of date whatever `state` says.
    pub folders_not_synced: Vec<i64>,
    /// The account checks for new mail only when the user asks, so its last
    /// complete sync can be long ago also when it is `UpToDate`.
    pub only_when_asked: bool,
    /// Whether it's a shared mailbox, which can also need a sign-in because
    /// it is no longer shared.
    pub shared: bool,
}

/// From when a complete sync counts, in milliseconds since the epoch. One
/// that started earlier can miss mail that the account syncs now, or that came
/// while sync was stopped.
pub(crate) struct SyncBaseline {
    /// When the app started.
    started_at: i64,
    /// When the user last changed what an account syncs, or its server, or
    /// sync last stopped, or the network last came back, by account id.
    since: Mutex<HashMap<i64, i64>>,
}

impl SyncBaseline {
    pub(crate) fn new() -> Self {
        Self {
            started_at: now_ms(),
            since: Mutex::default(),
        }
    }

    /// Notes that the user changed what `account_id` syncs, or its server.
    /// Call this before the account's worker gets the new settings, so that
    /// the sync that it then starts counts.
    pub(crate) fn changed(&self, account_id: i64) {
        self.starts_now(account_id);
    }

    /// Notes that `account_id` is offline, waits as its server asked, or needs
    /// a sign-in. The next try starts later, so it counts once it is complete.
    pub(crate) fn stopped(&self, account_id: i64) {
        self.starts_now(account_id);
    }

    /// Notes that the network came back for `account_id`, which may have been
    /// without it unnoticed, such as while the device slept. Only for an
    /// account that then checks by itself.
    pub(crate) fn returned(&self, account_id: i64) {
        self.starts_now(account_id);
    }

    fn starts_now(&self, account_id: i64) {
        let mut since = self.since();
        let at = since.entry(account_id).or_insert(self.started_at);
        *at = now_ms().max(*at);
    }

    /// Notes a complete sync of `account_id` that started at `started`. If
    /// the clock was set back since the moment from which syncs count, no
    /// sync would count until the clock is there again, so that moment
    /// becomes the start of this one.
    pub(crate) fn completed(&self, account_id: i64, started: i64) {
        let mut since = self.since();
        let at = since.entry(account_id).or_insert(self.started_at);
        if *at > now_ms() {
            *at = started;
        }
    }

    #[cfg(test)]
    pub(crate) fn set(&self, account_id: i64, at: i64) {
        self.since().insert(account_id, at);
    }

    pub(crate) fn of(&self, account_id: i64) -> i64 {
        let since = self.since();
        since.get(&account_id).copied().unwrap_or(self.started_at)
    }

    fn since(&self) -> MutexGuard<'_, HashMap<i64, i64>> {
        self.since.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Core {
    /// The sync of `account_id`, for a call that reads its folders among
    /// `folder_ids`.
    pub async fn agent_sync(&self, account_id: i64, folder_ids: Vec<i64>) -> Result<AgentSync> {
        let sync_baseline = Arc::clone(&self.sync_baseline);
        self.db
            .read(move |conn| {
                let baseline = || sync_baseline.of(account_id);
                agent_sync(conn, account_id, &folder_ids, baseline, now_ms())
            })
            .await
    }
}

fn agent_sync(
    conn: &Connection,
    account_id: i64,
    folder_ids: &[i64],
    baseline: impl FnOnce() -> i64,
    now: i64,
) -> Result<AgentSync> {
    // The mail on this device has no server, so nothing can be missing.
    let (Some(account), Some(config)) = (
        repo::accounts::get(conn, account_id)?,
        repo::accounts::get_config(conn, account_id)?,
    ) else {
        return Ok(AgentSync {
            account_id,
            state: AgentSyncState::UpToDate,
            last_complete_sync: None,
            history_from: None,
            folders_not_synced: Vec::new(),
            only_when_asked: false,
            shared: false,
        });
    };
    // Read after the account: sync that stops is noted before the account's
    // state shows it, so an outage between the two can't be missed.
    let baseline = baseline();
    let last_complete_sync = account.caught_up_at;
    let counts_for = counts_for(conn, account_id, &config.settings)?;
    let counts = last_complete_sync.is_some_and(|at| {
        at >= baseline && counts_for.is_none_or(|limit| now.saturating_sub(at) <= limit)
    });
    let (folders_state, folders_not_synced) = folders_state(
        conn,
        account_id,
        account.mail_protocol,
        folder_ids,
        &config.settings.unsynced_folders,
    )?;
    // `sync_state` turns to syncing at the start of each check, also a short
    // one, so only the problems that stop sync come from it.
    let state = match account.sync_state.as_str() {
        "needs_reauth" => AgentSyncState::NeedsSignIn,
        "offline" => AgentSyncState::Offline,
        "throttled" => AgentSyncState::Waiting,
        _ if folders_state == AgentSyncState::UpToDate && !counts => AgentSyncState::CatchingUp,
        _ => folders_state,
    };
    Ok(AgentSync {
        account_id,
        state,
        last_complete_sync,
        history_from: config.settings.mail_history.cutoff_date_at(now),
        folders_not_synced,
        only_when_asked: counts_for.is_none(),
        shared: account.shared,
    })
}

/// How long after its start a complete sync of the account counts, in
/// milliseconds. The account checks again well before that, also with push,
/// unless the device slept or the network was away. `None` when it checks only
/// when asked.
fn counts_for(
    conn: &Connection,
    account_id: i64,
    settings: &AccountSettings,
) -> Result<Option<i64>> {
    let app = engine::sync_interval(repo::settings::get(conn)?.sync_interval_minutes);
    let Some(interval) = pacing::check_interval(settings, app) else {
        return Ok(None);
    };
    // A POP3 server can make each check wait longer (LOGIN-DELAY).
    let delay = repo::pop3::sync_state(conn, account_id)?
        .login_delay
        .unwrap_or_default();
    let limit = interval.max(delay).saturating_mul(2).max(COUNTS_FOR);
    Ok(Some(i64::try_from(limit.as_millis()).unwrap_or(i64::MAX)))
}

/// What the stored state of the account's folders among `folder_ids` tells,
/// if the last complete sync counts: `NotSynced`, `CatchingUp` or `UpToDate`.
/// Also the folders that don't sync. They never complete, so a call that also
/// reads folders that do leaves them out of the state, or the account never
/// shows as up to date.
fn folders_state(
    conn: &Connection,
    account_id: i64,
    protocol: MailProtocol,
    folder_ids: &[i64],
    unsynced: &BTreeSet<String>,
) -> Result<(AgentSyncState, Vec<i64>)> {
    let mut folders = repo::folders::list(conn, Some(account_id))?;
    folders.retain(|folder| folder_ids.contains(&folder.id));
    let any = !folders.is_empty();
    // IMAP does not sync All Mail, whose mail is in the other folders too.
    // Gmail and JMAP do.
    folders.retain(|folder| {
        !(protocol == MailProtocol::Imap && folder.role.as_deref() == Some(roles::ALL))
    });
    let refused = repo::folders::sync_refusals(conn, Some(account_id))?;
    let (folders, not_synced): (Vec<_>, Vec<_>) = folders.into_iter().partition(|folder| {
        repo::folders::syncs(folder, unsynced) && !refused.contains_key(&folder.id)
    });
    let not_synced = not_synced.into_iter().map(|folder| folder.id).collect();
    if any && folders.is_empty() {
        return Ok((AgentSyncState::NotSynced, not_synced));
    }
    // Where each protocol keeps that a folder has its mail history.
    let complete = match protocol {
        MailProtocol::Imap => folders.iter().all(|folder| folder.backfill_done),
        // Gmail downloads the history of the account, not of each label.
        MailProtocol::Gmail => {
            let state = repo::gmail::state(conn, account_id)?;
            // Conversations that Gmail named and sync did not read yet (#897).
            state.backfill_done
                && state.history_page_token.is_none()
                && !repo::gmail::any_history_thread(conn, account_id)?
        }
        // `backfill_done` is always 1 for both, also on the first listing.
        MailProtocol::Exchange | MailProtocol::Graph | MailProtocol::Owa => {
            repo::ews::synced_folders(conn, account_id)?
                .iter()
                .filter(|listed| folders.iter().any(|folder| folder.id == listed.id))
                .all(|listed| listed.item_state.is_some() && !listed.listing)
        }
        // A complete sync gets the history too.
        MailProtocol::Jmap | MailProtocol::Pop3 | MailProtocol::Local => true,
    };
    let state = if complete {
        AgentSyncState::UpToDate
    } else {
        AgentSyncState::CatchingUp
    };
    Ok((state, not_synced))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;
    use crate::models::{CheckInterval, MailHistory};

    const STARTED: i64 = 1_797_000_000_000;
    const MINUTE: i64 = 60 * 1000;

    /// An IMAP account with an Inbox (1) and a folder Projects (2), both
    /// with all of their history, and a complete sync since the start.
    fn account() -> Connection {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(&format!(
            "UPDATE accounts SET email = 'alex@example.com', sync_state = 'idle',
                caught_up_at = {STARTED} + 1000;
             INSERT INTO folders (id, account_id, path) VALUES (2, 1, 'Projects');
             UPDATE folders SET backfill_done = 1;"
        ))
        .unwrap();
        conn
    }

    fn state(conn: &Connection, folder_ids: &[i64]) -> AgentSyncState {
        agent_sync(conn, 1, folder_ids, || STARTED, STARTED)
            .unwrap()
            .state
    }

    fn not_synced(conn: &Connection, folder_ids: &[i64]) -> Vec<i64> {
        agent_sync(conn, 1, folder_ids, || STARTED, STARTED)
            .unwrap()
            .folders_not_synced
    }

    fn change_settings(conn: &Connection, change: impl FnOnce(&mut AccountSettings)) {
        let mut config = repo::accounts::get_config(conn, 1).unwrap().unwrap();
        change(&mut config.settings);
        repo::accounts::set_settings(conn, 1, &config.settings).unwrap();
    }

    fn leave_out_projects(conn: &Connection) {
        change_settings(conn, |settings| {
            settings.unsynced_folders.insert("Projects".into());
        });
    }

    #[test]
    fn up_to_date_comes_from_a_complete_sync_since_the_start() {
        let conn = account();
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::UpToDate);
        // A short check that starts later does not change it.
        conn.execute_batch("UPDATE accounts SET sync_state = 'syncing'")
            .unwrap();
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::UpToDate);
        // The last complete sync was before this start.
        conn.execute_batch(&format!(
            "UPDATE accounts SET sync_state = 'idle', caught_up_at = {STARTED} - 1"
        ))
        .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::CatchingUp);
        let sync = agent_sync(&conn, 1, &[1], || STARTED, STARTED).unwrap();
        assert_eq!(sync.last_complete_sync, Some(STARTED - 1));
        conn.execute_batch("UPDATE accounts SET caught_up_at = NULL")
            .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::CatchingUp);
    }

    /// The state `minutes` after the start, in a call that reads the Inbox.
    fn state_after(conn: &Connection, minutes: i64) -> AgentSyncState {
        agent_sync(conn, 1, &[1], || STARTED, STARTED + minutes * MINUTE)
            .unwrap()
            .state
    }

    /// The device slept, or the network was away, while mail came in. The
    /// account shows as syncing or idle again before a sync has got it.
    #[test]
    fn a_complete_sync_of_long_ago_does_not_count() {
        let conn = account();
        for stored in ["idle", "syncing"] {
            conn.execute("UPDATE accounts SET sync_state = ?1", [stored])
                .unwrap();
            assert_eq!(state_after(&conn, 15), AgentSyncState::UpToDate, "{stored}");
            assert_eq!(
                state_after(&conn, 16),
                AgentSyncState::CatchingUp,
                "{stored}"
            );
        }
        // An account that checks less often has twice its interval.
        change_settings(&conn, |settings| {
            settings.check_interval = CheckInterval::Minutes(60);
        });
        assert_eq!(state_after(&conn, 120), AgentSyncState::UpToDate);
        assert_eq!(state_after(&conn, 121), AgentSyncState::CatchingUp);
    }

    /// A POP3 server can make each check wait longer than the account's
    /// interval.
    #[test]
    fn a_complete_sync_counts_for_as_long_as_the_server_makes_the_next_one_wait() {
        let conn = account();
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'pop3';
             INSERT INTO pop3_sync_state (account_id, signed_in_at, login_delay_secs)
             VALUES (1, 0, 1800);",
        )
        .unwrap();
        assert_eq!(state_after(&conn, 60), AgentSyncState::UpToDate);
        assert_eq!(state_after(&conn, 61), AgentSyncState::CatchingUp);
    }

    #[test]
    fn an_account_that_checks_only_when_asked_keeps_its_state() {
        let conn = account();
        change_settings(&conn, |settings| {
            settings.check_interval = CheckInterval::Manual;
        });
        let sync = agent_sync(&conn, 1, &[1], || STARTED, STARTED + 24 * 60 * MINUTE).unwrap();
        assert_eq!(sync.state, AgentSyncState::UpToDate);
        assert!(sync.only_when_asked);
        // It still needs a complete sync since the start.
        conn.execute_batch(&format!("UPDATE accounts SET caught_up_at = {STARTED} - 1"))
            .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::CatchingUp);
    }

    #[test]
    fn a_folder_on_its_first_download_is_catching_up() {
        let conn = account();
        conn.execute_batch("UPDATE folders SET backfill_done = 0 WHERE id = 2")
            .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::UpToDate);
        assert_eq!(state(&conn, &[2]), AgentSyncState::CatchingUp);
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::CatchingUp);
    }

    #[test]
    fn a_folder_whose_sync_the_server_turned_down_does_not_hold_back_the_account() {
        let conn = account();
        repo::folders::set_sync_refused(&conn, 2, Some("NO [NOPERM] Permission denied")).unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::UpToDate);
        assert_eq!(state(&conn, &[2]), AgentSyncState::NotSynced);
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::UpToDate);
        assert_eq!(not_synced(&conn, &[1, 2]), vec![2]);
        assert!(not_synced(&conn, &[1]).is_empty());
        repo::folders::set_sync_refused(&conn, 2, None).unwrap();
        assert_eq!(state(&conn, &[2]), AgentSyncState::UpToDate);
        assert!(not_synced(&conn, &[1, 2]).is_empty());
    }

    /// The stored state of the folders of a JMAP account does not show that it
    /// has more to get after such a change.
    #[tokio::test]
    async fn a_change_to_what_syncs_needs_a_new_complete_sync() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path) VALUES (2, 1, 'Projects');
                     UPDATE folders SET backfill_done = 1, jmap_id = 'mailbox-' || id;
                     UPDATE accounts SET sync_state = 'idle', mail_protocol = 'jmap';",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let catch_up = async || {
            core.db
                .write(|conn| repo::accounts::set_caught_up(conn, 1, now_ms()))
                .await
                .unwrap();
            assert_eq!(told(&core).await, AgentSyncState::UpToDate);
            // The next change is later than this sync.
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        async fn told(core: &Core) -> AgentSyncState {
            core.agent_sync(1, vec![1, 2]).await.unwrap().state
        }
        catch_up().await;
        core.set_account_mail_history(1, MailHistory::All)
            .await
            .unwrap();
        assert_eq!(told(&core).await, AgentSyncState::CatchingUp);
        catch_up().await;
        core.set_folder_synced(2, false).await.unwrap();
        assert_eq!(told(&core).await, AgentSyncState::UpToDate);
        core.set_folder_synced(2, true).await.unwrap();
        assert_eq!(told(&core).await, AgentSyncState::CatchingUp);
        catch_up().await;
    }

    /// New mail can have come while sync was stopped, however short that was,
    /// and the account shows as syncing before it has that mail.
    #[tokio::test]
    async fn after_sync_stopped_only_a_later_complete_sync_counts() {
        for checks in [CheckInterval::Minutes(1), CheckInterval::Manual] {
            let temp = tempfile::tempdir().unwrap();
            let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
                .await
                .unwrap();
            core.db
                .write(move |conn| {
                    testutil::seed_account(conn);
                    conn.execute_batch("UPDATE folders SET backfill_done = 1")?;
                    change_settings(conn, |settings| settings.check_interval = checks);
                    Ok(())
                })
                .await
                .unwrap();
            let ctx = core.sync_ctx();
            let told = async || core.agent_sync(1, vec![1]).await.unwrap().state;
            let later = async || tokio::time::sleep(Duration::from_millis(5)).await;
            engine::set_state(&ctx, 1, "syncing").await;
            engine::caught_up(&ctx, 1, now_ms()).await;
            engine::set_state(&ctx, 1, "idle").await;
            assert_eq!(told().await, AgentSyncState::UpToDate);
            // Each time it comes back, one complete sync is enough.
            for (stopped, name) in [
                ("offline", AgentSyncState::Offline),
                ("throttled", AgentSyncState::Waiting),
                ("needs_reauth", AgentSyncState::NeedsSignIn),
                ("offline", AgentSyncState::Offline),
            ] {
                let before = now_ms();
                later().await;
                engine::set_state(&ctx, 1, stopped).await;
                assert_eq!(told().await, name);
                later().await;
                // It failed once more, which changes nothing that shows.
                let between = now_ms();
                later().await;
                engine::set_state(&ctx, 1, stopped).await;
                later().await;
                let started = now_ms();
                engine::set_state(&ctx, 1, "syncing").await;
                assert_eq!(told().await, AgentSyncState::CatchingUp, "after {stopped}");
                // A sync that began before is no answer to that.
                for early in [before, between] {
                    engine::caught_up(&ctx, 1, early).await;
                    assert_eq!(told().await, AgentSyncState::CatchingUp, "after {stopped}");
                }
                engine::caught_up(&ctx, 1, started).await;
                assert_eq!(told().await, AgentSyncState::UpToDate, "after {stopped}");
                engine::set_state(&ctx, 1, "idle").await;
                assert_eq!(told().await, AgentSyncState::UpToDate, "after {stopped}");
            }
        }
    }

    /// The clock was an hour ahead when the app started or an outage was
    /// noted. The next complete sync counts, and an outage after it does too.
    #[tokio::test]
    async fn a_complete_sync_counts_after_the_clock_was_set_back() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                conn.execute_batch(
                    "UPDATE folders SET backfill_done = 1;
                     UPDATE accounts SET sync_state = 'idle';",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let ctx = core.sync_ctx();
        let told = async || core.agent_sync(1, vec![1]).await.unwrap().state;
        let ahead = now_ms() + 60 * MINUTE;
        core.sync_baseline.set(1, ahead);
        assert_eq!(told().await, AgentSyncState::CatchingUp);
        // One more outage leaves it to the next complete sync.
        engine::set_state(&ctx, 1, "offline").await;
        engine::set_state(&ctx, 1, "syncing").await;
        assert_eq!(told().await, AgentSyncState::CatchingUp);
        engine::caught_up(&ctx, 1, now_ms()).await;
        assert_eq!(told().await, AgentSyncState::UpToDate);
        tokio::time::sleep(Duration::from_millis(5)).await;
        engine::set_state(&ctx, 1, "offline").await;
        engine::set_state(&ctx, 1, "syncing").await;
        assert_eq!(told().await, AgentSyncState::CatchingUp);

        let baseline = SyncBaseline {
            started_at: ahead,
            since: Mutex::default(),
        };
        let started = now_ms();
        baseline.completed(1, started);
        assert_eq!(baseline.of(1), started);
        // A sync that began before the last outage changes nothing.
        let baseline = SyncBaseline::new();
        baseline.stopped(1);
        let stopped = baseline.of(1);
        baseline.completed(1, stopped - 1000);
        assert_eq!(baseline.of(1), stopped);
    }

    /// An outage can come and go while an agent's question is answered. The
    /// account is read first, as its worker notes the outage first.
    #[test]
    fn the_moment_syncs_count_from_is_read_after_the_account() {
        let conn = account();
        conn.execute_batch(&format!("UPDATE accounts SET caught_up_at = {STARTED}"))
            .unwrap();
        let then_offline = || {
            conn.execute_batch("UPDATE accounts SET sync_state = 'offline'")
                .unwrap();
            STARTED
        };
        let sync = agent_sync(&conn, 1, &[1], then_offline, STARTED).unwrap();
        assert_eq!(sync.state, AgentSyncState::UpToDate);
        assert_eq!(state(&conn, &[1]), AgentSyncState::Offline);
    }

    /// The outage was before the start, and its state is still stored.
    #[test]
    fn a_start_after_an_outage_needs_a_new_complete_sync() {
        let conn = account();
        conn.execute_batch(&format!(
            "UPDATE accounts SET sync_state = 'offline', caught_up_at = {STARTED} - 1000"
        ))
        .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::Offline);
        conn.execute_batch("UPDATE accounts SET sync_state = 'syncing'")
            .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::CatchingUp);
        conn.execute_batch(&format!("UPDATE accounts SET caught_up_at = {STARTED}"))
            .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::UpToDate);
    }

    /// Its folders without a subscription are listed only by the next sync.
    #[tokio::test]
    async fn an_account_that_syncs_every_folder_again_needs_a_new_complete_sync() {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let before = core.sync_baseline.of(1);
        core.set_account_subscribed_folders_only(1, true)
            .await
            .unwrap();
        assert_eq!(core.sync_baseline.of(1), before);
        // The next change is later than the start.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        core.set_account_subscribed_folders_only(1, false)
            .await
            .unwrap();
        assert!(core.sync_baseline.of(1) > before);
    }

    #[test]
    fn a_folder_that_this_device_does_not_sync_never_completes() {
        let conn = account();
        conn.execute_batch(
            "UPDATE folders SET backfill_done = 0 WHERE id = 2;
             INSERT INTO folders (id, account_id, path, role) VALUES (3, 1, 'All Mail', 'all');",
        )
        .unwrap();
        leave_out_projects(&conn);
        // A call that names only such folders.
        assert_eq!(state(&conn, &[2]), AgentSyncState::NotSynced);
        assert_eq!(state(&conn, &[3]), AgentSyncState::NotSynced);
        assert_eq!(state(&conn, &[2, 3]), AgentSyncState::NotSynced);
        // A call that also reads a synced folder leaves them out, and names
        // them. The mail of All Mail is in the other folders too.
        assert_eq!(state(&conn, &[1, 2, 3]), AgentSyncState::UpToDate);
        assert_eq!(not_synced(&conn, &[1, 2, 3]), vec![2]);
        // A problem that stops sync wins.
        conn.execute_batch("UPDATE accounts SET sync_state = 'offline'")
            .unwrap();
        assert_eq!(state(&conn, &[2]), AgentSyncState::Offline);
    }

    #[test]
    fn jmap_syncs_all_mail() {
        let conn = account();
        conn.execute_batch(
            "UPDATE accounts SET mail_protocol = 'jmap';
             UPDATE folders SET jmap_id = 'mailbox-' || id;
             UPDATE folders SET role = 'all' WHERE id = 2;",
        )
        .unwrap();
        assert_eq!(state(&conn, &[2]), AgentSyncState::UpToDate);
    }

    #[test]
    fn an_exchange_folder_has_its_history_when_its_listing_is_done() {
        a_listed_folder_has_its_history(
            "mail_protocol = 'exchange', ews_url = 'https://mail.example/EWS/Exchange.asmx'",
        );
    }

    #[test]
    fn a_microsoft_graph_folder_has_its_history_when_its_listing_is_done() {
        a_listed_folder_has_its_history(
            "mail_protocol = 'graph', provider = 'microsoft', auth_kind = 'oauth2'",
        );
    }

    /// For an account with the columns `transport`.
    fn a_listed_folder_has_its_history(transport: &str) {
        let conn = account();
        conn.execute_batch(&format!(
            "UPDATE accounts SET {transport};
             UPDATE folders SET ews_id = 'ews-' || id, ews_item_state = 'state', ews_listing = 0;
             UPDATE folders SET ews_item_state = NULL, ews_listing = 1 WHERE id = 2;"
        ))
        .unwrap();
        // `backfill_done` is 1 for each such folder, also on its first listing.
        assert_eq!(state(&conn, &[1]), AgentSyncState::UpToDate);
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::CatchingUp);
        conn.execute_batch("UPDATE folders SET ews_item_state = 'state' WHERE id = 2")
            .unwrap();
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::CatchingUp);
        conn.execute_batch("UPDATE folders SET ews_listing = 0 WHERE id = 2")
            .unwrap();
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::UpToDate);
        // A folder listed earlier that this device does not sync now.
        leave_out_projects(&conn);
        assert_eq!(state(&conn, &[2]), AgentSyncState::NotSynced);
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::UpToDate);
    }

    #[test]
    fn the_history_window_is_told_with_each_state() {
        let conn = account();
        let sync = || agent_sync(&conn, 1, &[1], || STARTED, STARTED).unwrap();
        change_settings(&conn, |settings| {
            settings.mail_history = MailHistory::SixMonths;
        });
        let from = MailHistory::SixMonths.cutoff_date_at(STARTED);
        assert_eq!(from.unwrap().to_string(), "2026-06-11");
        for (stored, caught_up_at, told) in [
            ("idle", STARTED, AgentSyncState::UpToDate),
            ("idle", STARTED - 1, AgentSyncState::CatchingUp),
            ("needs_reauth", STARTED, AgentSyncState::NeedsSignIn),
            ("offline", STARTED, AgentSyncState::Offline),
            ("throttled", STARTED, AgentSyncState::Waiting),
        ] {
            conn.execute(
                "UPDATE accounts SET sync_state = ?1, caught_up_at = ?2",
                rusqlite::params![stored, caught_up_at],
            )
            .unwrap();
            assert_eq!((sync().state, sync().history_from), (told, from));
        }
        change_settings(&conn, |settings| settings.mail_history = MailHistory::All);
        assert_eq!(sync().history_from, None);
    }

    #[test]
    fn gmail_completes_the_history_of_the_whole_account() {
        let conn = account();
        conn.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail';
             UPDATE folders SET backfill_done = 0;
             INSERT INTO gmail_sync_state (account_id, backfill_done, updated_at)
             VALUES (1, 0, 0);",
        )
        .unwrap();
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::CatchingUp);
        conn.execute_batch("UPDATE gmail_sync_state SET backfill_done = 1")
            .unwrap();
        assert_eq!(state(&conn, &[1, 2]), AgentSyncState::UpToDate);
        // Gmail named a conversation that sync did not read yet.
        conn.execute_batch(
            "INSERT INTO gmail_history_threads (account_id, thread_id) VALUES (1, 'thread-1')",
        )
        .unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::CatchingUp);
        repo::gmail::history_threads_read(&conn, 1, &["thread-1".into()]).unwrap();
        assert_eq!(state(&conn, &[1]), AgentSyncState::UpToDate);
    }

    #[test]
    fn problems_that_stop_sync_win() {
        let conn = account();
        for (stored, told) in [
            ("needs_reauth", AgentSyncState::NeedsSignIn),
            ("offline", AgentSyncState::Offline),
            ("throttled", AgentSyncState::Waiting),
        ] {
            conn.execute(
                "UPDATE accounts SET sync_state = ?1, sync_error = 'server words'",
                [stored],
            )
            .unwrap();
            assert_eq!(state(&conn, &[1]), told, "{stored}");
        }
    }

    #[test]
    fn mail_on_this_device_is_complete() {
        let conn = testutil::conn();
        let local = repo::local::ensure(&conn).unwrap();
        assert_eq!(
            agent_sync(&conn, local, &[], || STARTED, STARTED).unwrap(),
            AgentSync {
                account_id: local,
                state: AgentSyncState::UpToDate,
                last_complete_sync: None,
                history_from: None,
                folders_not_synced: Vec::new(),
                only_when_asked: false,
                shared: false,
            }
        );
    }
}
