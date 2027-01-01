//! Bounded database work for interactive mail navigation and mutations.
use super::*;
use crate::mail::{Acted, MailConversation, MailPage};
use flectar_mail_core::models::{
    ActionKind, ActionParams, ArchiveFrom, CancelledSend, KeptForSending,
};

#[derive(Clone)]
struct PageRequest {
    core: CoreMailSource,
    scope: Scope,
    query: String,
    limit: i64,
    /// Where the rows start: the list's start, after a cursor, or at a row.
    from: PageStart,
    /// The conversation the reader shows, which a refresh looks for when
    /// its rows leave it out.
    open: Option<i32>,
    /// The conversations opened in the list, whose messages are read along.
    opened: Vec<crate::mail::OpenedRow>,
    /// The message to read along, for it to show with the list, and how long
    /// the list waits for it.
    opens: Opens,
    opens_until: Instant,
}

#[derive(Clone, Copy)]
enum PageStart {
    Cursor(Option<MailCursor>),
    Row(i32),
}

/// What a list opens in the reader beside it as it takes the place of
/// another one.
#[derive(Clone)]
enum Opens {
    /// No message, or one the reader doesn't show with the list.
    Nothing,
    /// The first row this quick filter shows.
    First(String),
    Row(i32),
}

/// A page, and the conversation it opens with once that was read along.
type Loaded = (MailPage, Option<Box<(MailMessage, MailConversation)>>);
type PageResult = Result<Loaded, String>;

/// How long a mailbox the user chose may take to show in one step, with its
/// first message. Mail stored on this device nearly always comes in time.
/// Until then nothing else happens in the window, thus neither the mail
/// before it nor an empty list shows under the new choice. What takes longer
/// shows placeholders first. An input event should be handled within 50 ms,
/// for the answer to be there within the 100 ms that feel instantaneous
/// (https://web.dev/articles/rail).
const ONE_STEP: Duration = Duration::from_millis(50);

/// A message with a longer body than this, in bytes, shows after its list:
/// first with what the list says of it, as one the server has to send. Laying
/// out a body takes longer the longer it is. On a desktop computer from 2017
/// a mailbox shows after 45 ms together with a 60 KB newsletter, and after
/// 90 ms with a 200 KB one. With this limit a computer half as fast still
/// answers within the 100 ms above.
const LONG_BODY: usize = 64 * 1024;

/// How long the last results stay on the screen while the user types. What
/// they look for nearly always comes sooner and takes their place in one
/// step, without a flash of placeholders after each letter. The letter
/// itself shows at once.
const KEEP_SHOWN: Duration = Duration::from_millis(100);

/// Rows the mail store returns from one read of a mailbox, and of a search.
/// Rows loaded beyond this keep the merge's retained tail.
pub(super) const MAX_REFRESH_ROWS: usize = 200;
const MAX_SEARCH_REFRESH_ROWS: usize = 100;

/// Rows a refresh of `loaded` rows re-reads: every loaded row up to what one
/// read returns, so read state, stars and removals reach rows past the first
/// page and a restored tab's cached rows come back current. Exactly the loaded
/// count, so the list grows only by the mail that arrives.
pub(super) fn refresh_limit(loaded: usize, query: &str) -> i64 {
    let most = if query.trim().is_empty() {
        MAX_REFRESH_ROWS
    } else {
        MAX_SEARCH_REFRESH_ROWS
    };
    i64::try_from(loaded.clamp(PAGE_SIZE, most)).unwrap_or(PAGE_SIZE as i64)
}

/// The rows a refresh reads again: every loaded row but one listed on its
/// own, which the refresh looks for by itself.
pub(super) fn loaded_rows(state: &InboxState) -> usize {
    state.messages.len() - usize::from(state.messages.last().is_some_and(|row| row.detached))
}

/// What a load does to the list.
#[derive(Clone, Copy, PartialEq)]
enum Load {
    /// The rows stay and take what changed.
    Refresh,
    /// Another list takes their place.
    Replace,
    /// The same as the user types, one letter after the other.
    Search,
}

pub(super) struct MailWork {
    pages: tokio::sync::watch::Sender<Option<(u64, PageRequest)>>,
    /// The pages that were read, for [`land`] to take as well.
    results: Rc<RefCell<UiReceiver<(u64, PageResult)>>>,
    actions: tokio::sync::mpsc::Sender<ActionRequest>,
    pub generation: u64,
    pub epoch: u64,
    pub loading: bool,
    replace: bool,
    /// The list was opened at the row a pending selection is for, which
    /// needs no second try while that selection waits.
    opened_at_row: bool,
    moved: HashSet<i32>,
    pending: HashSet<i32>,
    /// A batch that waits for the user to say whether Trash cancels the
    /// scheduled sends of its mail.
    asking: Option<Asking>,
    /// Runs while the window keeps the results it showed last (see
    /// [`keep_shown`]).
    keeping: Timer,
    /// [`ONE_STEP`]. Tests give a list all the time it needs, or none.
    pub one_step: Duration,
    /// When that is over, while a page that came in time is shown. One that
    /// lacks the row to open is read again, further down, in the time left.
    until: Option<Instant>,
}

/// A batch of message actions kept for the user's answer to a question.
struct Asking {
    core: CoreMailSource,
    operations: Vec<(i32, MailTarget, Operation)>,
    /// The scheduled drafts the question is about.
    drafts: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    Action(String),
    EmptyTrash(Option<i64>),
    Drop(MailDropDestination),
    Label(i64, bool),
    /// Files mail in one more folder: another of its own account's, where
    /// a message can be in several (JMAP), or a copy in another account's.
    /// Within its account it is the mail that `from` has, the folder it was
    /// listed in.
    Copy {
        folder_id: i64,
        other_account: bool,
        from: Option<i64>,
    },
    /// Snoozes the conversation until a time (ms since the epoch), or ends
    /// its snooze.
    Snooze(Option<i64>),
    /// What Archive takes from the list it was chosen in.
    Archive(ArchiveFrom),
}
impl Operation {
    /// `action`, as the windows name it, on the mail of `row`. None for an
    /// archive where the row has nothing to archive.
    pub(crate) fn on_row(action: &str, row: &MailMessage) -> Option<Self> {
        match action {
            "archive" => row.archives().map(Self::Archive),
            action => Some(Self::Action(action.to_owned())),
        }
    }

    /// Whether it starts moving (`true`) or copying mail to another
    /// account, which goes on after it returns.
    fn starts_transfer(&self) -> Option<bool> {
        match self {
            Self::Drop(MailDropDestination::Transfer(_)) => Some(true),
            Self::Copy {
                other_account: true,
                ..
            } => Some(false),
            _ => None,
        }
    }

    /// Whether it marks mail read or unread by hand.
    pub(crate) fn sets_read_state(&self) -> bool {
        matches!(self, Self::Action(action) if action == "mark_read" || action == "mark_unread")
    }

    fn queues_permanent_deletion(&self) -> bool {
        match self {
            Self::EmptyTrash(_) => true,
            Self::Action(action) => action == "delete_permanently",
            _ => false,
        }
    }

    /// Said what it does when asked for, as a snooze with its time does.
    fn reports_itself(&self) -> bool {
        matches!(self, Self::Snooze(Some(_)))
    }

    fn moves(&self) -> bool {
        match self {
            Self::Action(a) => matches!(
                a.as_str(),
                "archive" | "spam" | "trash" | "not_spam" | "unarchive"
            ),
            Self::Archive(_) => true,
            Self::EmptyTrash(_) => false,
            // Snoozed mail leaves the inbox; unsnoozed mail leaves Snoozed.
            Self::Snooze(_) => true,
            Self::Drop(MailDropDestination::Folder { .. }) => true,
            Self::Drop(MailDropDestination::Action(a)) => Self::Action((*a).into()).moves(),
            _ => false,
        }
    }

    /// The action of the core that carries it out, which takes many rows in
    /// one go. `None` for what goes row by row.
    fn core_action(&self) -> Option<(ActionKind, Option<ActionParams>)> {
        let label = |id: &i64| {
            Some(ActionParams {
                label_id: Some(*id),
                ..ActionParams::default()
            })
        };
        Some(match self {
            Self::Action(action) => (ActionKind::parse(action)?, None),
            Self::Archive(from) => {
                let params = ActionParams {
                    archive_from: *from,
                    ..ActionParams::default()
                };
                (ActionKind::Archive, Some(params))
            }
            Self::Drop(MailDropDestination::Action(action)) => (ActionKind::parse(action)?, None),
            Self::Drop(MailDropDestination::Folder { id, from }) => {
                let params = ActionParams {
                    target_folder_id: Some(*id),
                    source_folder_id: *from,
                    ..ActionParams::default()
                };
                (ActionKind::Move, Some(params))
            }
            Self::Copy {
                folder_id,
                other_account: false,
                from,
            } => {
                let params = ActionParams {
                    target_folder_id: Some(*folder_id),
                    source_folder_id: *from,
                    ..ActionParams::default()
                };
                (ActionKind::Copy, Some(params))
            }
            Self::Label(id, true) | Self::Drop(MailDropDestination::Label(id)) => {
                (ActionKind::AddLabel, label(id))
            }
            Self::Label(id, false) => (ActionKind::RemoveLabel, label(id)),
            _ => return None,
        })
    }

    /// Whether it takes mail away from where it is.
    fn takes(&self) -> bool {
        self.core_action()
            .is_some_and(|(kind, _)| kind.keeps_waiting_mail_out())
    }

    /// The label it puts on mail (`true`) or takes off it.
    fn label(&self) -> Option<(i64, bool)> {
        match self {
            Self::Label(id, add) => Some((*id, *add)),
            Self::Drop(MailDropDestination::Label(id)) => Some((*id, true)),
            _ => None,
        }
    }

    /// What the notice that offers Undo calls it. Permanent deletion, copies
    /// and moves to another account have none.
    pub(super) fn undo_kind(&self) -> Option<&'static str> {
        let action = match self {
            Self::Action(action) => action.as_str(),
            Self::Archive(_) => "archive",
            Self::Drop(MailDropDestination::Action(action)) => *action,
            Self::Drop(MailDropDestination::Folder { .. }) => return Some("move"),
            _ => {
                let (_, add) = self.label()?;
                return Some(if add { "label" } else { "unlabel" });
            }
        };
        match action {
            "archive" => Some("archive"),
            "trash" => Some("trash"),
            "spam" => Some("spam"),
            // Back to the Inbox, from Spam or from Archive.
            "not_spam" | "unarchive" => Some("move"),
            "mark_read" => Some("read"),
            "mark_unread" => Some("unread"),
            "star" => Some("star"),
            "unstar" => Some("unstar"),
            _ => None,
        }
    }

    /// Carry it out on each of `targets`. Returns what came of each, in
    /// their order, or why it failed.
    async fn perform(
        &self,
        core: &CoreMailSource,
        targets: Vec<MailTarget>,
    ) -> Vec<Result<Acted, String>> {
        if let Some((kind, params)) = self.core_action() {
            return core.perform_on_each(kind, targets, params).await;
        }
        // No folder limits these.
        let done = |result: Result<(), String>| result.map(|()| Acted::done());
        let mut results = Vec::with_capacity(targets.len());
        for target in targets {
            let result = match self {
                Self::EmptyTrash(account_id) => core.empty_trash(*account_id).await,
                Self::Drop(MailDropDestination::Transfer(id)) => {
                    core.transfer_to_folder(target, *id, true).await
                }
                Self::Copy { folder_id, .. } => {
                    core.transfer_to_folder(target, *folder_id, false).await
                }
                Self::Drop(MailDropDestination::Route(tab)) => {
                    done(core.route_to_tab(target, tab.clone()).await)
                }
                Self::Snooze(wake_at) => done(core.snooze(target, *wake_at).await),
                _ => Err("unsupported message action".to_owned()),
            };
            results.push(result);
        }
        results
    }
}
struct ActionRequest {
    core: CoreMailSource,
    epoch: u64,
    operations: Vec<(i32, MailTarget, Operation)>,
    /// The user agreed that Trash cancels the scheduled sends of the mail
    /// it moves, and was asked about these drafts.
    cancels_sends: Option<Vec<i64>>,
    /// Rows the user chose along with these that need no change. They are
    /// done once any of the others is.
    as_asked: Vec<i32>,
}

