use super::*;
use crate::{
    Notice, ReaderUi, ReaderWindow,
    documents::ImportedDocument,
    mail_window_tests::Event,
    reader_window_tests::{Inbox, MESSAGE_FILE as MESSAGE, inbox_with_events, until, window},
};
use std::{collections::VecDeque, path::Path, sync::Mutex, sync::mpsc};

/// Gives the files a test chose, in turn.
#[derive(Default)]
struct Chosen(Mutex<VecDeque<PathBuf>>);

impl DocumentProvider for Chosen {
    fn import(&self) -> DocumentFuture<Option<ImportedDocument>> {
        let file = self.0.lock().unwrap().pop_front();
        Box::pin(async move { Ok(file.map(ImportedDocument::source)) })
    }
    fn export(&self, _: PathBuf, _: String) -> DocumentFuture<bool> {
        Box::pin(async { Ok(false) })
    }
}

struct Files {
    inbox: Inbox,
    events: mpsc::Receiver<Event>,
    chosen: Arc<Chosen>,
    dir: tempfile::TempDir,
}

impl Files {
    fn new() -> Self {
        let (inbox, events) = inbox_with_events();
        let chosen = Arc::new(Chosen::default());
        crate::undo::install(
            &inbox.app,
            &inbox.state,
            inbox.runtime.handle(),
            crate::ExternalUrlOpener::new(|_| Ok(())),
        );
        install(
            &inbox.app,
            &inbox.state,
            inbox.runtime.handle(),
            chosen.clone(),
        );
        let dir = tempfile::tempdir().unwrap();
        Self {
            inbox,
            events,
            chosen,
            dir,
        }
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn choose(&self, path: &Path) {
        self.chosen.0.lock().unwrap().push_back(path.to_owned());
        self.inbox.app.global::<MessageFile>().invoke_choose();
    }

    /// The window that opens for the file at `path`, the test's `id`th.
    fn open(&self, path: &Path, id: u64) -> ReaderWindow {
        self.choose(path);
        until(&self.inbox, &self.events, || {
            reader_window::host(id).is_some()
        });
        window(id)
    }

    /// What the app says of the file at `path`, which doesn't show.
    fn refusal(&self, path: &Path) -> String {
        let notice = self.inbox.app.global::<Notice>();
        notice.set_shown(false);
        self.choose(path);
        until(&self.inbox, &self.events, || notice.get_shown());
        assert_eq!(reader_window::open_windows(), 0);
        notice.get_message().key.to_string()
    }
}

#[test]
fn each_message_file_has_a_window_and_a_number_of_its_own() {
    let files = Files::new();
    let first = files.write("first.eml", MESSAGE);
    let second = files.write("second.eml", MESSAGE.replace("Offer", "Second"));
    let one = files.open(&first, 1);
    let two = files.open(&second, 2);
    assert_eq!(one.global::<ReaderUi>().get_selected_subject(), "Offer");
    assert_eq!(two.global::<ReaderUi>().get_selected_subject(), "Second");
    let id = |window| reader_window::shown_message(window).unwrap().id;
    let (one_id, two_id) = (id(1), id(2));
    assert_ne!(one_id, two_id);

    // A file that is opened again after its window closed is another message.
    let core = files.inbox.core.file_core().clone();
    assert!(core.saved_message(one_id.into()).is_some());
    one.invoke_request_close();
    drop(one);
    // The window goes once the event that closed it is handled.
    until(&files.inbox, &files.events, || {
        slint::platform::update_timers_and_animations();
        core.saved_message(one_id.into()).is_none()
    });
    files.open(&first, 3);
    assert!(![one_id, two_id].contains(&id(3)));
}

#[test]
fn only_the_last_file_asked_for_shows() {
    let files = Files::new();
    let opener = Rc::new(Opener {
        app: files.inbox.app.as_weak(),
        state: Rc::clone(&files.inbox.state),
        runtime: files.inbox.runtime.handle().clone(),
        asked: Cell::new(0),
    });
    opener.open(files.write("first.eml", MESSAGE));
    opener.open(files.write("second.eml", MESSAGE.replace("Offer", "Second")));
    until(&files.inbox, &files.events, || {
        reader_window::open_windows() > 0
    });
    // The first one's end comes too, and opens nothing.
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(5));
        while let Ok(event) = files.events.try_recv() {
            event();
        }
    }
    assert_eq!(reader_window::open_windows(), 1);
    let ui = window(1);
    assert_eq!(ui.global::<ReaderUi>().get_selected_subject(), "Second");
}

#[test]
fn a_file_that_does_not_show_says_why() {
    let files = Files::new();
    assert_eq!(
        files.refusal(&files.write("empty.eml", "")),
        "This file is empty."
    );
    assert_eq!(
        files.refusal(&files.write("report.eml", "%PDF-1.7\n1 0 obj")),
        "This file isn't a message."
    );
    // A folder, as some systems let one be picked.
    assert_eq!(
        files.refusal(files.dir.path()),
        "This file isn't a message."
    );
    assert_eq!(
        files.refusal(&files.dir.path().join("gone.eml")),
        "Could not open the message file: {}"
    );
    // One that ends early shows what is there.
    let cut = MESSAGE.find("--inner--").unwrap();
    let shown = files.open(&files.write("cut.eml", &MESSAGE[..cut]), 1);
    assert_eq!(shown.global::<ReaderUi>().get_selected_subject(), "Offer");
}
