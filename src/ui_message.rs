//! Structured, reactive UI messages shared by Rust controllers and Slint.
//!
//! Rust supplies only a stable source key and substitution arguments. Slint
//! owns the wording and keeps the rendered text reactive when the bundled
//! language changes. This also prevents background workers from formatting
//! user-facing English before an update reaches the UI thread.

use crate::{
    AccountFormStatus, AppWindow, ComposerUi, I18n, LocalizedMessage, MessageTemplate, Notice,
};
use slint::{ComponentHandle, SharedString};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct UiMessage {
    key: &'static str,
    argument: String,
    second_argument: String,
    third_argument: String,
    app_password: Option<AppPasswordRequest>,
}

/// What Google's server said when it asked for an app password, which the
/// account form shows apart from the text.
#[derive(Clone, Debug, Eq, PartialEq)]
struct AppPasswordRequest {
    answer: String,
    /// In place of the SMTP password, not of the account's own.
    for_smtp: bool,
}

impl UiMessage {
    pub(crate) const EMPTY: Self = Self {
        key: "",
        argument: String::new(),
        second_argument: String::new(),
        third_argument: String::new(),
        app_password: None,
    };

    /// Says nothing: the status line keeps what it shows.
    pub(crate) fn is_empty(&self) -> bool {
        self.key.is_empty()
    }

    pub(crate) fn plain(key: &'static str) -> Self {
        Self { key, ..Self::EMPTY }
    }

    pub(crate) fn detail(key: &'static str, argument: impl ToString) -> Self {
        Self {
            key,
            argument: argument.to_string(),
            ..Self::EMPTY
        }
    }

    /// [`detail`](Self::detail) for a failure, which the log tells as well.
    pub(crate) fn failed(key: &'static str, error: impl ToString) -> Self {
        let message = Self::detail(key, error);
        log_failure(key, &message.argument);
        message
    }

    pub(crate) fn arguments(
        key: &'static str,
        argument: impl ToString,
        second_argument: impl ToString,
    ) -> Self {
        Self {
            key,
            argument: argument.to_string(),
            second_argument: second_argument.to_string(),
            ..Self::EMPTY
        }
    }

    /// The source text, before any arguments go in.
    pub(crate) fn key(&self) -> &'static str {
        self.key
    }

    /// Google's mail server asks for an app password, in the words of
    /// `answer`.
    pub(crate) fn app_password_needed(answer: &str, for_smtp: bool) -> Self {
        Self {
            key: "Use an app password created in your Google Account. Keep your regular Google password private.",
            app_password: Some(AppPasswordRequest {
                answer: answer.to_owned(),
                for_smtp,
            }),
            ..Self::EMPTY
        }
    }

    /// The source text with its arguments, as shown without a translation.
    #[cfg(test)]
    pub(crate) fn english(&self) -> String {
        let mut arguments =
            [&self.argument, &self.second_argument, &self.third_argument].into_iter();
        let mut parts = self.key.split("{}");
        let mut text = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            text.push_str(arguments.next().map_or("", String::as_str));
            text.push_str(part);
        }
        text
    }

    fn as_slint(&self) -> LocalizedMessage {
        LocalizedMessage {
            key: self.key.into(),
            argument: self.argument.as_str().into(),
            second_argument: self.second_argument.as_str().into(),
            third_argument: self.third_argument.as_str().into(),
        }
    }
}

/// Log what the window tells of a failure: `text` as it is in the source, so
/// without what goes into it, and the kind of error. The log writes `text` as
/// it is, so it is never anything but a text of the app's own.
pub(crate) fn log_failure(text: &'static str, error: &str) {
    let text = text.trim_end_matches(": {}").replace("{}", "...");
    tracing::warn!(text = text.as_str(), error, "told in the window");
}

pub(crate) fn translated(app: &AppWindow, message: &UiMessage) -> SharedString {
    let message = message.as_slint();
    app.global::<I18n>().invoke_ui_message(
        message.key,
        message.argument,
        message.second_argument,
        message.third_argument,
    )
}

