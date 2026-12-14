//! The question asked before a link of a message opens, when it may not
//! lead where it seems to (#257, ui/link-warning.slint): Thunderbird's when
//! the link's text names another site than the one it opens, and one when
//! the site's name could pass for another's. The core decides which
//! (`flectar_mail_core::link_safety`).

use super::*;
use flectar_mail_core::link_safety;

/// A reader's question about a link: what it asks, and what to open.
#[derive(Clone, Default)]
pub(crate) struct LinkQuestion {
    asked: Rc<RefCell<Option<Asked>>>,
}

/// The link the open question is about, and the address its text shows.
struct Asked {
    link: String,
    text_url: Option<String>,
}

impl LinkQuestion {
    /// The reader's question, answered by opening the address chosen with
    /// `open`.
    pub(crate) fn new(host: &ReaderRef, open: impl Fn(&ReaderRef, &str) + 'static) -> Self {
        let question = Self::default();
        let asked = question.asked.clone();
        let reader = host.host();
        host.global::<LinkWarning>().on_go(move |text| {
            let Some(asked) = asked.borrow_mut().take() else {
                return;
            };
            let Some(host) = reader.upgrade() else {
                return;
            };
            let url = if text {
                asked
                    .text_url
                    .map(|url| crate::link_cleaning::shown(&url).into_owned())
            } else {
                Some(asked.link)
            };
            if let Some(url) = url {
                open(&host, &url);
            }
        });
        question
    }

    /// Ask about `link`, which `warning` is for, over the reader.
    pub(crate) fn ask(&self, host: &ReaderRef, warning: link_safety::LinkWarning, link: String) {
        let (kind, text_site, link_site, text_url) = match warning {
            link_safety::LinkWarning::Mismatch {
                text_site,
                text_url,
                link_site,
                numeric,
            } => (
                if numeric { "numeric" } else { "mismatch" },
                text_site,
                link_site,
                Some(text_url),
            ),
            link_safety::LinkWarning::Lookalike { site } => {
                ("lookalike", String::new(), site, None)
            }
        };
        *self.asked.borrow_mut() = Some(Asked { link, text_url });
        let ui = host.global::<LinkWarning>();
        ui.set_kind(kind.into());
        ui.set_text_site(text_site.into());
        ui.set_link_site(link_site.into());
        ui.set_open(true);
    }
}
