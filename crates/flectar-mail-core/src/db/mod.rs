//! SQLite access in WAL mode. Mail uses dedicated writer and reader threads;
//! calendar uses one serialized connection because its workload is smaller.
//! Async callers submit closures and await results, so repository code remains
//! plain synchronous rusqlite.

mod bulk_index;
pub mod calendar_migrations;
pub mod files_migrations;
pub mod migrations;
pub mod repair;
pub mod repo;
pub mod snapshot;
pub mod start_over;

use crate::{
    error::{CoreError, Result},
    models::{
        AppIcon, BackgroundSettings, MailGrouping, StartupPresentation, normalized_window_frame,
        normalized_workspace_list_pane_width, normalized_workspace_sidebar_width,
    },
};
use rusqlite::config::DbConfig;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{mpsc, oneshot};

type Job = Box<dyn FnOnce(Result<&mut Connection>) + Send + 'static>;

enum Command {
    Run(Job),
    /// Close the connection; the next job opens it again.
    Release(oneshot::Sender<()>),
    /// Free the page cache but keep the connection open.
    ReleaseMemory(oneshot::Sender<()>),
    /// Free the page cache alone if it holds more than [`READ_PAGES_KEPT`],
    /// and say whether it did.
    ReleasePages(oneshot::Sender<bool>),
    Inspect(oneshot::Sender<Result<Option<SqliteCacheUsage>>>),
    /// Close the connection and do this while the thread has none. The next
    /// job opens it again.
    Closed(Box<dyn FnOnce() + Send + 'static>),
}

/// SQLite's allocated page-cache bytes for one live connection. This is not
/// resident memory: mmap pages and allocator retention must be measured apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqliteCacheUsage {
    pub cache_bytes: i64,
    pub cache_limit_kib: i64,
    pub mmap_limit_bytes: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbConnectionCacheUsage {
    pub role: &'static str,
    pub usage: SqliteCacheUsage,
}

struct LazyStore {
    path: PathBuf,
    opened: tokio::sync::OnceCell<Db>,
    /// Held while the store's first use opens it, and while its file is
    /// rebuilt.
    opening: tokio::sync::Mutex<()>,
}

// Backpressure keeps a burst of sync/UI work from retaining an unbounded
// number of captured query arguments while SQLite is busy with a long write.
// The queue is deliberately much larger than normal foreground fan-out, yet
// small enough to bound queued job count. Captured payloads and producers
// awaiting admission need their own byte budgets.
const JOB_QUEUE_CAPACITY: usize = 128;
const MAIL_READER_CACHE_KIB: i64 = 2_048;
const MAIL_READER_MMAP_BYTES: i64 = 2_097_152;
/// How many statements the mail writer keeps prepared. Storing one message
/// runs about 40 of them, and SQLite takes longer to prepare most than to run
/// them. One takes about 6 KB, until [`Db::release_cache_memory`].
const MAIL_WRITER_STATEMENTS: usize = 64;
/// How many bytes of pages an idle window keeps from what it read. Opening
/// mail and changing folders leaves less, and reading it again would slow the
/// next click by some 2 ms. A search leaves more.
const READ_PAGES_KEPT: i64 = 1 << 20;
/// How long a store's writer works at most before it looks again at whether
/// the planner's statistics still describe the store. A look takes a few
/// milliseconds on a large store, and an idle writer does not look.
const STATISTICS_LOOK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
/// How long it works before the first look, and before the next one after new
/// statistics: a new account's store fills while somebody reads in it. Each
/// look that finds nothing new doubles the wait.
const STATISTICS_FIRST_LOOK: std::time::Duration = std::time::Duration::from_secs(3);
/// How many rows a store's writer changes before it also looks once a burst of
/// work is over. A mail check that finds nothing changes a few.
const STATISTICS_LOOK_ROWS: u64 = 100;
/// How many pages the log holds before it is copied into the store's file, 4 MB.
/// This is SQLite's own default. SQLite itself copies in the commit that fills
/// the log, however much that writes, and everyone who waits for the writer
/// waits for the disk. So a connection of its own copies instead.
const LOG_PAGES: i64 = 1_000;
/// How many it holds before it is copied while mail is downloaded in bulk,
/// 32 MB. Each copy waits for the disk twice, and such a download fills 4 MB
/// several times a second.
const BULK_LOG_PAGES: i64 = 8_000;
/// How many the log holds before the downloads wait for its copy however much
/// is left. On a slow disk more than [`LOG_PAGES`] come during each copy.
const BULK_LOG_HELD: i64 = 12_000;
/// How long the log gets before the writer copies the end of it itself after
/// all, 64 MB. It only starts again once all of it is copied, which it never is
/// while others than the downloads keep writing.
const LOG_AT_MOST: i64 = 16_000;
/// How long it gets before a commit copies it whatever that takes, 256 MB.
const LOG_FILLED: i64 = 64_000;
/// How long a bulk download on a slow line can take to fill the longer log
/// before it is copied all the same. What the user did meanwhile is safe from
/// a power cut only then.
const BULK_LOG_COPIED_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);
/// How long a connection waits for another one's lock.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// How long a rebuild waits for the store's reader to finish what it reads
/// and close its connection.
const READER_CLOSES_WITHIN: std::time::Duration = std::time::Duration::from_secs(60);

/// One of the app's stores, each a file of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    /// Mail, with the accounts and the settings.
    Mail,
    Calendar,
    /// What the app knows of the files it keeps for offline use and of
    /// its transfers.
    Files,
}

impl std::fmt::Display for StoreKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StoreKind::Mail => "mail",
            StoreKind::Calendar => "calendar",
            StoreKind::Files => "files",
        })
    }
}

/// Whether SQLite has called a store's file damaged, and whom to tell. A
/// store's jobs run through [`Db::call`] on its connection threads, and its
/// writer looks at the planner's statistics between them. The first statement
/// of either to run into the damage reports the store, once, whatever a
/// caller makes of the error (#869).
struct Damage {
    kind: StoreKind,
    state: std::sync::Mutex<DamageState>,
    /// How far a rebuild of the store's file has got ([`Db::rebuild`]).
    rebuilding: repair::Progress,
}

#[derive(Default)]
struct DamageState {
    /// SQLite's words the first time it called the file damaged.
    found: Option<String>,
    tell: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl Damage {
    fn new(kind: StoreKind) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            kind,
            state: std::sync::Mutex::default(),
            rebuilding: repair::Progress::default(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, DamageState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `error` as the store's callers get it. SQLite's word that the file is
    /// damaged becomes [`CoreError::StoreDamaged`], and the store is told of.
    fn named(&self, error: CoreError) -> CoreError {
        match error {
            CoreError::Db(source) if says_damaged(&source) => {
                self.found(&source);
                CoreError::StoreDamaged {
                    store: self.kind,
                    source,
                }
            }
            error => error,
        }
    }

    fn found(&self, source: &rusqlite::Error) {
        let words = sqlite_words(source);
        let tell = {
            let mut state = self.state();
            if state.found.is_some() {
                return;
            }
            state.found = Some(words.clone());
            state.tell.clone()
        };
        tracing::error!(store = %self.kind, sqlite = %words, "SQLite reports this store's file as damaged");
        crate::events::sync_diagnostic("store_damaged", None, &self.kind.to_string());
        if let Some(tell) = tell {
            tell();
        }
    }
}

/// SQLite's words for `error` with its extended result code, which tells
/// where damage showed.
pub(crate) fn sqlite_words(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(failure, Some(message)) => {
            format!("{message} (SQLite result code {})", failure.extended_code)
        }
        error => error.to_string(),
    }
}

/// Whether this is SQLite's word that a file is damaged: it found the file's
/// structure broken (`SQLITE_CORRUPT`, with its extended forms) or the file
/// is no database (`SQLITE_NOTADB`). No retry gets past either.
fn says_damaged(error: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(failure.code, DatabaseCorrupt | NotADatabase)
    )
}

fn configure_query_connection(conn: &Connection, kind: StoreKind) -> Result<()> {
    conn.pragma_update(None, "query_only", "ON")?;
    if matches!(kind, StoreKind::Mail) {
        // Populated FTS search can fill the reader's old 8 MiB page cache.
        // The writer keeps that capacity for sync transactions, while the
        // reader uses a smaller private cache and mapped working set for
        // list, badges, and search.
        conn.pragma_update(None, "cache_size", -MAIL_READER_CACHE_KIB)?;
        conn.pragma_update(None, "mmap_size", MAIL_READER_MMAP_BYTES)?;
    }
    Ok(())
}

fn configure_writer_connection(conn: &Connection, kind: StoreKind) -> Result<()> {
    if matches!(kind, StoreKind::Mail) {
        conn.set_prepared_statement_cache_capacity(MAIL_WRITER_STATEMENTS);
        // SQLite may plan a statement by the values it is given, and prepares
        // it again once they change. A kept statement's values are cleared
        // after each use, so those statements were prepared for each message
        // all the same. With this, plans don't depend on values. Those of the
        // reader still do.
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct Db {
    write_tx: Option<mpsc::Sender<Command>>,
    read_tx: Option<mpsc::Sender<Command>>,
    lazy: Option<std::sync::Arc<LazyStore>>,
    damage: std::sync::Arc<Damage>,
    /// The store's file.
    path: std::sync::Arc<Path>,
    /// Counts the writes, each once it is done, and the opening of a store
    /// that opens later.
    written: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
    bulk: std::sync::Arc<Bulk>,
    /// How many jobs its threads were given.
    #[cfg(test)]
    jobs: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// The downloads that write to a store in bulk.
#[derive(Default)]
struct Bulk {
    /// How many there are right now.
    downloads: AtomicUsize,
    /// Whether they wait, so that the rest of a long log can be copied.
    wait: tokio::sync::watch::Sender<bool>,
}

/// Ends the wait of [`Bulk`]'s downloads when dropped.
struct EndsWait(std::sync::Arc<Bulk>);

impl Drop for EndsWait {
    fn drop(&mut self) {
        self.0.wait.send_replace(false);
    }
}

/// A download writes to the store in bulk while this is held.
pub(crate) struct BulkWrites(std::sync::Arc<Bulk>);

impl Drop for BulkWrites {
    fn drop(&mut self) {
        self.0.downloads.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Joins some more of the search index if it is to be joined, as long as nobody
/// wants anything else from the writer. Returns whether there may be more to do.
fn join_index(
    conn: &Connection,
    log: &mut LogKeeper,
    index: &mut bulk_index::IndexKeeper,
    cuts: &mut u8,
) -> bool {
    if !index.joins() && *cuts == 0 {
        return false;
    }
    // The log can only start again if nothing is added while it is copied.
    if log
        .copying
        .as_ref()
        .is_some_and(|copying| !copying.is_finished())
    {
        std::thread::sleep(INDEX_WAITS_FOR_LOG);
        return true;
    }
    if index.joins() {
        log.before_job(conn);
        index.join(conn);
        log.after_job(conn);
        *cuts = if index.joins() { 0 } else { LOG_CUTS };
        return true;
    }
    log.at_rest(conn);
    *cuts = if log.left { *cuts - 1 } else { 0 };
    if *cuts == 0 {
        conn.flush_prepared_statement_cache();
        let _ = conn.release_memory();
    }
    true
}

/// How long the joining of the search index sleeps while the log is copied. A
/// job that comes meanwhile waits for it.
const INDEX_WAITS_FOR_LOG: std::time::Duration = std::time::Duration::from_millis(5);
/// How often the log is tried to be cut off after the joining. It is copied
/// first if it is long.
const LOG_CUTS: u8 = 3;

/// What a connection thread's connection does for its store.
enum Role {
    /// Reads only.
    Reader,
    /// Writes, and keeps the planner's statistics current and the log short as
    /// it does.
    /// The mail store's writer also takes care of its search index.
    Writer(
        StatisticsKeeper,
        LogKeeper,
        Option<Box<bulk_index::IndexKeeper>>,
    ),
}

/// Lets a store's log grow longer while a download writes in bulk, has it
/// copied beside the writer, and cuts it off once the store comes to rest.
struct LogKeeper {
    /// The store's file.
    path: PathBuf,
    bulk: std::sync::Arc<Bulk>,
    /// Whether the open connection lets the log grow longer.
    longer: bool,
    /// Whether a bulk download or a large change left a log that wasn't cut
    /// off since.
    left: bool,
    /// When the log was last copied, or a bulk download began.
    copied: std::time::Instant,
    /// The connection that copies the log right now, which says whether it
    /// could.
    copying: Option<std::thread::JoinHandle<bool>>,
}

impl LogKeeper {
    fn new(path: &Path, bulk: std::sync::Arc<Bulk>) -> Self {
        Self {
            path: path.to_owned(),
            bulk,
            longer: false,
            left: false,
            copied: std::time::Instant::now(),
            copying: None,
        }
    }

    fn in_bulk(&self) -> bool {
        self.bulk.downloads.load(Ordering::Relaxed) > 0
    }

    /// Called when the connection closes. The next one starts with
    /// [`LOG_PAGES`]. Nothing has the store open for this once it returns.
    fn closing(&mut self) {
        self.longer = false;
        if let Some(copying) = self.copying.take() {
            let _ = copying.join();
        }
    }

    fn before_job(&mut self, conn: &Connection) {
        self.left |= self.in_bulk();
        // While some of a long log is still to copy, SQLite would copy it in
        // this job.
        let longer = log_tells()
            || self.in_bulk()
            || self.longer && (self.copying.is_some() || log_pages(conn).to_copy > 0);
        if longer == self.longer {
            return;
        }
        let pages = if longer { LOG_FILLED } else { LOG_PAGES };
        if let Err(error) = conn.pragma_update(None, "wal_autocheckpoint", pages) {
            tracing::debug!(%error, "could not change how long the log gets");
            return;
        }
        self.longer = longer;
        self.copied = std::time::Instant::now();
    }

    fn after_job(&mut self, conn: &Connection) {
        if !self.longer {
            return;
        }
        let failed = match self.copying.take_if(|copying| copying.is_finished()) {
            Some(copying) => !copying.join().unwrap_or(false),
            None if self.copying.is_some() => return,
            None => false,
        };
        let log = log_pages(conn);
        self.left |= log.pages > 2 * LOG_PAGES;
        let waited = self.copied.elapsed() >= BULK_LOG_COPIED_WITHIN;
        let copy = log.copy(self.in_bulk(), waited);
        if log.to_copy > 0 && failed || copy == Copier::ByWriter {
            self.copied = std::time::Instant::now();
            if let Err(error) = conn.execute_batch(COPY_LOG) {
                tracing::debug!(%error, "could not copy the log into the store");
            }
        } else if copy == Copier::Beside {
            // The log starts again only once all of it is copied, which it
            // never is while the downloads go on. So they wait for the rest,
            // and what the user does goes on.
            self.copy_beside(self.in_bulk() && log.holds_downloads());
        }
    }

    /// Has a connection of its own copy the log, while this one goes on
    /// writing. The downloads wait meanwhile if they are `held`.
    fn copy_beside(&mut self, held: bool) {
        self.copied = std::time::Instant::now();
        let path = self.path.clone();
        let held = held.then(|| {
            self.bulk.wait.send_replace(true);
            EndsWait(std::sync::Arc::clone(&self.bulk))
        });
        let copying = std::thread::Builder::new()
            .name("flectar-mail-db-log".to_owned())
            .spawn(move || {
                let _held = held;
                match copy_log(&path) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::debug!(%error, "could not copy the log beside the writer");
                        false
                    }
                }
            });
        match copying {
            Ok(copying) => self.copying = Some(copying),
            // A commit does it once the log holds `LOG_FILLED`.
            Err(error) => tracing::debug!(%error, "no thread to copy the log"),
        }
    }

    /// Called once a burst of work is over. The log's file keeps the length it
    /// once had until it is cut off.
    fn at_rest(&mut self, conn: &Connection) {
        if !self.left || self.in_bulk() {
            return;
        }
        // Cut off at the next rest instead, as a long copy would hold up what
        // the user does by then.
        if let Some(copying) = self.copying.take_if(|copying| copying.is_finished()) {
            let _ = copying.join();
        }
        if self.copying.is_some() {
            return;
        }
        if log_pages(conn).to_copy > LOG_PAGES {
            self.copy_beside(false);
            return;
        }
        // While something still reads from the log, it is copied but stays,
        // until the next rest. The writer doesn't wait for that.
        let cut = conn.busy_timeout(std::time::Duration::ZERO).and_then(|()| {
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok(row.get::<_, i64>(0)? == 0)
            })
        });
        if let Err(error) = conn.busy_timeout(BUSY_TIMEOUT) {
            tracing::warn!(%error, "could not set how long the store waits for a lock");
        }
        match cut {
            Ok(cut) => self.left = !cut,
            Err(error) => tracing::debug!(%error, "could not cut off the log"),
        }
    }
}

impl Drop for LogKeeper {
    fn drop(&mut self) {
        self.closing();
    }
}

/// Copies what it can of the log without waiting for anyone or holding anyone
/// up, except for the time the disk takes.
const COPY_LOG: &str = "PRAGMA wal_checkpoint(PASSIVE);";

fn copy_log(path: &Path) -> rusqlite::Result<()> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(COPY_LOG)
}

