//! Opening mailto links, whether clicked in a message or handed over by the
//! system when Flectar Mail is the default email app, and what other apps
//! share on Android.
//!
//! Links wait until the mail store is ready and an account can send, then
//! each opens the main window's composer pre-filled for the user to review;
//! nothing is sent on a link's behalf. That composer holds one message, so a
//! link never replaces what the user is writing: a blank composer is reused,
//! anything else is saved to Drafts first. Messages moved into windows of
//! their own are left alone.

use super::*;
use flectar_mail_core::mailto::{self, Extras, Mailbox, Mailto};
use flectar_mail_core::mid_url;
use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

#[cfg(target_os = "macos")]
mod macos;

/// Whether the app opens `uri`: a mailto link, or one to a message (RFC 2392),
/// which [`crate::message_link`] opens.
#[cfg(desktop)]
pub(crate) fn is_link(uri: &str) -> bool {
    mailto::is_mailto(uri) || mid_url::is_mid(uri)
}

/// More mail links than this in one launch are ignored.
#[cfg(desktop)]
pub(crate) const MAX_LAUNCH_LINKS: usize = 16;

/// The option the Windows registration puts before the link it passes:
/// `flectar-mail.exe --mailto "%1"`, for `mid:` links as well.
#[cfg(desktop)]
pub(crate) const MAILTO_OPTION: &str = "--mailto";

/// The mail links a launch was opened with, or `None` for a launch that is
/// not about mail links, whose options then apply as usual.
///
/// - `--mailto <link>` must be the whole command line, as Thunderbird
///   requires of its `-osint` launches: a link that broke out of its quotes
///   could otherwise add options such as `--background`. Anything else after
///   `--mailto` opens nothing.
/// - Desktop entries pass each link as its own argument (`%U`), so every
///   `mailto:` or `mid:` argument is a link and other arguments are ignored.
#[cfg(desktop)]
pub(crate) fn launch_links(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> Option<Vec<String>> {
    let arguments = arguments.into_iter().collect::<Vec<_>>();
    if arguments.iter().any(|argument| argument == MAILTO_OPTION) {
        return Some(match arguments.as_slice() {
            [option, link] if option == MAILTO_OPTION => link
                .to_str()
                .filter(|link| is_link(link))
                .map(|link| vec![link.to_owned()])
                .unwrap_or_default(),
            _ => Vec::new(),
        });
    }
    let links = arguments
        .iter()
        .filter_map(|argument| argument.to_str())
        .filter(|argument| is_link(argument))
        .take(MAX_LAUNCH_LINKS)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    (!links.is_empty()).then_some(links)
}

/// How long a link waits for the open message's sender identity, which
/// loads just after the composer opens, before saving that message anyway.
const IDENTITY_RETRY: Duration = Duration::from_millis(100);
const IDENTITY_RETRIES: u32 = 50;

/// More links than this waiting at once are ignored.
const MAX_PENDING_LINKS: usize = 16;

/// What another app hands over to write a message with: a mailto link, fields
/// beside it, and files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shared {
    /// The mailto link, when a tap on one started this.
    pub link: Option<String>,
    pub extras: Extras,
    /// The files' addresses, which only the host's document provider reads
    /// ([`crate::documents::DocumentProvider::copy_shared`]).
    pub files: Vec<String>,
}

/// The links this process was handed and hasn't opened yet, for a process that
/// replaces it. Apart from `LINKS`, which only the UI thread can read: that one
/// may be stuck in the graphics driver.
static UNOPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Links came in, on any thread. `open_noted` opens them.
pub(crate) fn note<S: AsRef<str>>(uris: impl IntoIterator<Item = S>) {
    UNOPENED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(uris.into_iter().map(|uri| uri.as_ref().to_owned()));
}

/// The link opened, or never will.
pub(super) fn dealt_with(uri: &str) {
    let mut unopened = UNOPENED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(index) = unopened.iter().position(|unopened| unopened == uri) {
        unopened.remove(index);
    }
}

/// The links a process that replaces this one has to open, in the order they
/// came in.
#[cfg(desktop)]
pub(crate) fn unopened() -> Vec<String> {
    UNOPENED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|uri| uri.trim().to_owned())
        .collect()
}

