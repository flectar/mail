//! Gives the space that deleted rows leave in a store's file back to the
//! disk. SQLite keeps their pages in the file for rows to come, so a store
//! stays as large as it ever was. It gives them up in small steps where the
//! file was made for it (`auto_vacuum`, which `configured` sets for a new
//! one), each a transaction of its own: the app can end after any of them.
//!
//! An older store is made anew for that once, with SQLite's `VACUUM`. It
//! copies what the store holds to a temporary file and from there into the
//! log, in one transaction: a store whose app ends meanwhile is as it was.
//! The copying can be stopped until the last part, which writes the log.

use super::{Command, Db, WAITS_FOR_LOCKS, close_connection, repair};
use crate::error::{CoreError, Result};
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// The pages one step gives back. In a store of 3 GB on a server's disk, 99
/// of 100 such steps took less than 25 ms, and steps of four times the pages
/// up to 120 ms. A write that arrives waits for the step under way.
const STEP_PAGES: i64 = 64;

/// How long the steps go on in one go.
const GOES_ON_FOR: Duration = Duration::from_secs(1);

/// Less than this is left to the rows to come.
const LEAST_GIVEN: i64 = 16 << 20;

/// The steps between two looks at the log.
const STEPS_BETWEEN_LOOKS: u32 = 16;

/// The most pages of the log that may wait for someone who still reads the
/// store as it was before them. SQLite can't take them into the file so long,
/// and each step makes the log longer.
const LONGEST_WAITING_LOG: i64 = 2_000;

/// What makes an older store worth a `VACUUM`: more than a quarter of it is
/// free, and at least `least_free` bytes.
#[derive(Clone, Copy)]
struct VacuumLimits {
    least_free: i64,
    /// The most a store may hold. The last part of a `VACUUM` took about 3 s
    /// for each GB on a server's disk, and nothing can be written meanwhile.
    most_held: i64,
}

const LIMITS: VacuumLimits = VacuumLimits {
    least_free: 100_000_000,
    most_held: 2_000_000_000,
};

/// How long an older store is left alone after a `VACUUM` that didn't come to
/// its end. Each writes the copy from its beginning.
const TRIES_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);

/// The steps of SQLite's program between two looks for other work. The
/// longest wait between two looks was 140 ms, in the store of 3 GB.
const PROGRAM_STEPS: i32 = 1_000;

/// SQLite's own setting: it takes the log in once it has this many pages.
const LOG_TAKEN_IN_AT: i64 = 1_000;

/// How often it is tried to take in the long log of a `VACUUM`, with a second
/// between, while someone still reads the store as it was.
const TRIES_TO_TAKE_IN: u32 = 60;

/// The older stores whose `VACUUM` didn't come to its end, and when.
static NOT_MADE_ANEW: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());

/// What a store's file consists of.
struct Space {
    page_size: i64,
    pages: i64,
    free: i64,
}

impl Space {
    fn of(conn: &Connection) -> rusqlite::Result<Self> {
        let count = |name| conn.pragma_query_value(None, name, |row| row.get(0));
        Ok(Self {
            page_size: count("page_size")?,
            pages: count("page_count")?,
            free: count("freelist_count")?,
        })
    }

    /// Whether more than a tenth of the store is free, and enough to matter.
    fn is_worth_giving(&self) -> bool {
        self.free > self.pages / 10 && self.free * self.page_size >= LEAST_GIVEN
    }

    /// Whether a `VACUUM` is worth its while.
    fn is_worth_a_vacuum(&self, limits: VacuumLimits) -> bool {
        self.free > self.pages / 4
            && self.free * self.page_size >= limits.least_free
            && (self.pages - self.free) * self.page_size <= limits.most_held
    }
}

/// How giving space back went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Given {
    /// There is no more of it, or it can't be given now.
    Enough,
    /// There is more.
    Part,
    /// The store was made anew, and its log holds all of it.
    MadeAnew,
}

/// Give `pages` pages back at the most.
fn step(conn: &Connection, pages: i64) -> rusqlite::Result<()> {
    // SQLite gives one page back for each row that is asked for.
    let mut statement = conn.prepare(&format!("PRAGMA incremental_vacuum({pages})"))?;
    let mut rows = statement.query([])?;
    while rows.next()?.is_some() {}
    Ok(())
}

/// Take the log into the file as far as nobody still reads what was there
/// before, and return how many of its pages have to wait.
fn take_log_in(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
        Ok(row.get::<_, i64>(1)? - row.get::<_, i64>(2)?)
    })
}

