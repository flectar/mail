//! System clipboard access through the OHOS pasteboard NDK.
//!
//! Writing needs no permission. Reading needs `ohos.permission.READ_PASTEBOARD`
//! or a physical Ctrl+V within the last two seconds, and the app reads only
//! when the user pastes, never when the clipboard changes, at launch or when
//! the app comes back. A paste reuses what the app last wrote or read for as
//! long as the pasteboard has not changed since, so pasting an in-app copy
//! needs neither a read nor the permission.
//!
//! Anything else is read by the host's page on the UI thread, since a clipboard
//! from another device can take a while to arrive. The Slint thread asks for
//! that read and waits for the answer, at most as long as the pasteboard's own
//! synchronous reads wait.
//!
//! Whether the pasteboard still holds what the app wrote or read is told by
//! its change count, which writes on this device move, and by the service's
//! notices of copies on other devices. Neither covers everything. Another
//! device's copy can become what a paste gets without a notice, when Wi-Fi
//! comes back or that device comes online again, and `OH_Pasteboard_Subscribe`
//! reports success even when the service turned the subscription down. In
//! those rare cases a paste gets the app's own copy instead of the other
//! device's.
//!
//! Neither the clipboard's contents nor their size are logged.

use core::ffi::{c_int, c_void};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::ffi;

/// The pasteboard's synchronous reads (`getDataSync`) give up after 3.5 s.
const READ_TIMEOUT: Duration = Duration::from_millis(3500);

/// A formatted paste asks for the HTML and then for the text, and the first
/// ask's read answers the second one too. Reading another device's copy moves
/// the change count, and a Ctrl+V allows a single read, so a second read
/// would find nothing.
const PASTE_MEMORY: Duration = Duration::from_millis(500);

/// What the clipboard holds, as far as a paste can use it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    pub text: Option<String>,
    pub html: Option<String>,
    /// A picture on the clipboard as PNG, for the composer's image paste.
    /// Shared so a cache lookup does not copy the picture; [`image_png`]
    /// hands it out at most once.
    pub image_png: Option<Arc<Vec<u8>>>,
}

/// The host's answer to a read.
#[derive(Debug)]
pub enum ReadOutcome {
    /// What the page read. Empty contents mean the clipboard holds neither
    /// text, HTML nor a picture.
    Read(Contents),
    /// The system gave the page nothing although the clipboard holds data, so
    /// the app has no permission and there was no Ctrl+V.
    Refused,
    /// The read failed.
    Failed,
}

/// Asks the host to read the clipboard; the host answers with
/// [`complete_read`]. Returns `false` when the host cannot read.
static READ_HOOK: OnceLock<fn(u64) -> bool> = OnceLock::new();
static NEXT_READ: AtomicU64 = AtomicU64::new(1);
static CACHE: Mutex<Cache> = Mutex::new(Cache::new());
static ANSWERED: Condvar = Condvar::new();

/// Another device's copy reaches the pasteboard's change count only once
/// something pastes it, so the service's notices of such copies are counted
/// here. When the observer can't be set up, what the app wrote or read is
/// never reused. A subscription the service turned down goes unnoticed, though
/// (see the module docs).
static REMOTE_COPIES: AtomicU64 = AtomicU64::new(0);
static WATCHING_REMOTE: AtomicBool = AtomicBool::new(false);

/// Install the host's read hook. First registration wins.
pub fn set_read_hook(hook: fn(u64) -> bool) {
    let _ = READ_HOOK.set(hook);
}

/// The clipboard's text, for Slint's paste.
pub(crate) fn text() -> Option<String> {
    contents()?.text
}

/// The clipboard's HTML, for a formatted paste.
pub fn html() -> Option<String> {
    contents()?.html
}

/// A picture on the clipboard, as PNG, for the composer's image paste.
///
/// The picture is handed out once: as soon as it belongs to the paste, the
/// cache forgets it, so a large screenshot is not kept for the rest of the
/// session. The next paste reads the clipboard again.
pub fn image_png() -> Option<Vec<u8>> {
    let mut contents = contents()?;
    let image = contents.image_png.take()?;
    // Drop the cache's reference when it still holds this picture. A newer
    // read may have replaced it meanwhile; that one is left alone.
    let mut cache = lock();
    if cache
        .contents
        .image_png
        .as_ref()
        .is_some_and(|cached| Arc::ptr_eq(cached, &image))
    {
        cache.forget();
    }
    drop(cache);
    Some(Arc::try_unwrap(image).unwrap_or_else(|image| (*image).clone()))
}