/// Whether an argument of this process is a link it was started with.
#[cfg(desktop)]
pub(crate) fn link_argument(argument: &std::ffi::OsStr) -> bool {
    argument.to_str().is_some_and(is_link)
}

/// A message waiting to open.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Waiting {
    /// The link that asks for it, as it came in.
    link: Option<String>,
    message: Mailto,
    files: Vec<String>,
    /// Whether another app shared it, rather than a link asking for it.
    shared: bool,
}

impl Waiting {
    /// The message opened, or never will.
    fn dealt_with(&self) {
        if let Some(link) = &self.link {
            dealt_with(link);
        }
    }
}

#[derive(Default)]
struct Links {
    pending: VecDeque<Waiting>,
    composers: Option<Rc<composer::Composers>>,
    scheduled: bool,
    /// Retries spent waiting for the open message's sender identity.
    identity_waits: u32,
}

/// Queues parsed links up to the waiting limit. Returns how many were queued,
/// unreadable and dropped.
fn queue_links<S: AsRef<str>>(
    links: &mut Links,
    uris: impl IntoIterator<Item = S>,
) -> (usize, usize, usize) {
    queue_messages(
        links,
        uris.into_iter().map(|uri| {
            let uri = uri.as_ref();
            let Some(message) = mailto::parse(uri) else {
                dealt_with(uri);
                return None;
            };
            Some(Waiting {
                link: Some(uri.to_owned()),
                message,
                files: Vec::new(),
                shared: false,
            })
        }),
    )
}

fn queue_messages(
    links: &mut Links,
    messages: impl IntoIterator<Item = Option<Waiting>>,
) -> (usize, usize, usize) {
    let (mut queued, mut unreadable, mut dropped) = (0_usize, 0_usize, 0_usize);
    for message in messages {
        match message {
            Some(message) if links.pending.len() < MAX_PENDING_LINKS => {
                links.pending.push_back(message);
                queued += 1;
            }
            Some(message) => {
                message.dealt_with();
                dropped += 1;
            }
            None => unreadable += 1,
        }
    }
    (queued, unreadable, dropped)
}

/// The message `shared` asks for, or `None` when its link can't be read.
/// Only something shared brings files: a link never attaches any.
fn shared_message(shared: Shared) -> Option<Waiting> {
    let link = shared.link.as_deref();
    let mut message = match link {
        Some(link) => mailto::parse(link)?,
        None => Mailto::default(),
    };
    message.fill_in(&shared.extras);
    Some(Waiting {
        link: None,
        message,
        shared: link.is_none(),
        files: if link.is_none() {
            shared.files
        } else {
            Vec::new()
        },
    })
}

thread_local! {
    static LINKS: RefCell<Links> = RefCell::default();
}

/// Open mailto links that a host receives on another thread, such as from an
/// OpenHarmony Want. They wait for the window, then open as `open` opens
/// them, with its notices for links that are too many or too long.
pub fn open_external_links(uris: impl IntoIterator<Item = String>) {
    crate::notifications::open_mail_links(uris.into_iter().collect());
}

/// Start a message with what another app shared, which a host receives on
/// another thread. It waits and opens as links do.
pub fn open_shared(shared: Shared) {
    crate::notifications::open_shared(shared);
}

/// Connect the composers. Links received before this wait for them.
pub(super) fn install(app: &AppWindow, composers: Rc<composer::Composers>) {
    LINKS.with(|links| links.borrow_mut().composers = Some(composers));
    open_pending_soon(app);
}

/// Open the mail links macOS hands to the application. They arrive as Apple
/// Events rather than on the command line, also for the launch itself, and
/// bring the window back like any other launch.
#[cfg(target_os = "macos")]
pub(super) fn receive_from_macos(app: &AppWindow) {
    let app = app.as_weak();
    macos::on_open_url(move |url| {
        if !is_link(&url) {
            return;
        }
        let Some(app) = app.upgrade() else {
            return;
        };
        window_controller::activate(&app, None);
        open(&app, "apple-event", [url]);
    });
}