/// Who copies the log after a job.
#[derive(Debug, PartialEq, Eq)]
enum Copier {
    Nobody,
    Beside,
    ByWriter,
}

/// The pages of a store's log.
struct LogPages {
    /// Since it last started again.
    pages: i64,
    /// Those that aren't in the store's file yet.
    to_copy: i64,
}

impl LogPages {
    /// Whether the log is to start again, for which all of it has to be copied.
    fn is_long(&self) -> bool {
        self.pages >= BULK_LOG_PAGES
    }

    /// Who copies it now. In a download, which waits for the end of a long log,
    /// that is less often, but at least after a while: whether that has passed
    /// is `waited`.
    fn copy(&self, in_bulk: bool, waited: bool) -> Copier {
        let beside = if in_bulk {
            self.to_copy > 0 && (self.is_long() || waited)
        } else {
            self.to_copy >= LOG_PAGES
        };
        if beside {
            Copier::Beside
        } else if !in_bulk && self.to_copy > 0 && self.pages >= LOG_AT_MOST {
            Copier::ByWriter
        } else {
            Copier::Nobody
        }
    }

    /// Whether the downloads wait for the next copy: it is short, or the log
    /// would reach [`LOG_AT_MOST`] without that.
    fn holds_downloads(&self) -> bool {
        self.is_long() && (self.to_copy <= LOG_PAGES || self.pages >= BULK_LOG_HELD)
    }
}

/// Whether SQLite tells how long the log is without copying it: from 3.51 on, as
/// the bundled one is. With an older one, such as a system's, the writer copies
/// the log itself except during a download.
fn log_tells() -> bool {
    rusqlite::version_number() >= 3_051_000
}

/// An SQLite for which [`log_tells`] is false doesn't know NOOP and copies the
/// log here.
fn log_pages(conn: &Connection) -> LogPages {
    conn.query_row("PRAGMA wal_checkpoint(NOOP)", [], |row| {
        let pages = row.get(1)?;
        Ok(LogPages {
            pages,
            to_copy: pages - row.get::<_, i64>(2)?,
        })
    })
    .unwrap_or(LogPages {
        pages: 0,
        to_copy: 0,
    })
}

/// Keeps the planner's statistics current while a store's writer works. A
/// store refreshes them when it opens, which leaves a session that fills the
/// store, a first sync above all, to plan with those of the store it opened:
/// none at all, or those of far less mail.
struct StatisticsKeeper {
    /// The store's reader, when it has a connection of its own. A connection
    /// plans with the statistics it loaded when it opened.
    reader: Option<mpsc::Sender<Command>>,
    /// The longest wait between two looks.
    look_every: std::time::Duration,
    /// The wait before the next look, see [`STATISTICS_FIRST_LOOK`].
    wait: std::time::Duration,
    looked: std::time::Instant,
    /// How many rows the connection had changed by the last look.
    changes: u64,
    /// How many rows earlier connections changed after the last look.
    unseen: u64,
    /// A look reads each table, for no caller. Damage it runs into is the
    /// store's all the same.
    damage: std::sync::Arc<Damage>,
}

impl StatisticsKeeper {
    fn new(
        reader: Option<mpsc::Sender<Command>>,
        look_every: std::time::Duration,
        damage: std::sync::Arc<Damage>,
    ) -> Self {
        Self {
            reader,
            look_every,
            wait: STATISTICS_FIRST_LOOK,
            looked: std::time::Instant::now(),
            changes: 0,
            unseen: 0,
            damage,
        }
    }

    /// How many rows changed since the last look.
    fn changed(&self, conn: &Connection) -> u64 {
        self.unseen + (conn.total_changes() - self.changes)
    }

    /// Called before `conn` closes. The next one counts its changes from 0.
    fn closing(&mut self, conn: &Connection) {
        self.unseen = self.changed(conn);
        self.changes = 0;
    }

    /// Called between the writer's jobs, where no statement is under way.
    fn after_job(&mut self, conn: &Connection) {
        // Without a change they still hold: the calendar's connection reads too.
        if self.changed(conn) > 0 && self.looked.elapsed() >= self.wait.min(self.look_every) {
            self.look(conn);
        }
    }

    /// Called once a burst of work is over: queries after a first sync
    /// shouldn't be planned for the empty store it started with.
    fn at_rest(&mut self, conn: &Connection) {
        if self.changed(conn) >= STATISTICS_LOOK_ROWS {
            self.look(conn);
        }
    }

    fn look(&mut self, conn: &Connection) {
        self.looked = std::time::Instant::now();
        self.unseen = 0;
        let refreshed = refresh_statistics(conn);
        // The look read far more pages than the next jobs need.
        let _ = conn.release_memory();
        self.changes = conn.total_changes();
        self.wait = match refreshed {
            Ok(true) => STATISTICS_FIRST_LOOK,
            _ => (self.wait * 2).min(STATISTICS_LOOK_INTERVAL),
        };
        match refreshed {
            Ok(true) => {
                if let Some(reader) = &self.reader {
                    // The reader opens again with its next job. Nothing waits
                    // for that here.
                    let (done, _) = oneshot::channel();
                    let _ = reader.blocking_send(Command::Release(done));
                }
            }
            Ok(false) => {}
            Err(error) => {
                let error = self.damage.named(error);
                tracing::debug!(%error, "refreshing the planner's statistics failed");
            }
        }
    }
}

/// Take the planner's statistics again for the tables that have none, or that
/// have grown or shrunk tenfold since theirs were taken, as a store does when
/// it opens. Returns whether that changed them. Each index is read whole: with
/// statistics of a part of each index (the 0x10 bit) the planner started mail
/// lists from the accounts and read all their mail for a page.
fn refresh_statistics(conn: &Connection) -> Result<bool> {
    // SQLite can list what it would analyze (the 0x1 bit), but that list
    // names every empty table without an index each time. The statistics
    // themselves say whether a refresh changed them.
    let before = statistics(conn)?;
    // The 0x10000 bit has SQLite look at every table, not only at those this
    // connection has queried.
    conn.execute_batch("PRAGMA optimize=0x10002;")?;
    Ok(statistics(conn)? != before)
}

/// The planner's statistics: the table, the index and the counts of each row
/// SQLite keeps of them.
type Statistics = Vec<(String, Option<String>, Option<String>)>;

fn statistics(conn: &Connection) -> Result<Statistics> {
    // Their table comes with the first ones.
    let taken: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'sqlite_stat1')",
        [],
        |row| row.get(0),
    )?;
    if !taken {
        return Ok(Vec::new());
    }
    let mut statement =
        conn.prepare("SELECT tbl, idx, stat FROM sqlite_stat1 ORDER BY tbl, idx, stat")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn spawn_conn_thread(
    path: std::path::PathBuf,
    name: &str,
    kind: StoreKind,
    mut role: Role,
) -> Result<mpsc::Sender<Command>> {
    let (tx, mut rx) = mpsc::channel::<Command>(JOB_QUEUE_CAPACITY);
    let query_only = matches!(role, Role::Reader);
    let open = move |path: &Path| -> Result<Connection> {
        let conn = open_connection(path, kind)?;
        if query_only {
            configure_query_connection(&conn, kind)?;
        } else {
            configure_writer_connection(&conn, kind)?;
        }
        Ok(conn)
    };
    let conn = open(&path)?;
    std::thread::Builder::new()
        .name(format!("flectar-mail-db-{name}"))
        .spawn(move || {
            let mut connection = Some(conn);
            // How often the log may still be cut off after the joining.
            let mut cuts = 0;
            loop {
                let command = match rx.try_recv() {
                    Err(mpsc::error::TryRecvError::Empty) => {
                        if let (Role::Writer(_, log, Some(index)), Some(conn)) =
                            (&mut role, &connection)
                            && join_index(conn, log, index, &mut cuts)
                        {
                            continue;
                        }
                        rx.blocking_recv()
                    }
                    command => command.ok(),
                };
                let Some(command) = command else { break };
                match command {
                    Command::Release(done) => {
                        // Serialized behind earlier work: never close a connection
                        // while a transaction or result is still using it.
                        if let Some(conn) = connection.take() {
                            if let Role::Writer(statistics, log, index) = &mut role {
                                statistics.closing(&conn);
                                if let Some(index) = index {
                                    index.closing();
                                }
                                log.closing();
                            }
                            close_connection(conn, &path);
                        }
                        let _ = done.send(());
                    }
                    Command::ReleaseMemory(done) => {
                        // Between jobs no statement runs or holds a page, so
                        // the kept ones can go and SQLite can free the whole
                        // cache. It never fails on an open connection, and
                        // later reads fetch pages from the file.
                        if let Some(conn) = connection.as_ref() {
                            if let Role::Writer(statistics, log, index) = &mut role {
                                statistics.at_rest(conn);
                                if let Some(index) = index {
                                    index.at_rest(conn);
                                }
                                log.at_rest(conn);
                            }
                            conn.flush_prepared_statement_cache();
                            let _ = conn.release_memory();
                        }
                        let _ = done.send(());
                    }
                    Command::ReleasePages(done) => {
                        let large = connection.as_ref().filter(|conn| {
                            sqlite_cache_usage(conn)
                                .is_ok_and(|usage| usage.cache_bytes > READ_PAGES_KEPT)
                        });
                        let freed = large.is_some_and(|conn| conn.release_memory().is_ok());
                        let _ = done.send(freed);
                    }
                    Command::Inspect(reply) => {
                        let _ = reply.send(connection.as_ref().map(sqlite_cache_usage).transpose());
                    }
                    Command::Closed(work) => {
                        // Serialized behind earlier work, as a release is.
                        // The next job opens the file that has the store's
                        // name by then.
                        if let (Role::Writer(statistics, log, index), Some(conn)) =
                            (&mut role, &connection)
                        {
                            statistics.closing(conn);
                            if let Some(index) = index {
                                index.closing();
                            }
                            log.closing();
                        }
                        connection.take();
                        work();
                    }
                    Command::Run(job) => {
                        let result = (|| {
                            if connection.is_none() {
                                connection = Some(open(&path)?);
                            }
                            Ok(())
                        })();
                        if let (Role::Writer(_, log, index), Some(conn)) = (&mut role, &connection)
                        {
                            if let Some(index) = index {
                                index.before_job(conn);
                            }
                            log.before_job(conn);
                        }
                        job(result.map(|()| connection.as_mut().unwrap()));
                        if let (Role::Writer(statistics, log, _), Some(conn)) =
                            (&mut role, &connection)
                        {
                            statistics.after_job(conn);
                            log.after_job(conn);
                        }
                    }
                }
            }
        })
        .map_err(CoreError::Io)?;
    Ok(tx)
}

