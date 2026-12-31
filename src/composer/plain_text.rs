//! Messages written and sent as plain text only, with no formatting, pictures in the text, or
//! HTML part. Each account chooses how its messages start, and each message can change.

use super::*;
use flectar_mail_core::models::{AccountSettings, MessageFormat};

/// What a message says once making it plain text took something out.
fn formatting_removed() -> UiMessage {
    UiMessage::plain("Formatting and pictures removed. Undo restores them.")
}

/// The edit that made a message plain text, which undo can take back.
pub(super) struct PlainEdit {
    mark: EditMark,
    /// The signature block before the edit and after it, for the next signature swap as the
    /// edit is undone and redone.
    signature: Option<(String, String)>,
}

impl ComposeSession {
    /// Start the message as its sending account's preference says, once, unless a draft or a
    /// message edited as new started it already.
    pub(super) fn choose_starting_format(&self, settings: &AccountSettings) {
        let Some(answers_plain_text) = self.format_pending.take() else {
            return;
        };
        let plain = match settings.message_format {
            // A draft that has formatting had it chosen.
            MessageFormat::PlainText => self
                .host()
                .is_none_or(|host| host.ui().get_mode() != "draft"),
            MessageFormat::Formatted => answers_plain_text && settings.plain_text_replies,
        };
        if plain {
            self.set_plain_text(true);
            self.plain_as_original
                .set(settings.message_format == MessageFormat::Formatted);
        }
    }

    /// Whether a draft of the message is plain text. One whose format still depends on an
    /// original that isn't here isn't, so that this is decided once the draft has it.
    pub(super) fn saved_as_plain_text(&self) -> bool {
        self.plain_text.get() && !(self.plain_as_original.get() && self.lacks_text())
    }

    /// The draft was saved before its original was here, which its format may follow.
    pub(super) fn follow_late_original(&self) {
        if !self.plain_text.get() && !self.document.borrow().has_formatting() {
            self.format_pending.set(Some(true));
        }
    }

    /// The original turned out to be formatted once all of it was here: the reply isn't plain
    /// text for its sake any more, and has its signature formatted.
    pub(super) fn original_is_formatted(&self) {
        if self.format_pending.get().is_some() {
            self.format_pending.set(Some(false));
            return;
        }
        if !self.plain_as_original.take() {
            return;
        }
        self.start_format(false);
        let Some(host) = self.host() else {
            return;
        };
        if host.ui().notice_is(&formatting_removed()) {
            host.ui().set_notice(UiMessage::EMPTY, false);
        }
        let signed = self.signature.borrow().is_some();
        if signed {
            self.choose_signature(host.preferences().get_composer_signature_index());
        }
        self.document.borrow_mut().forget_history();
    }

    /// Start the message as plain text or formatted, as the draft or the message edited as new
    /// it opens from is.
    pub(super) fn start_format(&self, plain: bool) {
        self.format_pending.set(None);
        self.plain_as_original.set(false);
        *self.plain_edit.borrow_mut() = None;
        self.plain_text.set(plain);
        self.show_format();
    }

    /// Have the message go out as plain text only, taking its formatting out in one edit that
    /// undo takes back, or formatted again, from the toolbar.
    pub(super) fn set_plain_text(&self, plain: bool) {
        self.format_pending.set(None);
        self.plain_as_original.set(false);
        if plain == self.plain_text.get() {
            self.show_format();
            return;
        }
        *self.plain_edit.borrow_mut() = None;
        if plain {
            let signature = self.signature.borrow().clone();
            let mut made = None;
            self.edit_outside_field(|document| {
                let plain_signature = signature.as_deref().and_then(|block| {
                    let start =
                        account_mail_preferences::managed_signature(document.text(), block)?;
                    Some(document.plain_text_in(start..start + block.len()))
                });
                let Some(selection) = document.make_plain() else {
                    return document.selection();
                };
                made = document.mark_last_edit().map(|mark| PlainEdit {
                    mark,
                    signature: signature.clone().zip(plain_signature),
                });
                selection
            });
            if let Some(made) = made {
                if let Some((_, plain_signature)) = &made.signature {
                    *self.signature.borrow_mut() = Some(plain_signature.clone());
                }
                *self.plain_edit.borrow_mut() = Some(made);
                if let Some(host) = self.host() {
                    host.ui().set_notice(formatting_removed(), false);
                }
            }
        }
        self.plain_text.set(plain);
        self.show_format();
    }

    /// Undoing the edit that made the message plain text makes it formatted again, and redoing
    /// it plain text again.
    pub(super) fn follow_plain_edit(&self, document: &RichComposeDocument) {
        let state = self
            .plain_edit
            .borrow()
            .as_ref()
            .map(|made| (document.edit_state(made.mark), made.signature.clone()));
        let (plain, signature) = match state {
            Some((EditState::Applied, signature)) => (true, signature),
            Some((EditState::Undone, signature)) => (false, signature),
            Some((EditState::Gone, _)) => {
                *self.plain_edit.borrow_mut() = None;
                return;
            }
            None => return,
        };
        if plain == self.plain_text.get() {
            return;
        }
        if let Some((formatted, plain_signature)) = signature {
            *self.signature.borrow_mut() = Some(if plain { plain_signature } else { formatted });
        }
        self.plain_text.set(plain);
        self.show_format();
    }

