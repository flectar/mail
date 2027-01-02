//! Show the quoted message in replies (#2128): the original a new reply quotes
//! starts open. Off at first, it stays out of the way until its row opens it.

use super::*;
use crate::OpenQuote;

/// Connects the switch in Settings.
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let (state, runtime) = (Rc::clone(state), runtime.clone());
    let weak = app.as_weak();
    app.global::<OpenQuote>().on_set_in_replies(move |enabled| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let Some(core) = state.borrow().core.clone() else {
            return;
        };
        match runtime.block_on(core.set_show_quote_in_replies(enabled)) {
            Ok(()) => app.set_sync_status(UiMessage::plain("Reply preference saved.")),
            Err(error) => app.set_sync_status(UiMessage::detail(
                "Could not save the reply preference: {}",
                error,
            )),
        }
    });
}

/// Replies opened from now on show their original, or fold it away. Those that
/// are open already stay as they are.
pub(crate) fn show_in_replies(app: &AppWindow, enabled: bool) {
    app.global::<OpenQuote>().set_in_replies(enabled);
}

impl ComposeSession {
    /// Shows the original of a reply that has just opened, once the composer
    /// itself is on the screen. The account's settings come before it: they may
    /// put the original into the text, or show it as plain text.
    pub(super) fn open_quote_soon(self: &Rc<Self>) {
        self.quote_opens_soon.set(true);
        if !self.preferences_loading.get() {
            self.open_waiting_quote();
        }
    }

    /// The account's settings are here, or can't be read.
    pub(super) fn open_waiting_quote(self: &Rc<Self>) {
        if !self.quote_opens_soon.get() {
            return;
        }
        let session = Rc::downgrade(self);
        crate::next_frame::after_next_frame(move || {
            let Some(session) = session.upgrade() else {
                return;
            };
            if session.disposed.get() || !session.quote_opens_soon.take() {
                return;
            }
            if let Some(host) = session.host() {
                session.open_reply_quote(&host.ui());
                session.render_quote(&host);
            }
        });
    }

    /// Whoever opened the original by hand meanwhile may have folded it again,
    /// and it stays as they leave it.
    pub(super) fn quote_opened(&self) {
        self.quote_opens_soon.set(false);
    }

    /// Shows the original of a reply when Settings say so. One written under
    /// the message it answers draws none, and an account that answers below
    /// the original has it in the text, or gets it there once it is whole.
    pub(super) fn open_reply_quote(&self, ui: &ComposerUi<'_>) {
        let app = self
            .composers()
            .and_then(|composers| composers.app.upgrade());
        if ui.get_quote() == "reply"
            && !self.is_under_message()
            && self.answers_below.get() != Some(true)
            && app.is_some_and(|app| app.global::<OpenQuote>().get_in_replies())
        {
            ui.set_quote_expanded(true);
        }
    }
}
