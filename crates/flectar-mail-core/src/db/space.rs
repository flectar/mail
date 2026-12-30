//! Gives the space that deleted rows leave in a store's file back to the
//! disk. SQLite keeps their pages in the file for rows to come, so a store
//! stays as large as it ever was. It gives them up in small steps where the
//! file was made for it (`auto_vacuum`, which `configured` sets for a new
//! one), each a transaction of its own: the app can end after any of them.

use super::{Command, Db, WAITS_FOR_LOCKS, repair};
use crate::error::{CoreError, Result};
use rusqlite::Connection;
use std::path::Path;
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
}

/// How giving space back went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Given {
    /// There is no more of it, or it can't be given now.
    Enough,
    /// There is more.
    Part,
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

fn take_steps(conn: &Connection, gives_way: impl Fn() -> bool) -> rusqlite::Result<Given> {
    const INCREMENTAL: i64 = 2;
    let kind: i64 = conn.pragma_query_value(None, "auto_vacuum", |row| row.get(0))?;
    if kind != INCREMENTAL {
        return Ok(Given::Enough);
    }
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
                let gives_way = || someone_waits(&queue) || !*front.borrow();
                let given = give_back(conn, gives_way)?;
                Ok((given, given == Given::Enough && is_too_long(conn, &path)?))
            })
            .await?;
        if too_long {
            db.shorten_file().await?;
        }
        Ok(given == Given::Part && *still_in_front.borrow())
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
            // SQLite looks at the file's length only with something to take in.
            step(conn, 1)?;
            take_log_in(conn)?;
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
}
