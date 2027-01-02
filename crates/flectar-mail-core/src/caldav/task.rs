//! Per-account calendar task: an HTTP-only loop separate from the IMAP actor
//! (a slow calendar server must never stall mail sync). Each cycle serves
//! every enabled connection of the account side by side, each with its own
//! sign-in and error state, so one failing server never holds back another.
//! Those of its JMAP server, which others share calendars on, take turns.
//! Wakes on the selected sync cadence or when nudged (local mutation queued,
//! "sync now", due-check).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::StreamExt;
use tokio::sync::{OnceCell, RwLock, mpsc, watch};
use tokio::time::Instant;

use crate::accounts::credentials::{self, CredentialStoreHandle, Slot};
use crate::db::Db;
use crate::db::repo;
use crate::db::repo::caldav::ConnectionConfig;
use crate::error::{CoreError, Result};
use crate::events::{CoreEvent, EventBus};
use crate::jmap::calendars::Place;
use crate::jmap::client::{ConnectedClient, is_unreached};
use crate::models::{CalendarConnectionKind, MailProtocol, Provider, now_ms};
use crate::net::metered::Metered;
use crate::net::proxy::Owner;
use crate::oauth::tokens::TokenProvider;
use crate::sync::server_wait::{Check, Reasons, ServerWait, next_check};
use crate::waiting::large_step;

use super::http::{DavAuth, HttpTransport};
use super::listing::{self, Known, ListCheck};
use super::route::PendingPush;
use super::sync::{Synced, sync_connection};

const COLLECTION_REFRESH_SECS: i64 = 6 * 60 * 60;
const SCHEDULING_REFRESH_MS: i64 = 24 * 60 * 60 * 1_000;
const MAX_ATTEMPTS: i64 = 8;
/// How many files of calendar subscriptions are read side by side.
const SUBSCRIPTIONS_AT_ONCE: usize = 4;
/// How soon an action waiting for its calendar is looked at again: at the
/// first cycle after.
const WAITING_RETRY_MS: i64 = 60_000;

/// The kind of a queued answer to an invitation.
pub const ANSWER_KIND: &str = "cal_answer";

/// An answer to an invitation, queued by [`crate::Core::rsvp_event`] for the
/// calendar server that holds the event: Exchange, Google, or a CalDAV
/// server.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedAnswer {
    pub event_id: i64,
    /// ACCEPTED, TENTATIVE or DECLINED.
    pub partstat: String,
    /// The invited address answering.
    pub attendee: String,
    #[serde(default)]
    pub comment: Option<String>,
    /// Whether the organizer is told, where the server lets that be chosen.
    pub notify: bool,
    /// For an invitation known from mail whose series Exchange holds: the
    /// series' Graph id, answered in its stead, and a calendar holding it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar_id: Option<i64>,
    /// The one occurrence answered, by its RECURRENCE-ID; None answers the
    /// whole event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occurrence: Option<i64>,
    /// Its JMAP server tells the organizer of the answer, as decided when it
    /// was made (see [`crate::AnswerRoute`]), rather than this app's mail.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub schedule: bool,
    /// The copy here had no such occurrence when it was answered, as the user
    /// deleted it here before, or the organizer invited to it again since the
    /// last sync. To a CalDAV server the answer goes up all the same, for the
    /// organizer to hear of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub absent: bool,
    /// The organizer has the answer by mail.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mailed: bool,
}

impl QueuedAnswer {
    /// The occurrence answered, when the answer has nothing left to do once
    /// its series no longer has that one.
    pub(crate) fn ends_without(&self) -> Option<i64> {
        self.occurrence.filter(|_| !self.absent)
    }
}

/// The kind of a queued change to the reminders of an event.
pub const REMINDERS_KIND: &str = "cal_reminders";

/// Reminders chosen for an event, queued by
/// [`crate::Core::choose_event_reminders`] for its calendar's server. The
/// choice itself waits on the event (see
/// [`repo::event_reminders::choose`]), so the latest one goes up.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedReminders {
    pub event_id: i64,
}

/// The kind of a queued dismissal or snooze of a reminder.
pub const ACKNOWLEDGE_KIND: &str = "cal_acknowledge";

/// A reminder dismissed or snoozed here, queued by
/// [`crate::Core::dismiss_reminder`] and [`crate::Core::snooze_reminder`]
/// for its event's calendar server, which tells the user's other devices.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedAcknowledgement {
    pub event_id: i64,
    /// The occurrence, by its RECURRENCE-ID; 0 for an event that doesn't
    /// repeat.
    pub occurrence: i64,
    /// When the user dismissed or snoozed it.
    pub at: i64,
    /// When a snooze brings it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

/// The kind of a queued change to one occurrence of a repeating event.
pub const OCCURRENCE_KIND: &str = "cal_occurrence";

/// One occurrence of a repeating event changed or deleted on its own,
/// queued by [`crate::Core::update_event`] and
/// [`crate::Core::delete_occurrence`] for the CalDAV server that holds the
/// event. The event's copy here has the change already; it is written into
/// the server's newest copy each time it is tried.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedOccurrence {
    pub event_id: i64,
    /// The occurrence, by its RECURRENCE-ID.
    pub occurrence: i64,
    /// How it is to read; None deletes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<OccurrenceChange>,
    /// When the user made the change.
    pub at: i64,
    /// Its JMAP server tells the meeting's guests of the change, as decided
    /// when it was made (see [`crate::event_edit::server_schedules`]),
    /// rather than this app's mail.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub schedule: bool,
}

/// What one occurrence of a repeating event changes on its own: only what
/// was changed in it, each None where it stays, so that the rest follows
/// the series as that changes meanwhile, here or elsewhere.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OccurrenceChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Its place, empty when it was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Its description, empty when it was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its meeting link, empty when it was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<i64>,
    /// How long it lasts, in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<crate::calendar::editor::EventEditorPatch>,
    /// Whether the occurrence was a whole day, or days, as its series had it.
    /// None in a change queued before this was noted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole_day: Option<bool>,
}

impl OccurrenceChange {
    /// This change and then `later`, which wins where it changes something.
    pub fn then(self, later: Self) -> Self {
        Self {
            summary: later.summary.or(self.summary),
            location: later.location.or(self.location),
            description: later.description.or(self.description),
            join_url: later.join_url.or(self.join_url),
            starts_at: later.starts_at.or(self.starts_at),
            length: later.length.or(self.length),
            editor: match (self.editor, later.editor) {
                (Some(earlier), Some(later)) => Some(earlier.then(later)),
                (earlier, later) => later.or(earlier),
            },
            whole_day: later.whole_day.or(self.whole_day),
        }
    }
}

impl QueuedOccurrence {
    /// `raw`, a copy of the repeating event `uid`, with this change in it:
    /// `raw` itself when it has the change already, None when it has no such
    /// occurrence, or when a changed one was cancelled there (see
    /// [`crate::calendar::edit::occurrence_edited_on`] and
    /// [`crate::calendar::edit::without_occurrence`]). `google`: the event is
    /// on a Google calendar (see [`crate::calendar::editor::apply_edited`]).
    pub(crate) fn applied(&self, raw: &str, uid: &str, google: bool) -> Option<String> {
        use crate::calendar::edit::{OccurrenceEdit, occurrence_edited_on, without_occurrence};
        match &self.change {
            Some(change) => {
                if crate::calendar::edit::occurrence_cancelled(raw, uid, self.occurrence) {
                    return None;
                }
                let copy = occurrence_edited_on(
                    raw,
                    uid,
                    self.occurrence,
                    &OccurrenceEdit {
                        summary: change.summary.as_deref(),
                        location: change.location.as_deref(),
                        description: change.description.as_deref(),
                        join_url: change.join_url.as_deref(),
                        starts_at: change.starts_at,
                        length: change.length,
                        stamp_ms: self.at,
                    },
                    google,
                )?;
                match &change.editor {
                    Some(patch) => crate::calendar::editor::apply_edited(
                        raw,
                        &copy,
                        uid,
                        Some(self.occurrence),
                        patch,
                        google,
                    )
                    .ok(),
                    None => Some(copy),
                }
            }
            None => without_occurrence(raw, uid, self.occurrence, self.at),
        }
    }

    /// What comes of this change where the series `row` doesn't have its
    /// occurrence: a deletion has nothing left to do, and a change says that it
    /// is lost. While an edit of the series waits here, its server doesn't
    /// have the series as this change means it, and the change waits too.
    pub(crate) fn gone(&self, row: &repo::calendar::SyncRow) -> Result<bool> {
        match self.change {
            Some(_) if row.server_raw.is_some() => Err(CoreError::Offline),
            Some(_) => Err(CoreError::Other(super::gone_dates::GONE.into())),
            None => Ok(false),
        }
    }

    /// The occurrence with this change as an event of its own, from `raw`, a
    /// copy of the repeating event `uid` that no longer has it: the rest is
    /// as the series has it now. None for a deletion, and where the copy
    /// doesn't say how the occurrence was, as when a series of whole days got
    /// a time.
    pub(crate) fn alone(&self, raw: &str, uid: &str, google: bool) -> Option<String> {
        use crate::calendar::edit::{occurrence_alone, with_lost_occurrence};
        let whole_day = self.change.as_ref()?.whole_day;
        let raw = with_lost_occurrence(raw, uid, self.occurrence, whole_day, self.at)?;
        let changed = self.applied(&raw, uid, google)?;
        occurrence_alone(&changed, uid, self.occurrence)
    }

    /// As [`Self::alone`], also while `raw` has the occurrence, whose own
    /// text stays then where this doesn't change it.
    pub(crate) fn apart(&self, raw: &str, uid: &str, google: bool) -> Option<String> {
        use crate::calendar::edit::{occurrence_alone, occurrence_stands};
        self.change.as_ref()?;
        occurrence_stands(raw, uid, self.occurrence)
            .then(|| self.applied(raw, uid, google))
            .flatten()
            .and_then(|changed| occurrence_alone(&changed, uid, self.occurrence))
            .or_else(|| self.alone(raw, uid, google))
    }

    /// What comes of this change where the server says that it doesn't have
    /// the series: a deletion has nothing left to do, and a change is tried
    /// again. The pull before that finds the series gone and keeps its date
    /// (see [`super::gone_dates::keep_deleted`]), unless the server goes on
    /// naming it, where the change fails in the end. While an edit of the
    /// series `row` waits here, no pull takes that away, as the edit makes the
    /// series anew, and the change waits for it.
    pub(crate) fn series_gone(&self, row: &repo::calendar::SyncRow) -> Result<bool> {
        match self.change {
            Some(_) if row.server_raw.is_some() => Err(CoreError::Offline),
            Some(_) => Err(CoreError::Other(super::gone_dates::SERIES_GONE.into())),
            None => Ok(false),
        }
    }

    /// This change with the ones still waiting for the same occurrence
    /// (`waiting`, oldest first), which it takes over: a deletion says all
    /// of it, and a change keeps what they changed that it doesn't. Its
    /// server tells the guests of it when it was to tell them of any of
    /// those, so that no one misses one.
    pub(crate) fn after(mut self, waiting: impl IntoIterator<Item = Self>) -> Self {
        let mut earlier: Option<OccurrenceChange> = None;
        for queued in waiting {
            self.schedule |= queued.schedule;
            // A deletion waiting takes what was changed before it away.
            earlier = queued.change.map(|change| match earlier.take() {
                Some(merged) => merged.then(change),
                None => change,
            });
        }
        if let Some(change) = self.change.take() {
            self.change = Some(match earlier {
                Some(earlier) => earlier.then(change),
                None => change,
            });
        }
        self
    }
}

/// Write the occurrence changes still to go up into the copies here again,
/// over the servers' copies a pull brought meanwhile, so that those read as
/// changed until the changes are up (see [`QueuedOccurrence`]). Whether a
/// copy changed.
pub(crate) fn keep_waiting_occurrences(
    conn: &rusqlite::Connection,
    account_id: i64,
) -> Result<bool> {
    let mut changed = false;
    for payload in repo::actions::waiting_occurrences(conn, account_id)? {
        let Ok(queued) = serde_json::from_value::<QueuedOccurrence>(payload) else {
            continue;
        };
        let Some(row) = repo::calendar::sync_row_for(conn, queued.event_id)? else {
            continue;
        };
        let Some(raw) = row.ical_raw.as_deref().filter(|_| !row.deleted) else {
            continue;
        };
        let google = crate::event_editor::on_google(conn, row.event.calendar_id)?;
        if let Some(copy) = queued.applied(raw, &row.ical_uid, google)
            && copy != raw
        {
            repo::calendar::set_occurrence_copy(conn, queued.event_id, None, &copy)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Has a later change of the same occurrence that still has to go up take over
/// the change `id`, which didn't get through, as it does one that waits when
/// it is made (see [`QueuedOccurrence::after`]): tried again on its own, the
/// earlier one would go over the later one, or find its date deleted here.
/// Whether there is such a change.
fn fold_into_later(conn: &rusqlite::Connection, id: i64) -> Result<bool> {
    let Some((later_id, later)) = repo::actions::next_occurrence_change(conn, id)? else {
        return Ok(false);
    };
    let Some(earlier) = repo::actions::get(conn, id)? else {
        return Ok(false);
    };
    let (Ok(earlier), Ok(later)) = (
        serde_json::from_value::<QueuedOccurrence>(earlier.payload),
        serde_json::from_value::<QueuedOccurrence>(later),
    ) else {
        return Ok(false);
    };
    let both = serde_json::to_value(later.after([earlier]))?;
    repo::actions::set_payload(conn, later_id, &both)?;
    repo::actions::set_state(conn, id, "cancelled", None)?;
    Ok(true)
}

#[derive(Clone)]
pub struct CalTaskHandle {
    pub account_id: i64,
    tx: mpsc::Sender<()>,
    reasons: Reasons,
    cycles: watch::Receiver<Cycles>,
}

/// How many cycles a calendar task has started, and how many it finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cycles {
    started: u64,
    finished: u64,
    /// The last one started is only for the connections to try again.
    again: bool,
}

impl CalTaskHandle {
    /// Have a cycle run now, as someone asked for it or did something that
    /// needs it.
    pub fn nudge(&self) {
        self.reasons.note_asked();
        self.wake();
    }

    /// As [`Self::nudge`], as the network came back or changed.
    pub fn network_back(&self) {
        self.reasons.note_return();
        self.wake();
    }

    /// As [`Self::nudge`], for a reason that the app found by itself.
    pub fn wake(&self) {
        // Nudges are idempotent; one pending wake represents every newer one.
        let _ = self.tx.try_send(());
    }

    /// Return once the calendars synced: with the cycle that runs now, unless
    /// it is for some connections only or a nudge came since it started, or
    /// with the next.
    pub async fn synced(&self) {
        let mut cycles = self.cycles.clone();
        let now = *cycles.borrow_and_update();
        // A nudge that waits may be for a change the cycle didn't see.
        let next = if now.started > now.finished && !now.again && self.tx.capacity() > 0 {
            now.started
        } else {
            self.wake();
            now.started + 1
        };
        let _ = cycles.wait_for(|cycles| cycles.finished >= next).await;
    }

    /// Nudge, and return once a cycle that started after the nudge has
    /// finished, or the task has stopped.
    pub async fn sync_now(&self) {
        let mut cycles = self.cycles.clone();
        // A cycle running now may have read the queue before the caller's
        // change: wait for the one after it.
        let next = cycles.borrow_and_update().started + 1;
        self.nudge();
        let _ = cycles.wait_for(|cycles| cycles.finished >= next).await;
    }
}

/// The accounts' calendar tasks, one for each account while a connection
/// of it syncs. The core, its scheduler and the mail workers share them: a
/// JMAP account's worker adds the calendars its server offers and passes
/// on their pushes.
#[derive(Clone)]
pub struct CalTasks {
    handles: Arc<RwLock<HashMap<i64, CalTaskHandle>>>,
    db: Db,
    mail_db: Db,
    bus: EventBus,
    tokens: TokenProvider,
    credentials: CredentialStoreHandle,
    metered: Arc<Metered>,
}

impl CalTasks {
    /// `db` is the calendar store, `mail_db` the mail store.
    pub fn new(
        db: Db,
        mail_db: Db,
        bus: EventBus,
        tokens: TokenProvider,
        credentials: CredentialStoreHandle,
    ) -> Self {
        Self {
            handles: Arc::default(),
            db,
            mail_db,
            bus,
            tokens,
            credentials,
            metered: Arc::default(),
        }
    }

    /// The tasks ask `metered` whether the device's connection costs by the
    /// byte.
    pub fn with_metered(self, metered: Arc<Metered>) -> Self {
        Self { metered, ..self }
    }

    /// Start the account's task, in place of one running.
    pub async fn start(&self, account_id: i64) {
        let handle = spawn(
            self.db.clone(),
            self.mail_db.clone(),
            self.bus.clone(),
            self.tokens.clone(),
            self.credentials.clone(),
            self.metered.clone(),
            account_id,
        );
        self.handles.write().await.insert(account_id, handle);
    }

    /// Stop the account's task. It finishes the cycle it is in.
    pub async fn stop(&self, account_id: i64) {
        self.handles.write().await.remove(&account_id);
    }

    /// Keep the account's task running exactly while one of its
    /// connections syncs. Runs after a change was saved, so a failed read
    /// leaves the task as it is rather than failing that change.
    pub async fn refresh(&self, account_id: i64) {
        let syncing = self
            .db
            .read(move |conn| {
                Ok(repo::caldav::account_connections(conn, account_id)?
                    .iter()
                    .any(|connection| connection.enabled))
            })
            .await;
        match syncing {
            Ok(false) => self.stop(account_id).await,
            Ok(true) => {
                if !self.handles.read().await.contains_key(&account_id) {
                    self.start(account_id).await;
                }
            }
            Err(error) => tracing::warn!(account_id, %error, "reading calendar connections failed"),
        }
    }

    /// Wake the account's task, or every task, for a cycle now.
    pub async fn nudge(&self, account_id: Option<i64>) {
        let handles = self.handles.read().await;
        match account_id {
            Some(id) => {
                if let Some(handle) = handles.get(&id) {
                    handle.nudge();
                }
            }
            None => handles.values().for_each(CalTaskHandle::nudge),
        }
    }

    /// As [`Self::nudge`], for a reason that the app found by itself (see
    /// [`CalTaskHandle::wake`]).
    pub async fn wake(&self, account_id: i64) {
        if let Some(handle) = self.handles.read().await.get(&account_id) {
            handle.wake();
        }
    }

    /// As [`Self::nudge`], as the network came back or changed.
    pub async fn network_back(&self, account_id: i64) {
        if let Some(handle) = self.handles.read().await.get(&account_id) {
            handle.network_back();
        }
    }

    /// The tasks running now.
    pub async fn handles(&self) -> Vec<CalTaskHandle> {
        self.handles.read().await.values().cloned().collect()
    }

    /// The account's calendar task, while one runs.
    pub async fn handle(&self, account_id: i64) -> Option<CalTaskHandle> {
        self.handles.read().await.get(&account_id).cloned()
    }

    pub async fn is_running(&self, account_id: i64) -> bool {
        self.handles.read().await.contains_key(&account_id)
    }

    pub async fn is_empty(&self) -> bool {
        self.handles.read().await.is_empty()
    }
}

#[cfg(test)]
impl CalTasks {
    /// Stands in for the account's task, to see the nudges it gets.
    pub(crate) async fn watch(&self, account_id: i64) -> mpsc::Receiver<()> {
        let (tx, nudges) = mpsc::channel(1);
        let (_, cycles) = watch::channel(Cycles::default());
        self.handles.write().await.insert(
            account_id,
            CalTaskHandle {
                account_id,
                tx,
                reasons: Reasons::default(),
                cycles,
            },
        );
        nudges
    }
}

pub fn spawn(
    db: Db,
    mail_db: Db,
    bus: EventBus,
    tokens: TokenProvider,
    credentials: CredentialStoreHandle,
    metered: Arc<Metered>,
    account_id: i64,
) -> CalTaskHandle {
    let (tx, mut rx) = mpsc::channel::<()>(1);
    let (cycles, seen) = watch::channel(Cycles::default());
    let reasons = Reasons::default();
    let handle = CalTaskHandle {
        account_id,
        tx,
        reasons: reasons.clone(),
        cycles: seen,
    };
    tokio::spawn(async move {
        let mut lists: HashMap<i64, Lists> = HashMap::new();
        let mut last = Instant::now();
        // The cycle to run now, without a nudge.
        let mut at_once = None;
        let mut front = crate::foreground::watch();
        loop {
            let interval = crate::sync::engine::configured_sync_interval(&mail_db).await;
            let waits = lists.values().filter_map(|list| list.wait.again_at());
            let in_front = *front.borrow_and_update();
            let (mut at, mut check) = next_check(last, interval, waits, in_front);
            // What is due anyway sends more of what is left as well.
            if let Some(now) = at_once
                && (now != Check::More || at > Instant::now())
            {
                (at, check) = (Instant::now(), now);
            }
            let mut check = tokio::select! {
                biased;
                nudged = rx.recv() => match nudged {
                    Some(()) => reasons.take(Check::Woken),
                    None => break, // handle dropped: account removed / calendars paused
                },
                _ = tokio::time::sleep_until(at) => check,
                Ok(()) = front.changed() => continue,
            };
            at_once = None;
            // Drain coalesced nudges. One of them is for all connections, not
            // only for those that failed or have more to send.
            while rx.try_recv().is_ok() {
                check = reasons.take(match check {
                    Check::Again | Check::More => Check::Woken,
                    check => check,
                });
            }
            if !matches!(check, Check::Again | Check::More) {
                last = Instant::now();
            }

            cycles.send_modify(|cycles| {
                cycles.started += 1;
                cycles.again = matches!(check, Check::Again | Check::More);
            });
            let cycle = Cycle {
                db: &db,
                mail_db: &mail_db,
                bus: &bus,
                tokens: &tokens,
                credentials: &credentials,
                account_id,
                metered: metered.is_metered(),
                in_front,
            };
            match large_step(cycle.run(&mut lists, check)).await {
                Ok(true) => at_once = Some(Check::Due),
                Ok(false) if lists.values().any(|list| list.more) => at_once = Some(Check::More),
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(account_id, error = %e, "calendar cycle failed");
                    // Those it was for wait longer, as it didn't get to them.
                    for list in lists.values_mut() {
                        if !list.wait.sits_out(Check::Again) {
                            list.wait.tried::<()>(&Err(CoreError::Offline));
                        }
                    }
                }
            }
            cycles.send_modify(|cycles| cycles.finished += 1);
        }
        tracing::debug!(account_id, "calendar task stopped");
    });
    handle
}

/// A connection signed in for one cycle.
enum Session<'a> {
    /// CalDAV. Google connections also carry the token their calendar list
    /// refresh needs.
    Dav {
        transport: HttpTransport,
        google_token: Option<String>,
    },
    /// Microsoft Graph.
    Graph { token: String },
    /// The calendars' account on a JMAP server, in the session of the cycle,
    /// which signs in as the account's mail does.
    Jmap { place: Place<'a> },
    /// The Exchange Web Services of the account's mailbox, signed in as its
    /// mail is. Boxed, as it is many times the size of the others.
    Exchange {
        client: Box<crate::exchange::Client>,
    },
}

/// Signs `cfg` in for one cycle. `jmap` keeps the cycle's session of the
/// account's JMAP server.
async fn sign_in<'a>(
    db: &Db,
    mail_db: &Db,
    tokens: &TokenProvider,
    credentials: &CredentialStoreHandle,
    cfg: &ConnectionConfig,
    jmap: &'a OnceCell<ConnectedClient>,
) -> Result<Session<'a>> {
    match cfg.kind {
        CalendarConnectionKind::Google => {
            let token = tokens.access_token(cfg.account_id, Provider::Gmail).await?;
            Ok(Session::Dav {
                transport: HttpTransport::new(
                    Owner::Account(cfg.account_id),
                    DavAuth::Bearer(token.clone()),
                    &cfg.base_url,
                )?,
                google_token: Some(token),
            })
        }
        CalendarConnectionKind::Generic => {
            let password = connection_password(db, credentials.clone(), cfg).await?;
            Ok(Session::Dav {
                transport: password_transport(cfg, password)?,
                google_token: None,
            })
        }
        CalendarConnectionKind::Microsoft => {
            let token = tokens
                .access_token_for_scope(
                    cfg.account_id,
                    Provider::Microsoft,
                    crate::oauth::providers::MS_CALENDARS_SCOPE,
                )
                .await?;
            Ok(Session::Graph { token })
        }
        CalendarConnectionKind::Jmap => {
            let client = jmap
                .get_or_try_init(|| jmap_client(mail_db, credentials, cfg.account_id))
                .await?;
            Ok(Session::Jmap {
                place: Place::of(client)?,
            })
        }
        CalendarConnectionKind::Exchange => {
            let account_id = cfg.account_id;
            let config = mail_db
                .read(move |conn| repo::accounts::get_config(conn, account_id))
                .await?
                .filter(|config| config.mail_protocol == MailProtocol::Exchange)
                .ok_or_else(|| {
                    CoreError::Exchange("the account no longer reads its mail over Exchange".into())
                })?;
            let client = crate::sync::exchange::client_for(tokens, credentials, &config)
                .await
                .map_err(|error| match error {
                    CoreError::Auth(_) => CoreError::NeedsReauth,
                    error => error,
                })?;
            Ok(Session::Exchange {
                client: Box::new(client),
            })
        }
        CalendarConnectionKind::Subscription => Err(CoreError::Other(
            "a calendar subscription has no server to sign in to".into(),
        )),
    }
}