/// Trash would cancel scheduled sends, so it asks first.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SendTrashQuestion {
    /// What the question says moves: "message", "conversation" or
    /// "several" (a selection of rows).
    kind: &'static str,
    /// The scheduled drafts whose sends it cancels.
    drafts: Vec<i64>,
}

/// Why nothing in a batch was done.
enum Stopped {
    /// Trash would cancel scheduled sends: the batch waits for the user's
    /// answer.
    Asks {
        question: SendTrashQuestion,
        core: CoreMailSource,
        operations: Vec<(i32, MailTarget, Operation)>,
    },
    /// The notice tells why, such as a move of nothing but mail that waits
    /// to be sent.
    Tells(UiMessage),
}

/// What a batch does about its mail that waits to be sent, which its moves
/// leave where it is, as its send files it, and its deletions leave, as its
/// send needs it.
#[derive(Debug, PartialEq, Eq)]
enum Sends {
    /// Nothing waits, or each move or deletion has other mail to act on.
    Go,
    /// Trash would cancel scheduled sends: the user is asked first.
    Ask(SendTrashQuestion),
    /// The user said yes, or confirmed a deletion: these drafts' sends are
    /// cancelled, then the batch goes.
    Cancel(Vec<i64>),
    /// A move or deletion would act on nothing but mail that waits, so
    /// nothing in the batch goes.
    Refuse(UiMessage),
}

/// A batch Undo can take back, as its notice tells of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UndoableBatch {
    /// "archive", "trash", "spam", "move", "read", "unread", "star",
    /// "unstar", "label" or "unlabel".
    pub kind: &'static str,
    /// Whole conversations, rather than single messages.
    pub conversations: bool,
    pub count: usize,
    /// Some of the mail stays as it was, as its folders allow no such change.
    pub partly: bool,
    /// The labels put on mail or taken off it.
    pub labels: Vec<i64>,
}

struct ActionResult {
    epoch: u64,
    ids: Vec<i32>,
    completed: Vec<i32>,
    moved: Vec<i32>,
    /// The actions the batch queued, which Undo takes back.
    action_ids: Vec<i64>,
    /// Some or all of the mail stays as it was, as its folders allow no such
    /// change.
    refused: bool,
    /// Set when every operation was the same undoable one, and none failed.
    undoable: Option<UndoableBatch>,
    /// The first reason something in the batch failed.
    error: Option<UiMessage>,
    deletion_queued: bool,
    /// Mail started on its way to another account, moving (`true`) or
    /// being copied.
    transfer_started: Option<bool>,
    /// Every action said what it does when it was asked for, as a snooze
    /// says when its mail comes back: the status line keeps that.
    reported: bool,
    /// Nothing in the batch was done.
    stopped: Option<Stopped>,
    /// It cancelled a send that another of the user's devices may still
    /// make.
    may_still_go_out: bool,
}

impl ActionResult {
    /// A batch of the rows `ids` of which nothing was done.
    fn stopped(epoch: u64, ids: Vec<i32>, stopped: Stopped) -> Self {
        Self {
            epoch,
            ids,
            completed: vec![],
            moved: vec![],
            action_ids: vec![],
            refused: false,
            undoable: None,
            error: None,
            deletion_queued: false,
            transfer_started: None,
            reported: false,
            stopped: Some(stopped),
            may_still_go_out: false,
        }
    }
}

pub(super) fn register(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let (pages, page_rx) = tokio::sync::watch::channel(None);
    let (page_tx, page_results) = bounded_ui_channel();
    let page_results = Rc::new(RefCell::new(page_results));
    let updates = UiSender::new(
        page_tx,
        UiWake::new(app.as_weak(), |app| app.invoke_drain_navigation_updates()),
    );
    runtime.spawn(latest_load::run(
        page_rx,
        |request: PageRequest| async move {
            let page = match request.from {
                PageStart::Cursor(start) => {
                    request
                        .core
                        .refresh_page(
                            request.scope,
                            &request.query,
                            start,
                            request.limit,
                            request.open,
                        )
                        .await
                }
                PageStart::Row(row) => {
                    request
                        .core
                        .load_page_from_row(request.scope, row, request.limit)
                        .await
                }
            };
            let mut page = page?;
            let opened = request.opened.clone();
            request.core.read_opened_along(&mut page, opened).await;
            let opens = Box::pin(read_along(&request, &page));
            let opens = tokio::time::timeout_at(request.opens_until.into(), opens).await;
            Ok((page, opens.unwrap_or_default()))
        },
        move |generation, result| {
            let updates = updates.clone();
            async move {
                let _ = updates.send((generation, result)).await;
            }
        },
    ));
    let (actions, mut action_rx) = tokio::sync::mpsc::channel::<ActionRequest>(8);
    let (action_tx, mut action_results) = bounded_ui_channel();
    let updates = UiSender::new(
        action_tx,
        UiWake::new(app.as_weak(), |app| app.invoke_drain_action_updates()),
    );
    runtime.spawn(async move {
        while let Some(request) = action_rx.recv().await {
            if updates.send(run(request).await).await.is_err() {
                break;
            }
        }
    });
    // In place of the one from the start, as only this knows the actions still
    // to be done, whose messages stay listed until then.
    let listed = Rc::clone(state);
    app.global::<MailListNavigation>()
        .on_target(move |entries, current, movement, step| {
            crate::mail_navigation::target_among(entries, current, movement, step, |id| {
                listed.try_borrow().is_ok_and(|state| leaving(&state, id))
            })
        });
    state.borrow_mut().mail_work = Some(MailWork {
        pages,
        results: Rc::clone(&page_results),
        actions,
        generation: 0,
        epoch: 0,
        loading: false,
        replace: false,
        opened_at_row: false,
        moved: HashSet::new(),
        pending: HashSet::new(),
        asking: None,
        keeping: Timer::default(),
        one_step: ONE_STEP,
        until: None,
    });
    answer_send_trash(app, state);
    let open_state = Rc::clone(state);
    app.on_open_mail_row(move || {
        let state = open_state.borrow();
        state.marked_row().map_or(-1, |row| row.id)
    });
    let open_state = Rc::clone(state);
    app.on_open_trash(move || match open_state.borrow().scope {
        Scope::Unified(StandardMailbox::Trash) => 0,
        Scope::Account {
            account_id,
            mailbox: StandardMailbox::Trash,
        } => i32::try_from(account_id).unwrap_or(-1),
        _ => -1,
    });
    let weak = app.as_weak();
    let page_state = state.clone();
    let page_runtime = runtime.clone();
    app.on_drain_navigation_updates(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        loop {
            let next = page_results.borrow_mut().try_recv();
            let Ok((read_for, result)) = next else {
                break;
            };
            if read_for == generation(&page_state.borrow()) {
                show_page(&app, &page_state, &page_runtime, result);
            }
        }
        // A core-event refresh waits while a navigation load runs.
        app.invoke_drain_core_updates();
    });
    let weak = app.as_weak();
    let action_state = state.clone();
    let action_runtime = runtime.clone();
    app.on_drain_action_updates(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        while let Ok(mut result) = action_results.try_recv() {
            let (same_view, idle) = {
                let mut state = action_state.borrow_mut();
                let work = state.mail_work.as_mut().unwrap();
                for id in &result.ids {
                    work.pending.remove(id);
                }
                let same_view = work.epoch == result.epoch;
                let idle = work.pending.is_empty();
                if same_view {
                    for id in &result.completed {
                        state.checked_ids.remove(id);
                    }
                    state.whole_list.left(&result.moved);
                }
                (same_view, idle)
            };
            if idle {
                crate::undo::worked();
            }
            if same_view && !result.completed.is_empty() {
                refresh_rows_only(&app, &action_state, &action_runtime);
            }
            if same_view
                && !result.completed.is_empty()
                && let Err(error) =
                    refresh_from_source(&app, &action_state, &action_runtime, true, &result.moved)
            {
                app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
                continue;
            }
            if let Some(Stopped::Asks {
                question,
                core,
                operations,
            }) = result
                .stopped
                .take_if(|stopped| matches!(stopped, Stopped::Asks { .. }))
            {
                // The question shows in the main window, which comes forward
                // when a conversation's own window asked.
                crate::window_controller::activate(&app, None);
                ask(&app, &action_state, question, core, operations);
                continue;
            }
            report(&app, result);
        }
        // Core events accumulated during a batch need only one metadata/list refresh.
        app.invoke_drain_core_updates();
    });
}

/// Carry out a batch. Its moves and deletions leave mail that waits to be
/// sent where it is: Trash asks first whether to cancel scheduled sends, a
/// deletion the user confirmed cancels them, and a move or deletion of
/// nothing but such mail does nothing in the batch.
async fn run(request: ActionRequest) -> ActionResult {
    let ActionRequest {
        core,
        epoch,
        operations,
        cancels_sends,
        as_asked,
    } = request;
    // Also those of rows it leaves out, which are free again after it.
    let ids: Vec<_> = operations.iter().map(|(id, _, _)| *id).collect();
    let operations = match name_scheduled(&core, operations).await {
        Ok(named) => named,
        Err(message) => return ActionResult::stopped(epoch, ids, Stopped::Tells(message)),
    };
    // The time to send can come before the answer.
    if let Err(message) = still_drafts(&core, cancels_sends.as_deref().unwrap_or_default()).await {
        return ActionResult::stopped(epoch, ids, Stopped::Tells(message));
    }
    let mut may_still_go_out = false;
    match check_sends(&core, &operations, cancels_sends.is_some()).await {
        Ok(Sends::Go) => {}
        Ok(Sends::Ask(question)) => {
            let asks = Stopped::Asks {
                question,
                core,
                operations,
            };
            return ActionResult::stopped(epoch, ids, asks);
        }
        Ok(Sends::Refuse(message)) => {
            return ActionResult::stopped(epoch, ids, Stopped::Tells(message));
        }
        Ok(Sends::Cancel(drafts)) => {
            for draft in drafts {
                match core.cancel_scheduled_send(draft).await {
                    Ok(CancelledSend::Cancelled) => {}
                    Ok(CancelledSend::NotScheduled) => {
                        if let Err(message) = still_drafts(&core, &[draft]).await {
                            return ActionResult::stopped(epoch, ids, Stopped::Tells(message));
                        }
                    }
                    Ok(CancelledSend::MayStillGoOut) => may_still_go_out = true,
                    Err(error) => {
                        let message = UiMessage::detail("Could not cancel the send: {}", error);
                        return ActionResult::stopped(epoch, ids, Stopped::Tells(message));
                    }
                }
            }
        }
        Err(error) => {
            return ActionResult::stopped(epoch, ids, Stopped::Tells(failed(error)));
        }
    }
    let mut result = collect_results(epoch, operations, move |targets, operation| {
        let core = core.clone();
        async move { operation.perform(&core, targets).await }
    })
    .await;
    if !result.completed.is_empty() {
        result.completed.extend(as_asked);
    }
    result.may_still_go_out = may_still_go_out;
    result.ids = ids;
    result
}

