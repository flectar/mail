//! Rebuilds a store whose file SQLite calls damaged (#948).
//!
//! SQLite stops at a damaged page and repairs nothing. Much of a store's
//! file is not the user's data, though: its indexes, its search tables and
//! its free pages can all be made again from its tables. A rebuild reads
//! every row of every table into a new file, makes the rest anew there, and
//! puts that file in the place of the damaged one, which stays beside it for
//! [`DAMAGED_FILE_KEPT`].
//!
//! The damaged file can be of an older schema than this app's: a migration
//! that ran into the damage left it there. The new file is brought to this
//! app's schema as the store's own opening would have brought the damaged
//! one, and only then are its search tables filled, with this app's
//! statements.
//!
//! A rebuild never guesses. A table it cannot read whole holds rows that are
//! gone with the damaged pages, and the store is then left exactly as it
//! was: what to give up is the user's to choose.
//!
//! The caller holds no connection to the store ([`super::Db::rebuild`]).

use super::{
    StoreKind, calendar_migrations, files_migrations, migrations, open_existing, repo,
    says_damaged, sqlite_words,
};
use crate::error::{CoreError, Result};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, ErrorCode};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How many days the damaged file stays beside a rebuilt store. Its rows
/// are all in the new file. It is kept for the case that the rebuild itself
/// was wrong about that.
pub const DAMAGED_FILE_KEPT_DAYS: u64 = 14;
pub(crate) const DAMAGED_FILE_KEPT: Duration =
    Duration::from_secs(DAMAGED_FILE_KEPT_DAYS * 24 * 60 * 60);

/// The new file while it is filled.
pub(super) const BUILDING: &str = ".rebuilding";
/// What a start over reads aside for itself while it fills the new file
/// ([`super::start_over`]).
pub(super) const ASIDE: &str = ".rebuilding-aside";
/// The new file once it is whole, until it has the store's name.
const REBUILT: &str = ".rebuilt";
/// The damaged file from when it gives the store's name up until the new
/// file has that name. A file of this name says that a swap is under way.
const LEAVING: &str = ".leaving";
/// The damaged file, kept.
const DAMAGED: &str = ".damaged";
/// How long a rebuild waits for somebody else to let go of the store.
pub(super) const WAITS_FOR_OTHERS: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// What SQLite keeps beside a database file.
pub(super) const SQLITE_COMPANIONS: [&str; 3] = ["-journal", "-wal", "-shm"];

/// How many messages go into the search index in one transaction. The new
/// file's log stays short that way, however many messages there are.
const MESSAGES_AT_ONCE: i64 = if cfg!(test) { 100 } else { 500 };

/// How much of the new file waits for the disk at most while its rows are
/// copied ([`Pace`]).
pub(super) const SYNCED_EVERY: u64 = if cfg!(test) {
    256 * 1024
} else {
    8 * 1024 * 1024
};
/// How many of its steps SQLite takes between two looks at the new file's
/// size.
pub(super) const STEPS_BETWEEN_LOOKS: std::ffi::c_int = 1_000;

/// What the file library's search holds of each attachment, as the triggers
/// of migration 120 keep it.
const ATTACHMENT_FILE_ROWS: &str = repo::search::FILE_ROWS;
/// What the files store's search holds of each file, as the triggers of its
/// third migration keep it.
const NODE_ROWS: &str = "INSERT INTO nodes_fts(rowid, name, media_type)
     SELECT id, search_text(name), media_type FROM nodes";

/// How a rebuild ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rebuild {
    /// Every row of every table was read, and the store's file is the new
    /// one.
    Whole(Rebuilt),
    /// SQLite could not read all of the store. Nothing was changed.
    Unreadable {
        /// The table it stopped in, when it got as far as the tables.
        table: Option<String>,
        /// SQLite's words.
        sqlite: String,
    },
    /// Something else has the store open. Nothing was changed.
    InUse,
    /// The device has no room for the new file beside the damaged one.
    /// Nothing was changed.
    NoRoom,
}

/// A store that was rebuilt whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rebuilt {
    pub tables: usize,
    pub rows: u64,
    /// Where the damaged file is kept.
    pub damaged_file: PathBuf,
    /// The text taken from attachment files could not be read. It is in no
    /// table, and is taken from the files again.
    pub attachment_text_lost: bool,
}

/// How far a rebuild has got, for whoever shows it while it runs. The
/// rebuild and its watcher share one.
#[derive(Debug, Clone, Default)]
pub struct Progress(Arc<AtomicU32>);

impl Progress {
    /// From 0 to 1, at an even pace as far as a rebuild can tell
    /// ([`Shares`]). `None` while no rebuild runs.
    pub fn so_far(&self) -> Option<f32> {
        match self.0.load(Ordering::Relaxed) {
            0 => None,
            thousandths => Some((thousandths - 1) as f32 / 1000.0),
        }
    }

    pub(super) fn set(&self, so_far: f32) {
        let thousandths = (so_far.clamp(0.0, 1.0) * 1000.0).round() as u32;
        self.0.store(thousandths + 1, Ordering::Relaxed);
    }

    /// A rebuild runs from here until what this returns is dropped.
    pub(super) fn begin(&self) -> Running<'_> {
        self.set(0.0);
        Running(self)
    }
}

/// A rebuild that runs, as its watcher sees it.
pub(super) struct Running<'a>(&'a Progress);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.0.store(0, Ordering::Relaxed);
    }
}

/// How a rebuild's time is shared out between its parts, so that its watcher
/// sees it get on at an even pace. Its rows and indexes go into the new file
/// and onto the disk first, the mail store's search index is filled from
/// them next, and the rest is the check of the new file, which says nothing
/// of how far it has got. The first part is as slow as the disk and the
/// other two as slow as the processor, so no shares fit everywhere: a mail
/// store of 194 MB with 35,260 messages took 75%, 12% and 13% of its rebuild
/// for the three on a disk that wrote 26 MB a second, and 39%, 30% and 31%
/// on one that never made it wait. These lie between the two.
#[derive(Clone, Copy)]
struct Shares {
    copying: f32,
    searching: f32,
}

impl Shares {
    fn of(kind: StoreKind) -> Self {
        match kind {
            StoreKind::Mail => Self {
                copying: 0.55,
                searching: 0.2,
            },
            // Their search tables are filled in a moment, or they have none.
            StoreKind::Calendar | StoreKind::Files => Self {
                copying: 0.75,
                searching: 0.0,
            },
        }
    }
}

/// Sends the new file to the disk as it grows, and tells the watcher how
/// much of the damaged file's size it has reached. Rows are copied many
/// times faster than a disk takes them: synced once at its end, the new file
/// would have its full size while most of the wait was still ahead, and all
/// of it would wait in memory for the disk until then.
struct Pace {
    building: PathBuf,
    file: Option<std::fs::File>,
    synced: u64,
    /// The damaged file's size, which the new one reaches but for the
    /// damaged file's free pages.
    full: u64,
    progress: Progress,
    share: f32,
    failed: Arc<Mutex<Option<std::io::Error>>>,
}

impl Pace {
    /// Called between SQLite's steps. `true` stops the statement: the disk
    /// did not take the file.
    fn keep(&mut self) -> bool {
        let Ok(built) = std::fs::metadata(&self.building).map(|file| file.len()) else {
            // Nothing is written yet.
            return false;
        };
        let reached = (built as f32 / self.full as f32).min(1.0);
        self.progress.set(self.share * reached);
        if built < self.synced + SYNCED_EVERY {
            return false;
        }
        match self.sync() {
            Ok(()) => {
                self.synced = built;
                false
            }
            Err(error) => {
                if let Ok(mut failed) = self.failed.lock() {
                    *failed = Some(error);
                }
                true
            }
        }
    }

    fn sync(&mut self) -> std::io::Result<()> {
        let file = match self.file.take() {
            Some(file) => file,
            None => std::fs::OpenOptions::new()
                .write(true)
                .open(&self.building)?,
        };
        let synced = file.sync_data();
        self.file = Some(file);
        synced
    }
}

/// Why filling the new file stopped short.
pub(super) enum Stop {
    Unreadable {
        table: Option<String>,
        sqlite: String,
    },
    InUse,
    Failed(CoreError),
}

impl<E: Into<CoreError>> From<E> for Stop {
    fn from(error: E) -> Self {
        Stop::Failed(error.into())
    }
}

/// What a statement that reads the damaged file ended with. SQLite's word of
/// damage there is why the rebuild cannot be whole. Anything else is a
/// failure of the rebuild itself.
fn reading<T>(table: Option<&str>, result: rusqlite::Result<T>) -> std::result::Result<T, Stop> {
    result.map_err(|error| {
        if says_damaged(&error) {
            unreadable(table, &error)
        } else {
            Stop::Failed(error.into())
        }
    })
}

/// What copying a table's rows, or making an object the damaged file's
/// schema describes, ended with. Rows that break their own table's rules and
/// a description SQLite cannot follow are damage too: a sound store has
/// neither.
fn taking<T>(name: &str, result: rusqlite::Result<T>) -> std::result::Result<T, Stop> {
    result.map_err(|error| {
        let broken = matches!(
            &error,
            rusqlite::Error::SqliteFailure(failure, _) if matches!(
                failure.code,
                ErrorCode::ConstraintViolation | ErrorCode::TypeMismatch | ErrorCode::Unknown
            )
        );
        if broken || says_damaged(&error) {
            unreadable(Some(name), &error)
        } else {
            Stop::Failed(error.into())
        }
    })
}

/// What taking the damaged file for this connection alone ended with.
fn alone<T>(result: rusqlite::Result<T>) -> std::result::Result<T, Stop> {
    result.map_err(|error| match &error {
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(
                failure.code,
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
            ) =>
        {
            Stop::InUse
        }
        _ if says_damaged(&error) => unreadable(None, &error),
        _ => Stop::Failed(error.into()),
    })
}

fn unreadable(table: Option<&str>, error: &rusqlite::Error) -> Stop {
    Stop::Unreadable {
        table: table.map(str::to_owned),
        sqlite: sqlite_words(error),
    }
}

/// Whether the device ran out of room, as SQLite or the file system says it.
pub(super) fn out_of_room(error: &CoreError) -> bool {
    match error {
        CoreError::Db(rusqlite::Error::SqliteFailure(failure, _)) => {
            failure.code == ErrorCode::DiskFull
        }
        CoreError::Io(error) => error.kind() == std::io::ErrorKind::StorageFull,
        _ => false,
    }
}

/// `path` with `suffix` after its whole name, as SQLite names its own files.
pub(super) fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

pub(super) fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Remove a database file and what SQLite keeps beside it.
pub(super) fn remove_database(path: &Path) -> std::io::Result<()> {
    remove_if_there(path)?;
    for companion in SQLITE_COMPANIONS {
        remove_if_there(&beside(path, companion))?;
    }
    Ok(())
}