/// The longest log a closing connection leaves. SQLite copies a store's
/// write-ahead log into its file once the log holds 1,000 pages, 4 MiB, and
/// writes it from the start again. A burst of mail, an update or many short
/// sessions make it longer, and closing the store's last connection removes it.
const LONGEST_LOG_LEFT: u64 = 16 << 20;

/// Close `conn`, a connection to the store at `path`, and leave the store's
/// log. By default the last connection to close copies the log into the file,
/// waiting for the disk up to three times, and with it everyone who waits for
/// the store: a launch above all, for as long as the disk is busy with others.
fn close_connection(conn: Connection, path: &Path) {
    let log = std::fs::metadata(repair::beside(path, "-wal")).map_or(0, |log| log.len());
    if log <= LONGEST_LOG_LEFT {
        // A connection that refuses this closes the default way.
        let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true);
    }
}

fn sqlite_cache_usage(conn: &Connection) -> Result<SqliteCacheUsage> {
    let mut cache_bytes = 0i64;
    let mut highwater = 0i64;
    // SAFETY: This runs on the connection's dedicated thread with an exclusive
    // borrow of its owner. SQLite only writes the two output integers here;
    // neither the connection nor its handle escapes this call.
    let code = unsafe {
        rusqlite::ffi::sqlite3_db_status64(
            conn.handle(),
            rusqlite::ffi::SQLITE_DBSTATUS_CACHE_USED,
            &mut cache_bytes,
            &mut highwater,
            0,
        )
    };
    if code != rusqlite::ffi::SQLITE_OK {
        return Err(CoreError::Other(format!(
            "SQLite cache diagnostic failed with code {code}"
        )));
    }
    let cache_size: i64 = conn.pragma_query_value(None, "cache_size", |row| row.get(0))?;
    let cache_limit_kib = if cache_size < 0 {
        cache_size.saturating_neg()
    } else {
        let page_size: i64 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        cache_size.saturating_mul(page_size).saturating_add(1023) / 1024
    };
    Ok(SqliteCacheUsage {
        cache_bytes,
        cache_limit_kib,
        mmap_limit_bytes: conn.pragma_query_value(None, "mmap_size", |row| row.get(0))?,
    })
}

/// A statement that takes this long holds up what waits behind it for its
/// connection for longer than a few frames.
const SLOW_STATEMENT: std::time::Duration = std::time::Duration::from_millis(100);

/// Have `report` told of each statement on `conn` that takes `slow` or
/// longer: its text as [`statement_shape`] gives it, how long it took, how
/// many steps it took through a table without an index, and in how many runs.
/// SQLite adds up the steps of all the runs of a statement that is kept.
fn report_slow_statements(
    conn: &mut Connection,
    slow: std::time::Duration,
    mut report: impl FnMut(&str, std::time::Duration, i32, i32) + Send + 'static,
) -> Result<()> {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(move |event: TraceEvent<'_>| {
            if let TraceEvent::Profile(statement, took) = event
                && took >= slow
            {
                let scanned = statement.get_status(rusqlite::StatementStatus::FullscanStep);
                let runs = statement.get_status(rusqlite::StatementStatus::Run);
                report(&statement_shape(&statement.sql()), took, scanned, runs);
            }
        }),
    )?;
    Ok(())
}

/// A statement's text for a report: on one line, without what its quoted
/// values say, and cut where it gets long. The values it binds were never in
/// it.
fn statement_shape(sql: &str) -> String {
    const LONGEST: usize = 400;
    let mut shape = String::new();
    let mut length = 0;
    let mut chars = sql.trim().chars().peekable();
    while let Some(next) = chars.next() {
        if length >= LONGEST {
            shape.push('…');
            break;
        }
        if next == '\'' {
            // A quote in a value is written twice.
            while let Some(inside) = chars.next() {
                if inside == '\'' && chars.next_if_eq(&'\'').is_none() {
                    break;
                }
            }
            shape.push_str("'?'");
            length += 3;
        } else if next.is_whitespace() {
            while chars.next_if(|other| other.is_whitespace()).is_some() {}
            shape.push(' ');
            length += 1;
        } else {
            shape.push(next);
            length += 1;
        }
    }
    shape
}

/// Tells whoever reads diagnostics of a slow statement on one of the app's
/// stores, and of the thread it held up.
fn slow_statement(shape: &str, took: std::time::Duration, scanned: i32, runs: i32) {
    let took_ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("a thread without a name");
    tracing::warn!(
        took_ms,
        scanned,
        runs,
        thread,
        statement = shape,
        "slow database statement"
    );
    crate::events::sync_diagnostic(
        "slow_statement",
        None,
        &format!(
            "{took_ms} ms on {thread}, {scanned} steps without an index in {runs} runs: {shape}"
        ),
    );
}

fn open_connection(path: &Path, kind: StoreKind) -> Result<Connection> {
    // Opening a store whose swap stopped half way would make an empty one in
    // the place of the file that is its own.
    repair::finish_swap(path)?;
    configured(Connection::open(path)?, kind)
}

/// [`open_connection`] to a file that is there: the new file a rebuild or a
/// start over has made and filled, which is nobody's store yet. Where that
/// file is gone this fails. Opening it the way a store is opened would make
/// a file with nothing in it, and that one would get the store's name.
fn open_existing(path: &Path, kind: StoreKind) -> Result<Connection> {
    let there = OpenFlags::default() & !OpenFlags::SQLITE_OPEN_CREATE;
    configured(Connection::open_with_flags(path, there)?, kind)
}

/// Give `conn` the SQL function `search_text`, which cuts text up for the
/// search tables ([`crate::search::unspaced`]). Triggers of the mail and files
/// stores call it, so a connection without it can't store a file's name. It
/// reads nothing but its argument, which the innocuous flag says: a schema
/// that isn't trusted may call no other function.
pub(crate) fn add_search_text(conn: &Connection) -> rusqlite::Result<()> {
    conn.create_scalar_function(
        "search_text",
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| {
            Ok(match ctx.get_raw(0) {
                ValueRef::Text(text) => {
                    let text = String::from_utf8_lossy(text);
                    Value::Text(crate::search::unspaced::indexed(&text).into_owned())
                }
                other => other.try_into()?,
            })
        },
    )?;
    // SQLite's lower() only handles ASCII. Match the Rust lowercasing of what
    // from:, to: and filename: look for, without changing other SQL operators.
    conn.create_scalar_function(
        "search_lower",
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| {
            Ok(match ctx.get_raw(0) {
                ValueRef::Text(text) => Value::Text(repo::search::composed(
                    String::from_utf8_lossy(text).to_lowercase(),
                )),
                other => other.try_into()?,
            })
        },
    )
}

/// Set a connection to a store of `kind` up as every one of the app's is.
fn configured(mut conn: Connection, kind: StoreKind) -> Result<Connection> {
    // Timing every statement costs two clock reads each, so only where
    // someone reads the result.
    if crate::events::diagnostics_enabled() || tracing::enabled!(tracing::Level::WARN) {
        report_slow_statements(&mut conn, SLOW_STATEMENT, slow_statement)?;
    }
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // Treat the database as data, never executable configuration. Defensive
    // mode blocks dangerous schema/file pragmas and an untrusted schema keeps
    // schema objects from invoking non-innocuous application functions.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    add_search_text(&conn)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    // Bound each connection's private page cache. The old 64 MiB setting was
    // applied independently to the reader and writer, allowing SQLite alone
    // to retain roughly 128 MiB after a large mailbox scan. The mail reader
    // gets a smaller override in configure_query_connection; the writer keeps
    // capacity for sync transactions. mmap remains a reclaimable file-backed
    // fast path, but touched pages still appear in process RSS.
    let (mmap_size, cache_size_kib) = match kind {
        StoreKind::Mail => (8_388_608i64, 8_192i64),
        // Calendar queries touch a tiny working set compared with mailbox/FTS
        // scans. A smaller cache avoids paying the mail profile twice.
        StoreKind::Calendar => (0i64, 2_048i64),
        StoreKind::Files => (0i64, 2_048i64),
    };
    conn.pragma_update(None, "mmap_size", mmap_size)?;
    conn.pragma_update(None, "cache_size", -cache_size_kib)?;
    // Large sorts should not compete with the renderer for resident memory.
    conn.pragma_update(None, "temp_store", "FILE")?;
    Ok(conn)
}

/// Best-effort read of the presentation state needed for the first frame.
///
/// Normal startup remains responsible for opening, migrating, and validating
/// the complete settings blob. This deliberately performs one zero-wait,
/// read-only query so presentation state can be applied before the window is
/// shown without putting database startup or mailbox loading on that path.
pub(crate) fn startup_presentation(path: &Path) -> StartupPresentation {
    let value = match startup_settings_value(path) {
        Ok(Some(value)) => value,
        saved => {
            return StartupPresentation {
                read: saved.is_ok(),
                ..Default::default()
            };
        }
    };
    let mut background = BackgroundSettings::default();
    background.restore(&value);
    StartupPresentation {
        read: true,
        workspace_list_pane_width: value
            .get("workspaceListPaneWidth")
            .and_then(serde_json::Value::as_i64)
            .map(normalized_workspace_list_pane_width),
        workspace_sidebar_width: value
            .get("workspaceSidebarWidth")
            .and_then(serde_json::Value::as_i64)
            .map(normalized_workspace_sidebar_width),
        window_frame: value
            .get("windowFrame")
            .and_then(serde_json::Value::as_str)
            .map(|frame| normalized_window_frame(frame).to_owned()),
        background,
        app_icon: value
            .get("appIcon")
            .and_then(serde_json::Value::as_str)
            .and_then(AppIcon::parse)
            .unwrap_or_default(),
        grouping: match value
            .get("conversationView")
            .and_then(serde_json::Value::as_bool)
        {
            Some(false) => MailGrouping::Messages,
            _ => MailGrouping::Conversations,
        },
        sidebar_views: value
            .get("sidebarViews")
            .and_then(|views| serde_json::from_value(views.clone()).ok())
            .unwrap_or_default(),
        settings: serde_json::from_value(value).ok(),
    }
}

fn startup_settings_value(path: &Path) -> rusqlite::Result<Option<serde_json::Value>> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(std::time::Duration::ZERO)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;

    let json = conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'settings'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
}

/// A read-only connection of its own to the store at `path`. Everything read
/// through it sees the store as it is now, whatever is written meanwhile, so
/// a long read neither waits on the store's threads nor keeps them waiting.
pub(crate) fn pinned_reader(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    // A transaction's view of the store is fixed by its first read.
    conn.execute_batch("BEGIN")?;
    conn.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(()))?;
    Ok(conn)
}

/// Bring a store's schema up to date before its connection threads start.
/// Launch waits on this, so it runs no integrity check: reading every page
/// of a large store takes seconds, SQLite replays an interrupted write by
/// itself, and a backup verifies its own copy.
fn prepare_store(
    path: &Path,
    kind: StoreKind,
    migrate: impl FnOnce(&mut Connection) -> Result<()>,
) -> Result<()> {
    let mut conn = open_connection(path, kind)?;
    migrate(&mut conn)?;
    // Take the planner's statistics for the tables that have none for one of
    // their indexes, or that have grown or shrunk tenfold since theirs were
    // taken. The 0x10000 bit has SQLite look at every table, not only at
    // those this short-lived connection has queried. Each index of such a
    // table is read whole, for the reason `refresh_statistics` gives, so the
    // launch after an update that adds an index to a large table waits for
    // that table's statistics once.
    conn.execute_batch("PRAGMA optimize=0x10002;")?;
    close_connection(conn, path);
    Ok(())
}

impl Db {
    fn deferred(path: PathBuf, kind: StoreKind) -> Self {
        Self {
            write_tx: None,
            read_tx: None,
            lazy: Some(std::sync::Arc::new(LazyStore {
                path: path.clone(),
                opened: tokio::sync::OnceCell::new(),
                opening: tokio::sync::Mutex::new(()),
            })),
            damage: Damage::new(kind),
            path: path.into(),
            written: std::sync::Arc::default(),
            bulk: std::sync::Arc::default(),
            #[cfg(test)]
            jobs: std::sync::Arc::default(),
        }
    }

    pub fn deferred_calendar(path: PathBuf) -> Self {
        Self::deferred(path, StoreKind::Calendar)
    }
    pub fn deferred_files(path: PathBuf) -> Self {
        Self::deferred(path, StoreKind::Files)
    }