/// Give the calendar at `url` of the Google or CalDAV connection `cfg` the
/// color `color` on its server. Whether the server has it then.
pub(crate) async fn recolor(
    db: &Db,
    mail_db: &Db,
    tokens: &TokenProvider,
    credentials: &CredentialStoreHandle,
    cfg: &ConnectionConfig,
    url: &str,
    color: &str,
) -> Result<bool> {
    let jmap = OnceCell::new();
    match sign_in(db, mail_db, tokens, credentials, cfg, &jmap).await? {
        Session::Dav {
            google_token: Some(token),
            ..
        } => {
            let id = super::google_calendar_id(url)
                .ok_or_else(|| CoreError::Other("not a Google calendar".into()))?;
            crate::googlecal::set_color(Owner::Account(cfg.account_id), &token, &id, color).await
        }
        Session::Dav { transport, .. } => super::push::put_color(&transport, url, color).await,
        Session::Graph { .. } | Session::Jmap { .. } | Session::Exchange { .. } => Ok(false),
    }
}

/// A session of the account's JMAP server, signed in as its mail is.
async fn jmap_client(
    mail_db: &Db,
    credentials: &CredentialStoreHandle,
    account_id: i64,
) -> Result<ConnectedClient> {
    let config = mail_db
        .read(move |conn| repo::accounts::get_config(conn, account_id))
        .await?
        .filter(|config| config.mail_protocol == MailProtocol::Jmap)
        .ok_or_else(|| CoreError::Jmap("the account no longer reads its mail over JMAP".into()))?;
    crate::jmap::client::connect_signed_in(mail_db, credentials, &config)
        .await
        .map_err(jmap_sign_in_failure)
}

/// Why the calendars of a JMAP server could not sign in: the account's mail
/// asks for the password again. A mailbox that is no longer shared needs
/// none, and leaves this device with its calendars.
fn jmap_sign_in_failure(error: CoreError) -> CoreError {
    match error {
        CoreError::Auth(reason) if reason == crate::jmap::client::NO_LONGER_SHARED => {
            CoreError::Jmap(reason)
        }
        CoreError::Auth(_) => CoreError::NeedsReauth,
        error => error,
    }
}

/// Requests of a saved CalDAV connection, whose password goes to its server
/// and to the home set discovery found there.
fn password_transport(cfg: &ConnectionConfig, password: String) -> Result<HttpTransport> {
    let transport = HttpTransport::new(
        Owner::Account(cfg.account_id),
        DavAuth::Basic(cfg.username.clone(), password),
        &cfg.base_url,
    )?;
    Ok(transport.with_home_set(cfg.home_set_url.as_deref().unwrap_or_default()))
}

/// A CalDAV connection's app password. One saved before an account could
/// sync several servers still sits under the account; the first read moves
/// it to the connection's own entry.
pub async fn connection_password(
    db: &Db,
    store: CredentialStoreHandle,
    cfg: &ConnectionConfig,
) -> Result<String> {
    move_secret(db, store.clone(), cfg.id, cfg.account_id).await?;
    credentials::load_async(store, cfg.account_id, Slot::CaldavPassword(cfg.id)).await
}

/// Re-file a connection's password from its account's pre-connection
/// keyring entry, when it still waits there. Safe to interrupt: the new
/// entry is written before the old one is deleted, and the pending mark
/// goes last.
pub async fn move_secret(
    db: &Db,
    store: CredentialStoreHandle,
    connection_id: i64,
    account_id: i64,
) -> Result<()> {
    let pending = db
        .read(move |conn| repo::caldav::secret_move_pending(conn, connection_id))
        .await?;
    if !pending {
        return Ok(());
    }
    match credentials::load_async(store.clone(), account_id, Slot::AccountCaldavPassword).await {
        Ok(password) if !password.is_empty() => {
            credentials::store_async(
                store.clone(),
                account_id,
                Slot::CaldavPassword(connection_id),
                password,
            )
            .await?;
            credentials::delete_async(store, account_id, Slot::AccountCaldavPassword).await?;
        }
        // Nothing saved: the connection asks for a new password.
        Ok(_) | Err(CoreError::Auth(_)) => {}
        Err(error) => return Err(error),
    }
    db.write(move |conn| repo::caldav::finish_secret_move(conn, connection_id))
        .await
}

/// Save a CalDAV connection's new app password. A password still waiting
/// under the account from before is now stale and goes.
pub async fn save_password(
    db: &Db,
    store: CredentialStoreHandle,
    connection_id: i64,
    account_id: i64,
    password: String,
) -> Result<()> {
    credentials::store_async(
        store.clone(),
        account_id,
        Slot::CaldavPassword(connection_id),
        password,
    )
    .await?;
    let pending = db
        .read(move |conn| repo::caldav::secret_move_pending(conn, connection_id))
        .await?;
    if pending {
        credentials::delete_async(store, account_id, Slot::AccountCaldavPassword).await?;
        db.write(move |conn| repo::caldav::finish_secret_move(conn, connection_id))
            .await?;
    }
    Ok(())
}

/// How a failed connection reads in account settings: stable codes for the
/// states the interface explains, the error text otherwise. A JMAP server
/// that doesn't send even one event at a time (see
/// [`crate::jmap::methods::Page`]) is "too_large", with the error text on
/// the line after the code, for the diagnostic under the explanation.
pub fn error_text(error: &CoreError) -> String {
    match error {
        CoreError::NeedsReauth
        | CoreError::Offline
        | CoreError::NotACalendar
        | CoreError::CalendarTooLarge
        | CoreError::CalendarBreaksOff
        | CoreError::CalendarNotSent { .. }
        | CoreError::NotPublic
        | CoreError::NoSecureConnection
        | CoreError::AlreadySubscribed
        | CoreError::NoStoredAddress => error.code().to_owned(),
        CoreError::Jmap(message)
            if crate::jmap::methods::failed_call(message)
                == Some(("CalendarEvent/get", "requestTooLarge")) =>
        {
            format!("too_large\n{error}")
        }
        _ => error.to_string(),
    }
}

struct Cycle<'a> {
    db: &'a Db,
    mail_db: &'a Db,
    bus: &'a EventBus,
    tokens: &'a TokenProvider,
    credentials: &'a CredentialStoreHandle,
    account_id: i64,
    metered: bool,
    in_front: bool,
}

/// Runs one cycle of the calendars of account 1.
#[cfg(test)]
pub(crate) async fn run_cycle(ctx: &crate::sync::engine::SyncCtx) {
    let cycle = Cycle {
        db: &ctx.calendar_db,
        mail_db: &ctx.db,
        bus: &ctx.bus,
        tokens: &ctx.tokens,
        credentials: &ctx.credentials,
        account_id: 1,
        metered: false,
        in_front: true,
    };
    let ran = cycle.run(&mut HashMap::new(), Check::Asked).await;
    ran.unwrap();
}

/// What the task remembers of a connection between cycles. The account's own
/// to a JMAP server stands for those to others' calendars there, which are
/// asked in its session.
#[derive(Default)]
struct Lists {
    /// When it tries again if its last cycle failed, or its server asked to
    /// wait.
    wait: ServerWait,
    /// The server `wait` is about: the user may enter another.
    server: String,
    /// When its calendar list was last refreshed, by [`listing::clock`].
    refreshed_at: Option<i64>,
    /// Of a CalDAV server's list (see [`super::listing`]).
    known: Known,
    /// Whether it has more to send than went in its last cycle.
    more: bool,
    /// What went since it had more than goes at once (see
    /// [`super::route::Routes::hold_back`]).
    sent: HashSet<(i64, bool)>,
    /// The connections to its server in the order of their next turns: those
    /// that the last cycle left out, then the ones it tried (see
    /// [`Cycle::sync_in_turn`]).
    turns: Vec<i64>,
}

impl Lists {
    /// Whether a cycle for `check` leaves the connection out.
    fn sits_out(&mut self, check: Check) -> bool {
        (check == Check::More && !self.more) || self.wait.sits_out(check)
    }
}

/// Whether the event of `action` is one of `held`, in a calendar its server
/// doesn't find now: the action waits until the calendar is back or gone.
fn is_held(held: &HashSet<i64>, action: &repo::actions::PendingAction) -> bool {
    action.payload["eventId"]
        .as_i64()
        .is_some_and(|event_id| held.contains(&event_id))
}