/// Take the log in and cut it, as far as that needs to wait for nobody.
fn cut_log(conn: &Connection) -> rusqlite::Result<()> {
    conn.busy_timeout(Duration::ZERO)?;
    let cut = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    conn.busy_timeout(WAITS_FOR_LOCKS)?;
    cut
}

/// Give space back step by step until `gives_way` says that something else
/// comes first, for [`GOES_ON_FOR`] at the longest.
fn give_back(conn: &Connection, gives_way: impl Fn() -> bool) -> Result<Given> {
    let given = take_steps(conn, gives_way).map_err(CoreError::from);
    // The pages it moved are of no use to what comes next.
    let _ = conn.release_memory();
    if given.as_ref().is_err_and(repair::out_of_room) {
        // The steps take room in the log, which can give its own back.
        let _ = cut_log(conn);
    }
    given
}

fn can_shrink(conn: &Connection) -> rusqlite::Result<bool> {
    const INCREMENTAL: i64 = 2;
    let kind: i64 = conn.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    Ok(kind == INCREMENTAL)
}

fn take_steps(conn: &Connection, gives_way: impl Fn() -> bool) -> rusqlite::Result<Given> {
    let started = Instant::now();
    let mut steps = 0;
    while Space::of(conn)?.is_worth_giving() {
        if gives_way() || started.elapsed() >= GOES_ON_FOR {
            return Ok(Given::Part);
        }
        step(conn, STEP_PAGES)?;
        steps += 1;
        if steps % STEPS_BETWEEN_LOOKS == 0 && take_log_in(conn)? > LONGEST_WAITING_LOG {
            return Ok(Given::Enough);
        }
    }
    Ok(Given::Enough)
}

/// Make an older store anew, so that its file can shrink from then on, if it
/// is worth it and `room` finds enough on the disks. `gives_way` stops it.
fn make_anew(
    conn: &mut Connection,
    path: &Path,
    limits: VacuumLimits,
    gives_way: impl Fn() -> bool + Send + 'static,
    room: impl Fn(&Path) -> Option<u64>,
) -> Result<Given> {
    let space = Space::of(conn)?;
    if !space.is_worth_a_vacuum(limits) || gives_way() || was_stopped_lately(path) {
        return Ok(Given::Enough);
    }
    // SQLite asks for up to twice the store's size. The copy goes to the
    // folder for temporary files, which can be on another disk.
    let needed = (space.pages * space.page_size).unsigned_abs() * 2;
    let has_room = |folder: &Path| room(folder).is_some_and(|room| room >= needed);
    let (Some(folder), Some(temporary)) = (path.parent(), temporary_folder()) else {
        return Ok(Given::Enough);
    };
    if !has_room(folder) || !has_room(&temporary) {
        return Ok(Given::Enough);
    }

    conn.progress_handler(PROGRAM_STEPS, Some(gives_way))?;
    // The log is taken in afterwards, by a connection of its own.
    let made = conn
        .execute_batch("PRAGMA wal_autocheckpoint = 0; PRAGMA auto_vacuum = INCREMENTAL; VACUUM;");
    conn.progress_handler(0, None::<fn() -> bool>)?;
    let _ = conn.release_memory();
    let Err(error) = made else {
        return Ok(Given::MadeAnew);
    };
    conn.pragma_update(None, "wal_autocheckpoint", LOG_TAKEN_IN_AT)?;
    not_made_anew().insert(path.to_owned(), Instant::now());
    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
        return Ok(Given::Enough);
    }
    let error = CoreError::from(error);
    if repair::out_of_room(&error) {
        let _ = cut_log(conn);
    }
    Err(error)
}

fn not_made_anew() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Instant>> {
    NOT_MADE_ANEW.lock().unwrap_or_else(PoisonError::into_inner)
}

fn was_stopped_lately(path: &Path) -> bool {
    not_made_anew()
        .get(path)
        .is_some_and(|stopped| stopped.elapsed() < TRIES_AGAIN_AFTER)
}

/// The folder SQLite puts temporary files in: the first of these it may
/// write to.
#[cfg(unix)]
fn temporary_folder() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let named = ["SQLITE_TMPDIR", "TMPDIR"].map(std::env::var_os);
    let usual = ["/var/tmp", "/usr/tmp", "/tmp", "."];
    named
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .chain(usual.map(PathBuf::from))
        .find(|folder| {
            let Ok(name) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
                return false;
            };
            // SAFETY: The name ends with a zero and lives through the call.
            let writable = unsafe {
                libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::W_OK | libc::X_OK, 0) == 0
            };
            writable && folder.is_dir()
        })
}