fn failed(error: impl Into<String>) -> UiMessage {
    UiMessage::detail("Message action failed: {}", error.into())
}

/// Why nothing happened to mail that left the list meanwhile.
pub(super) fn gone() -> UiMessage {
    failed("message is no longer available")
}

/// What to say when one of `drafts` is no draft any more. One whose send was
/// cancelled elsewhere is.
async fn still_drafts(core: &CoreMailSource, drafts: &[i64]) -> Result<(), UiMessage> {
    for draft in drafts {
        match core.went_out(*draft).await.map_err(failed)? {
            Some(false) => {}
            Some(true) => return Err(UiMessage::plain("This message has already been sent.")),
            None => return Err(gone()),
        }
    }
    Ok(())
}

/// `operations` with the scheduled messages that a move or deletion takes from
/// a row in Scheduled. Once their sends are cancelled, nothing tells them from
/// the other drafts of their conversation. A row that has none any more is
/// left out, and an error says so when no other is left.
async fn name_scheduled(
    core: &CoreMailSource,
    operations: Vec<(i32, MailTarget, Operation)>,
) -> Result<Vec<(i32, MailTarget, Operation)>, UiMessage> {
    let mut named = Vec::with_capacity(operations.len());
    let mut left_out = Vec::new();
    for (row, target, operation) in operations {
        let thread_id = match target {
            MailTarget::Scheduled(thread_id) if operation.takes() => thread_id,
            _ => {
                named.push((row, target, operation));
                continue;
            }
        };
        let scheduled = core.scheduled_messages(thread_id).await.map_err(failed)?;
        if scheduled.is_empty() {
            left_out.push(thread_id);
        }
        named.extend(scheduled.into_iter().map(|id| {
            let target = MailTarget::Message { id, thread_id };
            (row, target, operation.clone())
        }));
    }
    if named.is_empty() {
        for thread_id in left_out {
            let sent = core.last_scheduled_went_out(thread_id).await;
            if sent.map_err(failed)? {
                return Err(UiMessage::plain("This message has already been sent."));
            }
        }
        return Err(gone());
    }
    Ok(named)
}

/// What the moves and deletions of a batch would leave where it is because
/// it waits to be sent, and so what the batch does.
async fn check_sends(
    core: &CoreMailSource,
    operations: &[(i32, MailTarget, Operation)],
    cancels_sends: bool,
) -> Result<Sends, String> {
    let actions: Vec<_> = operations
        .iter()
        .filter_map(|(_, target, operation)| {
            operation
                .core_action()
                .filter(|(kind, _)| kind.keeps_waiting_mail_out())
                .map(|(kind, params)| (kind, *target, params))
        })
        .collect();
    let emptied: Vec<_> = operations
        .iter()
        .filter_map(|(_, _, operation)| match operation {
            Operation::EmptyTrash(account_id) => Some(*account_id),
            _ => None,
        })
        .collect();
    if actions.is_empty() && emptied.is_empty() {
        return Ok(Sends::Go);
    }
    let kept = if actions.is_empty() {
        Vec::new()
    } else {
        core.kept_for_sending(actions.clone()).await?
    };
    let mut moves: Vec<_> = actions
        .into_iter()
        .zip(kept)
        .map(|((kind, target, _), kept)| {
            (kind, !matches!(target, MailTarget::Message { .. }), kept)
        })
        .collect();
    // Emptying Trash deletes all it holds, so it keeps nothing back.
    for account_id in emptied {
        let waiting = core.waiting_in_trash(account_id).await?;
        moves.push((ActionKind::DeletePermanently, true, waiting));
    }
    Ok(sends_in(operations.len(), &moves, cancels_sends))
}

/// What a batch of `rows` does, from each of its moves' and deletions'
/// kind, whether it acts on a whole conversation, and the mail it keeps
/// back (see `Core::kept_for_sending`). Any that would act on nothing but
/// mail that waits refuses the whole batch, so the rest doesn't go without
/// Undo. Permanent deletion is confirmed before it gets here, so it cancels
/// the scheduled sends of what it deletes without asking. A send on its way
/// out can't be cancelled, so a deletion that would leave one and delete
/// nothing else is refused.
fn sends_in(
    rows: usize,
    moves: &[(ActionKind, bool, Option<KeptForSending>)],
    cancels_sends: bool,
) -> Sends {
    let mut asked: Vec<i64> = Vec::new();
    let mut cancels = Vec::new();
    let mut conversation = false;
    for (kind, whole, kept) in moves {
        let Some(kept) = kept else {
            continue;
        };
        let deletes = *kind == ActionKind::DeletePermanently;
        if *kind == ActionKind::Trash && !kept.scheduled.is_empty() {
            asked.extend(&kept.scheduled);
            conversation |= *whole;
        } else if deletes && (kept.moves_other_mail || kept.sending.is_empty()) {
            cancels.extend(&kept.scheduled);
        } else if !kept.moves_other_mail {
            return Sends::Refuse(if deletes {
                UiMessage::plain("A message that is being sent can't be deleted.")
            } else if kept.scheduled.is_empty() {
                UiMessage::plain("A message that is being sent can't be moved.")
            } else {
                UiMessage::plain(
                    "A scheduled message stays where it is until it's sent. Cancel send to move it.",
                )
            });
        }
    }
    asked.sort_unstable();
    asked.dedup();
    if !asked.is_empty() && !cancels_sends {
        return Sends::Ask(SendTrashQuestion {
            kind: if rows > 1 {
                "several"
            } else if conversation {
                "conversation"
            } else {
                "message"
            },
            drafts: asked,
        });
    }
    cancels.extend(asked);
    cancels.sort_unstable();
    cancels.dedup();
    if cancels.is_empty() {
        Sends::Go
    } else {
        Sends::Cancel(cancels)
    }
}

/// The answers to whether Trash may cancel scheduled sends: yes queues the
/// batch that asked, to cancel them and move its mail; no forgets it.
fn answer_send_trash(app: &AppWindow, state: &Rc<RefCell<InboxState>>) {
    let weak = app.as_weak();
    let answer_state = state.clone();
    app.on_send_trash_confirmed(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let asked = answer_state
            .borrow_mut()
            .mail_work
            .as_mut()
            .and_then(|work| work.asking.take());
        if let Some(Asking {
            core,
            operations,
            drafts,
        }) = asked
            && let Err(error) =
                enqueue_request(&answer_state, core, operations, Some(drafts), Vec::new())
        {
            crate::undo::warn(&app, UiMessage::detail("Message action failed: {}", error));
        }
    });
    let answer_state = state.clone();
    app.on_send_trash_cancelled(move || {
        if let Some(work) = answer_state.borrow_mut().mail_work.as_mut() {
            work.asking = None;
        }
    });
}

/// Ask whether Trash may cancel scheduled sends, and keep the batch for the
/// answer.
fn ask(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    question: SendTrashQuestion,
    core: CoreMailSource,
    operations: Vec<(i32, MailTarget, Operation)>,
) {
    let count = i32::try_from(question.drafts.len()).unwrap_or(i32::MAX);
    if let Some(work) = state.borrow_mut().mail_work.as_mut() {
        work.asking = Some(Asking {
            core,
            operations,
            drafts: question.drafts,
        });
    }
    app.set_send_trash_kind(question.kind.into());
    app.set_send_trash_count(count);
    app.set_send_trash_open(true);
}

/// Tell the user what became of a batch of message actions.
fn report(app: &AppWindow, result: ActionResult) {
    if let Some(Stopped::Tells(message)) = result.stopped {
        crate::undo::warn(app, message);
        return;
    }
    match result.error {
        // A batch with an error offers no Undo, so the notice is free for
        // the reason the rows stayed in the list.
        Some(error) => crate::undo::warn(app, error),
        // Trash or a deletion cancelled the send here, and the user must
        // know another device may still make it.
        None if result.may_still_go_out => crate::undo::warn(
            app,
            UiMessage::plain("Send cancelled here, but another of your devices may still send it."),
        ),
        None if result.refused && result.completed.is_empty() => crate::undo::not_allowed(app),
        // Undo's notice says it for what can be taken back.
        None if result.refused && result.undoable.is_none() => crate::undo::partly_allowed(app),
        // What became of it is told once the other account has it.
        None if result.transfer_started == Some(true) => {
            app.set_render_status(UiMessage::plain("Moving mail to the other account…"))
        }
        None if result.transfer_started == Some(false) => {
            app.set_render_status(UiMessage::plain("Copying mail to the other account…"))
        }
        None if result.deletion_queued => app.set_render_status(UiMessage::plain(
            "Permanent deletion queued. Mail will disappear after the server confirms.",
        )),
        None if result.reported => {}
        None => match result.undoable {
            // Something Undo can take back: its notice tells of it.
            Some(batch) => crate::undo::gesture(app, result.action_ids, batch),
            None => app.set_render_status(UiMessage::plain("Message action completed.")),
        },
    }
}

pub(super) fn refresh(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    preserve: bool,
    moved: &[i32],
) -> Result<(), String> {
    if preserve {
        load(app, state, runtime, Load::Refresh, moved, None)
    } else {
        // A replacement starts over at the first page.
        if let Some(work) = state.borrow_mut().mail_work.as_mut() {
            work.opened_at_row = false;
        }
        load(app, state, runtime, Load::Replace, moved, Some(PAGE_SIZE))
    }
}

/// Replace the list with what the query finds, as the user types it.
pub(super) fn search(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) -> Result<(), String> {
    load(app, state, runtime, Load::Search, &[], Some(PAGE_SIZE))
}

/// Merge up to `rows` rows into the list like any refresh, when new mail
/// filled one before it reached a loaded row.
pub(super) fn refresh_rows(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    rows: usize,
    moved: &[i32],
) -> Result<(), String> {
    load(app, state, runtime, Load::Refresh, moved, Some(rows))
}

