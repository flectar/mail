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
//! Nothing can be written during that part, so all of it waits until nobody
//! has used the app for a while.

use super::{Command, Db, WAITS_FOR_LOCKS, close_connection, repair, temporary};
use crate::error::{CoreError, Result};
use crate::models::now_ms;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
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
    /// for each GB on a server's disk and 6 s on Windows, and nothing can be
    /// written meanwhile.
    most_held: i64,
}

const LIMITS: VacuumLimits = VacuumLimits {
    least_free: 100_000_000,
    most_held: 2_000_000_000,
};

/// How long an older store is left alone after a `VACUUM` that didn't come to
/// its end. Each writes the copy from its beginning, so the time doubles with
/// each that failed.
const TRIES_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);
const LONGEST_BREAK: Duration = Duration::from_secs(24 * 60 * 60);

/// A `VACUUM` stopped within this time has written little, about 70 MB on a
/// server's disk, and doesn't count as one that failed.
const WRITES_LITTLE_FOR: Duration = Duration::from_secs(1);

/// The steps of SQLite's program between two looks for other work. The
/// longest wait between two looks was 140 ms, in the store of 3 GB.
const PROGRAM_STEPS: i32 = 1_000;

/// SQLite's own setting: it takes the log in once it has this many pages.
const LOG_TAKEN_IN_AT: i64 = 1_000;

/// How often it is tried to take in the long log of a `VACUUM`, with a second
/// between, while someone still reads the store as it was.
const TRIES_TO_TAKE_IN: u32 = 60;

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
    /// There is much, but the store is an older one and has to be made anew.
    Older,
}

/// How making a store anew went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    /// It is done, and the store's log holds all of it.
    Anew,
    /// Something came first, or it isn't worth it any more.
    NotBegun,
    /// Something else came first after this time.
    Stopped(Duration),
}

/// What is left to do for the stores after they gave space back for a moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SpaceLeft {
    /// Nothing, or nothing that can be done now.
    Nothing,
    /// Making a store anew, once nobody has used the app for a while.
    ForARest,
    /// More of the same.
    More,
}

/// The tries at making one store anew since it last worked. The mail store's
/// settings keep them, as the other stores have no settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Tries {
    failed: u32,
    /// When the last one began, in milliseconds of Unix time.
    last: i64,
}

impl Tries {
    fn key(store: &str) -> String {
        format!("space.tries:{store}")
    }

    /// The tries for `store`. What doesn't read counts as none.
    fn kept(settings: &Connection, store: &str) -> Result<Self> {
        let kept: Option<String> = settings
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                [Self::key(store)],
                |row| row.get(0),
            )
            .optional()?;
        Ok(kept
            .and_then(|kept| serde_json::from_str(&kept).ok())
            .unwrap_or_default())
    }

    fn keep(self, settings: &Connection, store: &str) -> Result<()> {
        if self == Self::default() {
            settings.execute(
                "DELETE FROM app_settings WHERE key = ?1",
                [Self::key(store)],
            )?;
        } else {
            settings.execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![Self::key(store), serde_json::to_string(&self)?],
            )?;
        }
        Ok(())
    }

    /// How long the store is left alone after the last one.
    fn wait(self) -> Duration {
        let doubled = 1u32
            .checked_shl(self.failed.saturating_sub(1))
            .unwrap_or(u32::MAX);
        TRIES_AGAIN_AFTER.saturating_mul(doubled).min(LONGEST_BREAK)
    }

    /// Whether the next one can begin at `now`. A clock that was set back
    /// doesn't make it wait for the old time to come again.
    fn next_is_due(self, now: i64) -> bool {
        !(0..self.wait().as_millis() as i64).contains(&now.saturating_sub(self.last))
    }

    /// These and one that begins at `now`, which has failed unless something
    /// better is said of it. So one that the app's end cuts off counts too.
    fn with_one_begun(self, now: i64) -> Self {
        Self {
            failed: self.failed.saturating_add(1),
            last: now,
        }
    }

    /// These once the one that began at `now` has ended.
    fn after(self, now: i64, made: &Result<Made>) -> Self {
        match made {
            Ok(Made::Anew) => Self::default(),
            Ok(Made::NotBegun) => self,
            Ok(Made::Stopped(after)) if *after < WRITES_LITTLE_FOR => Self { last: now, ..self },
            Ok(Made::Stopped(_)) | Err(_) => self.with_one_begun(now),
        }
    }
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