#[cfg(windows)]
fn temporary_folder() -> Option<PathBuf> {
    Some(std::env::temp_dir())
}

/// How many bytes this user can still write to the disk `folder` is on.
#[cfg(unix)]
fn free_room(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut disk = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: The name ends with a zero, and the call fills in what it is
    // given when it returns 0.
    let disk = unsafe {
        if libc::statvfs(name.as_ptr(), disk.as_mut_ptr()) != 0 {
            return None;
        }
        disk.assume_init()
    };
    // Their types differ between the systems.
    #[allow(clippy::unnecessary_cast)]
    let room = (disk.f_bavail as u64).saturating_mul(disk.f_frsize as u64);
    Some(room)
}

#[cfg(windows)]
fn free_room(folder: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let name: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut room = 0;
    // SAFETY: The name ends with a zero, and the call writes to `room` alone.
    let known = unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &mut room,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (known != 0).then_some(room)
}

/// Take the log of the store at `path` into its file on a connection of its
/// own, which keeps nobody from writing, and return how many of its pages
/// have to wait for someone who reads.
fn take_log_in_apart(path: &Path) -> Result<i64> {
    // A rebuild has the files to itself, and waits for this.
    let _alone = repair::alone_with(path);
    let there = OpenFlags::default() & !OpenFlags::SQLITE_OPEN_CREATE;
    let conn = Connection::open_with_flags(path, there)?;
    let waiting = take_log_in(&conn);
    close_connection(conn, path);
    Ok(waiting?)
}

/// Whether the file is much longer than the store in it.
fn is_too_long(conn: &Connection, path: &Path) -> Result<bool> {
    let space = Space::of(conn)?;
    let length = i64::try_from(std::fs::metadata(path)?.len()).unwrap_or(i64::MAX);
    Ok(length - space.pages * space.page_size >= LEAST_GIVEN)
}

/// Whether a job waits in a thread's `queue` behind the one that runs.
fn someone_waits(queue: &mpsc::Sender<Command>) -> bool {
    queue.capacity() < queue.max_capacity()
}

impl Db {
    /// Give the space of deleted rows back to the disk for a moment, if this
    /// store has much of it, and say whether there is more. For when no work
    /// is under way: it stops as soon as there is something to write. Where
    /// the app is not in `front`, nothing is given and there is no more, as
    /// the system may stop the app there and asking again would only keep it
    /// awake. A store without an open connection is left alone.
    pub(crate) async fn give_space_back(&self, front: watch::Receiver<bool>) -> Result<bool> {
        self.give_space_back_within(LIMITS, front).await
    }

    async fn give_space_back_within(
        &self,
        limits: VacuumLimits,
        front: watch::Receiver<bool>,
    ) -> Result<bool> {
        if self.cache_usage().await?.is_empty() {
            return Ok(false);
        }
        let db = self.ready().await?;
        let writer = db.write_tx.as_ref().unwrap();
        let queue = writer.clone();
        let path = db.path.clone();
        let still_in_front = front.clone();
        let (given, too_long) = db
            .call(writer, move |conn| {
                let gives_way = move || someone_waits(&queue) || !*front.borrow();
                let given = if can_shrink(conn)? {
                    give_back(conn, gives_way)?
                } else {
                    make_anew(conn, &path, limits, gives_way, free_room)?
                };
                Ok((given, given == Given::Enough && is_too_long(conn, &path)?))
            })
            .await?;
        if given == Given::MadeAnew {
            let taken_in = db.take_long_log_in().await;
            // From here on the writer takes the log in again as it writes.
            db.call(writer, |conn| {
                Ok(conn.pragma_update(None, "wal_autocheckpoint", LOG_TAKEN_IN_AT)?)
            })
            .await?;
            taken_in?;
        }
        if too_long || given == Given::MadeAnew {
            db.shorten_file().await?;
        }
        Ok(given == Given::Part && *still_in_front.borrow())
    }

