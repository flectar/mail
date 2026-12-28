//! Core events broadcast to the native host and forwarded to the Slint UI.

use serde::Serialize;
use tokio::sync::broadcast;

/// Whether `FLECTAR_SYNC_DIAGNOSTICS=1` asks for [`sync_diagnostic`]'s lines.
pub(crate) fn diagnostics_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("FLECTAR_SYNC_DIAGNOSTICS").as_deref() == Ok("1"))
}

/// Opt-in receive diagnostics. Callers supply fixed stages/error codes only,
/// or a slow statement's text without its values; addresses, server
/// responses, credentials and message content stay out.
pub(crate) fn sync_diagnostic(stage: &'static str, account_id: Option<i64>, outcome: &str) {
    if !diagnostics_enabled() {
        return;
    }
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    eprintln!(
        "FLECTAR_SYNC_DIAGNOSTIC {}",
        serde_json::json!({
            "elapsed_ms": START.get_or_init(std::time::Instant::now).elapsed().as_millis(),
            "stage": stage, "account_id": account_id, "outcome": outcome,
        })
    );
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncProgress {
    pub account_id: i64,
    pub folder: String,
    pub phase: String, // folders|headers|history
    pub done: u64,
    pub total: u64,
}

/// Minimal description of an event the pull just discovered, enough for a
/// "new event" desktop notification without shipping the whole row.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewEventInfo {
    pub summary: Option<String>,
    pub starts_at: i64,
    pub all_day: bool,
}

/// What became of a run of mail transfers to other accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferReport {
    pub copied: u32,
    pub moved: u32,
    /// Messages whose target account had them already.
    pub present: u32,
    pub failed: u32,
    /// Why the first transfer that failed did.
    pub error: Option<String>,
}

/// The mail accounts a JMAP account's Session lists besides its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedAccountsListed {
    pub account_id: i64,
    pub accounts: Vec<crate::jmap::client::SessionMailAccount>,
}

/// Why a change to mail won't be made on the server, as the user is told.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum ChangeFailure {
    /// The server turned it down with these words of its own.
    Said(String),
    /// It wasn't made, and the server said nothing about it.
    #[default]
    Unsaid,
    /// The server didn't answer.
    Unanswered,
    /// An Undo whose mail isn't where the change had put it any more.
    MovedOn,
    /// An Empty Trash that ended, as mail went to Trash while it waited.
    TrashGrew,
}

#[derive(Debug, Clone)]
pub enum CoreEvent {
    SyncProgress(SyncProgress),
    MailNew {
        account_id: i64,
        thread_ids: Vec<i64>,
    },
    MailUpdated {
        thread_ids: Vec<i64>,
    },
    ActionState {
        action_id: i64,
        state: String,
        error: Option<String>,
    },
    /// A change to mail that the user made here, such as a move, a mark or a
    /// deletion, won't be made on the server: it was refused, or failed too
    /// often. One that the app made by itself fails quietly (see
    /// `repo::actions::note_automatic`).
    ChangeFailed {
        action_id: i64,
        why: ChangeFailure,
    },
    /// Reload the durable list, including any requests missed during startup.
    SendPermissionsChanged,
    /// Mail transfers to other accounts ended, done or failed.
    TransfersFinished(TransferReport),
    /// A sync found another number of an account's older unread messages
    /// that are only on the server.
    ServerOnlyUnreadChanged {
        account_id: i64,
    },
    /// A sync changed which of an account's folders the server turns down,
    /// or what it said of one (#979).
    FolderRefusalsChanged {
        account_id: i64,
    },
    ThreadWoke {
        thread_id: i64,
    },
    NetworkState {
        online: bool,
    },
    /// The device's network came back, or changed so that what couldn't be
    /// reached may be now (see [`crate::connectivity`]).
    NetworkBack,
    AccountState {
        account_id: i64,
        sync_state: String,
        sync_error: Option<String>,
        /// When sync asks the server again, while it waits because the
        /// server asked it to (#251).
        sync_retry_at: Option<i64>,
    },
    /// What the app knows of an account's automatic replies changed, read
    /// from its server or saved to it, or the account's address did, or the
    /// account is gone.
    AutoReplyChanged {
        account_id: i64,
    },
    /// Where an account's rules run changed: on its server or in the app.
    ServerRulesChanged {
        account_id: i64,
    },
    /// A check stored all the mail the account's Inbox had when it started
    /// at `at` (milliseconds since the epoch), as `Account::caught_up_at`.
    AccountCaughtUp {
        account_id: i64,
        at: i64,
    },
    /// RAG "ask" retrieved its source messages (emitted before the answer
    /// streams, so the UI can show sources immediately).
    AskCitations {
        request_id: String,
        citations: Vec<crate::models::AskCitation>,
    },
    /// One incremental chunk of the streamed "ask" answer.
    AskDelta {
        request_id: String,
        delta: String,
    },
    /// One incremental chunk of the model's reasoning (shown clipped in the UI).
    AskReasoning {
        request_id: String,
        delta: String,
    },
    /// The streamed "ask" answer finished.
    AskDone {
        request_id: String,
    },
    /// One incremental raw JSON chunk of a structured thread summary.
    AiSummaryDelta {
        thread_id: i64,
        delta: String,
    },
    /// Calendar data changed (CalDAV pull or local mutation synced).
    CalendarUpdated {
        account_id: i64,
    },
    /// New events the incremental CalDAV pull discovered (not initial backfill),
    /// for a "new event" notification.
    CalendarEventsAdded {
        account_id: i64,
        events: Vec<NewEventInfo>,
    },
    /// What reminds of events may have changed here: an event was made,
    /// changed, answered or deleted, a reminder snoozed or dismissed, or the
    /// reminder settings changed. Changes a sync brings come as
    /// [`Self::CalendarUpdated`].
    RemindersChanged,
    /// Calendar mail is owed: a JMAP server refused to tell the people of a
    /// meeting of a change made here, which this app tells them of by mail
    /// then (see [`crate::calendar_mail`]).
    CalendarMailOwed,
    /// A local edit lost against the server (kept as a conflict copy).
    CalendarConflict {
        event_id: i64,
        summary: Option<String>,
    },
    /// CardDAV pull or push changed the unified contact directory.
    ContactsUpdated {
        account_id: i64,
    },
    /// Settings changed outside the settings screens, such as by another
    /// device through Flectar Mail Sync.
    SettingsChanged,
    /// Accounts were added or changed outside the account screens, such as
    /// by another device through Flectar Mail Sync. Sync never removes one.
    AccountsChanged,
    /// A JMAP account's Session was read again, listing the mail accounts
    /// besides its own that the server shares with it.
    SharedAccountsListed(Box<SharedAccountsListed>),
    /// Shared mailboxes were added or removed by themselves, as their server
    /// started or stopped sharing them, or one lets the user do something else
    /// than before.
    SharedMailboxesChanged,
    /// Another device blocked a sender, or stopped blocking one, through
    /// Flectar Mail Sync.
    BlockedSendersChanged,
    /// SQLite called one of the stores' files damaged. It comes once for a
    /// store while the app runs, and once more after each rebuild of it
    /// ([`crate::Core::repair_store`]). [`crate::Core::damaged_stores`] lists
    /// the stores it came for.
    StoreDamaged {
        store: crate::db::StoreKind,
    },
    /// Where Flectar Mail Sync stands on this device.
    DeviceSync(Box<crate::device_sync::DeviceSyncStatus>),
    /// Progress of adding a device to Flectar Mail Sync, in the pairing the call
    /// that started it returned.
    DeviceSyncPairing {
        pairing: u64,
        event: crate::device_sync::PairingEvent,
    },
}

