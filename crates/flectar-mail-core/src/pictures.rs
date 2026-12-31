//! The pictures of an open message that aren't on this device yet. Its page
//! doesn't wait for them: each has its address there from the start, and the
//! reader draws it once its download is over.
use crate::message_page::PictureFile;
use crate::{Core, CoreEvent, MAX_INLINE_CID_BYTES_PER_IMAGE};
use futures::stream::{FuturesUnordered, StreamExt};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

/// How long a picture still downloads after the last page that shows it is
/// gone. A message that loads again lets go of its page before it has the new
/// one.
const LEFT: Duration = Duration::from_millis(300);
/// Of how many pictures it's known where they are, at most, before those that
/// came are forgotten.
const KNOWN: usize = 512;

/// A picture that came, as its file has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrived {
    pub path: PathBuf,
    pub len: usize,
    /// A plain `image/` type.
    pub mime_type: String,
}

/// None until the download is over, and then the picture, if it came.
pub type Outcome = Option<Option<Arrived>>;

/// The download of a picture that a page has an address for. It goes on for as
/// long as something holds this.
#[derive(Debug, Clone)]
pub struct Arrival(watch::Receiver<Outcome>);

impl Arrival {
    /// The download that `outcome` tells of.
    pub fn of(outcome: &watch::Sender<Outcome>) -> Self {
        Self(outcome.subscribe())
    }

    /// The picture, once it's here. None when it can't be had.
    pub async fn wait(mut self) -> Option<Arrived> {
        self.0.wait_for(Option::is_some).await.ok()?.clone()?
    }

    /// The picture, if it's here.
    #[cfg(test)]
    fn now(&self) -> Option<Arrived> {
        self.0.borrow().clone().flatten()
    }
}

impl PartialEq for Arrival {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
}

impl Eq for Arrival {}

#[derive(Debug)]
enum Picture {
    Coming(watch::Sender<Outcome>),
    /// It came to `path`, while pages had it as `address`. They still do, so
    /// that one that loads again is the same.
    Here {
        path: PathBuf,
        address: String,
    },
    /// Pages show it as lost until [`Core::ask_for_pictures_again`]. Those that
    /// load again because it failed would ask for it without end.
    Failed {
        thread_id: Option<i64>,
    },
}

/// What became of the pictures that weren't here when a page was made, by
/// attachment.
#[derive(Debug, Clone, Default)]
pub(crate) struct Pictures {
    known: Arc<Mutex<HashMap<i64, Picture>>>,
    /// How often the network came back.
    returns: Arc<AtomicU64>,
}

/// A picture to download.
pub(crate) struct Wanted {
    attachment_id: i64,
    /// The one that pages have for it.
    address: String,
    /// The type its message gives it.
    mime_type: Option<String>,
    outcome: watch::Sender<Outcome>,
    pictures: Pictures,
    /// [`Pictures::returns`] when it was asked for.
    returns: u64,
}

