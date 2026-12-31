//! A draft an AI agent wrote is only its text. It opens with the signature and the original a
//! new message or reply starts with, until someone else saves it (#2131).

use super::*;
use flectar_mail_core::models::MissingFile;
use flectar_mail_core::signatures::insertion_point;

impl ComposeSession {
    /// The draft is an agent's, which starts in the account's format and with its signature.
    pub(super) fn start_agent_draft(&self) {
        self.agent_draft.set(true);
        self.start_format(false);
        self.format_pending.set(Some(false));
    }

    /// Puts the original below an agent's reply, in view as the user hasn't seen it there,
    /// unless the agent quoted it or it is gone.
    pub(super) fn quote_for_agent(self: &Rc<Self>, core: &CoreMailSource) {
        let answered = self.intent.borrow().in_reply_to_message_id;
        let (Some(message), Some(composers), Some(host)) =
            (answered, self.composers(), self.host())
        else {
            return;
        };
        let quoted = {
            let document = self.document.borrow();
            insertion_point(document.text()) < document.text().len()
        };
        let stored = core.stored_compose_source(message);
        if quoted || composers.runtime.block_on(stored).is_err() {
            return;
        }
        self.go_on_without_text(core, MissingFile::text_of(message, Vec::new()));
        host.ui().set_quote_expanded(true);
        self.render_quote(&host);
    }
}
