//! A draft an AI agent wrote is only its text. It opens with the signature and the original a
//! new message or reply starts with, until someone else saves it (#2131).

use super::*;
use flectar_mail_core::models::MissingFile;
use flectar_mail_core::signatures::insertion_point;

impl ComposeSession {
    /// The draft is an agent's, which starts in the account's format and with its signature.
    pub(super) fn start_agent_draft(&self) {
        self.by_agent.set(true);
        self.agent_draft.set(true);
        self.start_format(false);
        self.format_pending.set(Some(false));
    }

    /// The draft is an agent's, as it opened here.
    pub(super) fn is_agents_as_opened(&self, host: &HostRef) -> bool {
        self.by_agent.get() && self.is_as_opened(host) == Some(true)
    }

    /// Puts the original below an agent's reply, in view so the user sees everything that would
    /// go out. It is only offered where the agent quoted something itself, and where not all
    /// whom the address fields name took part in the original.
    pub(super) fn quote_for_agent(self: &Rc<Self>, core: &CoreMailSource) {
        let answered = self.intent.borrow().in_reply_to_message_id;
        let (Some(message), Some(composers), Some(host)) =
            (answered, self.composers(), self.host())
        else {
            return;
        };
        let stored = core.stored_compose_source(message);
        let Ok(stored) = composers.runtime.block_on(stored) else {
            return;
        };
        let quoted = {
            let document = self.document.borrow();
            let text = document.text();
            insertion_point(text) < text.len() || text.lines().any(draft_text::is_quoted)
        };
        // Each field as sending reads it.
        let ui = host.ui();
        let goes_in = !quoted
            && [ui.get_to(), ui.get_cc(), ui.get_bcc()]
                .iter()
                .all(|field| {
                    let (recipients, unfinished) = crate::mail::split_recipients(field);
                    unfinished.is_empty() && all_took_part(&stored.source, &recipients)
                });
        if !stored.read || stored.lacks_images {
            core.file_core().ask_for_credentials_again();
        }
        self.go_on_without_text(core, MissingFile::text_of(message, Vec::new()));
        if goes_in {
            host.ui().set_quote_expanded(true);
            self.render_quote(&host);
        } else {
            self.remove_quote();
        }
    }
}
