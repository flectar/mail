//! What the trial of a first sync over Gmail's IMAP (item 257) tells: a
//! report that the person who tries it can send, and a line for the window.
//! Only numbers, kinds and words that are written here or that a server
//! defines go into it, and nothing of the mail or the account.

use super::prefetch;
use super::{
    Arrivals, Extent, GMAIL_API, GMAIL_BATCH_API, GmailApi, SyncCtx, cost, hydrate_at,
    store_hydrated_bodies, store_resources,
};
use crate::db::{Db, repo};
use crate::error::{CoreError, Result};
use crate::events::EventBus;
use crate::models::{AccountConfig, AccountSettings, now_ms};
use crate::waiting::large_step;
use rusqlite::{Connection, OptionalExtension, types::Value as Sql};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// Messages that are read again and compared.
const COMPARED: usize = 100;
/// The slowest answers that a step tells of.
const SLOWEST: usize = 5;
const FINISHED: &str = "trial-finished";
pub(super) const LAST_LINE: &str = "The test is finished. You can close Flectar Mail test.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Step {
    #[default]
    SignIn,
    Headers,
    Texts,
    Comparison,
    Done,
}

#[derive(Default)]
struct Figures {
    began: Option<Instant>,
    took: Duration,
    /// Messages that came over IMAP, and through the API.
    messages: (u64, u64),
    imap: Asked,
    api: Asked,
    units: u64,
    slowest: Vec<(Duration, String)>,
}

#[derive(Default)]
struct Asked {
    commands: u64,
    bytes: u64,
    waited: Duration,
}

#[derive(Default)]
struct State {
    step: Step,
    began: Option<Instant>,
    figures: [Figures; 3],
    /// How often each kind of thing happened.
    counts: BTreeMap<&'static str, u64>,
    /// Each time the API went on in place of IMAP, and why.
    went_back: Vec<(Duration, Step, String)>,
    refused: BTreeMap<String, u64>,
    /// The messages whose texts came over IMAP.
    over_imap: HashSet<u64>,
    compared: Option<Comparison>,
    listed: u64,
    texts: (u64, u64),
    waits: bool,
    /// The account's settings that say what comes.
    wants: String,
    report: Option<PathBuf>,
    said: String,
}

#[derive(Default, Clone)]
struct Comparison {
    planned: usize,
    messages: usize,
    same: usize,
    gone: usize,
    differ: BTreeMap<String, usize>,
    /// How they differ, by the column and the kind.
    kinds: BTreeMap<(String, String), usize>,
}

/// A value of the store, in an order.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Held {
    Nothing,
    Number(i64),
    Words(String),
    Bytes(Vec<u8>),
}

impl From<Sql> for Held {
    fn from(value: Sql) -> Self {
        match value {
            Sql::Null => Self::Nothing,
            Sql::Integer(number) => Self::Number(number),
            Sql::Real(number) => Self::Words(number.to_string()),
            Sql::Text(words) => Self::Words(words),
            Sql::Blob(bytes) => Self::Bytes(bytes),
        }
    }
}

/// What the store has of a message, by the table and the column.
pub(super) type Fields = BTreeMap<String, Vec<Held>>;

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    fn now(&mut self) -> Option<&mut Figures> {
        let at = match self.step {
            Step::SignIn | Step::Done => return None,
            Step::Headers => 0,
            Step::Texts => 1,
            Step::Comparison => 2,
        };
        Some(&mut self.figures[at])
    }

    fn enter(&mut self, step: Step) {
        if self.step == step {
            return;
        }
        if let Some(figures) = self.now()
            && let Some(began) = figures.began
        {
            figures.took = began.elapsed();
        }
        self.step = step;
        self.began.get_or_insert_with(Instant::now);
        if let Some(figures) = self.now() {
            figures.began = Some(Instant::now());
        }
    }
}

impl Figures {
    fn slow(&mut self, took: Duration, what: String) {
        self.slowest.push((took, what));
        self.slowest
            .sort_by_key(|(took, _)| std::cmp::Reverse(*took));
        self.slowest.truncate(SLOWEST);
    }
}

/// An answer of the IMAP server to a command of the kind `what`.
pub(super) fn imap(what: &str, bytes: u64, took: Duration) {
    if let Some(figures) = state().now() {
        figures.imap.commands += 1;
        figures.imap.bytes += bytes;
        figures.imap.waited += took;
        figures.slow(took, format!("IMAP {what}"));
    }
}