impl Pictures {
    fn known(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Picture>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The address that pages have for attachment `id`, if they had one before
    /// it came to `path`.
    pub(crate) fn address(&self, id: i64, path: &str) -> Option<String> {
        match self.known().get(&id)? {
            Picture::Here { path: at, address } if at.as_os_str() == path => Some(address.clone()),
            _ => None,
        }
    }

    /// A page's file for attachment `attachment_id` of `len` bytes, by what
    /// its message says, which isn't here. Unless it's on its way already or
    /// its download failed, `wanted` gets it.
    pub(crate) fn coming(
        &self,
        attachment_id: i64,
        content_id: String,
        mime_type: Option<String>,
        len: usize,
        wanted: &mut Vec<Wanted>,
    ) -> PictureFile {
        let mut known = self.known();
        if known.len() >= KNOWN {
            known.retain(|_, picture| matches!(picture, Picture::Coming(_)));
        }
        let (outcome, asked) = match known.get(&attachment_id) {
            Some(Picture::Failed { .. }) => (None, true),
            Some(Picture::Coming(outcome)) => (Some(outcome.clone()), true),
            _ => (Some(watch::Sender::new(None)), false),
        };
        // One without a type of its own is only known by its first bytes.
        let shown = crate::mime::shown_image_type(mime_type.as_deref(), &[]);
        let file = PictureFile {
            attachment_id,
            content_id,
            mime_type: shown.unwrap_or_else(|| "image/x-unknown".into()),
            len,
            path: PathBuf::new(),
            coming: outcome.as_ref().map(Arrival::of),
        };
        if let Some(outcome) = outcome.filter(|_| !asked) {
            known.insert(attachment_id, Picture::Coming(outcome.clone()));
            wanted.push(Wanted {
                attachment_id,
                address: file.short_address(),
                mime_type,
                outcome,
                pictures: self.clone(),
                returns: self.returns.load(Ordering::Relaxed),
            });
        }
        file
    }

    /// Forgets which pictures of `thread_id`, or of any conversation, couldn't
    /// be had. Returns the conversations that had some.
    fn forget_failed(&self, thread_id: Option<i64>) -> Vec<i64> {
        let mut threads = Vec::new();
        self.known().retain(|_, picture| match picture {
            Picture::Failed { thread_id: of } if thread_id.is_none() || *of == thread_id => {
                threads.extend(*of);
                false
            }
            _ => true,
        });
        threads.sort_unstable();
        threads.dedup();
        threads
    }
}

impl Wanted {
    /// Forgets that it's coming, if no page waits for it.
    fn let_go(&self) -> bool {
        let mut known = self.pictures.known();
        let left = self.outcome.receiver_count() == 0;
        if left {
            self.forget(&mut known);
        }
        left
    }

    fn forget(&self, known: &mut HashMap<i64, Picture>) {
        let id = self.attachment_id;
        if let Some(Picture::Coming(outcome)) = known.get(&id)
            && outcome.same_channel(&self.outcome)
        {
            known.remove(&id);
        }
    }

    /// Resolves once no page waits for it any more, and forgets it then.
    async fn left(&self) {
        loop {
            self.outcome.closed().await;
            tokio::time::sleep(LEFT).await;
            if self.let_go() {
                return;
            }
        }
    }

    fn end(&self, picture: Option<Picture>, arrived: Option<Arrived>) {
        let mut known = self.pictures.known();
        match picture {
            Some(picture) => {
                known.insert(self.attachment_id, picture);
            }
            None => self.forget(&mut known),
        }
        self.outcome.send_replace(Some(arrived));
    }
}

/// However its download ended, nothing waits for it any more.
impl Drop for Wanted {
    fn drop(&mut self) {
        self.forget(&mut self.pictures.known());
    }
}

impl Core {
    /// Somebody opened conversation `thread_id`, or asked for its pictures.
    /// Those that couldn't be had are asked for again, and whatever shows the
    /// conversation loads it again.
    pub fn ask_for_pictures_again(&self, thread_id: i64) {
        self.tell_of_pictures(self.pictures.forget_failed(Some(thread_id)));
    }

    /// The network came back, so pictures that couldn't be had may be there.
    pub(crate) fn pictures_after_return(&self) {
        self.pictures.returns.fetch_add(1, Ordering::Relaxed);
        self.tell_of_pictures(self.pictures.forget_failed(None));
    }

    fn tell_of_pictures(&self, thread_ids: Vec<i64>) {
        // An empty list would stand for all mail.
        if !thread_ids.is_empty() {
            self.bus.emit(CoreEvent::MailUpdated { thread_ids });
        }
    }

