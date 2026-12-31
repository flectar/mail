//! Links to a message (#1537): the `mid:` address (RFC 2392) of its
//! Message-ID, which "Copy link" gives out and which opens the message again,
//! from an event, the command line or another app.
//!
//! A link comes from outside, so it only ever shows a message that is here, as
//! a click on its notification does. For one that isn't, the search for it
//! shows, whose end offers to search the servers: nothing asks them before.

use super::*;
use flectar_mail_core::mid_url;
use flectar_mail_core::models::LinkedMessage;
use std::collections::VecDeque;

/// More links than this waiting at once are ignored.
const MAX_WAITING: usize = 16;

struct Links {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: tokio::runtime::Handle,
}

thread_local! {
    static LINKS: RefCell<Option<Rc<Links>>> = const { RefCell::new(None) };
    /// The links that wait for the mail store, as they came in.
    static WAITING: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}

/// Where a link was followed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    /// In an event of this account, which stays there if the message is gone.
    Event(i64),
    /// On the command line or in another app.
    Outside,
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    LINKS.set(Some(Rc::new(Links {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
    })));
    attach(&ReaderRef::main(app));
}

/// "Copy link" in a reader's menu.
pub(super) fn attach(reader: &ReaderRef) {
    let host = reader.host();
    reader.global::<MessageLink>().on_copied(move || {
        if let Some(reader) = host.upgrade() {
            crate::undo::tell(reader.app(), UiMessage::plain("Copied link"));
        }
    });
}

/// Keeps links from outside until the mail store is ready. Returns how many
/// were kept, too long and dropped, as the links to write mail are counted.
pub(super) fn wait(app: &AppWindow, links: &[impl AsRef<str>]) -> (usize, usize, usize) {
    let (mut kept, mut too_long, mut dropped) = (0, 0, 0);
    WAITING.with_borrow_mut(|waiting| {
        for link in links.iter().map(AsRef::as_ref) {
            if link.len() > mid_url::MAX_BYTES {
                too_long += 1;
            } else if mid_url::message_id(link).is_none() {
                crate::undo::tell(app, not_here());
            } else if waiting.len() == MAX_WAITING {
                dropped += 1;
            } else {
                waiting.push_back(link.to_owned());
                kept += 1;
                continue;
            }
            crate::mailto_links::dealt_with(link);
        }
    });
    (kept, too_long, dropped)
}

fn not_here() -> UiMessage {
    UiMessage::plain("The email isn't on this device. It may have been deleted.")
}

pub(super) fn waits() -> bool {
    WAITING.with_borrow(|waiting| !waiting.is_empty())
}

/// Opens the links that wait, once the mail store is ready.
pub(super) fn open_waiting(app: &AppWindow) {
    if !app.get_startup_ready() || LINKS.with_borrow(Option::is_none) {
        return;
    }
    // The window's first frame can still end this process, and the one that
    // replaces it gets the links.
    #[cfg(desktop)]
    if crate::gpu_start::under_way() {
        return;
    }
    let waiting = WAITING.take();
    for link in &waiting {
        crate::mailto_links::dealt_with(link);
    }
    // The main window shows one message, the last of them.
    #[cfg(desktop)]
    let each = app.get_notification_open_in_window();
    #[cfg(mobile)]
    let each = false;
    let skipped = if each {
        0
    } else {
        waiting.len().saturating_sub(1)
    };
    for link in waiting.into_iter().skip(skipped) {
        open(link, Source::Outside);
    }
}

/// Opens the message that `link` names.
pub(super) fn open(link: String, from: Source) {
    let Some(links) = LINKS.with_borrow(Clone::clone) else {
        return;
    };
    let Some(core) = links.state.borrow().core.clone() else {
        return;
    };
    let Some(app) = links.app.upgrade() else {
        return;
    };
    // Written anew, a link from elsewhere has only what a search reads.
    let Some(link) = mid_url::message_id(&link).and_then(|id| mid_url::for_message_id(&id)) else {
        return;
    };
    let account_id = match from {
        Source::Event(account_id) => account_id,
        Source::Outside => links.state.borrow().scope_account().unwrap_or_default(),
    };
    #[cfg(desktop)]
    let own_window = from == Source::Outside && app.get_notification_open_in_window();
    let query = format!("{link} in:anywhere");
    let task = links.runtime.spawn(async move {
        let found = core.message_for_link(link, account_id).await?;
        #[cfg(desktop)]
        if own_window && let Some(message) = &found {
            let row = core
                .notification_row(message.account_id, message.thread_id, message.message_id)
                .await?;
            return Ok((found, row));
        }
        Ok((found, None::<crate::mail::MailMessage>))
    });
    let abort = task.abort_handle();
    let app = links.app.clone();
    let spawned = slint::spawn_local(async move {
        let result = task
            .await
            .unwrap_or_else(|error| Err::<_, String>(error.to_string()));
        let Some(app) = app.upgrade() else {
            return;
        };
        match result {
            Ok((Some(message), row)) => {
                #[cfg(desktop)]
                if let Some(row) = row
                    && crate::reader_window::open_notified(row, message.message_id, None)
                {
                    return;
                }
                #[cfg(mobile)]
                let _ = row;
                show(&app, &links.state, &query, Some(&message));
            }
            Ok((None, _)) => {
                if from == Source::Outside {
                    show(&app, &links.state, &query, None);
                }
                crate::undo::tell(&app, not_here());
            }
            Err(error) => crate::undo::tell(
                &app,
                UiMessage::detail("Could not show the message: {}", error),
            ),
        }
    });
    if spawned.is_err() {
        abort.abort();
    }
}

/// Shows what the search for a link finds in every folder of every account the
/// list shows, and opens `message` once its page arrives, as a notification's
/// message opens. Others with its Message-ID are listed beside it.
fn show(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    query: &str,
    message: Option<&LinkedMessage>,
) {
    app.set_active_view("mail".into());
    // The active mail profile can leave accounts out; every account's mail
    // shows without one.
    let shown = match message {
        Some(message) => state.borrow().shows_account(message.account_id),
        None => state.borrow().profile_accounts.is_none(),
    };
    if !shown {
        app.invoke_select_mail_profile("".into());
    }
    let (scope, row) = {
        let state = state.borrow();
        // A search keeps to the account of the list shown.
        let scope = match state.scope {
            scope @ Scope::Unified(_) => scope,
            _ => Scope::UNIFIED_INBOX,
        };
        let row = message.map(|message| match state.grouping {
            MailGrouping::Conversations => message.thread_id,
            MailGrouping::Messages => message.message_id,
        });
        (scope, row.and_then(|row| i32::try_from(row).ok()))
    };
    mail_view_model::go_to(app, state, scope, query, row);
}