/// An answer of the API, or why there was none.
pub(super) fn api(url: &str, bytes: usize, took: Duration, error: Option<&CoreError>) {
    let what = match url {
        _ if url.contains("/batch/") => "headers",
        _ if url.contains("format=full") => "message",
        _ if url.contains("format=raw") => "whole message",
        _ if url.contains("/attachments/") => "file",
        _ if url.contains("/messages?") => "list of messages",
        _ if url.contains("/labels") => "labels",
        _ if url.contains("/history") => "history",
        _ => "other",
    };
    let mut state = state();
    if let Some(error) = error {
        *state.refused.entry(word(error)).or_default() += 1;
    }
    if let Some(figures) = state.now() {
        figures.api.commands += 1;
        figures.api.bytes += bytes as u64;
        figures.api.waited += took;
        figures.slow(took, format!("API {what}"));
    }
}

pub(super) fn units(units: u32) {
    if let Some(figures) = state().now() {
        figures.units += u64::from(units);
    }
}

/// `count` more of `what`, one of the names in this program.
pub(super) fn count(what: &'static str, count: usize) {
    if count > 0 {
        *state().counts.entry(what).or_default() += count as u64;
    }
}

pub(super) fn messages(over_imap: usize, over_api: usize) {
    if let Some(figures) = state().now() {
        figures.messages.0 += over_imap as u64;
        figures.messages.1 += over_api as u64;
    }
}

/// The texts of these messages came over IMAP.
pub(super) fn texts(ids: &[String]) {
    messages(ids.len(), 0);
    let ids = ids.iter().filter_map(|id| u64::from_str_radix(id, 16).ok());
    state().over_imap.extend(ids);
}

/// The API goes on in place of IMAP.
pub(super) fn went_back(error: &CoreError) {
    let mut state = state();
    let at = state.began.map(|began| began.elapsed()).unwrap_or_default();
    let step = state.step;
    state.went_back.push((at, step, word(error)));
}

/// What can be told of an error: its kind, a code that the server's protocol
/// defines, and words of its own that are known here.
pub(super) fn word(error: &CoreError) -> String {
    const CODES: [&str; 18] = [
        "ALERT",
        "WEBALERT",
        "THROTTLED",
        "OVERQUOTA",
        "UNAVAILABLE",
        "AUTHENTICATIONFAILED",
        "AUTHORIZATIONFAILED",
        "EXPIRED",
        "PRIVACYREQUIRED",
        "CONTACTADMIN",
        "NOPERM",
        "INUSE",
        "SERVERBUG",
        "CLIENTBUG",
        "CANNOT",
        "LIMIT",
        "NONEXISTENT",
        "BADCHARSET",
    ];
    const KNOWN: [&str; 26] = [
        "account exceeded command or bandwidth limits",
        "account exceeded bandwidth limits",
        "exceeded",
        "too many simultaneous connections",
        "lockdown in sector",
        "temporary system problem",
        "system error",
        "web login required",
        "log in via your web browser",
        "application-specific password required",
        "invalid credentials",
        "not enabled for imap use",
        "imap access is disabled",
        "session expired",
        "could not parse command",
        "unknown mailbox",
        "server unavailable",
        "server error",
        "try again",
        "timed out",
        "connection reset",
        "connection aborted",
        "connection closed",
        "closed connection",
        "unexpected end of file",
        "of a day over gmail's imap",
    ];
    let mut text = error.to_string();
    if let CoreError::RateLimited { detail, .. } = error {
        text.push(' ');
        text.push_str(detail);
    }
    let mut word = error.code().to_owned();
    // A response code, of those that RFC 5530 and Gmail have. Any other word
    // in brackets may be the name of a label.
    for code in CODES {
        if text.contains(&format!("[{code}]")) || text.contains(&format!("[{code} ")) {
            let _ = write!(word, " [{code}]");
        }
    }
    let number = |after: &str| {
        let digits = text.split_once(after)?.1;
        let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
        (1..=5).contains(&digits.len()).then_some(digits)
    };
    if let Some(status) = number("Gmail ") {
        let _ = write!(word, ", HTTP {status}");
    }
    if let Some(number) = number("os error ") {
        let _ = write!(word, ", system error {number}");
    }
    let lower = text.to_ascii_lowercase();
    if let Some(known) = KNOWN.iter().find(|known| lower.contains(*known)) {
        let _ = write!(word, ", \"{known}\"");
    }
    word
}