    pub fn is_open(&self) -> bool {
        self.lazy
            .as_ref()
            .is_none_or(|store| store.opened.get().is_some())
    }

    async fn ready(&self) -> Result<&Self> {
        if let Some(store) = &self.lazy {
            if store.opened.get().is_none() {
                // Keep initialization alive if its first UI caller is cancelled.
                // Otherwise a second caller could race the abandoned migration.
                let initializing = store.clone();
                // The store that opens tells of damage as this one.
                let damage = self.damage.clone();
                let written = self.written.clone();
                crate::tasks::spawn(async move {
                    // Not while the store's file is being rebuilt, and held
                    // until the store counts as opened: a rebuild closes the
                    // connections of an opened store first.
                    let _opening = initializing.opening.lock().await;
                    initializing
                        .opened
                        .get_or_try_init(|| async {
                            let path = initializing.path.clone();
                            let damage = damage.clone();
                            crate::tasks::spawn_blocking(move || Self::open_store(&path, damage))
                                .await
                                .map_err(|error| CoreError::Other(error.to_string()))?
                        })
                        .await?;
                    // What it holds is as new to those who follow it as a
                    // write is.
                    written.send_modify(|writes| *writes += 1);
                    Ok::<_, CoreError>(())
                })
                .await
                .map_err(|error| CoreError::Other(error.to_string()))??;
            }
            Ok(store.opened.get().unwrap())
        } else {
            Ok(self)
        }
    }

    /// The connection threads of an opened store: the writer, then the reader
    /// when it has a thread of its own. A deferred store that was never
    /// opened has none, so nothing here opens it.
    fn connection_threads(&self) -> Vec<(&'static str, &mpsc::Sender<Command>)> {
        let db = match &self.lazy {
            Some(store) => match store.opened.get() {
                Some(db) => db,
                None => return Vec::new(),
            },
            None => self,
        };
        let writer = db.write_tx.as_ref().unwrap();
        let reader = db.read_tx.as_ref().unwrap();
        let mut threads = vec![("writer", writer)];
        if !reader.same_channel(writer) {
            threads.push(("reader", reader));
        }
        threads
    }

    /// Run a lifecycle command on every connection thread, in queue order
    /// behind the jobs already submitted, and wait until each has run it.
    async fn on_each_connection(&self, command: fn(oneshot::Sender<()>) -> Command) -> Result<()> {
        for (_, tx) in self.connection_threads() {
            Self::on_connection(tx, command).await?;
        }
        Ok(())
    }

    async fn on_connection<T>(
        tx: &mpsc::Sender<Command>,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T> {
        let (done, wait) = oneshot::channel();
        tx.send(command(done))
            .await
            .map_err(|_| CoreError::Other("db thread gone".into()))?;
        wait.await
            .map_err(|_| CoreError::Other("db thread gone".into()))
    }

    /// Release resident connections without opening an unused product store.
    /// A subsequent job reopens its connection with the normal profile.
    pub async fn release_idle_connections(&self) -> Result<()> {
        self.on_each_connection(Command::Release).await
    }

    /// Free the page cache and the kept statements of each live connection
    /// once a burst of work is over. Connections stay open and later queries
    /// read the pages they need back from the file. A connection closed by
    /// `release_idle_connections`, or a store that was never opened, stays
    /// closed. The writer first looks at the planner's statistics, if enough
    /// has changed.
    pub async fn release_cache_memory(&self) -> Result<()> {
        self.on_each_connection(Command::ReleaseMemory).await
    }

    /// Free the pages that reading for the window left in memory if they take
    /// more than [`READ_PAGES_KEPT`], and say whether they did. The statements
    /// stay prepared: preparing them takes longer than reading the pages again.
    pub async fn release_read_pages(&self) -> Result<bool> {
        match self.connection_threads().last() {
            Some((_, reader)) => Self::on_connection(reader, Command::ReleasePages).await,
            None => Ok(false),
        }
    }

    /// Inspect currently live connections without opening a deferred store or
    /// reopening a connection released by `release_idle_connections`.
    /// SQLite reports allocated page-cache bytes, not mapped resident pages.
    pub async fn cache_usage(&self) -> Result<Vec<DbConnectionCacheUsage>> {
        let mut usage = Vec::with_capacity(2);
        for (role, tx) in self.connection_threads() {
            let (reply, wait) = oneshot::channel();
            tx.send(Command::Inspect(reply))
                .await
                .map_err(|_| CoreError::Other("db thread gone".into()))?;
            if let Some(usage_for_connection) = wait
                .await
                .map_err(|_| CoreError::Other("db thread gone".into()))??
            {
                usage.push(DbConnectionCacheUsage {
                    role,
                    usage: usage_for_connection,
                });
            }
        }
        Ok(usage)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::open_store(path, Damage::new(StoreKind::Mail))
    }

    /// Open the physically separate calendar store.
    pub fn open_calendar(path: &Path) -> Result<Self> {
        Self::open_store(path, Damage::new(StoreKind::Calendar))
    }

    pub fn open_files(path: &Path) -> Result<Self> {
        Self::open_store(path, Damage::new(StoreKind::Files))
    }

    /// Open the store `damage` is of. No connection thread sees a store that
    /// can't open, so SQLite's word of damage is taken here for it.
    fn open_store(path: &Path, damage: std::sync::Arc<Damage>) -> Result<Self> {
        // A rebuild or a start over of this store that still runs has its
        // files to itself until it ends, and this waits for it: what it has
        // built so far is not something it left.
        let _alone = repair::alone_with(path);
        // Nothing has the store open yet, so what a rebuild left can go.
        if let Err(error) = repair::tidy(path) {
            tracing::warn!(store = %damage.kind, %error, "could not clear away what a rebuild left");
        }
        let opened = match damage.kind {
            StoreKind::Mail => Self::mail_store(path, &damage),
            StoreKind::Calendar => Self::calendar_store(path, &damage),
            StoreKind::Files => Self::files_store(path, &damage),
        };
        opened.map_err(|error| damage.named(error))
    }

    fn mail_store(path: &Path, damage: &std::sync::Arc<Damage>) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Run migrations on a throwaway connection before the threads start.
        prepare_store(path, StoreKind::Mail, |conn| {
            migrations::run(conn)?;
            repo::contacts::backfill_folded(conn)
        })?;
        Self::open_mail_threads(path, STATISTICS_LOOK_INTERVAL, damage)
    }

    /// The mail store's reader and writer. The reader comes first: the writer
    /// tells it of new statistics.
    fn open_mail_threads(
        path: &Path,
        look_every: std::time::Duration,
        damage: &std::sync::Arc<Damage>,
    ) -> Result<Self> {
        let read_tx =
            spawn_conn_thread(path.to_path_buf(), "reader", StoreKind::Mail, Role::Reader)?;
        let bulk = std::sync::Arc::default();
        let write_tx = spawn_conn_thread(
            path.to_path_buf(),
            "writer",
            StoreKind::Mail,
            Role::Writer(
                StatisticsKeeper::new(Some(read_tx.clone()), look_every, damage.clone()),
                LogKeeper::new(path, std::sync::Arc::clone(&bulk)),
                Some(Box::new(bulk_index::IndexKeeper::new(
                    std::sync::Arc::clone(&bulk),
                ))),
            ),
        )?;
        Ok(Db {
            write_tx: Some(write_tx),
            read_tx: Some(read_tx),
            lazy: None,
            damage: damage.clone(),
            path: path.into(),
            written: std::sync::Arc::default(),
            bulk,
            #[cfg(test)]
            jobs: std::sync::Arc::default(),
        })
    }