    /// Downloads the pictures `wanted` of message `message_id` in the
    /// background. Pages that show them wait for each themselves.
    pub(crate) fn download_pictures(&self, message_id: i64, mut wanted: Vec<Wanted>) {
        if wanted.is_empty() {
            return;
        }
        // As the message has them.
        wanted.sort_by_key(|picture| picture.attachment_id);
        let core = self.clone();
        crate::tasks::spawn(async move {
            let row = core
                .db
                .read(move |conn| crate::db::repo::messages::get_row(conn, message_id))
                .await;
            let row = row.ok().flatten();
            let thread_id = row.as_ref().and_then(|row| row.thread_id);
            let at_once = match &row {
                Some(row) => match core.handles.read().await.get(&row.account_id) {
                    Some(handle) => handle.attachments_at_once(),
                    None => 1,
                },
                None => 1,
            };
            let mut wanted = wanted.into_iter();
            let mut asked = FuturesUnordered::new();
            let mut lacks = false;
            loop {
                while asked.len() < at_once
                    && let Some(picture) = wanted.next()
                {
                    asked.push(core.download_picture(picture, thread_id));
                }
                let Some(came) = asked.next().await else {
                    break;
                };
                lacks |= !came;
            }
            // The message loads again, says which can't be shown and lists
            // them as files.
            if lacks {
                core.tell_of_pictures(thread_id.into_iter().collect());
            }
        });
    }