/// The window's line, for the app to show.
pub fn status() -> String {
    let state = state();
    let waits = if state.waits {
        " The texts wait: the connection is metered, or the account only gets headers."
    } else {
        ""
    };
    match state.step {
        Step::SignIn => "Test version. Add your Gmail account to start.".into(),
        Step::Headers => format!("Test, step 1 of 3. {} messages listed.", state.listed),
        Step::Texts => {
            let (here, all) = state.texts;
            format!("Test, step 2 of 3. {here} of {all} texts are here.{waits}")
        }
        Step::Comparison => {
            let compared = state.compared.clone().unwrap_or_default();
            format!(
                "Test, step 3 of 3. {} of {} messages compared.",
                compared.messages, compared.planned
            )
        }
        Step::Done => "The test is finished. The report is on your desktop.".into(),
    }
}

fn seconds(took: Duration) -> String {
    format!("{:.1} s", took.as_secs_f64())
}

fn megabytes(bytes: u64) -> String {
    format!("{:.2} MB", bytes as f64 / 1_000_000.0)
}

fn written(state: &State) -> String {
    let mut out = String::from(
        "Flectar Mail test, Gmail's older mail over IMAP\r\n\
         This holds numbers only, and no addresses, subjects, texts, names or ids.\r\n\r\n",
    );
    let mut line = |text: String| {
        out.push_str(&text);
        out.push_str("\r\n");
    };
    line(format!(
        "System {}, version {}",
        std::env::consts::OS,
        env!("CARGO_PKG_VERSION")
    ));
    line(format!("Settings {}", state.wants));
    line(format!("Messages listed {}", state.listed));
    line(format!("Texts here {} of {}", state.texts.0, state.texts.1));
    if state.waits {
        line("The texts wait for the connection or the account's setting".into());
    }
    for (name, figures) in ["Headers", "Texts", "Comparison"]
        .iter()
        .zip(&state.figures)
    {
        let Some(began) = figures.began else {
            continue;
        };
        let running = figures.took.is_zero();
        let took = if running {
            began.elapsed()
        } else {
            figures.took
        };
        line(String::new());
        line(format!(
            "{name}: {}{}",
            seconds(took),
            if running { ", still running" } else { "" }
        ));
        line(format!(
            "  messages over IMAP {}, through the API {}",
            figures.messages.0, figures.messages.1
        ));
        for (way, asked) in [("IMAP", &figures.imap), ("API", &figures.api)] {
            line(format!(
                "  {way}: {} requests, {}, {} waiting for answers",
                asked.commands,
                megabytes(asked.bytes),
                seconds(asked.waited)
            ));
        }
        line(format!("  units {}", figures.units));
        for (took, what) in &figures.slowest {
            line(format!("  slow: {} {what}", seconds(*took)));
        }
    }
    line(String::new());
    line(format!(
        "The API went on in place of IMAP {} times",
        state.went_back.len()
    ));
    for (at, step, word) in state.went_back.iter().take(100) {
        line(format!("  after {} in {step:?}: {word}", seconds(*at)));
    }
    line(String::new());
    line("Errors of the API".into());
    for (word, count) in &state.refused {
        line(format!("  {count} x {word}"));
    }
    line(String::new());
    line("Counted".into());
    for (what, count) in &state.counts {
        line(format!("  {what} {count}"));
    }
    if let Some(compared) = &state.compared {
        line(String::new());
        line(format!(
            "Compared with the API: {} messages, {} the same in all, {} gone meanwhile",
            compared.messages, compared.same, compared.gone
        ));
        for (field, count) in &compared.differ {
            line(format!("  {field} differs in {count}"));
            for ((of, kind), count) in &compared.kinds {
                if of == field {
                    line(format!("    {count} x {kind}"));
                }
            }
        }
    }
    line(String::new());
    line(match state.step {
        Step::Done => LAST_LINE.into(),
        _ => "The test isn't finished yet. Please leave Flectar Mail test open.".to_owned(),
    });
    out
}

/// A file of its own for each start, so that none of an earlier one is lost.
fn report_file(ctx: &SyncCtx) -> PathBuf {
    #[cfg(desktop)]
    let folder = dirs::desktop_dir().filter(|folder| folder.is_dir());
    #[cfg(not(desktop))]
    let folder: Option<PathBuf> = None;
    let folder = folder.unwrap_or_else(|| ctx.paths.data_dir.clone());
    (1..)
        .map(|number| match number {
            1 => folder.join("Flectar Mail test report.txt"),
            number => folder.join(format!("Flectar Mail test report {number}.txt")),
        })
        .find(|file| !file.exists())
        .unwrap_or_else(|| folder.join("Flectar Mail test report.txt"))
}