/// Replace the list with up to `rows` rows (at least a page, at most one
/// read), for a tab that returns to a conversation further down.
pub(super) fn reload(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    rows: usize,
) -> Result<(), String> {
    load(app, state, runtime, Load::Replace, &[], Some(rows))
}

/// Replace the list with its rows from row `id` on.
fn open_at_row(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    id: i32,
) -> Result<(), String> {
    let from = PageStart::Row(id);
    load_from(app, state, runtime, Load::Replace, &[], None, from)
}

fn load(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    load: Load,
    moved: &[i32],
    rows: Option<usize>,
) -> Result<(), String> {
    // A refresh reads from where the rows start; anything else starts over
    // at the list's start.
    let start = (load == Load::Refresh)
        .then(|| state.borrow().window_start)
        .flatten();
    let from = PageStart::Cursor(start);
    load_from(app, state, runtime, load, moved, rows, from)
}

fn load_from(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    load: Load,
    moved: &[i32],
    rows: Option<usize>,
    from: PageStart,
) -> Result<(), String> {
    let preserve = load == Load::Refresh;
    let opens = if preserve {
        Opens::Nothing
    } else {
        opens(app, &state.borrow())
    };
    let (one_step, until) = match state.borrow().mail_work.as_ref() {
        Some(work) => (work.one_step, work.until),
        None => return Err("mail workers are unavailable".into()),
    };
    let until = until.unwrap_or_else(|| Instant::now() + one_step);
    {
        let mut state = state.borrow_mut();
        let request = PageRequest {
            core: state.core.clone().ok_or("mail core is unavailable")?,
            scope: state.scope,
            query: state.query.clone(),
            limit: refresh_limit(rows.unwrap_or(loaded_rows(&state)), &state.query),
            from,
            open: kept_conversation(&state).filter(|_| preserve),
            opened: state.opened_threads.to_read(&state.messages),
            opens,
            // Without its message a list still has the time to show at once.
            opens_until: until - one_step / 5,
        };
        let selection_waits = state.pending_selection.is_some();
        let work = state
            .mail_work
            .as_mut()
            .ok_or("mail workers are unavailable")?;
        work.generation = work.generation.wrapping_add(1);
        if !preserve {
            work.epoch = work.epoch.wrapping_add(1);
            work.moved.clear();
            work.replace = true;
            if matches!(from, PageStart::Row(_)) {
                work.opened_at_row = true;
            } else if !selection_waits {
                work.opened_at_row = false;
            }
        }
        work.moved.extend(moved);
        work.loading = true;
        work.pages.send_replace(Some((work.generation, request)));
        if !preserve {
            state.messages.clear();
            state.selected_id = None;
            state.next_cursor = None;
            state.window_start = None;
        }
    }
    let shows = match load {
        Load::Refresh => return Ok(()),
        // An emptied search shows its mailbox again.
        Load::Search if !state.borrow().query.trim().is_empty() => {
            app.set_mail_page_loading(true);
            keep_shown(app, state, runtime)
        }
        Load::Search | Load::Replace => land(app, state, runtime, until),
    };
    if !shows {
        app.set_mail_page_loading(loading(&state.borrow()));
        render_current(app, state, runtime)?;
    }
    Ok(())
}

/// What the list that is about to load opens in the reader beside it.
fn opens(app: &AppWindow, state: &InboxState) -> Opens {
    if !mail_view_model::mail_shows(app)
        || !mail_view_model::shows_message_beside_list(app)
        // It opens the message its tab had open.
        || state.restore_thread_message.is_some()
    {
        return Opens::Nothing;
    }
    match state.pending_selection {
        Some(id) => Opens::Row(id),
        None if state.preview_closed => Opens::Nothing,
        None => Opens::First(state.search_filter.clone()),
    }
}

/// The stored conversation the page opens with, for both to show in one step.
async fn read_along(
    request: &PageRequest,
    page: &MailPage,
) -> Option<Box<(MailMessage, MailConversation)>> {
    let row = match &request.opens {
        Opens::Nothing => None,
        Opens::First(filter) => {
            mail_view_model::filtered_messages(&page.messages, request.scope, "", filter, None)
                .first()
                .copied()
        }
        Opens::Row(id) => page.messages.iter().find(|row| row.id == *id),
    }?;
    // One that can't be read tells why as it loads the usual way.
    // The list doesn't wait to know what the message repeats.
    let conversation = request
        .core
        .load_stored_conversation(row, Duration::ZERO)
        .await
        .ok()??;
    Some(Box::new((row.clone(), conversation)))
}

/// Whether the message a conversation opens at has a [`LONG_BODY`].
pub(super) fn opens_long(conversation: &MailConversation) -> bool {
    let opens_on = conversation.messages.get(conversation.opening_index());
    opens_on.is_some_and(|message| {
        let body = message.html.as_ref().or(message.text.as_ref());
        body.is_some_and(|body| body.len() > LONG_BODY)
    })
}

/// Shows a page that was read. False when the list has nothing new to show.
fn show_page(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    result: PageResult,
) -> bool {
    let projection = {
        let mut state = state.borrow_mut();
        let Some(work) = state.mail_work.as_mut() else {
            return false;
        };
        work.loading = false;
        // Keep move exclusions and replacement intent after an error so a retry
        // cannot resurrect an archived message in the retained pagination tail.
        result.is_ok().then(|| {
            (
                std::mem::take(&mut work.replace),
                std::mem::take(&mut work.moved)
                    .into_iter()
                    .collect::<Vec<_>>(),
            )
        })
    };
    app.set_mail_page_loading(false);
    let (page, opens) = match result {
        Ok(loaded) => loaded,
        Err(error) => {
            app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
            if keeps_shown(&state.borrow()) {
                show_as_is(app, state, runtime);
            }
            return false;
        }
    };
    if !snapshot_is_current(state, page.account_revision) {
        return false;
    }
    let (replace, moved) = projection.unwrap();
    if replace {
        let mut now = state.borrow_mut();
        now.opened_threads.refresh(page.opened, &page.messages);
        now.messages = page.messages;
        now.list_order = page.order;
        now.window_start = page.start;
        now.labels = page.labels;
        now.next_cursor = page.next_cursor;
        // Rows of the last results may have been checked while they stayed on
        // the screen.
        now.clear_checks();
        let unseen = now.pending_selection.filter(|id| {
            now.next_cursor.is_some() && !now.messages.iter().any(|row| row.id == *id)
        });
        // A restored tab whose conversation is not on the first page
        // looks as far down as one read goes.
        if unseen.is_some() && now.messages.len() <= PAGE_SIZE {
            drop(now);
            if let Err(error) = reload(app, state, runtime, usize::MAX) {
                app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
            }
            return true;
        }
        // New mail a notification opens is at the end of a list shown
        // oldest first, further down than that in a long one. The list
        // opens at it instead, with the rows before it on request.
        let opened_at_row = now
            .mail_work
            .as_ref()
            .is_some_and(|work| work.opened_at_row);
        if let Some(id) = unseen
            && now.pending_selection_opens
            && now.list_order == ListOrder::OldestFirst
            && !opened_at_row
        {
            drop(now);
            if let Err(error) = open_at_row(app, state, runtime, id) {
                app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
            }
            return true;
        }
        // A restored tab reopens its conversation if it is still in
        // the loaded rows, and otherwise shows an empty reader rather
        // than an unrelated first row.
        let opens_selection = std::mem::take(&mut now.pending_selection_opens);
        let mut open = None;
        if let Some(work) = now.mail_work.as_mut() {
            work.opened_at_row = false;
            work.keeping.stop();
        }
        now.new_list = true;
        let shown = now.rendered_id;
        let anew = opens
            .as_ref()
            .is_some_and(|opens| mail_view_model::opens_anew(&now, &opens.0));
        if let Some(id) = now.pending_selection.take() {
            let found = now.messages.iter().any(|row| row.id == id);
            now.selected_id = found.then_some(id);
            now.preview_closed = !found;
            if !found {
                now.restore_thread_message = None;
            }
            open = (found && opens_selection).then_some(id);
        }
        drop(now);
        if let Some((row, conversation)) = opens.map(|opens| *opens)
            && (shown != Some(row.id) || anew)
        {
            crate::body_prefetch::put(&row, conversation);
        }
        // A background tab's conversation is opened as it is shown.
        if let Some(id) = open {
            app.invoke_select_email(id);
        } else if let Err(error) = render_current(app, state, runtime) {
            app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
        }
        let list = app.global::<TabsUi>();
        list.set_list_replaced(list.get_list_replaced().wrapping_add(1));
        // A message that stays open through a new search may have
        // changed while nothing was selected.
        let stays = state.borrow().selected_id.filter(|id| shown == Some(*id));
        if let Some(id) = stays {
            app.global::<EmailReader>().invoke_ensure_body(id);
        }
    } else {
        apply_background_mail_page(app, state, runtime, page, &moved);
    }
    app.set_mail_list_revision(app.get_mail_list_revision().wrapping_add(1));
    true
}

/// Waits a moment for the page that takes the list's place, and shows it.
/// False when it takes longer, or when mail isn't on the screen.
fn land(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    until: Instant,
) -> bool {
    stop_keeping(&state.borrow());
    if !mail_view_model::mail_shows(app) {
        return false;
    }
    let wanted = generation(&state.borrow());
    let results = state
        .borrow()
        .mail_work
        .as_ref()
        .map(|work| Rc::clone(&work.results));
    let Some(results) = results else {
        return false;
    };
    loop {
        let left = until.saturating_duration_since(Instant::now());
        let next = recv_within(&mut results.borrow_mut(), left);
        match next {
            Some((read_for, result)) if read_for == wanted => {
                let set_until = |until| {
                    if let Some(work) = state.borrow_mut().mail_work.as_mut() {
                        work.until = until;
                    }
                };
                set_until(Some(until));
                let shown = show_page(app, state, runtime, result);
                set_until(None);
                return shown;
            }
            // One asked for before it.
            Some(_) => {}
            None => return false,
        }
    }
}

/// Keeps the last results on the screen, and the message opened from them,
/// until what the user types is found or [`KEEP_SHOWN`] is over. The state
/// has no rows and no selection meanwhile, so nothing acts on the mail that
/// still shows. False when no list shows.
fn keep_shown(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) -> bool {
    {
        let state_now = state.borrow();
        let Some(work) = state_now.mail_work.as_ref() else {
            return false;
        };
        // The next letter doesn't start the wait over.
        if !work.keeping.running() {
            if !mail_view_model::mail_shows(app) || state_now.mail_list_entries.row_count() == 0 {
                return false;
            }
            let app = app.as_weak();
            let state = Rc::downgrade(state);
            let runtime = runtime.clone();
            work.keeping
                .start(slint::TimerMode::SingleShot, KEEP_SHOWN, move || {
                    if let (Some(app), Some(state)) = (app.upgrade(), state.upgrade()) {
                        show_as_is(&app, &state, &runtime);
                    }
                });
        }
    }
    mail_view_model::drop_opening(&mut state.borrow_mut());
    true
}

/// Whether the window still shows the last results, which those that are
/// loading replace: until then nothing else changes them.
pub(super) fn keeps_shown(state: &InboxState) -> bool {
    state
        .mail_work
        .as_ref()
        .is_some_and(|work| work.keeping.running())
}

