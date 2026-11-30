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
//! Neither the clipboard's contents nor their size are logged.

use core::ffi::{c_int, c_void};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::ffi;

/// The pasteboard's synchronous reads (`getDataSync`) give up after 3.5 s.
const READ_TIMEOUT: Duration = Duration::from_millis(3500);

/// A formatted paste asks for the HTML and then for the text. After a refused
/// read, the second ask of the same paste does not read again.
const REFUSAL_MEMORY: Duration = Duration::from_millis(500);

/// What the clipboard holds, as far as a paste can use it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    pub text: Option<String>,
    pub html: Option<String>,
}

/// The host's answer to a read.
#[derive(Debug)]
pub enum ReadOutcome {
    /// What the page read. Empty contents mean the clipboard holds neither
    /// text nor HTML.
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
/// here. Without the notices, what the app wrote or read is never reused.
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
    let mark = {
        let board = Board::open()?;
        // Asking about types, counts and changes needs no permission and
        // reads nothing.
        if !board.has_text() {
            return None;
        }
        board.mark()
    };
    let mut cache = lock();
    match cache.lookup(mark, Instant::now()) {
        Lookup::Current(contents) => return Some(contents),
        Lookup::Refused => return None,
        Lookup::Changed => {}
    }
    let hook = *READ_HOOK.get()?;
    let id = match cache.in_flight(mark) {
        Some(id) => id,
        None => {
            let id = NEXT_READ.fetch_add(1, Ordering::Relaxed);
            cache.begin(id, mark);
            drop(cache);
            if !hook(id) {
                lock().abandon(id);
                return None;
            }
            cache = lock();
            id
        }
    };
    let deadline = Instant::now() + READ_TIMEOUT;
    loop {
        if let Some(answer) = cache.answer_for(id) {
            return answer;
        }
        let now = Instant::now();
        if now >= deadline {
            crate::log::error("clipboard: the read did not finish in time");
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

    /// Where the pasteboard stands now, when that can be told.
    fn mark(&self) -> Option<Mark> {
        let count = self.raw_change_count();
        Some(Mark {
            count: (count != 0).then_some(count)?,
            remote: remote_copies()?,
        })
    }

    /// Whether the pasteboard holds text or HTML, which is all a paste uses.
    fn has_text(&self) -> bool {
        // SAFETY: `self.0` is a live handle and the types are NUL-terminated
        // literals.
        unsafe {
            ffi::OH_Pasteboard_HasType(self.0, c"text/plain".as_ptr())
                || ffi::OH_Pasteboard_HasType(self.0, c"text/html".as_ptr())
        }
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
    /// The read the host is doing: its id and where it started.
    reading: Option<(u64, Option<Mark>)>,
    /// The last finished read: its id and what it brought.
    answer: Option<(u64, Option<Contents>)>,
    /// Where the last refused read started, and when it was refused.
    refused: Option<(Mark, Instant)>,
}

#[derive(Debug, PartialEq, Eq)]
enum Lookup {
    /// What the app wrote or read is still what the pasteboard holds.
    Current(Contents),
    /// A read of these same contents was refused moments ago.
    Refused,
    /// The pasteboard changed since, or where it stands is unknown.
    Changed,
}

impl Cache {
    const fn new() -> Self {
        Self {
            contents: Contents {
                text: None,
                html: None,
            },
            mark: None,
            reading: None,
            answer: None,
            refused: None,
        }
    }

    fn lookup(&self, mark: Option<Mark>, now: Instant) -> Lookup {
        let Some(mark) = mark else {
            return Lookup::Changed;
        };
        if self.mark == Some(mark) {
            return Lookup::Current(self.contents.clone());
        }
        match self.refused {
            Some((refused, at)) if refused == mark && now.duration_since(at) < REFUSAL_MEMORY => {
                Lookup::Refused
            }
            _ => Lookup::Changed,
        }
    }

    /// The app wrote `text`. HTML from an earlier copy must not come along
    /// with it, and a read still in flight is older than this write.
    fn wrote(&mut self, text: &str, mark: Option<Mark>) {
        self.contents = Contents {
            text: Some(text.to_owned()),
            html: None,
        };
        self.mark = mark;
        self.reading = None;
        self.refused = None;
    }

    /// A read started where the pasteboard still stands, which a new paste
    /// can wait for.
    fn in_flight(&self, mark: Option<Mark>) -> Option<u64> {
        match self.reading {
            Some((id, Some(started))) if mark == Some(started) => Some(id),
            _ => None,
        }
    }

    fn begin(&mut self, id: u64, mark: Option<Mark>) {
        self.reading = Some((id, mark));
    }

    /// The host could not be asked to read.
    fn abandon(&mut self, id: u64) {
        if self.reading.is_some_and(|(reading, _)| reading == id) {
            self.reading = None;
        }
    }

    /// Store the answer to the read in flight. Answers to older reads are
    /// dropped.
    fn finish(&mut self, id: u64, outcome: ReadOutcome, now: Instant) -> bool {
        let Some((reading, mark)) = self.reading else {
            return false;
        };
        if reading != id {
            return false;
        }
        self.reading = None;
        let contents = match outcome {
            ReadOutcome::Read(contents) => {
                self.contents = contents.clone();
                self.mark = mark;
                self.refused = None;
                Some(contents)
            }
            ReadOutcome::Refused => {
                self.refused = mark.map(|mark| (mark, now));
                None
            }
            ReadOutcome::Failed => None,
        };
        self.answer = Some((id, contents));
        true
    }

    /// What the read with this id brought, once it finished.
    fn answer_for(&self, id: u64) -> Option<Option<Contents>> {
        match &self.answer {
            Some((answered, contents)) if *answered == id => Some(contents.clone()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(count: u32) -> Option<Mark> {
        Some(Mark { count, remote: 0 })
    }

    fn text(value: &str) -> Contents {
        Contents {
            text: Some(value.to_owned()),
            html: None,
        }
    }

    fn formatted(value: &str, html: &str) -> Contents {
        Contents {
            text: Some(value.to_owned()),
            html: Some(html.to_owned()),
        }
    }

    #[test]
    fn an_in_app_copy_pastes_without_a_read() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.wrote("copied here", at(7));
        assert_eq!(
            cache.lookup(at(7), now),
            Lookup::Current(text("copied here"))
        );
        // Another app copied something since.
        assert_eq!(cache.lookup(at(8), now), Lookup::Changed);
        assert_eq!(cache.lookup(None, now), Lookup::Changed);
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
        assert_eq!(cache.lookup(after, now), Lookup::Changed);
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
        cache.begin(1, at(3));
        assert!(cache.finish(1, ReadOutcome::Read(formatted("old", "<b>old</b>")), now));
        assert_eq!(
            cache.lookup(at(3), now),
            Lookup::Current(formatted("old", "<b>old</b>"))
        );

        cache.wrote("new", at(4));
        assert_eq!(cache.lookup(at(4), now), Lookup::Current(text("new")));
    }

    #[test]
    fn a_read_is_reused_until_the_pasteboard_changes() {
        let mut cache = Cache::new();
        let now = Instant::now();
        assert_eq!(cache.lookup(at(5), now), Lookup::Changed);
        assert_eq!(cache.in_flight(at(5)), None);
        cache.begin(1, at(5));
        // A second ask for the same contents waits for the same read.
        assert_eq!(cache.in_flight(at(5)), Some(1));
        assert_eq!(cache.in_flight(at(6)), None);
        assert_eq!(cache.answer_for(1), None);

        assert!(cache.finish(1, ReadOutcome::Read(formatted("a", "<i>a</i>")), now));
        assert_eq!(cache.answer_for(1), Some(Some(formatted("a", "<i>a</i>"))));
        assert_eq!(
            cache.lookup(at(5), now),
            Lookup::Current(formatted("a", "<i>a</i>"))
        );
        assert_eq!(cache.lookup(at(6), now), Lookup::Changed);
    }

    #[test]
    fn a_read_where_the_pasteboard_stood_unknown_is_used_once() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, None);
        assert_eq!(cache.in_flight(None), None);
        assert!(cache.finish(1, ReadOutcome::Read(text("a")), now));
        assert_eq!(cache.answer_for(1), Some(Some(text("a"))));
        assert_eq!(cache.lookup(None, now), Lookup::Changed);
    }

    #[test]
    fn answers_to_older_reads_are_dropped() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5));
        // The first read timed out and the clipboard changed; a new one started.
        cache.begin(2, at(6));
        assert!(!cache.finish(1, ReadOutcome::Read(text("old")), now));
        assert_eq!(cache.lookup(at(6), now), Lookup::Changed);
        assert!(cache.finish(2, ReadOutcome::Read(text("new")), now));
        assert_eq!(cache.lookup(at(6), now), Lookup::Current(text("new")));
        assert!(!cache.finish(2, ReadOutcome::Read(text("again")), now));
    }