    /// Take in the log of a store that was made anew while others go on
    /// writing.
    async fn take_long_log_in(&self) -> Result<()> {
        for _ in 0..TRIES_TO_TAKE_IN {
            let path = self.path.clone();
            let waiting = tokio::task::spawn_blocking(move || take_log_in_apart(&path))
                .await
                .map_err(|error| CoreError::Other(error.to_string()))??;
            if waiting <= LONGEST_WAITING_LOG {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(())
    }

    /// Cut the file where the store in it ends. SQLite does that as it takes
    /// the log in, but Windows refuses it while another connection has part
    /// of the file mapped into memory, as the reader does.
    async fn shorten_file(&self) -> Result<()> {
        let writer = self.write_tx.as_ref().unwrap();
        let reader = self.read_tx.as_ref().unwrap();
        if !reader.same_channel(writer) {
            // It opens again with its next job.
            Self::on_connection(reader, Command::Release).await?;
        }
        self.call(writer, |conn| {
            // SQLite looks at the file's length only with something to take
            // in, such as the page that has this number.
            let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            conn.pragma_update(None, "user_version", version)?;
            if take_log_in(conn)? == 0 {
                // The log's own file is as long as it ever was, too. Whoever
                // reads now keeps it from being cut, until another time.
                let _ = cut_log(conn);
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repair::{Rebuild, beside};
    use crate::db::{StoreKind, open_connection, snapshot};
    use std::path::PathBuf;

    const ROWS: i64 = 12_000;
    const KEPT: i64 = 3_000;

    fn front(is: bool) -> watch::Receiver<bool> {
        watch::channel(is).1
    }

    /// Fill a table of its own and delete three quarters of it. The rows that
    /// stay are the last in the file.
    fn use_and_delete(conn: &mut Connection) -> Result<()> {
        conn.execute_batch("CREATE TABLE space_probe(id INTEGER PRIMARY KEY, body BLOB)")?;
        conn.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO space_probe SELECT i, randomblob(4000) FROM n",
            [ROWS],
        )?;
        conn.execute("DELETE FROM space_probe WHERE id <= ?1", [ROWS - KEPT])?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        Ok(())
    }

    fn rows(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM space_probe WHERE length(body) = 4000",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn assert_whole(conn: &Connection) {
        assert_eq!(rows(conn), KEPT);
        let check: String = conn
            .pragma_query_value(None, "integrity_check", |row| row.get(0))
            .unwrap();
        assert_eq!(check, "ok");
    }

    fn kind(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "auto_vacuum", |row| row.get(0))
            .unwrap()
    }

    fn free(conn: &Connection) -> i64 {
        Space::of(conn).unwrap().free
    }

    fn length(path: &Path) -> i64 {
        std::fs::metadata(path).unwrap().len() as i64
    }

    /// A store with much free space and a connection to it as its writer has.
    fn store(directory: &tempfile::TempDir) -> (PathBuf, Connection) {
        let path = directory.path().join("mail.db");
        drop(Db::open(&path).unwrap());
        let mut conn = open_connection(&path, StoreKind::Mail).unwrap();
        use_and_delete(&mut conn).unwrap();
        (path, conn)
    }

    /// Has a store of the tests' size count as worth it.
    const SMALL: VacuumLimits = VacuumLimits {
        least_free: 20_000_000,
        most_held: 100_000_000,
    };

    fn enough_room(_: &Path) -> Option<u64> {
        Some(u64::MAX)
    }

    /// An older store and a connection to it as its writer has.
    async fn older_store_alone(directory: &tempfile::TempDir) -> (PathBuf, Connection) {
        let (path, db) = older_store(directory).await;
        drop(db);
        let conn = open_connection(&path, StoreKind::Mail).unwrap();
        (path, conn)
    }

    /// A store as versions before this made them, with much free space.
    async fn older_store(directory: &tempfile::TempDir) -> (PathBuf, Db) {
        let path = directory.path().join("mail.db");
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("CREATE TABLE older(id INTEGER)")
            .unwrap();
        drop(conn);
        let db = Db::open(&path).unwrap();
        db.write(use_and_delete).await.unwrap();
        (path, db)
    }

    async fn give_all(db: &Db) {
        while db.give_space_back(front(true)).await.unwrap() {}
    }

    #[tokio::test]
    async fn a_new_store_gives_the_space_of_deleted_rows_back() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mail.db");
        let mail = Db::open(&path).unwrap();
        mail.write(use_and_delete).await.unwrap();
        let before = length(&path);
        give_all(&mail).await;
        let (pages, page_size) = mail
            .write(|conn| {
                let space = Space::of(conn)?;
                assert!(space.free > 0, "some is left for the rows to come");
                assert!(!space.is_worth_giving());
                assert_whole(conn);
                Ok((space.pages, space.page_size))
            })
            .await
            .unwrap();
        let after = length(&path);
        assert!(after < before * 3 / 4, "{before} bytes became {after}");
        assert!(after < pages * page_size + LEAST_GIVEN / 2);

        // The other stores are made the same way.
        let calendar = Db::open_calendar(&directory.path().join("calendar.db")).unwrap();
        let files = Db::open_files(&directory.path().join("files.db")).unwrap();
        for db in [calendar, files] {
            assert_eq!(db.write(|conn| Ok(kind(conn))).await.unwrap(), 2);
        }
    }

    #[tokio::test]
    async fn an_older_store_and_a_closed_one_are_left_alone() {
        let directory = tempfile::tempdir().unwrap();
        let (path, db) = older_store(&directory).await;
        let before = length(&path);
        assert!(!db.give_space_back(front(true)).await.unwrap());
        assert_eq!(length(&path), before);
        db.write(|conn| {
            assert_eq!(kind(conn), 0);
            assert_whole(conn);
            Ok(())
        })
        .await
        .unwrap();

        db.release_idle_connections().await.unwrap();
        assert!(!db.give_space_back(front(true)).await.unwrap());
        assert!(db.cache_usage().await.unwrap().is_empty(), "still closed");
    }

    #[tokio::test]
    async fn space_is_not_given_back_while_the_app_is_not_in_front() {
        let directory = tempfile::tempdir().unwrap();
        let (_, conn) = store(&directory);
        let before = free(&conn);
        let db = Db::open(&directory.path().join("mail.db")).unwrap();
        let more = db.give_space_back(front(false)).await.unwrap();
        assert!(!more, "asking again is of no use");
        assert_eq!(free(&conn), before);
        assert!(db.give_space_back(front(true)).await.is_ok());
        assert!(free(&conn) < before);
    }

    #[tokio::test]
    async fn giving_space_back_stops_for_a_job_that_waits() {
        let directory = tempfile::tempdir().unwrap();
        let (path, conn) = store(&directory);
        drop(conn);
        let db = Db::open(&path).unwrap();
        let queue = db.write_tx.clone().unwrap();
        let alone = queue.clone();
        let waits = db.write(move |_| Ok(someone_waits(&alone))).await.unwrap();
        assert!(!waits, "the job that runs waits no more");
        let (queued, go_on) = std::sync::mpsc::channel::<()>();
        let giving = db.call(db.write_tx.as_ref().unwrap(), move |conn| {
            go_on.recv().unwrap();
            let before = free(conn);
            assert_eq!(give_back(conn, || someone_waits(&queue))?, Given::Part);
            assert_eq!(free(conn), before);
            Ok(())
        });
        let written = db.write(move |conn| {
            assert_whole(conn);
            Ok(())
        });
        let tell = async { queued.send(()).unwrap() };
        // Polled in this order, so the write is in the queue by the signal.
        let (giving, written, ()) = tokio::join!(biased; giving, written, tell);
        giving.unwrap();
        written.unwrap();
    }

    /// Whoever reads the store goes on seeing it as it was, and the log
    /// doesn't grow without end for that.
    #[test]
    fn a_long_read_goes_on_and_giving_back_waits_for_its_end() {
        let directory = tempfile::tempdir().unwrap();
        let (path, conn) = store(&directory);
        let reader = open_connection(&path, StoreKind::Mail).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let before = free(&reader);

        while give_back(&conn, || false).unwrap() == Given::Part {}
        assert!(Space::of(&conn).unwrap().is_worth_giving(), "it stopped");
        assert_eq!(free(&reader), before);
        assert_whole(&reader);

        let started = Instant::now();
        cut_log(&conn).unwrap();
        assert!(
            started.elapsed() < WAITS_FOR_LOCKS / 2,
            "it waits for nobody"
        );
        let waits: i64 = conn
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap();
        assert_eq!(waits as u128, WAITS_FOR_LOCKS.as_millis());
        reader.execute_batch("COMMIT").unwrap();

        while give_back(&conn, || false).unwrap() == Given::Part {}
        assert!(!Space::of(&conn).unwrap().is_worth_giving());
        assert_whole(&reader);
    }

    /// A read that ends late, or Windows, can keep SQLite from cutting the
    /// file as it takes the log in.
    #[tokio::test]
    async fn a_file_longer_than_its_store_is_cut() {
        let directory = tempfile::tempdir().unwrap();
        let (path, conn) = store(&directory);
        let db = Db::open(&path).unwrap();
        let reader = open_connection(&path, StoreKind::Mail).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        free(&reader);
        while Space::of(&conn).unwrap().is_worth_giving() {
            step(&conn, STEP_PAGES).unwrap();
        }
        drop(reader);
        assert!(is_too_long(&conn, &path).unwrap());

        assert!(!db.give_space_back(front(true)).await.unwrap());
        assert!(!is_too_long(&conn, &path).unwrap());
        assert_whole(&conn);
    }

    /// What is on the disk after some of the steps is what a killed app
    /// leaves there.
    #[tokio::test]
    async fn a_store_is_whole_when_the_app_is_killed_between_steps() {
        let directory = tempfile::tempdir().unwrap();
        let (path, conn) = store(&directory);
        for _ in 0..40 {
            step(&conn, STEP_PAGES).unwrap();
        }
        let left = directory.path().join("left.db");
        std::fs::copy(&path, &left).unwrap();
        std::fs::copy(beside(&path, "-wal"), beside(&left, "-wal")).unwrap();

        let db = Db::open(&left).unwrap();
        let free_then = db.write(|conn| Ok(free(conn))).await.unwrap();
        assert_eq!(free_then, free(&conn));
        give_all(&db).await;
        db.write(|conn| {
            assert!(!Space::of(conn)?.is_worth_giving());
            assert_whole(conn);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[test]
    fn a_vacuum_is_worth_it_within_its_limits() {
        // Of 4,096 bytes each, as every store's pages are.
        let worth = |pages, free| {
            let page_size = 4_096;
            Space {
                page_size,
                pages,
                free,
            }
            .is_worth_a_vacuum(LIMITS)
        };
        assert!(worth(728_236, 540_273));
        assert!(worth(97_000, 24_500), "just over a quarter and 100 MB");
        assert!(!worth(100_000, 24_500), "less than a quarter");
        assert!(!worth(30_000, 24_000), "less than 100 MB");
        assert!(worth(900_000, 412_000), "just under 2 GB of content");
        assert!(!worth(900_000, 411_000), "more than 2 GB of content");
    }

    #[tokio::test]
    async fn an_older_store_is_made_anew_and_can_shrink_from_then_on() {
        let directory = tempfile::tempdir().unwrap();
        let (path, db) = older_store(&directory).await;
        let before = length(&path);
        assert!(!db.give_space_back_within(SMALL, front(true)).await.unwrap());
        let after = length(&path);
        assert!(after < before / 2, "{before} bytes became {after}");
        assert_eq!(length(&beside(&path, "-wal")), 0);
        db.write(|conn| {
            assert_eq!(kind(conn), 2);
            assert_eq!(free(conn), 0);
            assert_whole(conn);
            let at: i64 = conn.pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))?;
            assert_eq!(at, LOG_TAKEN_IN_AT);
            conn.execute_batch("DROP TABLE space_probe")?;
            use_and_delete(conn)
        })
        .await
        .unwrap();
        let before = length(&path);
        give_all(&db).await;
        assert!(length(&path) < before);
    }

    #[tokio::test]
    async fn making_a_store_anew_stops_for_other_work_and_waits_a_while() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let directory = tempfile::tempdir().unwrap();
        let (path, mut conn) = older_store_alone(&directory).await;
        // The first look is the one before it starts.
        let looks = std::sync::Arc::new(AtomicU32::new(0));
        let seen = looks.clone();
        let gives_way = move || seen.fetch_add(1, Ordering::Relaxed) >= 5;
        let given = make_anew(&mut conn, &path, SMALL, gives_way, enough_room).unwrap();
        assert_eq!(given, Given::Enough);
        assert_eq!(looks.load(Ordering::Relaxed), 6, "it had begun");
        assert_eq!(kind(&conn), 0);
        assert_whole(&conn);

        let mut again = || make_anew(&mut conn, &path, SMALL, || false, enough_room).unwrap();
        assert_eq!(again(), Given::Enough);
        not_made_anew().remove(&path);
        assert_eq!(again(), Given::MadeAnew);
    }

    #[tokio::test]
    async fn an_older_store_is_not_made_anew_while_the_app_is_not_in_front() {
        let directory = tempfile::tempdir().unwrap();
        let (_, db) = older_store(&directory).await;
        assert!(
            !db.give_space_back_within(SMALL, front(false))
                .await
                .unwrap()
        );
        assert_eq!(db.write(|conn| Ok(kind(conn))).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn making_a_store_anew_needs_room_in_both_places() {
        let directory = tempfile::tempdir().unwrap();
        let (path, mut conn) = older_store_alone(&directory).await;
        let folder = directory.path().to_owned();
        let temporary = temporary_folder().unwrap();
        assert_ne!(folder, temporary);
        let needed = 2 * length(&path) as u64;
        for full in [&folder, &temporary] {
            let room = |asked: &Path| Some(needed - u64::from(asked == full));
            let given = make_anew(&mut conn, &path, SMALL, || false, room).unwrap();
            assert_eq!(given, Given::Enough, "no room in {}", full.display());
            assert_eq!(kind(&conn), 0);
        }
        let room = |_: &Path| Some(needed);
        let given = make_anew(&mut conn, &path, SMALL, || false, room).unwrap();
        assert_eq!(given, Given::MadeAnew);
        assert!(free_room(&folder).is_some_and(|room| room > 0));
        assert_eq!(free_room(&folder.join("missing")), None);
    }

    /// Whoever reads the store goes on seeing it as it was, and what is
    /// written before the log is taken in stays.
    #[tokio::test]
    async fn a_store_made_anew_is_read_and_written_meanwhile() {
        let directory = tempfile::tempdir().unwrap();
        let (path, mut conn) = older_store_alone(&directory).await;
        let reader = open_connection(&path, StoreKind::Mail).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let before = free(&reader);
        let given = make_anew(&mut conn, &path, SMALL, || false, enough_room).unwrap();
        assert_eq!(given, Given::MadeAnew);
        assert_eq!(free(&reader), before);
        assert_whole(&reader);

        conn.execute("INSERT INTO older VALUES (7)", []).unwrap();
        assert!(take_log_in_apart(&path).unwrap() > LONGEST_WAITING_LOG);
        assert_whole(&reader);
        reader.execute_batch("COMMIT").unwrap();
        assert_eq!(take_log_in_apart(&path).unwrap(), 0);
        for conn in [&reader, &conn] {
            assert_whole(conn);
            let written: i64 = conn
                .query_row("SELECT id FROM older", [], |row| row.get(0))
                .unwrap();
            assert_eq!(written, 7);
        }
        assert!(!is_too_long(&conn, &path).unwrap());
    }

    /// What is on the disk during the copying, and before the log is taken
    /// in, is what a killed app leaves there.
    #[tokio::test]
    async fn a_store_is_whole_when_the_app_is_killed_as_it_is_made_anew() {
        let directory = tempfile::tempdir().unwrap();
        let (path, mut conn) = older_store_alone(&directory).await;
        let copy = |from: &Path, to: &Path| {
            std::fs::copy(from, to).unwrap();
            std::fs::copy(beside(from, "-wal"), beside(to, "-wal")).unwrap();
        };
        let during = directory.path().join("during.db");
        let after = directory.path().join("after.db");
        let (from, to) = (path.clone(), during.clone());
        let looks = std::cell::Cell::new(0);
        let gives_way = move || {
            looks.set(looks.get() + 1);
            if looks.get() == 6 {
                copy(&from, &to);
            }
            false
        };
        let given = make_anew(&mut conn, &path, SMALL, gives_way, enough_room).unwrap();
        assert_eq!(given, Given::MadeAnew);
        copy(&path, &after);
        for (left, is) in [(&during, 0), (&after, 2)] {
            let db = Db::open(left).unwrap();
            db.write(move |conn| {
                assert_eq!(kind(conn), is);
                assert_whole(conn);
                Ok(())
            })
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn an_older_store_is_whole_when_it_is_backed_up_or_rebuilt_meanwhile() {
        let directory = tempfile::tempdir().unwrap();
        let at = |name: &str| directory.path().join(name);
        let (path, mail) = older_store(&directory).await;
        let calendar = Db::open_calendar(&at("calendar.db")).unwrap();
        let files = Db::open_files(&at("files.db")).unwrap();
        let backup = at("backup");
        let (made, given) = tokio::join!(
            snapshot::create(&mail, &calendar, &files, None, &backup),
            mail.give_space_back_within(SMALL, front(true)),
        );
        given.unwrap();
        let made = made.unwrap();
        assert_whole(&Connection::open(backup.join(made.mail.file)).unwrap());

        not_made_anew().remove(&path);
        let (rebuilt, given) = tokio::join!(
            mail.rebuild(),
            mail.give_space_back_within(SMALL, front(true)),
        );
        given.unwrap();
        assert!(matches!(rebuilt.unwrap(), Rebuild::Whole(_)));
        mail.write(|conn| {
            assert_eq!(kind(conn), 2);
            assert_whole(conn);
            Ok(())
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_backup_made_meanwhile_is_whole() {
        let directory = tempfile::tempdir().unwrap();
        let at = |name: &str| directory.path().join(name);
        let mail = Db::open(&at("mail.db")).unwrap();
        let calendar = Db::open_calendar(&at("calendar.db")).unwrap();
        let files = Db::open_files(&at("files.db")).unwrap();
        mail.write(use_and_delete).await.unwrap();
        let backup = at("backup");
        let (made, ()) = tokio::join!(
            snapshot::create(&mail, &calendar, &files, None, &backup),
            give_all(&mail),
        );
        // It checks what it copied.
        let made = made.unwrap();
        assert_whole(&Connection::open(backup.join(made.mail.file)).unwrap());
        mail.write(|conn| {
            assert_whole(conn);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A rebuild makes a new file, which can shrink from then on.
    #[tokio::test]
    async fn a_store_rebuilt_meanwhile_is_whole_and_can_shrink() {
        let directory = tempfile::tempdir().unwrap();
        let (_, db) = older_store(&directory).await;
        let (rebuilt, ()) = tokio::join!(db.rebuild(), give_all(&db));
        assert!(matches!(rebuilt.unwrap(), Rebuild::Whole(_)));
        db.write(|conn| {
            assert_eq!(kind(conn), 2);
            assert_whole(conn);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// Has SQLite's writes fail on this thread as they do on a full disk.
    #[cfg(target_os = "linux")]
    mod full_disk {
        use rusqlite::ffi;
        use std::cell::Cell;
        use std::ffi::c_void;

        thread_local! {
            pub static FULL: Cell<bool> = const { Cell::new(false) };
        }

        fn no_room() -> isize {
            // SAFETY: It is this thread's own error number.
            unsafe { *libc::__errno_location() = libc::ENOSPC };
            -1
        }

        unsafe extern "C" fn write(file: i32, from: *const c_void, count: usize) -> isize {
            if FULL.get() {
                return no_room();
            }
            // SAFETY: SQLite's own arguments.
            unsafe { libc::write(file, from, count) }
        }

        unsafe extern "C" fn write_at(
            file: i32,
            from: *const c_void,
            count: usize,
            at: i64,
        ) -> isize {
            if FULL.get() {
                return no_room();
            }
            // SAFETY: SQLite's own arguments.
            unsafe { libc::pwrite64(file, from, count, at) }
        }

        /// SQLite lets its tests replace the system calls it makes.
        pub fn prepare() {
            type Call = unsafe extern "C" fn();
            // SAFETY: SQLite calls each with the arguments of the system call
            // it replaces, whose signature it has.
            unsafe {
                let write: Call =
                    std::mem::transmute(write as unsafe extern "C" fn(_, _, _) -> isize);
                let write_at: Call =
                    std::mem::transmute(write_at as unsafe extern "C" fn(_, _, _, _) -> isize);
                assert_eq!(ffi::sqlite3_initialize(), ffi::SQLITE_OK);
                let vfs = ffi::sqlite3_vfs_find(std::ptr::null());
                let replace = (*vfs).xSetSystemCall.unwrap();
                for (name, call) in [
                    (c"write", write),
                    (c"pwrite", write_at),
                    (c"pwrite64", write_at),
                ] {
                    replace(vfs, name.as_ptr(), Some(call));
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_leaves_the_store_as_it_was() {
        full_disk::prepare();
        let directory = tempfile::tempdir().unwrap();
        let (path, conn) = store(&directory);
        for _ in 0..4 {
            step(&conn, STEP_PAGES).unwrap();
        }
        let before = free(&conn);
        full_disk::FULL.set(true);
        let error = give_back(&conn, || false).unwrap_err();
        assert!(repair::out_of_room(&error), "{error}");
        full_disk::FULL.set(false);
        assert_eq!(free(&conn), before);
        assert_whole(&conn);

        while give_back(&conn, || false).unwrap() == Given::Part {}
        assert!(!Space::of(&conn).unwrap().is_worth_giving());
        assert_whole(&conn);
        assert!(!is_too_long(&conn, &path).unwrap());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_full_disk_leaves_an_older_store_as_it_was() {
        full_disk::prepare();
        let directory = tempfile::tempdir().unwrap();
        let (path, mut conn) = older_store_alone(&directory).await;
        let before = free(&conn);
        // Full from the start, and full once the copying has begun.
        for looks_until_full in [1, 6] {
            let looks = std::cell::Cell::new(0);
            let gives_way = move || {
                looks.set(looks.get() + 1);
                full_disk::FULL.set(looks.get() >= looks_until_full);
                false
            };
            let made = make_anew(&mut conn, &path, SMALL, gives_way, enough_room);
            full_disk::FULL.set(false);
            assert!(repair::out_of_room(&made.unwrap_err()));
            assert_eq!(free(&conn), before);
            assert_eq!(kind(&conn), 0);
            assert_whole(&conn);
            not_made_anew().remove(&path);
        }
        let given = make_anew(&mut conn, &path, SMALL, || false, enough_room).unwrap();
        assert_eq!(given, Given::MadeAnew);
        assert_whole(&conn);
    }
}