/// Open mailto links in the composer as soon as it can take them. `source`
/// says how they arrived ("message", "launch", "forwarded", "apple-event",
/// "host" or "share") for the diagnostic line.
pub(super) fn open<S: AsRef<str>>(
    app: &AppWindow,
    source: &'static str,
    uris: impl IntoIterator<Item = S>,
) {
    let uris = uris.into_iter().collect::<Vec<_>>();
    note(&uris);
    open_noted(app, source, uris);
}

/// `open` for links that were noted as they came in.
pub(super) fn open_noted<S: AsRef<str>>(
    app: &AppWindow,
    source: &'static str,
    uris: impl IntoIterator<Item = S>,
) {
    let (messages, uris) = uris
        .into_iter()
        .partition::<Vec<_>, _>(|uri| mid_url::is_mid(uri.as_ref()));
    let to_messages = crate::message_link::wait(app, &messages);
    let counts = LINKS.with(|links| queue_links(&mut links.borrow_mut(), uris));
    let counts = (
        counts.0 + to_messages.0,
        counts.1 + to_messages.1,
        counts.2 + to_messages.2,
    );
    opened(app, source, counts);
}

/// Open what another app shared, as `open` opens links.
pub(super) fn open_from_share(app: &AppWindow, shared: Shared) {
    let message = shared_message(shared);
    let counts = LINKS.with(|links| queue_messages(&mut links.borrow_mut(), [message]));
    opened(app, "share", counts);
}

/// Report what came of queueing links, and open what waits.
fn opened(
    app: &AppWindow,
    source: &'static str,
    (received, unreadable, dropped): (usize, usize, usize),
) {
    if received + unreadable + dropped > 0 {
        crate::whats_new::give_way(app);
        // Whether a link reached the application, without any of its
        // content, like the FLECTAR_RENDERER lines.
        eprintln!(
            "FLECTAR_MAIL_LINKS {}",
            serde_json::json!({
                "event": "received", "source": source,
                "links": received, "unreadable": unreadable, "dropped": dropped,
            })
        );
    }
    if dropped > 0 {
        crate::undo::warn(
            app,
            UiMessage::plain("Too many email links are waiting to open."),
        );
    } else if unreadable > 0 {
        crate::undo::warn(
            app,
            UiMessage::plain("This email link is too long to open."),
        );
    }
    open_pending_soon(app);
}

/// Try the waiting links again on the next turn of the event loop: after
/// startup, when accounts change and when the composer closes. Deferring keeps
/// this out of whatever borrow of the application state the caller holds.
pub(super) fn open_pending_soon(app: &AppWindow) {
    open_pending_after(app, Duration::ZERO);
}

fn open_pending_after(app: &AppWindow, delay: Duration) {
    let idle = LINKS.with(|links| {
        let mut links = links.borrow_mut();
        let waits = !links.pending.is_empty() || crate::message_link::waits();
        let idle = waits && !links.scheduled;
        links.scheduled |= idle;
        idle
    });
    if !idle {
        return;
    }
    let app = app.as_weak();
    Timer::single_shot(delay, move || {
        LINKS.with(|links| links.borrow_mut().scheduled = false);
        if let Some(app) = app.upgrade() {
            crate::message_link::open_waiting(&app);
            open_pending(&app);
        }
    });
}

fn open_pending(app: &AppWindow) {
    while let Some((waiting, composers)) = LINKS.with(|links| {
        let links = links.borrow();
        Some((links.pending.front()?.clone(), links.composers.clone()?))
    }) {
        if !app.get_startup_ready() {
            return;
        }
        // Nobody sees a message before the window's first frame, and one that
        // just opened isn't kept yet if the graphics driver ends the start.
        // `gpu_start::presented` is followed by another try.
        #[cfg(desktop)]
        if crate::gpu_start::under_way() {
            return;
        }
        if !composers.can_send() {
            // Without an account to send from, a link is dropped, as
            // Thunderbird does, rather than opening much later.
            for waiting in LINKS.with(|links| std::mem::take(&mut links.borrow_mut().pending)) {
                waiting.dealt_with();
            }
            crate::undo::warn(app, UiMessage::plain("Add an account to send mail."));
            return;
        }
        let saved_previous = match make_room(app, &composers, waiting.shared) {
            Room::Free => false,
            Room::Saved => true,
            Room::Busy => return,
            Room::IdentityLoading => {
                LINKS.with(|links| links.borrow_mut().identity_waits += 1);
                open_pending_after(app, IDENTITY_RETRY);
                return;
            }
        };
        LINKS.with(|links| links.borrow_mut().identity_waits = 0);
        if !compose(app, &composers, waiting, saved_previous) {
            return;
        }
        if let Some(opened) = LINKS.with(|links| links.borrow_mut().pending.pop_front()) {
            opened.dealt_with();
        }
    }
}