/// Lets mail show as the state has it again.
pub(super) fn stop_keeping(state: &InboxState) {
    if let Some(work) = state.mail_work.as_ref() {
        work.keeping.stop();
    }
}

/// Shows mail as the state has it, instead of what was kept on the screen.
fn show_as_is(app: &AppWindow, state: &Rc<RefCell<InboxState>>, runtime: &tokio::runtime::Handle) {
    stop_keeping(&state.borrow());
    if let Err(error) = render_current(app, state, runtime) {
        app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
    }
}

pub(super) fn enqueue(
    state: &Rc<RefCell<InboxState>>,
    core: CoreMailSource,
    operations: Vec<(i32, MailTarget, Operation)>,
) -> Result<(), String> {
    enqueue_request(state, core, operations, None, Vec::new())
}

/// The same for some of the rows the user chose, of which `as_asked` need no
/// change: like the changed ones, they don't stay checked.
pub(super) fn enqueue_beside(
    state: &Rc<RefCell<InboxState>>,
    core: CoreMailSource,
    operations: Vec<(i32, MailTarget, Operation)>,
    as_asked: Vec<i32>,
) -> Result<(), String> {
    enqueue_request(state, core, operations, None, as_asked)
}

fn enqueue_request(
    state: &Rc<RefCell<InboxState>>,
    core: CoreMailSource,
    operations: Vec<(i32, MailTarget, Operation)>,
    cancels_sends: Option<Vec<i64>>,
    as_asked: Vec<i32>,
) -> Result<(), String> {
    if operations.is_empty() {
        return Err("no message is selected".into());
    }
    // Marking by hand settles the read state: a wait for the open message
    // mustn't change it afterwards.
    if operations
        .iter()
        .any(|(_, _, operation)| operation.sets_read_state())
    {
        crate::read_marking::cancel();
    }
    let mut state = state.borrow_mut();
    let work = state
        .mail_work
        .as_mut()
        .ok_or("mail workers are unavailable")?;
    let ids: Vec<_> = operations.iter().map(|(id, _, _)| *id).collect();
    enqueue_batch(
        &work.actions,
        &mut work.pending,
        &ids,
        ActionRequest {
            core,
            epoch: work.epoch,
            operations,
            cancels_sends,
            as_asked,
        },
    )
}

pub(super) fn accepts_background(state: &InboxState, generation: u64) -> bool {
    state
        .mail_work
        .as_ref()
        .is_none_or(|work| !work.loading && work.generation == generation)
}
pub(super) fn generation(state: &InboxState) -> u64 {
    state.mail_work.as_ref().map_or(0, |work| work.generation)
}

/// A navigation load is in flight; its result supersedes a background one.
pub(super) fn loading(state: &InboxState) -> bool {
    state.mail_work.as_ref().is_some_and(|work| work.loading)
}

/// A load that replaces the list is in flight, so the list is empty until it
/// lands.
pub(super) fn replacing(state: &InboxState) -> bool {
    state
        .mail_work
        .as_ref()
        .is_some_and(|work| work.loading && work.replace)
}

pub(super) fn invalidate(state: &mut InboxState) {
    if let Some(work) = state.mail_work.as_mut() {
        work.generation = work.generation.wrapping_add(1);
        work.epoch = work.epoch.wrapping_add(1);
        work.loading = false;
        work.replace = false;
        work.moved.clear();
        work.pages.send_replace(None);
        work.keeping.stop();
    }
}

/// Carry out `operations` with `perform`, which takes the rows next to each
/// other that do the same in one go, and returns what came of each.
async fn collect_results<F, Fut>(
    epoch: u64,
    operations: Vec<(i32, MailTarget, Operation)>,
    perform: F,
) -> ActionResult
where
    F: Fn(Vec<MailTarget>, Operation) -> Fut,
    Fut: std::future::Future<Output = Vec<Result<Acted, String>>>,
{
    let undo_kind = operations
        .first()
        .and_then(|(_, _, operation)| operation.undo_kind())
        .filter(|kind| {
            operations
                .iter()
                .all(|(_, _, operation)| operation.undo_kind() == Some(*kind))
        });
    // A move from Drafts takes messages, of which a row can have several.
    let takes_drafts = operations
        .iter()
        .any(|(_, target, operation)| matches!(target, MailTarget::Drafts(_)) && operation.moves());
    let conversations = !takes_drafts
        && operations
            .iter()
            .all(|(_, target, _)| !matches!(target, MailTarget::Message { .. }));
    let mut result = ActionResult {
        epoch,
        ids: vec![],
        completed: vec![],
        moved: vec![],
        action_ids: vec![],
        refused: false,
        undoable: None,
        error: None,
        deletion_queued: false,
        transfer_started: None,
        reported: true,
        stopped: None,
        may_still_go_out: false,
    };
    let mut labels = Vec::new();
    // Rows whose mail had left the list, which are no longer to be shown.
    let mut left_before = 0;
    for alike in operations.chunk_by(|(_, _, one), (_, _, next)| one == next) {
        let operation = &alike[0].2;
        result.reported &= operation.reports_itself();
        let deletion = operation.queues_permanent_deletion();
        let transfer = operation.starts_transfer();
        let moves = operation.moves();
        let targets = alike.iter().map(|(_, target, _)| *target).collect();
        let done = perform(targets, operation.clone()).await;
        for ((id, _, _), done) in alike.iter().zip(done) {
            result.ids.push(*id);
            match done {
                // A JMAP message in the folder can be in Trash as well, which
                // Archive leaves as it is. The row stays, and checked.
                Ok(Acted::Done { action_ids, partly })
                    if action_ids.is_empty()
                        && matches!(operation, Operation::Archive(ArchiveFrom::Folder(_))) =>
                {
                    result.refused |= partly;
                }
                Ok(Acted::Done { action_ids, partly }) => {
                    if let Some((label, _)) = operation.label()
                        && !action_ids.is_empty()
                        && !labels.contains(&label)
                    {
                        labels.push(label);
                    }
                    result.action_ids.extend(action_ids);
                    result.refused |= partly;
                    result.deletion_queued |= deletion;
                    result.transfer_started = result.transfer_started.or(transfer);
                    result.completed.push(*id);
                    if moves {
                        result.moved.push(*id);
                    }
                }
                Ok(Acted::Gone) => {
                    left_before += 1;
                    result.completed.push(*id);
                    result.moved.push(*id);
                }
                // The row stays where it is, and checked.
                Ok(Acted::NotAllowed) => result.refused = true,
                Ok(Acted::NoArchive(address)) => {
                    result
                        .error
                        .get_or_insert(crate::undo::no_archive(&address));
                }
                Err(error) => {
                    result
                        .error
                        .get_or_insert(UiMessage::detail("Message action failed: {}", error));
                }
            }
        }
    }
    let done = result.completed.len() - left_before;
    if left_before > 0 && done == 0 && !result.refused {
        result.error.get_or_insert_with(gone);
    }
    if result.error.is_none() && !result.action_ids.is_empty() {
        result.undoable = undo_kind.map(|kind| UndoableBatch {
            kind,
            conversations,
            count: if takes_drafts {
                result.action_ids.len()
            } else {
                done
            },
            partly: result.refused,
            labels,
        });
    }
    result
}

fn enqueue_batch<T>(
    sender: &tokio::sync::mpsc::Sender<T>,
    pending: &mut HashSet<i32>,
    ids: &[i32],
    request: T,
) -> Result<(), String> {
    if ids.iter().any(|id| pending.contains(id)) {
        return Err("a message action is already pending".into());
    }
    sender
        .try_send(request)
        .map_err(|_| "mail action queue is busy; retry shortly".to_owned())?;
    pending.extend(ids);
    Ok(())
}

/// Whether an action on message `id` is still to be done.
pub(super) fn leaving(state: &InboxState, id: i32) -> bool {
    state
        .mail_work
        .as_ref()
        .is_some_and(|work| work.pending.contains(&id))
}