    /// Whether the pages that wait for `picture` have it now, or nothing waits
    /// for it any more.
    async fn download_picture(&self, picture: Wanted, thread_id: Option<i64>) -> bool {
        if picture.let_go() {
            return true;
        }
        let id = picture.attachment_id;
        let path = tokio::select! {
            path = self.get_attachment(id) => path,
            () = picture.left() => return true,
        };
        let look = match &path {
            Ok(path) => crate::message_page::look(path, picture.mime_type.clone()).await,
            Err(_) => Err(std::io::ErrorKind::NotFound.into()),
        };
        let (Ok(path), Ok(look)) = (path, look) else {
            // One asked for before the network came back may be there now.
            let now = self.pictures.returns.load(Ordering::Relaxed);
            let failed = (picture.returns == now).then_some(Picture::Failed { thread_id });
            picture.end(failed, None);
            return false;
        };
        // A message can declare less than its file holds, or another type.
        // The next page finds the file here and says what is to be said of it.
        let (len @ ..=MAX_INLINE_CID_BYTES_PER_IMAGE, Some(mime_type)) = look else {
            picture.end(None, None);
            return false;
        };
        let path = PathBuf::from(path);
        let here = Picture::Here {
            path: path.clone(),
            address: picture.address.clone(),
        };
        let arrived = Arrived {
            path,
            len,
            mime_type,
        };
        picture.end(Some(here), Some(arrived));
        crate::mark(format_args!("telling {id}"));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repo;
    use crate::message_page::{MessagePage, PictureFiles};
    use crate::sync::engine::{AccountHandle, PriorityFetchCmd};
    use tokio::sync::{broadcast, mpsc, oneshot};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\npicture";

    type Asked = (
        i64,
        oneshot::Sender<
            std::result::Result<crate::sync::fetched_attachment::FetchedAttachment, String>,
        >,
    );

    struct Mail {
        _tmp: tempfile::TempDir,
        core: Core,
        thread: i64,
        id: i64,
        asked: mpsc::Receiver<PriorityFetchCmd>,
        events: broadcast::Receiver<CoreEvent>,
    }

    /// A message that shows `count` pictures, and what its account's worker is
    /// asked for.
    async fn mail(count: usize) -> Mail {
        let (tmp, core, thread, id) = crate::replaced_worker_tests::core_with_message().await;
        core.db
            .write(move |conn| {
                let html: String = (0..count)
                    .map(|n| format!("<img src=\"cid:p{n}@test.dev\">"))
                    .collect();
                repo::messages::store_body(conn, id, None, Some(&html), None, true, None)?;
                for n in 0..count {
                    conn.execute(
                        "INSERT INTO attachments
                             (message_id, filename, mime_type, size, imap_section, content_id)
                         VALUES (?1, ?2, ?3, 20, ?4, ?5)",
                        rusqlite::params![
                            id,
                            format!("{n}.png"),
                            // Some mail programs give a picture no type.
                            if n == 1 {
                                "application/octet-stream"
                            } else {
                                "image/png"
                            },
                            (n + 2).to_string(),
                            format!("p{n}@test.dev")
                        ],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let (body_tx, asked) = mpsc::channel(64);
        let handle =
            AccountHandle::for_test_bodies(1, body_tx, tokio::spawn(std::future::pending()));
        core.handles.write().await.insert(1, handle);
        let events = core.bus.subscribe();
        Mail {
            _tmp: tmp,
            core,
            thread,
            id,
            asked,
            events,
        }
    }

    impl Mail {
        async fn open(&self) -> (String, PictureFiles) {
            let read = tokio::time::timeout(Duration::from_secs(5), self.core.get_page(self.id));
            let (detail, files) = read.await.expect("it waits for its pictures").unwrap();
            (detail.html_body.unwrap(), files)
        }

        /// The next picture the worker is asked for.
        async fn next(&mut self) -> Asked {
            let next = tokio::time::timeout(Duration::from_secs(5), self.asked.recv());
            match next.await.expect("it waits for those before it") {
                Some(PriorityFetchCmd::Attachment {
                    attachment_id,
                    complete,
                }) => (attachment_id, complete),
                other => panic!("{other:?}"),
            }
        }

        async fn nothing_more(&mut self) {
            let next = tokio::time::timeout(Duration::from_millis(500), self.asked.recv());
            if let Ok(next) = next.await {
                panic!("{next:?}");
            }
        }

        /// Waits until the reader is told that the message changed.
        async fn told(&mut self) {
            let told = async {
                loop {
                    if let Ok(CoreEvent::MailUpdated { thread_ids }) = self.events.recv().await
                        && thread_ids == [self.thread]
                    {
                        break;
                    }
                }
            };
            let told = tokio::time::timeout(Duration::from_secs(5), told).await;
            told.expect("the reader isn't told");
        }

        /// How often the reader was told that the message changed since then.
        fn told_again(&mut self) -> usize {
            let events = std::iter::from_fn(|| self.events.try_recv().ok());
            let told = events.filter(|event| match event {
                CoreEvent::MailUpdated { thread_ids } => thread_ids.contains(&self.thread),
                _ => false,
            });
            told.count()
        }
    }

    fn coming(files: &PictureFiles, id: i64) -> Arrival {
        let file = files.values().find(|file| file.attachment_id == id);
        file.unwrap().coming.clone().unwrap()
    }

    /// The page is there at once. Its pictures are asked for together, each
    /// comes on its own, and the page stays the same when it loads again.
    #[tokio::test]
    async fn a_page_does_not_wait_for_its_pictures() {
        let mut mail = mail(6).await;
        let (html, files) = mail.open().await;
        assert_eq!(files.len(), 6);
        assert!(!html.contains("cid:"), "{html}");
        let mut underway = Vec::new();
        for _ in 0..4 {
            underway.push(mail.next().await);
        }
        mail.nothing_more().await;

        // Loading it again asks for none twice.
        let (again, same) = mail.open().await;
        assert_eq!((&again, &same), (&html, &files));
        mail.nothing_more().await;

        let (first, complete) = underway.pop().unwrap();
        assert_eq!(coming(&files, first).now(), None);
        complete.send(Ok(PNG.to_vec().into())).unwrap();
        let picture = coming(&files, first).wait().await.unwrap();
        assert_eq!(picture.mime_type, "image/png");
        assert_eq!(std::fs::read(&picture.path).unwrap(), PNG);
        assert_eq!(coming(&files, first).now(), Some(picture));
        let untyped = files.values().find(|file| file.mime_type != "image/png");
        let untyped = untyped.unwrap().attachment_id;
        // One more for each that came.
        underway.push(mail.next().await);
        mail.nothing_more().await;
        for (_, complete) in underway {
            complete.send(Ok(PNG.to_vec().into())).unwrap();
        }
        let (_, complete) = mail.next().await;
        complete.send(Ok(PNG.to_vec().into())).unwrap();
        let untyped = coming(&files, untyped).wait().await.unwrap();
        assert_eq!(untyped.mime_type, "image/png");

        // Whole, it is what everything else gets.
        let page = MessagePage::new(html.as_str().into(), files);
        let whole = mail.core.whole_page(&page).await.unwrap();
        let body = mail.core.get_body(mail.id).await.unwrap();
        assert_eq!(*whole, *body.html_body.unwrap());
        assert_eq!(whole.matches("data:image/png;base64,").count(), 6);

        // Now that they are here it's still the same page.
        let (after, files) = mail.open().await;
        assert_eq!(after, html);
        assert!(files.values().all(|file| file.coming.is_none()));
        let stored = mail.core.get_stored_page(mail.id).await.unwrap().unwrap();
        assert_eq!(stored.0.html_body.unwrap(), html);
    }

    /// The reader is told of one that can't be had, and the message then shows
    /// it as lost and lists it as a file. The message can be open in several
    /// windows, which all load it then, and none of them asks again.
    #[tokio::test]
    async fn a_picture_that_does_not_come_is_shown_as_lost() {
        let mut mail = mail(2).await;
        let (coming_page, files) = mail.open().await;
        let (gone, complete) = mail.next().await;
        let (here, other) = mail.next().await;
        complete.send(Err("gone".into())).unwrap();
        assert_eq!(coming(&files, gone).wait().await, None);
        other.send(Ok(PNG.to_vec().into())).unwrap();
        mail.told().await;
        for _window in 0..3 {
            let (html, files) = mail.open().await;
            // The reader goes by the page's text, and takes it for a new one.
            assert!(!html.contains("cid:") && html != coming_page, "{html}");
            assert_eq!(files.len(), 2);
            for file in files.values() {
                assert!(file.coming.is_none());
                assert_eq!(file.is_lost(), file.attachment_id == gone);
            }
            mail.nothing_more().await;
        }
        let (detail, files) = mail.core.get_page(mail.id).await.unwrap();
        let listed = detail.attachments.iter().filter(|file| !file.in_body);
        assert!(listed.map(|file| file.id).eq([gone]));
        assert_ne!(gone, here);
        // Printed, the message names it as it does itself.
        let page = MessagePage::new(detail.html_body.unwrap().into(), files);
        let whole = mail.core.whole_page(&page).await.unwrap();
        assert_eq!(whole.matches("data:image/png;base64,").count(), 1);
        assert_eq!(whole.matches("cid:").count(), 1, "{whole}");
        assert_eq!(mail.told_again(), 0);

        // Somebody asks for it, which every window follows.
        let lost = |files: &PictureFiles| files.values().any(PictureFile::is_lost);
        mail.core.ask_for_pictures_again(mail.thread + 1);
        assert!(lost(&mail.open().await.1));
        mail.core.ask_for_pictures_again(mail.thread);
        mail.told().await;
        let (html, page) = mail.open().await;
        assert!(!lost(&page), "{html}");
        assert_eq!(html, coming_page);
        let (again, complete) = mail.next().await;
        assert_eq!(again, gone);
        assert_eq!(mail.open().await.0, html);

        // It fails again, and the network comes back.
        complete.send(Err("offline".into())).unwrap();
        mail.told().await;
        assert!(lost(&mail.open().await.1));
        mail.nothing_more().await;
        mail.core.pictures_after_return();
        mail.told().await;
        let _page = mail.open().await;
        let (again, complete) = mail.next().await;
        assert_eq!(again, gone);
        // One that was asked for before that has failed for the old network.
        mail.core.pictures_after_return();
        complete.send(Err("offline".into())).unwrap();
        mail.told().await;
        let _page = mail.open().await;
        assert_eq!(mail.next().await.0, gone);
    }

    /// Nobody waits for the pictures of a message that was left.
    #[tokio::test]
    async fn a_message_that_was_left_asks_for_no_more_pictures() {
        let mut mail = mail(6).await;
        let page = mail.open().await;
        let mut underway = Vec::new();
        for _ in 0..4 {
            underway.push(mail.next().await);
        }
        drop(page);
        for (_, complete) in &mut underway {
            let closed = tokio::time::timeout(Duration::from_secs(5), complete.closed());
            closed.await.expect("it's still waited for");
        }
        mail.nothing_more().await;
        assert!(mail.core.pictures.known().is_empty());
        // They come when it's opened again.
        let _page = mail.open().await;
        mail.next().await;
    }
}