async fn write(ctx: &SyncCtx) {
    let (file, text) = {
        let mut state = state();
        if state.report.is_none() {
            state.report = Some(report_file(ctx));
        }
        let text = written(&state);
        if text == state.said {
            return;
        }
        state.said = text.clone();
        (state.report.clone().unwrap_or_default(), text)
    };
    if let Err(error) = tokio::fs::write(&file, text).await {
        tracing::warn!(%error, "the trial's report couldn't be written");
    }
}

/// Follows the first sync, compares once all is here, and writes the report.
pub(super) async fn run(
    ctx: SyncCtx,
    config: AccountConfig,
    settings: watch::Receiver<AccountSettings>,
) {
    let finished = ctx.paths.data_dir.join(FINISHED);
    if finished.exists() {
        state().step = Step::Done;
        return;
    }
    let account_id = config.id;
    let mut looks = 0u32;
    loop {
        let since = settings.borrow().mail_history.cutoff_ms_at(now_ms());
        let look = ctx.db.read(move |conn| look(conn, account_id, since)).await;
        match look {
            Ok(Some(look)) => {
                let waits = !prefetch::wanted(&ctx, &settings);
                let wants = {
                    let settings = settings.borrow();
                    format!("{:?}, {:?}", settings.mail_history, settings.download)
                };
                {
                    let mut state = state();
                    state.listed = look.messages;
                    state.texts = (look.texts, look.messages);
                    state.waits = waits;
                    state.wants = wants;
                    state.enter(match look.headers_done {
                        false => Step::Headers,
                        true => Step::Texts,
                    });
                }
                // Twice in a row: what came last may still be on its way in.
                looks = if look.all && !waits { looks + 1 } else { 0 };
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "the trial couldn't look at the store"),
        }
        if looks > 1 {
            break;
        }
        write(&ctx).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    state().enter(Step::Comparison);
    write(&ctx).await;
    let writing = async {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            write(&ctx).await;
        }
    };
    let compared = tokio::select! {
        compared = large_step(compare(&ctx, &config)) => compared,
        () = writing => Ok(()),
    };
    if let Err(error) = compared {
        went_back_in_comparison(&error);
    }
    state().enter(Step::Done);
    write(&ctx).await;
    if let Err(error) = tokio::fs::write(&finished, "").await {
        tracing::warn!(%error, "the trial's end couldn't be noted");
    }
}

fn went_back_in_comparison(error: &CoreError) {
    let word = format!("the comparison ended early: {}", word(error));
    *state().refused.entry(word).or_default() += 1;
}

struct Look {
    messages: u64,
    texts: u64,
    headers_done: bool,
    all: bool,
}

/// How far the account is, once its first sync began.
fn look(conn: &mut Connection, account_id: i64, since: Option<i64>) -> Result<Option<Look>> {
    let stored = repo::gmail::state(conn, account_id)?;
    if stored.generation == 0 {
        return Ok(None);
    }
    let (messages, texts) = conn.query_row(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE body_state <> 'none')
         FROM messages WHERE account_id = ?1 AND gm_msgid IS NOT NULL",
        [account_id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    )?;
    let left = prefetch::queue(conn, account_id, since, 1)?;
    Ok(Some(Look {
        messages: messages.unsigned_abs(),
        texts: texts.unsigned_abs(),
        headers_done: stored.backfill_done,
        all: stored.backfill_done && left.is_empty(),
    }))
}

/// Reads some messages again through the API, into a store of their own that
/// is there only for this, and counts what is different from the mail store.
async fn compare(ctx: &SyncCtx, config: &AccountConfig) -> Result<()> {
    let folder = ctx.paths.data_dir.join("trial-check");
    let _ = tokio::fs::remove_dir_all(&folder).await;
    let paths = Arc::new(crate::config::Paths::new(
        folder.join("data"),
        folder.join("cache"),
    ));
    paths.ensure()?;
    let done = compare_in(ctx, config, paths).await;
    // Windows keeps files that are still open. They go with the profile.
    let _ = tokio::fs::remove_dir_all(&folder).await;
    done
}