/// [`translated`] without the marks that keep names and addresses apart on a
/// screen, for mail, names of files and folders, and comparisons.
pub(crate) fn translated_unmarked(app: &AppWindow, message: &UiMessage) -> String {
    flectar_mail_core::mime::without_bidi_controls(&translated(app, message)).into_owned()
}

pub(crate) trait AppWindowMessages {
    fn set_sign_in_failed(&self, account_id: Option<i32>, message: UiMessage);
    fn set_startup_error(&self, message: UiMessage);
    fn set_contact_save_status(&self, message: UiMessage);
    fn set_render_status(&self, message: UiMessage);
    fn set_sync_status(&self, message: UiMessage);
    /// A status that tells of something that worked. The next one is an error
    /// again, or says what goes on.
    fn set_sync_success(&self, message: UiMessage);
    fn set_mail_export_status(&self, message: UiMessage);
}

/// What a composer says of itself.
pub(crate) trait ComposerMessages {
    /// The line under a composer's fields; an error shows as one.
    fn set_notice(&self, message: UiMessage, error: bool);
    /// Whether `message` is what the message's notice says now.
    fn notice_is(&self, message: &UiMessage) -> bool;
}

impl ComposerMessages for ComposerUi<'_> {
    fn set_notice(&self, message: UiMessage, error: bool) {
        self.set_message(message.as_slint());
        self.set_notice_is_error(error);
    }

    fn notice_is(&self, message: &UiMessage) -> bool {
        self.get_message() == message.as_slint()
    }
}

/// The card that makes a template from a message.
pub(crate) trait MessageTemplateMessages {
    /// Why the template made from a message couldn't be saved, or nothing.
    fn set_reason(&self, message: UiMessage);
}

impl MessageTemplateMessages for MessageTemplate<'_> {
    fn set_reason(&self, message: UiMessage) {
        self.set_error(message.as_slint());
    }
}

/// The notice at the foot of the main window.
pub(crate) trait NoticeMessages {
    /// What the notice says.
    fn set_text(&self, message: UiMessage);
    /// What it says under that, or nothing.
    fn set_note(&self, note: UiMessage);
}

impl NoticeMessages for Notice<'_> {
    fn set_text(&self, message: UiMessage) {
        self.set_message(message.as_slint());
    }

    fn set_note(&self, note: UiMessage) {
        self.set_note_message(note.as_slint());
    }
}

impl AppWindowMessages for AppWindow {
    /// What stopped the last browser sign-in, or nothing. It shows in the card
    /// of `account_id`, or beside the buttons that add an account.
    fn set_sign_in_failed(&self, account_id: Option<i32>, message: UiMessage) {
        self.set_sign_in_failure_account(account_id.unwrap_or(-1));
        self.set_sign_in_failure(message.as_slint());
    }

    fn set_startup_error(&self, message: UiMessage) {
        self.set_startup_message(message.as_slint());
    }

    fn set_contact_save_status(&self, message: UiMessage) {
        self.set_contact_save_message(message.as_slint());
    }

    fn set_render_status(&self, message: UiMessage) {
        self.set_render_message(message.as_slint());
    }

    fn set_sync_status(&self, message: UiMessage) {
        self.set_sync_message(message.as_slint());
        let form = self.global::<AccountFormStatus>();
        form.set_good(false);
        let request = message.app_password.as_ref();
        form.set_app_password_for_smtp(request.is_some_and(|request| request.for_smtp));
        form.set_app_password_answer(request.map_or("", |request| &request.answer).into());
    }

    fn set_sync_success(&self, message: UiMessage) {
        self.set_sync_message(message.as_slint());
        let form = self.global::<AccountFormStatus>();
        form.set_good(true);
        form.set_app_password_answer("".into());
    }

    fn set_mail_export_status(&self, message: UiMessage) {
        self.set_mail_export_message(message.as_slint());
    }
}