impl Cycle<'_> {
    /// Sync the connections `check` is for. True when another cycle is to
    /// follow at once: a connection is back, and changes waited for it.
    async fn run(&self, lists: &mut HashMap<i64, Lists>, check: Check) -> Result<bool> {
        let account_id = self.account_id;
        let (connections, others) = self
            .db
            .read(move |conn| {
                Ok((
                    repo::caldav::account_connections(conn, account_id)?,
                    repo::jmap_calendars::others(conn, account_id)?,
                ))
            })
            .await?;
        let enabled: Vec<ConnectionConfig> = connections
            .into_iter()
            .filter(|connection| connection.enabled)
            .collect();
        let (subscriptions, enabled): (Vec<_>, Vec<_>) = enabled
            .into_iter()
            .partition(|connection| connection.kind == CalendarConnectionKind::Subscription);
        self.read_subscriptions(&subscriptions, check).await?;
        lists.retain(|id, _| enabled.iter().any(|connection| connection.id == *id));
        for connection in &enabled {
            let list = lists.entry(connection.id).or_default();
            if list.server != connection.base_url {
                list.server.clone_from(&connection.base_url);
                list.wait = ServerWait::default();
            }
        }
        // Those whose server asked to wait sit out, and a cycle for those to
        // try again is for them alone.
        let (left_out, connections): (Vec<_>, Vec<_>) =
            enabled.into_iter().partition(|connection| {
                lists
                    .get_mut(&connection.id)
                    .is_some_and(|list| list.sits_out(check))
            });
        if connections.is_empty() {
            return Ok(false);
        }
        for connection in &connections {
            let list = lists.entry(connection.id).or_default();
            if !std::mem::take(&mut list.more) {
                list.sent.clear();
            }
        }
        // The changes of the others wait for a cycle that is for them too.
        let claims = !matches!(check, Check::Again | Check::More) || left_out.is_empty();
        let was_away: HashSet<i64> = lists
            .iter()
            .filter(|(_, list)| list.wait.again_at().is_some())
            .map(|(id, _)| *id)
            .collect();

        // Only claim an answer immediately before sending. An older answer
        // to the same meeting could fail while this batch is running.
        let now = now_ms();
        let (claimed, owed): (Vec<repo::actions::PendingAction>, bool) = self
            .db
            .write(move |conn| {
                let due = if claims {
                    repo::actions::due_calendar(conn, account_id, now, 50)?
                } else {
                    Vec::new()
                };
                let mut out = Vec::new();
                for a in due {
                    if a.kind == ANSWER_KIND || repo::actions::try_claim(conn, a.id)? {
                        out.push(a);
                    }
                }
                Ok((out, crate::calendar_mail::due(conn, account_id)?))
            })
            .await?;
        // Calendar mail owed since the app last ran, or to try again, goes
        // now (see `crate::calendar_mail`).
        if owed {
            self.bus.emit(CoreEvent::CalendarMailOwed);
        }
        let (answers, claimed): (Vec<_>, Vec<_>) = claimed
            .into_iter()
            .partition(|action| action.kind == ANSWER_KIND);
        let (reminders, claimed): (Vec<_>, Vec<_>) = claimed
            .into_iter()
            .partition(|action| action.kind == REMINDERS_KIND);
        let (acknowledgements, claimed): (Vec<_>, Vec<_>) = claimed
            .into_iter()
            .partition(|action| action.kind == ACKNOWLEDGE_KIND);
        let (mut occurrences, claimed): (Vec<_>, Vec<_>) = claimed
            .into_iter()
            .partition(|action| action.kind == OCCURRENCE_KIND);
        // In the order they were made, whatever the clock said then.
        occurrences.sort_by_key(|action| action.id);
        let claimed: Vec<(i64, i64)> = claimed
            .into_iter()
            .map(|action| (action.id, action.attempts))
            .collect();

        let (self_email, default_reminders, own) = self
            .mail_db
            .read(move |conn| {
                Ok((
                    repo::accounts::get(conn, account_id)?.map(|a| a.email),
                    crate::event_reminders::default_minutes(&repo::settings::get(conn)?),
                    repo::sender_identities::own_addresses(conn, account_id)?,
                ))
            })
            .await?;
        let self_email = self_email.unwrap_or_default();

        // A connection that cannot sign in records why and sits this cycle
        // out; the others go ahead. Settings shows each connection's state,
        // so a change to one is announced like a calendar change.
        let mut failure =
            (!left_out.is_empty()).then(|| Outcome::of::<()>(&Err(CoreError::Offline)));
        let mut states_changed = false;
        let jmap = OnceCell::new();
        // The connection that stands for all those on its server.
        let own_on_jmap = connections
            .iter()
            .find(|cfg| cfg.kind == CalendarConnectionKind::Jmap)
            .map(|cfg| cfg.id);
        let first_of = |cfg: &ConnectionConfig| match cfg.kind {
            CalendarConnectionKind::Jmap => own_on_jmap.unwrap_or(cfg.id),
            _ => cfg.id,
        };
        let mut sessions = Vec::new();
        for cfg in connections {
            let signed_in = sign_in(
                self.db,
                self.mail_db,
                self.tokens,
                self.credentials,
                &cfg,
                &jmap,
            );
            match signed_in.await {
                Ok(session) => sessions.push((cfg, session)),
                Err(error) => {
                    tracing::warn!(
                        connection_id = cfg.id,
                        %error,
                        "calendar connection cannot sign in"
                    );
                    let said = error_text(&error);
                    let failed = Err::<(), _>(error);
                    lists.entry(cfg.id).or_default().wait.tried(&failed);
                    failure = Outcome::worse(failure, Outcome::of(&failed));
                    states_changed |= self.record(cfg.id, Some(said)).await?;
                }
            }
        }
        // Others' calendars on the account's JMAP server sync in the session
        // of its own, which says why when it can't sign in. Those of someone
        // who no longer shares them go once the mail next syncs (see
        // `crate::jmap::calendars::offer_others`).
        if let (Some(client), Some(own)) = (jmap.get(), own_on_jmap) {
            let turns = &lists.entry(own).or_default().turns;
            let mut theirs: Vec<_> = others.iter().filter(|theirs| theirs.enabled).collect();
            theirs.sort_by_cached_key(|theirs| turns.iter().position(|id| *id == theirs.id));
            sessions.extend(theirs.into_iter().filter_map(|theirs| {
                let place = Place::theirs(client, &theirs.remote_account_id)?;
                Some((theirs.config(), Session::Jmap { place }))
            }));
        }

        let mut waits = HashSet::new();
        for (cfg, session) in &sessions {
            let first = first_of(cfg);
            if waits.contains(&first) {
                continue;
            }
            if let Err(error) = self.refresh_scheduling(cfg, session).await {
                tracing::warn!(connection_id = cfg.id, %error, "calendar connection failed");
                let said = error_text(&error);
                let failed = Err::<(), _>(error);
                lists.entry(first).or_default().wait.tried(&failed);
                failure = Outcome::worse(failure, Outcome::of(&failed));
                states_changed |= self.record(cfg.id, Some(said)).await?;
                waits.insert(first);
            }
        }
        sessions.retain(|(cfg, _)| !waits.contains(&first_of(cfg)));
        // Answers go before the pull, which then brings the answered copies.
        let held = self.held(lists.values()).await?;
        for action in &answers {
            let id = action.id;
            if !self
                .db
                .write(move |conn| repo::actions::try_claim(conn, id))
                .await?
            {
                continue;
            }
            let outcome = if is_held(&held, action) {
                Err(CoreError::Offline)
            } else {
                self.answer(&sessions, action).await
            };
            if let Err(error) = &outcome {
                tracing::warn!(
                    action_id = action.id,
                    %error,
                    "answer to an invitation failed"
                );
            }
            // Commit success or the next retry before considering a later
            // answer to this series. No database lock spans a network call.
            let outcome = Outcome::of(&outcome);
            // Waiting for a connection or credentials on the first attempt
            // leaves the answer pending. No new calendar state to announce.
            states_changed |= action.attempts > 0 || !matches!(outcome, Outcome::Waiting(_));
            settle(self.db, vec![(id, action.attempts, outcome)]).await?;
        }

        // One snapshot routes every pending change to exactly one connection.
        let mut routes = self
            .db
            .read(move |conn| super::route::pending(conn, account_id, &default_reminders, &own))
            .await?;
        if !routes.discard.is_empty() {
            let discard = std::mem::take(&mut routes.discard);
            self.db
                .write(move |conn| {
                    for event_id in &discard {
                        repo::calendar::deleted_on_server(conn, *event_id)?;
                    }
                    Ok(())
                })
                .await?;
        }

        let mut held_back = HashSet::new();
        for (cfg, _) in &sessions {
            if let Some(list) = lists.get_mut(&cfg.id)
                && routes.hold_back(cfg.id, &mut list.sent)
            {
                held_back.insert(cfg.id);
            }
        }

        let work: Vec<(ConnectionConfig, Session<'_>, Vec<PendingPush>)> = sessions
            .into_iter()
            .map(|(cfg, session)| {
                let pushes = routes.pushes.remove(&cfg.id).unwrap_or_default();
                (cfg, session, pushes)
            })
            .collect();
        // Those on the account's JMAP server take turns, its own first.
        let (on_jmap, elsewhere): (Vec<_>, Vec<_>) = work
            .iter()
            .partition(|(_, session, _)| matches!(session, Session::Jmap { .. }));
        let turns: Vec<Vec<_>> = std::iter::once(on_jmap)
            .chain(elsewhere.into_iter().map(|connection| vec![connection]))
            .filter(|turn| !turn.is_empty())
            .collect();
        let mut listed: Vec<Lists> = turns
            .iter()
            .map(|turn| lists.remove(&turn[0].0.id).unwrap_or_default())
            .collect();
        let refreshing = listing::clock();
        let outcomes =
            futures::future::join_all(turns.iter().zip(&mut listed).map(|(turn, list)| {
                if check == Check::Asked {
                    list.known.asked();
                }
                // Neither says in its events that a calendar has another name
                // or color.
                let wanted = check == Check::Asked
                    && matches!(
                        turn[0].0.kind,
                        CalendarConnectionKind::Google | CalendarConnectionKind::Microsoft
                    );
                let refresh = wanted
                    || list
                        .refreshed_at
                        .is_none_or(|at| refreshing - at >= COLLECTION_REFRESH_SECS * 1_000);
                if refresh {
                    // Until the list is here, every check asks for it.
                    list.refreshed_at = None;
                }
                self.sync_in_turn(turn, &self_email, refresh, &mut list.known)
            }))
            .await;
        lists.extend(turns.iter().map(|turn| turn[0].0.id).zip(listed));
        let held = self.held(lists.values()).await?;

        let mut returned = false;
        for (turn, outcomes) in turns.iter().zip(&outcomes) {
            let id = turn[0].0.id;
            let list = lists.entry(id).or_default();
            let (tried, left_out) = turn.split_at(outcomes.len());
            let next = left_out.iter().chain(tried);
            list.turns = next.map(|(cfg, ..)| cfg.id).collect();
            let failures = outcomes.iter().filter_map(|(_, outcome)| match outcome {
                Ok((synced, _)) => synced.stopped.as_ref(),
                Err(error) => Some(error),
            });
            list.wait.tried_with(failures);
            let synced = outcomes.iter().any(|(_, outcome)| outcome.is_ok());
            returned |= synced && was_away.contains(&id) && list.wait.again_at().is_none();
        }
        let mut changed = false;
        let mut new_events = Vec::new();
        for (cfg, outcome) in outcomes.into_iter().flatten() {
            match outcome {
                Ok((synced, refreshed_list)) => {
                    if synced.stopped.is_some() {
                        held_back.remove(&cfg.id);
                    }
                    if refreshed_list && let Some(list) = lists.get_mut(&cfg.id) {
                        list.refreshed_at = Some(refreshing);
                    }
                    changed |= synced.changed;
                    let remaining =
                        super::sync::MAX_NEW_EVENT_NOTIFICATIONS.saturating_sub(new_events.len());
                    new_events.extend(synced.new_events.into_iter().take(remaining));
                    states_changed |= self.record(cfg.id, synced.calendar_error).await?;
                }
                Err(error) => {
                    held_back.remove(&cfg.id);
                    tracing::warn!(connection_id = cfg.id, %error, "calendar connection failed");
                    let said = error_text(&error);
                    failure = Outcome::worse(failure, Outcome::of::<()>(&Err(error)));
                    states_changed |= self.record(cfg.id, Some(said)).await?;
                }
            }
        }

        // The pull brought the servers' newest copies. Dates they no longer
        // have are kept apart, and the other occurrence changes still to go up
        // stay in them here, the ones that wait too.
        changed |= super::gone_dates::keep(self.db, self.bus, account_id).await?;
        changed |= self
            .db
            .write(move |conn| keep_waiting_occurrences(conn, account_id))
            .await?;

        // Occurrences changed on their own go after the pull, over the
        // newest copies, and after the pushes, whose copies carry the
        // changes made before them. Some are in a conflict copy by now.
        let ids: Vec<i64> = occurrences.iter().map(|action| action.id).collect();
        let settled = self
            .db
            .read(move |conn| {
                let mut settled = HashSet::new();
                for id in ids {
                    if repo::actions::get(conn, id)?.is_none_or(|action| action.state == "done") {
                        settled.insert(id);
                    }
                }
                Ok(settled)
            })
            .await?;
        let mut changed_occurrences = Vec::new();
        for action in &occurrences {
            if settled.contains(&action.id) {
                continue;
            }
            // One changed again since goes with that change, in its turn or
            // in the next cycle.
            let id = action.id;
            let folded = self.db.write(move |conn| {
                let tx = conn.transaction()?;
                let folded = fold_into_later(&tx, id)?;
                tx.commit()?;
                Ok(folded)
            });
            if folded.await? {
                continue;
            }
            let outcome = if is_held(&held, action) {
                Err(CoreError::Offline)
            } else {
                self.change_occurrence(&work, action).await
            };
            if let Err(error) = &outcome {
                tracing::warn!(
                    action_id = action.id,
                    %error,
                    "change to an occurrence failed"
                );
            }
            changed |= outcome.as_ref().is_ok_and(|&changed| changed);
            changed_occurrences.push((action.id, action.attempts, Outcome::of(&outcome)));
        }
        changed |= settle(self.db, changed_occurrences).await?;

        // Reminders go after the pushes, which put new events on the server
        // with the reminders they have, so most find nothing left to do.
        let mut reminded = Vec::new();
        for action in &reminders {
            let outcome = if is_held(&held, action) {
                Err(CoreError::Offline)
            } else {
                self.remind(&work, action).await
            };
            if let Err(error) = &outcome {
                tracing::warn!(
                    action_id = action.id,
                    %error,
                    "reminders of an event failed"
                );
            }
            changed |= outcome.as_ref().is_ok_and(|&reminded| reminded);
            reminded.push((action.id, action.attempts, Outcome::of(&outcome)));
        }
        settle(self.db, reminded).await?;

        // Dismissals and snoozes go last, over the copies the pull and the
        // reminders left.
        let mut access = HashMap::new();
        let mut owned = HashMap::new();
        let mut acknowledged = Vec::new();
        for action in &acknowledgements {
            let outcome = if is_held(&held, action) {
                Err(CoreError::Offline)
            } else {
                self.acknowledge(&work, action, &self_email, &mut access, &mut owned)
                    .await
            };
            if let Err(error) = &outcome {
                tracing::warn!(
                    action_id = action.id,
                    %error,
                    "dismissal of a reminder failed"
                );
            }
            changed |= outcome.as_ref().is_ok_and(|&told| told);
            acknowledged.push((action.id, action.attempts, Outcome::of(&outcome)));
        }
        settle(self.db, acknowledged).await?;

        // Then the reminders here follow those Outlook dismissed or snoozed
        // elsewhere, which the pull doesn't bring.
        let outlook: Vec<(i64, &str)> = work
            .iter()
            .filter_map(|(cfg, session, _)| match session {
                Session::Graph { token } => Some((cfg.id, token.as_str())),
                Session::Dav { .. } | Session::Jmap { .. } | Session::Exchange { .. } => None,
            })
            .collect();
        if !outlook.is_empty() {
            match crate::graphcal::follow_reminders(self.db, &outlook, account_id, &mut owned).await
            {
                Ok(true) => self.bus.emit(CoreEvent::RemindersChanged),
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "reminders could not follow Outlook"),
            }
        }

        // A change sent after the pull may have been told to wait as well.
        for (cfg, session, _) in &work {
            let Some(list) = lists.get_mut(&cfg.id) else {
                continue;
            };
            if let Session::Dav { transport, .. } = session
                && let Some(wait) = transport.asked_to_wait()
                && !list.wait.is_named()
            {
                list.wait.tried::<()>(&Err(wait));
            }
            list.more = held_back.contains(&cfg.id) && list.wait.again_at().is_none();
        }

        if changed || states_changed {
            self.bus.emit(CoreEvent::CalendarUpdated { account_id });
        }
        if !new_events.is_empty() {
            self.bus.emit(CoreEvent::CalendarEventsAdded {
                account_id,
                events: new_events,
            });
        }

        let nudges = claimed
            .into_iter()
            .map(|(id, attempts)| (id, attempts, failure.clone().unwrap_or(Outcome::Done)))
            .collect();
        settle(self.db, nudges).await?;
        self.db
            .write(move |conn| {
                gc_finished_actions(conn, now_ms() - repo::actions::KEEP_FINISHED_MS)?;
                if !returned {
                    return Ok(false);
                }
                // What waited for a connection that is back goes at once.
                let now = now_ms();
                let offline = CoreError::Offline.to_string();
                repo::actions::expedite_offline_calendar(conn, account_id, &offline, now)?;
                Ok(!repo::actions::due_calendar(conn, account_id, now, 1)?.is_empty())
            })
            .await
    }

    /// Read the files of the calendar subscriptions that are due, a few at a
    /// time.
    async fn read_subscriptions(
        &self,
        subscriptions: &[ConnectionConfig],
        check: Check,
    ) -> Result<()> {
        let (db, credentials) = (self.db, self.credentials);
        let returned = check == Check::Returned;
        let reads: Vec<_> = subscriptions
            .iter()
            .map(|subscription| {
                crate::calendar_subscriptions::sync(db, credentials, subscription.id, returned)
            })
            .collect();
        let outcomes: Vec<_> = futures::stream::iter(reads)
            .buffered(SUBSCRIPTIONS_AT_ONCE)
            .collect()
            .await;
        let mut changed = false;
        for (subscription, outcome) in subscriptions.iter().zip(outcomes) {
            let problem = match outcome {
                // Not due yet, so what went wrong the last time stays.
                Ok(None) => continue,
                Ok(Some(events_changed)) => {
                    changed |= events_changed;
                    None
                }
                Err(error) => {
                    tracing::warn!(
                        connection_id = subscription.id,
                        %error,
                        "calendar subscription failed"
                    );
                    Some(error_text(&error))
                }
            };
            changed |= self.record(subscription.id, problem).await?;
        }
        if changed {
            self.bus.emit(CoreEvent::CalendarUpdated {
                account_id: self.account_id,
            });
        }
        Ok(())
    }

    /// The events in calendars that their server didn't find when last asked.
    async fn held(&self, lists: impl Iterator<Item = &Lists>) -> Result<HashSet<i64>> {
        let away: Vec<i64> = lists.flat_map(|list| list.known.away()).collect();
        if away.is_empty() {
            return Ok(HashSet::new());
        }
        self.db
            .read(move |conn| repo::caldav::events_in(conn, &away))
            .await
    }

    /// Ask a CalDAV server whether it schedules for the account, when that
    /// is unknown or a day old ([`super::discovery::scheduling`]), and a
    /// JMAP server the addresses it schedules for when asked
    /// ([`crate::jmap::calendars::scheduling`]). Answers to invitations in
    /// its calendars go by mail until it says so, and so do the invitations
    /// of meetings made there. Only a server that asks to wait is a failure.
    async fn refresh_scheduling(
        &self,
        cfg: &ConnectionConfig,
        session: &Session<'_>,
    ) -> Result<()> {
        if !matches!(
            session,
            Session::Dav {
                google_token: None,
                ..
            } | Session::Jmap { .. }
        ) {
            return Ok(());
        }
        let connection_id = cfg.id;
        let known = self
            .db
            .read(move |conn| {
                Ok((
                    repo::caldav::scheduling(conn, connection_id)?,
                    repo::caldav::connection_calendars(conn, connection_id)?,
                ))
            })
            .await;
        let Ok((known, calendars)) = known else {
            return Ok(());
        };
        let fresh =
            known.is_some_and(|(_, checked_at)| now_ms() - checked_at < SCHEDULING_REFRESH_MS);
        if fresh {
            return Ok(());
        }
        let scheduling = match session {
            Session::Jmap { place } => crate::jmap::calendars::scheduling(place).await,
            Session::Dav { transport, .. } => {
                let Some(calendar) = calendars.first() else {
                    return Ok(());
                };
                super::discovery::scheduling(transport, &calendar.url, cfg.principal_url.as_deref())
                    .await
            }
            Session::Graph { .. } | Session::Exchange { .. } => return Ok(()),
        };
        match scheduling {
            Ok(scheduling) => {
                // Not if the user changed whom the connection signs in as
                // meanwhile: its next sync asks again.
                let asked = cfg.clone();
                let stored = self
                    .db
                    .write(move |conn| {
                        repo::caldav::set_scheduling(conn, &asked, &scheduling, now_ms())
                    })
                    .await;
                if let Err(error) = stored {
                    tracing::warn!(
                        connection_id,
                        %error,
                        "storing whether a calendar connection schedules failed"
                    );
                }
            }
            Err(error @ CoreError::RateLimited { .. }) => return Err(error),
            Err(error) => tracing::debug!(
                connection_id,
                %error,
                "calendar connection did not say whether it schedules"
            ),
        }
        Ok(())
    }

    /// Carry out a queued answer to an invitation through the server that
    /// holds its event. An event no longer there has nothing to answer.
    async fn answer(
        &self,
        sessions: &[(ConnectionConfig, Session<'_>)],
        action: &repo::actions::PendingAction,
    ) -> Result<()> {
        let mut answer: QueuedAnswer = serde_json::from_value(action.payload.clone())?;
        let (event_id, held_in) = (answer.event_id, answer.calendar_id);
        let occurrence = answer.ends_without();
        let (row, calendar, deleted_here) = self
            .db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, event_id)?;
                let calendar = match held_in.or(row.as_ref().and_then(|row| row.event.calendar_id))
                {
                    Some(id) => repo::caldav::get_calendar(conn, id)?,
                    None => None,
                };
                let deleted_here = match occurrence {
                    Some(occurrence) => {
                        repo::actions::occurrence_deleted_here(conn, event_id, occurrence)?
                    }
                    None => false,
                };
                Ok((row, calendar, deleted_here))
            })
            .await?;
        // Its organizer didn't take it out then.
        answer.absent |= deleted_here;
        let (Some(row), Some(calendar)) = (row, calendar) else {
            return Ok(());
        };
        if row.deleted {
            return Ok(());
        }
        let Some((_, session)) = sessions
            .iter()
            .find(|(cfg, _)| cfg.id == calendar.connection_id)
        else {
            // Its calendar didn't sign in, and the cycle recorded why: the
            // answer waits for it (see `Outcome::Waiting`).
            return Err(CoreError::Offline);
        };
        let comment = answer.comment.as_deref();
        match session {
            Session::Graph { token } => {
                let meeting = answer.meeting.as_deref().or(row.caldav_href.as_deref());
                let meeting = meeting.ok_or_else(|| {
                    CoreError::Other("the meeting isn't in the Outlook calendar yet".into())
                })?;
                let meeting = match answer.occurrence {
                    Some(original) => {
                        let moved_to = row
                            .ical_raw
                            .as_deref()
                            .and_then(|raw| crate::calendar::occurrence_start(raw, original))
                            .unwrap_or(original);
                        crate::graph::occurrence_id(
                            Owner::Account(self.account_id),
                            token,
                            meeting,
                            original,
                            moved_to,
                            row.event.all_day,
                        )
                        .await?
                        .ok_or_else(|| {
                            CoreError::Other(
                                "the Outlook calendar doesn't have this occurrence".into(),
                            )
                        })?
                    }
                    None => meeting.to_owned(),
                };
                crate::graph::answer_event(
                    Owner::Account(self.account_id),
                    token,
                    &meeting,
                    &answer.partstat,
                    comment,
                    answer.notify,
                )
                .await
            }
            Session::Dav {
                google_token: Some(token),
                ..
            } => {
                let calendar_id = super::google_calendar_id(&calendar.url)
                    .ok_or_else(|| CoreError::Other("not a Google calendar".into()))?;
                let owner = Owner::Account(self.account_id);
                let copy =
                    crate::googlecal::find_meeting(owner, token, &calendar_id, &row.ical_uid)
                        .await?
                        .ok_or_else(|| {
                            CoreError::CalDav("Google Calendar doesn't have this meeting".into())
                        })?;
                let copy = match answer.occurrence {
                    Some(original) => crate::googlecal::find_occurrence(
                        owner,
                        token,
                        &calendar_id,
                        &copy,
                        original,
                        row.event.all_day,
                    )
                    .await?
                    .ok_or_else(|| {
                        CoreError::CalDav("Google Calendar doesn't have this occurrence".into())
                    })?,
                    None => copy,
                };
                crate::googlecal::answer_meeting(
                    owner,
                    token,
                    &calendar_id,
                    &copy,
                    &answer.attendee,
                    &answer.partstat,
                    comment,
                    answer.notify,
                )
                .await
            }
            Session::Jmap { place } => {
                let given = crate::jmap::calendars::answer(
                    self.db,
                    self.bus,
                    place,
                    calendar.connection_id,
                    &row,
                    &answer,
                )
                .await?;
                if !given {
                    self.tell_of_answer(&row, &answer);
                }
                Ok(())
            }
            // Its calendars only read for now, so answers go by mail (see
            // `crate::AnswerRoute`).
            Session::Exchange { .. } => Err(CoreError::Other(
                "Exchange calendars can't take answers here yet".into(),
            )),
            Session::Dav {
                transport,
                google_token: None,
            } => {
                if let Some(original) = answer.ends_without()
                    && super::push::occurrence_gone(transport, &row, &calendar, original).await?
                {
                    self.tell_of_answer(&row, &answer);
                    return Ok(());
                }
                super::push::put_partstat(
                    self.db,
                    transport,
                    &row,
                    &calendar,
                    &answer.attendee,
                    &answer.partstat,
                    answer.occurrence,
                )
                .await
            }
        }
    }

    /// Tell that `answer`, to a date of `row`, wasn't saved, as its series no
    /// longer has that date. Not where the organizer has it by mail.
    fn tell_of_answer(&self, row: &repo::calendar::SyncRow, answer: &QueuedAnswer) {
        tracing::warn!(
            event_id = row.event.id,
            "the date answered is no longer in its series"
        );
        if answer.mailed {
            return;
        }
        self.bus.emit(CoreEvent::AnsweredDateGone {
            event_id: row.event.id,
            summary: row.event.summary.clone(),
        });
    }

    /// Give an event's calendar server the reminders chosen for it, when
    /// they still wait: Outlook keeps one, through Graph; Google's own API
    /// sets them on the user's copy, even of a meeting someone else
    /// organizes; another CalDAV server gets the copy with its alarms
    /// changed; a JMAP server keeps them for the user alone (see
    /// [`crate::jmap::calendars::remind`]). Whether there were any to give.
    async fn remind(
        &self,
        work: &[(ConnectionConfig, Session<'_>, Vec<PendingPush>)],
        action: &repo::actions::PendingAction,
    ) -> Result<bool> {
        let queued: QueuedReminders = serde_json::from_value(action.payload.clone())?;
        let event_id = queued.event_id;
        let (row, calendar, series) = self
            .db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, event_id)?;
                let calendar = match row.as_ref().and_then(|row| row.event.calendar_id) {
                    Some(id) => repo::caldav::get_calendar(conn, id)?,
                    None => None,
                };
                Ok((
                    row,
                    calendar,
                    repo::calendar::series_master_of(conn, event_id)?,
                ))
            })
            .await?;
        let (Some(row), Some(calendar)) = (row, calendar) else {
            return Ok(false);
        };
        let Some(minutes) = row.chosen_reminders.clone().filter(|_| !row.deleted) else {
            return Ok(false);
        };
        // A new event takes the choice along when it first goes up, which
        // leaves nothing to do here (see `PendingPush::carried_choice`).
        let Some(href) = row.caldav_href.as_deref() else {
            return Ok(false);
        };
        let Some((_, session, _)) = work
            .iter()
            .find(|(cfg, _, _)| cfg.id == calendar.connection_id)
        else {
            // Its calendar didn't sign in, and the cycle recorded why: the
            // choice waits for it (see `Outcome::Waiting`).
            return Err(CoreError::Offline);
        };
        let owner = Owner::Account(self.account_id);
        match session {
            Session::Graph { token } => {
                // A series' reminder is its master's.
                let target = series.as_deref().unwrap_or(href);
                crate::graph::set_event_reminder(owner, token, target, minutes.first().copied())
                    .await?;
            }
            Session::Dav {
                transport,
                google_token: Some(token),
            } => {
                let calendar_id = super::google_calendar_id(&calendar.url)
                    .ok_or_else(|| CoreError::Other("not a Google calendar".into()))?;
                let copy =
                    crate::googlecal::find_meeting(owner, token, &calendar_id, &row.ical_uid)
                        .await?
                        .ok_or_else(|| {
                            CoreError::CalDav("Google Calendar doesn't have this event".into())
                        })?;
                crate::googlecal::set_reminders(owner, token, &calendar_id, &copy, &minutes)
                    .await?;
                super::push::reread_copy(self.db, transport, &row, &calendar).await?;
            }
            Session::Dav {
                transport,
                google_token: None,
            } => {
                super::push::put_reminders(self.db, transport, &row, &calendar, &minutes).await?;
            }
            Session::Jmap { place } => {
                let connection_id = calendar.connection_id;
                if !crate::jmap::calendars::remind(
                    self.db,
                    self.bus,
                    place,
                    connection_id,
                    &row,
                    &minutes,
                )
                .await?
                {
                    return Ok(false);
                }
            }
            // Its calendars only read for now.
            Session::Exchange { .. } => return Ok(false),
        }
        let outlook = matches!(session, Session::Graph { .. });
        self.db
            .write(move |conn| {
                repo::event_reminders::chosen_reached_server(conn, event_id, &minutes, outlook)
            })
            .await?;
        Ok(true)
    }

    /// Tell an event's calendar server that a reminder of it was dismissed
    /// or snoozed here, for the user's other devices, where the server
    /// keeps that for the user alone: Outlook through Graph (see
    /// [`crate::graphcal::tell_reminder`]), another CalDAV server in the
    /// event's copy (see [`super::push::acknowledge`]), a JMAP server in
    /// the user's own alerts of it (see
    /// [`crate::jmap::calendars::acknowledge`]). Google keeps reminders
    /// apart from CalDAV and turns such changes down, so dismissals stay on
    /// each device there. Whether its copy changed.
    async fn acknowledge(
        &self,
        work: &[(ConnectionConfig, Session<'_>, Vec<PendingPush>)],
        action: &repo::actions::PendingAction,
        self_email: &str,
        access: &mut HashMap<i64, super::discovery::Access>,
        owned: &mut HashMap<i64, bool>,
    ) -> Result<bool> {
        let queued: QueuedAcknowledgement = serde_json::from_value(action.payload.clone())?;
        let event_id = queued.event_id;
        let (row, calendar) = self
            .db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, event_id)?;
                let calendar = match row.as_ref().and_then(|row| row.event.calendar_id) {
                    Some(id) => repo::caldav::get_calendar(conn, id)?,
                    None => None,
                };
                Ok((row, calendar))
            })
            .await?;
        let (Some(row), Some(calendar)) = (row, calendar) else {
            return Ok(false);
        };
        if row.deleted || row.caldav_href.is_none() {
            return Ok(false);
        }
        let Some((cfg, session, _)) = work
            .iter()
            .find(|(cfg, _, _)| cfg.id == calendar.connection_id)
        else {
            // Its calendar didn't sign in, and the cycle recorded why: the
            // dismissal waits for it (see `Outcome::Waiting`).
            return Err(CoreError::Offline);
        };
        // A JMAP server keeps reminders for each user (draft section 5.4),
        // also in a calendar the user may only read otherwise.
        if let Session::Jmap { place } = session {
            return crate::jmap::calendars::acknowledge(
                self.db, self.bus, place, cfg.id, &row, &queued,
            )
            .await;
        }
        if calendar.read_only {
            return Ok(false);
        }
        let transport = match session {
            Session::Graph { token } => {
                crate::graphcal::tell_reminder(
                    self.db,
                    token,
                    self.account_id,
                    &row,
                    &calendar,
                    &queued,
                    owned,
                )
                .await?;
                return Ok(false);
            }
            Session::Dav {
                google_token: Some(_),
                ..
            }
            | Session::Jmap { .. }
            | Session::Exchange { .. } => return Ok(false),
            Session::Dav {
                transport,
                google_token: None,
            } => transport,
        };
        let ack = crate::calendar::edit::Acknowledgement {
            occurrence: (queued.occurrence != 0).then_some(queued.occurrence),
            at: queued.at,
            until: queued.until,
        };
        let connection_id = cfg.id;
        let scheduling = self
            .db
            .read(move |conn| repo::caldav::scheduling(conn, connection_id))
            .await?;
        let organizes_for_others = super::push::organizes_for_others(
            &row.event,
            self_email,
            scheduling.as_ref().map(|(scheduling, _)| scheduling),
        );
        super::push::acknowledge(
            self.db,
            transport,
            &row,
            &calendar,
            cfg.principal_url.as_deref(),
            organizes_for_others,
            access,
            &ack,
        )
        .await
    }

    /// Give the calendar server one changed/deleted occurrence. Graph resolves
    /// the stable original start to a real instance, including after create.
    async fn change_occurrence(
        &self,
        work: &[(ConnectionConfig, Session<'_>, Vec<PendingPush>)],
        action: &repo::actions::PendingAction,
    ) -> Result<bool> {
        let id = action.id;
        // Its series may have been moved here since the change was claimed,
        // and the change with it.
        let now = self
            .db
            .read(move |conn| repo::actions::get(conn, id))
            .await?;
        let payload = now.map_or_else(|| action.payload.clone(), |now| now.payload);
        let queued: QueuedOccurrence = serde_json::from_value(payload)?;
        let event_id = queued.event_id;
        let (row, calendar) = self
            .db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, event_id)?;
                let calendar = match row.as_ref().and_then(|row| row.event.calendar_id) {
                    Some(id) => repo::caldav::get_calendar(conn, id)?,
                    None => None,
                };
                Ok((row, calendar))
            })
            .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        if row.deleted {
            return Ok(false);
        }
        let calendar = calendar.ok_or(CoreError::Offline)?;
        let outcome = async {
            // A JMAP calendar tells more of what the user may change in it (see
            // [`crate::jmap::calendars::change_occurrence`]).
            if calendar.read_only && calendar.kind != CalendarConnectionKind::Jmap {
                return Err(CoreError::Other(
                    "the occurrence's calendar is read-only".into(),
                ));
            }
            // A failed/not-yet-routed create must not silently consume the action.
            // In Graph, create sends only the master, not these overrides.
            if row.caldav_href.is_none() {
                return Err(CoreError::Offline);
            }
            let Some((_, session, _)) = work
                .iter()
                .find(|(cfg, _, _)| cfg.id == calendar.connection_id)
            else {
                // Its calendar didn't sign in, and the cycle recorded why: the
                // change waits for it (see `Outcome::Waiting`).
                return Err(CoreError::Offline);
            };
            match session {
                Session::Dav { transport, .. } => {
                    super::push::put_occurrence(self.db, transport, &row, &calendar, &queued).await
                }
                Session::Graph { token } => {
                    crate::graphcal::change_occurrence(
                        self.db,
                        token,
                        self.account_id,
                        &row,
                        &queued,
                    )
                    .await
                }
                Session::Jmap { place } => {
                    crate::jmap::calendars::change_occurrence(
                        self.db,
                        self.bus,
                        place,
                        calendar.connection_id,
                        &row,
                        &queued,
                    )
                    .await
                }
                Session::Exchange { .. } => Err(CoreError::Other(
                    "the occurrence's calendar is read-only".into(),
                )),
            }
        }
        .await;
        // Offline includes newly created instances still materializing. That
        // waits silently; actual rejections belong in the existing settings
        // error state as well as the retained action's retry details. So does a
        // series gone meanwhile, until the pulls should have found that out.
        let quiet = match &outcome {
            Err(CoreError::Offline) => true,
            Err(CoreError::Other(why)) => {
                why == super::gone_dates::SERIES_GONE && action.attempts + 1 < MAX_ATTEMPTS
            }
            _ => false,
        };
        if let Err(error) = &outcome
            && !quiet
            && self
                .record(calendar.connection_id, Some(error_text(error)))
                .await?
        {
            self.bus.emit(CoreEvent::CalendarUpdated {
                account_id: self.account_id,
            });
        }
        outcome
    }

    /// Syncs the connections of `turn`, all to one server, one after another,
    /// the account's own first: a server takes only so many requests of a
    /// user at once (RFC 8620 section 2, `maxConcurrentRequests`), and refuses
    /// any over that, also of the account's mail. Once it asks to wait, or two
    /// in a row don't reach it, those left wait for the next cycle, where they
    /// come right after the account's own.
    async fn sync_in_turn<'a>(
        &self,
        turn: &[&'a (ConnectionConfig, Session<'_>, Vec<PendingPush>)],
        self_email: &str,
        refresh_list: bool,
        known: &mut Known,
    ) -> Vec<(&'a ConnectionConfig, Result<(Synced, bool)>)> {
        let mut outcomes = Vec::with_capacity(turn.len());
        let mut unreached = 0;
        for (cfg, session, pushes) in turn {
            let outcome = self
                .sync_connection(cfg, session, pushes, self_email, refresh_list, known)
                .await;
            // What came shows now, not once the others' calendars are done.
            if outcomes.len() + 1 < turn.len()
                && outcome.as_ref().is_ok_and(|(synced, _)| synced.changed)
            {
                let account_id = self.account_id;
                self.bus.emit(CoreEvent::CalendarUpdated { account_id });
            }
            unreached = match &outcome {
                Err(error) if is_unreached(error) => unreached + 1,
                _ => 0,
            };
            let waits = matches!(
                outcome,
                Err(CoreError::RateLimited { .. } | CoreError::Auth(_) | CoreError::NeedsReauth)
            );
            outcomes.push((cfg, outcome));
            if waits || unreached == 2 {
                break;
            }
        }
        outcomes
    }

    /// One connection's pushes and pull. Also reports whether its calendar
    /// list was refreshed.
    async fn sync_connection(
        &self,
        cfg: &ConnectionConfig,
        session: &Session<'_>,
        pushes: &[PendingPush],
        self_email: &str,
        refresh_list: bool,
        known: &mut Known,
    ) -> Result<(Synced, bool)> {
        match session {
            Session::Dav {
                transport,
                google_token,
            } => {
                let mut refreshed = false;
                let mut list_changed = false;
                let mut list_error = None;
                if let Some(token) = google_token.as_deref().filter(|_| refresh_list) {
                    let owner = Owner::Account(self.account_id);
                    match crate::googlecal::list_calendars(owner, token).await {
                        Ok(listed) => {
                            // An empty answer is never a reason to forget
                            // every calendar.
                            if !listed.is_empty() {
                                let connection = cfg.clone();
                                list_changed = self
                                    .db
                                    .write(move |conn| {
                                        let before = repo::caldav::connection_calendars(
                                            conn,
                                            connection.id,
                                        )?;
                                        let now = crate::googlecal::reconcile_calendars(
                                            conn,
                                            &connection,
                                            &listed,
                                        )?;
                                        Ok(now != before)
                                    })
                                    .await?;
                            }
                            refreshed = true;
                        }
                        Err(error @ (CoreError::NeedsReauth | CoreError::Offline)) => {
                            return Err(error);
                        }
                        // The events sync without it, and Settings says why
                        // a new calendar isn't here.
                        Err(error) => {
                            tracing::warn!(
                                connection_id = cfg.id,
                                %error,
                                "could not list the Google calendars"
                            );
                            list_error = Some(error);
                        }
                    }
                }
                let check = google_token.is_none().then_some(ListCheck {
                    known,
                    metered: self.metered,
                    further: refresh_list,
                    background: !self.in_front,
                });
                // In the background it isn't read whole.
                refreshed |= refresh_list && check.is_some() && self.in_front;
                let mut synced = sync_connection(
                    self.db,
                    self.bus,
                    transport,
                    cfg.account_id,
                    cfg.id,
                    self_email,
                    pushes,
                    check,
                )
                .await?;
                synced.changed |= list_changed;
                if let Some(error) = list_error {
                    // A refusal says what to turn on. Anything else matters
                    // less than an event that didn't sync.
                    if crate::googlecal::refuses_list(&error) {
                        synced.calendar_error = None;
                    }
                    synced
                        .calendar_error
                        .get_or_insert_with(|| error_text(&error));
                }
                Ok((synced, refreshed))
            }
            Session::Graph { token } => {
                let mut recolored = false;
                let mut listed = refresh_list;
                if refresh_list {
                    match crate::graphcal::take_names_and_colors(
                        self.db,
                        token,
                        cfg.account_id,
                        cfg.id,
                    )
                    .await
                    {
                        Ok(changed) => recolored = changed,
                        Err(error @ (CoreError::NeedsReauth | CoreError::Offline)) => {
                            return Err(error);
                        }
                        // The events sync without them, and the next check
                        // asks again.
                        Err(error) => {
                            listed = false;
                            tracing::warn!(
                                connection_id = cfg.id,
                                %error,
                                "could not list the names and colors of Outlook calendars"
                            );
                        }
                    }
                }
                let mut synced = crate::graphcal::sync_connection(
                    self.db,
                    self.bus,
                    token,
                    cfg.account_id,
                    cfg.id,
                    pushes,
                )
                .await?;
                synced.changed |= recolored;
                Ok((synced, listed))
            }
            Session::Jmap { place } => Ok((
                crate::jmap::calendars::sync(self.db, self.bus, place, cfg.id, pushes, self_email)
                    .await?,
                false,
            )),
            Session::Exchange { client } => {
                // Exchange keeps the user's answer to a meeting apart from
                // its guest list, which names them by any of their
                // addresses.
                let account_id = cfg.account_id;
                let own = self
                    .mail_db
                    .read(move |conn| repo::sender_identities::own_addresses(conn, account_id))
                    .await?;
                let me = crate::exchangecal::Me {
                    email: self_email,
                    own: &own,
                };
                crate::exchangecal::sync_connection(self.db, client, cfg, &me, refresh_list).await
            }
        }
    }

    /// Store the connection's state after this cycle; true when it changed.
    async fn record(&self, connection_id: i64, error: Option<String>) -> Result<bool> {
        self.db
            .write(move |conn| {
                // The cycle-start snapshot can be stale: a successful pull
                // clears an error before the same occurrence fails again.
                let Some(current) = repo::caldav::get_connection(conn, connection_id)? else {
                    return Ok(false);
                };
                if error == current.last_error {
                    return Ok(false);
                }
                repo::caldav::set_connection_error(conn, connection_id, error.as_deref())?;
                Ok(true)
            })
            .await
    }
}