/// The host's answer to the read with this id. A late answer still updates
/// what the next paste uses.
pub fn complete_read(id: u64, outcome: ReadOutcome) {
    if matches!(outcome, ReadOutcome::Refused) {
        crate::log::info("clipboard: the system refused the read");
    }
    if lock().finish(id, outcome, Instant::now()) {
        ANSWERED.notify_all();
    }
}

/// Replace the clipboard with `text`.
pub fn write_text(text: &str) {
    let Ok(content) = CString::new(text) else {
        crate::log::error("clipboard: text contains an interior NUL");
        return;
    };
    let Some(board) = Board::open() else {
        return;
    };
    let before = board.raw_change_count();
    let remote = remote_copies();
    // SAFETY: every object is created and destroyed within this call; the
    // record copies the plain-text structure when it is added.
    let rc = unsafe {
        let data = ffi::OH_UdmfData_Create();
        let record = ffi::OH_UdmfRecord_Create();
        let plain = ffi::OH_UdsPlainText_Create();
        let mut rc = None;
        if !data.is_null() && !record.is_null() && !plain.is_null() {
            let staged = ffi::OH_UdsPlainText_SetContent(plain, content.as_ptr()) == 0
                && ffi::OH_UdmfRecord_AddPlainText(record, plain) == 0
                && ffi::OH_UdmfData_AddRecord(data, record) == 0;
            if staged {
                rc = Some(ffi::OH_Pasteboard_SetData(board.0, data));
            }
        }
        if !plain.is_null() {
            ffi::OH_UdsPlainText_Destroy(plain);
        }
        if !record.is_null() {
            ffi::OH_UdmfRecord_Destroy(record);
        }
        if !data.is_null() {
            ffi::OH_UdmfData_Destroy(data);
        }
        rc
    };
    match rc {
        Some(0) => {
            let mark = Mark::after_write(before, board.raw_change_count(), remote);
            lock().wrote(text, mark);
        }
        Some(rc) => crate::log::error(&format!("clipboard: write failed (status {rc})")),
        None => crate::log::error("clipboard: could not stage the plain-text record"),
    }
}