    fn calendar_store(path: &Path, damage: &std::sync::Arc<Damage>) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        prepare_store(path, StoreKind::Calendar, |conn| {
            calendar_migrations::run(conn)
        })?;
        // Calendar operations are short and low-volume. One serialized
        // connection keeps the calendar independent from mailbox/FTS writes
        // while avoiding a fourth SQLite cache and a fourth dedicated thread.
        let bulk = std::sync::Arc::default();
        let write_tx = spawn_conn_thread(
            path.to_path_buf(),
            "calendar",
            StoreKind::Calendar,
            Role::Writer(
                StatisticsKeeper::new(None, STATISTICS_LOOK_INTERVAL, damage.clone()),
                LogKeeper::new(path, std::sync::Arc::clone(&bulk)),
                None,
            ),
        )?;
        Ok(Db {
            read_tx: Some(write_tx.clone()),
            write_tx: Some(write_tx),
            lazy: None,
            damage: damage.clone(),
            path: path.into(),
            written: std::sync::Arc::default(),
            bulk,
            #[cfg(test)]
            jobs: std::sync::Arc::default(),
        })
    }

    fn files_store(path: &Path, damage: &std::sync::Arc<Damage>) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        prepare_store(path, StoreKind::Files, files_migrations::run)?;
        let read_tx = spawn_conn_thread(
            path.to_path_buf(),
            "files-reader",
            StoreKind::Files,
            Role::Reader,
        )?;
        let bulk = std::sync::Arc::default();
        let write_tx = spawn_conn_thread(
            path.to_path_buf(),
            "files-writer",
            StoreKind::Files,
            Role::Writer(
                StatisticsKeeper::new(
                    Some(read_tx.clone()),
                    STATISTICS_LOOK_INTERVAL,
                    damage.clone(),
                ),
                LogKeeper::new(path, std::sync::Arc::clone(&bulk)),
                None,
            ),
        )?;
        Ok(Self {
            write_tx: Some(write_tx),
            read_tx: Some(read_tx),
            lazy: None,
            damage: damage.clone(),
            path: path.into(),
            written: std::sync::Arc::default(),
            bulk,
            #[cfg(test)]
            jobs: std::sync::Arc::default(),
        })
    }

    /// SQLite's words for this store's file if it has called the file
    /// damaged since the app started: its structure is broken, or it is no
    /// database.
    pub fn damage(&self) -> Option<String> {
        self.damage.state().found.clone()
    }

    /// Have `tell` called when SQLite calls this store's file damaged, once,
    /// and at once if it already has. A store keeps the last one given.
    pub(crate) fn on_damage(&self, tell: impl Fn() + Send + Sync + 'static) {
        let tell: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(tell);
        let found = {
            let mut state = self.damage.state();
            state.tell = Some(tell.clone());
            state.found.is_some()
        };
        if found {
            tell();
        }
    }

    /// Rebuild this store's file from what can be read of it ([`repair`]):
    /// whole, or not at all. The store's connections are closed for it. Jobs
    /// sent meanwhile wait, and then run on the store as the rebuild left it.
    pub async fn rebuild(&self) -> Result<repair::Rebuild> {
        let (path, damage) = (self.path.clone(), self.damage.clone());
        let work = move || {
            let outcome = repair::rebuild(&path, damage.kind, &damage.rebuilding);
            if matches!(outcome, Ok(repair::Rebuild::Whole(_))) {
                // A store that is whole again tells of new damage as it
                // told of its first.
                damage.state().found = None;
            }
            outcome
        };
        let outcome = match &self.lazy {
            None => self.while_closed(work).await?,
            Some(store) => {
                // No first use opens the store while its file is replaced.
                let _opening = store.opening.lock().await;
                match store.opened.get() {
                    Some(opened) => opened.while_closed(work).await?,
                    None => crate::tasks::spawn_blocking(work)
                        .await
                        .map_err(|error| CoreError::Other(error.to_string()))?,
                }
            }
        };
        // What it holds now can differ, as after a write.
        self.written.send_modify(|writes| *writes += 1);
        outcome
    }

    /// How far [`Db::rebuild`] has got, from 0 to 1. `None` while none runs.
    pub fn rebuild_progress(&self) -> Option<f32> {
        self.damage.rebuilding.so_far()
    }

    /// Do `work` while none of this opened store's threads has a connection.
    /// The writer comes to it in its turn, and only then asks the reader to
    /// close, so reads go on until the writer is ready.
    async fn while_closed<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let writer = self.write_tx.as_ref().unwrap();
        let reader = self
            .read_tx
            .clone()
            .filter(|reader| !reader.same_channel(writer));
        let (reply_tx, reply_rx) = oneshot::channel();
        let gone = || CoreError::Other("db thread gone".into());
        writer
            .send(Command::Closed(Box::new(move || {
                let (parked_tx, parked_rx) = std::sync::mpsc::channel::<()>();
                // Dropped when this returns, which lets the reader go on.
                let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
                if let Some(reader) = reader {
                    let parked = reader
                        .blocking_send(Command::Closed(Box::new(move || {
                            let _ = parked_tx.send(());
                            let _ = resume_rx.recv();
                        })))
                        .is_ok()
                        && parked_rx.recv_timeout(READER_CLOSES_WITHIN).is_ok();
                    if !parked {
                        let _ = reply_tx.send(Err(CoreError::Other(
                            "the store's reader did not close its connection".into(),
                        )));
                        return;
                    }
                }
                let _ = reply_tx.send(Ok(work()));
                drop(resume_tx);
            })))
            .await
            .map_err(|_| gone())?;
        reply_rx
            .await
            .map_err(|_| CoreError::Other("db call dropped".into()))?
    }

    async fn call<T, F>(&self, tx: &mpsc::Sender<Command>, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        #[cfg(test)]
        self.jobs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (reply_tx, reply_rx) = oneshot::channel();
        let damage = self.damage.clone();
        tx.send(Command::Run(Box::new(move |conn| {
            let _ = reply_tx.send(conn.and_then(f).map_err(|error| damage.named(error)));
        })))
        .await
        .map_err(|_| CoreError::Other("db thread gone".into()))?;
        reply_rx
            .await
            .map_err(|_| CoreError::Other("db call dropped".into()))?
    }

    #[cfg(all(test, desktop))]
    pub(crate) fn jobs(&self) -> usize {
        self.jobs.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Run a write (or transactional) closure on the writer connection.
    pub async fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        self.write_telling(move |conn| f(conn).map(|value| (value, true)))
            .await
    }

    /// As [`Db::write`], for a job that says besides its result whether those
    /// who follow the [writes](Db::writes) have anything new to look at. A
    /// check that found nothing new wakes none of them that way. A job that
    /// failed may have written, so they look after it.
    pub(crate) async fn write_telling<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<(T, bool)> + Send + 'static,
    {
        let db = self.ready().await?;
        let written = self.written.clone();
        let write = move |conn: &mut Connection| {
            let result = f(conn);
            if result.as_ref().is_err_and(repair::out_of_room) {
                // Deleting mail takes room too, which the log can give back.
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            }
            if !matches!(result, Ok((_, false))) {
                written.send_modify(|writes| *writes += 1);
            }
            result.map(|(value, _)| value)
        };
        db.call(db.write_tx.as_ref().unwrap(), write).await
    }

    /// A download starts to write to the mail store in bulk, until what this returns is dropped.
    /// The log may get longer meanwhile.
    pub(crate) fn bulk_writes(&self) -> BulkWrites {
        self.bulk.downloads.fetch_add(1, Ordering::Relaxed);
        BulkWrites(self.bulk.clone())
    }

    /// A download waits here before each of its writes in bulk, for as long
    /// as the end of a long log takes to copy.
    pub(crate) async fn bulk_turn(&self) {
        // The other end is this store's own, so it can't be gone.
        let _ = self.bulk.wait.subscribe().wait_for(|wait| !wait).await;
    }

    /// Follows the writes to the store from now on: their number, which
    /// changes once each is done, but not for those that say through
    /// [`Db::write_telling`] that they changed nothing to look at.
    pub(crate) fn writes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.written.subscribe()
    }

    /// Run `f` in one transaction whose commit has reached stable storage when
    /// this returns. The store normally commits with `synchronous=NORMAL`,
    /// which a power loss can undo; this is for commits that let a server
    /// drop its own copy of the data.
    pub async fn write_durable<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Transaction) -> Result<T> + Send + 'static,
    {
        self.write(move |conn| {
            // The level can only change outside a transaction.
            let previous: i64 = conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
            conn.pragma_update(None, "synchronous", "FULL")?;
            let result = conn.transaction().map_err(Into::into).and_then(|tx| {
                let value = f(&tx)?;
                tx.commit()?;
                Ok(value)
            });
            // Once the commit stands, failing to restore the usual level only
            // costs speed; reporting an error would misstate the commit.
            if let Err(error) = conn.pragma_update(None, "synchronous", previous) {
                tracing::warn!(%error, "could not restore the database sync level");
            }
            result
        })
        .await
    }

    /// Run a read-only closure on the reader connection.
    pub async fn read<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let db = self.ready().await?;
        db.call(db.read_tx.as_ref().unwrap(), f).await
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use rusqlite::{Connection, params};

    /// In-memory DB with all migrations applied.
    pub fn conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        super::migrations::run(&mut c).unwrap();
        c
    }

    /// In-memory DB with the standalone calendar schema applied.
    pub fn calendar_conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        c.pragma_update(None, "foreign_keys", "ON").unwrap();
        super::calendar_migrations::run(&mut c).unwrap();
        c
    }

    /// Wait until a started core has sorted the conversations it found, which
    /// it does once and then tells of. A test that listens for events and
    /// adds mail after the start could otherwise hear of it too.
    pub async fn sorted_after_start(core: &crate::Core) {
        while !core
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM route_cache
                                   WHERE sender_domain = '__routing_backfill__')",
                    [],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap()
        {
            tokio::task::yield_now().await;
        }
    }

    /// Settings of a test account that connects with TLS.
    pub fn account_settings() -> crate::models::AccountSettings {
        use crate::models::{AccountSettings, ConnectionSecurity, MailConnectionSettings};
        AccountSettings::new(MailConnectionSettings::new(
            ConnectionSecurity::Tls,
            ConnectionSecurity::Tls,
        ))
    }

    /// Stores the settings of `config`, which its worker reads.
    pub async fn store_settings(db: &super::Db, config: &crate::models::AccountConfig) {
        let (id, settings) = (config.id, config.settings.clone());
        db.write(move |conn| super::repo::accounts::set_settings(conn, id, &settings))
            .await
            .unwrap();
    }

    /// Account 1 with an inbox folder 1, the minimum most repos need.
    pub fn seed_account(c: &Connection) {
        c.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (1,'me@test.dev','generic','password','me','h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (1,1,'INBOX','inbox')",
            [],
        )
        .unwrap();
    }

    /// Folders of account 1 inside Trash and Spam, as IMAP and JMAP have them,
    /// and others that only look like them: 2 to 4 are in Trash, 5, 6 and 11
    /// in Spam, 7 to 10 in neither. The archive in Trash keeps the folder in
    /// it, and 11 was a JMAP folder that the server has no more.
    pub fn seed_folders_inside_trash(c: &Connection) {
        c.execute_batch(
            "INSERT INTO folders (id, account_id, path, delimiter, role, jmap_id, parent_id)
             VALUES (2, 1, 'Trash', '/', 'trash', NULL, NULL),
                    (3, 1, 'Trash/Old project', '/', NULL, NULL, 2),
                    (4, 1, 'Trash/Old project/2024', '/', NULL, NULL, 3),
                    (5, 1, 'Junk', '/', 'spam', 'junk', NULL),
                    (6, 1, 'Junk / Offers', '/', NULL, 'offers', 5),
                    (7, 1, 'Trash bags', '/', NULL, NULL, NULL),
                    (8, 1, 'Trash/Archive', '/', 'archive', NULL, 2),
                    (9, 1, 'Projects', '/', NULL, NULL, NULL),
                    (10, 1, 'Trash/Archive/2024', '/', NULL, NULL, 8),
                    (11, 1, 'Junk / Old', '/', NULL, NULL, 5);",
        )
        .unwrap();
    }

    /// Makes account `id` a mailbox shared with another account.
    pub fn share_account(c: &Connection, id: i64) {
        c.execute(
            "UPDATE accounts SET settings_json = json_set(settings_json,
                 '$.connection.oauthLoginEmail', 'owner@test.dev') WHERE id = ?1",
            [id],
        )
        .unwrap();
    }

    /// One incoming message in its own thread; returns (thread_id, message_id).
    pub fn seed_message(
        c: &Connection,
        from_addr: &str,
        subject: &str,
        is_automated: bool,
    ) -> (i64, i64) {
        c.execute(
            "INSERT INTO threads (account_id, subject_norm, unread_count, last_message_at)
             VALUES (1, ?1, 1, 1000)",
            params![subject.to_lowercase()],
        )
        .unwrap();
        let thread_id = c.last_insert_rowid();
        c.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read, is_automated, is_draft, is_outgoing)
             VALUES (?1, 1, 1, ?1, 'mid-' || ?1, ?2, ?3, 1000, 0, ?4, 0, 0)",
            params![thread_id, subject, from_addr, is_automated as i64],
        )
        .unwrap();
        let msg_id = c.last_insert_rowid();
        (thread_id, msg_id)
    }

    /// The kind of each queued action, and whether the app made it by itself
    /// (see `repo::actions::note_automatic`), in the order they were made.
    pub fn queued(c: &Connection) -> Vec<(String, bool)> {
        c.prepare(
            "SELECT kind, COALESCE(json_extract(payload, '$.automatic'), 0)
             FROM pending_actions ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }
}

#[cfg(test)]
mod slow_statement_tests {
    use super::{report_slow_statements, statement_shape};
    use rusqlite::Connection;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn a_reported_statement_keeps_its_shape_and_not_its_quoted_values() {
        assert_eq!(
            statement_shape(
                "SELECT id\n  FROM messages\n  WHERE subject = 'It''s ''here''' AND folder_id = ?1\n"
            ),
            "SELECT id FROM messages WHERE subject = '?' AND folder_id = ?1"
        );
        assert_eq!(statement_shape("SELECT '' || 'né'"), "SELECT '?' || '?'");
        let long = statement_shape(&format!("SELECT {}1", "1, ".repeat(400)));
        assert_eq!(long.chars().count(), 401);
        assert!(long.ends_with("1, 1, …"), "{long}");
    }

    #[test]
    fn statements_as_slow_as_asked_are_reported_with_their_scans() {
        let reports = Arc::new(Mutex::new(Vec::new()));
        let watched = |slow: Duration| {
            let mut conn = Connection::open_in_memory().unwrap();
            let kept = Arc::clone(&reports);
            report_slow_statements(&mut conn, slow, move |shape, _, scanned, runs| {
                kept.lock().unwrap().push((shape.to_owned(), scanned, runs));
            })
            .unwrap();
            conn.execute_batch(
                "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT);
                 INSERT INTO notes (body) VALUES ('first'), ('second'), ('third');",
            )
            .unwrap();
            reports.lock().unwrap().clear();
            let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
            assert_eq!(count("SELECT COUNT(*) FROM notes WHERE body = 'second'"), 1);
            assert_eq!(count("SELECT COUNT(*) FROM notes WHERE id = 2"), 1);
            let mut all = conn.prepare("SELECT body FROM notes").unwrap();
            for _ in 0..2 {
                assert_eq!(all.query_map([], |_| Ok(())).unwrap().count(), 3);
            }
            std::mem::take(&mut *reports.lock().unwrap())
        };

        let all = watched(Duration::ZERO);
        assert_eq!(all.len(), 4, "{all:?}");
        // The first read every row to find its note, the second went to it.
        assert_eq!(all[0].0, "SELECT COUNT(*) FROM notes WHERE body = '?'");
        assert!(all[0].1 > 0, "{all:?}");
        assert_eq!(
            all[1],
            ("SELECT COUNT(*) FROM notes WHERE id = 2".to_owned(), 0, 1)
        );
        // The second run of a kept statement comes with the first one's steps.
        assert_eq!((all[2].2, all[3].2), (1, 2), "{all:?}");
        assert_eq!(all[3].1, 2 * all[2].1, "{all:?}");

        assert!(watched(Duration::from_secs(3600)).is_empty());
    }
}

#[cfg(test)]
mod connection_profile_tests {
    use super::{
        BULK_LOG_HELD, BULK_LOG_PAGES, BUSY_TIMEOUT, Command, Copier, Damage, Db, LOG_AT_MOST,
        LOG_PAGES, LONGEST_LOG_LEFT, LogPages, STATISTICS_FIRST_LOOK, STATISTICS_LOOK_ROWS,
        StatisticsKeeper, StoreKind, log_pages, pinned_reader, refresh_statistics, repair,
        sqlite_cache_usage, statistics,
    };
    use rusqlite::config::DbConfig;
    use rusqlite::{Connection, StatementStatus};
    use std::time::Duration;