async fn compare_in(
    ctx: &SyncCtx,
    config: &AccountConfig,
    paths: Arc<crate::config::Paths>,
) -> Result<()> {
    let account_id = config.id;
    let ids = ctx.db.read(move |conn| picked(conn, account_id)).await?;
    state().compared = Some(Comparison {
        planned: ids.len(),
        ..Comparison::default()
    });
    let mut other = ctx.clone();
    other.db = Db::open(&paths.db_file())?;
    other.calendar_db = Db::open_calendar(&paths.calendar_db_file())?;
    other.bus = EventBus::new();
    other.workers = Default::default();
    other.open_drafts = Default::default();
    other.body_failures = Default::default();
    other.paths = paths;
    let live = ctx.paths.db_file();
    other
        .db
        .write(move |conn| bring_account(conn, &live, account_id))
        .await?;
    let api = GmailApi::new(other.clone(), config.clone())?;
    let pace = ctx.pace.account(account_id);
    for ids in ids.chunks(super::BATCH_SIZE) {
        let room = pace.room_at(super::METADATA_BATCH_COST, cost::BACKGROUND_MINUTE);
        tokio::time::sleep_until(room).await;
        let there = again(|| api.batch_metadata_at(GMAIL_BATCH_API, ids)).await?;
        store_resources(
            &other,
            config,
            &there,
            None,
            Extent::Part,
            false,
            None,
            Arrivals::None,
        )
        .await?;
        for id in ids {
            prefetch::room(&pace, 1).await;
            let resource = match again(|| api.message_full_at(GMAIL_API, id)).await {
                Err(CoreError::NotFound(_)) => {
                    if let Some(compared) = &mut state().compared {
                        compared.gone += 1;
                    }
                    continue;
                }
                resource => resource?,
            };
            let body = hydrate_at(&other, config, &api, GMAIL_API, &resource, false).await?;
            large_step(store_hydrated_bodies(
                &other,
                config,
                vec![(id.clone(), body)],
            ))
            .await?;
            messages(0, 1);
            let (one, two) = (id.clone(), id.clone());
            let here = ctx.db.read(move |conn| fields(conn, account_id, &one));
            let there = other.db.read(move |conn| fields(conn, account_id, &two));
            let (here, there) = (here.await?, there.await?);
            let differ = different(&here, &there);
            if let Some(compared) = &mut state().compared {
                compared.messages += 1;
                compared.same += usize::from(differ.is_empty());
                for field in differ {
                    for kind in kinds(&field, &here, &there) {
                        *compared.kinds.entry((field.clone(), kind)).or_default() += 1;
                    }
                    *compared.differ.entry(field).or_default() += 1;
                }
            }
        }
    }
    Ok(())
}

/// Asks up to five times while the server or the network is in the way.
async fn again<T, F: Future<Output = Result<T>>>(ask: impl Fn() -> F) -> Result<T> {
    let mut wait = Duration::from_secs(15);
    for _ in 0..4 {
        match ask().await {
            Err(CoreError::Offline | CoreError::Network(_) | CoreError::RateLimited { .. }) => {
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            asked => return asked,
        }
    }
    ask().await
}

/// Some messages at random, of those whose texts came over IMAP if any did.
fn picked(conn: &mut Connection, account_id: i64) -> Result<Vec<String>> {
    let mut ids = conn.prepare(
        "SELECT gm_msgid FROM messages
         WHERE account_id = ?1 AND gm_msgid IS NOT NULL AND body_state = 'cached'
           AND is_draft = 0
         ORDER BY random()",
    )?;
    let ids = ids.query_map([account_id], |row| row.get::<_, String>(0))?;
    let ids = ids.collect::<rusqlite::Result<Vec<_>>>()?;
    let state = state();
    let came =
        |id: &String| u64::from_str_radix(id, 16).is_ok_and(|id| state.over_imap.contains(&id));
    let any = !state.over_imap.is_empty();
    Ok(ids
        .into_iter()
        .filter(|id| !any || came(id))
        .take(COMPARED)
        .collect())
}

fn columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut columns = conn.prepare("SELECT name FROM pragma_table_info(?1)")?;
    let columns = columns.query_map([table], |row| row.get(0))?;
    Ok(columns.collect::<rusqlite::Result<_>>()?)
}

