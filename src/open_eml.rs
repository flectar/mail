//! "Open message file": a message saved in a file, shown in a window of its
//! own and not kept.

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use slint::ComponentHandle;
use tokio::runtime::Handle;

use flectar_mail_core::saved_message::{MAX_BYTES, Refused};

use crate::{
    AppWindow, InboxState, MessageFile, UiMessage,
    documents::{DocumentDialog, DocumentFuture, DocumentProvider, run_request},
    mail::{CoreMailSource, SavedMail},
    reader_window,
    ui_message::translated,
};

/// How long a file may take to read, as from a drive that went away.
const READING_FOR: Duration = Duration::from_secs(30);

pub(crate) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &Handle,
    documents: Arc<dyn DocumentProvider>,
) {
    let opener = Rc::new(Opener {
        app: app.as_weak(),
        state: Rc::clone(state),
        runtime: runtime.clone(),
        asked: Cell::new(0),
    });
    app.global::<MessageFile>().on_choose(move || {
        let Some(app) = opener.app.upgrade() else {
            return;
        };
        let import = documents.import_with(DocumentDialog {
            title: translated(&app, &UiMessage::plain("Open message file")).to_string(),
            filter: Some((
                translated(&app, &UiMessage::plain("Message files")).to_string(),
                &["eml", "msg"],
            )),
            directory: None,
        });
        let opener = Rc::clone(&opener);
        run_request(
            &opener.runtime.clone(),
            import,
            move |chosen| match chosen {
                Ok(Some(file)) => opener.open(file.path().to_owned()),
                Ok(None) => {}
                Err(error) => opener.tell(unreadable(error)),
            },
        );
    });
}

struct Opener {
    app: slint::Weak<AppWindow>,
    state: Rc<RefCell<InboxState>>,
    runtime: Handle,
    /// Counts the files asked for. Only the last one shows, however long an
    /// earlier one still takes.
    asked: Cell<u64>,
}

impl Opener {
    fn open(self: &Rc<Self>, path: PathBuf) {
        let Some(core) = self.state.borrow().core.clone() else {
            return;
        };
        let asked = self.asked.get().wrapping_add(1);
        self.asked.set(asked);
        let from = path.clone();
        let reading: DocumentFuture<_> = Box::pin(async move { Ok(read(&core, from).await) });
        let opener = Rc::clone(self);
        run_request(&self.runtime, reading, move |read| {
            if opener.asked.get() != asked {
                return;
            }
            match read.unwrap_or_else(|error| Err(unreadable(error))) {
                Ok(mail) => {
                    reader_window::open_file(path, mail);
                }
                Err(why) => opener.tell(why),
            }
        });
    }

    fn tell(&self, message: UiMessage) {
        if let Some(app) = self.app.upgrade() {
            crate::undo::tell(&app, message);
        }
    }
}

/// The message in the file at `path`, or a sentence that says why it doesn't
/// show.
async fn read(core: &CoreMailSource, path: PathBuf) -> Result<SavedMail, UiMessage> {
    match tokio::time::timeout(READING_FOR, core.open_saved_message(path)).await {
        Ok(read) => read.map_err(sentence),
        Err(_) => Err(UiMessage::plain("Reading the file took too long.")),
    }
}

fn sentence(refused: Refused) -> UiMessage {
    match refused {
        Refused::Empty => UiMessage::plain("This file is empty."),
        Refused::TooLarge => {
            UiMessage::detail("This file is larger than {} MB.", MAX_BYTES / (1024 * 1024))
        }
        Refused::NotAMessage => UiMessage::plain("This file isn't a message."),
        Refused::Unreadable(error) => unreadable(error),
    }
}

fn unreadable(error: String) -> UiMessage {
    UiMessage::detail("Could not open the message file: {}", error)
}

#[cfg(test)]
mod tests;