/// A rename is on stable storage once its directory is. Windows can't open
/// a directory for this, and NTFS journals the rename itself.
fn sync_directory(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::File::open(parent).and_then(|directory| directory.sync_all())
    {
        tracing::warn!(%error, "could not sync a store's directory");
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// The stores whose files one thread of the app has to itself right now, by
/// their paths ([`alone_with`]).
static ALONE_WITH: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
/// Told as one of them is let go of.
static LET_GO: Condvar = Condvar::new();

/// The files of one store, kept to one thread of the app until this is
/// dropped ([`alone_with`]).
pub(crate) struct Alone {
    path: PathBuf,
}

/// Have the files of the store at `path` to this thread alone, until what
/// this returns is dropped. A rebuild and a start over have them from before
/// they clear away what earlier ones left ([`tidy`]) until their swap is
/// done, and an opening of the store while it clears away the same and
/// opens. Whoever comes second waits for the first.
///
/// Without it, an opening clears away the new file of a rebuild that still
/// runs: on a phone, a window that ends leaves the rebuild it began running,
/// and the app can be opened again before that is done.
///
/// The app names each store by one path. Nothing that has a store's files to
/// itself opens that store or rebuilds it, so no thread waits for itself
/// here, and whoever has them needs nothing of a thread that waits.
pub(crate) fn alone_with(path: &Path) -> Alone {
    let mut held = ALONE_WITH
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while held.contains(path) {
        held = LET_GO
            .wait(held)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
    held.insert(path.to_owned());
    Alone {
        path: path.to_owned(),
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        ALONE_WITH
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.path);
        LET_GO.notify_all();
    }
}

/// One thread of the app at a time finishes a swap ([`finish_swap`]).
static FINISHING: Mutex<()> = Mutex::new(());

/// Finish the swap of the store at `path` that stopped half way, if one
/// did: the app stopped in it, or a file could not take its name then. The
/// damaged file waits under a name of its own from when it gives the
/// store's up until the new file has that ([`LEAVING`]), so the files that
/// are here say how far the swap got. A new file that still waits takes the
/// store's name. Where another program took it away meanwhile, as a virus
/// scanner can, the damaged file is the store again, as it was. Every
/// opening of a store comes through here first, so none makes an empty store
/// where a swap stopped half way.
///
/// A store that has no file and no swap under way gets none here. The file
/// kept beside it is of a swap that ended, and what the app has written and
/// filed since is not in it.
pub(crate) fn finish_swap(path: &Path) -> std::io::Result<()> {
    settle_swap(path).map(drop)
}

/// [`finish_swap`], which says whether the damaged file is the store again.
fn settle_swap(path: &Path) -> std::io::Result<bool> {
    let rebuilt = beside(path, REBUILT);
    let leaving = beside(path, LEAVING);
    // No swap stopped half way: none left a new file, nor a damaged one that
    // gave the name up.
    if !rebuilt.try_exists()? && !leaving.try_exists()? {
        return Ok(false);
    }
    // A second thread that came here meanwhile would take the log the new
    // store has by then for the damaged file's.
    let _one = FINISHING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let kept = beside(path, DAMAGED);
    // The three are looked at in the order a swap moves them: the damaged
    // file gives the name up before the new file leaves where it waits, and
    // that one leaves only as it takes the name. A swap that another process
    // is in the middle of is then never taken for one whose new file is
    // gone.
    let under_way = leaving.try_exists()?;
    // A new file whose swap never began waits beside a store that has its
    // file ([`tidy`]). One whose swap is under way is the store whatever has
    // the name by now, and so is one beside a name nothing has.
    if rebuilt.try_exists()? && (under_way || !path.try_exists()?) {
        // The damaged file gave the name up, so a log or journal beside the
        // name is one SQLite could not take into that file. It goes where
        // the file is kept before the new file has the name: SQLite would
        // read it into that one.
        for companion in SQLITE_COMPANIONS {
            let from = beside(path, companion);
            if from.try_exists()? {
                rename(&from, &beside(&kept, companion))?;
            }
        }
        if let Err(error) = rename(&rebuilt, path) {
            // A rename can be done and say it was not, on a network drive,
            // and another program can take the new file away right here.
            // Which of the two it was the name says below.
            if !under_way || rebuilt.try_exists()? {
                return Err(error);
            }
        }
        sync_directory(path);
    }
    if !under_way {
        return Ok(false);
    }
    if path.try_exists()? {
        // The new file has the name, and the damaged one takes the name it
        // is kept under, in the place of the file an earlier swap kept. The
        // store is whole without that, so where it cannot be yet, the
        // store's next opening tries again.
        if let Err(error) = std::fs::rename(&leaving, &kept) {
            tracing::warn!(%error, "a damaged store's file waits for the name it is kept under");
        }
        return Ok(false);
    }
    // The new file is gone. The damaged file's log comes back first, where
    // it went along: the file has it beside it as it gets the name.
    for companion in SQLITE_COMPANIONS {
        let from = beside(&kept, companion);
        if from.try_exists()? {
            rename(&from, &beside(path, companion))?;
        }
    }
    rename(&leaving, path)?;
    sync_directory(path);
    tracing::warn!("a rebuilt store's new file was gone, and the store is the damaged one again");
    Ok(true)
}

/// Clear away what earlier rebuilds of the store at `path` left: a new file
/// that never got whole, a whole one whose swap never began, and the damaged
/// file once it has been kept long enough. Nothing has the store open, and
/// the caller has its files to itself ([`alone_with`]): a rebuild that still
/// ran would lose its new file here.
pub(crate) fn tidy(path: &Path) -> std::io::Result<()> {
    finish_swap(path)?;
    remove_database(&beside(path, BUILDING))?;
    remove_database(&beside(path, ASIDE))?;
    // Still here, the store has its file and never gave the name up: the
    // swap never began, nothing beside the store has moved, and the store
    // holds everything this one does.
    remove_database(&beside(path, REBUILT))?;
    let damaged = beside(path, DAMAGED);
    let kept = std::fs::metadata(&damaged)
        .and_then(|file| file.modified())
        .ok()
        .and_then(|since| since.elapsed().ok());
    // A log without the file it is of is what a removal that stopped half
    // way left.
    if kept.is_some_and(|kept| kept >= DAMAGED_FILE_KEPT) || !damaged.try_exists()? {
        remove_database(&damaged)?;
    }
    Ok(())
}

/// Where a swap keeps the damaged file of the store at `path`.
pub(crate) fn damaged_file(path: &Path) -> PathBuf {
    beside(path, DAMAGED)
}

/// How many days the damaged file at `kept` still stays, the day that has
/// begun among them, counted as [`tidy`] counts its time. `None` once the
/// file is gone: its time was over, or what removes an account or all local
/// data took it away before that.
pub fn days_left(kept: &Path) -> Option<u64> {
    let since = std::fs::metadata(kept)
        .and_then(|file| file.modified())
        .ok()?;
    // A time ahead of the clock is one the file is kept from all the same.
    let kept_for = since.elapsed().unwrap_or_default();
    let left = DAMAGED_FILE_KEPT.checked_sub(kept_for)?;
    (!left.is_zero()).then(|| {
        left.as_secs()
            .div_ceil(24 * 60 * 60)
            .clamp(1, DAMAGED_FILE_KEPT_DAYS)
    })
}

/// Remove the damaged file a rebuild keeps beside the store at `path`,
/// before its time is over. One that still waits for the name it is kept
/// under goes as well.
pub(crate) fn forget_damaged(path: &Path) -> std::io::Result<()> {
    remove_database(&beside(path, LEAVING))?;
    remove_database(&beside(path, DAMAGED))
}

/// Rebuild the store at `path` if every row of it can be read, and say how
/// that went. The store is the rebuilt one or exactly the one it was when
/// this returns, whatever it returns. `progress` says how far it has got
/// meanwhile.
pub(crate) fn rebuild(path: &Path, kind: StoreKind, progress: &Progress) -> Result<Rebuild> {
    rebuild_as(
        path,
        kind,
        match kind {
            StoreKind::Mail => migrations::run,
            StoreKind::Calendar => calendar_migrations::run,
            StoreKind::Files => files_migrations::run,
        },
        progress,
    )
}

/// [`rebuild`], with what brings a store of `kind` to this app's schema.
fn rebuild_as(
    path: &Path,
    kind: StoreKind,
    migrate: Migrate,
    progress: &Progress,
) -> Result<Rebuild> {
    let _running = progress.begin();
    // Until the swap is done, or the new file is cleared away.
    let _alone = alone_with(path);
    tidy(path)?;
    let building = beside(path, BUILDING);
    let outcome = match build(path, &building, kind, migrate, progress) {
        Ok(built) => swap(path, &building).map(|damaged_file| {
            Rebuild::Whole(Rebuilt {
                tables: built.tables,
                rows: built.rows,
                damaged_file,
                attachment_text_lost: built.attachment_text_lost,
            })
        }),
        Err(Stop::Unreadable { table, sqlite }) => Ok(Rebuild::Unreadable { table, sqlite }),
        Err(Stop::InUse) => Ok(Rebuild::InUse),
        Err(Stop::Failed(error)) => Err(error),
    };
    let outcome = match outcome {
        Err(error) if out_of_room(&error) => Ok(Rebuild::NoRoom),
        outcome => outcome,
    };
    if !matches!(outcome, Ok(Rebuild::Whole(_))) {
        // A swap that stopped short has put back what it could itself.
        let _ = remove_database(&building);
    }
    match &outcome {
        Ok(Rebuild::Whole(rebuilt)) => {
            tracing::info!(store = %kind, tables = rebuilt.tables, rows = rebuilt.rows, "rebuilt a damaged store");
        }
        Ok(Rebuild::Unreadable { table, sqlite }) => {
            tracing::warn!(store = %kind, ?table, %sqlite, "a damaged store cannot be read whole and stays as it is");
        }
        Ok(Rebuild::InUse) => {
            tracing::warn!(store = %kind, "a damaged store is open elsewhere and stays as it is");
        }
        Ok(Rebuild::NoRoom) => {
            tracing::warn!(store = %kind, "no room to rebuild a damaged store, which stays as it is");
        }
        Err(error) => {
            tracing::warn!(store = %kind, %error, "rebuilding a damaged store failed");
        }
    }
    outcome
}

struct Built {
    tables: usize,
    rows: u64,
    attachment_text_lost: bool,
}

/// Brings a store's file to this app's schema, as its opening does.
type Migrate = fn(&mut Connection) -> Result<()>;

/// Fill `building` from the store at `damaged` and close both.
fn build(
    damaged: &Path,
    building: &Path,
    kind: StoreKind,
    migrate: Migrate,
    progress: &Progress,
) -> std::result::Result<Built, Stop> {
    let Some(file) = damaged.to_str() else {
        return Err(CoreError::Other("the store's path is not UTF-8".into()).into());
    };
    // Attaching a file that is not there would make one.
    if !damaged.try_exists()? {
        return Err(CoreError::Other("the store has no file".into()).into());
    }
    let shares = Shares::of(kind);
    let mut conn = Connection::open(building)?;
    conn.busy_timeout(WAITS_FOR_OTHERS)?;
    // The damaged file's schema is data here as everywhere (see
    // `open_connection`).
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    reading(None, conn.execute("ATTACH DATABASE ?1 AS damaged", [file]))?;
    let failed = Arc::new(Mutex::new(None));
    let mut pace = Pace {
        building: building.to_owned(),
        file: None,
        synced: 0,
        full: std::fs::metadata(damaged)?.len().max(1),
        progress: progress.clone(),
        share: shares.copying,
        failed: Arc::clone(&failed),
    };
    conn.progress_handler(STEPS_BETWEEN_LOOKS, Some(move || pace.keep()))?;
    let filled = fill(&conn, kind);
    // The pace's handle on the new file closes here, where no transaction
    // has the file: closing a handle lets go of every lock the process
    // holds on its file.
    conn.progress_handler(0, None::<fn() -> bool>)?;
    // A statement the pace stopped says only that it was stopped.
    if let Some(error) = failed.lock().ok().and_then(|mut failed| failed.take()) {
        return Err(Stop::Failed(error.into()));
    }
    let built = filled?;
    // This connection keeps the damaged file to itself until the new one is
    // whole, and does nothing more with the new one.
    finish(building, kind, migrate, progress, shares)?;
    // Closing its last connection, SQLite folds the damaged file's log into
    // it and removes the log.
    conn.execute_batch("DETACH DATABASE damaged")?;
    conn.close().map_err(|(_, error)| error)?;
    // A log with frames in it now is one that somebody else writes.
    let log = beside(damaged, "-wal");
    if std::fs::metadata(&log).is_ok_and(|log| log.len() > 0) {
        return Err(Stop::InUse);
    }
    for companion in SQLITE_COMPANIONS {
        remove_if_there(&beside(damaged, companion))?;
    }
    #[cfg(unix)]
    std::fs::set_permissions(building, std::fs::metadata(damaged)?.permissions())?;
    // SQLite did not wait for the disk while it filled the new file, which
    // could be made again, and the pace sent only most of it on. From here
    // on it is the store.
    std::fs::OpenOptions::new()
        .write(true)
        .open(building)?
        .sync_all()?;
    Ok(built)
}

/// One table of the damaged file's schema.
struct Table {
    name: String,
    sql: String,
    /// `table`, `virtual` or `shadow`, as `PRAGMA table_list` has it.
    kind: String,
    without_rowid: bool,
}

pub(super) fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// SQLite's own description of an object, which makes it. A damaged schema
/// can hold anything.
fn describes_an_object(sql: &str) -> bool {
    sql.trim_start()
        .get(..7)
        .is_some_and(|word| word.eq_ignore_ascii_case("CREATE "))
}

fn make(conn: &Connection, name: &str, sql: &str) -> std::result::Result<(), Stop> {
    if !describes_an_object(sql) {
        return Err(Stop::Unreadable {
            table: Some(name.to_owned()),
            sqlite: "its description in the schema is not one".into(),
        });
    }
    // One statement, whatever the text holds.
    taking(name, conn.execute(sql, []))?;
    Ok(())
}

fn fill(conn: &Connection, kind: StoreKind) -> std::result::Result<Built, Stop> {
    let setting = |name: &str| -> std::result::Result<i64, Stop> {
        reading(
            None,
            conn.query_row(&format!("PRAGMA damaged.{name}"), [], |row| row.get(0)),
        )
    };
    let page_size = setting("page_size")?;
    let auto_vacuum = setting("auto_vacuum")?;
    let user_version = setting("user_version")?;
    let application_id = setting("application_id")?;
    // The new file can be made again until it is whole, so SQLite writes it
    // without a journal on disk and without waiting for the disk, which
    // takes it at its own pace ([`Pace`]). Each statement is a transaction
    // of its own: after SQLite's word of damage inside one, a connection
    // writes nothing more until that one ends.
    conn.execute_batch(&format!(
        "PRAGMA main.page_size = {page_size};
         PRAGMA main.auto_vacuum = {auto_vacuum};
         PRAGMA main.journal_mode = MEMORY;
         PRAGMA main.synchronous = OFF;
         PRAGMA foreign_keys = OFF;
         PRAGMA temp_store = FILE;"
    ))?;
    // Nobody else has the store open, and nobody opens it before the new
    // file is whole: SQLite gives a store that keeps a write-ahead log to
    // one connection alone only when no other has it open, and then keeps
    // every other out. A connection that opened the store after it was given
    // another name would go on writing to the damaged file.
    alone(conn.execute_batch("PRAGMA damaged.locking_mode = EXCLUSIVE; BEGIN IMMEDIATE; COMMIT;"))?;
    // The damaged file takes in what its write-ahead log holds, so that it
    // is whole by itself when it is kept under another name.
    let busy: i64 = alone(
        conn.query_row("PRAGMA damaged.wal_checkpoint(TRUNCATE)", [], |row| {
            row.get(0)
        }),
    )?;
    if busy != 0 {
        return Err(Stop::InUse);
    }

    let tables = reading(None, tables(conn))?;
    for table in tables.iter().filter(|table| table.kind == "table") {
        make(conn, &table.name, &table.sql)?;
    }
    let mut rows = 0u64;
    let mut copied = 0usize;
    for table in tables.iter().filter(|table| table.kind == "table") {
        let statement = reading(Some(&table.name), copy_statement(conn, table))?;
        rows += taking(&table.name, conn.execute(&statement, []))? as u64;
        copied += 1;
    }

    // The search tables are made anew, so nothing of their own pages is
    // read but text that is nowhere else. What they hold of the store's
    // tables is filled in once the new file has this app's schema
    // ([`finish`]).
    let mut attachment_text_lost = false;
    for table in tables.iter().filter(|table| table.kind == "virtual") {
        make(conn, &table.name, &table.sql)?;
        if held_by(kind, &table.name)? == Held::OwnText {
            attachment_text_lost |= !keep_attachment_text(conn)?;
        }
    }

    // Indexes after the rows, which builds each in one pass, and triggers
    // last, so that none fires on a row it has seen before.
    let others = reading(None, other_objects(conn))?;
    for (name, sql) in &others {
        make(conn, name, sql)?;
    }
    keep_sequences(conn)?;
    keep_statistics(conn)?;
    conn.execute_batch(&format!(
        "PRAGMA main.user_version = {user_version};
         PRAGMA main.application_id = {application_id};"
    ))?;
    Ok(Built {
        tables: copied,
        rows,
        attachment_text_lost,
    })
}

/// The damaged file's tables in the order they were made, SQLite's own
/// tables left out.
fn tables(conn: &Connection) -> rusqlite::Result<Vec<Table>> {
    let mut statement = conn.prepare(
        "SELECT s.name, s.sql, l.type, l.wr
         FROM damaged.sqlite_schema AS s
         JOIN pragma_table_list AS l ON l.schema = 'damaged' AND l.name = s.name
         WHERE s.type = 'table' AND s.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
         ORDER BY s.rowid",
    )?;
    statement
        .query_map([], |row| {
            Ok(Table {
                name: row.get(0)?,
                sql: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                kind: row.get(2)?,
                without_rowid: row.get(3)?,
            })
        })?
        .collect()
}

/// The statement that copies every row of `table`, read from the table's
/// own tree. An index that holds all of a table's columns would do for
/// SQLite, and may be the damaged part.
fn copy_statement(conn: &Connection, table: &Table) -> rusqlite::Result<String> {
    let columns: Vec<String> = conn
        .prepare(
            "SELECT name FROM pragma_table_xinfo(?1, 'damaged') WHERE hidden = 0 ORDER BY cid",
        )?
        .query_map([&table.name], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let listed = columns
        .iter()
        .map(|column| quoted(column))
        .collect::<Vec<_>>()
        .join(", ");
    let name = quoted(&table.name);
    if table.without_rowid {
        // Its primary key is its tree, under the name of an index.
        let key: Option<String> = conn
            .prepare("SELECT name FROM pragma_index_list(?1, 'damaged') WHERE origin = 'pk'")?
            .query_map([&table.name], |row| row.get(0))?
            .next()
            .transpose()?;
        let by_key = key.map_or_else(String::new, |key| format!(" INDEXED BY {}", quoted(&key)));
        return Ok(format!(
            "INSERT INTO main.{name} ({listed}) SELECT {listed} FROM damaged.{name}{by_key}"
        ));
    }
    // Rows keep their numbers, also where no column holds them.
    let number = ["rowid", "_rowid_", "oid"].into_iter().find(|alias| {
        !columns
            .iter()
            .any(|column| column.eq_ignore_ascii_case(alias))
    });
    Ok(match number {
        Some(number) => format!(
            "INSERT INTO main.{name} ({number}, {listed}) SELECT {number}, {listed} FROM damaged.{name} NOT INDEXED"
        ),
        None => format!(
            "INSERT INTO main.{name} ({listed}) SELECT {listed} FROM damaged.{name} NOT INDEXED"
        ),
    })
}

/// Where what a search table holds comes from.
#[derive(PartialEq, Eq)]
enum Held {
    /// The store's tables: it is filled from them again.
    FromTables,
    /// Nowhere else: its own copy of the text is all there is.
    OwnText,
}

/// A search table this app has no way to make again stops the rebuild: a
/// store that searches less than it did is not the store it was.
fn held_by(kind: StoreKind, name: &str) -> std::result::Result<Held, Stop> {
    match (kind, name) {
        (StoreKind::Mail, "messages_fts" | "attachment_files_fts")
        | (StoreKind::Files, "nodes_fts") => Ok(Held::FromTables),
        (StoreKind::Mail, "attachment_text_fts") => Ok(Held::OwnText),
        _ => Err(CoreError::Other(format!(
            "no way to make the search table {name} of the {kind} store again"
        ))
        .into()),
    }
}

/// Take the text of attachment files into the new file's search table. It
/// is in no table: the damaged search table's own copy is all there is. It
/// is read whole before any of it is taken. Returns whether it could be:
/// what cannot be read is taken from the files again.
fn keep_attachment_text(conn: &Connection) -> std::result::Result<bool, Stop> {
    let whole = conn.query_row(
        "SELECT count(*), sum(length(c0)) FROM damaged.attachment_text_fts_content",
        [],
        |_| Ok(()),
    );
    match whole {
        Ok(()) => {
            reading(
                Some("attachment_text_fts"),
                conn.execute(
                    "INSERT INTO attachment_text_fts(rowid, content)
                     SELECT id, c0 FROM damaged.attachment_text_fts_content",
                    [],
                ),
            )?;
            Ok(true)
        }
        Err(error) if says_damaged(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Bring the new file at `building` to this app's schema, as the store's own
/// opening would have brought the damaged one, fill the search tables that
/// are made from its tables, and check it. The statements that fill them are
/// this app's, and fit no older schema.
fn finish(
    building: &Path,
    kind: StoreKind,
    migrate: Migrate,
    progress: &Progress,
    shares: Shares,
) -> std::result::Result<(), Stop> {
    progress.set(shares.copying);
    // The file that was filled, or none: one that is gone by now is not
    // made again with nothing in it.
    let mut conn = open_existing(building, kind)?;
    // Nor does this connection wait for the disk: the file is synced when
    // it is whole.
    conn.pragma_update(None, "synchronous", "OFF")?;
    migrate(&mut conn)?;
    fill_search_tables(&conn, kind, &|filled| {
        progress.set(shares.copying + shares.searching * filled);
    })?;
    progress.set(shares.copying + shares.searching);
    close_whole(conn, building, kind)
}

/// Fill the search tables of a store of `kind` that are made from its
/// tables. `filled` is told how much of the one that takes long is filled,
/// from 0 to 1.
pub(super) fn fill_search_tables(
    conn: &Connection,
    kind: StoreKind,
    filled: &dyn Fn(f32),
) -> std::result::Result<(), Stop> {
    let searched: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'virtual'")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for name in &searched {
        if held_by(kind, name)? == Held::FromTables {
            fill_search_table(conn, name, filled)?;
        }
    }
    Ok(())
}

/// Check the new file at `building` and close it with all of it in the file
/// itself.
pub(super) fn close_whole(
    conn: Connection,
    building: &Path,
    kind: StoreKind,
) -> std::result::Result<(), Stop> {
    let said: String = conn.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    if said != "ok" {
        return Err(CoreError::Other(format!(
            "the new file of the {kind} store did not pass its check: {said}"
        ))
        .into());
    }
    // The file gets the store's name by itself: all of it is in it by then,
    // and nothing in a log beside it.
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    conn.close().map_err(|(_, error)| error)?;
    let log = beside(building, "-wal");
    if busy != 0 || std::fs::metadata(&log).is_ok_and(|log| log.len() > 0) {
        return Err(CoreError::Other(format!(
            "the new file of the {kind} store did not take in its log"
        ))
        .into());
    }
    Ok(())
}

/// Fill the search table `name` from the tables it is made from, whatever a
/// migration left in it. `filled` is told how much of the one that takes
/// long is filled, from 0 to 1.
fn fill_search_table(
    conn: &Connection,
    name: &str,
    filled: &dyn Fn(f32),
) -> std::result::Result<(), Stop> {
    match name {
        "messages_fts" => {
            conn.execute(
                "INSERT INTO messages_fts(messages_fts) VALUES('delete-all')",
                [],
            )?;
            let messages: i64 =
                conn.query_row("SELECT count(*) FROM messages", [], |row| row.get(0))?;
            let mut upto = conn.prepare(
                "SELECT max(id) FROM (SELECT id FROM messages WHERE id > ?1 ORDER BY id LIMIT ?2)",
            )?;
            let mut index = conn.prepare(repo::search::INDEX_MESSAGES_UP_TO)?;
            let (mut after, mut indexed) = (i64::MIN, 0usize);
            while let Some(last) = upto.query_row([after, MESSAGES_AT_ONCE], |row| {
                row.get::<_, Option<i64>>(0)
            })? {
                indexed += index.execute([after, last])?;
                after = last;
                filled(indexed as f32 / messages.max(1) as f32);
            }
            // Message numbers start above the lowest there is, and each
            // message has one text at most: the index holds every message.
            if indexed as i64 != messages {
                return Err(CoreError::Other(format!(
                    "the search index took {indexed} of {messages} messages"
                ))
                .into());
            }
        }
        "attachment_files_fts" => {
            conn.execute("DELETE FROM attachment_files_fts", [])?;
            conn.execute(ATTACHMENT_FILE_ROWS, [])?;
        }
        "nodes_fts" => {
            conn.execute("DELETE FROM nodes_fts", [])?;
            conn.execute(NODE_ROWS, [])?;
        }
        _ => {
            return Err(
                CoreError::Other(format!("nothing fills the search table {name} again")).into(),
            );
        }
    }
    Ok(())
}

/// The damaged file's indexes, views and triggers, in that order and each
/// kind in the order it was made. An index SQLite made by itself came with
/// its table.
fn other_objects(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare(
        "SELECT name, sql FROM damaged.sqlite_schema
         WHERE type IN ('index', 'view', 'trigger') AND sql IS NOT NULL
         ORDER BY CASE type WHEN 'index' THEN 0 WHEN 'view' THEN 1 ELSE 2 END, rowid",
    )?
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

fn has_table(conn: &Connection, schema: &str, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {schema}.sqlite_schema WHERE name = ?1)"),
        [name],
        |row| row.get(0),
    )
}

/// Whether every row of a table SQLite keeps for itself can be read.
fn reads_whole(conn: &Connection, probe: &str) -> std::result::Result<bool, Stop> {
    match conn.query_row(probe, [], |_| Ok(())) {
        Ok(()) => Ok(true),
        Err(error) if says_damaged(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Tables that number their rows without ever giving a number twice keep
/// the last number they gave. Without it the highest number among the
/// copied rows stands in.
fn keep_sequences(conn: &Connection) -> std::result::Result<(), Stop> {
    if !reading(None, has_table(conn, "damaged", "sqlite_sequence"))?
        || !has_table(conn, "main", "sqlite_sequence")?
    {
        return Ok(());
    }
    if reads_whole(
        conn,
        "SELECT count(*), sum(length(name)), sum(seq) FROM damaged.sqlite_sequence",
    )? {
        conn.execute_batch(
            "DELETE FROM main.sqlite_sequence;
             INSERT INTO main.sqlite_sequence SELECT * FROM damaged.sqlite_sequence;",
        )?;
    }
    Ok(())
}

/// The planner's statistics come along, so that the rebuilt store plans its
/// queries as the damaged one did. Without them the store takes its own
/// when it opens.
fn keep_statistics(conn: &Connection) -> std::result::Result<(), Stop> {
    if !reading(None, has_table(conn, "damaged", "sqlite_stat1"))? {
        return Ok(());
    }
    if reads_whole(
        conn,
        "SELECT count(*), sum(length(tbl)), sum(length(idx)), sum(length(stat))
         FROM damaged.sqlite_stat1",
    )? {
        // Analyzing the schema table alone makes the statistics table and
        // reads no other.
        conn.execute_batch(
            "ANALYZE main.sqlite_schema;
             DELETE FROM main.sqlite_stat1;
             INSERT INTO main.sqlite_stat1 SELECT * FROM damaged.sqlite_stat1;",
        )?;
    }
    Ok(())
}

/// Another program can hold a file for a moment, as a virus scanner does
/// ([`patiently`]). Windows alone has files held that way.
pub(crate) const OTHERS_HOLD_FILES: bool = cfg!(windows);
/// How often such a file is tried again, and how long apart.
pub(crate) const TRIES_FOR_OTHERS: u32 = 10;
pub(crate) const BETWEEN_TRIES: Duration = Duration::from_millis(100);

/// A file some other program may hold for a moment on Windows, a virus
/// scanner above all, lets go of it a little later.
fn patiently<T>(mut what: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut tries = 0;
    loop {
        match what() {
            Err(error) if OTHERS_HOLD_FILES && tries < TRIES_FOR_OTHERS => {
                tries += 1;
                tracing::debug!(%error, "trying a store file again");
                std::thread::sleep(BETWEEN_TRIES);
            }
            result => return result,
        }
    }
}

pub(crate) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    patiently(|| std::fs::rename(from, to))
}

/// Give the whole new file at `building` the name of the store at `path`,
/// and keep the damaged one. Returns where it is kept.
///
/// The swap is the one rename that takes the store's name from the damaged
/// file. Nothing of the store has moved before it, so a swap that stops
/// short of it, like an app that stops there, leaves the store as it was.
/// After it the new file is the store. It takes the name here, or as the
/// store opens next where it cannot yet or the app stops in between
/// ([`finish_swap`]). A new file that another program takes away before it
/// has the name leaves the store as it was too: the damaged file has the
/// name again, here or as the store opens next.
///
/// The damaged file waits under a name of its own meanwhile ([`LEAVING`]),
/// and has the name it is kept under only once the new file has the
/// store's. So a file under that name is of a swap that ended, and is never
/// taken for a store that still waits for its file.
pub(super) fn swap(path: &Path, building: &Path) -> Result<PathBuf> {
    let kept = make_way(path, building)?;
    take_the_name(path)?;
    Ok(kept)
}

/// The first half of a [`swap`]: the new file waits for the store's name,
/// and the damaged file gave it up. Returns where that one is kept once the
/// swap is done.
fn make_way(path: &Path, building: &Path) -> Result<PathBuf> {
    let rebuilt = beside(path, REBUILT);
    let kept = beside(path, DAMAGED);
    // A damaged file that an earlier swap could not give the name it is
    // kept under makes way for this one first: beside the new file it would
    // say that this swap is under way before it is.
    remove_database(&beside(path, LEAVING))?;
    rename(building, &rebuilt)?;
    if let Err(error) = leave_the_name(path, &kept) {
        match path.try_exists() {
            // The store has its file, and nothing of it has moved.
            Ok(true) => {
                let _ = std::fs::remove_file(&rebuilt);
                return Err(error.into());
            }
            // A rename can be done and say it was not, on a network drive.
            // The store's name is free, so the swap is past going back.
            Ok(false) => tracing::warn!(%error, "a damaged store's rename ended unclear"),
            // Nothing says which. The new file stays, and the store's next
            // opening takes it or clears it away.
            Err(_) => return Err(error.into()),
        }
    }
    Ok(kept)
}

/// The second half of a [`swap`]: the new file takes the store's name, and
/// the damaged one the name it is kept under. One that cannot take its name
/// yet waits for the store's next opening, and the swap is done all the
/// same. A new file that is gone leaves the damaged file the store again,
/// and the swap failed.
fn take_the_name(path: &Path) -> Result<()> {
    match settle_swap(path) {
        Ok(false) => Ok(()),
        Ok(true) => Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the new database file was taken away before it had the database's name",
        ))),
        Err(error) => match beside(path, REBUILT).try_exists() {
            Ok(true) => {
                tracing::warn!(%error, "a rebuilt store waits for its name");
                Ok(())
            }
            // The damaged file waits for the name instead, or nothing says
            // which of them does. The store's next opening sees to it.
            _ => Err(error.into()),
        },
    }
}

/// Take the store's name from the damaged file at `path`, which is kept
/// at `kept` once the new file has the name.
fn leave_the_name(path: &Path, kept: &Path) -> std::io::Result<()> {
    // The time the file is kept counts from now, whenever it was last
    // written. It has that time before it has the name it is kept under, so
    // that no file under that name is older than it has been kept. A file
    // that takes no time keeps the one it has, and counts as kept from when
    // it was last written: the store gets its new file all the same.
    if let Err(error) = patiently(|| written_now(path)) {
        tracing::warn!(%error, "a damaged store's file is kept from when it was last written");
    }
    // What the earlier swap kept of its damaged file's log goes before the
    // rename. This file's log is kept under the same names from then on,
    // and what is found under them is taken for this file's.
    for companion in SQLITE_COMPANIONS {
        remove_if_there(&beside(kept, companion))?;
    }
    rename(path, &beside(path, LEAVING))
}

/// Mark the file at `path` as written now.
fn written_now(path: &Path) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    // Both of a file's times set to now take leave to write it and no more.
    // A time of the caller's choosing takes owning the file as well
    // (utimensat(2)), which a profile brought over from another user does
    // not give.
    #[cfg(rename_noreplace)]
    {
        let now = rustix::fs::Timespec {
            tv_sec: 0,
            tv_nsec: rustix::fs::UTIME_NOW,
        };
        rustix::fs::futimens(
            &file,
            &rustix::fs::Timestamps {
                last_access: now,
                last_modification: now,
            },
        )?;
        Ok(())
    }
    #[cfg(not(rename_noreplace))]
    file.set_modified(std::time::SystemTime::now())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::{Db, testutil};
    use rusqlite::params;
    use std::time::SystemTime;

    pub(crate) const PAGE: u64 = 4096;

    /// Where the rebuilt file of the store at `path` waits for its name.
    pub(crate) fn rebuilt(path: &Path) -> PathBuf {
        beside(path, REBUILT)
    }

    /// [`super::rebuild`] that nobody watches.
    fn rebuild(path: &Path, kind: StoreKind) -> Result<Rebuild> {
        super::rebuild(path, kind, &Progress::default())
    }

    /// A mail store at the newest schema with rows in every kind of tree:
    /// tables that reach over many pages, rows too long for one page, a
    /// table that is its own key, the three search tables, and statistics.
    pub(crate) fn mail_store(directory: &Path) -> PathBuf {
        let path = directory.join("flectar-mail.db");
        crate::db::prepare_store(&path, StoreKind::Mail, migrations::run).unwrap();
        let conn = crate::db::open_connection(&path, StoreKind::Mail).unwrap();
        testutil::seed_account(&conn);
        for n in 0..240 {
            let (_, message) = testutil::seed_message(
                &conn,
                &format!("sender{n}@example.test"),
                &format!("Quarterly report {n}"),
                false,
            );
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body, html_body) VALUES (?1, ?2, ?3)",
                params![
                    message,
                    format!("budget{n} {}", "planning notes ".repeat(120)),
                    format!("<p>{}</p>", "roadmap ".repeat(900)),
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO message_refs (message_id, ref_message_id) VALUES (?1, ?2)",
                params![
                    message,
                    format!("<parent-{n}-{}@example.test>", "x".repeat(60))
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO attachments (message_id, filename, mime_type, size)
                 VALUES (?1, ?2, 'text/plain', 10)",
                params![message, format!("invoice-{n}.txt")],
            )
            .unwrap();
            let attachment = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO attachment_text_fts(rowid, content) VALUES (?1, ?2)",
                params![
                    attachment,
                    format!("ledger{n} {}", "total due ".repeat(200))
                ],
            )
            .unwrap();
            if n % 60 == 0 {
                // A file that holds a message, read: its message's search
                // row has that message's text.
                conn.execute(
                    "UPDATE attachments SET unpacked = 1 WHERE id = ?1",
                    [attachment],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO attachment_messages (attachment_id, message, text)
                     VALUES (?1, '{}', ?2)",
                    params![attachment, format!("heldnote{n} minutes of the meeting")],
                )
                .unwrap();
            }
            repo::search::index_message(&conn, message).unwrap();
        }
        // A row without a number of its own column, and a counter that is
        // ahead of its rows.
        conn.execute_batch(
            "INSERT INTO app_settings (rowid, key, value) VALUES (41, 'probe', '1');
             ANALYZE;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
        drop(conn);
        path
    }

    pub(crate) fn plain(path: &Path) -> Connection {
        Connection::open(path).unwrap()
    }

    /// The pages of one tree that are of `kind`: `leaf`, `internal` or
    /// `overflow`.
    pub(crate) fn pages(path: &Path, tree: &str, kind: &str) -> Vec<u64> {
        plain(path)
            .prepare("SELECT pageno FROM dbstat WHERE name = ?1 AND pagetype = ?2 ORDER BY pageno")
            .unwrap()
            .query_map([tree, kind], |row| Ok(row.get::<_, i64>(0)? as u64))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    pub(crate) fn root(path: &Path, tree: &str) -> u64 {
        plain(path)
            .query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
                [tree],
                |row| row.get::<_, i64>(0),
            )
            .unwrap() as u64
    }

    /// Write over one page of the file, as a disk that lost it would.
    pub(crate) fn lose(path: &Path, page: u64) {
        use std::io::{Seek, SeekFrom, Write};
        for companion in SQLITE_COMPANIONS {
            assert!(
                std::fs::metadata(beside(path, companion)).map_or(true, |file| file.len() == 0),
                "the store has a log or a journal"
            );
        }
        let mut file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start((page - 1) * PAGE)).unwrap();
        file.write_all(&[0xA5; PAGE as usize]).unwrap();
    }

    pub(crate) fn middle(pages: &[u64]) -> u64 {
        assert!(!pages.is_empty(), "the tree has no such page");
        pages[pages.len() / 2]
    }

    /// What differs between the stores at `one` and `other`: the rows of
    /// each table with their numbers, every term of the search tables with
    /// its place, the schema, the statistics and the version. Empty when
    /// they hold the same.
    fn differences(one: &Path, other: &Path) -> Vec<String> {
        let conn = plain(one);
        conn.execute("ATTACH DATABASE ?1 AS other", [other.to_str().unwrap()])
            .unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        let unlike = |left: &str, right: &str| -> i64 {
            count(&format!(
                "SELECT (SELECT count(*) FROM ({left} EXCEPT {right}))
                      + (SELECT count(*) FROM ({right} EXCEPT {left}))"
            ))
        };
        let mut differ = Vec::new();
        let tables: Vec<(String, bool)> = conn
            .prepare(
                "SELECT name, wr FROM pragma_table_list
                 WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(tables.len() > 40, "the store has its tables");
        for (table, without_rowid) in tables {
            let rows = if without_rowid { "*" } else { "rowid, *" };
            let table = quoted(&table);
            if unlike(
                &format!("SELECT {rows} FROM main.{table}"),
                &format!("SELECT {rows} FROM other.{table}"),
            ) != 0
            {
                differ.push(format!("table {table}"));
            }
        }
        for (n, search) in [
            "messages_fts",
            "attachment_files_fts",
            "attachment_text_fts",
        ]
        .into_iter()
        .enumerate()
        {
            conn.execute_batch(&format!(
                "CREATE VIRTUAL TABLE temp.one{n} USING fts5vocab(main, {search}, 'instance');
                 CREATE VIRTUAL TABLE temp.other{n} USING fts5vocab(other, {search}, 'instance');"
            ))
            .unwrap();
            if unlike(
                &format!("SELECT * FROM temp.one{n}"),
                &format!("SELECT * FROM temp.other{n}"),
            ) != 0
            {
                differ.push(format!("search table {search}"));
            }
        }
        let schema = "SELECT type, name, tbl_name, sql FROM {}.sqlite_schema WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\'";
        if unlike(
            &schema.replace("{}", "main"),
            &schema.replace("{}", "other"),
        ) != 0
        {
            differ.push("schema".into());
        }
        for kept in ["sqlite_stat1", "sqlite_sequence"] {
            // A store that took no statistics has no table for them.
            let has = |schema: &str| has_table(&conn, schema, kept).unwrap();
            let differs = match (has("main"), has("other")) {
                (true, true) => {
                    unlike(
                        &format!("SELECT * FROM main.{kept}"),
                        &format!("SELECT * FROM other.{kept}"),
                    ) != 0
                }
                (one, other) => one != other,
            };
            if differs {
                differ.push(kept.into());
            }
        }
        for setting in ["user_version", "application_id", "page_size", "auto_vacuum"] {
            if count(&format!("PRAGMA main.{setting}")) != count(&format!("PRAGMA other.{setting}"))
            {
                differ.push(setting.into());
            }
        }
        differ
    }

    /// A store, a copy of it from before any damage, and where they are.
    pub(crate) struct Fixture {
        _directory: tempfile::TempDir,
        pub(crate) store: PathBuf,
        pub(crate) sound: PathBuf,
    }

    pub(crate) fn fixture() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let store = mail_store(directory.path());
        let sound = directory.path().join("sound.db");
        std::fs::copy(&store, &sound).unwrap();
        Fixture {
            _directory: directory,
            store,
            sound,
        }
    }

    fn whole(outcome: Rebuild) -> Rebuilt {
        match outcome {
            Rebuild::Whole(rebuilt) => rebuilt,
            other => panic!("not rebuilt: {other:?}"),
        }
    }

    pub(crate) fn files_beside(store: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(store.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "sound.db")
            .collect();
        names.sort();
        names
    }

    /// The files of a swap that are there, each with what it holds.
    fn held_beside(store: &Path) -> Vec<(String, String)> {
        files_beside(store)
            .into_iter()
            .filter(|name| store.parent().unwrap().join(name).is_file())
            .map(|name| {
                let held = std::fs::read_to_string(store.parent().unwrap().join(&name)).unwrap();
                (name, held)
            })
            .collect()
    }

    fn held(names: &[(&str, &str)]) -> Vec<(String, String)> {
        names
            .iter()
            .map(|(name, held)| ((*name).to_owned(), (*held).to_owned()))
            .collect()
    }

    #[test]
    fn a_swap_takes_the_damaged_files_log_along_and_what_was_kept_before_makes_way() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("store.db");
        let building = beside(&store, BUILDING);
        for (name, holds) in [
            ("store.db", "damaged"),
            ("store.db-wal", "its log"),
            ("store.db.rebuilding", "new"),
            // What an earlier rebuild kept.
            ("store.db.damaged", "earlier"),
            ("store.db.damaged-shm", "of the earlier one"),
        ] {
            std::fs::write(directory.path().join(name), holds).unwrap();
        }
        let kept = swap(&store, &building).unwrap();
        assert_eq!(kept, beside(&store, DAMAGED));
        assert_eq!(
            held_beside(&store),
            held(&[
                ("store.db", "new"),
                ("store.db.damaged", "damaged"),
                ("store.db.damaged-wal", "its log"),
            ])
        );
    }

    /// A folder that holds something, under a name a swap's file is to
    /// take. Nothing takes the name of one.
    fn in_the_way(name: &Path) {
        std::fs::create_dir(name).unwrap();
        std::fs::write(name.join("held"), "held").unwrap();
    }

    #[test]
    fn a_swap_that_cannot_take_the_name_from_the_damaged_file_leaves_the_store_as_it_was() {
        let begun = || {
            let directory = tempfile::tempdir().unwrap();
            for (name, holds) in [
                ("store.db", "damaged"),
                ("store.db-wal", "its log"),
                ("store.db.rebuilding", "new"),
            ] {
                std::fs::write(directory.path().join(name), holds).unwrap();
            }
            let store = directory.path().join("store.db");
            (directory, store)
        };
        let as_it_was = [("store.db", "damaged"), ("store.db-wal", "its log")];

        // What an earlier swap kept of its file's log does not go: the log
        // is beside the store as before, and the new file is gone.
        let (_directory, store) = begun();
        let earlier = beside(&beside(&store, DAMAGED), "-wal");
        in_the_way(&earlier);
        assert!(swap(&store, &beside(&store, BUILDING)).is_err());
        assert_eq!(held_beside(&store), held(&as_it_was));
        assert!(earlier.join("held").exists());

        // The name the damaged file waits under is taken: the swap stops
        // before anything has moved, and its caller clears the new file away.
        let (_directory, store) = begun();
        let leaving = beside(&store, LEAVING);
        in_the_way(&leaving);
        assert!(swap(&store, &beside(&store, BUILDING)).is_err());
        assert_eq!(
            held_beside(&store),
            held(&[as_it_was[0], as_it_was[1], ("store.db.rebuilding", "new")])
        );
        assert!(leaving.join("held").exists());
    }

    #[test]
    fn a_damaged_file_that_cannot_take_the_name_it_is_kept_under_yet_takes_it_later() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("store.db");
        let building = beside(&store, BUILDING);
        for (name, holds) in [
            ("store.db", "damaged"),
            ("store.db-wal", "its log"),
            ("store.db.rebuilding", "new"),
        ] {
            std::fs::write(directory.path().join(name), holds).unwrap();
        }
        let kept = beside(&store, DAMAGED);
        in_the_way(&kept);

        // The store has its new file all the same, and the swap is done.
        assert_eq!(swap(&store, &building).unwrap(), kept);
        let waits = [
            ("store.db", "new"),
            ("store.db.damaged-wal", "its log"),
            ("store.db.leaving", "damaged"),
        ];
        assert_eq!(held_beside(&store), held(&waits));
        // Every opening of the store tries again, and the store is its new
        // file meanwhile.
        finish_swap(&store).unwrap();
        assert_eq!(held_beside(&store), held(&waits));

        // A store that is rebuilt again meanwhile keeps the file of that
        // swap, and the one that waited makes way for it.
        std::fs::write(&building, "newer").unwrap();
        swap(&store, &building).unwrap();
        let waits = [("store.db", "newer"), ("store.db.leaving", "new")];
        assert_eq!(held_beside(&store), held(&waits));

        std::fs::remove_dir_all(&kept).unwrap();
        finish_swap(&store).unwrap();
        assert_eq!(
            held_beside(&store),
            held(&[("store.db", "newer"), ("store.db.damaged", "new")])
        );
        // What removes the damaged files takes one that waits as well.
        std::fs::write(beside(&store, LEAVING), "waits").unwrap();
        forget_damaged(&store).unwrap();
        assert_eq!(held_beside(&store), held(&[("store.db", "newer")]));
    }

    #[test]
    fn an_app_that_stops_in_a_swap_finds_the_log_with_the_file_it_is_of() {
        let begun = |files: &[(&str, &str)]| {
            let directory = tempfile::tempdir().unwrap();
            for (name, holds) in files {
                std::fs::write(directory.path().join(name), holds).unwrap();
            }
            let store = directory.path().join("store.db");
            (directory, store)
        };
        // Before the damaged file gave the store's name up: nothing of the
        // store has moved, and what was built beside it goes.
        let (_directory, store) = begun(&[
            ("store.db", "damaged"),
            ("store.db-wal", "its log"),
            ("store.db.rebuilt", "new"),
        ]);
        tidy(&store).unwrap();
        assert_eq!(
            held_beside(&store),
            held(&[("store.db", "damaged"), ("store.db-wal", "its log")])
        );

        // After it: the log goes where the damaged file is kept, and only
        // then does the new file take the name. The damaged file takes the
        // name it is kept under last, in the place of an earlier one.
        let (_directory, store) = begun(&[
            ("store.db.leaving", "damaged"),
            ("store.db-wal", "its log"),
            ("store.db.rebuilt", "new"),
            ("store.db.damaged", "earlier"),
        ]);
        finish_swap(&store).unwrap();
        let swapped = [
            ("store.db", "new"),
            ("store.db.damaged", "damaged"),
            ("store.db.damaged-wal", "its log"),
        ];
        assert_eq!(held_beside(&store), held(&swapped));

        // After the new file had the name: only the damaged file's own name
        // is left to give.
        let (_directory, store) = begun(&[
            ("store.db", "new"),
            ("store.db.leaving", "damaged"),
            ("store.db.damaged-wal", "its log"),
            ("store.db.damaged", "earlier"),
        ]);
        finish_swap(&store).unwrap();
        assert_eq!(held_beside(&store), held(&swapped));

        // A file that took the store's name in the middle of a swap is not
        // the store: the new file is.
        let (_directory, store) = begun(&[
            ("store.db", "somebody else's"),
            ("store.db.leaving", "damaged"),
            ("store.db.rebuilt", "new"),
        ]);
        finish_swap(&store).unwrap();
        assert_eq!(held_beside(&store), held(&swapped[..2]));

        let (_directory, store) = begun(&swapped);
        // A log the store has from then on is its own.
        std::fs::write(beside(&store, "-wal"), "the new store's").unwrap();
        tidy(&store).unwrap();
        assert_eq!(
            held_beside(&store),
            held(&[
                swapped[0],
                ("store.db-wal", "the new store's"),
                swapped[1],
                swapped[2],
            ])
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_damaged_file_that_takes_no_time_is_kept_all_the_same() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("store.db");
        let building = beside(&store, BUILDING);
        std::fs::write(&store, "damaged").unwrap();
        std::fs::write(&building, "new").unwrap();
        std::fs::set_permissions(&store, std::fs::Permissions::from_mode(0o444)).unwrap();
        // Whoever may write every file may write this one too.
        if written_now(&store).is_ok() {
            return;
        }
        swap(&store, &building).unwrap();
        assert_eq!(
            held_beside(&store),
            held(&[("store.db", "new"), ("store.db.damaged", "damaged")])
        );
    }

    #[test]
    fn a_new_file_that_is_taken_away_leaves_the_store_as_it_was() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("store.db");
        let building = beside(&store, BUILDING);
        let rebuilt = beside(&store, REBUILT);
        std::fs::write(&store, "damaged").unwrap();
        std::fs::write(beside(&store, "-wal"), "its log").unwrap();
        std::fs::write(&building, "new").unwrap();
        let as_it_was = held(&[("store.db", "damaged"), ("store.db-wal", "its log")]);

        // Another program takes the new file away between the two renames:
        // the swap failed, and the damaged file is the store again.
        let kept = make_way(&store, &building).unwrap();
        assert!(beside(&store, LEAVING).exists() && rebuilt.exists());
        assert!(!store.exists() && !kept.exists());
        std::fs::remove_file(&rebuilt).unwrap();
        let failed = take_the_name(&store).unwrap_err();
        assert!(matches!(failed, CoreError::Io(_)), "{failed}");
        assert_eq!(held_beside(&store), as_it_was);

        // So does one that went after the damaged file's log had moved to
        // where that file is kept.
        std::fs::write(&building, "new").unwrap();
        let kept = make_way(&store, &building).unwrap();
        std::fs::rename(beside(&store, "-wal"), beside(&kept, "-wal")).unwrap();
        std::fs::remove_file(&rebuilt).unwrap();
        take_the_name(&store).unwrap_err();
        assert_eq!(held_beside(&store), as_it_was);

        // One that waited for the name, and was taken away while it did,
        // leaves the same to the store's next opening.
        std::fs::write(&building, "new").unwrap();
        make_way(&store, &building).unwrap();
        std::fs::remove_file(&rebuilt).unwrap();
        tidy(&store).unwrap();
        assert_eq!(held_beside(&store), as_it_was);
        // Nothing is left to do then, and a store that has its file keeps
        // it whatever is kept beside it.
        std::fs::write(beside(&store, DAMAGED), "earlier").unwrap();
        assert!(!settle_swap(&store).unwrap());
        assert_eq!(
            held_beside(&store),
            held(&[
                ("store.db", "damaged"),
                ("store.db-wal", "its log"),
                ("store.db.damaged", "earlier"),
            ])
        );
    }

    #[test]
    fn no_opening_makes_an_empty_store_where_the_new_file_is_gone() {
        let directory = tempfile::tempdir().unwrap();
        let store = mail_store(directory.path());
        let building = beside(&store, BUILDING);
        std::fs::write(&building, "new").unwrap();
        make_way(&store, &building).unwrap();
        std::fs::remove_file(beside(&store, REBUILT)).unwrap();
        assert!(!store.exists());

        // The store that opens is the one that was there, with its rows.
        let conn = crate::db::open_connection(&store, StoreKind::Mail).unwrap();
        let messages: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(messages, 240);
        assert!(!beside(&store, LEAVING).exists() && !beside(&store, DAMAGED).exists());

        // A store that was never there is made as before.
        let fresh = directory.path().join("fresh.db");
        crate::db::open_connection(&fresh, StoreKind::Mail).unwrap();
        assert!(fresh.exists());
    }

    #[test]
    fn a_damaged_file_that_is_kept_never_becomes_the_store_again() {
        let directory = tempfile::tempdir().unwrap();
        let store = mail_store(directory.path());
        let building = beside(&store, BUILDING);
        std::fs::write(&building, "new").unwrap();
        let kept = swap(&store, &building).unwrap();
        let damaged = std::fs::read(&kept).unwrap();
        // The swap ended, and the store's file goes missing after it: a
        // scanner took it, or the user did. What the app has done since the
        // swap is not in the kept file, so the store that opens is a new one.
        std::fs::remove_file(&store).unwrap();
        assert!(!settle_swap(&store).unwrap());
        assert!(!store.exists());
        crate::db::prepare_store(&store, StoreKind::Mail, migrations::run).unwrap();
        let messages: i64 = crate::db::open_connection(&store, StoreKind::Mail)
            .unwrap()
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(messages, 0);
        tidy(&store).unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), damaged);
    }

    #[test]
    fn the_days_a_damaged_file_still_stays_are_counted_as_its_time_is() {
        let directory = tempfile::tempdir().unwrap();
        let kept = directory.path().join("store.db.damaged");
        assert_eq!(days_left(&kept), None);
        let file = std::fs::File::create(&kept).unwrap();
        assert_eq!(days_left(&kept), Some(DAMAGED_FILE_KEPT_DAYS));
        // The day that has begun counts.
        let day = Duration::from_secs(24 * 60 * 60);
        file.set_modified(SystemTime::now() - day * 4 - day / 2)
            .unwrap();
        assert_eq!(days_left(&kept), Some(DAMAGED_FILE_KEPT_DAYS - 4));
        file.set_modified(SystemTime::now() - (DAMAGED_FILE_KEPT - day / 2))
            .unwrap();
        assert_eq!(days_left(&kept), Some(1));
        // Its time is over, and the next launch removes it.
        file.set_modified(SystemTime::now() - (DAMAGED_FILE_KEPT + day))
            .unwrap();
        assert_eq!(days_left(&kept), None);
        // A clock that was ahead leaves it all of its time.
        file.set_modified(SystemTime::now() + day).unwrap();
        assert_eq!(days_left(&kept), Some(DAMAGED_FILE_KEPT_DAYS));
    }

    #[test]
    fn a_damaged_file_is_kept_from_its_swap_on_whenever_it_was_last_written() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("store.db");
        let building = beside(&store, BUILDING);
        std::fs::write(&store, "damaged").unwrap();
        std::fs::write(&building, "new").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&store)
            .unwrap()
            .set_modified(SystemTime::now() - DAMAGED_FILE_KEPT * 2)
            .unwrap();
        let kept = swap(&store, &building).unwrap();
        // The next opening of the store.
        tidy(&store).unwrap();
        assert_eq!(
            held_beside(&store),
            held(&[("store.db", "new"), ("store.db.damaged", "damaged")])
        );
        let kept_for = std::fs::metadata(&kept)
            .and_then(|file| file.modified())
            .unwrap()
            .elapsed()
            .unwrap();
        assert!(kept_for < Duration::from_secs(60), "kept for {kept_for:?}");
    }

    #[test]
    fn a_store_with_nothing_wrong_is_rebuilt_the_same() {
        let fixture = fixture();
        let rebuilt = whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        assert!(rebuilt.tables > 40);
        assert!(rebuilt.rows > 1_000);
        assert!(!rebuilt.attachment_text_lost);
        assert_eq!(
            differences(&fixture.sound, &fixture.store),
            Vec::<String>::new()
        );
        // Each search table holds terms to compare.
        assert_eq!(found(&fixture.store, "messages_fts", "quarterly"), 240);
        assert_eq!(found(&fixture.store, "messages_fts", "heldnote60"), 1);
        assert_eq!(
            found(&fixture.store, "attachment_files_fts", "invoice"),
            240
        );
        assert_eq!(found(&fixture.store, "attachment_text_fts", "ledger7"), 1);
        // The damaged file is kept whole by itself, and nothing else is left.
        assert_eq!(rebuilt.damaged_file, beside(&fixture.store, DAMAGED));
        assert_eq!(
            files_beside(&fixture.store),
            ["flectar-mail.db", "flectar-mail.db.damaged"]
        );
        assert_eq!(
            std::fs::read(&rebuilt.damaged_file).unwrap(),
            std::fs::read(&fixture.sound).unwrap()
        );
        // The app opens it as any store, and it is a store the app can write.
        let conn = crate::db::open_connection(&fixture.store, StoreKind::Mail).unwrap();
        let (_, message) = testutil::seed_message(&conn, "new@example.test", "Later", false);
        repo::search::index_message(&conn, message).unwrap();
        let found: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'budget7 OR later'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, 2);
    }

    #[test]
    fn damage_in_an_index_loses_nothing() {
        for lost in ["root", "leaf"] {
            let fixture = fixture();
            let index = "idx_messages_thread";
            let page = match lost {
                "root" => root(&fixture.store, index),
                _ => middle(&pages(&fixture.store, index, "leaf")),
            };
            lose(&fixture.store, page);
            whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
            assert_eq!(
                differences(&fixture.sound, &fixture.store),
                Vec::<String>::new(),
                "{lost}"
            );
        }
    }

    #[test]
    fn damage_in_the_search_index_loses_nothing() {
        for tree in [
            "messages_fts_data",
            "messages_fts_idx",
            "messages_fts_docsize",
            "messages_fts_config",
            "attachment_files_fts_data",
            "attachment_files_fts_content",
            "attachment_text_fts_data",
        ] {
            let fixture = fixture();
            lose(&fixture.store, root(&fixture.store, tree));
            let rebuilt = whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
            assert!(!rebuilt.attachment_text_lost, "{tree}");
            assert_eq!(
                differences(&fixture.sound, &fixture.store),
                Vec::<String>::new(),
                "{tree}"
            );
        }
    }

    #[test]
    fn attachment_text_that_cannot_be_read_is_left_to_be_taken_again() {
        let fixture = fixture();
        lose(
            &fixture.store,
            middle(&pages(
                &fixture.store,
                "attachment_text_fts_content",
                "leaf",
            )),
        );
        let rebuilt = whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        assert!(rebuilt.attachment_text_lost);
        let conn = plain(&fixture.store);
        let texts: i64 = conn
            .query_row("SELECT count(*) FROM attachment_text_fts", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(texts, 0);
        // Everything else is as it was.
        drop(conn);
        std::fs::copy(&fixture.sound, fixture.sound.with_extension("emptied")).unwrap();
        let emptied = fixture.sound.with_extension("emptied");
        plain(&emptied)
            .execute_batch("DELETE FROM attachment_text_fts; PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        let differ = differences(&emptied, &fixture.store);
        assert!(
            differ
                .iter()
                .all(|what| what == "search table attachment_text_fts"),
            "{differ:?}"
        );
    }

    #[test]
    fn statistics_and_counters_that_cannot_be_read_are_done_without() {
        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "sqlite_stat1"));
        lose(&fixture.store, root(&fixture.store, "sqlite_sequence"));
        whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        let differ = differences(&fixture.sound, &fixture.store);
        assert!(
            differ
                .iter()
                .all(|what| what == "sqlite_stat1" || what == "sqlite_sequence"),
            "{differ:?}"
        );
        // The store takes its statistics again as it opens.
        crate::db::prepare_store(&fixture.store, StoreKind::Mail, migrations::run).unwrap();
        let taken: i64 = plain(&fixture.store)
            .query_row("SELECT count(*) FROM sqlite_stat1", [], |row| row.get(0))
            .unwrap();
        assert!(taken > 0);
    }

    #[test]
    fn a_table_that_cannot_be_read_whole_leaves_the_store_as_it_is() {
        for (table, kind) in [
            ("message_bodies", "leaf"),
            ("message_bodies", "internal"),
            ("messages", "leaf"),
            ("accounts", "root"),
            ("app_settings", "root"),
        ] {
            let fixture = fixture();
            let page = match kind {
                "root" => root(&fixture.store, table),
                kind => middle(&pages(&fixture.store, table, kind)),
            };
            lose(&fixture.store, page);
            let before = std::fs::read(&fixture.store).unwrap();
            match rebuild(&fixture.store, StoreKind::Mail).unwrap() {
                Rebuild::Unreadable {
                    table: stopped_in,
                    sqlite,
                } => {
                    assert_eq!(stopped_in.as_deref(), Some(table), "{kind}");
                    assert!(sqlite.contains("malformed"), "{sqlite}");
                }
                other => panic!("{table} {kind}: {other:?}"),
            }
            assert_eq!(
                std::fs::read(&fixture.store).unwrap(),
                before,
                "{table} {kind}"
            );
            assert_eq!(
                files_beside(&fixture.store),
                ["flectar-mail.db"],
                "{table} {kind}"
            );
        }
    }

    #[test]
    fn a_table_that_is_its_own_key_is_read_from_its_own_tree() {
        // An index on `message_refs` holds all of its columns, and SQLite
        // would read the rows from there.
        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "message_refs"));
        let outcome = rebuild(&fixture.store, StoreKind::Mail).unwrap();
        assert!(
            matches!(&outcome, Rebuild::Unreadable { table: Some(table), .. } if table == "message_refs"),
            "{outcome:?}"
        );
        // Damage in that index is damage in an index.
        let fixture = self::fixture();
        lose(&fixture.store, root(&fixture.store, "idx_refs_lookup"));
        whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        assert_eq!(
            differences(&fixture.sound, &fixture.store),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_file_that_is_no_store_stays_as_it_is() {
        let fixture = fixture();
        // No database at all.
        std::fs::write(&fixture.store, [0xA5; 8192]).unwrap();
        let outcome = rebuild(&fixture.store, StoreKind::Mail).unwrap();
        assert!(
            matches!(&outcome, Rebuild::Unreadable { table: None, .. }),
            "{outcome:?}"
        );
        assert_eq!(std::fs::read(&fixture.store).unwrap(), [0xA5; 8192]);
        assert_eq!(files_beside(&fixture.store), ["flectar-mail.db"]);
        // A schema that cannot be read.
        let fixture = self::fixture();
        lose(
            &fixture.store,
            middle(&pages(&fixture.store, "sqlite_schema", "leaf")),
        );
        let before = std::fs::read(&fixture.store).unwrap();
        let outcome = rebuild(&fixture.store, StoreKind::Mail).unwrap();
        assert!(
            matches!(&outcome, Rebuild::Unreadable { .. }),
            "{outcome:?}"
        );
        assert_eq!(std::fs::read(&fixture.store).unwrap(), before);
        // No file: nothing is made in its place.
        let nowhere = fixture.store.with_file_name("gone.db");
        assert!(rebuild(&nowhere, StoreKind::Mail).is_err());
        assert!(!nowhere.exists());
    }

    #[test]
    fn what_the_log_holds_is_in_the_rebuilt_store() {
        let fixture = fixture();
        let conn = crate::db::open_connection(&fixture.store, StoreKind::Mail).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        let (_, message) = testutil::seed_message(&conn, "late@example.test", "In the log", false);
        // The app stops without a word: the row is in the log alone.
        let log = std::fs::read(beside(&fixture.store, "-wal")).unwrap();
        assert!(!log.is_empty());
        let in_file_alone = std::fs::read(&fixture.store).unwrap();
        drop(conn);
        std::fs::write(&fixture.store, in_file_alone).unwrap();
        std::fs::write(beside(&fixture.store, "-wal"), log).unwrap();
        let _ = std::fs::remove_file(beside(&fixture.store, "-shm"));

        whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        let subject: String = plain(&fixture.store)
            .query_row(
                "SELECT subject FROM messages WHERE id = ?1",
                [message],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(subject, "In the log");
        assert_eq!(
            files_beside(&fixture.store),
            ["flectar-mail.db", "flectar-mail.db.damaged"]
        );
    }

    #[test]
    fn a_store_somebody_else_has_open_is_not_rebuilt() {
        let fixture = fixture();
        let before = std::fs::read(&fixture.store).unwrap();
        // A connection that only has the store open, and one that reads it.
        for reads in [false, true] {
            let other = if reads {
                crate::db::pinned_reader(&fixture.store).unwrap()
            } else {
                crate::db::open_connection(&fixture.store, StoreKind::Mail).unwrap()
            };
            assert_eq!(
                rebuild(&fixture.store, StoreKind::Mail).unwrap(),
                Rebuild::InUse,
                "reads: {reads}"
            );
            // It still has its store.
            let messages: i64 = other
                .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
                .unwrap();
            assert_eq!(messages, 240);
            drop(other);
            assert_eq!(std::fs::read(&fixture.store).unwrap(), before);
            // A connection that only reads leaves the store's log files
            // behind as it closes. Nothing of the rebuild is left.
            let left: Vec<String> = files_beside(&fixture.store)
                .into_iter()
                .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
                .collect();
            assert_eq!(left, ["flectar-mail.db"], "reads: {reads}");
        }
        // And nobody else opens it while it is rebuilt: see `Db::rebuild`.
        whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
    }

    #[test]
    fn a_rebuild_that_was_cut_short_is_finished_or_undone_by_the_next_opening() {
        // Stopped between the two renames: the new file waits for its name,
        // and the damaged one for the name it is kept under.
        let fixture = fixture();
        std::fs::rename(&fixture.store, beside(&fixture.store, LEAVING)).unwrap();
        std::fs::copy(&fixture.sound, beside(&fixture.store, REBUILT)).unwrap();
        let conn = crate::db::open_connection(&fixture.store, StoreKind::Mail).unwrap();
        let messages: i64 = conn
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(messages, 240);
        drop(conn);
        assert!(!beside(&fixture.store, REBUILT).exists());
        assert!(!beside(&fixture.store, LEAVING).exists());
        assert!(beside(&fixture.store, DAMAGED).exists());

        // Stopped before the first: the store has its file, and what was
        // built beside it goes.
        let fixture = self::fixture();
        std::fs::copy(&fixture.sound, beside(&fixture.store, REBUILT)).unwrap();
        std::fs::write(beside(&fixture.store, BUILDING), b"half").unwrap();
        std::fs::write(
            beside(&beside(&fixture.store, BUILDING), "-journal"),
            b"half",
        )
        .unwrap();
        tidy(&fixture.store).unwrap();
        assert_eq!(files_beside(&fixture.store), ["flectar-mail.db"]);
    }

    #[test]
    fn the_damaged_file_goes_when_it_has_been_kept_long_enough() {
        let fixture = fixture();
        let rebuilt = whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        let kept = std::fs::OpenOptions::new()
            .write(true)
            .open(&rebuilt.damaged_file)
            .unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        kept.set_modified(SystemTime::now() - (DAMAGED_FILE_KEPT - day))
            .unwrap();
        tidy(&fixture.store).unwrap();
        assert!(rebuilt.damaged_file.exists());
        kept.set_modified(SystemTime::now() - (DAMAGED_FILE_KEPT + day))
            .unwrap();
        tidy(&fixture.store).unwrap();
        assert!(!rebuilt.damaged_file.exists());
    }

    #[test]
    fn rows_keep_their_numbers_and_tables_their_counters() {
        let fixture = fixture();
        let conn = plain(&fixture.store);
        conn.execute_batch(
            "INSERT INTO contact_entries (id, document, name, email, phone, company, job_title,
               website, birthday, postal_address, notes, tags, folded)
             VALUES (900, '', 'Gone', '', '', '', '', '', '', '', '', '', '');
             DELETE FROM contact_entries WHERE id = 900;
             PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
        drop(conn);
        lose(&fixture.store, root(&fixture.store, "idx_messages_thread"));
        whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        let conn = plain(&fixture.store);
        let setting: i64 = conn
            .query_row(
                "SELECT rowid FROM app_settings WHERE key = 'probe'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(setting, 41);
        let counter: i64 = conn
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'contact_entries'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(counter, 900);
    }

    fn by_thread(conn: &Connection) -> Result<i64> {
        Ok(conn.query_row(
            "SELECT count(*) FROM messages INDEXED BY idx_messages_thread WHERE thread_id > 0",
            [],
            |row| row.get(0),
        )?)
    }

    #[tokio::test]
    async fn an_open_store_is_rebuilt_between_its_jobs() {
        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "idx_messages_thread"));
        let db = Db::open(&fixture.store).unwrap();
        // The reader runs into the damage, and the store tells of it.
        let error = db.read(|conn| by_thread(conn)).await.unwrap_err();
        assert_eq!(error.damaged_store(), Some(StoreKind::Mail), "{error}");
        assert!(db.damage().is_some());
        assert_eq!(db.rebuild_progress(), None);

        // Jobs sent around the rebuild wait for it, and none is lost. The
        // one sent first still runs on the damaged file, where it writes to
        // a table the damage is not in.
        let before = db.write(|conn| {
            conn.execute(
                "INSERT INTO app_settings (key, value) VALUES ('before', '1')",
                [],
            )?;
            Ok(())
        });
        let rebuild = db.rebuild();
        let after = db.write(|conn| {
            testutil::seed_message(conn, "after@example.test", "After", false);
            Ok(())
        });
        let (before, rebuilt, after) = tokio::join!(before, rebuild, after);
        before.unwrap();
        after.unwrap();
        let rebuilt = whole(rebuilt.unwrap());
        assert_eq!(db.read(|conn| by_thread(conn)).await.unwrap(), 241);
        assert_eq!(db.damage(), None);
        // The store's threads work on the new file. What was written before
        // the rebuild is in both files, and what was written since is not
        // in the damaged one.
        db.release_idle_connections().await.unwrap();
        let (kept, now) = (plain(&rebuilt.damaged_file), plain(&fixture.store));
        let written = |conn: &Connection| -> (i64, i64) {
            conn.query_row(
                "SELECT (SELECT count(*) FROM app_settings WHERE key = 'before'),
                        (SELECT count(*) FROM messages NOT INDEXED WHERE subject = 'After')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(written(&now), (1, 1));
        assert_eq!(written(&kept), (1, 0));

        // New damage is told of as the first was.
        drop((kept, now));
        lose(&fixture.store, root(&fixture.store, "idx_messages_thread"));
        let error = db.read(|conn| by_thread(conn)).await.unwrap_err();
        assert_eq!(error.damaged_store(), Some(StoreKind::Mail), "{error}");
        assert!(db.damage().is_some());
        // Whoever waits for a write looks again: the store can hold less now.
        let mut writes = db.writes();
        writes.mark_unchanged();
        whole(db.rebuild().await.unwrap());
        assert!(writes.has_changed().unwrap());
        assert_eq!(db.read(|conn| by_thread(conn)).await.unwrap(), 241);
    }

    #[tokio::test]
    async fn a_store_no_use_has_opened_is_rebuilt_before_its_first() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("calendar.db");
        newest(StoreKind::Calendar, &path);
        let tables = |conn: &mut Connection| -> Result<i64> {
            Ok(conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?)
        };
        let before = tables(&mut plain(&path)).unwrap();
        assert!(before > 0);

        let db = Db::deferred_calendar(path.clone());
        whole(db.rebuild().await.unwrap());
        assert!(!db.is_open());
        assert!(beside(&path, DAMAGED).exists());
        // Its first use opens the new file, and the store is rebuilt again
        // under its one thread.
        assert_eq!(db.read(tables).await.unwrap(), before);
        assert!(db.is_open());
        whole(db.rebuild().await.unwrap());
        assert_eq!(db.write(tables).await.unwrap(), before);

        // A store whose file is no database opens for no use, and no
        // rebuild reads it.
        let path = directory.path().join("files.db");
        std::fs::write(&path, [0xA5; 8192]).unwrap();
        let db = Db::deferred_files(path.clone());
        let error = db.read(tables).await.unwrap_err();
        assert_eq!(error.damaged_store(), Some(StoreKind::Files), "{error}");
        let outcome = db.rebuild().await.unwrap();
        assert!(
            matches!(outcome, Rebuild::Unreadable { table: None, .. }),
            "{outcome:?}"
        );
        assert!(db.damage().is_some());
        assert_eq!(std::fs::read(&path).unwrap(), [0xA5; 8192]);
    }

    /// The store's own part of the schema, as SQLite describes it.
    fn schema(path: &Path) -> Vec<(String, String, Option<String>)> {
        plain(path)
            .prepare(
                "SELECT type, name, sql FROM sqlite_schema
                 WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY type, name",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn version(path: &Path) -> i64 {
        plain(path)
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    fn found(path: &Path, search: &str, words: &str) -> i64 {
        plain(path)
            .query_row(
                &format!("SELECT count(*) FROM {search} WHERE {search} MATCH ?1"),
                [words],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn a_store_a_migration_behind_is_rebuilt_at_this_apps_schema() {
        // A migration that ran into the damage left the store where it was.
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("flectar-mail.db");
        let behind = migrations::LATEST_VERSION - 1;
        {
            let mut conn = crate::db::open_connection(&store, StoreKind::Mail).unwrap();
            migrations::run_to(&mut conn, behind).unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
        }
        assert_eq!(version(&store), behind);
        lose(&store, root(&store, "idx_messages_thread"));
        whole(rebuild(&store, StoreKind::Mail).unwrap());
        assert_eq!(version(&store), migrations::LATEST_VERSION);
        let newest = directory.path().join("newest.db");
        self::newest(StoreKind::Mail, &newest);
        assert_eq!(schema(&store), schema(&newest));
        // The damaged file is the store as it was, a migration behind.
        assert_eq!(version(&beside(&store, DAMAGED)), behind);
    }

    #[test]
    fn the_search_tables_are_filled_once_the_store_has_this_apps_schema() {
        // What a migration does to the store's tables is in its search
        // tables, and what it does to the text of attachment files stays
        // done.
        fn migrate(conn: &mut Connection) -> Result<()> {
            let searched: i64 = conn.query_row(
                "SELECT (SELECT count(*) FROM messages_fts)
                      + (SELECT count(*) FROM attachment_files_fts)",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(searched, 0, "filled before the migration");
            let texts: i64 =
                conn.query_row("SELECT count(*) FROM attachment_text_fts", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(texts, 240, "taken before the migration");
            conn.execute_batch(
                "UPDATE messages SET subject = 'Renamed by a migration'
                 WHERE subject = 'Quarterly report 7';
                 UPDATE attachments SET filename = 'renamed.txt' WHERE filename = 'invoice-7.txt';
                 DELETE FROM attachment_text_fts
                 WHERE rowid = (SELECT id FROM attachments WHERE filename = 'renamed.txt');
                 INSERT INTO messages_fts (rowid, subject, from_text, to_text, body)
                 VALUES (900000, 'leftover', '', '', '');",
            )?;
            migrations::run(conn)
        }
        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "messages_fts_data"));
        whole(
            rebuild_as(
                &fixture.store,
                StoreKind::Mail,
                migrate,
                &Progress::default(),
            )
            .unwrap(),
        );
        let store = &fixture.store;
        assert_eq!(found(store, "messages_fts", "renamed"), 1);
        assert_eq!(found(store, "messages_fts", "leftover"), 0);
        assert_eq!(found(store, "messages_fts", "quarterly"), 239);
        assert_eq!(found(store, "messages_fts", "budget239"), 1);
        // The text of a message inside a file is in its message's row.
        assert_eq!(found(store, "messages_fts", "heldnote120"), 1);
        assert_eq!(found(store, "messages_fts", "minutes"), 4);
        // One file: its new name and its message's new subject.
        assert_eq!(found(store, "attachment_files_fts", "renamed"), 1);
        assert_eq!(found(store, "attachment_files_fts", "invoice"), 239);
        assert_eq!(found(store, "attachment_text_fts", "ledger7"), 0);
        assert_eq!(found(store, "attachment_text_fts", "ledger8"), 1);
        // The damaged file has none of it.
        let kept = beside(store, DAMAGED);
        assert_eq!(found(&kept, "attachment_text_fts", "ledger7"), 1);
        let renamed: i64 = plain(&kept)
            .query_row(
                "SELECT count(*) FROM messages NOT INDEXED WHERE subject LIKE 'Renamed%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(renamed, 0);
    }

    #[test]
    fn a_migration_that_fails_leaves_the_store_as_it_is() {
        fn migrate(_: &mut Connection) -> Result<()> {
            Err(CoreError::Other("needs a newer app".into()))
        }
        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "idx_messages_thread"));
        let before = std::fs::read(&fixture.store).unwrap();
        let error = rebuild_as(
            &fixture.store,
            StoreKind::Mail,
            migrate,
            &Progress::default(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "needs a newer app");
        assert_eq!(std::fs::read(&fixture.store).unwrap(), before);
        assert_eq!(files_beside(&fixture.store), ["flectar-mail.db"]);
    }

    #[test]
    fn the_files_stores_search_is_made_again() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("flectar-files.db");
        newest(StoreKind::Files, &store);
        let conn = crate::db::open_connection(&store, StoreKind::Files).unwrap();
        conn.execute_batch(
            "INSERT INTO connections (account_id, settings_json, updated_at) VALUES (1, '{}', 0);
             INSERT INTO spaces (id, account_id, remote_id, name, protocol)
             VALUES (1, 1, 'space', 'Files', 'dav');",
        )
        .unwrap();
        for n in 0..300 {
            conn.execute(
                "INSERT INTO nodes (space_id, remote_id, name, media_type, node_json)
                 VALUES (1, ?1, ?2, 'application/pdf', '{}')",
                params![format!("node-{n}"), format!("Contract {n} draft{n}.pdf")],
            )
            .unwrap();
        }
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);
        assert_eq!(found(&store, "nodes_fts", "contract"), 300);
        for tree in ["nodes_fts_data", "nodes_fts_content", "nodes_parent"] {
            lose(&store, root(&store, tree));
            let rebuilt = whole(rebuild(&store, StoreKind::Files).unwrap());
            assert_eq!(rebuilt.rows, 302, "{tree}");
            assert_eq!(found(&store, "nodes_fts", "contract"), 300, "{tree}");
            assert_eq!(found(&store, "nodes_fts", "draft299"), 1, "{tree}");
            assert_eq!(found(&store, "nodes_fts", "pdf"), 300, "{tree}");
        }
        // A file that is named again is found by its new name alone.
        let conn = crate::db::open_connection(&store, StoreKind::Files).unwrap();
        conn.execute(
            "UPDATE nodes SET name = '十二月会议.pdf' WHERE remote_id = 'node-5'",
            [],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);
        let meeting = crate::search::starting("会议");
        assert_eq!(found(&store, "nodes_fts", &meeting), 1);
        assert_eq!(found(&store, "nodes_fts", "draft5"), 0);
        // Made again, the search finds a word inside a name as before.
        lose(&store, root(&store, "nodes_fts_data"));
        whole(rebuild(&store, StoreKind::Files).unwrap());
        assert_eq!(found(&store, "nodes_fts", &meeting), 1);
    }

    #[test]
    fn words_inside_a_sentence_are_found_in_a_rebuilt_store() {
        let fixture = fixture();
        let conn = crate::db::open_connection(&fixture.store, StoreKind::Mail).unwrap();
        let message: i64 = conn
            .query_row("SELECT message_id FROM attachments LIMIT 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        conn.execute(
            "UPDATE messages SET subject = '十二月会议安排' WHERE id = ?1",
            [message],
        )
        .unwrap();
        repo::search::index_message(&conn, message).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);
        let meeting = crate::search::starting("会议");
        for tree in ["messages_fts_data", "attachment_files_fts_data"] {
            lose(&fixture.store, root(&fixture.store, tree));
            whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
            for search in ["messages_fts", "attachment_files_fts"] {
                assert_eq!(found(&fixture.store, search, &meeting), 1, "{tree}");
            }
        }
    }

    thread_local! {
        /// What the rebuild on this thread tells its watcher, and what it
        /// had told when the new file's schema was brought up.
        static WATCHED: std::cell::RefCell<(Progress, Option<f32>)> = Default::default();
    }

    #[test]
    fn a_watcher_is_told_how_far_a_rebuild_has_got() {
        fn migrate(conn: &mut Connection) -> Result<()> {
            WATCHED.with_borrow_mut(|(progress, told)| *told = progress.so_far());
            migrations::run(conn)
        }
        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "idx_messages_thread"));
        let progress = Progress::default();
        WATCHED.with_borrow_mut(|watched| watched.0 = progress.clone());
        assert_eq!(progress.so_far(), None);
        whole(rebuild_as(&fixture.store, StoreKind::Mail, migrate, &progress).unwrap());
        // The rows are in the new file by then, and its search index and
        // its check are still ahead.
        assert_eq!(WATCHED.with_borrow(|(_, told)| *told), Some(0.55));
        assert_eq!(progress.so_far(), None);

        // A rebuild that changes nothing is over for its watcher too.
        lose(&fixture.store, root(&fixture.store, "messages"));
        let outcome = rebuild_as(&fixture.store, StoreKind::Mail, migrate, &progress).unwrap();
        assert!(matches!(outcome, Rebuild::Unreadable { .. }), "{outcome:?}");
        assert_eq!(progress.so_far(), None);
    }

    #[test]
    fn the_new_file_goes_to_the_disk_as_it_grows() {
        let directory = tempfile::tempdir().unwrap();
        let building = directory.path().join("store.db.rebuilding");
        let progress = Progress::default();
        let mut pace = Pace {
            building: building.clone(),
            file: None,
            synced: 0,
            full: 2 * SYNCED_EVERY,
            progress: progress.clone(),
            share: 0.5,
            failed: Arc::default(),
        };
        // Nothing is written yet.
        assert!(!pace.keep());
        assert_eq!(progress.so_far(), None);
        let grow = |to: u64| {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&building)
                .unwrap()
                .set_len(to)
                .unwrap();
        };
        grow(SYNCED_EVERY / 2);
        assert!(!pace.keep());
        assert_eq!((pace.synced, progress.so_far()), (0, Some(0.125)));
        grow(SYNCED_EVERY);
        assert!(!pace.keep());
        assert_eq!((pace.synced, progress.so_far()), (SYNCED_EVERY, Some(0.25)));
        // Not again before it has grown as much once more.
        grow(SYNCED_EVERY + 1);
        assert!(!pace.keep());
        assert_eq!(pace.synced, SYNCED_EVERY);
        // A new file larger than the damaged one is as far as its share.
        grow(3 * SYNCED_EVERY);
        assert!(!pace.keep());
        assert_eq!(
            (pace.synced, progress.so_far()),
            (3 * SYNCED_EVERY, Some(0.5))
        );
        assert!(pace.failed.lock().unwrap().is_none());
    }

    /// Each store at its newest schema, empty.
    fn newest(kind: StoreKind, path: &Path) {
        match kind {
            StoreKind::Mail => crate::db::prepare_store(path, kind, migrations::run),
            StoreKind::Calendar => crate::db::prepare_store(path, kind, calendar_migrations::run),
            StoreKind::Files => crate::db::prepare_store(path, kind, files_migrations::run),
        }
        .unwrap();
    }

    #[test]
    fn every_store_is_rebuilt_at_its_newest_schema() {
        // A search table without a way to fill it again, or an index that
        // needs something a rebuild's connection lacks, fails here.
        for kind in [StoreKind::Mail, StoreKind::Calendar, StoreKind::Files] {
            let directory = tempfile::tempdir().unwrap();
            let store = directory.path().join("store.db");
            newest(kind, &store);
            plain(&store)
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
            let before = schema(&store);
            whole(rebuild(&store, kind).unwrap());
            assert_eq!(before, schema(&store), "{kind}");
            // And it opens as that store.
            newest(kind, &store);
        }
    }

    #[test]
    fn one_thread_at_a_time_has_a_stores_files_to_itself() {
        use std::sync::mpsc::channel;
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("store.db");
        let first = alone_with(&store);
        // Another store's files are nobody's meanwhile.
        drop(alone_with(&directory.path().join("other.db")));
        let (has_them, had_them) = channel::<()>();
        let second = std::thread::spawn({
            let store = store.clone();
            move || {
                let _alone = alone_with(&store);
                has_them.send(()).unwrap();
            }
        });
        assert!(had_them.recv_timeout(Duration::from_millis(300)).is_err());
        drop(first);
        had_them.recv().unwrap();
        second.join().unwrap();
        // They are free again once whoever had them is done.
        drop(alone_with(&store));
    }

    #[test]
    fn an_opening_of_the_store_waits_for_its_rebuild() {
        use std::sync::mpsc::{Receiver, Sender, channel};
        // The rebuild stops in its migration until it is let go on.
        static MIGRATES: Mutex<Option<Sender<()>>> = Mutex::new(None);
        static MAY_GO_ON: Mutex<Option<Receiver<()>>> = Mutex::new(None);
        fn migrate(conn: &mut Connection) -> Result<()> {
            let migrates = MIGRATES.lock().unwrap().take();
            if let Some(migrates) = migrates {
                migrates.send(()).unwrap();
                let may_go_on = MAY_GO_ON.lock().unwrap().take().unwrap();
                may_go_on.recv().unwrap();
            }
            migrations::run(conn)
        }
        let (migrates, migrating) = channel::<()>();
        let (go_on, may_go_on) = channel::<()>();
        *MIGRATES.lock().unwrap() = Some(migrates);
        *MAY_GO_ON.lock().unwrap() = Some(may_go_on);

        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "idx_messages_thread"));
        let building = beside(&fixture.store, BUILDING);
        let rebuilding = std::thread::spawn({
            let store = fixture.store.clone();
            move || rebuild_as(&store, StoreKind::Mail, migrate, &Progress::default())
        });
        migrating.recv().unwrap();
        assert!(building.exists());

        // The app opens the store meanwhile, as a window opened again does.
        let (opens, opened) = channel::<()>();
        let opening = std::thread::spawn({
            let store = fixture.store.clone();
            move || {
                let db = Db::open(&store);
                opens.send(()).unwrap();
                db
            }
        });
        // It waits, and what the rebuild has built so far is not cleared
        // away as what an earlier one left.
        assert!(opened.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(building.exists());

        go_on.send(()).unwrap();
        let rebuilt = whole(rebuilding.join().unwrap().unwrap());
        assert!(rebuilt.rows > 1_000);
        // And then opens the rebuilt store.
        drop(opening.join().unwrap().unwrap());
        assert_eq!(by_thread(&plain(&fixture.store)).unwrap(), 240);
        assert!(rebuilt.damaged_file.exists());
        assert!(!building.exists());
    }

    #[test]
    fn a_new_file_that_is_gone_is_not_made_again_with_nothing_in_it() {
        // Brought to this app's schema and checked, a file made here would
        // pass for the rebuilt store.
        let directory = tempfile::tempdir().unwrap();
        let building = directory.path().join("flectar-mail.db.rebuilding");
        let finished = finish(
            &building,
            StoreKind::Mail,
            migrations::run,
            &Progress::default(),
            Shares::of(StoreKind::Mail),
        );
        assert!(matches!(finished, Err(Stop::Failed(_))));
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn rebuilt_mail_store_keeps_the_message_id_floor() {
        let fixture = fixture();
        let highest: i64 = {
            let conn = crate::db::open_connection(&fixture.store, StoreKind::Mail).unwrap();
            let newest: i64 = conn
                .query_row("SELECT MAX(id) FROM messages", [], |row| row.get(0))
                .unwrap();
            conn.execute("DELETE FROM messages WHERE id = ?1", [newest])
                .unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
            newest
        };
        lose(&fixture.store, root(&fixture.store, "idx_messages_thread"));
        whole(rebuild(&fixture.store, StoreKind::Mail).unwrap());
        let conn = crate::db::open_connection(&fixture.store, StoreKind::Mail).unwrap();
        let floor: i64 = conn
            .query_row(
                "SELECT highest_deleted FROM message_id_floor WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(floor, highest);
    }
}