const FULL_FLUSH: &str = "checkpoint_fullfsync";

/// Whether this connection has the drive itself write out what the log and the
/// file hold, each before the other is touched, as it takes the log in.
/// Apple's systems leave it in the drive's own memory otherwise, where a power
/// cut can take it. That is for when the log is the only other copy of the
/// whole store. Elsewhere the setting changes nothing.
pub(super) fn flush_fully(conn: &Connection, fully: bool) -> rusqlite::Result<()> {
    conn.pragma_update(None, FULL_FLUSH, fully)
}

fn flushes_fully(conn: &Connection) -> rusqlite::Result<bool> {
    conn.pragma_query_value(None, FULL_FLUSH, |row| row.get(0))
}

/// Do `work` with [`flush_fully`] on.
fn flushed_fully<T>(conn: &Connection, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let before = flushes_fully(conn)?;
    flush_fully(conn, true)?;
    let done = work();
    flush_fully(conn, before)?;
    done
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

/// Whether it is worth it to make an older store anew, and `room` finds enough
/// on the disks.
fn can_be_made_anew(
    conn: &Connection,
    path: &Path,
    limits: VacuumLimits,
    room: impl Fn(&Path) -> Option<u64>,
) -> Result<bool> {
    let space = Space::of(conn)?;
    if !space.is_worth_a_vacuum(limits) {
        return Ok(false);
    }
    // SQLite asks for up to twice the store's size. The copy goes to the
    // folder for temporary files, which can be on another disk.
    let needed = (space.pages * space.page_size).unsigned_abs() * 2;
    let has_room = |folder: &Path| room(folder).is_some_and(|room| room >= needed);
    let (Some(folder), Some(temporary)) = (path.parent(), temporary_folder(conn)?) else {
        return Ok(false);
    };
    Ok(has_room(folder) && has_room(&temporary))
}

/// Make an older store anew, so that its file can shrink from then on, if it
/// can be. `gives_way` stops it. Once it is done `conn` flushes fully, until
/// the log is taken in.
fn make_anew(
    conn: &mut Connection,
    path: &Path,
    limits: VacuumLimits,
    gives_way: impl Fn() -> bool + Send + 'static,
    room: impl Fn(&Path) -> Option<u64>,
) -> Result<Made> {
    if can_shrink(conn)? || gives_way() || !can_be_made_anew(conn, path, limits, room)? {
        return Ok(Made::NotBegun);
    }
    let started = Instant::now();
    let flushed_fully = flushes_fully(conn)?;
    flush_fully(conn, true)?;
    conn.progress_handler(PROGRAM_STEPS, Some(gives_way))?;
    // The log is taken in afterwards, by a connection of its own.
    let made = conn
        .execute_batch("PRAGMA wal_autocheckpoint = 0; PRAGMA auto_vacuum = INCREMENTAL; VACUUM;");
    conn.progress_handler(0, None::<fn() -> bool>)?;
    let _ = conn.release_memory();
    let Err(error) = made else {
        return Ok(Made::Anew);
    };
    conn.pragma_update(None, "wal_autocheckpoint", LOG_TAKEN_IN_AT)?;
    flush_fully(conn, flushed_fully)?;
    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
        return Ok(Made::Stopped(started.elapsed()));
    }
    let error = CoreError::from(error);
    if repair::out_of_room(&error) {
        let _ = cut_log(conn);
    }
    Err(error)
}

/// The folder SQLite puts temporary files in, if it doesn't keep what is in
/// them in memory. A copy of the whole store has no place there.
fn temporary_folder(conn: &Connection) -> rusqlite::Result<Option<PathBuf>> {
    if temporary::are_in_memory(conn)? {
        return Ok(None);
    }
    Ok(first_temporary_folder(temporary::folder(conn)?))
}