    #[tokio::test]
    async fn cache_diagnostic_tracks_live_connections_without_reopening_them() {
        let temp = tempfile::tempdir().unwrap();
        let deferred = Db::deferred_files(temp.path().join("files.db"));
        assert!(deferred.cache_usage().await.unwrap().is_empty());
        assert!(!temp.path().join("files.db").exists());

        let mail = Db::open(&temp.path().join("mail.db")).unwrap();
        let usage = mail.cache_usage().await.unwrap();
        assert_eq!(usage.len(), 2);
        assert_eq!(usage[0].role, "writer");
        assert_eq!(usage[1].role, "reader");
        for connection in usage {
            assert!(connection.usage.cache_bytes > 0);
            assert_eq!(
                connection.usage.cache_limit_kib,
                if connection.role == "reader" {
                    2_048
                } else {
                    8_192
                }
            );
            assert_eq!(
                connection.usage.mmap_limit_bytes,
                if connection.role == "reader" {
                    2_097_152
                } else {
                    8_388_608
                }
            );
        }
        mail.release_idle_connections().await.unwrap();
        assert!(mail.cache_usage().await.unwrap().is_empty());

        let calendar = Db::deferred_calendar(temp.path().join("calendar.db"));
        assert!(calendar.cache_usage().await.unwrap().is_empty());
        calendar.read(|_| Ok(())).await.unwrap();
        let usage = calendar.cache_usage().await.unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].usage.cache_limit_kib, 2_048);
        assert_eq!(usage[0].usage.mmap_limit_bytes, 0);
    }

    fn scan_cache_probe(conn: &mut rusqlite::Connection) -> crate::error::Result<i64> {
        Ok(conn.query_row(
            "SELECT sum(length(hex(body))) FROM cache_probe",
            [],
            |row| row.get(0),
        )?)
    }

    #[tokio::test]
    async fn releasing_cache_memory_empties_caches_and_keeps_connections_open() {
        let temp = tempfile::tempdir().unwrap();
        let mail = Db::open(&temp.path().join("mail.db")).unwrap();
        // 4 MiB of rows, one per page, warm both caches. The reader maps the
        // first 2 MiB of the file, and a cache holds only what isn't mapped.
        mail.write(|conn| {
            conn.execute_batch(
                "CREATE TABLE cache_probe(body BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1024)
                 INSERT INTO cache_probe SELECT randomblob(3000) FROM n;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        // So much new mail brings new statistics, for which the reader opens
        // again. The rows change without that.
        mail.release_cache_memory().await.unwrap();
        mail.write(
            |conn| Ok(conn.execute_batch("UPDATE cache_probe SET body = randomblob(3000)")?),
        )
        .await
        .unwrap();
        mail.read(scan_cache_probe).await.unwrap();
        let warm = mail.cache_usage().await.unwrap();
        assert_eq!(warm.len(), 2);
        assert!(
            warm.iter()
                .all(|connection| connection.usage.cache_bytes > 1 << 20),
            "{warm:?}"
        );

        mail.release_cache_memory().await.unwrap();
        let released = mail.cache_usage().await.unwrap();
        assert_eq!(released.len(), 2, "both connections stay open");
        assert!(
            released
                .iter()
                .all(|connection| connection.usage.cache_bytes < 64 << 10),
            "{released:?}"
        );
        assert_eq!(mail.read(scan_cache_probe).await.unwrap(), 1024 * 6_000);

        // Neither a closed connection nor an unopened store is opened again.
        mail.release_idle_connections().await.unwrap();
        mail.release_cache_memory().await.unwrap();
        assert!(mail.cache_usage().await.unwrap().is_empty());
        let files = Db::deferred_files(temp.path().join("files.db"));
        files.release_cache_memory().await.unwrap();
        assert!(!files.is_open());
        assert!(!temp.path().join("files.db").exists());
    }

    #[tokio::test]
    async fn an_idle_window_frees_many_read_pages_and_keeps_the_statements() {
        let temp = tempfile::tempdir().unwrap();
        let mail = Db::open(&temp.path().join("mail.db")).unwrap();
        mail.write(|conn| {
            Ok(conn.execute_batch(
                "CREATE TABLE cache_probe(body BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1024)
                 INSERT INTO cache_probe SELECT randomblob(3000) FROM n;",
            )?)
        })
        .await
        .unwrap();
        // How often the statement ran since it was prepared.
        let look_up = |conn: &mut Connection| {
            let mut statement = conn.prepare_cached("SELECT COUNT(*) FROM messages")?;
            let runs = statement.get_status(StatementStatus::Run);
            statement.query_row([], |row| row.get::<_, i64>(0))?;
            Ok(runs)
        };
        assert_eq!(mail.read(look_up).await.unwrap(), 0);
        // The few pages of a click stay.
        assert!(!mail.release_read_pages().await.unwrap());
        mail.read(scan_cache_probe).await.unwrap();
        assert!(mail.release_read_pages().await.unwrap());
        assert!(!mail.release_read_pages().await.unwrap());
        assert!(mail.read(look_up).await.unwrap() > 0);
        // A closed connection stays closed.
        mail.release_idle_connections().await.unwrap();
        assert!(!mail.release_read_pages().await.unwrap());
        assert!(mail.cache_usage().await.unwrap().is_empty());
    }

    /// A store that was empty at the launch has the planner's statistics of
    /// its mail once the first sync is over, and its reader plans with them.
    #[tokio::test]
    async fn statistics_are_taken_once_a_store_that_filled_comes_to_rest() {
        let temp = tempfile::tempdir().unwrap();
        let db = Db::open(&temp.path().join("mail.db")).unwrap();
        let known = |conn: &mut Connection| Ok(rows_in_statistics(conn));
        let grow_to = |rows| {
            db.write(move |conn| {
                grow(conn, rows);
                Ok(())
            })
        };
        grow_to(100).await.unwrap();
        db.release_cache_memory().await.unwrap();
        assert_eq!(db.read(known).await.unwrap(), Some(100));
        // Changes made by a connection that closed before it count too.
        grow_to(10_000).await.unwrap();
        db.release_idle_connections().await.unwrap();
        db.write(|_| Ok(())).await.unwrap();
        db.release_cache_memory().await.unwrap();
        assert_eq!(db.read(known).await.unwrap(), Some(10_000));
    }

    /// Storing mail runs the same statements for each message, so the writer
    /// keeps them prepared until its memory is wanted back. SQLite would
    /// prepare this one again for each: it may plan by whether an account's
    /// id is 0 or 1.
    #[tokio::test]
    async fn the_writer_keeps_its_statements_until_a_release() {
        let temp = tempfile::tempdir().unwrap();
        let mail = Db::open(&temp.path().join("mail.db")).unwrap();
        // How often the statement ran and was prepared again until now.
        let look_up = |conn: &mut Connection| {
            let mut statement = conn.prepare_cached(
                "SELECT id FROM messages WHERE account_id = ?1 AND message_id = ?2
                 ORDER BY uid IS NULL DESC, id LIMIT 1",
            )?;
            let status = [StatementStatus::Run, StatementStatus::RePrepare]
                .map(|status| statement.get_status(status));
            statement.exists(rusqlite::params![1, "plans@example.com"])?;
            Ok(status)
        };
        for runs in 0..3 {
            assert_eq!(mail.write(look_up).await.unwrap(), [runs, 0]);
        }
        mail.release_cache_memory().await.unwrap();
        assert_eq!(mail.write(look_up).await.unwrap(), [0, 0]);
    }

    /// Waits until the whole log is copied, which the writer has done beside it.
    async fn copied(mail: &Db) {
        let asked = std::time::Instant::now();
        while mail
            .write(|conn| Ok(log_pages(conn).to_copy))
            .await
            .unwrap()
            > 0
        {
            assert!(asked.elapsed() < BUSY_TIMEOUT, "the log is never copied");
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }

    /// Whoever waits for the writer after a large change, such as thousands of
    /// messages that left the server, doesn't also wait for the log's copy.
    #[tokio::test]
    async fn no_commit_copies_the_log() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let mail = Db::open(&path).unwrap();
        for rows in [0, 5_000, 20_000, 1_500] {
            let to_copy = mail
                .write(move |conn| {
                    conn.execute_batch("CREATE TABLE IF NOT EXISTS log_probe(body BLOB)")?;
                    conn.execute(
                        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                         INSERT INTO log_probe SELECT randomblob(4000) FROM n WHERE ?1 > 0",
                        [rows],
                    )?;
                    Ok(log_pages(conn).to_copy)
                })
                .await
                .unwrap();
            assert!(to_copy >= rows, "{to_copy} of {rows}");
            if rows >= LOG_PAGES {
                copied(&mail).await;
            }
        }
        // The rest cuts off what is left of the log's file.
        let asked = std::time::Instant::now();
        while repair::beside(&path, "-wal")
            .metadata()
            .is_ok_and(|log| log.len() > 0)
        {
            assert!(asked.elapsed() < BUSY_TIMEOUT, "the log is never cut off");
            mail.release_cache_memory().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }

    #[test]
    fn a_connection_of_its_own_copies_the_log_if_it_can() {
        use Copier::{Beside, ByWriter, Nobody};
        for (pages, to_copy, in_bulk, waited, copy) in [
            (999, 999, false, true, Nobody),
            (1_000, 1_000, false, false, Beside),
            (40_000, 40_000, false, false, Beside),
            // Others kept writing during each copy.
            (16_000, 999, false, false, ByWriter),
            (16_000, 0, false, false, Nobody),
            (7_999, 7_999, true, false, Nobody),
            (7_999, 1, true, true, Beside),
            (8_000, 1, true, false, Beside),
            (16_000, 1, true, false, Beside),
            (8_000, 0, true, true, Nobody),
        ] {
            let log = LogPages { pages, to_copy };
            assert_eq!(log.copy(in_bulk, waited), copy, "{to_copy} of {pages}");
        }
    }

    /// A bulk download has the log copied less often, and the log goes once
    /// the store rests after it.
    #[tokio::test]
    async fn a_bulk_download_lets_the_log_grow_until_the_store_rests() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let log = || std::fs::metadata(repair::beside(&path, "-wal")).map_or(0, |log| log.len());
        // Each row takes a page of its own.
        let fill = |conn: &mut rusqlite::Connection| {
            conn.execute_batch(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1500)
                 INSERT INTO log_probe SELECT randomblob(4000) FROM n;",
            )?;
            Ok(())
        };
        let mail = Db::open(&path).unwrap();
        mail.write(|conn| Ok(conn.execute_batch("CREATE TABLE log_probe(body BLOB)")?))
            .await
            .unwrap();
        for _ in 0..3 {
            mail.write(fill).await.unwrap();
            copied(&mail).await;
        }
        assert!(log() < 3_000 * 4_096, "the log starts again each time");

        let texts = mail.bulk_writes();
        let history = mail.bulk_writes();
        for _ in 0..3 {
            mail.write(fill).await.unwrap();
        }
        let long = log();
        assert!(long > 4_500 * 4_096);
        drop(history);
        mail.release_cache_memory().await.unwrap();
        assert!(log() >= long, "the texts still come");
        mail.release_idle_connections().await.unwrap();
        mail.write(fill).await.unwrap();
        for _ in 0..2 {
            let left = mail.write(|conn| Ok(log_pages(conn).to_copy)).await;
            assert!(
                left.unwrap() >= 1_500,
                "a connection opened meanwhile lets it grow too"
            );
        }
        drop(texts);
        copied(&mail).await;

        // A reader holds the log only while it has something not yet copied.
        mail.write(|conn| Ok(conn.execute("INSERT INTO log_probe VALUES (x'00')", [])?))
            .await
            .unwrap();
        let reading = pinned_reader(&path).unwrap();
        let asked = std::time::Instant::now();
        mail.release_cache_memory().await.unwrap();
        assert!(asked.elapsed() < BUSY_TIMEOUT, "nothing waits for a reader");
        assert!(log() > 0);
        drop(reading);
        mail.release_cache_memory().await.unwrap();
        assert_eq!(log(), 0);
        let rows = mail
            .read(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM log_probe", [], |row| {
                    row.get::<_, i64>(0)
                })?)
            })
            .await
            .unwrap();
        assert_eq!(rows, 7 * 1_500 + 1);
    }

    /// The downloads go on during a long copy, and wait for a short one or once
    /// the log gets too long because more keeps coming than is copied.
    #[test]
    fn downloads_wait_for_the_end_of_a_long_log() {
        for (pages, to_copy, held) in [
            (500, 500, false),
            (7_999, 10, false),
            (8_000, 8_000, false),
            (9_000, 1_001, false),
            (9_000, 1_000, true),
            (11_999, 4_000, false),
            (12_000, 4_000, true),
            (15_000, 15_000, true),
        ] {
            let log = LogPages { pages, to_copy };
            assert_eq!(log.holds_downloads(), held, "{to_copy} of {pages}");
        }
        const { assert!(BULK_LOG_PAGES < BULK_LOG_HELD && BULK_LOG_HELD < LOG_AT_MOST) };
    }

    /// A connection of its own copies a long log while the writer goes on, and
    /// the log starts again after that.
    #[tokio::test]
    async fn a_long_log_is_copied_beside_the_writer() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let log = || std::fs::metadata(repair::beside(&path, "-wal")).map_or(0, |log| log.len());
        let fill = |rows: i64| {
            move |conn: &mut rusqlite::Connection| {
                conn.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                     INSERT INTO log_probe SELECT randomblob(4000) FROM n",
                    [rows],
                )?;
                Ok(log_pages(conn).to_copy)
            }
        };
        let mail = Db::open(&path).unwrap();
        mail.write(|conn| Ok(conn.execute_batch("CREATE TABLE log_probe(body BLOB)")?))
            .await
            .unwrap();
        let texts = mail.bulk_writes();
        let mut rows = 0;
        for _ in 0..3 {
            assert!(mail.write(fill(2_500)).await.unwrap() >= 2_500);
            rows += 2_500;
        }
        // Long enough now, so it's copied while the next ones come.
        for more in [1_000, 1] {
            mail.write(fill(more)).await.unwrap();
            rows += more;
        }
        let asked = std::time::Instant::now();
        while mail
            .write(|conn| Ok(log_pages(conn).to_copy))
            .await
            .unwrap()
            > 0
        {
            assert!(asked.elapsed() < BUSY_TIMEOUT, "the log is never copied");
            mail.bulk_turn().await;
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        let long = log();
        assert!(long > 8_000 * 4_096);
        mail.write(fill(2_500)).await.unwrap();
        rows += 2_500;
        assert_eq!(log(), long, "the log starts again");

        drop(texts);
        let asked = std::time::Instant::now();
        while log() > 0 {
            assert!(asked.elapsed() < BUSY_TIMEOUT, "the log is never cut off");
            mail.release_cache_memory().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let kept = mail
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM log_probe), integrity_check
                     FROM pragma_integrity_check",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(kept, (rows, "ok".to_owned()));
    }

    /// Neither a launch nor a view that gives its store back waits for the
    /// disk to take the log in, unless the log got long.
    #[tokio::test]
    async fn closing_connections_leaves_a_short_log() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let log = || std::fs::metadata(repair::beside(&path, "-wal")).map_or(0, |log| log.len());
        let rows = |conn: &mut rusqlite::Connection| {
            Ok(conn.query_row("SELECT COUNT(*) FROM log_probe", [], |row| {
                row.get::<_, i64>(0)
            })?)
        };
        let fill = |rows: i64| {
            move |conn: &mut rusqlite::Connection| {
                conn.execute(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                     INSERT INTO log_probe SELECT randomblob(4000) FROM n",
                    [rows],
                )?;
                Ok(())
            }
        };

        let mail = Db::open(&path).unwrap();
        mail.write(|conn| Ok(conn.execute_batch("CREATE TABLE log_probe(body BLOB)")?))
            .await
            .unwrap();
        mail.write(fill(1)).await.unwrap();
        mail.release_idle_connections().await.unwrap();
        let left = log();
        assert!(left > 0, "the view that closed left the log");
        drop(mail);

        let mail = Db::open(&path).unwrap();
        assert!(log() >= left, "the launch left it too");
        assert_eq!(mail.read(rows).await.unwrap(), 1);

        mail.write(fill(5_000)).await.unwrap();
        assert!(log() > LONGEST_LOG_LEFT);
        mail.release_idle_connections().await.unwrap();
        assert_eq!(log(), 0, "a long log goes with the last connection");
        assert_eq!(mail.read(rows).await.unwrap(), 5_001);

        let full = mail.write(|conn| {
            conn.execute("INSERT INTO log_probe VALUES ('fits')", [])?;
            // SQLite reports a store at its limit as it does a full device.
            let pages: i64 = conn.pragma_query_value(None, "page_count", |row| row.get(0))?;
            conn.pragma_update(None, "max_page_count", pages)?;
            conn.execute("INSERT INTO log_probe VALUES (zeroblob(1 << 20))", [])?;
            Ok(())
        });
        assert!(repair::out_of_room(&full.await.unwrap_err()));
        assert_eq!(log(), 0, "a full device gets the log's room back");
        assert_eq!(mail.read(rows).await.unwrap(), 5_002);
    }

    #[tokio::test]
    async fn deferred_store_opens_once_and_releases_without_losing_writes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("files.db");
        let db = Db::deferred_files(path.clone());
        db.release_idle_connections().await.unwrap();
        assert!(!path.exists());
        assert!(!db.is_open());
        let (left, right) = tokio::join!(
            db.read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?)),
            db.read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?)),
        );
        assert_eq!(left.unwrap(), right.unwrap());
        db.write(|conn| {
            conn.execute_batch(
                "CREATE TABLE lifecycle_test(value INTEGER); INSERT INTO lifecycle_test VALUES(7);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        db.release_idle_connections().await.unwrap();
        let value = db
            .read(|conn| {
                Ok(conn.query_row("SELECT value FROM lifecycle_test", [], |r| {
                    r.get::<_, i64>(0)
                })?)
            })
            .await
            .unwrap();
        assert_eq!(value, 7);
        assert!(
            db.read(|conn| {
                conn.execute("DELETE FROM lifecycle_test", [])?;
                Ok(())
            })
            .await
            .is_err()
        );
        db.write(|conn| {
            conn.execute("UPDATE lifecycle_test SET value=9", [])?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(
            db.read(
                |conn| Ok(conn.query_row("SELECT value FROM lifecycle_test", [], |r| r
                    .get::<_, i64>(0))?)
            )
            .await
            .unwrap(),
            9
        );
    }

    #[tokio::test]
    async fn deferred_calendar_retries_after_an_open_failure() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("calendar.db");
        std::fs::create_dir(&path).unwrap();
        let db = Db::deferred_calendar(path.clone());
        assert!(db.read(|_| Ok(())).await.is_err());
        std::fs::remove_dir(&path).unwrap();
        db.read(|conn| {
            assert!(conn.is_autocommit());
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mail_reader_is_query_only_and_uses_the_bounded_cache_profile() {
        let temp = tempfile::tempdir().unwrap();
        let db = Db::open(&temp.path().join("mail.db")).unwrap();

        let (query_only, mmap_size, cache_size, defensive, trusted_schema): (
            i64,
            i64,
            i64,
            bool,
            i64,
        ) = db
            .read(|conn| {
                Ok((
                    conn.pragma_query_value(None, "query_only", |row| row.get(0))?,
                    conn.pragma_query_value(None, "mmap_size", |row| row.get(0))?,
                    conn.pragma_query_value(None, "cache_size", |row| row.get(0))?,
                    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?,
                    conn.pragma_query_value(None, "trusted_schema", |row| row.get(0))?,
                ))
            })
            .await
            .unwrap();

        assert_eq!(query_only, 1);
        assert_eq!(mmap_size, 2_097_152);
        assert_eq!(cache_size, -2_048);
        assert!(defensive);
        assert_eq!(trusted_schema, 0);
        assert!(
            db.read(|conn| {
                conn.execute("DELETE FROM app_settings", [])?;
                Ok(())
            })
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn calendar_store_uses_the_small_cache_profile() {
        let temp = tempfile::tempdir().unwrap();
        let db = Db::open_calendar(&temp.path().join("calendar.db")).unwrap();

        let cache_size: i64 = db
            .read(|conn| Ok(conn.pragma_query_value(None, "cache_size", |row| row.get(0))?))
            .await
            .unwrap();

        assert_eq!(cache_size, -2_048);
    }

    #[test]
    fn bundled_sqlite_allocates_cache_pages_as_queries_need_them() {
        let conn = Connection::open_in_memory().unwrap();
        let options = conn
            .prepare("PRAGMA compile_options")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();

        // Set through LIBSQLITE3_FLAGS in .cargo/config.toml.
        let initsz = "DEFAULT_PCACHE_INITSZ=0";
        assert!(options.iter().any(|built| built == initsz), "{options:?}");
    }

    #[test]
    fn bundled_sqlite_plans_without_samples_of_column_values() {
        let conn = Connection::open_in_memory().unwrap();
        // Taken out through LIBSQLITE3_FLAGS in .cargo/config.toml.
        let samples: bool = conn
            .query_row(
                "SELECT sqlite_compileoption_used('ENABLE_STAT4')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!samples);
    }

    /// A table with an index, grown to `rows` rows, beside an empty table
    /// without one: SQLite analyzes that one at every refresh, to no effect.
    fn grow(conn: &Connection, rows: i64) {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS things (id INTEGER PRIMARY KEY, kind INTEGER);
             CREATE INDEX IF NOT EXISTS things_kind ON things (kind);
             CREATE TABLE IF NOT EXISTS spares (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
        conn.execute(
            "WITH RECURSIVE n(i) AS (
                 SELECT (SELECT COUNT(*) FROM things) UNION ALL SELECT i + 1 FROM n WHERE i < ?1 - 1
             )
             INSERT INTO things SELECT i, i % 7 FROM n WHERE i < ?1",
            [rows],
        )
        .unwrap();
    }

    /// The rows the planner's statistics give the table of [`grow`], if any
    /// were taken.
    fn rows_in_statistics(conn: &Connection) -> Option<i64> {
        let (_, _, counts) = statistics(conn)
            .unwrap()
            .into_iter()
            .find(|(_, index, _)| index.as_deref() == Some("things_kind"))?;
        counts?.split(' ').next()?.parse().ok()
    }

    #[test]
    fn statistics_are_taken_for_a_table_without_any_and_again_once_it_has_grown() {
        let conn = Connection::open_in_memory().unwrap();
        grow(&conn, 0);
        assert!(!refresh_statistics(&conn).unwrap());
        assert_eq!(rows_in_statistics(&conn), None);

        grow(&conn, 100);
        assert!(refresh_statistics(&conn).unwrap());
        assert_eq!(rows_in_statistics(&conn), Some(100));
        assert!(!refresh_statistics(&conn).unwrap());

        // SQLite takes them again past a tenfold change, which it judges
        // from the shape of the table.
        grow(&conn, 10_000);
        assert!(refresh_statistics(&conn).unwrap());
        assert_eq!(rows_in_statistics(&conn), Some(10_000));
        assert!(!refresh_statistics(&conn).unwrap());
    }

    #[test]
    fn a_writer_looks_at_the_statistics_now_and_then_and_tells_the_reader_of_new_ones() {
        let conn = Connection::open_in_memory().unwrap();
        grow(&conn, 100);
        let (reader, mut told) = tokio::sync::mpsc::channel(4);

        // The last look was a moment ago.
        let mut keeper = StatisticsKeeper::new(
            Some(reader),
            Duration::from_secs(3_600),
            Damage::new(StoreKind::Mail),
        );
        keeper.after_job(&conn);
        assert_eq!(rows_in_statistics(&conn), None);
        assert!(told.try_recv().is_err());

        keeper.look_every = Duration::ZERO;
        keeper.after_job(&conn);
        assert_eq!(rows_in_statistics(&conn), Some(100));
        assert!(matches!(told.try_recv(), Ok(Command::Release(_))));
        // The store is growing, so the next look is soon.
        assert_eq!(keeper.wait, STATISTICS_FIRST_LOOK);

        // Without a change it doesn't look.
        let looked = keeper.looked;
        keeper.after_job(&conn);
        assert_eq!(keeper.looked, looked);

        // The statistics still hold: the reader keeps its connection.
        conn.execute("UPDATE things SET kind = 7 WHERE id = 1", [])
            .unwrap();
        keeper.after_job(&conn);
        assert!(keeper.looked > looked);
        assert!(told.try_recv().is_err());
        assert_eq!(keeper.wait, STATISTICS_FIRST_LOOK * 2);

        // At rest it looks once enough has changed, counting what earlier
        // connections changed.
        let looked = keeper.looked;
        let few = i64::try_from(STATISTICS_LOOK_ROWS).unwrap() - 1;
        conn.execute("UPDATE things SET kind = 8 WHERE id < ?1", [few])
            .unwrap();
        keeper.at_rest(&conn);
        assert_eq!(keeper.looked, looked);
        keeper.unseen = 1;
        keeper.at_rest(&conn);
        assert!(keeper.looked > looked);
        assert_eq!(keeper.unseen, 0);
    }

    #[test]
    fn a_look_at_the_statistics_keeps_none_of_the_pages_it_read() {
        let temp = tempfile::tempdir().unwrap();
        let conn = Connection::open(temp.path().join("mail.db")).unwrap();
        grow(&conn, 20_000);
        conn.release_memory().unwrap();
        let kept = || sqlite_cache_usage(&conn).unwrap().cache_bytes;

        assert!(refresh_statistics(&conn).unwrap());
        assert!(kept() > 64 << 10);

        let mut keeper = StatisticsKeeper::new(None, Duration::ZERO, Damage::new(StoreKind::Mail));
        let looked = keeper.looked;
        keeper.after_job(&conn);
        assert!(keeper.looked > looked);
        assert!(kept() < 64 << 10);
    }

    #[tokio::test]
    async fn the_mail_store_takes_statistics_as_it_fills_and_its_reader_opens_with_them() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        drop(Db::open(&path).unwrap());
        // A writer that looks after each of its jobs.
        let db =
            Db::open_mail_threads(&path, Duration::ZERO, &Damage::new(StoreKind::Mail)).unwrap();
        /// The statistics rows of the folders table.
        fn of_folders(conn: &mut Connection) -> crate::error::Result<usize> {
            let rows = statistics(conn)?;
            Ok(rows.iter().filter(|(table, ..)| table == "folders").count())
        }
        assert_eq!(db.read(of_folders).await.unwrap(), 0);

        db.write(|conn| {
            super::testutil::seed_account(conn);
            Ok(())
        })
        .await
        .unwrap();
        // The writer looks once the job has answered. A second job is behind
        // that look.
        db.write(|_| Ok(())).await.unwrap();
        let live = db.cache_usage().await.unwrap();
        assert_eq!(
            live.iter().map(|usage| usage.role).collect::<Vec<_>>(),
            ["writer"]
        );
        assert!(db.read(of_folders).await.unwrap() > 0);
        assert_eq!(db.cache_usage().await.unwrap().len(), 2);
    }
}

#[cfg(test)]
mod damage_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Counts how often a store tells of its damage.
    fn told(db: &Db) -> Arc<AtomicUsize> {
        let told = Arc::new(AtomicUsize::new(0));
        let counter = told.clone();
        db.on_damage(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        told
    }

    /// A store file with one table, a row to a page.
    fn probe_store(path: &Path) {
        Connection::open(path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE probe(body BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 64)
                 INSERT INTO probe SELECT randomblob(3000) FROM n;",
            )
            .unwrap();
    }

    /// The file keeps its header, its schema and the first pages of its
    /// table, and loses the pages after them.
    fn lose_pages(path: &Path) {
        let mut bytes = std::fs::read(path).unwrap();
        bytes[3 * 4096..].fill(0xA5);
        std::fs::write(path, bytes).unwrap();
    }

    #[tokio::test]
    async fn a_store_whose_file_sqlite_calls_damaged_is_reported_once() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        probe_store(&path);
        fn scan(conn: &mut Connection) -> Result<i64> {
            Ok(conn.query_row("SELECT sum(length(body)) FROM probe", [], |row| row.get(0))?)
        }
        let open = || {
            let damage = Damage::new(StoreKind::Mail);
            Db::open_mail_threads(&path, Duration::from_secs(3600), &damage).unwrap()
        };

        // A sound store reports nothing, whatever fails in it.
        let db = open();
        let reports = told(&db);
        assert_eq!(db.read(scan).await.unwrap(), 64 * 3000);
        let failed = db
            .read(|conn| Ok(conn.execute("DELETE FROM missing", [])?))
            .await
            .unwrap_err();
        assert_eq!(failed.code(), "db", "{failed}");
        assert_eq!(db.damage(), None);
        assert_eq!(reports.load(Ordering::Relaxed), 0);
        db.release_idle_connections().await.unwrap();
        drop(db);

        lose_pages(&path);
        let db = open();
        let reports = told(&db);
        let failed = db.read(scan).await.unwrap_err();
        assert_eq!(failed.damaged_store(), Some(StoreKind::Mail), "{failed}");
        assert_eq!(failed.code(), "store_damaged");
        assert_eq!(
            failed.to_string(),
            "the mail database on this device is damaged: \
             database disk image is malformed (SQLite result code 11)"
        );
        assert_eq!(
            db.damage().as_deref(),
            Some("database disk image is malformed (SQLite result code 11)")
        );
        assert_eq!(reports.load(Ordering::Relaxed), 1);

        // The next statement to run into it, on the other thread, fails the
        // same way. The store was told of.
        let failed = db
            .write(|conn| Ok(conn.execute("DELETE FROM probe", [])?))
            .await
            .unwrap_err();
        assert_eq!(failed.damaged_store(), Some(StoreKind::Mail), "{failed}");
        assert_eq!(reports.load(Ordering::Relaxed), 1);
        // Someone who asks later hears of it at once.
        assert_eq!(told(&db).load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn damage_the_writer_finds_between_its_jobs_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        probe_store(&path);
        lose_pages(&path);
        // A writer that looks at the planner's statistics after each job that
        // changes something. The look counts the rows of a table that has no
        // statistics.
        let db =
            Db::open_mail_threads(&path, Duration::ZERO, &Damage::new(StoreKind::Mail)).unwrap();
        let reports = told(&db);
        // No job reads a damaged page.
        db.write(|conn| {
            Ok(conn.execute_batch(
                "CREATE TABLE notes(body TEXT);
                 INSERT INTO notes VALUES ('new');",
            )?)
        })
        .await
        .unwrap();
        // The writer looks once the job has answered. A second job is behind
        // that look.
        db.write(|_| Ok(())).await.unwrap();
        assert_eq!(
            db.damage().as_deref(),
            Some("database disk image is malformed (SQLite result code 11)")
        );
        assert_eq!(reports.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_store_that_is_no_database_is_reported_when_it_opens() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("calendar.db");
        std::fs::write(&path, [0xA5; 2 * 4096]).unwrap();
        // Opened at once, the error names the store.
        let failed = Db::open_calendar(&path).err().unwrap();
        assert_eq!(
            failed.damaged_store(),
            Some(StoreKind::Calendar),
            "{failed}"
        );

        // Opened by its first use, the store tells of it too.
        let db = Db::deferred_calendar(path);
        let reports = told(&db);
        assert_eq!(db.damage(), None);
        let failed = db.read(|_| Ok(())).await.unwrap_err();
        assert_eq!(
            failed.damaged_store(),
            Some(StoreKind::Calendar),
            "{failed}"
        );
        assert_eq!(
            db.damage().as_deref(),
            Some("file is not a database (SQLite result code 26)")
        );
        assert_eq!(reports.load(Ordering::Relaxed), 1);

        // Each use tries to open it again, and it was told of.
        assert!(db.write(|_| Ok(())).await.is_err());
        assert_eq!(reports.load(Ordering::Relaxed), 1);
    }
}

#[cfg(test)]
mod startup_preference_tests {
    use super::startup_presentation;
    use crate::models::{AppIcon, MAX_WORKSPACE_SIDEBAR_WIDTH, MIN_WORKSPACE_LIST_PANE_WIDTH};
    use rusqlite::Connection;

    #[test]
    fn startup_width_is_read_without_opening_the_full_store() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"workspaceListPaneWidth\": 672}');",
        )
        .unwrap();
        drop(conn);

        assert_eq!(
            startup_presentation(&path).workspace_list_pane_width,
            Some(672)
        );
    }

    #[test]
    fn startup_has_the_sidebar_width_somebody_chose() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .unwrap();
        for (chosen, starts_with) in [
            (None, None),
            (Some(344), Some(344)),
            (Some(9000), Some(MAX_WORKSPACE_SIDEBAR_WIDTH)),
        ] {
            let settings = crate::models::Settings {
                workspace_sidebar_width: chosen,
                ..Default::default()
            };
            conn.execute(
                "INSERT OR REPLACE INTO app_settings (key, value) VALUES ('settings', ?1)",
                [serde_json::to_string(&settings).unwrap()],
            )
            .unwrap();
            assert_eq!(
                startup_presentation(&path).workspace_sidebar_width,
                starts_with
            );
        }
    }

    #[test]
    fn startup_grouping_follows_the_conversation_view_setting() {
        use crate::models::MailGrouping;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"conversationView\": false}');",
        )
        .unwrap();
        drop(conn);
        assert_eq!(startup_presentation(&path).grouping, MailGrouping::Messages);
        assert_eq!(
            startup_presentation(&temp.path().join("missing.db")).grouping,
            MailGrouping::Conversations
        );
    }

    #[test]
    fn startup_sidebar_shows_the_mailboxes_where_they_were_chosen() {
        use crate::models::{SidebarView, SidebarVisibility};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"sidebarViews\": {\"spam\": \"underMore\"}}');",
        )
        .unwrap();
        drop(conn);
        let views = startup_presentation(&path).sidebar_views;
        assert_eq!(views.get(SidebarView::Spam), SidebarVisibility::UnderMore);
        assert_eq!(
            views.get(SidebarView::Snoozed),
            SidebarVisibility::IfNotEmpty
        );
    }

    #[test]
    fn startup_width_is_bounded_and_missing_state_is_non_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let missing = startup_presentation(&temp.path().join("missing.db"));
        assert_eq!(missing.workspace_list_pane_width, None);
        assert!(!missing.read && missing.settings.is_none());

        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .unwrap();
        let unset = startup_presentation(&path);
        assert!(unset.read && unset.settings.is_none());
        conn.execute_batch(
            "INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"workspaceListPaneWidth\": 120}');",
        )
        .unwrap();
        drop(conn);

        assert_eq!(
            startup_presentation(&path).workspace_list_pane_width,
            Some(MIN_WORKSPACE_LIST_PANE_WIDTH)
        );
    }

    #[test]
    fn startup_window_frame_is_normalized() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"windowFrame\": \"integrated\"}');",
        )
        .unwrap();
        assert_eq!(
            startup_presentation(&path).window_frame.as_deref(),
            Some("integrated")
        );

        conn.execute(
            "UPDATE app_settings SET value = '{\"windowFrame\": \"future\"}'",
            [],
        )
        .unwrap();
        assert_eq!(
            startup_presentation(&path).window_frame.as_deref(),
            Some("system")
        );
    }

    #[test]
    fn startup_close_to_tray_requires_an_explicit_boolean() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"closeToTray\": true}');",
        )
        .unwrap();
        assert!(startup_presentation(&path).background.keep_running_on_close);

        for value in [
            "{}",
            "{\"closeToTray\": \"true\"}",
            "{\"closeToTray\": false}",
        ] {
            conn.execute("UPDATE app_settings SET value = ?1", [value])
                .unwrap();
            assert!(
                !startup_presentation(&path).background.keep_running_on_close,
                "{value}"
            );
        }
    }

    #[test]
    fn startup_minimized_follows_close_to_tray_until_chosen() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO app_settings (key, value) VALUES ('settings', '{}');",
        )
        .unwrap();
        for (value, minimized) in [
            ("{}", false),
            ("{\"closeToTray\": true}", true),
            ("{\"closeToTray\": true, \"startMinimized\": false}", false),
            ("{\"closeToTray\": false, \"startMinimized\": true}", true),
        ] {
            conn.execute("UPDATE app_settings SET value = ?1", [value])
                .unwrap();
            assert_eq!(
                startup_presentation(&path).background.start_in_background,
                minimized,
                "{value}"
            );
        }
    }

    #[test]
    fn an_iconless_start_does_not_need_the_full_settings() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
               INSERT INTO app_settings (key, value) VALUES ('settings',
               '{"keepRunningOnClose":true,"startInBackground":true,"showTrayIcon":false}');"#,
        )
        .unwrap();
        let startup = startup_presentation(&path);
        assert!(startup.settings.is_none());
        assert!(startup.background.keep_running_on_close);
        assert!(startup.background.start_in_background);
        assert!(!startup.background.show_tray_icon);
    }

    #[test]
    fn startup_reads_the_saved_settings_as_a_whole() {
        use crate::models::{Corners, InterfaceTextSize, ReduceMotion, Settings};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .unwrap();
        let mut saved = Settings {
            theme: "dark".into(),
            theme_preset: "teal".into(),
            reduce_motion: ReduceMotion::On,
            interface_text_size: InterfaceTextSize::Large,
            corners: Corners::Square,
            show_tabs: false,
            workspace_layout: "minimal".into(),
            ..Settings::default()
        };
        saved.custom_theme.dark_surface = "#202020".into();
        crate::db::repo::settings::set(&conn, &saved).unwrap();

        let read = startup_presentation(&path).settings.unwrap();
        assert_eq!(
            serde_json::to_value(&read).unwrap(),
            serde_json::to_value(&saved).unwrap()
        );

        // Settings that don't read as a whole, say with a choice from a newer
        // version, aren't shown early. Normal startup can't load them either.
        conn.execute(
            "UPDATE app_settings SET value = '{\"theme\": \"dark\", \"corners\": \"future\"}'",
            [],
        )
        .unwrap();
        assert!(startup_presentation(&path).settings.is_none());
        assert!(crate::db::repo::settings::get(&conn).is_err());
    }

    #[test]
    fn startup_app_icon_falls_back_to_the_default() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO app_settings (key, value)
             VALUES ('settings', '{\"appIcon\": \"graphite\"}');",
        )
        .unwrap();
        assert_eq!(startup_presentation(&path).app_icon, AppIcon::Graphite);

        for value in ["{}", "{\"appIcon\": \"future\"}", "{\"appIcon\": 2}"] {
            conn.execute("UPDATE app_settings SET value = ?1", [value])
                .unwrap();
            assert_eq!(
                startup_presentation(&path).app_icon,
                AppIcon::Orange,
                "{value}"
            );
        }
    }
}