/// What the clipboard holds now: what the app last wrote or read while the
/// pasteboard has not changed since, or else what the host reads.
fn contents() -> Option<Contents> {
    let (count, remote) = {
        let board = Board::open()?;
        // Asking about types, counts and changes needs no permission and
        // reads nothing. A picture-only clipboard is read too, for the
        // composer's image paste.
        if !board.has_text() && !board.has_image() {
            // Cleared, expired, or the pasteboard service restarted, which
            // also starts its count again.
            lock().forget();
            return None;
        }
        (board.raw_change_count(), remote_copies())
    };
    let mark = Mark::at(count, remote);
    let mut cache = lock();
    cache.count_seen(count);
    match cache.lookup(mark, remote, Instant::now()) {
        Lookup::Current(contents) => return Some(contents),
        Lookup::Nothing => return None,
        Lookup::Changed => {}
    }
    let hook = *READ_HOOK.get()?;
    let (id, started) = match cache.in_flight(mark, Instant::now()) {
        Some(reading) => reading,
        None => {
            let id = NEXT_READ.fetch_add(1, Ordering::Relaxed);
            let started = Instant::now();
            cache.begin(id, mark, remote, started);
            drop(cache);
            if !hook(id) {
                lock().abandon(id);
                return None;
            }
            cache = lock();
            (id, started)
        }
    };
    let deadline = started + READ_TIMEOUT;
    loop {
        if let Some(answer) = cache.answer_for(id) {
            return answer;
        }
        let now = Instant::now();
        if now >= deadline {
            crate::log::error("clipboard: the read did not finish in time");
            cache.gave_up(id, now);
            return None;
        }
        cache = ANSWERED
            .wait_timeout(cache, deadline - now)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn lock() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many copies other devices announced, when the notices arrive.
fn remote_copies() -> Option<u64> {
    WATCHING_REMOTE
        .load(Ordering::Acquire)
        .then(|| REMOTE_COPIES.load(Ordering::Acquire))
}

/// Count the service's notices of copies on other devices. Subscribing reads
/// nothing and needs no permission; the pasteboard and the observer live as
/// long as the process.
fn watch_remote_copies() {
    static WATCH: Once = Once::new();
    WATCH.call_once(|| {
        unsafe extern "C" fn copied(_context: *mut c_void, _kind: c_int) {
            REMOTE_COPIES.fetch_add(1, Ordering::AcqRel);
        }
        // SAFETY: the pasteboard and the observer are never destroyed, so the
        // subscription stays valid; the callback only touches an atomic.
        let watching = unsafe {
            let board = ffi::OH_Pasteboard_Create();
            let observer = ffi::OH_PasteboardObserver_Create();
            !board.is_null()
                && !observer.is_null()
                && ffi::OH_PasteboardObserver_SetData(
                    observer,
                    core::ptr::null_mut(),
                    Some(copied),
                    None,
                ) == 0
                && ffi::OH_Pasteboard_Subscribe(board, ffi::NOTIFY_REMOTE_DATA_CHANGE, observer)
                    == 0
        };
        if watching {
            WATCHING_REMOTE.store(true, Ordering::Release);
        } else {
            crate::log::error("clipboard: cannot follow copies on other devices");
        }
    });
}

/// A pasteboard handle for one call.
struct Board(*mut ffi::OH_Pasteboard);

impl Board {
    fn open() -> Option<Self> {
        watch_remote_copies();
        // SAFETY: plain constructor; `Drop` destroys the handle.
        let board = unsafe { ffi::OH_Pasteboard_Create() };
        if board.is_null() {
            crate::log::error("clipboard: OH_Pasteboard_Create failed");
            return None;
        }
        Some(Self(board))
    }

    /// The pasteboard's change count, which is 0 before the first write and
    /// whenever it cannot be read.
    fn raw_change_count(&self) -> u32 {
        // SAFETY: `self.0` is a live handle.
        unsafe { ffi::OH_Pasteboard_GetChangeCount(self.0) }
    }

    /// Whether the pasteboard holds text or HTML, which a text paste uses.
    fn has_text(&self) -> bool {
        // SAFETY: `self.0` is a live handle and the types are NUL-terminated
        // literals.
        unsafe {
            ffi::OH_Pasteboard_HasType(self.0, c"text/plain".as_ptr())
                || ffi::OH_Pasteboard_HasType(self.0, c"text/html".as_ptr())
        }
    }

    /// Whether the pasteboard holds a picture, which an image paste uses.
    fn has_image(&self) -> bool {
        // SAFETY: `self.0` is a live handle and the type is a NUL-terminated
        // literal; `pixelMap` is the pasteboard's own MIME name.
        unsafe { ffi::OH_Pasteboard_HasType(self.0, c"pixelMap".as_ptr()) }
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        // SAFETY: the handle came from `OH_Pasteboard_Create` and is destroyed
        // once.
        unsafe { ffi::OH_Pasteboard_Destroy(self.0) };
    }
}

/// Where the pasteboard stands: its change count, which every write on this
/// device moves, and the number of copies announced from other devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    count: u32,
    remote: u64,
}

impl Mark {
    /// Where the pasteboard stands at this change count, when that can be
    /// told.
    fn at(count: u32, remote: Option<u64>) -> Option<Mark> {
        Some(Mark {
            count: (count != 0).then_some(count)?,
            remote: remote?,
        })
    }

    /// Where the app's own write left the pasteboard, from the change counts
    /// before and after it and the remote copies announced before it. The
    /// write is the one change unless another app wrote meanwhile, and then
    /// what the pasteboard holds is not known.
    fn after_write(before: u32, after: u32, remote: Option<u64>) -> Option<Mark> {
        let remote = remote?;
        (after != 0 && after == before.wrapping_add(1)).then_some(Mark {
            count: after,
            remote,
        })
    }
}

/// What the app knows about the clipboard.
struct Cache {
    /// What the app last wrote or read.
    contents: Contents,
    /// Where the pasteboard stood when `contents` were current.
    mark: Option<Mark>,
    /// The read the host is doing.
    reading: Option<Reading>,
    /// The last finished read: its id, and whether it brought the contents
    /// above.
    answered: Option<(u64, bool)>,
    /// How the last read ended, for the rest of the paste that asked for it.
    last: Option<Last>,
}

/// A read the host is doing.
#[derive(Clone, Copy, Debug)]
struct Reading {
    id: u64,
    /// Where the pasteboard stood when the read started.
    mark: Option<Mark>,
    /// The copies other devices had announced when the read started.
    remote: Option<u64>,
    started: Instant,
}

/// How a read ended.
struct Last {
    /// Whether it brought the contents the cache holds. It brought nothing
    /// when the system refused it, it failed or it took too long.
    brought: bool,
    at: Instant,
    remote: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
enum Lookup {
    /// What the app wrote or read is still what the pasteboard holds, or
    /// what a read brought moments ago for the same paste.
    Current(Contents),
    /// A read moments ago, for the same paste, brought nothing.
    Nothing,
    /// The pasteboard changed since, or where it stands is unknown.
    Changed,
}

impl Cache {
    const fn new() -> Self {
        Self {
            contents: Contents {
                text: None,
                html: None,
                image_png: None,
            },
            mark: None,
            reading: None,
            answered: None,
            last: None,
        }
    }

    fn lookup(&self, mark: Option<Mark>, remote: Option<u64>, now: Instant) -> Lookup {
        if mark.is_some() && self.mark == mark {
            return Lookup::Current(self.contents.clone());
        }
        match &self.last {
            Some(last) if last.remote == remote && now.duration_since(last.at) < PASTE_MEMORY => {
                if last.brought {
                    Lookup::Current(self.contents.clone())
                } else {
                    Lookup::Nothing
                }
            }
            _ => Lookup::Changed,
        }
    }

    /// Forget what the app wrote or read: the clipboard no longer holds it.
    fn forget(&mut self) {
        self.contents = Contents::default();
        self.mark = None;
        self.last = None;
    }

    /// The pasteboard service counts from 0 again after a restart, so a count
    /// below the stored one means the stored contents are gone, and a later
    /// count could match their mark by chance.
    fn count_seen(&mut self, count: u32) {
        if self.mark.is_some_and(|mark| count < mark.count) {
            self.forget();
        }
    }

    /// The app wrote `text`. HTML from an earlier copy must not come along
    /// with it, and a read still in flight is older than this write.
    fn wrote(&mut self, text: &str, mark: Option<Mark>) {
        self.contents = Contents {
            text: Some(text.to_owned()),
            html: None,
            image_png: None,
        };
        self.mark = mark;
        self.reading = None;
        self.last = None;
    }

    /// A read started where the pasteboard still stands, which a new paste
    /// can wait for.
    /// A read that started where the pasteboard still stands and has time
    /// left, which a new paste can wait for: its id and when it started. A
    /// read of another device's copy can take the service 30 s, so an older
    /// one is not waited for again.
    fn in_flight(&self, mark: Option<Mark>, now: Instant) -> Option<(u64, Instant)> {
        match self.reading {
            Some(reading)
                if mark.is_some()
                    && reading.mark == mark
                    && now.duration_since(reading.started) < READ_TIMEOUT =>
            {
                Some((reading.id, reading.started))
            }
            _ => None,
        }
    }

    fn begin(&mut self, id: u64, mark: Option<Mark>, remote: Option<u64>, started: Instant) {
        self.reading = Some(Reading {
            id,
            mark,
            remote,
            started,
        });
    }

    /// The read with this id took too long for its paste. The rest of the
    /// paste gets nothing at once, while a late answer still counts.
    fn gave_up(&mut self, id: u64, now: Instant) {
        if let Some(reading) = self.reading
            && reading.id == id
        {
            self.last = Some(Last {
                brought: false,
                at: now,
                remote: reading.remote,
            });
        }
    }

    /// The host could not be asked to read.
    fn abandon(&mut self, id: u64) {
        if self.reading.is_some_and(|reading| reading.id == id) {
            self.reading = None;
        }
    }

    /// Store the answer to the read in flight. Answers to older reads are
    /// dropped.
    fn finish(&mut self, id: u64, outcome: ReadOutcome, now: Instant) -> bool {
        let Some(reading) = self.reading else {
            return false;
        };
        if reading.id != id {
            return false;
        }
        self.reading = None;
        let brought = match outcome {
            ReadOutcome::Read(contents) => {
                self.contents = contents;
                self.mark = reading.mark;
                true
            }
            // A second read for the same paste would find no more: after a
            // Ctrl+V, the system allows one read only.
            ReadOutcome::Refused | ReadOutcome::Failed => false,
        };
        self.last = Some(Last {
            brought,
            at: now,
            remote: reading.remote,
        });
        self.answered = Some((id, brought));
        true
    }

    /// What the read with this id brought, once it finished. Only the
    /// waiting paste reads it, and nothing else changes the cache meanwhile.
    fn answer_for(&self, id: u64) -> Option<Option<Contents>> {
        match self.answered {
            Some((answered, brought)) if answered == id => {
                Some(brought.then(|| self.contents.clone()))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No copies announced from other devices.
    const LOCAL: Option<u64> = Some(0);

    fn at(count: u32) -> Option<Mark> {
        Some(Mark { count, remote: 0 })
    }

    fn text(value: &str) -> Contents {
        Contents {
            text: Some(value.to_owned()),
            html: None,
            image_png: None,
        }
    }

    fn formatted(value: &str, html: &str) -> Contents {
        Contents {
            text: Some(value.to_owned()),
            html: Some(html.to_owned()),
            image_png: None,
        }
    }

    #[test]
    fn an_image_only_read_is_kept_for_the_next_paste() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(3), LOCAL, now);
        let image = Contents {
            text: None,
            html: None,
            image_png: Some(Arc::new(vec![0x89, b'P', b'N', b'G'])),
        };
        assert!(cache.finish(1, ReadOutcome::Read(image.clone()), now));
        assert_eq!(cache.lookup(at(3), LOCAL, now), Lookup::Current(image));
        cache.wrote("text", at(4));
        assert_eq!(
            cache.lookup(at(4), LOCAL, now),
            Lookup::Current(text("text"))
        );
    }

    #[test]
    fn an_in_app_copy_pastes_without_a_read() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.wrote("copied here", at(7));
        assert_eq!(
            cache.lookup(at(7), LOCAL, now),
            Lookup::Current(text("copied here"))
        );
        // Another app copied something since.
        assert_eq!(cache.lookup(at(8), LOCAL, now), Lookup::Changed);
        assert_eq!(cache.lookup(None, LOCAL, now), Lookup::Changed);
    }

    #[test]
    fn a_restarted_pasteboard_service_forgets_the_contents() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.wrote("copied here", at(7));
        cache.count_seen(8);
        assert_eq!(
            cache.lookup(at(7), LOCAL, now),
            Lookup::Current(text("copied here"))
        );
        // The service restarted and counted up from 0.
        cache.count_seen(2);
        assert_eq!(cache.lookup(at(7), LOCAL, now), Lookup::Changed);

        cache.wrote("again", at(3));
        cache.forget();
        assert_eq!(cache.lookup(at(3), LOCAL, now), Lookup::Changed);
    }

    #[test]
    fn a_copy_on_another_device_outdates_the_in_app_copy() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.wrote("copied here", at(7));
        let after = Some(Mark {
            count: 7,
            remote: 1,
        });
        assert_eq!(cache.lookup(after, Some(1), now), Lookup::Changed);
    }

    #[test]
    fn a_write_is_known_only_when_it_was_the_one_change() {
        assert_eq!(
            Mark::after_write(4, 5, Some(2)),
            Some(Mark {
                count: 5,
                remote: 2
            })
        );
        // The first write since the pasteboard service started.
        assert_eq!(Mark::after_write(0, 1, Some(0)), at(1));
        // Another app wrote too, or the count could not be read.
        assert_eq!(Mark::after_write(4, 6, Some(2)), None);
        assert_eq!(Mark::after_write(4, 0, Some(2)), None);
        assert_eq!(Mark::after_write(u32::MAX, 0, Some(2)), None);
        // Copies on other devices cannot be followed.
        assert_eq!(Mark::after_write(4, 5, None), None);
    }

    #[test]
    fn a_copy_drops_the_html_of_the_last_read() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(3), LOCAL, now);
        assert!(cache.finish(1, ReadOutcome::Read(formatted("old", "<b>old</b>")), now));
        assert_eq!(
            cache.lookup(at(3), LOCAL, now),
            Lookup::Current(formatted("old", "<b>old</b>"))
        );

        cache.wrote("new", at(4));
        assert_eq!(
            cache.lookup(at(4), LOCAL, now),
            Lookup::Current(text("new"))
        );
    }

    #[test]
    fn a_read_is_reused_until_the_pasteboard_changes() {
        let mut cache = Cache::new();
        let now = Instant::now();
        assert_eq!(cache.lookup(at(5), LOCAL, now), Lookup::Changed);
        assert_eq!(cache.in_flight(at(5), now), None);
        cache.begin(1, at(5), LOCAL, now);
        // A second ask for the same contents waits for the same read.
        assert_eq!(cache.in_flight(at(5), now), Some((1, now)));
        assert_eq!(cache.in_flight(at(6), now), None);
        assert_eq!(cache.answer_for(1), None);

        assert!(cache.finish(1, ReadOutcome::Read(formatted("a", "<i>a</i>")), now));
        assert_eq!(cache.answer_for(1), Some(Some(formatted("a", "<i>a</i>"))));
        let later = now + PASTE_MEMORY;
        assert_eq!(
            cache.lookup(at(5), LOCAL, later),
            Lookup::Current(formatted("a", "<i>a</i>"))
        );
        assert_eq!(cache.lookup(at(6), LOCAL, later), Lookup::Changed);
    }

    #[test]
    fn the_rest_of_the_paste_uses_the_same_read() {
        let mut cache = Cache::new();
        let now = Instant::now();
        // Reading another device's copy moves the count from 5 to 6, and the
        // Ctrl+V that allowed the read allows no second one.
        cache.begin(1, at(5), LOCAL, now);
        assert!(cache.finish(1, ReadOutcome::Read(text("from the phone")), now));
        let soon = now + Duration::from_millis(5);
        assert_eq!(
            cache.lookup(at(6), LOCAL, soon),
            Lookup::Current(text("from the phone"))
        );
        // The same when the count can't be read.
        assert_eq!(
            cache.lookup(None, LOCAL, soon),
            Lookup::Current(text("from the phone"))
        );
        // Another device announced a copy, or the paste is long over.
        assert_eq!(cache.lookup(at(6), Some(1), soon), Lookup::Changed);
        assert_eq!(
            cache.lookup(at(6), LOCAL, now + PASTE_MEMORY),
            Lookup::Changed
        );
        // A copy in the app replaces it.
        cache.wrote("mine", at(7));
        assert_eq!(cache.lookup(at(6), LOCAL, soon), Lookup::Changed);
    }

    #[test]
    fn a_read_where_the_pasteboard_stood_unknown_is_used_for_its_paste() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, None, LOCAL, now);
        assert_eq!(cache.in_flight(None, now), None);
        assert!(cache.finish(1, ReadOutcome::Read(text("a")), now));
        assert_eq!(cache.answer_for(1), Some(Some(text("a"))));
        assert_eq!(cache.lookup(None, LOCAL, now), Lookup::Current(text("a")));
        assert_eq!(
            cache.lookup(None, LOCAL, now + PASTE_MEMORY),
            Lookup::Changed
        );
    }

    #[test]
    fn a_read_is_kept_once_and_outlives_a_later_refusal() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5), LOCAL, now);
        assert!(cache.finish(1, ReadOutcome::Read(text("a")), now));
        assert_eq!(cache.answer_for(1), Some(Some(text("a"))));
        // A later read that brings nothing keeps the first one's contents for
        // when they are current again.
        cache.begin(2, at(6), LOCAL, now);
        assert!(cache.finish(2, ReadOutcome::Refused, now));
        assert_eq!(cache.answer_for(2), Some(None));
        assert_eq!(cache.answer_for(1), None);
        assert_eq!(
            cache.lookup(at(5), LOCAL, now + PASTE_MEMORY),
            Lookup::Current(text("a"))
        );
    }

    #[test]
    fn answers_to_older_reads_are_dropped() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5), LOCAL, now);
        // The first read timed out and the clipboard changed; a new one started.
        cache.begin(2, at(6), LOCAL, now);
        assert!(!cache.finish(1, ReadOutcome::Read(text("old")), now));
        assert_eq!(cache.lookup(at(6), LOCAL, now), Lookup::Changed);
        assert!(cache.finish(2, ReadOutcome::Read(text("new")), now));
        assert_eq!(
            cache.lookup(at(6), LOCAL, now),
            Lookup::Current(text("new"))
        );
        assert!(!cache.finish(2, ReadOutcome::Read(text("again")), now));
    }

    #[test]
    fn a_write_outdates_the_read_in_flight() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5), LOCAL, now);
        cache.wrote("mine", at(6));
        assert!(!cache.finish(1, ReadOutcome::Read(text("theirs")), now));
        assert_eq!(
            cache.lookup(at(6), LOCAL, now),
            Lookup::Current(text("mine"))
        );
    }

    #[test]
    fn a_refusal_holds_for_the_rest_of_the_paste_only() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.wrote("mine", at(4));
        cache.begin(1, at(5), LOCAL, now);
        assert!(cache.finish(1, ReadOutcome::Refused, now));
        assert_eq!(cache.answer_for(1), Some(None));
        assert_eq!(cache.lookup(at(5), LOCAL, now), Lookup::Nothing);
        assert_eq!(
            cache.lookup(at(5), LOCAL, now + PASTE_MEMORY),
            Lookup::Changed
        );
        // A refused read keeps what the app wrote, for when it is current again.
        assert_eq!(
            cache.lookup(at(4), LOCAL, now),
            Lookup::Current(text("mine"))
        );
    }

    #[test]
    fn a_failed_read_is_tried_again_by_the_next_paste() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5), LOCAL, now);
        assert!(cache.finish(1, ReadOutcome::Failed, now));
        assert_eq!(cache.answer_for(1), Some(None));
        assert_eq!(cache.lookup(at(5), LOCAL, now), Lookup::Nothing);
        assert_eq!(
            cache.lookup(at(5), LOCAL, now + PASTE_MEMORY),
            Lookup::Changed
        );
    }

    #[test]
    fn a_slow_read_is_given_up_for_its_paste_and_not_joined_again() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5), LOCAL, now);
        let timed_out = now + READ_TIMEOUT;
        cache.gave_up(1, timed_out);
        // The rest of the paste gets nothing at once.
        assert_eq!(cache.lookup(at(5), LOCAL, timed_out), Lookup::Nothing);
        // A later paste starts a new read instead of waiting on this one.
        assert_eq!(cache.in_flight(at(5), timed_out), None);
        assert_eq!(
            cache.in_flight(at(5), now + Duration::from_secs(1)),
            Some((1, now))
        );
        // A late answer still counts.
        assert!(cache.finish(1, ReadOutcome::Read(text("at last")), timed_out));
        let later = timed_out + PASTE_MEMORY;
        assert_eq!(
            cache.lookup(at(5), LOCAL, later),
            Lookup::Current(text("at last"))
        );
        // Giving up a read that already ended changes nothing.
        cache.gave_up(1, later);
        assert_eq!(
            cache.lookup(at(5), LOCAL, later),
            Lookup::Current(text("at last"))
        );
    }

    #[test]
    fn an_abandoned_read_is_not_waited_for() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5), LOCAL, now);
        cache.abandon(2);
        assert_eq!(cache.in_flight(at(5), now), Some((1, now)));
        cache.abandon(1);
        assert_eq!(cache.in_flight(at(5), now), None);
    }
}