enum Room {
    /// No message was open, or only a blank one.
    Free,
    /// What the user was writing went to Drafts.
    Saved,
    /// The open message is sending, waits for files that a draft would lose,
    /// or could not be saved, or it is a signature or a template. The link
    /// opens when that is over.
    Busy,
    /// The open message's sender identity is still loading, as right after
    /// another link opened it; saving it now would fail.
    IdentityLoading,
}

/// Close a blank composer, or save what the user is writing to Drafts.
fn make_room(app: &AppWindow, composers: &Rc<composer::Composers>, shared: bool) -> Room {
    let Some(session) = composers.in_app() else {
        return Room::Free;
    };
    let Some(host) = session.host() else {
        return Room::Free;
    };
    let ui = host.ui();
    if ui.get_sending() {
        return Room::Busy;
    }
    // Neither has a draft to go to.
    if session.writes_signature() || session.writes_template() {
        tell_waiting(app, &ui, until_closed(shared));
        return Room::Busy;
    }
    // Saved now, the message would lose these files for good.
    if session.awaits_own_files() {
        tell_waiting(app, &ui, until_files_are_in(shared));
        return Room::Busy;
    }
    crate::input_method::finish_word(host.window());
    if session.is_blank() {
        ui.invoke_close();
        return if ui.get_open() {
            Room::Busy
        } else {
            Room::Free
        };
    }
    let identity_loading = host.preferences().get_composer_sender_email().is_empty();
    if identity_loading && LINKS.with(|links| links.borrow().identity_waits) < IDENTITY_RETRIES {
        return Room::IdentityLoading;
    }
    ui.invoke_save(
        ui.get_account_id(),
        ui.get_to(),
        ui.get_cc(),
        ui.get_bcc(),
        ui.get_subject(),
        ui.get_body(),
        false,
    );
    if ui.get_open() {
        tell_waiting(app, &ui, until_closed(shared));
        return Room::Busy;
    }
    Room::Saved
}

/// Says that something waits. A phone shows no notice of the main window over
/// an open message, so there the message says it.
fn tell_waiting(app: &AppWindow, ui: &ComposerUi<'_>, notice: UiMessage) {
    if app.get_compact_layout() {
        ui.set_notice(notice, false);
    } else {
        crate::undo::warn(app, notice);
    }
}

/// For a message that couldn't be saved, and a signature or a template.
fn until_closed(shared: bool) -> UiMessage {
    if shared {
        UiMessage::plain("What you shared will open when you close this.")
    } else {
        UiMessage::plain("The email link will open when you close this.")
    }
}

fn until_files_are_in(shared: bool) -> UiMessage {
    if shared {
        UiMessage::plain("What you shared will open once this message's files are in.")
    } else {
        UiMessage::plain("The email link will open once this message's files are in.")
    }
}

/// What a message says that opened over another one.
pub(super) fn saved_previous_notice() -> UiMessage {
    UiMessage::plain("The message you were writing was saved to Drafts.")
}

fn compose(
    app: &AppWindow,
    composers: &Rc<composer::Composers>,
    waiting: Waiting,
    saved_previous: bool,
) -> bool {
    let Some(session) = composers.open_new(app, "") else {
        return false;
    };
    if !fill(composers, &session, &waiting.message, saved_previous) {
        return false;
    }
    if waiting.shared
        && waiting.files.is_empty()
        && waiting.message == Mailto::default()
        && let Some(host) = session.host()
    {
        host.ui().set_notice(
            UiMessage::plain("Nothing you shared could be added to this message."),
            true,
        );
    }
    session.attach_shared(waiting.files);
    true
}