pub(super) fn actions_pending(state: &InboxState) -> bool {
    state
        .mail_work
        .as_ref()
        .is_some_and(|work| !work.pending.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_queue_rejects_without_reserving_ids_and_duplicate_actions_are_rejected() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        let mut pending = HashSet::new();
        enqueue_batch(&sender, &mut pending, &[1, 2], "first").unwrap();
        assert!(enqueue_batch(&sender, &mut pending, &[2], "duplicate").is_err());
        assert!(enqueue_batch(&sender, &mut pending, &[3], "full").is_err());
        assert_eq!(pending, HashSet::from([1, 2]));
        assert_eq!(receiver.try_recv().unwrap(), "first");
        enqueue_batch(&sender, &mut pending, &[3], "retry").unwrap();
        assert_eq!(receiver.try_recv().unwrap(), "retry");
    }

    #[test]
    fn refreshes_reread_every_loaded_row_up_to_one_read() {
        assert_eq!(refresh_limit(0, ""), PAGE_SIZE as i64);
        assert_eq!(refresh_limit(PAGE_SIZE + 1, ""), PAGE_SIZE as i64 + 1);
        assert_eq!(refresh_limit(150, ""), 150);
        assert_eq!(refresh_limit(100_000, ""), MAX_REFRESH_ROWS as i64);
        assert_eq!(
            refresh_limit(150, "invoice"),
            MAX_SEARCH_REFRESH_ROWS as i64
        );
    }

    /// A row in Drafts stands for messages, of which it can have several, but
    /// its marks are its conversation's.
    #[tokio::test]
    async fn what_leaves_drafts_is_told_of_as_messages() {
        let delete = vec![
            (1, MailTarget::Drafts(11), Operation::Action("trash".into())),
            (2, MailTarget::Drafts(12), Operation::Action("trash".into())),
        ];
        let result = collect_results(1, delete, |_, _| async {
            vec![Ok(queued_actions(vec![5, 6])), Ok(queued_actions(vec![7]))]
        })
        .await;
        assert_eq!(result.moved, [1, 2]);
        let told = result.undoable.unwrap();
        assert_eq!(
            (told.kind, told.conversations, told.count),
            ("trash", false, 3)
        );

        let star = vec![(1, MailTarget::Drafts(11), Operation::Action("star".into()))];
        let told = collect_results(1, star, queued).await.undoable.unwrap();
        assert_eq!(
            (told.kind, told.conversations, told.count),
            ("star", true, 1)
        );
    }

    /// All of it was done, which queued these actions.
    fn queued_actions(action_ids: Vec<i64>) -> Acted {
        Acted::Done {
            action_ids,
            partly: false,
        }
    }

    /// Carries out all it is asked and queues nothing.
    async fn nothing_queued(targets: Vec<MailTarget>, _: Operation) -> Vec<Result<Acted, String>> {
        vec![Ok(Acted::done()); targets.len()]
    }

    /// Queues an action for each target, with its conversation's id.
    async fn queued(targets: Vec<MailTarget>, _: Operation) -> Vec<Result<Acted, String>> {
        targets
            .iter()
            .map(|target| Ok(queued_actions(vec![target.thread_id()])))
            .collect()
    }

    #[tokio::test]
    async fn partial_failure_keeps_failed_ids_and_only_removes_successful_moves() {
        let calls = RefCell::new(Vec::new());
        let result = collect_results(
            7,
            vec![
                (
                    1,
                    MailTarget::Thread(101),
                    Operation::Action("archive".into()),
                ),
                (
                    2,
                    MailTarget::Message {
                        id: 202,
                        thread_id: 102,
                    },
                    Operation::Action("archive".into()),
                ),
                (3, MailTarget::Thread(103), Operation::Action("star".into())),
            ],
            |targets, _| {
                let threads = targets.iter().map(|target| target.thread_id());
                let threads = threads.collect::<Vec<_>>();
                calls.borrow_mut().push(threads.clone());
                async move {
                    threads
                        .into_iter()
                        .map(|thread| match thread {
                            102 => Err("database busy".into()),
                            _ => Ok(queued_actions(vec![thread * 10])),
                        })
                        .collect()
                }
            },
        )
        .await;
        assert_eq!(result.epoch, 7);
        assert_eq!(result.ids, vec![1, 2, 3]);
        assert_eq!(result.completed, vec![1, 3]);
        assert_eq!(result.moved, vec![1]);
        assert_eq!(result.action_ids, vec![1010, 1030]);
        // A batch that partly failed offers no Undo.
        assert_eq!(result.undoable, None);
        assert_eq!(
            result.error,
            Some(UiMessage::detail(
                "Message action failed: {}",
                "database busy"
            ))
        );
        // Those that do the same go in one call.
        assert_eq!(*calls.borrow(), [vec![101, 102], vec![103]]);
    }

    #[tokio::test]
    async fn a_snooze_keeps_the_time_it_reported() {
        let snooze = |at| vec![(1, MailTarget::Thread(101), Operation::Snooze(at))];
        let result = collect_results(0, snooze(Some(5_000)), nothing_queued).await;
        assert!(result.reported);
        // Unsnoozing says nothing of its own.
        let result = collect_results(0, snooze(None), nothing_queued).await;
        assert!(!result.reported);
        let mut mixed = snooze(Some(5_000));
        mixed.push((
            2,
            MailTarget::Thread(102),
            Operation::Action("archive".into()),
        ));
        let result = collect_results(0, mixed, nothing_queued).await;
        assert!(!result.reported);
    }

    #[tokio::test]
    async fn a_batch_of_one_undoable_action_offers_undo() {
        let archive = |id: i64| {
            (
                0,
                MailTarget::Thread(id),
                Operation::Action("archive".into()),
            )
        };
        let result = collect_results(1, vec![archive(1), archive(2)], queued).await;
        assert_eq!(result.action_ids, vec![1, 2]);
        assert_eq!(
            result.undoable,
            Some(UndoableBatch {
                kind: "archive",
                conversations: true,
                count: 2,
                partly: false,
                labels: vec![],
            })
        );

        // Single messages moved to a folder.
        let message = MailTarget::Message {
            id: 5,
            thread_id: 4,
        };
        let moved = collect_results(
            1,
            vec![(
                0,
                message,
                Operation::Drop(MailDropDestination::Folder { id: 9, from: None }),
            )],
            queued,
        )
        .await;
        assert_eq!(
            moved.undoable,
            Some(UndoableBatch {
                kind: "move",
                conversations: false,
                count: 1,
                partly: false,
                labels: vec![],
            })
        );

        // Back to the Inbox is a move too, from Spam, Archive or a folder.
        let to_inbox = collect_results(
            1,
            [
                MailDropDestination::Action("not_spam"),
                MailDropDestination::Action("unarchive"),
                MailDropDestination::Folder { id: 9, from: None },
            ]
            .into_iter()
            .zip(1..)
            .map(|(destination, id)| (0, MailTarget::Thread(id), Operation::Drop(destination)))
            .collect(),
            queued,
        )
        .await;
        assert_eq!(to_inbox.action_ids, vec![1, 2, 3]);
        assert_eq!(
            to_inbox.undoable,
            Some(UndoableBatch {
                kind: "move",
                conversations: true,
                count: 3,
                partly: false,
                labels: vec![],
            })
        );

        // Mixed, or past Undo's reach: no notice.
        let mixed = collect_results(
            1,
            vec![
                archive(1),
                (0, MailTarget::Thread(2), Operation::Action("star".into())),
            ],
            queued,
        )
        .await;
        assert_eq!(mixed.undoable, None);
        let deleted = collect_results(
            1,
            vec![(
                0,
                MailTarget::Thread(1),
                Operation::Action("delete_permanently".into()),
            )],
            queued,
        )
        .await;
        assert_eq!(deleted.undoable, None);
    }

    /// Archives conversations 1, 2 and 3: the folders of the second keep its
    /// mail, and those of the third keep some of it.
    #[tokio::test]
    async fn mail_its_folders_keep_stays_in_the_list_and_checked() {
        let archive = [1, 2, 3].map(|id| {
            (
                i32::try_from(id).unwrap(),
                MailTarget::Thread(id),
                Operation::Action("archive".into()),
            )
        });
        let result = collect_results(1, archive.to_vec(), |targets, _| async move {
            targets
                .iter()
                .map(|target| match target.thread_id() {
                    2 => Ok(Acted::NotAllowed),
                    id => Ok(Acted::Done {
                        action_ids: vec![id],
                        partly: id == 3,
                    }),
                })
                .collect()
        })
        .await;
        assert_eq!(result.ids, vec![1, 2, 3]);
        assert_eq!(result.completed, vec![1, 3]);
        assert_eq!(result.moved, vec![1, 3]);
        assert!(result.refused);
        assert!(result.error.is_none());
        assert_eq!(
            result.undoable,
            Some(UndoableBatch {
                kind: "archive",
                conversations: true,
                count: 2,
                partly: true,
                labels: vec![],
            })
        );

        let [_, kept, _] = archive;
        let refused = |_, _| async { vec![Ok(Acted::NotAllowed)] };
        let result = collect_results(1, vec![kept.clone()], refused).await;
        assert!(result.refused && result.completed.is_empty() && result.moved.is_empty());
        assert_eq!(result.undoable, None);

        // So does one that had nothing to archive in the folder.
        let from_folder = [1, 2].map(|id| {
            let operation = Operation::Archive(ArchiveFrom::Folder(7));
            (id, MailTarget::Thread(id.into()), operation)
        });
        let result = collect_results(1, from_folder.to_vec(), |_, _| async {
            vec![Ok(queued_actions(vec![1])), Ok(queued_actions(vec![]))]
        })
        .await;
        assert_eq!((result.completed, result.moved), (vec![1], vec![1]));
        assert_eq!(result.undoable.map(|batch| batch.count), Some(1));

        // Without an archive folder it stays too, and the notice names the
        // account. The mail of another account goes.
        let missing = |_, _| async {
            let address = "ana@example.org".to_owned();
            vec![Ok(Acted::NoArchive(address)), Ok(queued_actions(vec![1]))]
        };
        let mut other = kept.clone();
        other.0 = 4;
        let result = collect_results(1, vec![kept, other], missing).await;
        assert_eq!((result.completed, result.moved), (vec![4], vec![4]));
        assert_eq!(result.undoable, None);
        assert_eq!(
            result.error.unwrap().english(),
            "ana@example.org has no archive folder. To archive mail, create a folder named \
             “Archive” there."
        );
    }

    /// Mail that left the list meanwhile takes its row along, but the notice
    /// doesn't count it. When there was no other, it says why nothing moved.
    #[tokio::test]
    async fn mail_that_left_the_list_is_not_counted_as_moved() {
        let row = |id: i32| {
            let to = MailDropDestination::Folder {
                id: 9,
                from: Some(7),
            };
            (id, MailTarget::Thread(id.into()), Operation::Drop(to))
        };
        let gone_but_two = |targets: Vec<MailTarget>, _: Operation| async move {
            let acted = targets.iter().map(|target| match target.thread_id() {
                2 => Ok(queued_actions(vec![2])),
                _ => Ok(Acted::Gone),
            });
            acted.collect::<Vec<Result<Acted, String>>>()
        };
        let result = collect_results(1, vec![row(1), row(2), row(3)], gone_but_two).await;
        assert_eq!(result.completed, [1, 2, 3]);
        assert_eq!(result.moved, [1, 2, 3]);
        assert_eq!(result.error, None);
        assert_eq!(result.undoable.map(|batch| batch.count), Some(1));

        let result = collect_results(1, vec![row(1)], gone_but_two).await;
        assert_eq!((result.completed, result.moved), (vec![1], vec![1]));
        assert_eq!(result.undoable, None);
        assert_eq!(
            result.error.unwrap().english(),
            "Message action failed: message is no longer available"
        );
    }

    /// Labels from the menu, a key or a drop can be taken back. The notice
    /// names those that changed any mail.
    #[tokio::test]
    async fn labels_offer_undo_with_the_labels_that_changed() {
        let on = |id, operation: &Operation| (0, MailTarget::Thread(id), operation.clone());
        let changes = |targets: Vec<MailTarget>, _: Operation| async move {
            let acted = targets.iter().map(|target| match target.thread_id() {
                1 => Ok(Acted::done()),
                id => Ok(queued_actions(vec![id])),
            });
            acted.collect::<Vec<Result<Acted, String>>>()
        };
        let batch = |kind, labels: &[i64], count| {
            Some(UndoableBatch {
                kind,
                conversations: true,
                count,
                partly: false,
                labels: labels.to_vec(),
            })
        };
        let (add, remove) = (Operation::Label(7, true), Operation::Label(7, false));
        let other = Operation::Label(8, true);
        let dropped = Operation::Drop(MailDropDestination::Label(9));
        for (operations, undoable) in [
            (vec![on(2, &add), on(3, &add)], batch("label", &[7], 2)),
            (
                vec![on(2, &add), on(3, &other), on(4, &add)],
                batch("label", &[7, 8], 3),
            ),
            (vec![on(2, &remove)], batch("unlabel", &[7], 1)),
            (vec![on(2, &dropped)], batch("label", &[9], 1)),
            // It had the label already.
            (vec![on(1, &other), on(2, &add)], batch("label", &[7], 2)),
            (vec![on(1, &add)], None),
        ] {
            let result = collect_results(1, operations, changes).await;
            assert_eq!(result.undoable, undoable);
        }
    }

    #[test]
    fn operations_name_their_action_folder_and_label_for_the_core() {
        let from_3_to_9 = || {
            Some(ActionParams {
                target_folder_id: Some(9),
                source_folder_id: Some(3),
                ..ActionParams::default()
            })
        };
        let label = |id| {
            Some(ActionParams {
                label_id: Some(id),
                ..ActionParams::default()
            })
        };
        let copy = |other_account| Operation::Copy {
            folder_id: 9,
            other_account,
            from: Some(3),
        };
        for (operation, kind, params) in [
            (Operation::Action("trash".into()), ActionKind::Trash, None),
            (Operation::Action("star".into()), ActionKind::Star, None),
            (
                Operation::Action("delete_permanently".into()),
                ActionKind::DeletePermanently,
                None,
            ),
            (
                Operation::Drop(MailDropDestination::Action("archive")),
                ActionKind::Archive,
                None,
            ),
            (
                Operation::Drop(MailDropDestination::Folder {
                    id: 9,
                    from: Some(3),
                }),
                ActionKind::Move,
                from_3_to_9(),
            ),
            (copy(false), ActionKind::Copy, from_3_to_9()),
            (Operation::Label(7, true), ActionKind::AddLabel, label(7)),
            (
                Operation::Drop(MailDropDestination::Label(7)),
                ActionKind::AddLabel,
                label(7),
            ),
            (
                Operation::Label(7, false),
                ActionKind::RemoveLabel,
                label(7),
            ),
        ] {
            assert_eq!(operation.core_action(), Some((kind, params)));
        }
        // These go row by row, each in its own way.
        for other in [
            Operation::EmptyTrash(None),
            Operation::Drop(MailDropDestination::Transfer(9)),
            copy(true),
            Operation::Snooze(None),
        ] {
            assert_eq!(other.core_action(), None);
        }
    }

    /// What each move of a batch keeps back because it waits to be sent
    /// decides whether the batch goes, asks first, or is refused.
    #[test]
    fn trash_asks_before_it_cancels_a_send_and_other_moves_of_only_waiting_mail_are_refused() {
        let kept = |scheduled: &[i64], sending: &[i64], moves_other_mail| {
            Some(KeptForSending {
                scheduled: scheduled.to_vec(),
                sending: sending.to_vec(),
                moves_other_mail,
            })
        };
        let ask = |kind, drafts: &[i64]| {
            let drafts = drafts.to_vec();
            Sends::Ask(SendTrashQuestion { kind, drafts })
        };
        let scheduled_refusal = || {
            Sends::Refuse(UiMessage::plain(
                "A scheduled message stays where it is until it's sent. Cancel send to move it.",
            ))
        };
        let sending_refusal = || {
            Sends::Refuse(UiMessage::plain(
                "A message that is being sent can't be moved.",
            ))
        };
        let trash = ActionKind::Trash;

        // Nothing waits.
        assert_eq!(sends_in(1, &[(trash, true, None)], false), Sends::Go);
        // Trash asks first, about a message, a conversation or a selection.
        let message = [(trash, false, kept(&[5], &[], false))];
        assert_eq!(sends_in(1, &message, false), ask("message", &[5]));
        let conversation = [(trash, true, kept(&[5, 6], &[], true))];
        assert_eq!(
            sends_in(1, &conversation, false),
            ask("conversation", &[5, 6])
        );
        let selection = [
            (trash, true, kept(&[5], &[], false)),
            (trash, true, None),
            (trash, true, kept(&[6], &[7], true)),
        ];
        assert_eq!(sends_in(3, &selection, false), ask("several", &[5, 6]));
        // Once the user agrees, it cancels those sends first.
        let agreed = [(trash, true, kept(&[6, 5], &[7], false))];
        assert_eq!(sends_in(1, &agreed, true), Sends::Cancel(vec![5, 6]));
        // Other moves leave such mail where it is and move the rest.
        let archive = [(ActionKind::Archive, true, kept(&[5], &[], true))];
        assert_eq!(sends_in(1, &archive, false), Sends::Go);
        let sending = [(trash, true, kept(&[], &[7], true))];
        assert_eq!(sends_in(1, &sending, false), Sends::Go);
        // A move of nothing else is refused, and says what to do.
        let archive = [(ActionKind::Archive, false, kept(&[5], &[], false))];
        assert_eq!(sends_in(1, &archive, false), scheduled_refusal());
        let moved = [(ActionKind::Move, false, kept(&[5], &[7], false))];
        assert_eq!(sends_in(1, &moved, true), scheduled_refusal());
        // A send on its way out can't be cancelled, so Trash doesn't offer to.
        let sending = [(trash, false, kept(&[], &[7], false))];
        assert_eq!(sends_in(1, &sending, false), sending_refusal());
        // A refusal stops the whole batch: nothing in it goes without Undo.
        let mixed = [
            (trash, true, kept(&[5], &[], false)),
            (trash, true, kept(&[], &[7], false)),
        ];
        assert_eq!(sends_in(2, &mixed, false), sending_refusal());
    }

    /// A permanent deletion is confirmed before it is made, so it cancels the
    /// scheduled sends of what it deletes without asking. Mail on its way
    /// out stays as the rest goes, and a deletion of nothing else is
    /// refused, as is emptying a Trash that holds any.
    #[test]
    fn a_confirmed_deletion_cancels_scheduled_sends_and_leaves_mail_on_its_way_out() {
        let kept = |scheduled: &[i64], sending: &[i64], moves_other_mail| {
            Some(KeptForSending {
                scheduled: scheduled.to_vec(),
                sending: sending.to_vec(),
                moves_other_mail,
            })
        };
        let refusal = || {
            Sends::Refuse(UiMessage::plain(
                "A message that is being sent can't be deleted.",
            ))
        };
        let delete = ActionKind::DeletePermanently;

        assert_eq!(sends_in(1, &[(delete, true, None)], false), Sends::Go);
        // Scheduled mail goes with its send cancelled, alone or with the rest.
        let message = [(delete, false, kept(&[5], &[], false))];
        assert_eq!(sends_in(1, &message, false), Sends::Cancel(vec![5]));
        let conversation = [(delete, true, kept(&[6, 5], &[7], true))];
        assert_eq!(sends_in(1, &conversation, false), Sends::Cancel(vec![5, 6]));
        // Mail on its way out stays as the rest goes.
        let sending = [(delete, true, kept(&[], &[7], true))];
        assert_eq!(sends_in(1, &sending, false), Sends::Go);
        // A deletion of nothing else is refused, and so is emptying Trash,
        // which keeps nothing back.
        let sending = [(delete, false, kept(&[], &[7], false))];
        assert_eq!(sends_in(1, &sending, false), refusal());
        let emptied = [(delete, true, kept(&[5], &[7], false))];
        assert_eq!(sends_in(1, &emptied, false), refusal());
        // Trash in the same batch still asks first, then both are cancelled.
        let mixed = [
            (ActionKind::Trash, false, kept(&[5], &[], false)),
            (delete, false, kept(&[6], &[], false)),
        ];
        assert_eq!(
            sends_in(2, &mixed, false),
            Sends::Ask(SendTrashQuestion {
                kind: "several",
                drafts: vec![5]
            })
        );
        assert_eq!(sends_in(2, &mixed, true), Sends::Cancel(vec![5, 6]));
    }

    #[test]
    fn a_refused_move_tells_why_until_the_user_closes_the_notice() {
        use flectar_mail_core::events::ChangeFailure;
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct Headless(Rc<MinimalSoftwareWindow>);
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let state = Rc::new(RefCell::new(InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        )));
        crate::undo::install(&app, &state, runtime.handle(), ExternalUrlOpener::default());
        let notice = app.global::<Notice>();

        for message in [
            UiMessage::plain(
                "A scheduled message stays where it is until it's sent. Cancel send to move it.",
            ),
            UiMessage::plain("A message that is being sent can't be moved."),
        ] {
            let refusal = message.key();
            report(
                &app,
                ActionResult::stopped(0, vec![1], Stopped::Tells(message)),
            );
            assert!(notice.get_shown());
            assert_eq!(notice.get_message().key, refusal);
            // Nothing moved, so there is nothing to take back.
            assert_eq!(notice.get_action(), "");
        }

        // A failure the core reports stays too.
        let operations = vec![(
            1,
            MailTarget::Thread(101),
            Operation::Action("archive".into()),
        )];
        let result = runtime.block_on(collect_results(0, operations, |_, _| async {
            vec![Err("database busy".to_owned())]
        }));
        report(&app, result);
        let message = notice.get_message();
        assert_eq!(message.key, "Message action failed: {}");
        assert_eq!(message.argument, "database busy");
        assert_eq!(notice.get_action(), "");

        // So does mail that its folders keep as it is. Next to mail that was
        // archived, which Undo takes back, a second line says so.
        let archive = |allowed: i64| {
            let operations = [101, 102].map(|id| {
                (
                    i32::try_from(id).unwrap(),
                    MailTarget::Thread(id),
                    Operation::Action("archive".into()),
                )
            });
            let result = runtime.block_on(collect_results(
                0,
                operations.to_vec(),
                |targets, _| async move {
                    let allows = |target: &MailTarget| target.thread_id() <= allowed;
                    targets
                        .iter()
                        .map(|target| match allows(target) {
                            true => Ok(queued_actions(vec![7])),
                            false => Ok(Acted::NotAllowed),
                        })
                        .collect()
                },
            ));
            report(&app, result);
            (
                notice.get_message().key.to_string(),
                notice.get_note_message().key.to_string(),
                notice.get_action().to_string(),
            )
        };
        let shows = |message: &str, note: &str, action: &str| {
            (message.to_owned(), note.to_owned(), action.to_owned())
        };
        assert_eq!(
            archive(101),
            shows(
                "{} conversations archived.",
                "You don't have permission to change some of this mail.",
                "undo"
            )
        );
        assert_eq!(
            archive(0),
            shows("You don't have permission to change this mail.", "", "")
        );
        assert_eq!(
            archive(102),
            shows("{} conversations archived.", "", "undo")
        );

        // A server that refuses later what the notice told of as done has
        // that said in its place, once for all of it (#1407).
        let mut pending = crate::startup::PendingCoreUpdates::default();
        for id in 5..8 {
            pending.record_failed_change(id, ChangeFailure::Said(format!("no {id}")));
        }
        let failed = pending.failed_changes.take().unwrap();
        assert_eq!(failed.action_ids.len(), 3);
        let refused = || {
            let message = notice.get_message();
            assert!(notice.get_shown());
            assert_eq!(
                message.key,
                "The mail server didn't make the change. It said: {}"
            );
            assert_eq!(message.argument, "no 7");
            assert_eq!(notice.get_action(), "");
        };
        assert_eq!(archive(102).2, "undo");
        crate::undo::changes_failed(&app, failed);
        refused();
        // Nor does it say so when the refusal came first.
        assert_eq!(archive(102).2, "");
        refused();
        notice.invoke_dismiss();
        assert!(!notice.get_shown());

        // Undo still takes back the part that the server did.
        let fail = |id: i64, error: &str| {
            let mut pending = crate::startup::PendingCoreUpdates::default();
            pending.record_failed_change(id, ChangeFailure::Said(error.to_owned()));
            crate::undo::changes_failed(&app, pending.failed_changes.take().unwrap());
        };
        let failure = "The mail server didn't make the change. It said: {}";
        let state = || {
            let message = notice.get_message().key;
            let note = notice.get_note_message();
            (message, note.key, notice.get_action())
        };
        let moved = "Rule applied to {} messages.";
        let ruled = |changed, action_ids| {
            let run = flectar_mail_core::rules::RuleRun {
                action_ids,
                changed,
                ..Default::default()
            };
            crate::undo::ruled(&app, run);
        };
        ruled(2, vec![20, 21]);
        fail(21, "no\u{202e}\r\n21");
        assert_eq!(state(), (moved.into(), failure.into(), "undo".into()));
        assert_eq!(notice.get_note_message().argument, "no  21");
        fail(20, "no 20");
        assert_eq!(state(), (failure.into(), "".into(), "".into()));
        notice.invoke_dismiss();
        // Also when the refusal came first.
        fail(31, "no 31");
        ruled(2, vec![30, 31]);
        assert_eq!(state(), (moved.into(), failure.into(), "undo".into()));
        notice.invoke_dismiss();
        assert!(!notice.get_shown());

        // A notice of something else, and its Undo, stays. The failure shows
        // once it is gone.
        ruled(1, vec![40]);
        fail(50, "no 50");
        assert_eq!(state(), (moved.into(), "".into(), "undo".into()));
        notice.invoke_dismiss();
        assert_eq!(state(), (failure.into(), "".into(), "".into()));
        assert!(notice.get_shown());
        notice.invoke_dismiss();
        assert!(!notice.get_shown());
    }

    /// The user moves a draft that waits in Scheduled on an IMAP account.
    /// Archive leaves it where it is and says what to do. Move to trash
    /// asks first, since it cancels the send: No leaves everything as it
    /// was, and Yes cancels the send and moves the draft, which Undo in the
    /// notice puts back in Drafts, no longer scheduled.
    #[test]
    fn trash_asks_before_it_cancels_a_scheduled_send() {
        use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
        use flectar_mail_core::db::repo;
        use flectar_mail_core::models::{
            AccountSettings, Address, AuthKind, ConnectionSecurity, MailConnectionSettings,
            MailProtocol, Provider, QueueSendArgs, SaveDraftArgs, roles,
        };
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use std::sync::mpsc;
        type Event = Box<dyn FnOnce() + Send>;
        /// Hands what comes back to the window's thread to the test.
        struct Events(mpsc::Sender<Event>);
        impl slint::platform::EventLoopProxy for Events {
            fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
                Ok(())
            }
            fn invoke_from_event_loop(&self, event: Event) -> Result<(), slint::EventLoopError> {
                let sent = self.0.send(event);
                sent.map_err(|_| slint::EventLoopError::EventLoopTerminated)
            }
        }
        struct Headless(Rc<MinimalSoftwareWindow>, mpsc::Sender<Event>);
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(
                &self,
            ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(self.0.clone())
            }
            fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
                Some(Box::new(Events(self.1.clone())))
            }
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let (events, waiting) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless(window, events))).unwrap();
        let app = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();

        // An IMAP account whose server does not answer: nothing is sent.
        let (closed_port, _port_in_use) = crate::closed_port::closed_loopback_port();
        let source = runtime
            .block_on(CoreMailSource::start(
                flectar_mail_core::config::Paths::for_tests(dir.path()),
                Arc::new(DevelopmentFileCredentialStore::new(
                    dir.path().join("credentials.json"),
                )),
                Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
            ))
            .unwrap();
        let core = source.file_core();
        let account_id = runtime
            .block_on(core.db.write(move |conn| {
                let account_id = repo::accounts::insert(
                    conn,
                    &repo::accounts::NewAccount {
                        email: "later@example.com",
                        display_name: Some("Later User"),
                        avatar_url: None,
                        provider: Provider::Generic,
                        auth_kind: AuthKind::Password,
                        mail_protocol: MailProtocol::Imap,
                        username: "later",
                        jmap_url: "",
                        jmap_account_id: None,
                        ews_url: "",
                        incoming_host: "127.0.0.1",
                        incoming_port: closed_port,
                        smtp_host: "127.0.0.1",
                        smtp_port: closed_port,
                    },
                    &AccountSettings::new(MailConnectionSettings::new(
                        ConnectionSecurity::Tls,
                        ConnectionSecurity::Tls,
                    )),
                )?;
                for (path, role) in [
                    ("INBOX", roles::INBOX),
                    ("Sent", roles::SENT),
                    ("Drafts", roles::DRAFTS),
                    ("Archive", roles::ARCHIVE),
                    ("Trash", roles::TRASH),
                ] {
                    repo::folders::upsert(conn, account_id, path, None, Some(role))?;
                }
                Ok(account_id)
            }))
            .unwrap();

        // A new draft from the composer, scheduled for one hour later.
        let draft_id = runtime
            .block_on(source.save_draft(SaveDraftArgs {
                draft_id: None,
                account_id,
                from: None,
                to: vec![Address {
                    name: Some("Alice Chen".into()),
                    email: "alice@example.com".into(),
                }],
                cc: vec![],
                bcc: vec![],
                subject: "Monday plans".into(),
                body_text: "See you on Monday.".into(),
                body_html: None,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: vec![],
                request_read_receipt: false,
                importance: Default::default(),
            }))
            .unwrap();
        runtime
            .block_on(source.queue_send(
                QueueSendArgs {
                    draft_id,
                    send_at: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
                    remind_at: None,
                },
                false,
            ))
            .unwrap();
        let thread_id = runtime.block_on(core.scheduled_sends()).unwrap()[0]
            .thread_id
            .unwrap();
        let folder_role = || {
            runtime
                .block_on(core.db.read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                         WHERE m.id = ?1",
                        [draft_id],
                        |row| row.get::<_, String>(0),
                    )?)
                }))
                .unwrap()
        };
        let scheduled = || runtime.block_on(core.scheduled_sends()).unwrap().len();

        let (favicons, _) = bounded_ui_channel();
        let (avatars, _) = bounded_ui_channel();
        let state = Rc::new(RefCell::new(InboxState::empty(
            None,
            UiSender::new(favicons, UiWake::new(app.as_weak(), |_| {})),
            None,
            UiSender::new(avatars, UiWake::new(app.as_weak(), |_| {})),
            false,
            false,
            WarmStartCacheWriter::spawn(runtime.handle(), dir.path().join("warm.json")),
        )));
        state.borrow_mut().core = Some(source.clone());
        // The action queue, whose batches the test runs as its worker would.
        let (actions, mut requests) = tokio::sync::mpsc::channel(8);
        let (pages, _) = tokio::sync::watch::channel(None);
        let (_, results) = bounded_ui_channel();
        state.borrow_mut().mail_work = Some(MailWork {
            pages,
            results: Rc::new(RefCell::new(results)),
            actions,
            generation: 0,
            epoch: 0,
            loading: false,
            replace: false,
            opened_at_row: false,
            moved: HashSet::new(),
            pending: HashSet::new(),
            asking: None,
            keeping: Timer::default(),
            one_step: ONE_STEP,
            until: None,
        });
        crate::undo::install(&app, &state, runtime.handle(), ExternalUrlOpener::default());
        answer_send_trash(&app, &state);
        let notice = app.global::<Notice>();
        let thread = MailTarget::Thread(thread_id);
        let draft = MailTarget::Message {
            id: draft_id,
            thread_id,
        };
        // A batch as the user starts it.
        let start = |target, action: &str| {
            runtime.block_on(run(ActionRequest {
                core: source.clone(),
                epoch: 0,
                operations: vec![(1, target, Operation::Action(action.into()))],
                cancels_sends: None,
                as_asked: Vec::new(),
            }))
        };

        // Archive leaves the draft where it is, and the notice says what to
        // do. So it does on a row in Scheduled, though its conversation may
        // have other mail to move.
        let from_scheduled = MailTarget::Scheduled(thread_id);
        for target in [draft, from_scheduled] {
            report(&app, start(target, "archive"));
            assert!(notice.get_shown());
            assert_eq!(
                notice.get_message().key,
                "A scheduled message stays where it is until it's sent. Cancel send to move it."
            );
            notice.invoke_dismiss();
        }
        assert_eq!(folder_role(), roles::DRAFTS);
        assert_eq!(scheduled(), 1);

        // Move to trash asks first, for the conversation (the default
        // grouping) and for the message (the grouping by messages).
        // A row in Drafts asks as its conversation does, and one in Scheduled
        // as its message does.
        let from_drafts = MailTarget::Drafts(thread_id);
        for (target, kind) in [
            (thread, "conversation"),
            (from_drafts, "conversation"),
            (from_scheduled, "message"),
            (draft, "message"),
        ] {
            let result = start(target, "trash");
            assert!(result.completed.is_empty());
            let Some(Stopped::Asks {
                question,
                core: asked,
                operations,
            }) = result.stopped
            else {
                panic!("Trash of a scheduled draft asks first");
            };
            let drafts = vec![draft_id];
            assert_eq!(question, SendTrashQuestion { kind, drafts });
            ask(&app, &state, question, asked, operations);
            assert!(app.get_send_trash_open());
            assert_eq!(app.get_send_trash_kind(), kind);
            assert_eq!(app.get_send_trash_count(), 1);
            assert_eq!(folder_role(), roles::DRAFTS);
            assert_eq!(scheduled(), 1);
            if kind == "conversation" {
                // No: the dialog closes, and nothing changes.
                app.set_send_trash_open(false);
                app.invoke_send_trash_cancelled();
                let inbox = state.borrow();
                assert!(inbox.mail_work.as_ref().unwrap().asking.is_none());
                assert!(requests.try_recv().is_err());
            }
        }

        // Yes cancels the send and moves the draft.
        app.set_send_trash_open(false);
        app.invoke_send_trash_confirmed();
        let request = requests.try_recv().unwrap();
        assert_eq!(request.cancels_sends, Some(vec![draft_id]));
        report(&app, runtime.block_on(run(request)));
        assert_eq!(folder_role(), roles::TRASH);
        assert_eq!(scheduled(), 0);
        let message = notice.get_message();
        assert_eq!(message.key, "{} messages moved to Trash.");
        assert_eq!(message.argument, "1");
        assert_eq!(notice.get_action(), "undo");

        // Undo puts the draft back in Drafts, and its send stays cancelled.
        // Meanwhile the notice stays, without its button.
        notice.invoke_act();
        assert!(notice.get_shown());
        assert_eq!(notice.get_action(), "");
        while notice.get_shown() {
            waiting.recv_timeout(Duration::from_secs(5)).unwrap()();
        }
        assert_eq!(folder_role(), roles::DRAFTS);
        assert_eq!(scheduled(), 0);

        // A row in Scheduled that nothing waits in any more takes nothing.
        report(&app, start(from_scheduled, "trash"));
        assert_eq!(notice.get_message().key, "Message action failed: {}");
        assert_eq!(folder_role(), roles::DRAFTS);
    }

    #[tokio::test]
    async fn waiting_for_a_mutation_does_not_block_the_executor() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let worker_gate = gate.clone();
        let worker = tokio::spawn(collect_results(
            0,
            vec![(
                1,
                MailTarget::Thread(101),
                Operation::Action("archive".into()),
            )],
            move |_, _| {
                let gate = worker_gate.clone();
                async move {
                    gate.acquire().await.unwrap().forget();
                    vec![Ok(Acted::done())]
                }
            },
        ));
        tokio::task::yield_now().await;
        assert!(!worker.is_finished());
        gate.add_permits(1);
        assert_eq!(worker.await.unwrap().completed, vec![1]);
    }
}