/// Events the bus keeps for subscribers that fall behind. The channel
/// allocates a slot for each of them up front, so large payloads go in a `Box`.
/// Who falls further behind is told and reads the state again. The window then
/// loses only the notices about a refused change and a finished transfer.
pub(crate) const EVENT_BUS_CAPACITY: usize = 256;
const _: () = assert!(
    std::mem::size_of::<CoreEvent>() <= 80,
    "box the large CoreEvent payload"
);

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<CoreEvent>,
    graph_idle: tokio::sync::watch::Sender<GraphIdleSnapshot>,
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(EVENT_BUS_CAPACITY);
        EventBus {
            tx,
            graph_idle: tokio::sync::watch::Sender::default(),
        }
    }

    pub fn emit(&self, ev: CoreEvent) {
        match &ev {
            CoreEvent::AccountState {
                account_id,
                sync_state,
                ..
            } => {
                sync_diagnostic("account_state", Some(*account_id), sync_state);
            }
            CoreEvent::MailUpdated { .. } => sync_diagnostic("mail_updated", None, "emitted"),
            _ => {}
        }
        // Nobody listening is fine (e.g. during tests).
        let _ = self.tx.send(ev);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

/// Live status only. Consent is persisted separately; neither a saved
/// preference nor successful Graph sync implies an active IMAP session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphIdleState {
    Connecting,
    Listening,
    Retrying,
    Permission,
    Unsupported,
    Paused,
}

#[derive(Clone, Default)]
pub struct GraphIdleSnapshot(std::collections::BTreeMap<i64, (u64, GraphIdleState)>);

impl GraphIdleSnapshot {
    pub fn get(&self, id: i64) -> Option<GraphIdleState> {
        self.0.get(&id).map(|v| v.1)
    }
}

/// Each worker owns its entry, including across cancellation and replacement.
pub(crate) struct GraphIdleReporter {
    tx: tokio::sync::watch::Sender<GraphIdleSnapshot>,
    id: i64,
    generation: u64,
}

impl GraphIdleReporter {
    pub(crate) fn set(&self, state: GraphIdleState) {
        self.tx.send_if_modified(|map| {
            let Some((generation, current)) = map.0.get_mut(&self.id) else {
                return false;
            };
            if *generation != self.generation || *current == state {
                return false;
            }
            *current = state;
            true
        });
    }
}

impl Drop for GraphIdleReporter {
    fn drop(&mut self) {
        self.tx.send_if_modified(|map| {
            if map
                .0
                .get(&self.id)
                .is_some_and(|entry| entry.0 == self.generation)
            {
                map.0.remove(&self.id);
                return true;
            }
            false
        });
    }
}

impl EventBus {
    pub fn graph_idle_states(&self) -> tokio::sync::watch::Receiver<GraphIdleSnapshot> {
        self.graph_idle.subscribe()
    }

    pub(crate) fn graph_idle_reporter(&self, id: i64) -> GraphIdleReporter {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        self.graph_idle.send_modify(|map| {
            map.0.insert(id, (generation, GraphIdleState::Paused));
        });
        GraphIdleReporter {
            tx: self.graph_idle.clone(),
            id,
            generation,
        }
    }
}

#[test]
fn old_idle_worker_cannot_clear_or_mark_new_session_connected() {
    let bus = EventBus::new();
    let states = bus.graph_idle_states();
    let first = bus.graph_idle_reporter(1);
    let second = bus.graph_idle_reporter(1);
    second.set(GraphIdleState::Permission);
    first.set(GraphIdleState::Listening);
    drop(first);
    assert_eq!(states.borrow().get(1), Some(GraphIdleState::Permission));
    drop(second);
    assert_eq!(states.borrow().get(1), None);
}