    /// Show whether the message is plain text: its toolbar, and the original below the editor
    /// as the text that goes out.
    pub(super) fn show_format(&self) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let plain = self.plain_text.get();
        if ui.get_plain_text() == plain {
            return;
        }
        ui.set_plain_text(plain);
        *self.quote_renderer.borrow_mut() = None;
        self.render_quote(&host);
    }
}

/// An original's plain text, below a message being written, as HTML the quote renderer shows,
/// in the fixed-width font when plain text shows in it (#544).
pub(super) fn plain_quote_html(plain: &str) -> String {
    let font = if crate::plain_text_view::look().fixed_width {
        "font-family:monospace,monospace;"
    } else {
        ""
    };
    let mut html = format!(
        "<body style=\"margin:8px 0;{font}font-size:{}px;white-space:pre-wrap\">",
        crate::compose_editor::FONT_SIZE_LOGICAL * crate::text_size::compose_display_zoom()
    );
    for line in plain.lines() {
        html.push_str("<div dir=\"auto\">");
        if line.is_empty() {
            html.push_str("<br>");
        } else {
            crate::email_document::append_escaped(&mut html, line);
        }
        html.push_str("</div>");
    }
    html.push_str("</body>");
    html
}

#[cfg(all(test, desktop))]
mod tests {
    use super::super::tests::{Setup, setup};
    use super::*;
    use flectar_mail_core::models::{ConnectionSecurity, MailConnectionSettings};

    #[test]
    fn plain_quote_preview_keeps_line_directions_separate_without_consuming_marks() {
        let html = plain_quote_html("Maya wrote:\r\n> שלום\r\n\r\n>> hi & bye");
        assert!(html.ends_with(
            "<div dir=\"auto\">Maya wrote:</div><div dir=\"auto\">&gt; שלום</div>\
             <div dir=\"auto\"><br></div><div dir=\"auto\">&gt;&gt; hi &amp; bye</div></body>"
        ));
    }

    fn unformatted(session: &ComposeSession) -> bool {
        session
            .document
            .borrow()
            .style_runs()
            .iter()
            .all(|run| run.style.marks == 0 && run.style.color.is_none())
    }

    #[test]
    fn messages_switch_to_plain_text_and_back_with_undo() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();
        let text = "Hello world";
        session.edit(|document| {
            document.load(text, 0, 0);
            document.format("bold", text, 0, 5)
        });
        assert!(!unformatted(&session));

        ui.invoke_plain_text_chosen(true);
        assert!(ui.get_plain_text());
        assert!(unformatted(&session));
        // Formatting from the keyboard does nothing in plain text.
        ui.invoke_format("italic".into(), text.into(), 6, 11);
        assert!(unformatted(&session));

        // Undo brings the formatting back, and with it formatted text; redo takes it out again.
        session.history("undo");
        assert!(!ui.get_plain_text());
        assert!(!unformatted(&session));
        session.history("redo");
        assert!(ui.get_plain_text());
        assert!(unformatted(&session));

        // Back to formatted text, the text stays as it is.
        ui.invoke_plain_text_chosen(false);
        assert!(!ui.get_plain_text());
        assert!(unformatted(&session));
        ui.invoke_format("italic".into(), text.into(), 6, 11);
        assert!(!unformatted(&session));
    }

    #[test]
    fn accounts_choose_how_their_messages_start_once() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("".into());
        let session = composers.in_app().unwrap();
        let mut settings = AccountSettings::new(MailConnectionSettings::new(
            ConnectionSecurity::Tls,
            ConnectionSecurity::Tls,
        ));
        // New messages start formatted, and replies to plain-text messages as plain text.
        session.format_pending.set(Some(false));
        session.choose_starting_format(&settings);
        assert!(!session.plain_text.get());
        session.format_pending.set(Some(true));
        session.choose_starting_format(&settings);
        assert!(session.plain_text.get());
        // The choice is made once: another account later doesn't change the message.
        settings.plain_text_replies = false;
        session.choose_starting_format(&settings);
        assert!(session.plain_text.get());

        session.start_format(false);
        settings.message_format = MessageFormat::PlainText;
        session.format_pending.set(Some(false));
        session.choose_starting_format(&settings);
        assert!(session.plain_text.get());
        // A draft or a message edited as new starts as it was saved or sent.
        session.start_format(false);
        session.choose_starting_format(&settings);
        assert!(!session.plain_text.get());

        // A reply whose whole original came before the settings starts as that is.
        settings.message_format = MessageFormat::Formatted;
        settings.plain_text_replies = true;
        session.format_pending.set(Some(true));
        session.original_is_formatted();
        session.choose_starting_format(&settings);
        assert!(!session.plain_text.get());
        // One that came after them takes the choice back, and what was said of it.
        session.format_pending.set(Some(true));
        session.choose_starting_format(&settings);
        assert!(session.plain_text.get());
        let host = session.host().unwrap();
        host.ui().set_notice(formatting_removed(), false);
        session.original_is_formatted();
        assert!(!session.plain_text.get());
        assert!(host.ui().get_message().key.is_empty());
    }
}
