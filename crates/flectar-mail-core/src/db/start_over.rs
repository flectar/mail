//! Starts a store over from what can still be read of its damaged file
//! (#948).
//!
//! A rebuild ([`super::repair`]) is whole or nothing, and never chooses what
//! to give up. Where SQLite cannot read every row that choice is the user's,
//! and this is what follows from it. A new file gets its schema from this
//! app's migrations, never from what the damaged file says of itself. The
//! tables a store's [`Plan`] names are filled with every row of them that
//! SQLite still reads, and all others start as a new store has them. Rows
//! that then point at rows that are gone follow the rules their tables give
//! for that. The new file takes the store's name the way a rebuilt one does,
//! and the damaged one stays beside it as long.
//!
//! Only SQLite's own reads are trusted. Pages no table leads to any more are
//! not searched for rows: what such a search finds can be rows that were
//! deleted, or rows of another table.
//!
//! The caller holds no connection to the store, and nothing opens the store
//! while this runs: an opening of it in this app waits until this is done
//! ([`alone_with`]).

use super::repair::{
    ASIDE, BUILDING, Progress, SQLITE_COMPANIONS, Stop, WAITS_FOR_OTHERS, alone_with, beside,
    close_whole, fill_search_tables, out_of_room, quoted, remove_database, remove_if_there, swap,
    tidy,
};
use super::{StoreKind, open_connection, open_existing, says_damaged};
use crate::error::{CoreError, Result};
use rusqlite::config::DbConfig;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, ErrorCode, params, params_from_iter};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// How a start over's time is shared out for its watcher: the carried rows
/// first, then the search tables that are made from them, then what the
/// store's plan makes of it all, which is where the time goes when the plan
/// reads the mail that is kept as files. The rest is the check of the new
/// file, which says nothing of how far it has got.
const COPYING: f32 = 0.1;
const SEARCHING: f32 = 0.05;
const SETTLING: f32 = 0.7;

/// How many keys of a table are read before their rows are taken.
const KEYS_AT_ONCE: usize = if cfg!(test) { 48 } else { 4_096 };
/// How many rows one statement takes.
const ROWS_AT_ONCE: usize = if cfg!(test) { 7 } else { 256 };
/// How many times the part of one table that did not read is looked into
/// for rows that do ([`Copying::between`]).
const LOOKS: usize = 4_096;
/// How far past the highest row that read a table is looked into when its
/// top does not read.
const PAST_THE_TOP: i64 = 65_536;
/// How many times rows that point at rows that are gone are looked for.
/// Each time takes those the time before left pointing at nothing.
const CLEANINGS: usize = 64;

/// What starting a store over needs to know of the store.
pub(crate) trait Plan {
    fn kind(&self) -> StoreKind;

    /// This app's schema version of the store.
    fn latest(&self) -> i64;

    /// Bring a new file of the store to schema `version` and no further.
    fn migrate_to(&self, conn: &mut Connection, version: i64) -> Result<()>;

    /// Whether the rows of `table` are carried over. Every other table
    /// starts as a new store has it.
    fn carries(&self, table: &str) -> bool;

    /// What is read aside of tables that are not carried.
    fn asides(&self) -> Vec<Aside> {
        Vec::new()
    }

    /// Make of the new file, which has this app's schema and the carried
    /// rows by now, a store the app can open. Its search tables hold what
    /// its tables do, and keep doing so through whatever is written the way
    /// the app writes it. What was read aside is in the schema `aside`, each
    /// table of it there even where nothing read. `so_far` takes how much of
    /// this is done, from 0 to 1. No transaction is open when this returns.
    fn settle(
        &mut self,
        _conn: &mut Connection,
        _taken: &Taken,
        _so_far: &dyn Fn(f32),
    ) -> Result<()> {
        Ok(())
    }

    /// The new file is whole and takes the store's name next. Whatever the
    /// store's old rows were named by outside the store goes here.
    fn before_swap(&mut self, _taken: &Taken) -> Result<()> {
        Ok(())
    }
}

/// Columns of a table read aside for [`Plan::settle`]: of one that is not
/// carried, or of a carried one as its rows were before those that point at
/// rows that are gone followed their table's rules.
pub(crate) struct Aside {
    /// The table in the damaged file.
    pub table: &'static str,
    /// The table they are put in, in the schema `aside`. No table of the
    /// store has this name, so that no statement means one for the other.
    pub name: &'static str,
    pub columns: &'static [&'static str],
    /// Those of them that an older schema may not have yet, where they hold
    /// nothing in any row. Nothing of the table is read where it lacks one
    /// of the others.
    pub newer: &'static [&'static str],
    /// A condition on those columns that a row must meet.
    pub only: Option<&'static str>,
}

/// How much of a table was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Took {
    /// Every row.
    Whole { rows: u64 },
    /// The rows that could be read. Others are gone with the damaged pages.
    Part { rows: u64 },
    /// No row could be read.
    Nothing,
}

impl Took {
    pub fn rows(self) -> u64 {
        match self {
            Took::Whole { rows } | Took::Part { rows } => rows,
            Took::Nothing => 0,
        }
    }

    pub fn is_whole(self) -> bool {
        matches!(self, Took::Whole { .. })
    }
}

/// What a start over took from the damaged file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Taken {
    /// The schema version the damaged file was at. `None` when not even
    /// that could be read: the store then starts as a new one.
    pub version: Option<i64>,
    /// What was taken of each carried table that schema version has.
    pub tables: BTreeMap<String, Took>,
    /// The same for what was read aside, by the name of its table there. A
    /// table the damaged file's schema version does not have yet held
    /// nothing, and all of that was taken.
    pub asides: BTreeMap<String, Took>,
    /// Numbers that carried rows named and no row has, by the table they
    /// were named in: the rows of that table that are gone and were still
    /// pointed at.
    pub missing: BTreeMap<String, BTreeSet<i64>>,
    /// Where the damaged file is kept.
    pub damaged_file: PathBuf,
}

impl Taken {
    /// Whether every row of the carried table `table` was taken. A table
    /// the damaged file's schema version does not have lost nothing.
    pub fn whole(&self, table: &str) -> bool {
        self.tables.get(table).is_none_or(|took| took.is_whole())
    }
}

/// How a start over ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOver {
    /// The store's file is a new one, with what could be read.
    Done(Taken),
    /// Something else has the store open. Nothing was changed.
    InUse,
    /// The device has no room for the new file. Nothing was changed.
    NoRoom,
}

/// How the name of the file ends that asks for a store to start over.
const ASKED: &str = ".start-over";

/// Ask for the store at `path` to start over as the app opens next. A start
/// over runs before anything has the store open, and the app that is asked
/// has it open, so an empty file beside the store asks the launch that
/// follows.
pub(crate) fn ask(path: &Path) -> std::io::Result<()> {
    let asked = beside(path, ASKED);
    if let Some(folder) = asked.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::File::create(asked)?.sync_all()
}

/// Whether the store at `path` was asked to start over.
pub(crate) fn asked(path: &Path) -> bool {
    beside(path, ASKED).exists()
}

/// Take back what [`ask`] asked for.
pub(crate) fn forget_ask(path: &Path) -> std::io::Result<()> {
    remove_if_there(&beside(path, ASKED))
}

/// Start the store at `path` over as its `plan` says, and say how that
/// went. The store is the new one or exactly the one it was when this
/// returns, whatever it returns. `progress` says how far it has got
/// meanwhile.
pub(crate) fn start_over(
    path: &Path,
    plan: &mut dyn Plan,
    progress: &Progress,
) -> Result<StartOver> {
    let _running = progress.begin();
    let kind = plan.kind();
    // Until the swap is done, or the new file is cleared away.
    let _alone = alone_with(path);
    // What was asked for is begun once. A start over that does not get to
    // its end is not begun again by itself, launch after launch.
    forget_ask(path)?;
    tidy(path)?;
    let building = beside(path, BUILDING);
    let aside = beside(path, ASIDE);
    let built = build(path, &building, &aside, plan, progress);
    let outcome = match built {
        Ok(mut taken) => plan
            .before_swap(&taken)
            .and_then(|()| swap(path, &building))
            .map(|damaged_file| {
                taken.damaged_file = damaged_file;
                StartOver::Done(taken)
            }),
        Err(Stop::InUse) => Ok(StartOver::InUse),
        Err(Stop::Failed(error)) => Err(error),
        // Nothing here stops at what it cannot read.
        Err(Stop::Unreadable { table, sqlite }) => Err(CoreError::Other(format!(
            "starting the {kind} store over stopped at {}: {sqlite}",
            table.as_deref().unwrap_or("its file")
        ))),
    };
    let outcome = match outcome {
        Err(error) if out_of_room(&error) => Ok(StartOver::NoRoom),
        outcome => outcome,
    };
    let _ = remove_database(&aside);
    if !matches!(outcome, Ok(StartOver::Done(_))) {
        // A swap that stopped short has put back what it could itself.
        let _ = remove_database(&building);
    }
    match &outcome {
        Ok(StartOver::Done(taken)) => {
            let whole = taken.tables.values().filter(|took| took.is_whole()).count();
            tracing::info!(
                store = %kind,
                version = ?taken.version,
                tables = taken.tables.len(),
                whole,
                rows = taken.tables.values().map(|took| took.rows()).sum::<u64>(),
                "started a damaged store over"
            );
        }
        Ok(StartOver::InUse) => {
            tracing::warn!(store = %kind, "a damaged store is open elsewhere and stays as it is");
        }
        Ok(StartOver::NoRoom) => {
            tracing::warn!(store = %kind, "no room to start a damaged store over, which stays as it is");
        }
        Err(error) => {
            tracing::warn!(store = %kind, %error, "starting a damaged store over failed");
        }
    }
    outcome
}

/// Whether somebody else holds what a statement asked for.
fn held_elsewhere(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(failure.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Whether this is how reading a row that is damaged ends, or reading a
/// table or a column the damaged file does not have, or putting a row into
/// the new file that breaks its table's rules. A sound store of the schema
/// version the file names has none of them. Anything else is a failure of
/// the start over itself: no room, a disk that does not write.
fn unreadable(error: &rusqlite::Error) -> bool {
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => {
            says_damaged(error)
                || matches!(
                    failure.code,
                    ErrorCode::ConstraintViolation
                        | ErrorCode::TypeMismatch
                        | ErrorCode::TooBig
                        // What `READS_AS_TEXT` says of text that is none
                        // comes as this too.
                        | ErrorCode::Unknown
                )
        }
        rusqlite::Error::SqlInputError { .. }
        // A key that is not what SQLite gave it out as.
        | rusqlite::Error::FromSqlConversionFailure(..)
        | rusqlite::Error::Utf8Error(..)
        | rusqlite::Error::InvalidColumnType(..)
        | rusqlite::Error::IntegralValueOutOfRange(..) => true,
        _ => false,
    }
}

/// The SQL function that stops a statement at text that is not text.
const READS_AS_TEXT: &str = "reads_as_text";
/// How many values one call of it looks at: SQLite bounds a call's
/// arguments.
const VALUES_AT_ONCE: usize = 100;

/// SQLite hands out whatever bytes a text column holds, and where a page
/// that held the end of a long text was written over, those are not text.
/// This app stores none that is not UTF-8, so a row with such text is one
/// that does not read: the function fails the statement that meets it.
fn watch_text(reader: &Connection) -> rusqlite::Result<()> {
    reader.create_scalar_function(
        READS_AS_TEXT,
        -1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            for at in 0..ctx.len() {
                if let ValueRef::Text(text) = ctx.get_raw(at) {
                    std::str::from_utf8(text).map_err(|error| {
                        rusqlite::Error::UserFunctionError(
                            format!("text that is not text: {error}").into(),
                        )
                    })?;
                }
            }
            Ok(true)
        },
    )
}