/// A link clicked in a conversation's window: its message starts in a
/// composer window of its own, as replies from there do (#254).
#[cfg(desktop)]
pub(super) fn open_from_window(app: &AppWindow, uri: &str) {
    let Some(message) = mailto::parse(uri) else {
        crate::undo::warn(
            app,
            UiMessage::plain("This email link is too long to open."),
        );
        return;
    };
    let Some(composers) = LINKS.with(|links| links.borrow().composers.clone()) else {
        return;
    };
    if let Some(session) = composers.open_new_window(app) {
        fill(&composers, &session, &message, false);
    }
}

/// Write what the link `message` says in the composer of `session`.
fn fill(
    composers: &Rc<composer::Composers>,
    session: &Rc<composer::ComposeSession>,
    message: &Mailto,
    saved_previous: bool,
) -> bool {
    let Some(host) = session.host() else {
        return false;
    };
    let ui = host.ui();
    ui.set_to(recipient_field(&message.to).into());
    ui.set_cc(recipient_field(&message.cc).into());
    ui.set_bcc(recipient_field(&message.bcc).into());
    if let Some(subject) = &message.subject {
        ui.set_subject(subject.into());
    }
    if let Some(body) = &message.body {
        session.load_text(body);
    }
    if let Some(header_id) = &message.in_reply_to {
        // Make the message a reply to the one the link names. When the
        // account it is written from has that message, the reply threads
        // with it like any other; otherwise its Message-ID still goes into
        // In-Reply-To and References, as a mailing list archive's reply link
        // expects. The sending account is never changed for a link.
        let parent = composers.message_by_header_id(i64::from(ui.get_account_id()), header_id);
        let mut intent = session.intent.borrow_mut();
        intent.mode = "reply".to_owned();
        match parent {
            Some(parent) => intent.in_reply_to_message_id = Some(parent),
            None => intent.in_reply_to_header = Some(header_id.clone()),
        }
        ui.set_mode("reply".into());
    }
    if !message.attachment_requests.is_empty() {
        ui.set_notice(
            UiMessage::detail(
                "Files from links are never attached for you. Attach them yourself if you trust them: {}",
                message.attachment_requests.join(", "),
            ),
            false,
        );
    } else if saved_previous {
        ui.set_notice(saved_previous_notice(), false);
    }
    true
}