/// What became of an action the cycle carries out on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Done,
    /// The server turned it down, or it failed some other way. It is tried
    /// again later, until [`MAX_ATTEMPTS`].
    Failed(String),
    /// Its calendar couldn't be reached or didn't sign in, asked to wait,
    /// or needs the user to sign in again. It waits for that without using
    /// up a try, as the mail queue's actions wait for the network
    /// ([`repo::actions::defer_offline`]).
    Waiting(String),
}

impl Outcome {
    fn of<T>(result: &Result<T>) -> Self {
        match result {
            Ok(_) => Self::Done,
            Err(
                error @ (CoreError::Offline
                | CoreError::NeedsReauth
                | CoreError::RateLimited { .. }),
            ) => Self::Waiting(error.to_string()),
            Err(error) => Self::Failed(error.to_string()),
        }
    }

    /// Of two connections' failures the one that uses up a try.
    fn worse(one: Option<Self>, other: Self) -> Option<Self> {
        match one {
            Some(Self::Failed(_)) => one,
            _ => Some(other),
        }
    }
}

/// Keep what became of actions the cycle carried out on their own: done,
/// tried again later, each time later than the last, until
/// [`MAX_ATTEMPTS`], or waiting for their calendar. A change of an occurrence
/// that was changed again meanwhile goes with the later change.
async fn settle(db: &Db, outcomes: Vec<(i64, i64, Outcome)>) -> Result<bool> {
    if outcomes.is_empty() {
        return Ok(false);
    }
    db.write(move |conn| {
        let tx = conn.transaction()?;
        let conn = &tx;
        let mut changed = false;
        for (id, attempts, outcome) in &outcomes {
            // Its occurrence may have been changed again while it went up.
            if *outcome != Outcome::Done && fold_into_later(conn, *id)? {
                continue;
            }
            match outcome {
                Outcome::Done => repo::actions::set_state(conn, *id, "done", None)?,
                Outcome::Waiting(message) => {
                    repo::actions::defer_offline(conn, *id, now_ms() + WAITING_RETRY_MS, message)?
                }
                Outcome::Failed(message) if *attempts + 1 >= MAX_ATTEMPTS => {
                    repo::actions::set_state(conn, *id, "failed", Some(message))?;
                    if let Some(action) = repo::actions::get(conn, *id)?
                        && action.kind == OCCURRENCE_KIND
                        && let Ok(queued) =
                            serde_json::from_value::<QueuedOccurrence>(action.payload)
                        && let Some(row) = repo::calendar::sync_row_for(conn, queued.event_id)?
                        && let Some(calendar) = row.event.calendar_id
                        && repo::caldav::get_calendar(conn, calendar)?
                            .is_some_and(|c| c.kind == CalendarConnectionKind::Microsoft)
                        && let Some(raw) = row.ical_raw.as_deref()
                    {
                        // Keep the failed payload for review, not as an active
                        // exception. Changes of other occurrences still wait.
                        let copy = crate::calendar::editor::without_graph_override(
                            raw,
                            &row.ical_uid,
                            queued.occurrence,
                        );
                        repo::calendar::set_occurrence_copy(conn, queued.event_id, None, &copy)?;
                        keep_waiting_occurrences(conn, action.account_id)?;
                        changed = true;
                    }
                }
                Outcome::Failed(message) => {
                    let backoff = 60_000 * (1 << (*attempts).min(6));
                    repo::actions::bump_attempt(conn, *id, now_ms() + backoff, message)?
                }
            }
        }
        tx.commit()?;
        Ok(changed)
    })
    .await
}