#[cfg(test)]
mod search_text_tests {
    use super::*;

    #[tokio::test]
    async fn mail_reader_and_writer_lowercase_unicode_addresses() {
        fn check(conn: &mut Connection) -> Result<bool> {
            Ok(conn.query_row(
                "SELECT search_lower('ŁÓDŹ') = 'łódź' AND search_lower(NULL) IS NULL",
                [],
                |row| row.get(0),
            )?)
        }

        let temp = tempfile::tempdir().unwrap();
        let db = Db::open(&temp.path().join("mail.db")).unwrap();
        assert!(db.write(check).await.unwrap());
        assert!(db.read(check).await.unwrap());
    }

    /// The triggers that index the names of files call `search_text`, so each
    /// way the app opens a store to write to it has that function.
    #[tokio::test]
    async fn every_connection_that_writes_can_store_the_name_of_a_file() {
        fn add_attachment(conn: &Connection) -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO attachments (message_id, filename)
                 SELECT MAX(id), '十二月会议安排.pdf' FROM messages",
                [],
            )?;
            conn.query_row(
                "SELECT count(*) FROM attachment_files_fts WHERE attachment_files_fts MATCH ?1",
                [crate::search::starting("会议")],
                |row| row.get(0),
            )
        }
        fn add_node(conn: &Connection) -> rusqlite::Result<i64> {
            conn.execute(
                "INSERT INTO nodes (space_id, remote_id, name, node_json)
                 SELECT 1, 'node-' || count(*), '十二月会议安排.pdf', '{}' FROM nodes",
                [],
            )?;
            conn.query_row(
                "SELECT count(*) FROM nodes_fts WHERE nodes_fts MATCH ?1",
                [crate::search::starting("会议")],
                |row| row.get(0),
            )
        }

        let temp = tempfile::tempdir().unwrap();
        let (mail, files) = (temp.path().join("mail.db"), temp.path().join("files.db"));

        // The thread that writes, of a store opened at once and of one that
        // its first use opens, and again after its connections were closed.
        let db = Db::open(&mail).unwrap();
        let added = db
            .write(|conn| {
                testutil::seed_account(conn);
                testutil::seed_message(conn, "sender@test.dev", "Files", false);
                Ok(add_attachment(conn)?)
            })
            .await
            .unwrap();
        assert_eq!(added, 1);
        db.release_idle_connections().await.unwrap();
        assert_eq!(db.write(|conn| Ok(add_attachment(conn)?)).await.unwrap(), 2);
        drop(db);
        let db = Db::open_files(&files).unwrap();
        let added = db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO connections (account_id, settings_json, updated_at)
                     VALUES (1, '{}', 0);
                     INSERT INTO spaces (id, account_id, remote_id, name, protocol)
                     VALUES (1, 1, 'space', 'Files', 'dav');",
                )?;
                Ok(add_node(conn)?)
            })
            .await
            .unwrap();
        assert_eq!(added, 1);
        drop(db);
        let db = Db::deferred_files(files.clone());
        assert_eq!(db.write(|conn| Ok(add_node(conn)?)).await.unwrap(), 2);
        drop(db);

        // Bringing a store's schema up to date and repairing or starting it
        // over: on connections of their own.
        type Open = fn(&Path, StoreKind) -> Result<Connection>;
        for (n, open) in [open_connection as Open, open_existing as Open]
            .into_iter()
            .enumerate()
        {
            let conn = open(&mail, StoreKind::Mail).unwrap();
            assert_eq!(add_attachment(&conn).unwrap(), 3 + n as i64);
            let conn = open(&files, StoreKind::Files).unwrap();
            assert_eq!(add_node(&conn).unwrap(), 3 + n as i64);
        }
    }
}