/// The composer's recipient syntax: entries separated by commas, each
/// `Name <address>` or a bare address. Names lose the characters that syntax
/// gives meaning to.
fn recipient_field(mailboxes: &[Mailbox]) -> String {
    mailboxes
        .iter()
        .map(|mailbox| {
            let name = mailbox.name.as_deref().map(|name| {
                name.chars()
                    .filter(|c| !matches!(c, ',' | ';' | '<' | '>' | '"'))
                    .collect::<String>()
            });
            match name.as_deref().map(str::trim) {
                Some(name) if !name.is_empty() => format!("{name} <{}>", mailbox.email),
                _ => mailbox.email.clone(),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(desktop)]
    #[test]
    fn launch_links_come_only_from_mail_link_command_lines() {
        let links = |arguments: &[&str]| {
            launch_links(
                arguments
                    .iter()
                    .map(|argument| std::ffi::OsString::from(*argument)),
            )
        };
        assert_eq!(links(&[]), None);
        assert_eq!(links(&["--background"]), None);
        assert_eq!(
            links(&["--mailto", "mailto:a@example.com?subject=x"]),
            Some(vec!["mailto:a@example.com?subject=x".into()])
        );
        assert_eq!(
            links(&["MAILTO:a@example.com", "--verbose", "mailto:"]),
            Some(vec!["MAILTO:a@example.com".into(), "mailto:".into()])
        );
        assert_eq!(
            links(&["--mailto", "mid:a@example.com"]),
            Some(vec!["mid:a@example.com".into()])
        );
        assert_eq!(
            links(&["MID:a@example.com", "cid:a@example.com", "mailto:"]),
            Some(vec!["MID:a@example.com".into(), "mailto:".into()])
        );
        // A link that escaped its quotes cannot add options or open anything.
        for arguments in [
            &["--mailto", "mailto:a@example.com", "--background", ""][..],
            &["--mailto", "mailto:a@example.com\\", "--background"],
            &["--background", "--mailto", "mailto:a@example.com"],
            &["--mailto", "https://example.com"],
            &["--mailto", "mid:a@example.com", "--background"],
            &["--mailto"],
        ] {
            assert_eq!(links(arguments), Some(Vec::new()), "{arguments:?}");
        }
        let many = vec!["mailto:a@example.com"; MAX_LAUNCH_LINKS + 1];
        assert_eq!(links(&many).unwrap().len(), MAX_LAUNCH_LINKS);
    }

    #[cfg(desktop)]
    #[test]
    fn only_links_that_are_not_dealt_with_go_to_a_replacing_process() {
        let mut links = Links::default();
        note(["mailto:first@example.com", "mailto:same@example.com"]);
        note(["mailto:same@example.com", "mailto://"]);
        // One that is still on its way to the UI thread counts as well.
        assert_eq!(unopened().len(), 4);

        let long = format!("mailto:?body={}", "x".repeat(mailto::MAX_URI_BYTES));
        note([&long]);
        queue_links(&mut links, [&long]);
        assert_eq!(unopened().len(), 4, "an unreadable link never opens");

        queue_links(
            &mut links,
            ["mailto:first@example.com", "mailto:same@example.com"],
        );
        assert_eq!(unopened().len(), 4, "a waiting link hasn't opened");
        for waiting in links.pending.drain(..) {
            waiting.dealt_with();
        }
        assert_eq!(unopened(), ["mailto:same@example.com", "mailto://"]);

        // Links too many to wait never open either.
        dealt_with("mailto:same@example.com");
        dealt_with("mailto://");
        let uris = (0..MAX_PENDING_LINKS + 1)
            .map(|index| format!("mailto:user{index}@example.com"))
            .collect::<Vec<_>>();
        note(&uris);
        queue_links(&mut links, &uris);
        assert_eq!(unopened(), uris[..MAX_PENDING_LINKS]);
    }

    #[test]
    fn waiting_links_are_capped() {
        let mut links = Links::default();
        let (queued, unreadable, dropped) = queue_links(
            &mut links,
            (0..MAX_PENDING_LINKS + 3).map(|index| format!("mailto:user{index}@example.com")),
        );
        assert_eq!((queued, unreadable, dropped), (MAX_PENDING_LINKS, 0, 3));
        assert_eq!(links.pending.len(), MAX_PENDING_LINKS);

        let (queued, unreadable, dropped) = queue_links(
            &mut links,
            [
                "not a link".to_owned(),
                "mailto:extra@example.com".to_owned(),
            ],
        );
        assert_eq!((queued, unreadable, dropped), (0, 1, 1));
        assert_eq!(links.pending.len(), MAX_PENDING_LINKS);
    }

    #[test]
    fn only_something_shared_brings_files() {
        let files = vec!["content://photos/1".to_owned()];
        let extras = Extras {
            to: vec!["extra@example.com".into()],
            subject: Some("Subject".into()),
            ..Extras::default()
        };
        let shared = shared_message(Shared {
            link: None,
            extras: extras.clone(),
            files: files.clone(),
        })
        .unwrap();
        assert!(shared.shared);
        assert_eq!(shared.files, files);
        assert_eq!(shared.message.subject.as_deref(), Some("Subject"));

        let link = shared_message(Shared {
            link: Some("mailto:".into()),
            extras,
            files: files.clone(),
        })
        .unwrap();
        assert!(!link.shared);
        assert!(link.files.is_empty());
        assert_eq!(link.message.to[0].email, "extra@example.com");

        let unreadable = shared_message(Shared {
            link: Some("https://example.com".into()),
            ..Shared::default()
        });
        assert_eq!(unreadable, None);
    }

    fn mailbox(name: Option<&str>, email: &str) -> Mailbox {
        Mailbox {
            name: name.map(str::to_owned),
            email: email.to_owned(),
        }
    }

    #[test]
    fn recipient_field_round_trips_through_the_composer_syntax() {
        let field = recipient_field(&[
            mailbox(Some("Doe, Jane"), "jane@example.com"),
            mailbox(None, "bob+list@example.com"),
            mailbox(Some(" <\"> "), "x@example.com"),
        ]);
        assert_eq!(
            field,
            "Doe Jane <jane@example.com>, bob+list@example.com, x@example.com"
        );
    }
}