/// The first of these that SQLite may write to, as it looks for one itself.
#[cfg(unix)]
fn first_temporary_folder(own: Option<PathBuf>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let named = ["SQLITE_TMPDIR", "TMPDIR"].map(std::env::var_os);
    let usual = ["/var/tmp", "/usr/tmp", "/tmp", "."];
    own.into_iter()
        .chain(named.into_iter().flatten().map(PathBuf::from))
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
fn first_temporary_folder(own: Option<PathBuf>) -> Option<PathBuf> {
    Some(own.unwrap_or_else(std::env::temp_dir))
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
    let waiting = flushed_fully(&conn, || Ok(take_log_in(&conn)?));
    close_connection(conn, path);
    waiting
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
    /// store has much of it, and say what is left to do. For when no work is
    /// under way: it stops as soon as there is something to write. Where the
    /// app is not in `front`, nothing is given and nothing is left, as the
    /// system may stop the app there and asking again would only keep it
    /// awake. A store without an open connection is left alone.
    ///
    /// An older store is made anew once the app has `rested`. `settings` is
    /// the mail store, which keeps the tries at that under the name `store`.
    pub(crate) async fn give_space_back(
        &self,
        settings: &Self,
        store: &'static str,
        rested: bool,
        front: watch::Receiver<bool>,
    ) -> Result<SpaceLeft> {
        self.give_space_back_within(LIMITS, settings, store, rested, front)
            .await
    }

    async fn give_space_back_within(
        &self,
        limits: VacuumLimits,
        settings: &Self,
        store: &'static str,
        rested: bool,
        front: watch::Receiver<bool>,
    ) -> Result<SpaceLeft> {
        if self.cache_usage().await?.is_empty() {
            return Ok(SpaceLeft::Nothing);
        }
        let db = self.ready().await?;
        let writer = db.write_tx.as_ref().unwrap();
        let queue = writer.clone();
        let path = db.path.clone();
        let still_in_front = front.clone();
        let (given, too_long) = db
            .call(writer, move |conn| {
                temporary::make_folder_again(conn)?;
                let given = if can_shrink(conn)? {
                    give_back(conn, || someone_waits(&queue) || !*still_in_front.borrow())?
                } else if can_be_made_anew(conn, &path, limits, free_room)? {
                    Given::Older
                } else {
                    Given::Enough
                };
                Ok((given, given == Given::Enough && is_too_long(conn, &path)?))
            })
            .await?;
        if too_long {
            db.shorten_file().await?;
        }
        if !*front.borrow() {
            return Ok(SpaceLeft::Nothing);
        }
        match given {
            Given::Enough => Ok(SpaceLeft::Nothing),
            Given::Part => Ok(SpaceLeft::More),
            Given::Older => {
                db.try_to_make_anew(limits, settings, store, rested, front)
                    .await
            }
        }
    }

    /// Make this older store anew if its next try is due and the app has
    /// `rested`.
    async fn try_to_make_anew(
        &self,
        limits: VacuumLimits,
        settings: &Self,
        store: &'static str,
        rested: bool,
        front: watch::Receiver<bool>,
    ) -> Result<SpaceLeft> {
        let before = settings.read(move |conn| Tries::kept(conn, store)).await?;
        let now = now_ms();
        if !before.next_is_due(now) {
            return Ok(SpaceLeft::Nothing);
        }
        if !rested {
            return Ok(SpaceLeft::ForARest);
        }
        let begun = before.with_one_begun(now);
        settings.write(move |conn| begun.keep(conn, store)).await?;
        let made = self.make_anew(limits, front).await;
        let after = before.after(now, &made);
        if after != begun {
            settings.write(move |conn| after.keep(conn, store)).await?;
        }
        made.map(|_| SpaceLeft::Nothing)
    }

    /// Make this older store anew, take its log in and cut its file.
    async fn make_anew(&self, limits: VacuumLimits, front: watch::Receiver<bool>) -> Result<Made> {
        let writer = self.write_tx.as_ref().unwrap();
        let queue = writer.clone();
        let path = self.path.clone();
        let made = self
            .call(writer, move |conn| {
                let gives_way = move || someone_waits(&queue) || !*front.borrow();
                make_anew(conn, &path, limits, gives_way, free_room)
            })
            .await?;
        if made == Made::Anew {
            let taken_in = self.take_long_log_in().await;
            // From here on the writer takes the log in again as it writes.
            self.call(writer, |conn| {
                Ok(conn.pragma_update(None, "wal_autocheckpoint", LOG_TAKEN_IN_AT)?)
            })
            .await?;
            let all_of_it = taken_in?;
            self.shorten_file().await?;
            if all_of_it {
                self.call(writer, |conn| Ok(flush_fully(conn, false)?))
                    .await?;
            }
        }
        Ok(made)
    }

    /// Take in the log of a store that was made anew while others go on
    /// writing, and say whether that is done. Someone who reads for longer
    /// leaves it to the writer.
    async fn take_long_log_in(&self) -> Result<bool> {
        for _ in 0..TRIES_TO_TAKE_IN {
            let path = self.path.clone();
            let waiting = tokio::task::spawn_blocking(move || take_log_in_apart(&path))
                .await
                .map_err(|error| CoreError::Other(error.to_string()))??;
            if waiting <= LONGEST_WAITING_LOG {
                return Ok(true);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(false)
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
            // Any write can take the log in, this one too.
            flushed_fully(conn, || {
                // SQLite looks at the file's length only with something to
                // take in, such as the page that has this number.
                let version: i64 =
                    conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
                conn.pragma_update(None, "user_version", version)?;
                if take_log_in(conn)? == 0 {
                    // The log's own file is as long as it ever was, too.
                    // Whoever reads now keeps it from being cut, until another
                    // time.
                    let _ = cut_log(conn);
                }
                Ok(())
            })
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

    /// A go of the app while `front` says where it is. The store keeps the
    /// tries itself, as the mail store does.
    async fn go(db: &Db, front: watch::Receiver<bool>) -> SpaceLeft {
        db.give_space_back(db, "mail", true, front).await.unwrap()
    }

    async fn give_all(db: &Db) {
        while go(db, front(true)).await == SpaceLeft::More {}
    }

    /// As [`go`], with the limits of the tests' stores.
    async fn go_small(db: &Db, rested: bool, front: watch::Receiver<bool>) -> SpaceLeft {
        db.give_space_back_within(SMALL, db, "mail", rested, front)
            .await
            .unwrap()
    }

    async fn tries(db: &Db) -> Tries {
        db.read(|conn| Tries::kept(conn, "mail")).await.unwrap()
    }

    async fn keep(db: &Db, tries: Tries) {
        db.write(move |conn| tries.keep(conn, "mail"))
            .await
            .unwrap();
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
        assert_eq!(go(&db, front(true)).await, SpaceLeft::Nothing);
        assert_eq!(length(&path), before);
        db.write(|conn| {
            assert_eq!(kind(conn), 0);
            assert_whole(conn);
            Ok(())
        })
        .await
        .unwrap();

        db.release_idle_connections().await.unwrap();
        assert_eq!(go(&db, front(true)).await, SpaceLeft::Nothing);
        assert!(db.cache_usage().await.unwrap().is_empty(), "still closed");
    }

    #[tokio::test]
    async fn space_is_not_given_back_while_the_app_is_not_in_front() {
        let directory = tempfile::tempdir().unwrap();
        let (_, conn) = store(&directory);
        let before = free(&conn);
        let db = Db::open(&directory.path().join("mail.db")).unwrap();
        let left = go(&db, front(false)).await;
        assert_eq!(left, SpaceLeft::Nothing, "asking again is of no use");
        assert_eq!(free(&conn), before);
        go(&db, front(true)).await;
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

        assert_eq!(go(&db, front(true)).await, SpaceLeft::Nothing);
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
        let left = go_small(&db, false, front(true)).await;
        assert_eq!(left, SpaceLeft::ForARest);
        assert_eq!(length(&path), before, "someone uses the app");
        assert_eq!(tries(&db).await, Tries::default());

        let left = go_small(&db, true, front(true)).await;
        assert_eq!(left, SpaceLeft::Nothing);
        assert_eq!(tries(&db).await, Tries::default(), "it came to its end");
        let after = length(&path);
        assert!(after < before / 2, "{before} bytes became {after}");
        let log = length(&beside(&path, "-wal"));
        assert!(log < 100_000, "only the end of the try is in it: {log}");
        db.write(|conn| {
            assert_eq!(kind(conn), 2);
            assert_eq!(free(conn), 0);
            assert_whole(conn);
            let at: i64 = conn.pragma_query_value(None, "wal_autocheckpoint", |row| row.get(0))?;
            assert_eq!(at, LOG_TAKEN_IN_AT);
            assert!(!flushes_fully(conn)?, "the log was taken in");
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
    async fn making_a_store_anew_stops_for_other_work() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let directory = tempfile::tempdir().unwrap();
        let (path, mut conn) = older_store_alone(&directory).await;
        // The first look is the one before it starts.
        let looks = std::sync::Arc::new(AtomicU32::new(0));
        let seen = looks.clone();
        let gives_way = move || seen.fetch_add(1, Ordering::Relaxed) >= 5;
        let made = make_anew(&mut conn, &path, SMALL, gives_way, enough_room).unwrap();
        assert!(matches!(made, Made::Stopped(_)), "{made:?}");
        assert!(!flushes_fully(&conn).unwrap(), "as it was");
        assert_eq!(looks.load(Ordering::Relaxed), 6, "it had begun");
        assert_eq!(kind(&conn), 0);
        assert_whole(&conn);

        let made = make_anew(&mut conn, &path, SMALL, || true, enough_room).unwrap();
        assert_eq!(made, Made::NotBegun);
        let made = make_anew(&mut conn, &path, SMALL, || false, enough_room).unwrap();
        assert_eq!(made, Made::Anew);
    }

    #[test]
    fn the_break_after_a_failed_try_doubles_up_to_a_day() {
        let minutes = |failed| Tries { failed, last: 0 }.wait().as_secs() / 60;
        let breaks = [0, 1, 2, 3, 8, 9, 40, u32::MAX].map(minutes);
        assert_eq!(breaks, [10, 10, 20, 40, 1_280, 1_440, 1_440, 1_440]);

        const MINUTE: i64 = 60_000;
        let now = 1_000_000 * MINUTE;
        assert!(Tries::default().next_is_due(now));
        let once = Tries::default().with_one_begun(now);
        assert!(!once.next_is_due(now));
        assert!(!once.next_is_due(now + 10 * MINUTE - 1));
        assert!(once.next_is_due(now + 10 * MINUTE));
        assert!(once.next_is_due(now - MINUTE), "the clock was set back");
        let twice = once.with_one_begun(now);
        assert!(!twice.next_is_due(now + 20 * MINUTE - 1));
        assert!(twice.next_is_due(now + 20 * MINUTE));
    }

    #[test]
    fn a_try_that_wrote_little_does_not_count_as_failed() {
        let before = Tries { failed: 2, last: 5 };
        let ended = |made| before.after(9, &made);
        let failed = Tries { failed: 3, last: 9 };
        assert_eq!(ended(Ok(Made::Anew)), Tries::default());
        assert_eq!(ended(Ok(Made::NotBegun)), before);
        let little = Made::Stopped(Duration::from_millis(900));
        assert_eq!(ended(Ok(little)), Tries { failed: 2, last: 9 });
        assert_eq!(ended(Ok(Made::Stopped(WRITES_LITTLE_FOR))), failed);
        assert_eq!(ended(Err(CoreError::Other("no".into()))), failed);
    }

    /// The tries stay in the store, so a new start goes on from them.
    #[tokio::test]
    async fn a_failed_try_counts_after_a_new_start() {
        let directory = tempfile::tempdir().unwrap();
        let (path, db) = older_store(&directory).await;
        // The app ended while the third one ran.
        let begun = Tries { failed: 2, last: 0 }.with_one_begun(now_ms() - 30 * 60_000);
        keep(&db, begun).await;
        drop(db);

        let db = Db::open(&path).unwrap();
        for rested in [false, true] {
            let left = go_small(&db, rested, front(true)).await;
            assert_eq!(left, SpaceLeft::Nothing, "40 minutes have to pass");
        }
        assert_eq!(tries(&db).await, begun);
        assert_eq!(db.write(|conn| Ok(kind(conn))).await.unwrap(), 0);

        let due = Tries {
            last: begun.last - 10 * 60_000,
            ..begun
        };
        keep(&db, due).await;
        let left = go_small(&db, false, front(true)).await;
        assert_eq!(left, SpaceLeft::ForARest);
        assert_eq!(tries(&db).await, due, "waiting is no try");
        go_small(&db, true, front(true)).await;
        assert_eq!(tries(&db).await, Tries::default());
        assert_eq!(db.write(|conn| Ok(kind(conn))).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn an_older_store_is_not_made_anew_while_the_app_is_not_in_front() {
        let directory = tempfile::tempdir().unwrap();
        let (_, db) = older_store(&directory).await;
        let left = go_small(&db, true, front(false)).await;
        assert_eq!(left, SpaceLeft::Nothing);
        assert_eq!(db.write(|conn| Ok(kind(conn))).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn making_a_store_anew_needs_room_in_both_places() {
        let _alone = temporary::folder_of_a_test();
        let directory = tempfile::tempdir().unwrap();
        let (path, mut conn) = older_store_alone(&directory).await;
        let folder = directory.path().to_owned();
        let temporary = temporary_folder(&conn).unwrap().unwrap();
        assert_ne!(folder, temporary);
        let needed = 2 * length(&path) as u64;
        for full in [&folder, &temporary] {
            let room = |asked: &Path| Some(needed - u64::from(asked == full));
            let made = make_anew(&mut conn, &path, SMALL, || false, room).unwrap();
            assert_eq!(made, Made::NotBegun, "no room in {}", full.display());
            assert_eq!(kind(&conn), 0);
        }
        let room = |_: &Path| Some(needed);
        let made = make_anew(&mut conn, &path, SMALL, || false, room).unwrap();
        assert_eq!(made, Made::Anew);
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
        let made = make_anew(&mut conn, &path, SMALL, || false, enough_room).unwrap();
        assert_eq!(made, Made::Anew);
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
        let made = make_anew(&mut conn, &path, SMALL, gives_way, enough_room).unwrap();
        assert_eq!(made, Made::Anew);
        copy(&path, &after);
        // The log as it was when half of it was written.
        let cut = directory.path().join("cut.db");
        copy(&after, &cut);
        let log = std::fs::OpenOptions::new()
            .write(true)
            .open(beside(&cut, "-wal"))
            .unwrap();
        log.set_len(log.metadata().unwrap().len() / 2).unwrap();
        drop(log);
        for (left, is) in [(&during, 0), (&cut, 0), (&after, 2)] {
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
        let (_, mail) = older_store(&directory).await;
        let calendar = Db::open_calendar(&at("calendar.db")).unwrap();
        let files = Db::open_files(&at("files.db")).unwrap();
        let backup = at("backup");
        let (made, given) = tokio::join!(
            snapshot::create(&mail, &calendar, &files, None, &backup),
            go_small(&mail, true, front(true)),
        );
        assert_eq!(given, SpaceLeft::Nothing);
        let made = made.unwrap();
        assert_whole(&Connection::open(backup.join(made.mail.file)).unwrap());

        keep(&mail, Tries::default()).await;
        let (rebuilt, given) = tokio::join!(mail.rebuild(), go_small(&mail, true, front(true)),);
        assert_eq!(given, SpaceLeft::Nothing);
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

    /// Notes how SQLite has a connection's file and log written to the disk.
    mod syncs {
        use rusqlite::{Connection, ffi};
        use std::cell::{Cell, RefCell};

        type Sync = unsafe extern "C" fn(*mut ffi::sqlite3_file, i32) -> i32;

        thread_local! {
            static SQLITES_OWN: Cell<Option<Sync>> = const { Cell::new(None) };
            static SEEN: RefCell<Vec<(&'static str, i32)>> = const { RefCell::new(Vec::new()) };
        }

        fn noted(what: &'static str, file: *mut ffi::sqlite3_file, flags: i32) -> i32 {
            SEEN.with_borrow_mut(|seen| seen.push((what, flags)));
            // SAFETY: SQLite's own function with its own arguments.
            unsafe { SQLITES_OWN.get().unwrap()(file, flags) }
        }

        unsafe extern "C" fn of_store(file: *mut ffi::sqlite3_file, flags: i32) -> i32 {
            noted("store", file, flags)
        }

        unsafe extern "C" fn of_log(file: *mut ffi::sqlite3_file, flags: i32) -> i32 {
            noted("log", file, flags)
        }

        /// From now on, for as long as `conn` has these files open.
        pub fn note(conn: &Connection) {
            for (which, sync) in [
                (ffi::SQLITE_FCNTL_FILE_POINTER, of_store as Sync),
                (ffi::SQLITE_FCNTL_JOURNAL_POINTER, of_log as Sync),
            ] {
                let mut file: *mut ffi::sqlite3_file = std::ptr::null_mut();
                // SAFETY: SQLite gives its open file, whose functions stay
                // the same but for the one that calls the old one.
                unsafe {
                    let asked = ffi::sqlite3_file_control(
                        conn.handle(),
                        c"main".as_ptr(),
                        which,
                        (&raw mut file).cast(),
                    );
                    assert_eq!(asked, ffi::SQLITE_OK);
                    let mut functions = std::ptr::read((*file).pMethods);
                    SQLITES_OWN.set(functions.xSync);
                    functions.xSync = Some(sync);
                    (*file).pMethods = Box::leak(Box::new(functions));
                }
            }
        }

        pub fn take() -> Vec<(&'static str, i32)> {
            SEEN.take()
        }
    }

    /// Apple's systems need the full flush, and SQLite asks for it on the
    /// others alike, where it is the same as the other.
    #[test]
    fn the_log_and_the_file_are_flushed_fully_and_only_then() {
        use rusqlite::ffi::{SQLITE_SYNC_FULL as FULL, SQLITE_SYNC_NORMAL as NORMAL};
        let directory = tempfile::tempdir().unwrap();
        let conn = open_connection(&directory.path().join("mail.db"), StoreKind::Mail).unwrap();
        conn.execute_batch("CREATE TABLE probe(id INTEGER)")
            .unwrap();
        syncs::note(&conn);
        let write = || conn.execute("INSERT INTO probe VALUES (1)", []).unwrap();
        // SQLite's flag that only the file's content matters can be there too.
        let kinds = || -> Vec<_> {
            let seen = syncs::take().into_iter();
            seen.map(|(what, flags)| (what, flags & 0xF)).collect()
        };

        write();
        syncs::take();
        assert_eq!(flushed_fully(&conn, || Ok(take_log_in(&conn)?)).unwrap(), 0);
        assert_eq!(kinds(), [("log", FULL), ("store", FULL)]);
        assert!(!flushes_fully(&conn).unwrap(), "as it was");

        write();
        syncs::take();
        assert_eq!(take_log_in(&conn).unwrap(), 0);
        assert_eq!(kinds(), [("log", NORMAL), ("store", NORMAL)]);

        flush_fully(&conn, true).unwrap();
        let failed = flushed_fully(&conn, || Err::<(), _>(CoreError::Other("no".into())));
        assert!(failed.is_err());
        assert!(flushes_fully(&conn).unwrap(), "as it was");
    }

    /// Both places that take the log of a whole store in flush it fully, and
    /// the writer writes as before afterwards.
    #[tokio::test]
    async fn the_writer_has_its_own_flush_again() {
        let directory = tempfile::tempdir().unwrap();
        let (_, db) = older_store(&directory).await;
        db.write(|conn| {
            conn.execute("INSERT INTO older VALUES (1)", [])?;
            // Every write takes the log in.
            conn.pragma_update(None, "wal_autocheckpoint", 1)?;
            syncs::note(conn);
            Ok(())
        })
        .await
        .unwrap();
        db.shorten_file().await.unwrap();
        db.write(|conn| {
            let seen = syncs::take();
            let full = rusqlite::ffi::SQLITE_SYNC_FULL;
            assert!(seen.iter().any(|(what, _)| *what == "store"), "{seen:?}");
            assert!(seen.iter().all(|(_, how)| how & 0xF == full), "{seen:?}");
            assert!(!flushes_fully(conn)?);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// Someone who reads the store as it was for minutes leaves the whole of
    /// it in the log for the writer to take in.
    #[tokio::test(start_paused = true)]
    async fn the_writer_flushes_a_log_fully_that_a_reader_held_up() {
        let directory = tempfile::tempdir().unwrap();
        let (path, db) = older_store(&directory).await;
        let reader = open_connection(&path, StoreKind::Mail).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let before = free(&reader);
        go_small(&db, true, front(true)).await;
        assert_eq!(free(&reader), before);
        db.write(|conn| {
            assert_eq!(kind(conn), 2);
            assert!(flushes_fully(conn)?, "the log is still there");
            syncs::note(conn);
            Ok(())
        })
        .await
        .unwrap();
        reader.execute_batch("COMMIT").unwrap();
        db.write(|conn| {
            conn.execute("INSERT INTO older VALUES (1)", [])?;
            let seen = syncs::take();
            let full = rusqlite::ffi::SQLITE_SYNC_FULL;
            assert!(seen.iter().any(|(what, _)| *what == "store"), "{seen:?}");
            assert!(seen.iter().all(|(_, how)| how & 0xF == full), "{seen:?}");
            assert_whole(conn);
            Ok(())
        })
        .await
        .unwrap();
    }

    /// A store whose log is longer than a closing connection leaves it.
    fn store_with_a_long_log(directory: &tempfile::TempDir) -> (PathBuf, Connection) {
        let path = directory.path().join("mail.db");
        drop(Db::open(&path).unwrap());
        let conn = open_connection(&path, StoreKind::Mail).unwrap();
        assert!(!flushes_fully(&conn).unwrap(), "nothing was left");
        conn.execute_batch(
            "PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE space_probe(id INTEGER PRIMARY KEY, body BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
             INSERT INTO space_probe SELECT i, randomblob(4000) FROM n;",
        )
        .unwrap();
        (path, conn)
    }

    /// The app can end before it takes the log of a whole store in, and the
    /// next start does it.
    #[test]
    fn a_long_log_left_by_an_app_that_ended_is_flushed_fully() {
        let directory = tempfile::tempdir().unwrap();
        let (path, _conn) = store_with_a_long_log(&directory);
        let left = directory.path().join("left.db");
        std::fs::copy(&path, &left).unwrap();
        std::fs::copy(beside(&path, "-wal"), beside(&left, "-wal")).unwrap();
        let next = open_connection(&left, StoreKind::Mail).unwrap();
        assert!(flushes_fully(&next).unwrap());
        assert_eq!(rows(&next), 5_000);
    }

    /// The last connection to close takes a long log in, whichever it is.
    #[test]
    fn a_long_log_is_flushed_fully_by_the_last_to_close() {
        let directory = tempfile::tempdir().unwrap();
        let (path, conn) = store_with_a_long_log(&directory);
        syncs::note(&conn);
        close_connection(conn, &path);
        let seen = syncs::take();
        let full = rusqlite::ffi::SQLITE_SYNC_FULL;
        assert!(seen.iter().any(|(what, _)| *what == "store"), "{seen:?}");
        assert!(seen.iter().all(|(_, how)| how & 0xF == full), "{seen:?}");
        assert!(!beside(&path, "-wal").exists());
        let next = open_connection(&path, StoreKind::Mail).unwrap();
        assert_eq!(rows(&next), 5_000);
    }

    #[tokio::test]
    async fn the_temporary_folder_is_made_again() {
        let _alone = temporary::folder_of_a_test();
        let directory = tempfile::tempdir().unwrap();
        let (_, conn) = store(&directory);
        temporary::keep_beside_stores(directory.path());
        let own = temporary::folder(&conn).unwrap().unwrap();
        std::fs::remove_dir(&own).unwrap();
        let db = Db::open(&directory.path().join("mail.db")).unwrap();
        go(&db, front(true)).await;
        assert!(own.is_dir());
    }

    /// The copy of the store goes to the folder beside it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_store_is_copied_beside_itself() {
        let _alone = temporary::folder_of_a_test();
        let directory = tempfile::tempdir().unwrap();
        temporary::keep_beside_stores(directory.path());
        let (path, mut conn) = older_store_alone(&directory).await;
        let own = temporary_folder(&conn).unwrap().unwrap();
        assert_eq!(own.parent(), Some(directory.path()));
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let found = seen.clone();
        let look = move || {
            // The open files of this process, with names or without.
            let files = std::fs::read_dir("/proc/self/fd").unwrap().flatten();
            if files
                .filter_map(|file| std::fs::read_link(file.path()).ok())
                .any(|file| file.starts_with(&own))
            {
                found.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            false
        };
        let made = make_anew(&mut conn, &path, SMALL, look, enough_room).unwrap();
        assert_eq!(made, Made::Anew);
        assert!(seen.load(std::sync::atomic::Ordering::Relaxed));
        assert_whole(&conn);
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
        }
        let made = make_anew(&mut conn, &path, SMALL, || false, enough_room).unwrap();
        assert_eq!(made, Made::Anew);
        assert_whole(&conn);
    }
}