/// The account with its folders and labels, as the mail store at `live` has
/// them.
fn bring_account(conn: &mut Connection, live: &std::path::Path, account_id: i64) -> Result<()> {
    conn.execute("ATTACH DATABASE ?1 AS live", [live.to_string_lossy()])?;
    let bring = || -> Result<()> {
        for (table, account) in [
            ("accounts", "id"),
            ("folders", "account_id"),
            ("labels", "account_id"),
            ("gmail_labels", "account_id"),
            ("app_settings", ""),
        ] {
            let columns = columns(conn, table)?;
            let which = if account.is_empty() || !columns.iter().any(|column| column == account) {
                "?1 = ?1".to_owned()
            } else {
                format!("{account} = ?1")
            };
            let columns = columns.join(", ");
            conn.execute(
                &format!(
                    "INSERT OR REPLACE INTO main.{table} ({columns})
                     SELECT {columns} FROM live.{table} WHERE {which}"
                ),
                [account_id],
            )?;
        }
        Ok(())
    };
    conn.execute_batch("PRAGMA foreign_keys = OFF")?;
    let brought = bring();
    conn.execute_batch("PRAGMA foreign_keys = ON; DETACH DATABASE live")?;
    brought
}

/// Columns that say nothing of the message: ids and times of this device.
const OWN: [&str; 17] = [
    "id",
    "account_id",
    "thread_id",
    "folder_id",
    "folder_since",
    "label_id",
    "message_id",
    "body_id",
    "raw_path",
    "file_path",
    "created_at",
    "updated_at",
    "fetched_at",
    "gmail_sync_generation",
    "embedding_state",
    "relink_pending",
    "parent_id",
];