/// Remove finished calendar actions older than `older_than_ms`.
///
/// Resolved `cal_occurrence` failures are dropped first so deleting the newer
/// `done` row that supersedes them cannot make `caldav::list_connections` show
/// the old error again. Unresolved failures stay visible until saved or
/// removed, but those of answers to invitations go as finished actions do.
fn gc_finished_actions(conn: &rusqlite::Connection, older_than_ms: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM pending_actions
         WHERE kind = ?1 AND state = 'failed'
           AND EXISTS (
               SELECT 1 FROM pending_actions newer
               WHERE newer.account_id = pending_actions.account_id
                 AND newer.kind = pending_actions.kind
                 AND newer.id > pending_actions.id
                 AND newer.state = 'done'
                 AND newer.finished_at < ?2
                 AND json_extract(newer.payload, '$.eventId')
                     = json_extract(pending_actions.payload, '$.eventId')
                 AND json_extract(newer.payload, '$.occurrence')
                     = json_extract(pending_actions.payload, '$.occurrence'))",
        rusqlite::params![OCCURRENCE_KIND, older_than_ms],
    )?;
    conn.execute(
        "DELETE FROM pending_actions
         WHERE kind = ?1 AND state = 'failed' AND finished_at < ?2",
        rusqlite::params![ANSWER_KIND, older_than_ms],
    )?;
    // What is left goes after the next sync.
    repo::actions::gc(conn, older_than_ms)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::credentials::CredentialStore;
    use crate::db::repo::caldav::tests::add_connection;
    use std::time::Duration;

    #[test]
    fn a_saved_connection_reaches_its_server_and_home_set() {
        let principal = "https://caldav.icloud.com/123/principal/";
        let transport = |home_set: Option<&str>| {
            let cfg = ConnectionConfig {
                id: 1,
                account_id: 1,
                kind: CalendarConnectionKind::Generic,
                base_url: "https://caldav.icloud.com/".into(),
                username: "me".into(),
                principal_url: Some(principal.into()),
                home_set_url: home_set.map(str::to_owned),
                enabled: true,
                last_error: None,
            };
            password_transport(&cfg, "secret".into()).unwrap()
        };
        let calendar = "https://p52-caldav.icloud.com/123/calendars/work/";
        let saved = transport(Some("https://p52-caldav.icloud.com/123/calendars/"));
        assert!(saved.reaches(calendar));
        assert!(saved.reaches(principal));

        let elsewhere = transport(Some("https://caldav.example.com/123/calendars/"));
        assert!(!elsewhere.reaches("https://caldav.example.com/123/calendars/work/"));
        assert!(elsewhere.reaches(principal));
        assert!(!transport(None).reaches(calendar));
    }

    #[test]
    fn a_mailbox_no_longer_shared_asks_for_no_password() {
        let unshared = CoreError::Auth(crate::jmap::client::NO_LONGER_SHARED.into());
        assert!(matches!(jmap_sign_in_failure(unshared), CoreError::Jmap(_)));
        let refused = CoreError::Auth("the server refused the password".into());
        assert!(matches!(
            jmap_sign_in_failure(refused),
            CoreError::NeedsReauth
        ));
    }

    #[derive(Default)]
    struct MemoryStore(std::sync::Mutex<HashMap<(i64, Slot), String>>);

    impl CredentialStore for MemoryStore {
        fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .insert((account_id, slot), secret.into());
            Ok(())
        }

        fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
            self.0
                .lock()
                .unwrap()
                .get(&(account_id, slot))
                .cloned()
                .ok_or_else(|| CoreError::Auth("no stored credential".into()))
        }

        fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
            self.0.lock().unwrap().remove(&(account_id, slot));
            Ok(())
        }

        fn delete_all(&self, account_id: i64) -> Result<()> {
            self.0
                .lock()
                .unwrap()
                .retain(|(id, _), _| *id != account_id);
            Ok(())
        }
    }

    fn handle() -> (CalTaskHandle, mpsc::Receiver<()>, watch::Sender<Cycles>) {
        let (tx, rx) = mpsc::channel(1);
        let (cycles, seen) = watch::channel(Cycles::default());
        let handle = CalTaskHandle {
            account_id: 1,
            tx,
            reasons: Reasons::default(),
            cycles: seen,
        };
        (handle, rx, cycles)
    }

    /// A cycle running as the sync is asked for may have read the queue
    /// before the change the caller wants sent: the sync waits for the next.
    #[tokio::test]
    async fn a_sync_now_waits_for_a_cycle_that_starts_after_it() {
        let (handle, mut nudges, cycles) = handle();
        cycles.send_modify(|cycles| cycles.started += 1);
        let mut sync = std::pin::pin!(handle.sync_now());
        assert!(futures::poll!(sync.as_mut()).is_pending());
        assert!(nudges.try_recv().is_ok(), "the task is nudged");

        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(sync.as_mut()).is_pending());
        cycles.send_modify(|cycles| cycles.started += 1);
        assert!(futures::poll!(sync.as_mut()).is_pending());
        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(sync.as_mut()).is_ready());
    }

    #[tokio::test]
    async fn a_sync_now_ends_when_the_task_stops() {
        let (handle, _nudges, cycles) = handle();
        let mut sync = std::pin::pin!(handle.sync_now());
        assert!(futures::poll!(sync.as_mut()).is_pending());
        drop(cycles);
        assert!(futures::poll!(sync.as_mut()).is_ready());
    }

    #[tokio::test]
    async fn a_cycle_that_runs_counts_for_a_check_unless_a_nudge_waits() {
        let (handle, mut nudges, cycles) = handle();
        cycles.send_modify(|cycles| cycles.started += 1);
        let mut check = std::pin::pin!(handle.synced());
        assert!(futures::poll!(check.as_mut()).is_pending());
        assert!(nudges.try_recv().is_err(), "the task isn't nudged");
        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(check.as_mut()).is_ready());

        // One for the connections to try again isn't for them all.
        cycles.send_modify(|cycles| {
            cycles.started += 1;
            cycles.again = true;
        });
        let mut check = std::pin::pin!(handle.synced());
        assert!(futures::poll!(check.as_mut()).is_pending());
        assert!(nudges.try_recv().is_ok(), "the task is nudged");
        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(check.as_mut()).is_pending());
        cycles.send_modify(|cycles| {
            cycles.started += 1;
            cycles.again = false;
        });
        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(check.as_mut()).is_ready());

        // Between cycles it asks for one.
        let mut check = std::pin::pin!(handle.synced());
        assert!(futures::poll!(check.as_mut()).is_pending());
        assert!(nudges.try_recv().is_ok(), "the task is nudged");
        cycles.send_modify(|cycles| cycles.started += 1);
        // A change came meanwhile, which this cycle may not have seen.
        handle.nudge();
        let mut after = std::pin::pin!(handle.synced());
        assert!(futures::poll!(after.as_mut()).is_pending());
        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(check.as_mut()).is_ready());
        assert!(futures::poll!(after.as_mut()).is_pending());
        cycles.send_modify(|cycles| cycles.started += 1);
        cycles.send_modify(|cycles| cycles.finished += 1);
        assert!(futures::poll!(after.as_mut()).is_ready());
    }

    #[tokio::test]
    async fn the_task_counts_the_cycles_a_sync_now_waits_for() {
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let handle = spawn(
            db,
            mail_db,
            EventBus::new(),
            tokens,
            credentials,
            Arc::default(),
            1,
        );
        let limit = std::time::Duration::from_secs(10);
        tokio::time::timeout(limit, handle.sync_now())
            .await
            .unwrap();
        tokio::time::timeout(limit, handle.sync_now())
            .await
            .unwrap();
        assert_eq!(
            *handle.cycles.borrow(),
            Cycles {
                started: 2,
                finished: 2,
                again: false
            }
        );
    }

    /// What a check in the background does before the store closes: the
    /// accounts start with their calendar tasks, and a cycle has run once
    /// the calendars synced, here finding the connection cannot sign in.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_in_the_background_syncs_the_calendars() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::for_tests(dir.path());
        paths.ensure().unwrap();
        // The store's start forgets the calendars of accounts it doesn't have.
        Db::open(&paths.db_file())
            .unwrap()
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let connection = Db::open_calendar(&paths.calendar_db_file())
            .unwrap()
            .write(|conn| Ok(add_connection(conn, 1, CalendarConnectionKind::Generic).id))
            .await
            .unwrap();
        let core = crate::Core::start_mail_ui_with_credentials(
            paths,
            std::sync::Arc::new(MemoryStore::default()),
        )
        .await
        .unwrap();
        core.start_accounts_now().await;
        let limit = std::time::Duration::from_secs(20);
        tokio::time::timeout(limit, core.sync_calendars_now())
            .await
            .unwrap();
        let cfg = core
            .calendar_db
            .read(move |conn| repo::caldav::get_connection(conn, connection))
            .await
            .unwrap()
            .unwrap();
        assert!(cfg.last_error.is_some(), "the cycle ran");
    }

    /// The app starts for a check, and its calendars begin to sync by
    /// themselves: the check waits for that sync alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_in_the_background_syncs_the_calendars_once() {
        use crate::caldav::listing::tests::{Server, connected, serve};
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::for_tests(dir.path());
        paths.ensure().unwrap();
        Db::open(&paths.db_file())
            .unwrap()
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let server = Arc::new(Server::with(&["work", "family"]));
        connected(
            &Db::open_calendar(&paths.calendar_db_file()).unwrap(),
            &serve(server.clone()).await,
        )
        .await;
        let credentials = Arc::new(MemoryStore::default());
        credentials
            .store(1, Slot::CaldavPassword(1), "secret")
            .unwrap();
        let core = crate::Core::start_mail_ui_with_credentials(paths, credentials)
            .await
            .unwrap();
        core.start_accounts_now().await;
        // The second asks how the server schedules, as once a day.
        core.sync_calendars_now().await;
        core.sync_calendars_now().await;

        // Each calendar is asked itself.
        server.leaves_out("ctag");
        *server.takes.lock().unwrap() = Duration::from_millis(150);
        let mut took = Vec::new();
        for joins in [true, false] {
            server.seen();
            // As the start does.
            core.calendar_sync_now(None).await;
            while server.requests() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let started = std::time::Instant::now();
            if joins {
                core.check_calendars_now().await;
            } else {
                core.sync_calendars_now().await;
            }
            took.push((server.seen().len(), started.elapsed()));
        }
        println!("a check that joins the start's sync, and one that syncs again: {took:?}");
        let [(once, _), (twice, _)] = took[..] else {
            unreachable!()
        };
        assert!(once > 0);
        assert_eq!(twice, 2 * once);
    }

    /// A connection that wasn't reached is tried again without a nudge and
    /// long before the next check, and the one beside it is left alone.
    #[tokio::test]
    async fn a_connection_that_was_not_reached_tries_again_soon() {
        use crate::caldav::listing::tests::{Server, connected, serve, serve_on};
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let (port, in_use) = crate::net::closed_loopback_port();
        let address = ("127.0.0.1", port);
        let away = format!("http://127.0.0.1:{port}");
        connected(&db, &away).await;
        db.write(move |conn| {
            let connection = repo::caldav::get_connection(conn, 1)?.unwrap();
            let work = format!("{away}/home/work/");
            repo::caldav::upsert_calendar(conn, &connection, &work, Some("work"), None, false)
        })
        .await
        .unwrap();
        let beside = Arc::new(Server::with(&["family"]));
        connected(&db, &serve(beside.clone()).await).await;
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        for connection in [1, 2] {
            credentials
                .store(1, Slot::CaldavPassword(connection), "secret")
                .unwrap();
        }
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let handle = spawn(
            db.clone(),
            mail_db,
            EventBus::new(),
            tokens,
            credentials,
            Arc::default(),
            1,
        );
        handle.sync_now().await;
        let state =
            || db.read(|conn| Ok(repo::caldav::get_connection(conn, 1)?.unwrap().last_error));
        assert_eq!(state().await.unwrap().as_deref(), Some("offline"));
        assert!(!beside.seen().is_empty());

        drop(in_use);
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let back = Arc::new(Server::with(&["work"]));
        serve_on(listener, back.clone());
        tokio::time::timeout(Duration::from_secs(60), async {
            while state().await.unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the connection tries again by itself");
        assert!(back.requests() > 0);
        assert_eq!(beside.seen(), Vec::<String>::new());
    }

    /// Changes wait without using up a try, and go as soon as the
    /// connection is back.
    #[tokio::test]
    async fn changes_wait_for_a_connection_that_is_away_and_go_once_it_is_back() {
        use crate::caldav::listing::tests::{Server, connected, serve_on};
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let (port, in_use) = crate::net::closed_loopback_port();
        let address = ("127.0.0.1", port);
        let away = format!("http://127.0.0.1:{port}");
        connected(&db, &away).await;
        db.write(move |conn| {
            let connection = repo::caldav::get_connection(conn, 1)?.unwrap();
            let work = format!("{away}/home/work/");
            repo::caldav::upsert_calendar(conn, &connection, &work, Some("work"), None, false)
        })
        .await
        .unwrap();
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        credentials
            .store(1, Slot::CaldavPassword(1), "secret")
            .unwrap();
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let action = db
            .write(|conn| {
                let payload = serde_json::json!({});
                repo::actions::enqueue(conn, 1, "cal_put", None, None, &payload, None)
            })
            .await
            .unwrap();
        let action = || {
            db.read(move |conn| {
                Ok(conn.query_row(
                    "SELECT state, attempts FROM pending_actions WHERE id = ?1",
                    [action],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
                )?)
            })
        };
        let mut lists = HashMap::new();
        assert!(!cycle.run(&mut lists, Check::Asked).await.unwrap());
        assert_eq!(action().await.unwrap(), ("pending".to_owned(), 0));

        drop(in_use);
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        serve_on(listener, Arc::new(Server::with(&["work"])));
        tokio::time::sleep_until(lists[&1].wait.again_at().unwrap()).await;
        assert!(cycle.run(&mut lists, Check::Again).await.unwrap());
        assert!(!cycle.run(&mut lists, Check::Due).await.unwrap());
        assert_eq!(action().await.unwrap(), ("done".to_owned(), 0));
    }

    /// A server that says how long to wait is asked nothing until then, not
    /// even for a change, and another server entered in its place is.
    #[tokio::test]
    async fn a_server_that_named_a_wait_is_left_alone() {
        use crate::caldav::listing::tests::{Server, connected, serve};
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let server = Arc::new(Server::with(&["work", "family"]));
        connected(&db, &serve(server.clone()).await).await;
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        credentials
            .store(1, Slot::CaldavPassword(1), "secret")
            .unwrap();
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let mut lists = HashMap::new();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        server.seen();

        *server.asks_to_wait.lock().unwrap() = Some(600);
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        assert_eq!(server.seen().len(), 1);
        let said = db
            .read(|conn| Ok(repo::caldav::get_connection(conn, 1)?.unwrap().last_error))
            .await
            .unwrap();
        assert_eq!(said.as_deref(), Some("127.0.0.1 asked to wait: HTTP 429"));
        *server.asks_to_wait.lock().unwrap() = None;
        for check in [Check::Asked, Check::Returned, Check::Due, Check::Again] {
            cycle.run(&mut lists, check).await.unwrap();
            assert_eq!(server.seen(), Vec::<String>::new(), "{check:?}");
        }
        // The computer slept for longer than that.
        crate::net::sleep_for(Duration::from_secs(3600));
        cycle.run(&mut lists, Check::Returned).await.unwrap();
        assert!(!server.seen().is_empty());

        *server.asks_to_wait.lock().unwrap() = Some(600);
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        *server.asks_to_wait.lock().unwrap() = None;
        server.seen();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        assert_eq!(server.seen(), Vec::<String>::new());

        db.write(|conn| {
            conn.execute(
                "UPDATE calendar_connections SET base_url = base_url || 'other/'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        assert!(!server.seen().is_empty());
    }

    /// Of a calendar's events from a file, or those its undo deletes, a part
    /// goes at a time, by itself one after the other, and what someone does
    /// meanwhile goes first.
    #[tokio::test]
    async fn a_large_import_goes_in_parts_and_holds_nothing_up() {
        use crate::caldav::listing::tests::{Server, connected, serve};
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let server = Arc::new(Server::with(&["work"]));
        connected(&db, &serve(server.clone()).await).await;
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        credentials
            .store(1, Slot::CaldavPassword(1), "secret")
            .unwrap();
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let add = |name: &'static str, count: i64, href: bool| {
            db.write(move |conn| {
                conn.execute(
                    "WITH RECURSIVE n(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM n WHERE n < ?2)
                     INSERT INTO calendar_events
                        (account_id, ical_uid, starts_at, ends_at, is_local, calendar_id,
                         caldav_href, dirty, deleted)
                     SELECT 1, ?1 || n, 1000, 2000, 1, (SELECT id FROM calendars),
                            iif(?3, '/home/work/' || ?1 || n || '.ics', NULL), 1, ?3
                     FROM n",
                    rusqlite::params![name, count, href],
                )?;
                Ok(conn.last_insert_rowid())
            })
        };
        let alone = |kind: &'static str, event: i64| {
            db.write(move |conn| {
                let payload = serde_json::json!({ "eventId": event });
                repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)
            })
        };
        let sent = || -> Vec<String> {
            server
                .seen()
                .into_iter()
                .filter(|request| request.starts_with("PUT") || request.starts_with("DELETE"))
                .collect()
        };
        let mut lists = HashMap::new();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        server.seen();

        let mine = add("mine", 1, false).await.unwrap();
        alone("cal_put", mine).await.unwrap();
        add("file", 230, false).await.unwrap();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        let first = sent();
        assert_eq!(first.len(), 101);
        assert_eq!(first[0], "PUT /home/work/mine1.ics");
        assert!(lists[&1].more);

        // One deleted by hand goes before the rest.
        let removed = add("removed", 1, true).await.unwrap();
        alone("cal_delete", removed).await.unwrap();
        cycle.run(&mut lists, Check::More).await.unwrap();
        let second = sent();
        assert_eq!(second.len(), 101);
        assert_eq!(second[0], "DELETE /home/work/removed1.ics");
        cycle.run(&mut lists, Check::More).await.unwrap();
        assert_eq!(sent().len(), 30);
        assert!(!lists[&1].more);
        cycle.run(&mut lists, Check::More).await.unwrap();
        assert_eq!(server.seen(), Vec::<String>::new());

        // Those that an undo deletes.
        add("undone", 150, true).await.unwrap();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        assert_eq!(sent().len(), 100);
        assert!(lists[&1].more);
        // A server that asks to wait gets nothing more until then.
        *server.asks_to_wait.lock().unwrap() = Some(600);
        cycle.run(&mut lists, Check::More).await.unwrap();
        assert!(!lists[&1].more);
        *server.asks_to_wait.lock().unwrap() = None;
        server.seen();
        cycle.run(&mut lists, Check::Due).await.unwrap();
        assert_eq!(server.seen(), Vec::<String>::new());

        // Those the server refuses don't keep the others back, nor does it
        // get them over and over.
        lists.clear();
        *server.refuses.lock().unwrap() = Some((507, ""));
        add("refused", 120, false).await.unwrap();
        let mut parts = Vec::new();
        for check in [Check::Asked, Check::More, Check::More] {
            cycle.run(&mut lists, check).await.unwrap();
            parts.extend(sent());
        }
        assert_eq!(parts.len(), 170);
        assert_eq!(parts.iter().collect::<HashSet<_>>().len(), 170);
        assert!(!lists[&1].more);

        // Google says with a 403 that these were too many.
        *server.refuses.lock().unwrap() = Some((
            403,
            r#"{"error": {"errors": [{"reason": "quotaExceeded"}]}}"#,
        ));
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        assert_eq!(sent().len(), 1);
        assert!(!lists[&1].more && lists[&1].wait.again_at().is_some());

        // The task sends all the parts for one nudge.
        *server.refuses.lock().unwrap() = None;
        let handle = spawn(
            db.clone(),
            mail_db.clone(),
            EventBus::new(),
            tokens.clone(),
            credentials.clone(),
            Arc::default(),
            1,
        );
        handle.nudge();
        let mut went = Vec::new();
        tokio::time::timeout(Duration::from_secs(60), async {
            while went.len() < 170 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                went.extend(sent());
            }
        })
        .await
        .expect("the rest goes by itself");
    }

    /// A check that someone asked for reads the lists of Google's and
    /// Outlook's calendars again, and so does the next check after one failed.
    #[tokio::test]
    async fn calendars_are_listed_when_asked_and_after_a_failure() {
        use crate::caldav::listing::tests::connected;
        use crate::graph::test_server::{MockGraph, Response, grant};
        for kind in ["google", "microsoft"] {
            let dir = tempfile::tempdir().unwrap();
            let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
            let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
            connected(&db, "http://127.0.0.1:9").await;
            db.write(move |conn| {
                conn.execute("UPDATE calendar_connections SET kind = ?1", [kind])?;
                Ok(())
            })
            .await
            .unwrap();
            let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
            let tokens = TokenProvider::new(
                credentials.clone(),
                Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
            );
            let none = || Response::json(serde_json::json!({"items": [], "value": []}));
            let failed = Response {
                status: 500,
                body: serde_json::json!({}),
            };
            let mut lists_there = MockGraph::start(vec![failed, none(), none()]).await;
            let sign_in = format!("listed-calendars-{kind}");
            grant(
                &sign_in,
                crate::oauth::providers::MS_CALENDARS_SCOPE,
                Some(&lists_there.token),
            );
            tokens
                .store_initial(
                    1,
                    lists_there.token.clone(),
                    Some(3600),
                    Some(sign_in),
                    "11111111-2222-4333-8444-555555555555".into(),
                    None,
                )
                .await
                .unwrap();
            let bus = EventBus::new();
            let cycle = Cycle {
                db: &db,
                mail_db: &mail_db,
                bus: &bus,
                tokens: &tokens,
                credentials: &credentials,
                account_id: 1,
                metered: false,
                in_front: true,
            };
            let mut lists = HashMap::new();
            cycle.run(&mut lists, Check::Asked).await.unwrap();
            assert_eq!(lists[&1].refreshed_at, None, "{kind}");
            cycle.run(&mut lists, Check::Due).await.unwrap();
            let read = lists[&1].refreshed_at.expect(kind);
            // A minute later only someone who asks has them read again.
            let earlier = Some(read - 60_000);
            lists.get_mut(&1).unwrap().refreshed_at = earlier;
            cycle.run(&mut lists, Check::Due).await.unwrap();
            assert_eq!(lists[&1].refreshed_at, earlier, "{kind}");
            cycle.run(&mut lists, Check::Asked).await.unwrap();
            assert!(lists[&1].refreshed_at > earlier, "{kind}");
            assert_eq!(lists_there.finish().await.len(), 3, "{kind}");
        }
    }

    /// Events go up and come although Google fails to list the calendars, and
    /// the connection has the error until a list is here. A calendar's own
    /// error goes before it, but not before a refusal.
    #[tokio::test]
    async fn a_failed_list_of_google_calendars_holds_no_event_back() {
        use crate::caldav::listing::tests::{Server, connected, serve};
        use crate::graph::test_server::{MockGraph, Response};
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let server = Arc::new(Server::with(&["work"]));
        let base = serve(server.clone()).await;
        connected(&db, &base).await;
        db.write(move |conn| {
            conn.execute("UPDATE calendar_connections SET kind = 'google'", [])?;
            let connection = repo::caldav::get_connection(conn, 1)?.unwrap();
            let work = format!("{base}/home/work/");
            repo::caldav::upsert_calendar(conn, &connection, &work, Some("work"), None, false)?;
            conn.execute(
                "INSERT INTO calendar_events
                    (account_id, ical_uid, starts_at, ends_at, is_local, calendar_id, dirty)
                 SELECT 1, 'waiting', 1000, 2000, 1, id, 1 FROM calendars",
                [],
            )?;
            // The server doesn't find this one yet.
            let family = format!("{base}/home/family/");
            repo::caldav::upsert_calendar(conn, &connection, &family, Some("family"), None, false)?;
            Ok(())
        })
        .await
        .unwrap();
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let failed = |status| Response {
            status,
            body: serde_json::json!({}),
        };
        let listed = Response::json(serde_json::json!({"items": []}));
        let answers = vec![failed(500), failed(403), failed(500), listed];
        let mut google = MockGraph::start(answers).await;
        google.sign_in(&tokens, 1).await;
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let said = || async {
            db.read(|conn| Ok(repo::caldav::get_connection(conn, 1)?.unwrap().last_error))
                .await
                .unwrap()
        };
        // The list was read a moment ago.
        let read = Lists {
            refreshed_at: Some(listing::clock()),
            ..Lists::default()
        };
        let mut lists = HashMap::from([(1, read)]);
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        assert_eq!(server.puts.lock().unwrap().len(), 1);
        let came = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM calendar_events WHERE ical_uid = 'work@server'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(came, 1);
        let error = said().await.unwrap();
        assert!(error.starts_with("family: "), "{error}");
        cycle.run(&mut lists, Check::Due).await.unwrap();
        let error = said().await.unwrap();
        assert!(error.contains("(HTTP 403)"), "{error}");
        server.add("family");
        cycle.run(&mut lists, Check::Due).await.unwrap();
        let error = said().await.unwrap_or_default();
        assert!(error.contains("(HTTP 500)"), "{error}");
        cycle.run(&mut lists, Check::Due).await.unwrap();
        assert_eq!(said().await, None);
        assert_eq!(google.finish().await.len(), 4);
    }

    #[tokio::test]
    async fn an_account_password_moves_to_its_connection_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let (moved, empty) = db
            .write(|conn| {
                let moved = add_connection(conn, 4, CalendarConnectionKind::Generic);
                let empty = add_connection(conn, 5, CalendarConnectionKind::Generic);
                conn.execute(
                    "INSERT INTO calendar_secret_moves (connection_id) VALUES (?1), (?2)",
                    rusqlite::params![moved.id, empty.id],
                )?;
                Ok((moved, empty))
            })
            .await
            .unwrap();
        let memory = std::sync::Arc::new(MemoryStore::default());
        let store: CredentialStoreHandle = memory.clone();
        memory
            .store(4, Slot::AccountCaldavPassword, "app-password")
            .unwrap();

        assert_eq!(
            connection_password(&db, store.clone(), &moved)
                .await
                .unwrap(),
            "app-password"
        );
        assert!(memory.load(4, Slot::AccountCaldavPassword).is_err());
        // Later reads use the connection's own entry only.
        memory
            .store(4, Slot::AccountCaldavPassword, "unrelated")
            .unwrap();
        assert_eq!(
            connection_password(&db, store.clone(), &moved)
                .await
                .unwrap(),
            "app-password"
        );

        // Nothing was saved for the other account: its move still finishes
        // and the connection reports the missing password.
        assert!(matches!(
            connection_password(&db, store, &empty).await,
            Err(CoreError::Auth(_))
        ));
        let pending = db
            .read(|conn| repo::caldav::pending_secret_moves(conn))
            .await
            .unwrap();
        assert!(pending.is_empty());
    }

    /// What waits in the queue for an event isn't tried, and so not given up,
    /// while the server doesn't find its calendar, whether its list says so
    /// or not. Once that is gone, the changed series stays here, and nothing
    /// is left to try.
    #[tokio::test]
    async fn queued_changes_wait_while_their_calendar_is_missing() {
        use crate::caldav::listing::tests::{Server, connected, later, serve};
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let server = Arc::new(Server::with(&["work", "family"]));
        connected(&db, &serve(server.clone()).await).await;
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        credentials
            .store(1, Slot::CaldavPassword(1), "secret")
            .unwrap();
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let mut lists = HashMap::new();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        let queue = || {
            db.write(|conn| {
                let (event_id, starts_at): (i64, i64) = conn.query_row(
                    "SELECT id, starts_at FROM calendar_events WHERE ical_uid = 'family@server'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let queued = QueuedOccurrence {
                    event_id,
                    occurrence: starts_at + 86_400_000,
                    change: Some(OccurrenceChange {
                        summary: Some("Moved here".into()),
                        ..OccurrenceChange::default()
                    }),
                    at: 1,
                    schedule: false,
                };
                let payload = serde_json::to_value(&queued)?;
                repo::actions::enqueue(conn, 1, OCCURRENCE_KIND, None, None, &payload, None)?;
                let payload = serde_json::json!({ "eventId": event_id });
                repo::actions::enqueue(conn, 1, REMINDERS_KIND, None, None, &payload, None)?;
                conn.execute(
                    "UPDATE calendar_events
                     SET chosen_reminders = '[10]',
                         ical_raw = replace(ical_raw, 'From the server', 'Moved here')
                     WHERE id = ?1",
                    [event_id],
                )?;
                let answer = serde_json::to_value(QueuedAnswer {
                    event_id,
                    partstat: "ACCEPTED".into(),
                    attendee: "me@test.dev".into(),
                    comment: None,
                    notify: true,
                    meeting: None,
                    calendar_id: None,
                    occurrence: None,
                    schedule: false,
                    absent: false,
                    mailed: false,
                })?;
                repo::actions::enqueue(conn, 1, ANSWER_KIND, None, None, &answer, None)?;
                Ok(())
            })
        };
        // The server finds nothing at first, its list neither.
        server.remove("family");
        server.answer_instead("/home/", 404, "");
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        queue().await.unwrap();
        server.seen();
        let states = || {
            db.read(|conn| {
                Ok(conn
                    .prepare("SELECT kind, state, attempts FROM pending_actions ORDER BY id")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<(String, String, i64)>>>()?)
            })
        };
        let waiting = |kind: &str| (kind.to_owned(), "pending".to_owned(), 0);
        for list_is_back in [true, false] {
            cycle.run(&mut lists, Check::Asked).await.unwrap();
            assert_eq!(
                states().await.unwrap(),
                [
                    waiting(OCCURRENCE_KIND),
                    waiting(REMINDERS_KIND),
                    waiting(ANSWER_KIND)
                ]
            );
            if list_is_back {
                server.answer_again();
                later(&mut lists.get_mut(&1).unwrap().known, 61 * 60_000);
            }
            db.write(|conn| {
                conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
                Ok(())
            })
            .await
            .unwrap();
        }
        assert!(
            !server
                .seen()
                .iter()
                .any(|request| request.starts_with("PUT"))
        );

        later(&mut lists.get_mut(&1).unwrap().known, 20 * 60_000);
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        let kept: (Option<i64>, bool, String) = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT calendar_id, is_local, ical_raw FROM calendar_events
                     WHERE ical_uid = 'family@server'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            })
            .await
            .unwrap();
        assert!(kept.0.is_none() && kept.1);
        assert!(kept.2.contains("SUMMARY:Moved here"), "{}", kept.2);
        // The answer has no calendar to wait for any more.
        db.write(|conn| {
            conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
            Ok(())
        })
        .await
        .unwrap();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        assert!(
            states()
                .await
                .unwrap()
                .iter()
                .all(|(_, state, _)| state == "done")
        );
    }

    /// An answer that waits as its calendar moves to a new address is given
    /// there.
    #[tokio::test]
    async fn a_waiting_answer_moves_along_with_its_calendar() {
        use crate::caldav::listing::tests::{Server, connected, later, serve};
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let server = Arc::new(Server::with(&["work"]));
        connected(&db, &serve(server.clone()).await).await;
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        credentials
            .store(1, Slot::CaldavPassword(1), "secret")
            .unwrap();
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let mut lists = HashMap::new();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        server.moves("work", "moved");
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        // Both copies invite the user, who answers the one from the mail.
        db.write(|conn| {
            conn.execute_batch(
                "UPDATE calendar_events
                 SET ical_raw = replace(ical_raw, 'END:VEVENT',
                     'ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@test.dev' || char(13, 10)
                         || 'END:VEVENT');
                 UPDATE calendar_events SET message_id = 5, rsvp_status = 'ACCEPTED'
                 WHERE caldav_href LIKE '%/work/%';",
            )?;
            let event_id = conn.query_row(
                "SELECT id FROM calendar_events WHERE message_id = 5",
                [],
                |row| row.get(0),
            )?;
            let answer = serde_json::to_value(QueuedAnswer {
                event_id,
                partstat: "ACCEPTED".into(),
                attendee: "me@test.dev".into(),
                comment: None,
                notify: true,
                meeting: None,
                calendar_id: None,
                occurrence: None,
                schedule: false,
                absent: false,
                mailed: false,
            })?;
            repo::actions::enqueue(conn, 1, ANSWER_KIND, None, None, &answer, None)
        })
        .await
        .unwrap();
        later(&mut lists.get_mut(&1).unwrap().known, 20 * 60_000);
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        db.write(|conn| {
            conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
            Ok(())
        })
        .await
        .unwrap();
        server.seen();
        cycle.run(&mut lists, Check::Asked).await.unwrap();

        let put = "PUT /home/moved/a.ics".to_owned();
        assert!(server.seen().contains(&put));
        let sent = server.puts.lock().unwrap().join("");
        assert!(sent.contains("PARTSTAT=ACCEPTED"), "{sent}");
        let (events, answer, copy): (i64, String, String) = db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*), rsvp_status, ical_raw FROM calendar_events",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!((events, answer.as_str()), (1, "ACCEPTED"));
        assert!(copy.contains("PARTSTAT=ACCEPTED"), "{copy}");
    }

    #[test]
    fn an_action_whose_calendar_was_not_reached_waits() {
        let failed = |error| Outcome::of(&Err::<(), _>(error));
        assert_eq!(Outcome::of(&Ok(())), Outcome::Done);
        assert!(matches!(failed(CoreError::Offline), Outcome::Waiting(_)));
        assert!(matches!(
            failed(CoreError::NeedsReauth),
            Outcome::Waiting(_)
        ));
        assert!(matches!(
            failed(CoreError::RateLimited {
                service: "graph.microsoft.com".into(),
                kind: crate::error::LimitKind::Requests,
                retry_after: None,
                detail: "429".into(),
            }),
            Outcome::Waiting(_)
        ));
        // The server answered, and said no.
        assert!(matches!(
            failed(CoreError::CalDav("PUT: HTTP 500".into())),
            Outcome::Failed(_)
        ));
        assert!(matches!(
            failed(CoreError::Network(
                "graph PATCH event failed (400): bad reminder".into()
            )),
            Outcome::Failed(_)
        ));
    }

    /// A date deleted here is left out of the copy here at once, which says
    /// nothing of the server's: the deletion goes up, and only one whose date
    /// the server left out or cancelled on its own ends without it.
    #[tokio::test]
    async fn a_date_deleted_here_goes_up_in_the_next_cycle() {
        const LEFT_OUT: &str = "EXDATE:20270802T090000Z";
        let count = "RRULE:FREQ=DAILY;COUNT=5";
        let own = "END:VEVENT\r\nBEGIN:VEVENT\r\nUID:work@server\r\n\
                   RECURRENCE-ID:20270802T090000Z\r\nDTSTART:20270802T090000Z\r\n\
                   DTEND:20270802T100000Z\r\nSUMMARY:Called off\r\nSTATUS:CANCELLED\r\n\
                   END:VEVENT\r\nEND:VCALENDAR";
        for (there, title, failed, (sent, holds)) in [
            // Nothing changed on the server.
            (None, None, false, (1, &[LEFT_OUT][..])),
            // The series changed there and still has the date.
            (
                Some(("From the server", "Renamed")),
                None,
                false,
                (1, &[LEFT_OUT, "SUMMARY:Renamed"][..]),
            ),
            // It leaves the date out there too.
            (
                Some((count, "RRULE:FREQ=DAILY;COUNT=5\r\nEXDATE:20270802T090000Z")),
                None,
                false,
                (0, &[][..]),
            ),
            (
                Some((count, "RRULE:FREQ=DAILY;COUNT=5\r\nEXDATE:20270802T090000Z")),
                None,
                true,
                (0, &[][..]),
            ),
            // The date was cancelled there.
            (
                Some(("END:VEVENT\r\nEND:VCALENDAR", own)),
                None,
                false,
                (0, &[][..]),
            ),
            (
                Some(("END:VEVENT\r\nEND:VCALENDAR", own)),
                None,
                true,
                (0, &[][..]),
            ),
            // A deletion that failed for good says so until then.
            (None, None, true, (0, &[][..])),
            // A changed date goes up as well.
            (
                None,
                Some("Outside"),
                false,
                (
                    1,
                    &["RECURRENCE-ID:20270802T090000Z", "SUMMARY:Outside"][..],
                ),
            ),
        ] {
            let case = format!("{there:?} {title:?} {failed}");
            let (puts, state, error, told) = one_changed_date(there, title, failed).await;
            assert_eq!(puts.len(), sent, "{case} {puts:?}");
            for part in holds {
                assert_eq!(puts[0].matches(part).count(), 1, "{case} {puts:?}");
            }
            let stays = failed && there.is_none();
            assert_eq!(state, if stays { "failed" } else { "done" }, "{case}");
            assert_eq!(error.as_deref(), stays.then_some("refused"), "{case}");
            assert_eq!(told, 0, "{case}");
        }
    }

    /// A CalDAV server with one calendar, of account 1, and what its cycles
    /// need.
    struct Served {
        _dir: tempfile::TempDir,
        db: Db,
        mail_db: Db,
        server: Arc<crate::caldav::listing::tests::Server>,
        credentials: CredentialStoreHandle,
        tokens: TokenProvider,
        bus: EventBus,
    }

    impl Served {
        async fn new() -> Self {
            use crate::caldav::listing::tests::{Server, connected, serve};
            let dir = tempfile::tempdir().unwrap();
            let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
            let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
            let server = Arc::new(Server::with(&["work"]));
            connected(&db, &serve(server.clone()).await).await;
            let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
            credentials
                .store(1, Slot::CaldavPassword(1), "secret")
                .unwrap();
            let tokens = TokenProvider::new(
                credentials.clone(),
                Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
            );
            Self {
                _dir: dir,
                db,
                mail_db,
                server,
                credentials,
                tokens,
                bus: EventBus::new(),
            }
        }

        fn cycle(&self) -> Cycle<'_> {
            Cycle {
                db: &self.db,
                mail_db: &self.mail_db,
                bus: &self.bus,
                tokens: &self.tokens,
                credentials: &self.credentials,
                account_id: 1,
                metered: false,
                in_front: true,
            }
        }

        /// Changes the second date of the series, or deletes it.
        async fn change_date(&self, change: Option<OccurrenceChange>) {
            let queue = move |conn: &mut rusqlite::Connection| {
                let (event_id, starts_at): (i64, i64) = conn.query_row(
                    "SELECT id, starts_at FROM calendar_events WHERE ical_uid = 'work@server'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let queued = serde_json::to_value(QueuedOccurrence {
                    event_id,
                    occurrence: starts_at + 86_400_000,
                    change,
                    at: 1,
                    schedule: false,
                })?;
                repo::actions::enqueue(conn, 1, OCCURRENCE_KIND, None, None, &queued, None)?;
                assert!(keep_waiting_occurrences(conn, 1)?);
                Ok(())
            };
            self.db.write(queue).await.unwrap();
        }

        /// The states of the changes of dates, oldest first.
        async fn states(&self) -> Vec<String> {
            let states = |conn: &mut rusqlite::Connection| {
                Ok(conn
                    .prepare("SELECT state FROM pending_actions WHERE kind = ?1 ORDER BY id")?
                    .query_map([OCCURRENCE_KIND], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?)
            };
            self.db.read(states).await.unwrap()
        }
    }

    /// A date changed here and changed again, or deleted, while the first
    /// change is on its way reads as it was left last, on the server and here,
    /// whatever became of the first one.
    #[tokio::test]
    async fn a_date_changed_again_while_it_goes_up_ends_as_it_was_left() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum First {
            /// Its turn comes after the second was made.
            Waits,
            Refused,
            AnswerLost,
            /// The app is closed before its answer.
            Closed,
        }
        for deleted in [false, true] {
            for first in [
                First::Waits,
                First::Refused,
                First::AnswerLost,
                First::Closed,
            ] {
                let case = format!("{first:?}, then deleted: {deleted}");
                let served = Served::new().await;
                let (server, cycle) = (&served.server, served.cycle());
                let mut lists = HashMap::new();
                cycle.run(&mut lists, Check::Asked).await.unwrap();
                let mut events = served.bus.subscribe();
                served
                    .change_date(Some(OccurrenceChange {
                        summary: Some("Earlier".into()),
                        location: Some("Room 1".into()),
                        ..OccurrenceChange::default()
                    }))
                    .await;

                let held = match first {
                    First::Waits => "PROPFIND",
                    _ => "PUT",
                };
                server.seen();
                *server.holds.lock().unwrap() = Some(held);
                if first == First::Refused {
                    *server.refuses.lock().unwrap() = Some((500, ""));
                }
                *server.loses.lock().unwrap() =
                    matches!(first, First::AnswerLost | First::Closed).then_some("PUT");
                let again = async {
                    while !server.seen().iter().any(|seen| seen.starts_with(held)) {
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                    assert_eq!(served.states().await, ["inflight"], "{case}");
                    let later = OccurrenceChange {
                        summary: Some("Later".into()),
                        ..OccurrenceChange::default()
                    };
                    served.change_date((!deleted).then_some(later)).await;
                    *server.refuses.lock().unwrap() = None;
                };
                if first == First::Closed {
                    tokio::select! {
                        _ = cycle.run(&mut lists, Check::Asked) => panic!("it wasn't held"),
                        () = again => {}
                    }
                    *server.holds.lock().unwrap() = None;
                    let recover = |conn: &mut rusqlite::Connection| {
                        repo::actions::recover_inflight(conn).map(|_| ())
                    };
                    served.db.write(recover).await.unwrap();
                } else {
                    let again = async {
                        again.await;
                        *server.holds.lock().unwrap() = None;
                    };
                    tokio::join!(cycle.run(&mut lists, Check::Asked), again)
                        .0
                        .unwrap();
                }
                for _ in 0..2 {
                    cycle.run(&mut lists, Check::Asked).await.unwrap();
                }

                assert_eq!(served.states().await, ["cancelled", "done"], "{case}");
                let puts = server.puts.lock().unwrap().clone();
                let lost = matches!(first, First::AnswerLost | First::Closed);
                assert_eq!(puts.len(), if lost { 2 } else { 1 }, "{case} {puts:?}");
                let (here, error) = served
                    .db
                    .read(|conn| {
                        // Only the series, without a conflict copy.
                        let here: Vec<String> = conn
                            .prepare("SELECT ical_raw FROM calendar_events")?
                            .query_map([], |row| row.get(0))?
                            .collect::<rusqlite::Result<_>>()?;
                        let error = repo::caldav::list_connections(conn)?.remove(0).last_error;
                        Ok((here, error))
                    })
                    .await
                    .unwrap();
                assert_eq!(here.len(), 1, "{case} {here:?}");
                assert_eq!(error, None, "{case}");
                for copy in [puts.last().unwrap(), &here[0]] {
                    assert!(!copy.contains("Earlier"), "{case} {copy}");
                    assert_eq!(copy.contains("EXDATE:20270802T090000Z"), deleted, "{case}");
                    assert_eq!(copy.contains("SUMMARY:Later"), !deleted, "{case} {copy}");
                    assert_eq!(copy.contains("LOCATION:Room 1"), !deleted, "{case} {copy}");
                }
                while let Ok(event) = events.try_recv() {
                    let conflict = matches!(event, CoreEvent::CalendarConflict { .. });
                    assert!(!conflict, "{case}");
                }
            }
        }
    }

    /// How the copies of a series stand to an answer to its second date.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Stands,
        TakenOut,
        /// The organizer has the answer by mail.
        TakenOutAndMailed,
        /// The server is asked for the event and something else answers, with
        /// this status and text.
        NotTold(u16, &'static str),
        /// The server has the date again since the last sync.
        BackAgain,
        /// As the last, and the copy here lacked it already as the user
        /// answered. The server refuses an answer over that copy.
        InvitedAgain,
        /// As the user deleted it before they answered.
        Absent,
        /// The user deleted it after they answered.
        DeletedHere,
        /// As the last, which failed, and then the organizer took it out.
        DeletionFailed,
    }

    /// Answers the second date as `case` says and syncs. The answer goes up
    /// unless the organizer took the date out meanwhile, which the user hears
    /// of when the organizer doesn't have it by mail (#2185).
    async fn answers_the_second_date(case: Case) {
        use Case::*;
        const RULE: &str = "RRULE:FREQ=DAILY;COUNT=5";
        const HAS_IT: &str = "RRULE:FREQ=DAILY;COUNT=5\r\n\
            ORGANIZER:mailto:boss@example.com\r\nATTENDEE:mailto:me@test.dev";
        const LACKS_IT: &str = "RRULE:FREQ=DAILY;COUNT=5\r\nEXDATE:20270802T090000Z\r\n\
            ORGANIZER:mailto:boss@example.com\r\nATTENDEE:mailto:me@test.dev";
        const OWN: &str = "RECURRENCE-ID:20270802T090000Z";
        let served = Served::new().await;
        let (server, cycle) = (&served.server, served.cycle());
        server.rewrite(RULE, if case == Stands { HAS_IT } else { LACKS_IT });
        let mut lists = HashMap::new();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        let answer = move |conn: &mut rusqlite::Connection| {
            let (event_id, starts_at): (i64, i64) = conn.query_row(
                "SELECT id, starts_at FROM calendar_events WHERE ical_uid = 'work@server'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let occurrence = starts_at + 86_400_000;
            if matches!(case, DeletedHere | DeletionFailed) {
                let deletion = serde_json::to_value(QueuedOccurrence {
                    event_id,
                    occurrence,
                    change: None,
                    at: 1,
                    schedule: false,
                })?;
                let id =
                    repo::actions::enqueue(conn, 1, OCCURRENCE_KIND, None, None, &deletion, None)?;
                let failed = case == DeletionFailed;
                repo::actions::set_state(conn, id, if failed { "failed" } else { "done" }, None)?;
            }
            let payload = serde_json::json!({
                "eventId": event_id, "partstat": "ACCEPTED", "attendee": "me@test.dev",
                "notify": true, "occurrence": occurrence,
                "absent": matches!(case, InvitedAgain | Absent),
                "mailed": case == TakenOutAndMailed,
            });
            repo::actions::enqueue(conn, 1, ANSWER_KIND, None, None, &payload, None)?;
            Ok(event_id)
        };
        let event_id = served.db.write(answer).await.unwrap();
        let mut events = served.bus.subscribe();
        let due = |conn: &mut rusqlite::Connection| {
            conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
            Ok(())
        };
        if let NotTold(status, text) = case {
            *server.reads.lock().unwrap() = Some((status, text));
            cycle.run(&mut lists, Check::Asked).await.unwrap();
            *server.reads.lock().unwrap() = None;
            while let Ok(event) = events.try_recv() {
                let gone = matches!(event, CoreEvent::AnsweredDateGone { .. });
                assert!(!gone, "{case:?}");
            }
            served.db.write(due).await.unwrap();
        }
        if matches!(case, BackAgain | InvitedAgain) {
            server.rewrite(RULE, HAS_IT);
            // Answers go before the pull, which brings the date here. The
            // server takes none over an older version.
            cycle.run(&mut lists, Check::Asked).await.unwrap();
            assert!(server.puts.lock().unwrap().is_empty(), "{case:?}");
            served.db.write(due).await.unwrap();
        }
        cycle.run(&mut lists, Check::Asked).await.unwrap();

        let ended = matches!(
            case,
            TakenOut | TakenOutAndMailed | DeletionFailed | NotTold(..)
        );
        let puts = server.puts.lock().unwrap().clone();
        assert_eq!(puts.len(), usize::from(!ended), "{case:?} {puts:?}");
        for put in &puts {
            assert!(put.contains(OWN), "{case:?} {put}");
            let lacks = matches!(case, Absent | DeletedHere);
            assert_eq!(put.contains("EXDATE:"), lacks, "{case:?} {put}");
        }
        let (state, copy, error) = served
            .db
            .read(|conn| {
                let state: String = conn.query_row(
                    "SELECT state FROM pending_actions WHERE kind = ?1",
                    [ANSWER_KIND],
                    |row| row.get(0),
                )?;
                let copy: String =
                    conn.query_row("SELECT ical_raw FROM calendar_events", [], |row| row.get(0))?;
                let error = repo::caldav::list_connections(conn)?.remove(0).last_error;
                Ok((state, copy, error))
            })
            .await
            .unwrap();
        assert_eq!(state, "done", "{case:?}");
        assert_eq!(error, None, "{case:?}");
        assert!(!ended || !copy.contains(OWN), "{case:?} {copy}");
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let CoreEvent::AnsweredDateGone { event_id, .. } = event {
                told.push(event_id);
            }
        }
        let expected = if matches!(case, TakenOut | DeletionFailed | NotTold(..)) {
            vec![event_id]
        } else {
            Vec::new()
        };
        assert_eq!(told, expected, "{case:?}");
    }

    #[tokio::test]
    async fn an_answer_to_a_date_taken_out_of_its_series_does_not_put_it_back() {
        answers_the_second_date(Case::Stands).await;
        answers_the_second_date(Case::TakenOut).await;
        answers_the_second_date(Case::DeletionFailed).await;
    }

    /// An answer that doesn't bring the event says nothing of its dates.
    #[tokio::test]
    async fn an_answer_ends_only_once_its_server_gave_the_event() {
        const OTHER: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:other\r\n\
            DTSTART:20270801T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        for (status, text) in [
            (200, "<html>Sign in to this network</html>"),
            (200, OTHER),
            (200, ""),
            (204, ""),
            (404, ""),
        ] {
            answers_the_second_date(Case::NotTold(status, text)).await;
        }
    }

    #[tokio::test]
    async fn an_answer_that_went_by_mail_is_not_said_to_be_lost() {
        answers_the_second_date(Case::TakenOutAndMailed).await;
    }

    #[tokio::test]
    async fn an_answer_to_a_date_that_is_back_in_its_series_goes_up() {
        answers_the_second_date(Case::BackAgain).await;
    }

    #[tokio::test]
    async fn an_answer_to_a_date_missing_here_goes_up() {
        answers_the_second_date(Case::Absent).await;
        answers_the_second_date(Case::InvitedAgain).await;
    }

    #[tokio::test]
    async fn an_answer_to_a_date_deleted_here_since_goes_up() {
        answers_the_second_date(Case::DeletedHere).await;
    }

    /// Changes or deletes the second date of a series, as the app does, and
    /// runs two cycles, before which the server's series changed as `there`
    /// says. Gives what went up, what became of the change, what Settings says
    /// and how many conflicts were told of.
    async fn one_changed_date(
        there: Option<(&'static str, &'static str)>,
        title: Option<&'static str>,
        failed: bool,
    ) -> (Vec<String>, String, Option<String>, usize) {
        let served = Served::new().await;
        let (db, server, cycle) = (&served.db, &served.server, served.cycle());
        let mut lists = HashMap::new();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        let action = db
            .write(move |conn| {
                let (event_id, starts_at): (i64, i64) = conn.query_row(
                    "SELECT id, starts_at FROM calendar_events WHERE ical_uid = 'work@server'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let change = serde_json::to_value(QueuedOccurrence {
                    event_id,
                    occurrence: starts_at + 86_400_000,
                    change: title.map(|title| OccurrenceChange {
                        summary: Some(title.to_owned()),
                        ..OccurrenceChange::default()
                    }),
                    at: 1,
                    schedule: false,
                })?;
                let kind = OCCURRENCE_KIND;
                let action = repo::actions::enqueue(conn, 1, kind, None, None, &change, None)?;
                assert!(keep_waiting_occurrences(conn, 1)?);
                if failed {
                    repo::actions::set_state(conn, action, "failed", Some("refused"))?;
                }
                Ok(action)
            })
            .await
            .unwrap();
        if let Some((from, to)) = there {
            server.rewrite(from, to);
        }
        let mut events = served.bus.subscribe();
        for _ in 0..2 {
            cycle.run(&mut lists, Check::Asked).await.unwrap();
        }
        let mut told = 0;
        while let Ok(event) = events.try_recv() {
            told += usize::from(matches!(event, CoreEvent::CalendarConflict { .. }));
        }
        let (state, error) = db
            .read(move |conn| {
                let state = repo::actions::get(conn, action)?.unwrap().state;
                let error = repo::caldav::list_connections(conn)?.remove(0).last_error;
                Ok((state, error))
            })
            .await
            .unwrap();
        let puts = server.puts.lock().unwrap().clone();
        (puts, state, error, told)
    }

    /// Dates changed here that their series no longer has, as when it was
    /// moved on the server, stay as events of their own on this device, once
    /// each, whether they waited or had failed for good (#2052).
    #[tokio::test]
    async fn dates_a_moved_series_no_longer_has_are_kept_on_this_device() {
        use crate::caldav::listing::tests::{Server, connected, serve};
        const HOUR: i64 = 3_600_000;
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let server = Arc::new(Server::with(&["work"]));
        connected(&db, &serve(server.clone()).await).await;
        let credentials: CredentialStoreHandle = Arc::new(MemoryStore::default());
        credentials
            .store(1, Slot::CaldavPassword(1), "secret")
            .unwrap();
        let tokens = TokenProvider::new(
            credentials.clone(),
            Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let mut lists = HashMap::new();
        cycle.run(&mut lists, Check::Asked).await.unwrap();
        // The series starts at 9:00 each day. It did at 8:00 when these were
        // changed.
        let (series, second) = db
            .write(|conn| {
                let (event_id, starts_at): (i64, i64) = conn.query_row(
                    "SELECT id, starts_at FROM calendar_events WHERE ical_uid = 'work@server'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let second = starts_at + 23 * HOUR;
                let day = 24 * HOUR;
                let changed = |title: Option<&str>, starts_at| {
                    Some(OccurrenceChange {
                        summary: title.map(str::to_owned),
                        starts_at,
                        ..OccurrenceChange::default()
                    })
                };
                for (occurrence, change, state) in [
                    (second, changed(Some("Outside"), None), "pending"),
                    (
                        second + day,
                        changed(None, Some(second + day - HOUR)),
                        "failed",
                    ),
                    (second + 2 * day, None, "pending"),
                    (second + 3 * day, None, "failed"),
                ] {
                    let payload = serde_json::to_value(QueuedOccurrence {
                        event_id,
                        occurrence,
                        change,
                        at: 1,
                        schedule: false,
                    })?;
                    let id = repo::actions::enqueue(
                        conn,
                        1,
                        OCCURRENCE_KIND,
                        None,
                        None,
                        &payload,
                        None,
                    )?;
                    repo::actions::set_state(conn, id, state, Some("refused"))?;
                }
                Ok((event_id, second))
            })
            .await
            .unwrap();
        server.seen();
        let mut told = bus.subscribe();
        for round in 0..2 {
            cycle.run(&mut lists, Check::Asked).await.unwrap();
            let mut conflicts = Vec::new();
            while let Ok(event) = told.try_recv() {
                if let CoreEvent::CalendarConflict {
                    event_id,
                    summary,
                    kept,
                } = event
                {
                    conflicts.push((event_id, summary, kept));
                }
            }
            let once = (series, Some("From the server".to_owned()), true);
            assert_eq!(conflicts, if round == 0 { vec![once] } else { Vec::new() });
            let (copies, open, error) = db
                .read(move |conn| {
                    let copies = conn
                        .prepare(
                            "SELECT summary, starts_at, ends_at, rrule IS NULL, account_id
                             FROM calendar_events WHERE calendar_id IS NULL ORDER BY starts_at",
                        )?
                        .query_map([], |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                            ))
                        })?
                        .collect::<rusqlite::Result<Vec<(String, i64, i64, bool, i64)>>>()?;
                    let error = repo::caldav::list_connections(conn)?.remove(0).last_error;
                    Ok((
                        copies,
                        repo::actions::open_occurrences(conn, series)?,
                        error,
                    ))
                })
                .await
                .unwrap();
            let moved = second + 23 * HOUR;
            assert_eq!(
                copies,
                [
                    (
                        "Outside (conflict copy)".to_owned(),
                        second,
                        second + HOUR,
                        true,
                        0
                    ),
                    (
                        "From the server (conflict copy)".to_owned(),
                        moved,
                        moved + HOUR,
                        true,
                        0
                    ),
                ]
            );
            assert!(open.is_empty(), "{open:?}");
            assert_eq!(error, None);
            db.write(|conn| {
                conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
                Ok(())
            })
            .await
            .unwrap();
        }
        // The copies never go up, and the dates deleted here are gone.
        assert!(server.puts.lock().unwrap().is_empty());
        cycle.end_of_a_series(&server, &mut lists, series).await;
    }

    impl Cycle<'_> {
        /// The rest of the test above: then dates that the series does have
        /// are changed here, and the server deletes it (#2059).
        async fn end_of_a_series(
            &self,
            server: &crate::caldav::listing::tests::Server,
            lists: &mut HashMap<i64, Lists>,
            series: i64,
        ) {
            const HOUR: i64 = 3_600_000;
            const DAY: i64 = 24 * HOUR;
            let first = self
                .db
                .write(move |conn| {
                    conn.execute("DELETE FROM calendar_events WHERE calendar_id IS NULL", [])?;
                    let first: i64 = conn.query_row(
                        "SELECT starts_at FROM calendar_events WHERE id = ?1",
                        [series],
                        |row| row.get(0),
                    )?;
                    let change = |title: Option<&str>, starts_at| {
                        Some(OccurrenceChange {
                            summary: title.map(str::to_owned),
                            starts_at,
                            ..OccurrenceChange::default()
                        })
                    };
                    for (occurrence, change, state) in [
                        (first, change(Some("Outside"), None), "pending"),
                        (
                            first + DAY,
                            change(None, Some(first + DAY + HOUR)),
                            "pending",
                        ),
                        (first + 2 * DAY, change(Some("Inside"), None), "failed"),
                        (first + 3 * DAY, None, "pending"),
                    ] {
                        let payload = serde_json::to_value(QueuedOccurrence {
                            event_id: series,
                            occurrence,
                            change,
                            at: 1,
                            schedule: false,
                        })?;
                        let kind = OCCURRENCE_KIND;
                        let id = repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)?;
                        repo::actions::set_state(conn, id, state, Some("refused"))?;
                    }
                    keep_waiting_occurrences(conn, 1)?;
                    Ok(first)
                })
                .await
                .unwrap();
            // The server names the series all the while, and says to each
            // change that it doesn't have it. That shows only once it is final.
            *server.refuses.lock().unwrap() = Some((404, ""));
            for attempts in [0, MAX_ATTEMPTS - 1] {
                self.db
                    .write(move |conn| {
                        conn.execute(
                            "UPDATE pending_actions SET attempts = ?1, not_before = NULL
                             WHERE state = 'pending'",
                            [attempts],
                        )?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                self.run(lists, Check::Asked).await.unwrap();
                let (left, error) = self
                    .db
                    .read(move |conn| {
                        let left = conn
                            .prepare(
                                "SELECT state, attempts FROM pending_actions
                                 WHERE last_error = ?1",
                            )?
                            .query_map([crate::caldav::gone_dates::SERIES_GONE], |row| {
                                Ok((row.get(0)?, row.get(1)?))
                            })?
                            .collect::<rusqlite::Result<Vec<(String, i64)>>>()?;
                        let error: Option<String> = conn.query_row(
                            "SELECT last_error FROM calendar_connections",
                            [],
                            |row| row.get(0),
                        )?;
                        Ok((left, error))
                    })
                    .await
                    .unwrap();
                let last = attempts > 0;
                let state = if last { "failed" } else { "pending" };
                assert_eq!(left.len(), 2, "{left:?}");
                assert!(left.iter().all(|(now, _)| now == state), "{left:?}");
                assert_eq!(error.is_some(), last, "{error:?}");
            }
            *server.emptied.lock().unwrap() = true;
            let mut told = self.bus.subscribe();
            for round in 0..2 {
                self.run(lists, Check::Asked).await.unwrap();
                let mut deleted = Vec::new();
                while let Ok(event) = told.try_recv() {
                    assert!(!matches!(event, CoreEvent::CalendarConflict { .. }));
                    if let CoreEvent::ChangedSeriesDeleted { event_id, summary } = event {
                        deleted.push((event_id, summary));
                    }
                }
                let once = (series, Some("From the server".to_owned()));
                assert_eq!(deleted, if round == 0 { vec![once] } else { Vec::new() });
                let (events, open) = self
                    .db
                    .read(move |conn| {
                        let events = conn
                            .prepare(
                                "SELECT summary, starts_at, ends_at FROM calendar_events
                                 ORDER BY starts_at",
                            )?
                            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                            .collect::<rusqlite::Result<Vec<(String, i64, i64)>>>()?;
                        Ok((events, repo::actions::open_occurrences(conn, series)?))
                    })
                    .await
                    .unwrap();
                let kept = |title: &str, at| (format!("{title} (conflict copy)"), at, at + HOUR);
                assert_eq!(
                    events,
                    [
                        kept("Outside", first),
                        kept("From the server", first + DAY + HOUR),
                        kept("Inside", first + 2 * DAY),
                    ]
                );
                assert!(open.is_empty(), "{open:?}");
            }
            assert!(server.puts.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn graph_occurrence_actions_wait_for_create_and_instances_then_really_patch() {
        use crate::graph::test_server::{MockGraph, Response};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let (cfg, action) = db.write(|conn| {
            let cfg = add_connection(conn, 1, CalendarConnectionKind::Microsoft);
            let calendar = repo::caldav::upsert_calendar(
                conn, &cfg, "calendar-1", Some("Outlook"), None, false,
            )?;
            let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:local@test\r\n\
                DTSTART:20261207T090000Z\r\nDTEND:20261207T100000Z\r\n\
                SUMMARY:Weekly\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
            let start = crate::calendar::parse_dt("20261207T090000Z").unwrap().0;
            let master = repo::calendar::insert_local(
                conn, 1, Some(calendar), "local@test", "Weekly", None, None, None, None,
                "me@test.dev", &[], start, start + 3_600_000, false,
            )?;
            conn.execute(
                "UPDATE calendar_events SET rrule = 'FREQ=WEEKLY;COUNT=4', ical_raw = ?2 WHERE id = ?1",
                rusqlite::params![master, raw],
            )?;
            let queued = QueuedOccurrence {
                event_id: master,
                occurrence: crate::calendar::parse_dt("20261214T090000Z").unwrap().0,
                at: 1,
                change: Some(OccurrenceChange {
                    summary: Some("Changed before upload".into()), ..Default::default()
                }),
                schedule: false,
            };
            let action = repo::actions::enqueue(
                conn, 1, OCCURRENCE_KIND, None, None, &serde_json::to_value(queued)?, None,
            )?;
            Ok((cfg, repo::actions::get(conn, action)?.unwrap()))
        }).await.unwrap();
        let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let mut mock = MockGraph::start(vec![
            Response::json(json!({"value":[]})),
            Response::json(json!({"value":[{
                "id":"real-instance", "originalStart":"2026-12-14T09:00:00Z",
            }]})),
            Response::json(json!({"id":"real-instance"})),
        ])
        .await;
        let work = vec![(
            cfg,
            Session::Graph {
                token: mock.token.clone(),
            },
            Vec::new(),
        )];
        let before_create = cycle.change_occurrence(&work, &action).await;
        assert!(matches!(Outcome::of(&before_create), Outcome::Waiting(_)));
        db.write(|conn| {
            conn.execute(
                "UPDATE calendar_events SET caldav_href = 'created-master'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let not_found_yet = cycle.change_occurrence(&work, &action).await;
        assert!(matches!(Outcome::of(&not_found_yet), Outcome::Waiting(_)));
        settle(&db, vec![(action.id, 0, Outcome::of(&not_found_yet))])
            .await
            .unwrap();
        let id = action.id;
        let waiting = db
            .read(move |conn| repo::actions::get(conn, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(waiting.state, "pending");
        assert_eq!(
            waiting.attempts, 0,
            "propagation delay must not consume a retry"
        );
        let changed = cycle.change_occurrence(&work, &waiting).await;
        assert!(matches!(changed, Ok(true)));
        settle(&db, vec![(action.id, 0, Outcome::of(&changed))])
            .await
            .unwrap();
        assert_eq!(
            db.read(move |conn| repo::actions::get(conn, id))
                .await
                .unwrap()
                .unwrap()
                .state,
            "done"
        );
        let requests = mock.finish().await;
        assert_eq!(
            requests.len(),
            3,
            "no HTTP request before create, no successful no-op"
        );
        assert_eq!(requests[2].method, "PATCH");
        assert_eq!(requests[2].path, "/v1.0/me/events/real-instance");
        assert_eq!(requests[2].body, json!({"subject":"Changed before upload"}));
    }

    /// Settings says why an answer was turned down until one goes through,
    /// so it hears of that one, also when it does so at once.
    #[tokio::test]
    async fn an_answer_that_went_through_is_announced() {
        let dir = tempfile::tempdir().unwrap();
        let mail_db = Db::open(&dir.path().join("mail.db")).unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let held = db
            .write(|conn| {
                let cfg = add_connection(conn, 1, CalendarConnectionKind::Generic);
                let url = "https://dav.example.com/cal/planning/";
                let calendar = repo::caldav::upsert_calendar(conn, &cfg, url, None, None, false)?;
                conn.execute(
                    "INSERT INTO calendar_events (account_id, ical_uid, starts_at, calendar_id)
                     VALUES (1, 'held', 1000, ?1)",
                    [calendar],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .await
            .unwrap();
        let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let mut events = bus.subscribe();
        let cycle = Cycle {
            db: &db,
            mail_db: &mail_db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        // That its server has no password is told once, so an answer that waits
        // for one tells nothing new. One to an event that is gone is through.
        cycle.run(&mut HashMap::new(), Check::Asked).await.unwrap();
        events.try_recv().unwrap();
        let gone = held + 1;
        for (event_id, announced) in [(held, false), (gone, true)] {
            db.write(move |conn| {
                let payload = serde_json::json!({
                    "eventId": event_id, "partstat": "ACCEPTED",
                    "attendee": "me@test.dev", "notify": true,
                });
                repo::actions::enqueue(conn, 1, ANSWER_KIND, None, None, &payload, None)
            })
            .await
            .unwrap();
            cycle.run(&mut HashMap::new(), Check::Asked).await.unwrap();
            let told = events.try_recv();
            assert_eq!(
                matches!(told, Ok(CoreEvent::CalendarUpdated { account_id: 1 })),
                announced,
                "{told:?}"
            );
        }
    }

    #[tokio::test]
    async fn graph_rejected_occurrence_patches_keep_the_action_and_confirmed_server_copy() {
        use crate::graph::test_server::{MockGraph, Response};
        use serde_json::json;
        for status in [400, 403, 500] {
            let dir = tempfile::tempdir().unwrap();
            let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
            let (cfg, action, before_master, before_instance) =
                queued_graph_occurrence_fixture(&db, true, 0).await;
            let before_instance = before_instance.unwrap();
            let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
            let tokens = TokenProvider::new(
                credentials.clone(),
                std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
            );
            let bus = EventBus::new();
            let mut events = bus.subscribe();
            let cycle = Cycle {
                db: &db,
                mail_db: &db,
                bus: &bus,
                tokens: &tokens,
                credentials: &credentials,
                account_id: 1,
                metered: false,
                in_front: true,
            };
            let mut mock = MockGraph::start(vec![Response {
                status,
                body: json!({"error":{"code":"RejectedPatch", "message":"PATCH rejected by mock"}}),
            }])
            .await;
            let work = vec![(
                cfg,
                Session::Graph {
                    token: mock.token.clone(),
                },
                Vec::new(),
            )];
            let result = cycle.change_occurrence(&work, &action).await;
            let requests = mock.finish().await;
            assert!(
                result.is_err(),
                "HTTP {status} must not report a successful change"
            );
            let connection_id = work[0].0.id;
            let expected_error = error_text(result.as_ref().unwrap_err());
            db.read(move |conn| {
                assert_eq!(
                    repo::caldav::get_connection(conn, connection_id)?
                        .unwrap()
                        .last_error,
                    Some(expected_error),
                    "rejected occurrence changes must be visible in account settings"
                );
                Ok(())
            })
            .await
            .unwrap();
            assert!(matches!(
                events.try_recv(),
                Ok(CoreEvent::CalendarUpdated { account_id: 1 })
            ));
            let outcome = Outcome::of(&result);
            if status == 403 {
                assert!(
                    matches!(outcome, Outcome::Waiting(_)),
                    "consent failure must wait"
                );
            } else {
                assert!(
                    matches!(outcome, Outcome::Failed(_)),
                    "HTTP {status} must record failure"
                );
            }
            settle(&db, vec![(action.id, action.attempts, outcome)])
                .await
                .unwrap();
            let action_id = action.id;
            let master_id = before_master.event.id;
            let instance_id = before_instance.event.id;
            db.read(move |conn| {
                let waiting = repo::actions::get(conn, action_id)?.unwrap();
                assert_eq!(waiting.state, "pending", "HTTP {status} must not settle the action as done");
                assert_eq!(waiting.attempts, if status == 403 { 0 } else { 1 });
                assert!(waiting.not_before.is_some(), "a rejected action must be scheduled for retry");
                assert_eq!(waiting.payload, action.payload, "retry must retain the user's intent");
                let error: Option<String> = conn.query_row(
                    "SELECT last_error FROM pending_actions WHERE id = ?1", [action_id], |row| row.get(0),
                )?;
                assert!(error.is_some_and(|error| !error.is_empty()));
                let after = repo::calendar::sync_row_for(conn, instance_id)?.unwrap();
                assert_eq!(after.event.summary, before_instance.event.summary);
                assert_eq!(after.event.description, before_instance.event.description);
                assert_eq!(after.event.starts_at, before_instance.event.starts_at);
                assert_eq!(after.event.ends_at, before_instance.event.ends_at);
                assert_eq!(after.ical_raw, before_instance.ical_raw,
                    "HTTP {status} must not replace the last confirmed HTML/categories/instance copy");
                assert_eq!(after.etag, before_instance.etag);
                assert_eq!(after.sequence, before_instance.sequence);
                assert_eq!(after.edited, before_instance.edited);
                let master = repo::calendar::sync_row_for(conn, master_id)?.unwrap();
                assert_eq!(master.ical_raw, before_master.ical_raw,
                    "a provider rejection must not discard the local pending override");
                Ok(())
            }).await.unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].method, "PATCH");
            assert_eq!(requests[0].path, "/v1.0/me/events/confirmed-instance");
            assert_eq!(requests[0].body, json!({"subject":"Pending local edit"}));
        }
    }

    /// How deleting the second date of a series went in Outlook, which had
    /// nothing at its place before and after a sync and answered the rest in
    /// turn. Also what was asked after the two looks at its place, and the
    /// error that the connection shows.
    async fn deleted_graph_date(
        place: crate::graph::test_server::Response,
        rest: Vec<crate::graph::test_server::Response>,
    ) -> (
        Result<bool>,
        Vec<crate::graph::test_server::Request>,
        Option<String>,
    ) {
        use crate::graph::test_server::{MockGraph, Response};
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let (cfg, mut action, master, _) = queued_graph_occurrence_fixture(&db, false, 0).await;
        let calendar_id = master.event.calendar_id.unwrap();
        let connection_id = cfg.id;
        action.payload["change"] = serde_json::Value::Null;
        let (id, payload) = (action.id, action.payload.to_string());
        db.write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET payload = ?2 WHERE id = ?1",
                rusqlite::params![id, payload],
            )?;
            // A sync from before the deletion says nothing of it.
            repo::caldav::set_sync_state(conn, calendar_id, None, None, 1)
        })
        .await
        .unwrap();
        let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db: &db,
            mail_db: &db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let before = Response {
            status: place.status,
            body: place.body.clone(),
        };
        let mut mock = MockGraph::start([before, place].into_iter().chain(rest).collect()).await;
        let token = mock.token.clone();
        let work = vec![(cfg, Session::Graph { token }, Vec::new())];
        let result = cycle.change_occurrence(&work, &action).await;
        assert!(
            matches!(result, Err(CoreError::Offline)),
            "before a sync: {result:?}"
        );
        db.write(move |conn| {
            let now = crate::models::now_ms();
            repo::caldav::set_sync_state(conn, calendar_id, None, None, now)
        })
        .await
        .unwrap();
        let result = cycle.change_occurrence(&work, &action).await;
        let told = db
            .read(move |conn| repo::caldav::get_connection(conn, connection_id))
            .await
            .unwrap()
            .unwrap()
            .last_error;
        let asked = mock.finish().await.split_off(2);
        (result, asked, told)
    }

    /// A date deleted here that Outlook doesn't have either is done once a
    /// sync has finished, and waits until then (#2184). The series says
    /// whether it has the date.
    #[tokio::test]
    async fn graph_dates_deleted_on_both_sides_are_done_after_a_complete_pull() {
        use crate::graph::test_server::Response;
        use serde_json::json;
        let nothing = || Response::json(json!({ "value": [] }));
        let missing = || Response {
            status: 404,
            body: json!({"error": {"code": "ErrorItemNotFound", "message": "not found"}}),
        };
        let other = json!([{
            "id": "third", "type": "exception", "originalStart": "2026-12-21T09:00:00Z",
        }]);
        let cancelled = json!({
            "recurrence": { "range": { "recurrenceTimeZone": "UTC" } },
            "cancelledOccurrences": ["OID.created-master.2026-12-14"],
        });
        // The series is asked for at the calendar's address too before it
        // counts as gone.
        let none_changed = || Response::json(json!({ "exceptionOccurrences": [] }));
        for (case, rest) in [
            ("the series is gone", vec![missing(), missing()]),
            ("only its calendar has it", vec![missing(), none_changed()]),
        ] {
            let (result, asked, _) = deleted_graph_date(missing(), rest).await;
            assert!(matches!(result, Ok(false)), "{case}: {result:?}");
            let second = &asked[1].path;
            assert!(
                second.starts_with("/v1.0/me/calendars/calendar-1/events/created-master?"),
                "{case}: {second}"
            );
        }
        for (case, place, series) in [
            (
                "no date was changed",
                nothing(),
                Response::json(json!({ "exceptionOccurrences": [] })),
            ),
            (
                "another date was changed",
                nothing(),
                Response::json(json!({ "exceptionOccurrences": other })),
            ),
            (
                "it is named as cancelled",
                nothing(),
                Response::json(cancelled),
            ),
        ] {
            let (result, asked, told) = deleted_graph_date(place, vec![series]).await;
            assert!(matches!(result, Ok(false)), "{case}: {result:?}");
            assert_eq!(told, None, "{case}");
            assert_eq!(asked.len(), 1, "{case}");
            assert_eq!(asked[0].method, "GET", "{case}");
            let path = &asked[0].path;
            assert!(
                path.starts_with("/v1.0/me/events/created-master?")
                    && path.contains("expand=exceptionOccurrences"),
                "{case}: {path}"
            );
        }
    }

    /// A date that was moved far away in Outlook isn't at its place, but the
    /// series still has it, so the deletion reaches it there.
    #[tokio::test]
    async fn a_graph_date_moved_far_away_is_deleted_where_it_is() {
        use crate::graph::test_server::Response;
        use serde_json::json;
        let series = json!({ "exceptionOccurrences": [
            { "id": "third", "type": "exception", "originalStart": "2026-12-21T09:00:00Z" },
            {
                "id": "moved", "type": "exception", "originalStart": "2026-12-14T09:00:00Z",
                "start": { "dateTime": "2027-03-02T09:00:00.0000000", "timeZone": "UTC" },
            },
        ]});
        let gone = Response {
            status: 204,
            body: serde_json::Value::Null,
        };
        let rest = vec![Response::json(series), gone];
        let place = Response::json(json!({ "value": [] }));
        let (result, asked, _) = deleted_graph_date(place, rest).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(asked[1].method, "DELETE");
        assert_eq!(asked[1].path, "/v1.0/me/events/moved");
    }

    /// An answer that leaves open whether Outlook has the date doesn't end
    /// its deletion.
    #[tokio::test]
    async fn a_graph_date_nobody_could_tell_of_is_tried_again() {
        use crate::graph::test_server::Response;
        use serde_json::json;
        let failed = || Response {
            status: 503,
            body: json!({"error": {"code": "ServiceUnavailable", "message": "later"}}),
        };
        let more = "https://graph.microsoft.com/v1.0/pages/more";
        let nothing = || json!({ "value": [] });
        let missing = Response {
            status: 404,
            body: json!({"error": {"code": "ErrorItemNotFound", "message": "not found"}}),
        };
        let changed = Response::json(json!({ "exceptionOccurrences": [
            { "id": "moved", "type": "exception", "originalStart": "2026-12-14T09:00:00Z" },
        ]}));
        let rest = vec![missing, changed];
        let (result, asked, _) = deleted_graph_date(Response::json(nothing()), rest).await;
        assert!(matches!(Outcome::of(&result), Outcome::Failed(_)));
        assert!(asked.iter().all(|asked| asked.method == "GET"));
        for (case, place, rest) in [
            ("the series can't be read", nothing(), failed()),
            (
                "no word of the changed dates",
                nothing(),
                Response::json(json!({ "id": "created-master" })),
            ),
            (
                "more changed dates than were given",
                nothing(),
                Response::json(json!({
                    "exceptionOccurrences": [], "exceptionOccurrences@odata.nextLink": more,
                })),
            ),
            (
                "a changed date without its original start",
                nothing(),
                Response::json(json!({ "exceptionOccurrences": [{ "id": "one" }] })),
            ),
        ] {
            let (result, _, _) = deleted_graph_date(Response::json(place), vec![rest]).await;
            assert!(
                result.is_err() && !matches!(result, Err(CoreError::Offline)),
                "{case}: {result:?}"
            );
            assert!(matches!(Outcome::of(&result), Outcome::Failed(_)), "{case}");
        }
    }

    /// Nor does a list of dates whose second page couldn't be read.
    #[tokio::test]
    async fn a_graph_date_on_a_page_that_failed_is_tried_again() {
        use crate::graph::test_server::{MockGraph, Response};
        use serde_json::json;
        let mut mock = MockGraph::start(vec![
            Response::json(json!({
                "value": [],
                "@odata.nextLink": "https://graph.microsoft.com/v1.0/pages/more",
            })),
            Response {
                status: 503,
                body: json!({"error": {"code": "ServiceUnavailable", "message": "later"}}),
            },
        ])
        .await;
        let at = crate::calendar::parse_dt("20261214T090000Z").unwrap().0;
        let owner = crate::net::proxy::Owner::Account(1);
        let found =
            crate::graph::occurrence_id(owner, &mock.token, "created-master", at, at, false).await;
        assert!(found.is_err(), "{found:?}");
        mock.finish().await;
    }

    #[tokio::test]
    async fn graph_missing_instances_wait_for_a_complete_pull_then_exhaust_bounded_retries() {
        use crate::graph::test_server::{MockGraph, Response};
        use serde_json::json;
        for status in [200, 404] {
            let dir = tempfile::tempdir().unwrap();
            let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
            let (cfg, action, before_master, _) =
                queued_graph_occurrence_fixture(&db, false, MAX_ATTEMPTS - 2).await;
            let calendar_id = before_master.event.calendar_id.unwrap();
            db.write(move |conn| {
                // A pull at the queue timestamp is not newer than the edit.
                repo::caldav::set_sync_state(conn, calendar_id, None, None, 1)
            })
            .await
            .unwrap();
            let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
            let tokens = TokenProvider::new(
                credentials.clone(),
                std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
            );
            let bus = EventBus::new();
            let mut events = bus.subscribe();
            let cycle = Cycle {
                db: &db,
                mail_db: &db,
                bus: &bus,
                tokens: &tokens,
                credentials: &credentials,
                account_id: 1,
                metered: false,
                in_front: true,
            };
            let body = if status == 404 {
                json!({"error":{"code":"ErrorItemNotFound", "message":"instance not visible yet"}})
            } else {
                json!({"value":[{
                    "id":"a-different-occurrence", "originalStart":"2026-12-21T09:00:00Z",
                }]})
            };
            let mut mock = MockGraph::start(vec![
                Response { status, body: body.clone() },
                Response::json(json!({
                    "value":[], "@odata.nextLink":"https://graph.microsoft.com/v1.0/pages/incomplete",
                })),
                Response {
                    status: 500,
                    body: json!({"error":{"code":"InternalServerError", "message":"pull incomplete"}}),
                },
                Response { status, body: body.clone() },
                Response::json(json!({
                    "value":[], "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/complete",
                })),
                Response { status, body: body.clone() },
                Response { status, body },
            ]).await;
            let mut work = vec![(
                cfg,
                Session::Graph {
                    token: mock.token.clone(),
                },
                Vec::new(),
            )];
            let result = cycle.change_occurrence(&work, &action).await;
            assert!(
                result.is_err(),
                "an unresolved instance must not be a successful no-op"
            );
            let outcome = Outcome::of(&result);
            assert!(
                matches!(outcome, Outcome::Waiting(_)),
                "HTTP {status} without a reachable matching instance must wait, got {outcome:?}"
            );
            let connection_id = work[0].0.id;
            db.read(move |conn| {
                assert!(
                    repo::caldav::get_connection(conn, connection_id)?
                        .unwrap()
                        .last_error
                        .is_none(),
                    "materialization grace is not an actionable connection error"
                );
                Ok(())
            })
            .await
            .unwrap();
            assert!(matches!(
                events.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ));
            settle(&db, vec![(action.id, action.attempts, outcome)])
                .await
                .unwrap();
            let incomplete = cycle
                .sync_connection(
                    &work[0].0,
                    &work[0].1,
                    &[],
                    "me@test.dev",
                    false,
                    &mut Known::default(),
                )
                .await
                .unwrap()
                .0;
            assert!(incomplete.calendar_error.is_some());
            db.read(move |conn| {
                assert_eq!(
                    repo::caldav::get_calendar(conn, calendar_id)?
                        .unwrap()
                        .last_synced_at,
                    Some(1),
                    "an incomplete pull must not end propagation grace"
                );
                Ok(())
            })
            .await
            .unwrap();
            let result = cycle.change_occurrence(&work, &action).await;
            assert!(matches!(Outcome::of(&result), Outcome::Waiting(_)));
            settle(
                &db,
                vec![(action.id, action.attempts, Outcome::of(&result))],
            )
            .await
            .unwrap();
            let id = action.id;
            db.read(move |conn| {
                let waiting = repo::actions::get(conn, id)?.unwrap();
                assert_eq!(waiting.state, "pending");
                assert_eq!(
                    waiting.attempts,
                    MAX_ATTEMPTS - 2,
                    "an equal checkpoint or incomplete newer pull must not consume a try"
                );
                assert!(waiting.not_before.is_some());
                Ok(())
            })
            .await
            .unwrap();
            cycle
                .sync_connection(
                    &work[0].0,
                    &work[0].1,
                    &[],
                    "me@test.dev",
                    false,
                    &mut Known::default(),
                )
                .await
                .unwrap();
            let id = action.id;
            let master_id = before_master.event.id;
            for attempt in [MAX_ATTEMPTS - 2, MAX_ATTEMPTS - 1] {
                if attempt == MAX_ATTEMPTS - 1 {
                    // The next cycle starts with this error in its snapshot,
                    // then a successful pull clears it before the same action
                    // fails again. That failure must restore the visible error.
                    work[0].0 = db
                        .read(move |conn| repo::caldav::get_connection(conn, connection_id))
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(work[0].0.last_error.is_some());
                    assert!(cycle.record(connection_id, None).await.unwrap());
                }
                let result = cycle.change_occurrence(&work, &action).await;
                let outcome = Outcome::of(&result);
                assert!(
                    matches!(&outcome, Outcome::Failed(message) if message.contains("reopen the series")),
                    "HTTP {status} missing after a complete newer pull must count a retry: {outcome:?}"
                );
                assert!(
                    matches!(
                        events.try_recv(),
                        Ok(CoreEvent::CalendarUpdated { account_id: 1 })
                    ),
                    "a newly recorded occurrence error must reach settings through CalendarUpdated"
                );
                settle(&db, vec![(id, attempt, outcome)]).await.unwrap();
                let expected_payload = action.payload.clone();
                db.read(move |conn| {
                    let retained = repo::actions::get(conn, id)?.unwrap();
                    assert_eq!(
                        retained.state,
                        if attempt + 1 == MAX_ATTEMPTS {
                            "failed"
                        } else {
                            "pending"
                        }
                    );
                    assert_eq!(retained.attempts, MAX_ATTEMPTS - 1);
                    assert!(retained.not_before.is_some());
                    assert_eq!(
                        retained.payload, expected_payload,
                        "keep the user's intent even after exhaustion"
                    );
                    let error: String = conn.query_row(
                        "SELECT last_error FROM pending_actions WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )?;
                    assert!(error.contains("Outlook no longer contains this occurrence"));
                    assert!(error.contains("reopen the series"));
                    assert_eq!(
                        repo::caldav::get_connection(conn, connection_id)?
                            .unwrap()
                            .last_error,
                        Some(error),
                        "the visible connection error must survive an otherwise successful pull"
                    );
                    Ok(())
                })
                .await
                .unwrap();
            }
            // A subsequent successful sync clears transient connection
            // errors. Settings must still show the exhausted action.
            assert!(cycle.record(connection_id, None).await.unwrap());
            db.read(move |conn| {
                assert!(
                    repo::actions::due_calendar(conn, 1, i64::MAX, 50)?
                        .iter()
                        .all(|due| due.id != id),
                    "an exhausted missing-instance action must stop retrying"
                );
                let after = repo::calendar::sync_row_for(conn, master_id)?.unwrap();
                let raw = after.ical_raw.as_deref().unwrap();
                assert!(
                    before_master
                        .ical_raw
                        .unwrap()
                        .contains("Pending local edit")
                );
                assert!(!raw.contains("Pending local edit"));
                assert!(!crate::calendar::editor::read(raw, &after.ical_uid, None).has_overrides);
                assert_eq!(after.event.rrule, before_master.event.rrule);
                assert!(repo::caldav::list_connections(conn)?.iter().any(|c| c.id
                    == connection_id
                    && c.last_error.as_deref().is_some_and(|e| {
                        e.contains("Outlook no longer contains this occurrence")
                    })));
                let count: i64 =
                    conn.query_row("SELECT COUNT(*) FROM calendar_events", [], |row| row.get(0))?;
                assert_eq!(count, 1, "never invent or patch a different occurrence");
                Ok(())
            })
            .await
            .unwrap();
            let requests = mock.finish().await;
            assert_eq!(requests.len(), 7);
            assert!(
                requests.iter().all(|request| request.method == "GET"),
                "never PATCH or DELETE a different occurrence"
            );
            for index in [0, 3, 5, 6] {
                assert!(
                    requests[index]
                        .path
                        .starts_with("/v1.0/me/events/created-master/instances?")
                );
            }
        }
    }

    #[tokio::test]
    async fn graph_precreate_pull_does_not_end_grace_when_the_postcreate_pull_fails() {
        use crate::graph::test_server::{MockGraph, Response};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let (cfg, action, master, _) =
            queued_graph_occurrence_fixture(&db, false, MAX_ATTEMPTS - 1).await;
        let master_id = master.event.id;
        let calendar_id = master.event.calendar_id.unwrap();
        let connection_id = cfg.id;
        let pushes = db.write(move |conn| {
            conn.execute(
                "UPDATE calendar_events SET caldav_href = NULL, dirty = 1, edited_fields = ?2 WHERE id = ?1",
                rusqlite::params![master_id, repo::calendar::EditedFields::ALL.bits()],
            )?;
            let mut routes = crate::caldav::route::pending(conn, 1, &[], &Default::default())?;
            Ok(routes.pushes.remove(&connection_id).unwrap())
        }).await.unwrap();
        assert_eq!(pushes.len(), 1);
        let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let mut events = bus.subscribe();
        let cycle = Cycle {
            db: &db,
            mail_db: &db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let missing = || Response {
            status: 404,
            body: json!({"error":{"code":"ErrorItemNotFound", "message":"not materialized"}}),
        };
        let mut mock = MockGraph::start(vec![
            Response {
                status: 500,
                body: json!({"error":{"code":"InternalServerError", "message":"create failed"}}),
            },
            Response::json(json!({
                "value":[], "@odata.deltaLink":"https://graph.microsoft.com/v1.0/delta/before-create",
            })),
            Response::json(json!({"id":"created-master"})),
            Response {
                status: 500,
                body: json!({"error":{"code":"InternalServerError", "message":"postcreate pull failed"}}),
            },
            missing(), missing(), missing(),
        ]).await;
        let work = vec![(
            cfg,
            Session::Graph {
                token: mock.token.clone(),
            },
            Vec::new(),
        )];
        let before_create = cycle
            .sync_connection(
                &work[0].0,
                &work[0].1,
                &pushes,
                "me@test.dev",
                false,
                &mut Known::default(),
            )
            .await
            .unwrap()
            .0;
        assert!(before_create.calendar_error.is_some());
        let prior_pull = db
            .read(move |conn| {
                assert!(
                    repo::calendar::sync_row_for(conn, master_id)?
                        .unwrap()
                        .caldav_href
                        .is_none()
                );
                Ok(repo::caldav::get_calendar(conn, calendar_id)?
                    .unwrap()
                    .last_synced_at
                    .unwrap())
            })
            .await
            .unwrap();
        let queued: QueuedOccurrence = serde_json::from_value(action.payload.clone()).unwrap();
        assert!(
            prior_pull > queued.at,
            "the failed create still permits a newer successful pull"
        );
        let waiting = cycle.change_occurrence(&work, &action).await;
        assert!(matches!(waiting, Err(CoreError::Offline)));
        settle(
            &db,
            vec![(action.id, action.attempts, Outcome::of(&waiting))],
        )
        .await
        .unwrap();

        let after_create = cycle
            .sync_connection(
                &work[0].0,
                &work[0].1,
                &pushes,
                "me@test.dev",
                false,
                &mut Known::default(),
            )
            .await
            .unwrap()
            .0;
        assert!(after_create.calendar_error.is_some());
        let acknowledged = db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, master_id)?.unwrap();
                assert_eq!(row.caldav_href.as_deref(), Some("created-master"));
                assert_eq!(
                    repo::caldav::get_calendar(conn, calendar_id)?
                        .unwrap()
                        .last_synced_at,
                    Some(prior_pull),
                    "the failed postcreate pull must retain the precreate checkpoint"
                );
                Ok(crate::calendar::parse_ics(row.ical_raw.as_deref().unwrap())
                    .into_iter()
                    .find(|event| event.recurrence_id_ms.is_none())
                    .unwrap()
                    .dtstamp_ms
                    .unwrap())
            })
            .await
            .unwrap();
        let waiting = cycle.change_occurrence(&work, &action).await;
        assert!(
            matches!(waiting, Err(CoreError::Offline)),
            "a precreate checkpoint newer than the action must not consume its last retry"
        );
        settle(
            &db,
            vec![(action.id, action.attempts, Outcome::of(&waiting))],
        )
        .await
        .unwrap();
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));

        // DTSTAMP drops milliseconds: a checkpoint in its acknowledgement
        // second, including the conservative upper boundary, still waits.
        for newer in [false, true] {
            db.write(move |conn| {
                repo::caldav::set_sync_state(
                    conn,
                    calendar_id,
                    None,
                    Some("https://graph.microsoft.com/v1.0/delta/after-create"),
                    acknowledged + 1_000 + i64::from(newer),
                )
            })
            .await
            .unwrap();
            let result = cycle.change_occurrence(&work, &action).await;
            assert_eq!(matches!(&result, Err(CoreError::Offline)), !newer);
            let outcome = Outcome::of(&result);
            assert_eq!(matches!(&outcome, Outcome::Failed(_)), newer);
            settle(&db, vec![(action.id, action.attempts, outcome)])
                .await
                .unwrap();
            let id = action.id;
            let payload = action.payload.clone();
            db.read(move |conn| {
                let retained = repo::actions::get(conn, id)?.unwrap();
                assert_eq!(retained.state, if newer { "failed" } else { "pending" });
                assert_eq!(retained.attempts, MAX_ATTEMPTS - 1);
                assert_eq!(retained.payload, payload);
                let error = repo::caldav::get_connection(conn, connection_id)?
                    .unwrap()
                    .last_error;
                if newer {
                    assert!(error.is_some_and(|error| error.contains("reopen the series")));
                } else {
                    assert!(error.is_none(), "materialization grace must stay silent");
                }
                Ok(())
            })
            .await
            .unwrap();
        }
        assert!(matches!(
            events.try_recv(),
            Ok(CoreEvent::CalendarUpdated { account_id: 1 })
        ));
        let requests = mock.finish().await;
        assert_eq!(requests.len(), 7);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[2].method, "POST");
        assert_eq!(requests[3].path, "/v1.0/delta/before-create");
        for index in [4, 5, 6] {
            assert_eq!(requests[index].method, "GET");
            assert!(
                requests[index]
                    .path
                    .starts_with("/v1.0/me/events/created-master/instances?")
            );
        }
    }

    #[tokio::test]
    async fn graph_confirmed_series_delete_keeps_instances_hidden_when_the_pull_fails() {
        use crate::graph::test_server::{MockGraph, Response};
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::for_tests(dir.path());
        paths.ensure().unwrap();
        Db::open(&paths.db_file())
            .unwrap()
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                Ok(())
            })
            .await
            .unwrap();
        let credentials: CredentialStoreHandle = std::sync::Arc::new(MemoryStore::default());
        let core = crate::Core::start_mail_ui_with_credentials(paths, credentials.clone())
            .await
            .unwrap();
        let db = &core.calendar_db;
        let (cfg, action, master, instance) = queued_graph_occurrence_fixture(db, true, 0).await;
        let master_id = master.event.id;
        let instance_id = instance.unwrap().event.id;
        let calendar_id = master.event.calendar_id.unwrap();
        db.write(move |conn| {
            for (href, start, series) in [
                ("clean-child", "20261207T090000Z", Some("created-master")),
                ("dirty-child", "20261228T090000Z", Some("created-master")),
                ("unrelated", "20261210T090000Z", None),
            ] {
                let recurrence = if series.is_some() {
                    format!("RECURRENCE-ID:{start}\r\n")
                } else {
                    String::new()
                };
                let raw = format!(
                    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
                    UID:{href}\r\nDTSTART:{start}\r\nSUMMARY:{href}\r\n\
                    {recurrence}END:VEVENT\r\nEND:VCALENDAR\r\n"
                );
                let event = crate::calendar::parse_ics(&raw).remove(0);
                repo::calendar::upsert_remote(conn, 1, calendar_id, href, "etag", &raw, &event)?;
                if let Some(series) = series {
                    repo::calendar::set_series_master(
                        conn,
                        calendar_id,
                        href,
                        series,
                        "local@test",
                    )?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
        let from = crate::calendar::parse_dt("20261201T000000Z").unwrap().0;
        let to = crate::calendar::parse_dt("20261221T000000Z").unwrap().0;
        assert_eq!(core.list_events(from, to).await.unwrap().len(), 3);
        core.delete_event(master_id, false).await.unwrap();
        let hidden = core.list_events(from, to).await.unwrap();
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].summary.as_deref(), Some("unrelated"));
        let connection_id = cfg.id;
        let pushes = db
            .read(move |conn| {
                let mut routes = crate::caldav::route::pending(conn, 1, &[], &Default::default())?;
                Ok(routes.pushes.remove(&connection_id).unwrap())
            })
            .await
            .unwrap();
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].row.event.id, master_id);
        // A child edited after routing must retain its pending local content;
        // use the existing delete_by_href policy, not an unconditional cascade.
        let dirty = db
            .write(move |conn| {
                conn.execute(
                    "UPDATE calendar_events SET dirty = 1, summary = 'Keep local child edit',
                 edited_fields = ?2 WHERE caldav_href = ?1",
                    rusqlite::params!["dirty-child", repo::calendar::EditedFields::SUMMARY.bits()],
                )?;
                let id = conn.query_row(
                    "SELECT id FROM calendar_events WHERE caldav_href = 'dirty-child'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok(repo::calendar::sync_row_for(conn, id)?.unwrap())
            })
            .await
            .unwrap();
        let tokens = TokenProvider::new(
            credentials.clone(),
            std::sync::Arc::new(crate::oauth::redirect::LoopbackRedirectBroker::default()),
        );
        let bus = EventBus::new();
        let cycle = Cycle {
            db,
            mail_db: &core.db,
            bus: &bus,
            tokens: &tokens,
            credentials: &credentials,
            account_id: 1,
            metered: false,
            in_front: true,
        };
        let mut mock = MockGraph::start(vec![
            Response { status: 204, body: serde_json::Value::Null },
            Response {
                status: 500,
                body: json!({"error":{"code":"InternalServerError", "message":"pull after DELETE failed"}}),
            },
        ]).await;
        let work = vec![(
            cfg,
            Session::Graph {
                token: mock.token.clone(),
            },
            Vec::new(),
        )];
        let synced = cycle
            .sync_connection(
                &work[0].0,
                &work[0].1,
                &pushes,
                "me@test.dev",
                false,
                &mut Known::default(),
            )
            .await
            .unwrap()
            .0;
        assert!(
            synced.changed,
            "the confirmed DELETE is applied even when its pull fails"
        );
        assert!(
            synced
                .calendar_error
                .is_some_and(|error| error.contains("500"))
        );
        let after = core.list_events(from, to).await.unwrap();
        assert_eq!(
            after.len(),
            1,
            "clean materialized instances must not reappear after removing the master"
        );
        assert_eq!(after[0].id, hidden[0].id);
        assert_eq!(after[0].summary.as_deref(), Some("unrelated"));
        let action_id = action.id;
        let expected_payload = action.payload.clone();
        db.read(move |conn| {
            assert!(repo::calendar::sync_row_for(conn, master_id)?.is_none());
            assert!(repo::calendar::sync_row_for(conn, instance_id)?.is_none());
            assert!(!conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM calendar_events WHERE caldav_href = 'clean-child')",
                [], |row| row.get::<_, bool>(0),
            )?);
            let retained = repo::calendar::sync_row_for(conn, dirty.event.id)?.unwrap();
            assert_eq!(retained.event.summary, dirty.event.summary);
            assert_eq!(retained.ical_raw, dirty.ical_raw);
            assert_eq!(retained.edited, dirty.edited);
            assert!(repo::calendar::dirty_rows(conn, 1)?.iter().any(|row| row.event.id == retained.event.id));
            let waiting = repo::actions::get(conn, action_id)?.unwrap();
            assert_eq!(waiting.state, "inflight", "the push must leave action settlement to the task");
            assert_eq!(waiting.payload, expected_payload);
            assert!(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM pending_actions WHERE kind = 'cal_delete' AND state = 'pending')",
                [], |row| row.get::<_, bool>(0),
            )?);
            Ok(())
        }).await.unwrap();
        let obsolete = cycle.change_occurrence(&work, &action).await;
        assert!(
            matches!(obsolete, Ok(false)),
            "the confirmed whole-series deletion supersedes its queued occurrence"
        );
        settle(
            db,
            vec![(action.id, action.attempts, Outcome::of(&obsolete))],
        )
        .await
        .unwrap();
        db.read(move |conn| {
            let settled = repo::actions::get(conn, action_id)?.unwrap();
            assert_eq!(settled.state, "done");
            assert_eq!(settled.attempts, 0);
            Ok(())
        })
        .await
        .unwrap();
        let requests = mock.finish().await;
        assert_eq!(
            requests.len(),
            2,
            "no PATCH of the obsolete occurrence or deletion of the dirty child"
        );
        assert_eq!(requests[0].method, "DELETE");
        assert_eq!(requests[0].path, "/v1.0/me/events/created-master");
        assert_eq!(requests[1].method, "GET");
    }

    /// An actual inflight occurrence action, with its local override already
    /// saved and optionally a separate, last-confirmed Graph instance.
    async fn queued_graph_occurrence_fixture(
        db: &Db,
        materialized: bool,
        attempts: i64,
    ) -> (
        ConnectionConfig,
        repo::actions::PendingAction,
        repo::calendar::SyncRow,
        Option<repo::calendar::SyncRow>,
    ) {
        db.write(move |conn| {
            let cfg = add_connection(conn, 1, CalendarConnectionKind::Microsoft);
            let calendar = repo::caldav::upsert_calendar(
                conn, &cfg, "calendar-1", Some("Outlook"), None, false,
            )?;
            let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:local@test\r\n\
                DTSTART:20261207T090000Z\r\nDTEND:20261207T100000Z\r\n\
                SUMMARY:Weekly\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
            let start = crate::calendar::parse_dt("20261207T090000Z").unwrap().0;
            let master = repo::calendar::insert_local(
                conn, 1, Some(calendar), "local@test", "Weekly", None, None, None, None,
                "me@test.dev", &[], start, start + 3_600_000, false,
            )?;
            conn.execute(
                "UPDATE calendar_events SET rrule = 'FREQ=WEEKLY;COUNT=4', ical_raw = ?2,
                 caldav_href = 'created-master', dirty = 0 WHERE id = ?1",
                rusqlite::params![master, raw],
            )?;
            let queued = QueuedOccurrence {
                event_id: master,
                occurrence: crate::calendar::parse_dt("20261214T090000Z").unwrap().0,
                at: 1,
                change: Some(OccurrenceChange {
                    summary: Some("Pending local edit".into()), ..Default::default()
                }),
                schedule: false,
            };
            let local = queued.applied(raw, "local@test", false).unwrap();
            repo::calendar::set_occurrence_copy(conn, master, None, &local)?;
            let instance = if materialized {
                let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:confirmed-instance\r\n\
                    DTSTART:20261214T090000Z\r\nDTEND:20261214T100000Z\r\n\
                    RECURRENCE-ID:20261214T090000Z\r\nSUMMARY:Confirmed server title\r\n\
                    DESCRIPTION:Confirmed description\r\nX-ALT-DESC;FMTTYPE=text/html:<p>Confirmed description</p>\r\n\
                    CATEGORIES:Server category\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
                let event = crate::calendar::parse_ics(raw).remove(0);
                repo::calendar::upsert_remote(
                    conn, 1, calendar, "confirmed-instance", "confirmed-etag", raw, &event,
                )?;
                repo::calendar::set_series_master(
                    conn, calendar, "confirmed-instance", "created-master", "local@test",
                )?;
                let row = repo::calendar::sync_row_for(conn, master)?.unwrap();
                repo::calendar::graph_occurrence_row(conn, &row, queued.occurrence)?
            } else { None };
            assert_eq!(instance.is_some(), materialized);
            let action = repo::actions::enqueue(
                conn, 1, OCCURRENCE_KIND, None, None, &serde_json::to_value(queued)?, None,
            )?;
            conn.execute("UPDATE pending_actions SET attempts = ?2 WHERE id = ?1",
                rusqlite::params![action, attempts])?;
            assert!(repo::actions::try_claim(conn, action)?);
            Ok((
                cfg,
                repo::actions::get(conn, action)?.unwrap(),
                repo::calendar::sync_row_for(conn, master)?.unwrap(),
                instance,
            ))
        }).await.unwrap()
    }

    #[tokio::test]
    async fn waiting_uses_up_no_tries() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let ids = db
            .write(|conn| {
                let payload = serde_json::json!({ "eventId": 1 });
                (0..3)
                    .map(|_| {
                        repo::actions::enqueue(conn, 4, REMINDERS_KIND, None, None, &payload, None)
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .await
            .unwrap();
        // Seven tries gone: waiting leaves the last one, and failing once
        // more ends it.
        let outcomes = vec![
            (ids[0], 7, Outcome::Waiting("offline".into())),
            (ids[1], 7, Outcome::Failed("PUT: HTTP 500".into())),
            (ids[2], 0, Outcome::Failed("PUT: HTTP 500".into())),
        ];
        settle(&db, outcomes).await.unwrap();
        let actions = db
            .read(move |conn| {
                ids.iter()
                    .map(|&id| repo::actions::get(conn, id))
                    .collect::<Result<Vec<_>>>()
            })
            .await
            .unwrap();
        let states: Vec<(&str, i64)> = actions
            .iter()
            .flatten()
            .map(|action| (action.state.as_str(), action.attempts))
            .collect();
        assert_eq!(states, [("pending", 0), ("failed", 0), ("pending", 1)]);
    }

    #[test]
    fn interface_states_keep_stable_codes() {
        assert_eq!(error_text(&CoreError::NeedsReauth), "needs_reauth");
        assert_eq!(error_text(&CoreError::Offline), "offline");
        assert_eq!(
            error_text(&CoreError::CalDav("PROPFIND: HTTP 500".into())),
            "caldav error: PROPFIND: HTTP 500"
        );
        // A JMAP error the interface explains in plain words keeps its
        // text under the code.
        let failed_in = |method: &str, kind: &str, description: Option<&str>| {
            crate::jmap::methods::failure(
                method,
                crate::jmap::client::Answer::Failed {
                    kind: kind.into(),
                    description: description.map(str::to_owned),
                },
            )
        };
        let failed = |kind: &str, description| failed_in("CalendarEvent/get", kind, description);
        assert_eq!(
            error_text(&failed("requestTooLarge", Some("at most 4 MiB"))),
            "too_large\njmap error: CalendarEvent/get failed: requestTooLarge: at most 4 MiB"
        );
        assert!(error_text(&failed("requestTooLarge", None)).starts_with("too_large\n"));
        // Others stay as they are. So do the same error of another method,
        // where it isn't about events the server sends, and a message that
        // isn't a failed method call or only names the type in its
        // description.
        for error in [
            failed("forbidden", None),
            failed("serverFail", None),
            failed_in("CalendarEvent/set", "requestTooLarge", None),
            failed_in("Calendar/get", "requestTooLarge", None),
            failed("invalidArguments", Some("not requestTooLarge")),
            CoreError::Jmap("JMAP discovery at mail.example failed: requestTooLarge".into()),
        ] {
            assert_eq!(error_text(&error), error.to_string());
        }
    }

    #[tokio::test]
    async fn gc_drops_old_finished_actions_without_reviving_resolved_failures() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
        let now = 30 * repo::actions::KEEP_FINISHED_MS;
        let cutoff = now - repo::actions::KEEP_FINISHED_MS;
        let old = cutoff - 1_000;
        let recent = cutoff + 1_000;

        let kept: Vec<i64> = db
            .write(move |conn| {
                let put = |kind: &str,
                           payload: serde_json::Value,
                           state: &str,
                           finished: Option<i64>|
                 -> Result<i64> {
                    let id = repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)?;
                    conn.execute(
                        "UPDATE pending_actions SET state = ?2, finished_at = ?3, last_error = ?4
                         WHERE id = ?1",
                        rusqlite::params![
                            id,
                            state,
                            finished,
                            (state == "failed").then_some("rejected"),
                        ],
                    )?;
                    Ok(id)
                };
                let seed_event = |url: &str, uid: &str| -> Result<(i64, i64)> {
                    let cfg = add_connection(conn, 1, CalendarConnectionKind::Generic);
                    let cal =
                        repo::caldav::upsert_calendar(conn, &cfg, url, Some(uid), None, false)?;
                    let event_id = repo::calendar::insert_local(
                        conn,
                        1,
                        Some(cal),
                        uid,
                        "Meeting",
                        None,
                        None,
                        None,
                        None,
                        "me@example.test",
                        &[],
                        now,
                        now + 3_600_000,
                        false,
                    )?;
                    Ok((cfg.id, event_id))
                };
                let ev =
                    |id: i64, occ: &str| serde_json::json!({ "eventId": id, "occurrence": occ });
                let event = |id: i64| serde_json::json!({ "eventId": id });

                let (c1, e1) = seed_event("https://dav.example.test/c1", "u1@example.test")?;
                let (c2, e2) = seed_event("https://dav.example.test/c2", "u2@example.test")?;
                let (c3, e3) = seed_event("https://dav.example.test/c3", "u3@example.test")?;

                let _old_done = put("cal_put", event(e1), "done", Some(old))?;
                let _old_cancelled = put("cal_put", event(e1), "cancelled", Some(old))?;
                let unresolved = put(
                    OCCURRENCE_KIND,
                    ev(e1, "20261201T090000Z"),
                    "failed",
                    Some(old),
                )?;
                let _resolved_old = put(
                    OCCURRENCE_KIND,
                    ev(e2, "20261202T090000Z"),
                    "failed",
                    Some(old),
                )?;
                let _resolving_old_done = put(
                    OCCURRENCE_KIND,
                    ev(e2, "20261202T090000Z"),
                    "done",
                    Some(old),
                )?;
                let suppressed_by_recent = put(
                    OCCURRENCE_KIND,
                    ev(e3, "20261203T090000Z"),
                    "failed",
                    Some(old),
                )?;
                let suppressing_recent_done = put(
                    OCCURRENCE_KIND,
                    ev(e3, "20261203T090000Z"),
                    "done",
                    Some(recent),
                )?;
                let recent_done = put("cal_put", event(e1), "done", Some(recent))?;
                let pending = put("cal_put", event(e1), "pending", None)?;
                let inflight = put("cal_put", event(e1), "inflight", None)?;
                let _old_answer = put(ANSWER_KIND, event(e1), "failed", Some(old))?;
                let recent_answer = put(ANSWER_KIND, event(e1), "failed", Some(recent))?;

                gc_finished_actions(conn, cutoff)?;

                let mut stmt = conn.prepare("SELECT id FROM pending_actions ORDER BY id")?;
                let ids = stmt
                    .query_map([], |row| row.get::<_, i64>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                assert_eq!(
                    ids,
                    [
                        unresolved,
                        suppressed_by_recent,
                        suppressing_recent_done,
                        recent_done,
                        pending,
                        inflight,
                        recent_answer,
                    ]
                );

                let error_of = |connection_id: i64| -> Option<String> {
                    repo::caldav::list_connections(conn)
                        .unwrap()
                        .into_iter()
                        .find(|connection| connection.id == connection_id)
                        .and_then(|connection| connection.last_error)
                };
                assert_eq!(error_of(c1).as_deref(), Some("rejected"));
                assert_eq!(error_of(c2), None);
                assert_eq!(error_of(c3), None);
                Ok(ids)
            })
            .await
            .unwrap();
        assert_eq!(kept.len(), 7);
    }
}