    #[test]
    fn a_write_outdates_the_read_in_flight() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5));
        cache.wrote("mine", at(6));
        assert!(!cache.finish(1, ReadOutcome::Read(text("theirs")), now));
        assert_eq!(cache.lookup(at(6), now), Lookup::Current(text("mine")));
    }

    #[test]
    fn a_refusal_holds_for_the_rest_of_the_paste_only() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.wrote("mine", at(4));
        cache.begin(1, at(5));
        assert!(cache.finish(1, ReadOutcome::Refused, now));
        assert_eq!(cache.answer_for(1), Some(None));
        assert_eq!(cache.lookup(at(5), now), Lookup::Refused);
        assert_eq!(cache.lookup(at(5), now + REFUSAL_MEMORY), Lookup::Changed);
        // A refused read keeps what the app wrote, for when it is current again.
        assert_eq!(cache.lookup(at(4), now), Lookup::Current(text("mine")));
    }

    #[test]
    fn a_failed_read_is_tried_again() {
        let mut cache = Cache::new();
        let now = Instant::now();
        cache.begin(1, at(5));
        assert!(cache.finish(1, ReadOutcome::Failed, now));
        assert_eq!(cache.answer_for(1), Some(None));
        assert_eq!(cache.lookup(at(5), now), Lookup::Changed);
    }

    #[test]
    fn an_abandoned_read_is_not_waited_for() {
        let mut cache = Cache::new();
        cache.begin(1, at(5));
        cache.abandon(2);
        assert_eq!(cache.in_flight(at(5)), Some(1));
        cache.abandon(1);
        assert_eq!(cache.in_flight(at(5)), None);
    }
}