/// The condition that every text among `columns` of a row is text.
fn all_text(columns: &[impl AsRef<str>]) -> String {
    columns
        .chunks(VALUES_AT_ONCE)
        .map(|some| format!("{READS_AS_TEXT}({})", listed(some)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Fill `building` from the store at `damaged` and close both.
fn build(
    damaged: &Path,
    building: &Path,
    aside: &Path,
    plan: &mut dyn Plan,
    progress: &Progress,
) -> std::result::Result<Taken, Stop> {
    let kind = plan.kind();
    let Some(file) = damaged.to_str() else {
        return Err(CoreError::Other("the store's path is not UTF-8".into()).into());
    };
    // Attaching a file that is not there would make one.
    if !damaged.try_exists()? {
        return Err(CoreError::Other("the store has no file".into()).into());
    }
    // This connection reads the damaged file and writes its rows, and does
    // nothing else with the new file: see `finish`.
    let reader = Connection::open_in_memory()?;
    reader.busy_timeout(WAITS_FOR_OTHERS)?;
    // The damaged file's schema is data here as everywhere (see
    // `open_connection`).
    reader.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    reader.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    // The new file's triggers would add to the carried rows what the copy
    // brings itself, and its rules for rows that point at others are seen
    // to once all of them are in.
    reader.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    reader.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA temp_store = FILE;")?;
    watch_text(&reader)?;

    let mut taken = Taken::default();
    // A file SQLite does not take for a database, or whose schema it cannot
    // read, gives nothing: where its tables are is in that schema alone.
    // Nor does a file with nothing in it, which stays that: SQLite would
    // remove a log beside it and write the start of a database into it.
    let attached = match std::fs::metadata(damaged)?.len() {
        0 => false,
        _ => match reader.execute("ATTACH DATABASE ?1 AS damaged", [file]) {
            Ok(_) => true,
            Err(error) if says_damaged(&error) => false,
            Err(error) => return Err(error.into()),
        },
    };
    // Whether SQLite took what the damaged file's log holds into the file.
    let mut folded = false;
    if attached {
        taken.version = match reader.query_row("PRAGMA damaged.user_version", [], |row| row.get(0))
        {
            Ok(version) => Some(version),
            Err(error) if says_damaged(&error) => None,
            Err(error) => return Err(error.into()),
        };
        // Nobody else has the store open, and nobody opens it before the new
        // file is whole (see `repair::fill`). A file too damaged for SQLite
        // to begin writing it is one nobody else writes either.
        let alone = match reader
            .execute_batch("PRAGMA damaged.locking_mode = EXCLUSIVE; BEGIN IMMEDIATE; COMMIT;")
        {
            Ok(()) => true,
            Err(error) if held_elsewhere(&error) => return Err(Stop::InUse),
            Err(error) if says_damaged(&error) => {
                // The transaction may have begun.
                let _ = reader.execute_batch("ROLLBACK");
                false
            }
            Err(error) => return Err(error.into()),
        };
        if alone {
            // The damaged file takes in what its write-ahead log holds, so
            // that it is whole by itself when it is kept under another name.
            match reader.query_row("PRAGMA damaged.wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(0) => folded = true,
                Ok(_) => return Err(Stop::InUse),
                Err(error) if held_elsewhere(&error) => return Err(Stop::InUse),
                // A log that cannot be read goes with the file it is of.
                Err(error) if says_damaged(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }

    let latest = plan.latest();
    let carried = match taken.version {
        Some(version) if version > latest => {
            return Err(CoreError::Other(format!(
                "{kind} database schema {version} requires a newer application; open this profile with a compatible version. Existing data has not been changed."
            ))
            .into());
        }
        // A file no migration ever ran on has no rows of this app's.
        Some(version) if version >= 1 => Some(version),
        _ => None,
    };
    // The new file, at the schema the damaged one has: its rows fit that
    // schema and no other.
    {
        let mut fresh = open_connection(building, kind)?;
        plan.migrate_to(&mut fresh, carried.unwrap_or(latest))?;
        fresh.close().map_err(|(_, error)| error)?;
    }
    if carried.is_some() {
        copy(&reader, building, aside, &*plan, &mut taken, progress)?;
    }
    progress.set(COPYING);
    // The reader keeps the damaged file to itself until the new one is
    // whole.
    finish(
        building,
        aside,
        plan,
        &mut taken,
        carried.is_some(),
        progress,
    )?;

    if attached {
        // Closing its last connection, SQLite removes the damaged file's
        // log if it could fold it in.
        reader.execute_batch("DETACH DATABASE damaged")?;
    }
    reader.close().map_err(|(_, error)| error)?;
    if folded {
        // A log with frames in it now is one that somebody else writes.
        let log = beside(damaged, "-wal");
        if std::fs::metadata(&log).is_ok_and(|log| log.len() > 0) {
            return Err(Stop::InUse);
        }
        for companion in SQLITE_COMPANIONS {
            remove_if_there(&beside(damaged, companion))?;
        }
    }
    #[cfg(unix)]
    std::fs::set_permissions(building, std::fs::metadata(damaged)?.permissions())?;
    // From here on the new file is the store.
    std::fs::OpenOptions::new()
        .write(true)
        .open(building)?
        .sync_all()?;
    Ok(taken)
}

/// How reading keys of a table ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// No key is left between the bounds.
    End,
    /// As many as were asked for came, and more may follow.
    More,
    /// What comes next does not read.
    Damaged,
}

/// What a table's rows are found by, in the order its tree holds them.
enum Key {
    /// A row's number, under a name no column of the table has.
    Number(&'static str),
    /// The columns of a table that is its own key, and the name SQLite has
    /// for its tree.
    Columns { names: Vec<String>, index: String },
}

impl Key {
    fn width(&self) -> usize {
        match self {
            Key::Number(_) => 1,
            Key::Columns { names, .. } => names.len(),
        }
    }

    fn listed(&self) -> String {
        match self {
            Key::Number(number) => (*number).to_owned(),
            Key::Columns { names, .. } => names
                .iter()
                .map(|name| quoted(name))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    fn ordered(&self, down: bool) -> String {
        let way = if down { " DESC" } else { "" };
        match self {
            Key::Number(number) => format!("{number}{way}"),
            Key::Columns { names, .. } => names
                .iter()
                .map(|name| format!("{}{way}", quoted(name)))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// The key against as many values as it has columns, bound from
    /// `first` on.
    fn compared(&self, with: &str, first: usize) -> String {
        let values = (0..self.width())
            .map(|at| format!("?{}", first + at))
            .collect::<Vec<_>>()
            .join(", ");
        format!("({}) {with} ({values})", self.listed())
    }
}

/// The table the keys an index holds are listed in ([`Copying::by_an_index`]).
const KEYS_BETWEEN: &str = "start_over_keys_between";

/// One table's rows on their way out of the damaged file.
struct Copying {
    /// The table in the damaged file.
    table: String,
    /// Where its rows go: the statement up to the rows themselves.
    insert: String,
    /// What is taken of each row, as SQL lists it.
    selected: String,
    /// The condition that what is taken of a row reads ([`all_text`]). It
    /// holds or fails the statement, and leaves no row out by itself.
    reads: String,
    /// `None` where a table's rows have no name left to be found by: such a
    /// table is taken whole or not at all.
    key: Option<Key>,
    /// The table's indexes that leave none of its rows out. Each is a tree
    /// of its own that holds the key of every row.
    indexes: Vec<String>,
    /// A condition on what is taken that a row must meet.
    only: Option<&'static str>,
}

impl Copying {
    /// The table read from its own tree. An index that holds all of a
    /// table's columns would do for SQLite, and may be the damaged part.
    fn source(&self) -> String {
        let table = quoted(&self.table);
        match &self.key {
            // Its primary key is its tree, under the name of an index.
            Some(Key::Columns { index, .. }) => {
                format!("damaged.{table} INDEXED BY {}", quoted(index))
            }
            _ => format!("damaged.{table} NOT INDEXED"),
        }
    }

    /// Every row at once.
    fn whole(&self) -> String {
        self.taking(format!(
            "SELECT {} FROM {} WHERE {}",
            self.selected,
            self.source(),
            self.reads
        ))
    }

    /// The statement that takes those of `rows` that are wanted. The
    /// condition is on the rows that came: as many are read as there are
    /// keys, and a column the table does not have yet is one only there.
    fn taking(&self, rows: String) -> String {
        match self.only {
            Some(only) => format!("{} SELECT * FROM ({rows}) WHERE {only}", self.insert),
            None => format!("{} {rows}", self.insert),
        }
    }

    /// The rows from one key to another, as many as there are keys from the
    /// one to the other, in the tree's order or from the higher key `down`.
    /// It ends with the last of them: one step further could be onto a page
    /// that does not read.
    fn ranged(&self, key: &Key, down: bool) -> String {
        let width = key.width();
        let rows = format!(
            "SELECT {} FROM {} WHERE {} AND {} AND {} ORDER BY {} LIMIT ?{}",
            self.selected,
            self.source(),
            key.compared(">=", 1),
            key.compared("<=", width + 1),
            self.reads,
            key.ordered(down),
            2 * width + 1
        );
        self.taking(rows)
    }

    /// Take what reads of the table.
    fn take(&self, conn: &Connection) -> std::result::Result<Took, Stop> {
        let mut whole = match conn.prepare(&self.whole()) {
            Ok(whole) => whole,
            // Not the table this schema version has: a column is missing.
            Err(error) if unreadable(&error) => return Ok(Took::Nothing),
            Err(error) => return Err(error.into()),
        };
        // Each statement is a transaction of its own: after SQLite's word
        // of damage inside one, a connection writes nothing more until that
        // one ends, and a statement that fails leaves nothing of itself.
        match whole.execute([]) {
            Ok(rows) => return Ok(Took::Whole { rows: rows as u64 }),
            Err(error) if unreadable(&error) => {}
            Err(error) => return Err(error.into()),
        }
        drop(whole);
        let Some(key) = &self.key else {
            return Ok(Took::Nothing);
        };
        let mut taken = 0u64;
        // From the bottom up as far as the table reads.
        let mut front: Option<Vec<Value>> = None;
        let mut whole = false;
        loop {
            let above = front.as_deref().map(|key| (key, false));
            let (mut keys, ended) = self.keys(conn, key, above, None, false)?;
            self.rows(conn, key, &keys, false, &mut taken)?;
            if let Some(last) = keys.pop() {
                front = Some(last);
            }
            match ended {
                Ended::More => {}
                Ended::End => {
                    // Only single rows did not read.
                    whole = true;
                    break;
                }
                Ended::Damaged => break,
            }
        }
        if !whole {
            // And from the top down as far as that reads.
            let mut back: Option<Vec<Value>> = None;
            let mut met = false;
            loop {
                let above = front.as_deref().map(|key| (key, false));
                let below = back.as_deref().map(|key| (key, false));
                let (mut keys, ended) = self.keys(conn, key, above, below, true)?;
                self.rows(conn, key, &keys, true, &mut taken)?;
                if let Some(lowest) = keys.pop() {
                    back = Some(lowest);
                }
                match ended {
                    Ended::More => {}
                    Ended::End => {
                        met = true;
                        break;
                    }
                    Ended::Damaged => break,
                }
            }
            // More than one part of the table does not read, and rows that
            // do may lie between them. An index says which rows there are.
            // Without one, a table whose rows are numbered is looked into
            // by their numbers.
            if !met
                && !self.by_an_index(conn, key, front.as_deref(), back.as_deref(), &mut taken)?
                && let Key::Number(_) = key
            {
                let number = |key: &Option<Vec<Value>>| match key.as_deref() {
                    Some([Value::Integer(number)]) => Some(*number),
                    _ => None,
                };
                self.between(conn, key, number(&front), number(&back), &mut taken)?;
            }
        }
        Ok(match taken {
            0 => Took::Nothing,
            rows => Took::Part { rows },
        })
    }

    /// The keys between `above` and `below`, each with whether the bound is
    /// one of them, in the tree's order or from its top `down`, and how
    /// reading them ended. Reading a key reads none of its row.
    fn keys(
        &self,
        conn: &Connection,
        key: &Key,
        above: Option<(&[Value], bool)>,
        below: Option<(&[Value], bool)>,
        down: bool,
    ) -> std::result::Result<(Vec<Vec<Value>>, Ended), Stop> {
        let mut within = Vec::new();
        let mut bound: Vec<&Value> = Vec::new();
        if let Some((from, with)) = above {
            within.push(key.compared(if with { ">=" } else { ">" }, bound.len() + 1));
            bound.extend(from);
        }
        if let Some((to, with)) = below {
            within.push(key.compared(if with { "<=" } else { "<" }, bound.len() + 1));
            bound.extend(to);
        }
        let within = match within.is_empty() {
            true => String::new(),
            false => format!(" WHERE {}", within.join(" AND ")),
        };
        let sql = format!(
            "SELECT {} FROM {}{within} ORDER BY {} LIMIT {KEYS_AT_ONCE}",
            key.listed(),
            self.source(),
            key.ordered(down)
        );
        let mut keys = Vec::new();
        let read = (|| -> rusqlite::Result<()> {
            let mut statement = conn.prepare_cached(&sql)?;
            let mut rows = statement.query(params_from_iter(bound))?;
            while let Some(row) = rows.next()? {
                keys.push(
                    (0..key.width())
                        .map(|at| row.get(at))
                        .collect::<rusqlite::Result<_>>()?,
                );
            }
            Ok(())
        })();
        let ended = match read {
            Ok(()) if keys.len() == KEYS_AT_ONCE => Ended::More,
            Ok(()) => Ended::End,
            Err(error) if unreadable(&error) => Ended::Damaged,
            Err(error) => return Err(error.into()),
        };
        Ok((keys, ended))
    }

    /// Take the rows of `keys`, which follow one another up the tree, or
    /// `down` it. A row that does not read, or that breaks its table's
    /// rules, is left out.
    ///
    /// Rows are read the way their keys came. In the tree of a table that is
    /// its own key, a row lies between each two leaves, on the page above
    /// them, and SQLite gets to it through the leaf on the side it comes
    /// from, which may be the one that does not read. So a row that does not
    /// read one way is tried the other way.
    fn rows(
        &self,
        conn: &Connection,
        key: &Key,
        keys: &[Vec<Value>],
        down: bool,
        taken: &mut u64,
    ) -> std::result::Result<(), Stop> {
        let ranged = [self.ranged(key, false), self.ranged(key, true)];
        let take = |down: bool, lowest: &[Value], highest: &[Value], many: usize| {
            let many = Value::Integer(many as i64);
            conn.prepare_cached(&ranged[usize::from(down)])
                .and_then(|mut statement| {
                    statement.execute(params_from_iter(
                        lowest.iter().chain(highest).chain(std::iter::once(&many)),
                    ))
                })
        };
        // The numbers of a table's rows are on its leaves alone.
        let ways = [down, !down];
        let ways = match key {
            Key::Number(_) => &ways[..1],
            Key::Columns { .. } => &ways[..],
        };
        for some in keys.chunks(ROWS_AT_ONCE) {
            let (Some(first), Some(last)) = (some.first(), some.last()) else {
                continue;
            };
            let (lowest, highest) = if down { (last, first) } else { (first, last) };
            match take(down, lowest, highest, some.len()) {
                Ok(rows) => *taken += rows as u64,
                Err(error) if unreadable(&error) => {
                    for one in some {
                        for way in ways {
                            match take(*way, one, one, 1) {
                                Ok(rows) => {
                                    *taken += rows as u64;
                                    break;
                                }
                                Err(error) if unreadable(&error) => {}
                                Err(error) => return Err(error.into()),
                            }
                        }
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Take the rows between the two ends of the table that read, by the
    /// keys one of its indexes holds: `front` is the highest key read from
    /// the bottom and `back` the lowest read from the top. An index has the
    /// key of every row, also of those on the pages of the table that do
    /// not read, and reading it reads none of the table. Returns whether an
    /// index read.
    fn by_an_index(
        &self,
        conn: &Connection,
        key: &Key,
        front: Option<&[Value]>,
        back: Option<&[Value]>,
        taken: &mut u64,
    ) -> std::result::Result<bool, Stop> {
        let columns = (0..key.width())
            .map(|at| format!("k{at}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut within = Vec::new();
        let mut bound: Vec<&Value> = Vec::new();
        if let Some(front) = front {
            within.push(key.compared(">", bound.len() + 1));
            bound.extend(front);
        }
        if let Some(back) = back {
            within.push(key.compared("<", bound.len() + 1));
            bound.extend(back);
        }
        let within = match within.is_empty() {
            true => String::new(),
            false => format!(" WHERE {}", within.join(" AND ")),
        };
        for index in &self.indexes {
            conn.execute_batch(&format!(
                "DROP TABLE IF EXISTS temp.{KEYS_BETWEEN};
                 CREATE TEMP TABLE {KEYS_BETWEEN} ({columns});"
            ))?;
            // In the order of the table's own tree, which is the order
            // their rows are taken in.
            let listed = conn.execute(
                &format!(
                    "INSERT INTO temp.{KEYS_BETWEEN} ({columns})
                     SELECT {} FROM damaged.{} INDEXED BY {}{within} ORDER BY {}",
                    key.listed(),
                    quoted(&self.table),
                    quoted(index),
                    key.ordered(false)
                ),
                params_from_iter(bound.iter().copied()),
            );
            match listed {
                Ok(_) => {}
                // An index that does not read, or one the damaged file does
                // not have.
                Err(error) if unreadable(&error) => continue,
                Err(error) => return Err(error.into()),
            }
            let next = format!(
                "SELECT rowid, {columns} FROM temp.{KEYS_BETWEEN}
                 WHERE rowid > ?1 ORDER BY rowid LIMIT {KEYS_AT_ONCE}"
            );
            let mut after = 0i64;
            loop {
                let mut keys: Vec<Vec<Value>> = Vec::new();
                {
                    let mut statement = conn.prepare(&next)?;
                    let mut rows = statement.query([after])?;
                    while let Some(row) = rows.next()? {
                        after = row.get(0)?;
                        keys.push(
                            (1..=key.width())
                                .map(|at| row.get(at))
                                .collect::<rusqlite::Result<_>>()?,
                        );
                    }
                }
                if keys.is_empty() {
                    break;
                }
                self.rows(conn, key, &keys, false, taken)?;
            }
            conn.execute_batch(&format!("DROP TABLE temp.{KEYS_BETWEEN}"))?;
            return Ok(true);
        }
        conn.execute_batch(&format!("DROP TABLE IF EXISTS temp.{KEYS_BETWEEN}"))?;
        Ok(false)
    }

    /// Look for rows that read between the two ends that do, where a table
    /// has more than one damaged page. `front` is the highest number read
    /// from the bottom and `back` the lowest read from the top.
    ///
    /// A table's tree leads to the page a number would be on, so a look at
    /// a number lands on a damaged page for every number that page spans,
    /// and reads on from every other up to the next damaged page. Which
    /// numbers a damaged page spans is in the tree alone, so rows that read
    /// are found by halving what is not known, the widest first, and where
    /// they begin by halving what lies right below them, before anything
    /// else. Row numbers this app gives are above zero and close to one
    /// another, which is what makes that end: [`LOOKS`] bounds it where they
    /// are not.
    fn between(
        &self,
        conn: &Connection,
        key: &Key,
        front: Option<i64>,
        back: Option<i64>,
        taken: &mut u64,
    ) -> std::result::Result<(), Stop> {
        let mut lowest = front.map_or(1, |front| front.saturating_add(1));
        let mut looks = LOOKS;
        loop {
            // A top that does not read says nothing of how far the table
            // goes.
            let highest = match back {
                Some(back) => back.saturating_sub(1),
                None => lowest.saturating_add(PAST_THE_TOP),
            };
            let mut found: Option<i64> = None;
            // Numbers nothing is known of, as (lowest, highest): those
            // right below a page that reads, and all others.
            let mut below_rows: Vec<(i64, i64)> = Vec::new();
            let mut elsewhere: VecDeque<(i64, i64)> = VecDeque::new();
            if lowest <= highest {
                elsewhere.push_back((lowest, highest));
            }
            loop {
                let (low, high, below) = match below_rows.pop() {
                    Some((low, high)) => (low, high, true),
                    None => match elsewhere.pop_front() {
                        Some((low, high)) => (low, high, false),
                        None => break,
                    },
                };
                if looks == 0 {
                    return Ok(());
                }
                looks -= 1;
                let middle = (low as i128 + (high as i128 - low as i128) / 2) as i64;
                // Every row from the middle on that reads before the next
                // page that does not.
                let mut from = middle;
                let mut landed = None;
                let rest = loop {
                    let (above, upto) = ([Value::Integer(from)], [Value::Integer(high)]);
                    let (keys, ended) = self.keys(
                        conn,
                        key,
                        Some((&above[..], true)),
                        Some((&upto[..], true)),
                        false,
                    )?;
                    self.rows(conn, key, &keys, false, taken)?;
                    let last = match keys.last().map(Vec::as_slice) {
                        Some([Value::Integer(last)]) => Some(*last),
                        _ => None,
                    };
                    found = found.max(last);
                    // Whether the page the middle would be on reads.
                    landed.get_or_insert(ended != Ended::Damaged || last.is_some());
                    match (ended, last) {
                        (Ended::More, Some(last)) if last < high => from = last + 1,
                        (Ended::Damaged, Some(last)) if last < high => {
                            break Some((last + 1, high));
                        }
                        (Ended::Damaged, None) if from < high => break Some((from + 1, high)),
                        _ => break None,
                    }
                };
                // What lies past a damaged page is as near to rows that
                // read as all of it was.
                if let Some(rest) = rest {
                    match below {
                        true => below_rows.push(rest),
                        false => elsewhere.push_back(rest),
                    }
                }
                if low < middle {
                    match landed {
                        Some(true) => below_rows.push((low, middle - 1)),
                        _ => elsewhere.push_back((low, middle - 1)),
                    }
                }
            }
            match (back, found) {
                // More may read past what was looked into.
                (None, Some(found)) if found < i64::MAX => lowest = found + 1,
                _ => return Ok(()),
            }
        }
    }
}

/// The new file's own tables with whether each is its own key, SQLite's
/// tables left out.
fn tables(conn: &Connection) -> rusqlite::Result<Vec<(String, bool)>> {
    conn.prepare(
        "SELECT name, wr FROM pragma_table_list
         WHERE schema = 'fresh' AND type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
         ORDER BY name",
    )?
    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

fn columns_of(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT name FROM pragma_table_xinfo(?1, 'fresh') WHERE hidden = 0 ORDER BY cid")?
        .query_map([table], |row| row.get(0))?
        .collect()
}

/// What the rows of `table` are found by. The new file has the damaged
/// one's schema, and is asked in its place.
fn key_of(
    conn: &Connection,
    table: &str,
    own_key: bool,
    columns: &[String],
) -> rusqlite::Result<Option<Key>> {
    if own_key {
        let names: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info(?1, 'fresh') WHERE pk > 0 ORDER BY pk")?
            .query_map([table], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let index: Option<String> = conn
            .prepare("SELECT name FROM pragma_index_list(?1, 'fresh') WHERE origin = 'pk'")?
            .query_map([table], |row| row.get(0))?
            .next()
            .transpose()?;
        return Ok(index
            .filter(|_| !names.is_empty())
            .map(|index| Key::Columns { names, index }));
    }
    Ok(["rowid", "_rowid_", "oid"]
        .into_iter()
        .find(|number| {
            !columns
                .iter()
                .any(|column| column.eq_ignore_ascii_case(number))
        })
        .map(Key::Number))
}

/// The indexes of `table` that leave none of its rows out. The tree of a
/// table that is its own key has the name of an index too, and is not one
/// of them.
fn indexes_of(conn: &Connection, table: &str, own_key: bool) -> rusqlite::Result<Vec<String>> {
    conn.prepare(
        "SELECT name FROM pragma_index_list(?1, 'fresh')
         WHERE partial = 0 AND (origin <> 'pk' OR NOT ?2) ORDER BY seq",
    )?
    .query_map(params![table, own_key], |row| row.get(0))?
    .collect()
}

fn listed(columns: &[impl AsRef<str>]) -> String {
    columns
        .iter()
        .map(|column| quoted(column.as_ref()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn make_aside(conn: &Connection, aside: &Aside) -> rusqlite::Result<()> {
    // Columns of no type hold what they are given as it is.
    conn.execute(
        &format!(
            "CREATE TABLE IF NOT EXISTS aside.{} ({})",
            quoted(aside.name),
            listed(aside.columns)
        ),
        [],
    )?;
    Ok(())
}

/// Take the rows of the carried tables into the new file at `building`, and
/// what the plan reads aside into the file at `aside`.
fn copy(
    reader: &Connection,
    building: &Path,
    aside: &Path,
    plan: &dyn Plan,
    taken: &mut Taken,
    progress: &Progress,
) -> std::result::Result<(), Stop> {
    // Attaching a file that is not there would make one, without a table
    // to take a row.
    if !building.try_exists()? {
        return Err(CoreError::Other("the store's new file is gone".into()).into());
    }
    let (Some(building), Some(aside)) = (building.to_str(), aside.to_str()) else {
        return Err(CoreError::Other("the store's path is not UTF-8".into()).into());
    };
    reader.execute("ATTACH DATABASE ?1 AS fresh", [building])?;
    reader.execute("ATTACH DATABASE ?1 AS aside", [aside])?;
    // Neither file has to be on the disk before it is whole: both can be
    // made again.
    reader.execute_batch(
        "PRAGMA fresh.synchronous = OFF;
         PRAGMA aside.journal_mode = MEMORY;
         PRAGMA aside.synchronous = OFF;",
    )?;
    let fresh = tables(reader)?;
    // The tables the damaged file has. Attached, its schema was read.
    let there: BTreeSet<String> = reader
        .prepare("SELECT name FROM damaged.sqlite_schema WHERE type = 'table'")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()
        })
        .or_else(|error| match unreadable(&error) {
            true => Ok(BTreeSet::new()),
            false => Err(error),
        })?;

    // (the name it is told of under, whether it is read aside, its rows,
    // what was taken where there are none to read)
    let mut work: Vec<(String, bool, Option<Copying>, Took)> = Vec::new();
    for (table, own_key) in &fresh {
        if !plan.carries(table) {
            continue;
        }
        let columns = columns_of(reader, table)?;
        let key = key_of(reader, table, *own_key, &columns)?;
        let all = listed(&columns);
        let reads = all_text(&columns);
        // A row a new store starts with gives way to the store's own row of
        // the same key.
        let (insert, selected) = match &key {
            // Rows keep their numbers, also where no column holds them.
            Some(Key::Number(number)) => (
                format!(
                    "INSERT OR REPLACE INTO fresh.{} ({number}, {all})",
                    quoted(table)
                ),
                format!("{number}, {all}"),
            ),
            _ => (
                format!("INSERT OR REPLACE INTO fresh.{} ({all})", quoted(table)),
                all,
            ),
        };
        let indexes = indexes_of(reader, table, *own_key)?;
        let copying = there.contains(table).then(|| Copying {
            table: table.clone(),
            insert,
            selected,
            reads,
            key,
            indexes,
            only: None,
        });
        work.push((table.clone(), false, copying, Took::Nothing));
    }
    for aside in plan.asides() {
        make_aside(reader, &aside)?;
        let mut copying = None;
        let known = fresh.iter().find(|(table, _)| table == aside.table);
        // A table the schema of the damaged file does not have yet held
        // nothing there was to read.
        let unread = match known {
            Some(_) => Took::Nothing,
            None => Took::Whole { rows: 0 },
        };
        if let Some((_, own_key)) = known
            && there.contains(aside.table)
        {
            let columns = columns_of(reader, aside.table)?;
            // An older schema may not have a column yet.
            let (held, absent): (Vec<&str>, Vec<&str>) = aside
                .columns
                .iter()
                .copied()
                .partition(|wanted| columns.iter().any(|column| column == wanted));
            if !held.is_empty() && absent.iter().all(|column| aside.newer.contains(column)) {
                let selected = aside
                    .columns
                    .iter()
                    .map(|column| match absent.contains(column) {
                        true => format!("NULL AS {}", quoted(column)),
                        false => quoted(column),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                copying = Some(Copying {
                    table: aside.table.to_owned(),
                    insert: format!(
                        "INSERT INTO aside.{} ({})",
                        quoted(aside.name),
                        listed(aside.columns)
                    ),
                    selected,
                    reads: all_text(held.as_slice()),
                    key: key_of(reader, aside.table, *own_key, &columns)?,
                    indexes: indexes_of(reader, aside.table, *own_key)?,
                    only: aside.only,
                });
            }
        }
        work.push((aside.name.to_owned(), true, copying, unread));
    }

    let all = work.len().max(1) as f32;
    for (done, (name, read_aside, copying, unread)) in work.into_iter().enumerate() {
        let took = match copying {
            Some(copying) => copying.take(reader)?,
            None => unread,
        };
        if !took.is_whole() {
            tracing::warn!(table = %name, read_aside, ?took, "a table of a damaged store does not read whole");
        }
        match read_aside {
            true => taken.asides.insert(name, took),
            false => taken.tables.insert(name, took),
        };
        progress.set(COPYING * (done + 1) as f32 / all);
    }
    // No statement is left that names either file.
    reader.flush_prepared_statement_cache();
    reader.execute_batch("DETACH DATABASE fresh; DETACH DATABASE aside;")?;
    Ok(())
}

/// Make the new file at `building` a store: rows that point at rows that
/// are gone follow their tables' rules, the file is brought to this app's
/// schema as the store's own opening would have brought the damaged one,
/// its search tables are filled from the carried rows, the plan settles it
/// and it is checked.
///
/// A connection of its own does this: the store's migrations name tables as
/// the store's own, and must not find the damaged file's in their place.
fn finish(
    building: &Path,
    aside: &Path,
    plan: &mut dyn Plan,
    taken: &mut Taken,
    carried: bool,
    progress: &Progress,
) -> std::result::Result<(), Stop> {
    let kind = plan.kind();
    let Some(aside_file) = aside.to_str() else {
        return Err(CoreError::Other("the store's path is not UTF-8".into()).into());
    };
    // The file the rows were taken into, or none. One that is gone by now
    // is not made again here: a file with nothing in it would be settled,
    // pass its check and get the store's name.
    let mut conn = open_existing(building, kind)?;
    if carried {
        clean(&mut conn, &mut taken.missing)?;
        plan.migrate_to(&mut conn, plan.latest())?;
    }
    // Before the plan writes: what it stores the way the app does is
    // searched from then on, and nothing is taken into the search tables
    // twice.
    fill_search_tables(&conn, kind, &|filled| {
        progress.set(COPYING + SEARCHING * filled);
    })?;
    progress.set(COPYING + SEARCHING);
    // Nor is the file of what was read aside made again with nothing in it,
    // for the plan to take for all that read. Where no row was carried
    // nothing was read aside either, and the file is made here: this
    // connection makes none.
    if !aside.try_exists()? {
        if carried {
            return Err(
                CoreError::Other("what the store's start over read aside is gone".into()).into(),
            );
        }
        std::fs::File::create(aside)?;
    }
    conn.execute("ATTACH DATABASE ?1 AS aside", [aside_file])?;
    for aside in plan.asides() {
        make_aside(&conn, &aside)?;
        taken
            .asides
            .entry(aside.name.to_owned())
            .or_insert(Took::Nothing);
    }
    let settled = plan.settle(&mut conn, taken, &|part| {
        progress.set(COPYING + SEARCHING + SETTLING * part.clamp(0.0, 1.0));
    });
    let detached = conn.execute_batch("DETACH DATABASE aside");
    settled?;
    detached?;
    let dangling: i64 =
        conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?;
    if dangling != 0 {
        return Err(CoreError::Other(format!(
            "the new file of the {kind} store has {dangling} rows that point at rows it does not have"
        ))
        .into());
    }
    progress.set(COPYING + SEARCHING + SETTLING);
    close_whole(conn, building, kind)
}

/// Have every row that points at a row that is gone follow the rule its
/// table gives for that: it goes too, or it points at nothing. `missing`
/// takes the numbers that were pointed at, by the table they were of.
fn clean(conn: &mut Connection, missing: &mut BTreeMap<String, BTreeSet<i64>>) -> Result<()> {
    // SQLite acts on a table's rules only as rows are deleted, and no row
    // was: the rows that are gone never came. The rules are followed here by
    // hand, table by table, with SQLite's own enforcement out of the way.
    // The setting is ignored inside a transaction, so change it first.
    conn.pragma_update(None, "foreign_keys", false)?;
    let cleaned = (|| -> Result<()> {
        let tx = conn.transaction()?;
        for _ in 0..CLEANINGS {
            let broken: Vec<(String, i64)> = tx
                .prepare("SELECT DISTINCT \"table\", fkid FROM pragma_foreign_key_check")?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if broken.is_empty() {
                tx.commit()?;
                return Ok(());
            }
            for (table, reference) in broken {
                mend(&tx, &table, reference, missing)?;
            }
        }
        Err(CoreError::Other(
            "rows of the new file still point at rows that are gone".into(),
        ))
    })();
    let restored = conn.pragma_update(None, "foreign_keys", true);
    cleaned?;
    restored?;
    Ok(())
}

/// Follow the rule of one reference of `table` for its rows that point at
/// nothing.
fn mend(
    conn: &Connection,
    table: &str,
    reference: i64,
    missing: &mut BTreeMap<String, BTreeSet<i64>>,
) -> Result<()> {
    // (the table pointed at, the column that points, the column pointed at,
    // what a row does when its row there goes)
    let parts: Vec<(String, String, Option<String>, String)> = conn
        .prepare(
            "SELECT \"table\", \"from\", \"to\", on_delete FROM pragma_foreign_key_list(?1)
             WHERE id = ?2 ORDER BY seq",
        )?
        .query_map(params![table, reference], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let Some((other, _, _, rule)) = parts.first().cloned() else {
        return Err(CoreError::Other(format!(
            "the table {table} has no reference {reference}"
        )));
    };
    let from: Vec<&str> = parts.iter().map(|part| part.1.as_str()).collect();
    // A reference that names no column means the other table's key.
    let to: Vec<String> = match parts
        .iter()
        .map(|part| part.2.clone())
        .collect::<Option<Vec<_>>>()
    {
        Some(to) => to,
        None => conn
            .prepare("SELECT name FROM pragma_table_info(?1) WHERE pk > 0 ORDER BY pk")?
            .query_map([&other], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?,
    };
    let (own, there) = (quoted(table), quoted(&other));
    let points = from
        .iter()
        .map(|column| format!("{own}.{} IS NOT NULL", quoted(column)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let same = from
        .iter()
        .zip(&to)
        .map(|(from, to)| format!("pointed_at.{} = {own}.{}", quoted(to), quoted(from)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let at_nothing = match to.len() == from.len() {
        true => {
            format!("{points} AND NOT EXISTS (SELECT 1 FROM {there} AS pointed_at WHERE {same})")
        }
        // The other table has no such key: nothing can be pointed at.
        false => points,
    };
    if let [column] = from.as_slice() {
        let mut gone = conn.prepare(&format!(
            "SELECT DISTINCT {own}.{} FROM {own} WHERE {at_nothing}",
            quoted(column)
        ))?;
        for number in gone.query_map([], |row| row.get::<_, Value>(0))? {
            if let Value::Integer(number) = number? {
                missing.entry(other.clone()).or_default().insert(number);
            }
        }
    }
    if rule.eq_ignore_ascii_case("SET NULL") {
        let nothing = from
            .iter()
            .map(|column| format!("{} = NULL", quoted(column)))
            .collect::<Vec<_>>()
            .join(", ");
        conn.execute(
            &format!("UPDATE {own} SET {nothing} WHERE {at_nothing}"),
            [],
        )?;
    } else {
        conn.execute(&format!("DELETE FROM {own} WHERE {at_nothing}"), [])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrations;
    use crate::db::repair::tests::{files_beside, fixture, lose, pages, plain, root};
    use crate::db::testutil;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// The tables of the mail store these start overs carry: the ones the
    /// store of [`fixture`] has rows in, and two that point at them.
    const MAIL: &[&str] = &[
        "accounts",
        "app_settings",
        "attachments",
        "contact_learning_state",
        "folders",
        "gmail_labels",
        "labels",
        "message_bodies",
        "message_refs",
        "messages",
        "threads",
    ];

    type Settle = Box<dyn FnMut(&mut Connection, &Taken, &dyn Fn(f32)) -> Result<()>>;
    type BeforeSwap = Box<dyn FnMut(&Taken) -> Result<()>>;

    /// A plan for the mail store that carries the tables it is given.
    struct Carry {
        tables: &'static [&'static str],
        asides: fn() -> Vec<Aside>,
        settle: Settle,
        before_swap: BeforeSwap,
    }

    impl Carry {
        fn of(tables: &'static [&'static str]) -> Self {
            Self {
                tables,
                asides: Vec::new,
                settle: Box::new(|_: &mut Connection, _: &Taken, _: &dyn Fn(f32)| Ok(())),
                before_swap: Box::new(|_: &Taken| Ok(())),
            }
        }
    }

    impl Plan for Carry {
        fn kind(&self) -> StoreKind {
            StoreKind::Mail
        }

        fn latest(&self) -> i64 {
            migrations::LATEST_VERSION
        }

        fn migrate_to(&self, conn: &mut Connection, version: i64) -> Result<()> {
            migrations::run_to(conn, version)
        }

        fn carries(&self, table: &str) -> bool {
            self.tables.contains(&table)
        }

        fn asides(&self) -> Vec<Aside> {
            (self.asides)()
        }

        fn settle(
            &mut self,
            conn: &mut Connection,
            taken: &Taken,
            so_far: &dyn Fn(f32),
        ) -> Result<()> {
            (self.settle)(conn, taken, so_far)
        }

        fn before_swap(&mut self, taken: &Taken) -> Result<()> {
            (self.before_swap)(taken)
        }
    }

    /// [`start_over`] that nobody watches.
    fn run(store: &Path, plan: &mut Carry) -> Result<StartOver> {
        start_over(store, plan, &Progress::default())
    }

    fn done(outcome: Result<StartOver>) -> Taken {
        match outcome.unwrap() {
            StartOver::Done(taken) => taken,
            other => panic!("not started over: {other:?}"),
        }
    }

    /// The first column of what `sql` gives.
    fn numbers(path: &Path, sql: &str) -> Vec<i64> {
        plain(path)
            .prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn count(path: &Path, table: &str) -> i64 {
        numbers(path, &format!("SELECT count(*) FROM {table}"))[0]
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

    fn version(path: &Path) -> i64 {
        numbers(path, "PRAGMA user_version")[0]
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

    /// The store's own tables, each with whether it is its own key.
    fn tables_of(path: &Path) -> Vec<(String, bool)> {
        let tables: Vec<(String, bool)> = plain(path)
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
        tables
    }

    /// Whether `table` holds the same rows under the same numbers in both
    /// files.
    fn same_rows(one: &Path, other: &Path, table: &str, own_key: bool) -> bool {
        let conn = plain(one);
        conn.execute("ATTACH DATABASE ?1 AS other", [other.to_str().unwrap()])
            .unwrap();
        let rows = if own_key { "*" } else { "rowid, *" };
        let table = quoted(table);
        let left = format!("SELECT {rows} FROM main.{table}");
        let right = format!("SELECT {rows} FROM other.{table}");
        let unlike: i64 = conn
            .query_row(
                &format!(
                    "SELECT (SELECT count(*) FROM ({left} EXCEPT {right}))
                          + (SELECT count(*) FROM ({right} EXCEPT {left}))"
                ),
                [],
                |row| row.get(0),
            )
            .unwrap();
        unlike == 0
    }

    /// A mail store nobody has used yet, in a directory of its own.
    fn new_store() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("new.db");
        let mut conn = open_connection(&path, StoreKind::Mail).unwrap();
        migrations::run(&mut conn).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(conn);
        (directory, path)
    }

    /// Change the store as the app would, and leave all of it in its file.
    fn change(store: &Path, sql: &str) {
        let conn = open_connection(store, StoreKind::Mail).unwrap();
        conn.execute_batch(sql).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    /// The leaves of a tree in the order of its rows, each with how many
    /// rows it holds.
    fn leaves(path: &Path, tree: &str) -> Vec<(u64, usize)> {
        plain(path)
            .prepare(
                "SELECT pageno, ncell FROM dbstat
                 WHERE name = ?1 AND pagetype = 'leaf' ORDER BY path",
            )
            .unwrap()
            .query_map([tree], |row| {
                Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as usize))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The leaves of a table whose rows are numbered, each with the numbers
    /// of its rows.
    fn by_leaf(path: &Path, table: &str) -> Vec<(u64, Vec<i64>)> {
        let all = numbers(path, &format!("SELECT rowid FROM {table} ORDER BY rowid"));
        let mut rest = all.as_slice();
        let leaves: Vec<(u64, Vec<i64>)> = leaves(path, table)
            .into_iter()
            .map(|(page, rows)| {
                let (here, after) = rest.split_at(rows);
                rest = after;
                (page, here.to_vec())
            })
            .collect();
        assert!(rest.is_empty(), "{table}");
        leaves
    }

    /// One of the pages a long row of `table` goes on to past its own: the
    /// one that is `nth` of them, of a row in the middle of the table. With
    /// it comes the row's number.
    fn page_of_a_long_row(path: &Path, table: &str, nth: usize) -> (u64, i64) {
        let conn = plain(path);
        let further: Vec<(i64, String)> = conn
            .prepare(
                "SELECT pageno, path FROM dbstat
                 WHERE name = ?1 AND pagetype = 'overflow' AND path LIKE ?2 ORDER BY path",
            )
            .unwrap()
            .query_map(params![table, format!("%+{nth:06x}")], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(!further.is_empty(), "{table} has no row that long");
        let (page, path) = &further[further.len() / 2];
        // `/003/00a+000001`: the leaf at `/003/`, its eleventh row.
        let (row, _) = path.split_once('+').unwrap();
        let (leaf, row) = row.split_at(row.len() - 3);
        let row = i64::from_str_radix(row, 16).unwrap();
        let before: i64 = conn
            .query_row(
                "SELECT coalesce(sum(ncell), 0) FROM dbstat
                 WHERE name = ?1 AND pagetype = 'leaf' AND path < ?2",
                params![table, leaf],
                |row| row.get(0),
            )
            .unwrap();
        let number = conn
            .query_row(
                &format!("SELECT rowid FROM {table} ORDER BY rowid LIMIT 1 OFFSET ?1"),
                [before + row],
                |row| row.get(0),
            )
            .unwrap();
        (*page as u64, number)
    }

    /// Every message of the fixture's store but the ones named.
    fn all_but(lost: &[i64]) -> Vec<i64> {
        (1..=240).filter(|id| !lost.contains(id)).collect()
    }

    const LEFT_BESIDE: [&str; 2] = ["flectar-mail.db", "flectar-mail.db.damaged"];

    #[test]
    fn a_store_that_reads_keeps_what_is_carried_and_nothing_else() {
        let fixture = fixture();
        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
        assert_eq!(taken.version, Some(migrations::LATEST_VERSION));
        assert_eq!(taken.missing, BTreeMap::new());
        assert_eq!(taken.asides, BTreeMap::new());
        assert_eq!(taken.damaged_file, beside(&fixture.store, ".damaged"));
        assert_eq!(
            taken.tables.keys().map(String::as_str).collect::<Vec<_>>(),
            MAIL
        );
        for (table, took) in &taken.tables {
            assert!(took.is_whole(), "{table}: {took:?}");
            assert!(taken.whole(table));
        }
        assert_eq!(taken.tables["messages"], Took::Whole { rows: 240 });
        assert_eq!(taken.tables["labels"], Took::Whole { rows: 4 });
        // A table the store never had lost nothing.
        assert!(taken.whole("no_such_table"));

        // What is carried has its rows under their numbers, and every other
        // table is the one a new store has.
        let (_directory, new) = new_store();
        for (table, own_key) in tables_of(&fixture.store) {
            let like = match MAIL.contains(&table.as_str()) {
                true => &fixture.sound,
                false => &new,
            };
            assert!(same_rows(&fixture.store, like, &table, own_key), "{table}");
        }
        assert_eq!(schema(&fixture.store), schema(&new));
        assert_eq!(found(&fixture.store, "messages_fts", "quarterly"), 240);
        assert_eq!(found(&fixture.store, "messages_fts", "budget239"), 1);
        assert_eq!(
            found(&fixture.store, "attachment_files_fts", "invoice"),
            240
        );
        // The text of attachment files is in no table that is carried.
        assert_eq!(found(&fixture.store, "attachment_text_fts", "ledger7"), 0);
        assert_eq!(files_beside(&fixture.store), LEFT_BESIDE);
        // The damaged file is the store as it was.
        assert_eq!(
            found(&taken.damaged_file, "attachment_text_fts", "ledger7"),
            1
        );
    }

    #[test]
    fn rows_on_both_sides_of_a_damaged_page_are_kept() {
        let fixture = fixture();
        let leaves = by_leaf(&fixture.sound, "messages");
        assert!(leaves.len() >= 3, "{}", leaves.len());
        let (page, lost) = &leaves[leaves.len() / 2];
        lose(&fixture.store, *page);
        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));

        let kept = all_but(lost);
        assert_eq!(
            taken.tables["messages"],
            Took::Part {
                rows: kept.len() as u64
            }
        );
        assert!(!taken.whole("messages"));
        assert_eq!(
            numbers(&fixture.store, "SELECT id FROM messages ORDER BY id"),
            kept
        );
        // What hung off the rows that are gone went with them, as their
        // tables rule, and the rows are told of.
        assert_eq!(
            taken.missing,
            BTreeMap::from([(
                "messages".to_owned(),
                lost.iter().copied().collect::<BTreeSet<_>>()
            )])
        );
        for table in ["message_bodies", "message_refs", "attachments"] {
            assert_eq!(taken.tables[table], Took::Whole { rows: 240 }, "{table}");
            assert_eq!(
                numbers(
                    &fixture.store,
                    &format!("SELECT message_id FROM {table} ORDER BY message_id")
                ),
                kept,
                "{table}"
            );
        }
        assert_eq!(count(&fixture.store, "threads"), 240);
        // The search tables hold what the store holds.
        let kept = kept.len() as i64;
        assert_eq!(found(&fixture.store, "messages_fts", "quarterly"), kept);
        assert_eq!(
            found(&fixture.store, "attachment_files_fts", "invoice"),
            kept
        );
        assert_eq!(files_beside(&fixture.store), LEFT_BESIDE);
    }

    #[test]
    fn rows_between_damaged_pages_are_kept() {
        // Whatever reads between three damaged pages, then with both ends
        // of the table gone, then with nothing but two stretches in its
        // middle left. An index of the table says which rows there are.
        // Where none reads either, the rows are looked for by their
        // numbers, which finds them where an end of the table reads or one
        // stretch is all there is.
        for (case, indexed) in [(0, true), (1, true), (2, true), (0, false), (1, false)] {
            let fixture = fixture();
            let leaves = by_leaf(&fixture.sound, "messages");
            let last = leaves.len() - 1;
            assert!(last >= 6, "{}", leaves.len());
            let damaged = match case {
                0 => vec![1, last / 2, last - 1],
                1 => vec![0, last],
                _ => vec![0, 1, last / 2 + 1, last - 1, last],
            };
            let mut lost = Vec::new();
            for leaf in &damaged {
                lose(&fixture.store, leaves[*leaf].0);
                lost.extend(&leaves[*leaf].1);
            }
            if !indexed {
                let indexes: Vec<String> = plain(&fixture.sound)
                    .prepare("SELECT name FROM pragma_index_list('messages')")
                    .unwrap()
                    .query_map([], |row| row.get(0))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap();
                assert!(!indexes.is_empty());
                for index in indexes {
                    lose(&fixture.store, root(&fixture.sound, &index));
                }
            }
            let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
            let kept = all_but(&lost);
            assert_eq!(
                numbers(&fixture.store, "SELECT id FROM messages ORDER BY id"),
                kept,
                "{damaged:?} {indexed}"
            );
            assert_eq!(
                taken.tables["messages"],
                Took::Part {
                    rows: kept.len() as u64
                },
                "{damaged:?} {indexed}"
            );
            assert_eq!(
                taken.missing["messages"],
                lost.iter().copied().collect::<BTreeSet<_>>(),
                "{damaged:?} {indexed}"
            );
        }
    }

    #[test]
    fn a_row_too_long_for_its_page_goes_alone() {
        // Each text of a message takes two more pages than its row's own.
        // Without the first of them SQLite does not find the second. Without
        // the second it reads the row, with whatever the page holds now for
        // the end of the text.
        for nth in [0, 1] {
            let fixture = fixture();
            let (page, message) = page_of_a_long_row(&fixture.sound, "message_bodies", nth);
            lose(&fixture.store, page);
            let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
            assert_eq!(
                taken.tables["message_bodies"],
                Took::Part { rows: 239 },
                "{nth}"
            );
            assert_eq!(
                numbers(
                    &fixture.store,
                    "SELECT message_id FROM message_bodies ORDER BY message_id"
                ),
                all_but(&[message]),
                "{nth}"
            );
            // Nothing hangs off a message's text.
            assert_eq!(taken.missing, BTreeMap::new(), "{nth}");
            assert_eq!(count(&fixture.store, "messages"), 240, "{nth}");
            assert_eq!(found(&fixture.store, "messages_fts", "quarterly"), 240);
            assert_eq!(found(&fixture.store, "messages_fts", "planning"), 239);
        }
    }

    #[test]
    fn a_table_that_is_its_own_key_keeps_both_ends() {
        let rows = |path: &Path| -> Vec<(i64, String)> {
            plain(path)
                .prepare(
                    "SELECT message_id, ref_message_id FROM message_refs
                     ORDER BY message_id, ref_message_id",
                )
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        // One damaged leaf, then two with leaves between them that read,
        // whose rows an index of the table tells of.
        for case in 0..2 {
            let fixture = fixture();
            let leaves = leaves(&fixture.sound, "message_refs");
            // In such a tree a row lies between each two leaves, on the
            // page above them. It is read from the side that reads.
            let above = pages(&fixture.sound, "message_refs", "internal");
            assert_eq!(above.len(), 1);
            assert!(leaves.len() >= 5, "{}", leaves.len());
            let all = rows(&fixture.sound);
            assert_eq!(
                leaves.iter().map(|(_, held)| held).sum::<usize>() + leaves.len() - 1,
                all.len()
            );
            let damaged = match case {
                0 => vec![leaves.len() / 2],
                _ => vec![1, leaves.len() - 2],
            };
            let mut lost = Vec::new();
            for leaf in &damaged {
                let before: usize = leaves[..*leaf].iter().map(|(_, held)| held + 1).sum();
                lost.extend(&all[before..before + leaves[*leaf].1]);
                lose(&fixture.store, leaves[*leaf].0);
            }

            let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
            let kept: Vec<(i64, String)> = all
                .iter()
                .filter(|row| !lost.contains(row))
                .cloned()
                .collect();
            assert_eq!(rows(&fixture.store), kept, "{damaged:?}");
            assert_eq!(
                taken.tables["message_refs"],
                Took::Part {
                    rows: kept.len() as u64
                },
                "{damaged:?}"
            );
            assert_eq!(count(&fixture.store, "messages"), 240, "{damaged:?}");
        }
    }

    #[test]
    fn a_table_that_does_not_read_starts_as_a_new_store_has_it() {
        let fixture = fixture();
        change(
            &fixture.store,
            "INSERT INTO labels (id, name, keyword) VALUES (9, 'Mine', 'mine');
             INSERT INTO gmail_labels (account_id, provider_id, name, kind, local_label_id)
             VALUES (1, 'Label_9', 'Mine', 'user', 9);",
        );
        lose(&fixture.store, root(&fixture.store, "labels"));
        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
        assert_eq!(taken.tables["labels"], Took::Nothing);
        assert!(!taken.whole("labels"));
        // The labels every store starts with.
        let (_directory, new) = new_store();
        assert!(same_rows(&fixture.store, &new, "labels", false));
        assert_eq!(count(&fixture.store, "labels"), 4);
        // What named the one that is gone names none, as its table rules.
        assert_eq!(taken.tables["gmail_labels"], Took::Whole { rows: 1 });
        assert_eq!(
            numbers(
                &fixture.store,
                "SELECT local_label_id IS NULL FROM gmail_labels WHERE provider_id = 'Label_9'"
            ),
            [1]
        );
        assert_eq!(
            taken.missing,
            BTreeMap::from([("labels".to_owned(), BTreeSet::from([9]))])
        );
        assert_eq!(count(&fixture.store, "messages"), 240);
    }

    #[test]
    fn a_row_every_store_starts_with_gives_way_to_the_stores_own() {
        let fixture = fixture();
        change(
            &fixture.store,
            "UPDATE labels SET color = '#123456' WHERE id = 1;",
        );
        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
        assert_eq!(taken.tables["labels"], Took::Whole { rows: 4 });
        let colors: Vec<String> = plain(&fixture.store)
            .prepare("SELECT color FROM labels ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(colors.len(), 4);
        assert_eq!(colors[0], "#123456");
    }

    #[test]
    fn rows_of_an_account_that_is_gone_go_with_it() {
        let fixture = fixture();
        lose(&fixture.store, root(&fixture.store, "accounts"));
        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
        assert_eq!(taken.tables["accounts"], Took::Nothing);
        assert_eq!(taken.missing["accounts"], BTreeSet::from([1]));
        for table in [
            "accounts",
            "folders",
            "threads",
            "messages",
            "message_bodies",
            "message_refs",
            "attachments",
            "contact_learning_state",
        ] {
            assert_eq!(count(&fixture.store, table), 0, "{table}");
        }
        // What hangs off no account stays.
        assert!(same_rows(
            &fixture.store,
            &fixture.sound,
            "app_settings",
            false
        ));
        assert_eq!(count(&fixture.store, "labels"), 4);
        assert_eq!(found(&fixture.store, "messages_fts", "quarterly"), 0);
        assert_eq!(found(&fixture.store, "attachment_files_fts", "invoice"), 0);
    }

    #[test]
    fn a_row_that_breaks_its_tables_rules_is_left_out_alone() {
        let fixture = fixture();
        plain(&fixture.store)
            .execute_batch(
                "PRAGMA ignore_check_constraints = ON;
                 UPDATE messages SET body_state = 'torn' WHERE id = 77;
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .unwrap();
        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
        assert_eq!(taken.tables["messages"], Took::Part { rows: 239 });
        assert_eq!(
            numbers(&fixture.store, "SELECT id FROM messages ORDER BY id"),
            all_but(&[77])
        );
        assert_eq!(taken.missing["messages"], BTreeSet::from([77]));
        assert_eq!(count(&fixture.store, "message_bodies"), 239);
    }

    #[test]
    fn the_copy_runs_none_of_the_stores_own_statements() {
        // A new account gets a row of its own in another table from the
        // store, and that table is not carried here.
        let fixture = fixture();
        assert_eq!(count(&fixture.sound, "contact_learning_state"), 1);
        let taken = done(run(&fixture.store, &mut Carry::of(&["accounts"])));
        assert_eq!(taken.tables.len(), 1);
        assert!(same_rows(&fixture.store, &fixture.sound, "accounts", false));
        assert_eq!(count(&fixture.store, "contact_learning_state"), 0);
        assert_eq!(count(&fixture.store, "folders"), 0);
        assert_eq!(count(&fixture.store, "messages"), 0);
    }

    fn read_messages() -> Vec<Aside> {
        vec![Aside {
            table: "messages",
            name: "read_messages",
            columns: &["id", "subject", "is_read"],
            newer: &[],
            only: Some("is_read = 1"),
        }]
    }

    #[test]
    fn what_is_read_aside_is_there_for_the_plan_and_gone_after() {
        // Once from a table that reads whole, and once from one that does
        // not.
        for damaged in [false, true] {
            let fixture = fixture();
            change(
                &fixture.store,
                "UPDATE messages SET is_read = 1 WHERE id % 3 = 0;",
            );
            let mut lost = Vec::new();
            if damaged {
                let leaves = by_leaf(&fixture.store, "messages");
                let (page, on_it) = &leaves[leaves.len() / 2];
                lose(&fixture.store, *page);
                lost.clone_from(on_it);
            }
            let read: Vec<i64> = all_but(&lost)
                .into_iter()
                .filter(|id| id % 3 == 0)
                .collect();
            let took = match damaged {
                true => Took::Part {
                    rows: read.len() as u64,
                },
                false => Took::Whole { rows: 80 },
            };

            let mut plan = Carry::of(&["accounts", "app_settings", "folders"]);
            plan.asides = read_messages;
            plan.settle = Box::new(
                move |conn: &mut Connection, taken: &Taken, _: &dyn Fn(f32)| {
                    assert_eq!(taken.asides["read_messages"], took);
                    conn.execute(
                        "INSERT INTO app_settings (key, value)
                         SELECT 'read', group_concat(id, ',' ORDER BY id) FROM aside.read_messages
                         WHERE subject LIKE 'Quarterly report %' AND is_read = 1",
                        [],
                    )?;
                    Ok(())
                },
            );
            let taken = done(run(&fixture.store, &mut plan));
            assert_eq!(taken.asides["read_messages"], took, "{damaged}");
            let told: String = plain(&fixture.store)
                .query_row(
                    "SELECT value FROM app_settings WHERE key = 'read'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let read: Vec<String> = read.iter().map(i64::to_string).collect();
            assert_eq!(told, read.join(","), "{damaged}");
            // The table itself is not carried.
            assert_eq!(taken.tables.len(), 3);
            assert_eq!(count(&fixture.store, "messages"), 0);
            assert_eq!(count(&fixture.store, "folders"), 1);
            assert_eq!(files_beside(&fixture.store), LEFT_BESIDE, "{damaged}");
        }
    }

    fn with_a_later_column() -> Vec<Aside> {
        vec![
            Aside {
                table: "messages",
                name: "with_a_later_column",
                columns: &["id", "of_a_later_schema", "is_read"],
                newer: &["of_a_later_schema"],
                only: Some("of_a_later_schema IS NULL AND is_read = 1"),
            },
            // Not said to be newer: the table is not the one that is meant.
            Aside {
                table: "messages",
                name: "without_it",
                columns: &["id", "of_a_later_schema"],
                newer: &[],
                only: None,
            },
        ]
    }

    #[test]
    fn a_column_the_table_does_not_have_yet_holds_nothing() {
        // Once from a table that reads whole, and once from one that does
        // not.
        for damaged in [false, true] {
            let fixture = fixture();
            change(
                &fixture.store,
                "UPDATE messages SET is_read = 1 WHERE id % 3 = 0;",
            );
            let mut lost = Vec::new();
            if damaged {
                let leaves = by_leaf(&fixture.store, "messages");
                let (page, on_it) = &leaves[leaves.len() / 2];
                lose(&fixture.store, *page);
                lost.clone_from(on_it);
            }
            let read: Vec<i64> = all_but(&lost)
                .into_iter()
                .filter(|id| id % 3 == 0)
                .collect();

            let seen = Rc::new(RefCell::new(Vec::new()));
            let mut plan = Carry::of(&["accounts", "app_settings"]);
            plan.asides = with_a_later_column;
            plan.settle = Box::new({
                let seen = Rc::clone(&seen);
                move |conn: &mut Connection, _: &Taken, _: &dyn Fn(f32)| {
                    *seen.borrow_mut() = conn
                        .prepare(
                            "SELECT id FROM aside.with_a_later_column
                             WHERE of_a_later_schema IS NULL AND is_read = 1 ORDER BY id",
                        )?
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<i64>>>()?;
                    Ok(())
                }
            });
            let taken = done(run(&fixture.store, &mut plan));
            assert_eq!(*seen.borrow(), read, "{damaged}");
            assert_eq!(
                taken.asides["with_a_later_column"].rows(),
                read.len() as u64,
                "{damaged}"
            );
            assert_eq!(
                taken.asides["with_a_later_column"].is_whole(),
                !damaged,
                "{damaged}"
            );
            assert_eq!(taken.asides["without_it"], Took::Nothing, "{damaged}");
        }
    }

    fn of_a_later_table() -> Vec<Aside> {
        vec![Aside {
            table: "attachment_messages",
            name: "of_a_later_table",
            columns: &["attachment_id"],
            newer: &[],
            only: None,
        }]
    }

    #[test]
    fn a_table_the_schema_does_not_have_yet_held_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("flectar-mail.db");
        {
            let mut conn = open_connection(&store, StoreKind::Mail).unwrap();
            // The table came with schema 101.
            migrations::run_to(&mut conn, 100).unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
        }
        let mut plan = Carry::of(MAIL);
        plan.asides = of_a_later_table;
        let taken = done(run(&store, &mut plan));
        // All of nothing was read, where a table that is there and does not
        // read gives nothing.
        assert_eq!(taken.asides["of_a_later_table"], Took::Whole { rows: 0 });
    }

    #[test]
    fn a_store_a_migration_behind_ends_at_this_apps_schema() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join("flectar-mail.db");
        let behind = migrations::LATEST_VERSION - 1;
        {
            let mut conn = open_connection(&store, StoreKind::Mail).unwrap();
            migrations::run_to(&mut conn, behind).unwrap();
            conn.execute_batch(
                "INSERT INTO app_settings (key, value) VALUES ('probe', 'kept');
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .unwrap();
        }
        assert_eq!(version(&store), behind);
        lose(&store, root(&store, "threads"));
        let taken = done(run(&store, &mut Carry::of(MAIL)));
        assert_eq!(taken.version, Some(behind));
        assert_eq!(taken.tables["threads"], Took::Nothing);
        assert_eq!(version(&store), migrations::LATEST_VERSION);
        let (_directory, new) = new_store();
        assert_eq!(schema(&store), schema(&new));
        assert_eq!(
            numbers(
                &store,
                "SELECT count(*) FROM app_settings WHERE key = 'probe' AND value = 'kept'"
            ),
            [1]
        );
        // The damaged file is the store as it was, a migration behind.
        assert_eq!(version(&taken.damaged_file), behind);
    }

    #[test]
    fn a_file_that_is_no_store_makes_way_for_a_new_one() {
        let (_directory, new) = new_store();
        // No database at all, and a file with nothing in it.
        for bytes in [vec![0xA5; 8192], Vec::new()] {
            let fixture = fixture();
            std::fs::write(&fixture.store, &bytes).unwrap();
            let asked = Rc::new(RefCell::new(None));
            let mut plan = Carry::of(MAIL);
            plan.asides = read_messages;
            plan.settle = Box::new({
                let asked = Rc::clone(&asked);
                move |conn: &mut Connection, taken: &Taken, _: &dyn Fn(f32)| {
                    // Each table that is read aside is there all the same.
                    let rows: i64 =
                        conn.query_row("SELECT count(*) FROM aside.read_messages", [], |row| {
                            row.get(0)
                        })?;
                    *asked.borrow_mut() = Some((rows, taken.asides["read_messages"]));
                    Ok(())
                }
            });
            let taken = done(run(&fixture.store, &mut plan));
            assert_eq!(*asked.borrow(), Some((0, Took::Nothing)));
            assert_eq!(taken.tables, BTreeMap::new());
            assert!(taken.version.is_none_or(|version| version == 0));
            for (table, own_key) in tables_of(&fixture.store) {
                assert!(same_rows(&fixture.store, &new, &table, own_key), "{table}");
            }
            assert_eq!(schema(&fixture.store), schema(&new));
            assert_eq!(version(&fixture.store), migrations::LATEST_VERSION);
            assert_eq!(std::fs::read(&taken.damaged_file).unwrap(), bytes);
            assert_eq!(files_beside(&fixture.store), LEFT_BESIDE);
        }
        // A schema that cannot be read leads to none of the store's tables.
        let fixture = fixture();
        let schema_leaves = pages(&fixture.store, "sqlite_schema", "leaf");
        lose(&fixture.store, schema_leaves[schema_leaves.len() / 2]);
        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
        assert_eq!(taken.tables, BTreeMap::new());
        assert_eq!(count(&fixture.store, "accounts"), 0);
        assert_eq!(files_beside(&fixture.store), LEFT_BESIDE);
        // No file: nothing is made in its place.
        let nowhere = fixture.store.with_file_name("gone.db");
        assert!(run(&nowhere, &mut Carry::of(MAIL)).is_err());
        assert!(!nowhere.exists());
    }

    #[test]
    fn a_store_of_a_newer_app_stays_as_it_is() {
        let fixture = fixture();
        plain(&fixture.store)
            .pragma_update(None, "user_version", migrations::LATEST_VERSION + 1)
            .unwrap();
        let before = std::fs::read(&fixture.store).unwrap();
        let error = run(&fixture.store, &mut Carry::of(MAIL)).unwrap_err();
        assert!(
            error.to_string().contains("requires a newer application"),
            "{error}"
        );
        assert_eq!(std::fs::read(&fixture.store).unwrap(), before);
        assert_eq!(files_beside(&fixture.store), ["flectar-mail.db"]);
    }

    #[test]
    fn a_store_somebody_else_has_open_stays_as_it_is() {
        let fixture = fixture();
        let before = std::fs::read(&fixture.store).unwrap();
        let other = open_connection(&fixture.store, StoreKind::Mail).unwrap();
        assert_eq!(
            run(&fixture.store, &mut Carry::of(MAIL)).unwrap(),
            StartOver::InUse
        );
        // It still has its store.
        let messages: i64 = other
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(messages, 240);
        drop(other);
        assert_eq!(std::fs::read(&fixture.store).unwrap(), before);
        let left: Vec<String> = files_beside(&fixture.store)
            .into_iter()
            .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
            .collect();
        assert_eq!(left, ["flectar-mail.db"]);
        // Alone with it, the start over goes through.
        done(run(&fixture.store, &mut Carry::of(MAIL)));
    }

    #[test]
    fn a_start_over_that_fails_leaves_the_store_as_it_is() {
        for at in ["settling", "before the swap"] {
            let fixture = fixture();
            let leaves = by_leaf(&fixture.sound, "messages");
            lose(&fixture.store, leaves[leaves.len() / 2].0);
            let before = std::fs::read(&fixture.store).unwrap();
            let mut plan = Carry::of(MAIL);
            plan.asides = read_messages;
            if at == "settling" {
                plan.settle = Box::new(|_: &mut Connection, _: &Taken, _: &dyn Fn(f32)| {
                    Err(CoreError::Other("the plan fails".into()))
                });
            } else {
                plan.before_swap =
                    Box::new(|_: &Taken| Err(CoreError::Other("the plan fails".into())));
            }
            let error = run(&fixture.store, &mut plan).unwrap_err();
            assert_eq!(error.to_string(), "the plan fails", "{at}");
            assert_eq!(std::fs::read(&fixture.store).unwrap(), before, "{at}");
            assert_eq!(files_beside(&fixture.store), ["flectar-mail.db"], "{at}");
        }
    }

    #[test]
    fn what_the_log_holds_is_in_the_new_store() {
        let fixture = fixture();
        let conn = open_connection(&fixture.store, StoreKind::Mail).unwrap();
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

        let taken = done(run(&fixture.store, &mut Carry::of(MAIL)));
        assert_eq!(taken.tables["messages"], Took::Whole { rows: 241 });
        assert_eq!(
            numbers(
                &fixture.store,
                "SELECT id FROM messages WHERE subject = 'In the log'"
            ),
            [message]
        );
        assert_eq!(files_beside(&fixture.store), LEFT_BESIDE);
        // The damaged file holds it by itself.
        assert_eq!(count(&taken.damaged_file, "messages"), 241);
    }

    #[test]
    fn a_watcher_is_told_how_far_a_start_over_has_got() {
        let fixture = fixture();
        let progress = Progress::default();
        assert_eq!(progress.so_far(), None);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let thousandths =
            |so_far: Option<f32>| so_far.map(|so_far| (so_far * 1000.0).round() as u32);
        let mut plan = Carry::of(MAIL);
        plan.settle = Box::new({
            let (progress, seen) = (progress.clone(), Rc::clone(&seen));
            move |_: &mut Connection, _: &Taken, so_far: &dyn Fn(f32)| {
                seen.borrow_mut().push(thousandths(progress.so_far()));
                so_far(0.5);
                seen.borrow_mut().push(thousandths(progress.so_far()));
                // More than all of it is all of it.
                so_far(7.0);
                seen.borrow_mut().push(thousandths(progress.so_far()));
                Ok(())
            }
        });
        plan.before_swap = Box::new({
            let (progress, seen) = (progress.clone(), Rc::clone(&seen));
            move |_: &Taken| {
                seen.borrow_mut().push(thousandths(progress.so_far()));
                Ok(())
            }
        });
        done(start_over(&fixture.store, &mut plan, &progress));
        assert_eq!(*seen.borrow(), [Some(150), Some(500), Some(850), Some(850)]);
        // Nothing runs any more.
        assert_eq!(progress.so_far(), None);
    }

    /// [`Carry`], with something done to the files beside the store at the
    /// points of a start over that its plan is asked at.
    struct Meddled {
        plan: Carry,
        /// Told `schema` each time the new file has been brought to one, and
        /// `table` each time the copy asks whether a table is carried.
        at: Box<dyn Fn(&str)>,
    }

    impl Plan for Meddled {
        fn kind(&self) -> StoreKind {
            self.plan.kind()
        }

        fn latest(&self) -> i64 {
            self.plan.latest()
        }

        fn migrate_to(&self, conn: &mut Connection, version: i64) -> Result<()> {
            self.plan.migrate_to(conn, version)?;
            (self.at)("schema");
            Ok(())
        }

        fn carries(&self, table: &str) -> bool {
            (self.at)("table");
            self.plan.carries(table)
        }

        fn asides(&self) -> Vec<Aside> {
            self.plan.asides()
        }

        fn settle(
            &mut self,
            conn: &mut Connection,
            taken: &Taken,
            so_far: &dyn Fn(f32),
        ) -> Result<()> {
            self.plan.settle(conn, taken, so_far)
        }

        fn before_swap(&mut self, taken: &Taken) -> Result<()> {
            self.plan.before_swap(taken)
        }
    }

    /// Start `store` over with the file that ends in `gone` removed the
    /// `nth` time its plan is at `point`, and return how that failed. The
    /// store is as it was.
    fn taken_away(point: &'static str, nth: usize, gone: &'static str) -> String {
        let fixture = fixture();
        let before = std::fs::read(&fixture.store).unwrap();
        let mut plan = Carry::of(MAIL);
        plan.asides = read_messages;
        let seen = std::cell::Cell::new(0);
        let file = beside(&fixture.store, gone);
        let mut plan = Meddled {
            plan,
            at: Box::new(move |at: &str| {
                if at == point {
                    seen.set(seen.get() + 1);
                    if seen.get() == nth {
                        assert!(file.exists(), "{gone} at {point} {nth}");
                        remove_database(&file).unwrap();
                    }
                }
            }),
        };
        let error = start_over(&fixture.store, &mut plan, &Progress::default()).unwrap_err();
        assert_eq!(std::fs::read(&fixture.store).unwrap(), before);
        assert_eq!(files_beside(&fixture.store), ["flectar-mail.db"]);
        assert_eq!(count(&fixture.store, "messages"), 240);
        error.to_string()
    }

    // Windows does not remove a file that somebody has open.
    #[cfg(unix)]
    #[test]
    fn a_new_file_that_is_taken_away_is_not_made_again_with_nothing_in_it() {
        // Before its rows are copied: attaching it would make it again.
        let failed = taken_away("schema", 1, BUILDING);
        assert_eq!(failed, "the store's new file is gone");
        // While they are: the copy goes on in the file that has no name any
        // more, and opening the name then would make the file again.
        let failed = taken_away("table", 1, BUILDING);
        assert!(failed.contains("unable to open database file"), "{failed}");
    }

    #[test]
    fn what_was_read_aside_is_not_made_again_with_nothing_in_it() {
        // After the copy, as the new file is brought to this app's schema.
        let failed = taken_away("schema", 2, ASIDE);
        assert_eq!(failed, "what the store's start over read aside is gone");
    }

    #[test]
    fn an_opening_of_the_store_waits_for_its_start_over() {
        use std::sync::mpsc::channel;
        let fixture = fixture();
        let building = beside(&fixture.store, BUILDING);
        // A start over that stops while its plan settles the new file.
        let (settles, settling) = channel::<()>();
        let (go_on, may_go_on) = channel::<()>();
        let starting_over = std::thread::spawn({
            let store = fixture.store.clone();
            move || {
                let mut plan = Carry::of(MAIL);
                plan.settle = Box::new(move |_: &mut Connection, _: &Taken, _: &dyn Fn(f32)| {
                    settles.send(()).unwrap();
                    may_go_on.recv().unwrap();
                    Ok(())
                });
                run(&store, &mut plan)
            }
        });
        settling.recv().unwrap();
        assert!(building.exists());

        // The app opens the store meanwhile, as a window opened again does.
        let (opens, opened) = channel::<()>();
        let opening = std::thread::spawn({
            let store = fixture.store.clone();
            move || {
                let db = crate::db::Db::open(&store);
                opens.send(()).unwrap();
                db
            }
        });
        // It waits, and what the start over has built so far is not cleared
        // away as what an earlier one left.
        assert!(
            opened
                .recv_timeout(std::time::Duration::from_millis(300))
                .is_err()
        );
        assert!(building.exists());

        go_on.send(()).unwrap();
        let taken = done(starting_over.join().unwrap());
        assert_eq!(taken.tables["messages"], Took::Whole { rows: 240 });
        // And then opens the new store.
        drop(opening.join().unwrap().unwrap());
        assert_eq!(count(&fixture.store, "messages"), 240);
        assert!(taken.damaged_file.exists());
        assert!(!building.exists());
    }
}