/// All that a store has of the message `id`, by the table and the column.
pub(super) fn fields(conn: &mut Connection, account_id: i64, id: &str) -> Result<Fields> {
    let mut found = Fields::new();
    let local: Option<i64> = conn
        .query_row(
            "SELECT id FROM messages WHERE account_id = ?1 AND gm_msgid = ?2",
            rusqlite::params![account_id, id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(local) = local else {
        return Ok(found);
    };
    for table in ["messages", "message_bodies", "attachments"] {
        let key = if table == "messages" {
            "id"
        } else {
            "message_id"
        };
        let mut rows = conn.prepare(&format!("SELECT * FROM {table} WHERE {key} = ?1"))?;
        let names: Vec<String> = rows.column_names().map(str::to_owned).collect();
        let mut rows = rows.query([local])?;
        while let Some(row) = rows.next()? {
            for (at, name) in names.iter().enumerate() {
                // The Message-ID is one of the message's own fields.
                if OWN.contains(&name.as_str()) && !(table == "messages" && name == "message_id") {
                    continue;
                }
                let field = found.entry(format!("{table}.{name}")).or_default();
                field.push(row.get::<_, Sql>(at)?.into());
            }
        }
    }
    for (what, sql) in [
        (
            // The app's own labels go by the rest of the mail as well, which the
            // store beside it doesn't have.
            "labels",
            "SELECT l.name FROM message_labels ml JOIN labels l ON l.id = ml.label_id
             WHERE ml.message_id = ?1 AND l.is_auto = 0",
        ),
        (
            "folders",
            "SELECT f.path FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
             WHERE mf.message_id = ?1",
        ),
    ] {
        let mut names = conn.prepare(sql)?;
        let names = names.query_map([local], |row| Ok(Held::Words(row.get(0)?)))?;
        found.insert(what.into(), names.collect::<rusqlite::Result<_>>()?);
    }
    Ok(found)
}

const ARRIVED: &str = "messages.internal_date";

/// The values of a column, in an order that doesn't depend on the rows'.
fn sorted(fields: &Fields, name: &str) -> Vec<Held> {
    let mut values = fields.get(name).cloned().unwrap_or_default();
    if name == ARRIVED {
        // IMAP tells the time of arrival in whole seconds.
        for value in &mut values {
            if let Held::Number(time) = value {
                *time = time.div_euclid(1000);
            }
        }
    }
    values.sort_unstable();
    values
}

/// The columns in which the message over IMAP, `here`, isn't as the API has
/// it.
pub(super) fn different(here: &Fields, there: &Fields) -> Vec<String> {
    let by_part = |value: &Held| matches!(value, Held::Words(name) if name.contains(crate::mime::as_gmail::PART_NAME));
    here.keys()
        .chain(there.keys().filter(|name| !here.contains_key(*name)))
        .filter(|name| {
            let here = sorted(here, name);
            // A file is named by its part here, and loads by that name.
            let mut named = here
                .iter()
                .filter(|value| **value != Held::Nothing)
                .peekable();
            let by_part = named.peek().is_some() && named.all(by_part);
            !by_part && here != sorted(there, name)
        })
        .cloned()
        .collect()
}

/// How the column `name` differs, without what it says.
fn kinds(name: &str, here: &Fields, there: &Fields) -> Vec<String> {
    if name == ARRIVED {
        return vec![apart(here, there)];
    }
    if name == "attachments.mime_type" {
        let (here, there) = (types(here, name), types(there, name));
        return vec![format!("IMAP has {here}, the API {there}")];
    }
    let (one, two) = (sorted(here, name), sorted(there, name));
    if one.len() != two.len() {
        let (one, two) = (one.len(), two.len());
        return vec![format!("IMAP has {one} of them, the API {two}")];
    }
    let pairs = one.iter().zip(&two).filter(|(one, two)| one != two);
    pairs.map(|(one, two)| kind(one, two)).collect()
}

/// The types of a message's files, as far as they are usual ones: a sender
/// can write anything there.
fn types(fields: &Fields, name: &str) -> String {
    const KNOWN: [&str; 16] = [
        "application/ics",
        "application/ms-tnef",
        "application/octet-stream",
        "application/pdf",
        "application/pgp-signature",
        "application/pkcs7-signature",
        "application/x-pkcs7-signature",
        "application/zip",
        "message/delivery-status",
        "message/disposition-notification",
        "message/rfc822",
        "text/calendar",
        "text/html",
        "text/plain",
        "text/rfc822-headers",
        "text/x-amp-html",
    ];
    let types = sorted(fields, name).into_iter().map(|held| {
        let Held::Words(one) = held else {
            return "no type";
        };
        let top = one.split('/').next().unwrap_or_default();
        KNOWN
            .into_iter()
            .find(|known| *known == one)
            .or_else(|| {
                ["image", "audio", "video", "text", "message", "application"]
                    .into_iter()
                    .find(|known| *known == top)
            })
            .unwrap_or("another type")
    });
    let types: Vec<_> = types.collect();
    if types.is_empty() {
        "none".into()
    } else {
        types.join(" and ")
    }
}

/// How far the times of arrival are apart, and whether one of them is the
/// time the message names itself.
fn apart(here: &Fields, there: &Fields) -> String {
    let time = |fields: &Fields, name: &str| match fields.get(name).map(Vec::as_slice) {
        Some([Held::Number(time)]) => Some(*time),
        _ => None,
    };
    let (Some(one), Some(two)) = (time(here, ARRIVED), time(there, ARRIVED)) else {
        return "one of them has no time".into();
    };
    let by = one.abs_diff(two);
    let steps = [
        (1_000, "a second"),
        (2_000, "2 seconds"),
        (10_000, "10 seconds"),
        (60_000, "a minute"),
        (3_600_000, "an hour"),
        (86_400_000, "a day"),
        (31 * 86_400_000, "31 days"),
    ];
    let step = steps.iter().find(|(most, _)| by <= *most);
    let by = step.map_or("by more than 31 days".into(), |(_, most)| {
        format!("by up to {most}")
    });
    let order = if one > two { "later" } else { "earlier" };
    let sent = time(there, "messages.date").map(|sent| sent.div_euclid(1000));
    let own = match sent {
        Some(sent) if sent == two.div_euclid(1000) => ", the API has the time the message names",
        Some(sent) if sent == one.div_euclid(1000) => ", IMAP has the time the message names",
        _ => "",
    };
    format!("IMAP {order} {by}{own}")
}

fn kind(one: &Held, two: &Held) -> String {
    let folded = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lost = |text: &str| text.matches('\u{fffd}').count();
    match (one, two) {
        (Held::Nothing, _) => "only the API has it".into(),
        (_, Held::Nothing) => "only IMAP has it".into(),
        (Held::Number(one), Held::Number(two)) if one > two => {
            format!("IMAP has {} more", one.abs_diff(*two))
        }
        (Held::Number(one), Held::Number(two)) => {
            format!("IMAP has {} less", one.abs_diff(*two))
        }
        (Held::Words(one), Held::Words(two)) => {
            let (lost_one, lost_two) = (lost(one), lost(two));
            let why = if one.trim().is_empty() {
                "empty over IMAP".into()
            } else if two.trim().is_empty() {
                "empty from the API".into()
            } else if folded(one) == folded(two) {
                "only the spaces differ".into()
            } else if folded(one).replace(' ', "") == folded(two).replace(' ', "") {
                "only where spaces are differs".into()
            } else if lost_one != lost_two {
                format!("letters lost, {lost_one} over IMAP and {lost_two} from the API")
            } else if two.starts_with(one.as_str()) {
                "IMAP has the start of it".into()
            } else if one.starts_with(two.as_str()) {
                "the API has the start of it".into()
            } else {
                "other text".to_owned()
            };
            let (one, two) = (one.chars().count(), two.chars().count());
            format!("{why}, {one} letters over IMAP and {two} from the API")
        }
        (Held::Bytes(one), Held::Bytes(two)) => {
            let (one, two) = (one.len(), two.len());
            format!("other bytes, {one} over IMAP and {two} from the API")
        }
        _ => "another kind of value".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_says_no_more_than_its_kind_and_known_words() {
        let error = CoreError::ImapRefused(
            "NO [ALERT] Too many simultaneous connections. (Failure) ana@example.com".into(),
        );
        let told = word(&error);
        assert!(told.contains("[ALERT]"), "{told}");
        assert!(told.contains("too many simultaneous connections"), "{told}");
        assert!(!told.contains("example"), "{told}");
        let error = CoreError::Network("Gmail 503 Service Unavailable: ana@example.com".into());
        let told = word(&error);
        assert!(told.contains("HTTP 503"), "{told}");
        assert!(!told.contains("ana"), "{told}");
        let error = CoreError::Imap("secret [Private Label] [WORK] text".into());
        assert_eq!(word(&error), error.code());
    }

    #[test]
    fn a_file_by_its_part_is_no_difference() {
        let one = |name: &str, value: &str| {
            Fields::from([(name.to_owned(), vec![Held::Words(value.into())])])
        };
        assert!(different(&one("a", "x"), &one("a", "x")).is_empty());
        assert_eq!(different(&one("a", "x"), &one("a", "y")), ["a"]);
        assert_eq!(different(&one("a", "x"), &one("b", "x")), ["a", "b"]);
        let part = format!("{}1", crate::mime::as_gmail::PART_NAME);
        assert!(different(&one("a", &part), &one("a", "y")).is_empty());
    }

    #[test]
    fn a_difference_is_told_by_its_kind() {
        let arrived = |time: i64, sent: i64| {
            Fields::from([
                (ARRIVED.to_owned(), vec![Held::Number(time)]),
                ("messages.date".into(), vec![Held::Number(sent)]),
            ])
        };
        let (here, there) = (arrived(5_000, 0), arrived(5_999, 0));
        assert!(different(&here, &there).is_empty());
        for (one, two, told) in [
            (5_000, 4_200, "IMAP later by up to a second"),
            (5_000, 6_500, "IMAP earlier by up to 2 seconds"),
            (90_000_000, 0, "IMAP later by up to 31 days"),
            (-3_000_000_000, 5_000, "IMAP earlier by more than 31 days"),
            (
                80_000,
                7_300,
                "IMAP later by up to an hour, the API has the time the message names",
            ),
        ] {
            let (here, there) = (arrived(one, 7_000), arrived(two, 7_000));
            assert_eq!(different(&here, &there), [ARRIVED]);
            assert_eq!(kinds(ARRIVED, &here, &there), [told]);
        }

        let held = |values: &[Held]| Fields::from([("a".to_owned(), values.to_vec())]);
        let words = |text: &str| held(&[Held::Words(text.into())]);
        for (one, two, told) in [
            ("Secret plan", "Secret  plan", "only the spaces differ"),
            ("Secret plan", "Secretplan", "only where spaces are differs"),
            ("Secret pl\u{fffd}n", "Secret plan", "letters lost, 1 over"),
            ("Secret", "Secret plan", "IMAP has the start of it"),
            ("Secret plan", " ", "empty from the API"),
            ("Secret plan", "Another", "other text"),
        ] {
            let told_of = kinds("a", &words(one), &words(two));
            assert!(told_of[0].starts_with(told), "{told_of:?}");
            assert!(!told_of[0].contains("Secret"), "{told_of:?}");
        }
        let files = |types: &[&str]| {
            let types = types.iter().map(|one| Held::Words((*one).into()));
            Fields::from([("attachments.mime_type".to_owned(), types.collect())])
        };
        assert_eq!(
            kinds(
                "attachments.mime_type",
                &files(&["message/rfc822", "image/png"]),
                &files(&["secret/type"])
            ),
            ["IMAP has image and message/rfc822, the API another type"]
        );
        let sizes = |sizes: &[i64]| {
            let sizes: Vec<_> = sizes.iter().copied().map(Held::Number).collect();
            held(&sizes)
        };
        assert_eq!(
            kinds("a", &sizes(&[40, 12]), &sizes(&[14, 40])),
            ["IMAP has 2 less"]
        );
        assert_eq!(
            kinds("a", &sizes(&[]), &sizes(&[14])),
            ["IMAP has 0 of them, the API 1"]
        );
    }
}
