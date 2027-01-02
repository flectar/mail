//! The log (#1262), so that someone whose account doesn't connect has something
//! to send. On computers, warnings and errors go to the terminal, and what the
//! app does as well into a file, `Paths::log_dir` says where. Settings copies
//! the file's end under About. `RUST_LOG` sets another level for both. Phones
//! have a log of the system's instead, which takes all of it (#1624).
//!
//! People send the log to others, so it holds nothing of theirs: no password,
//! address, subject, file name or server's answer. A value is written only if
//! it is a number or yes or no, if its field is one of [`OWN_WORDS`], or as
//! what `log_words` knows of an error. A failure told in the window comes with
//! the text's own words, without what goes into them. Events of libraries are
//! left out at any level, since those can write whole messages and headers.

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use flectar_mail_core::log_words;
use std::{
    collections::VecDeque,
    fmt::{self, Write as _},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError},
    time::{Duration, Instant},
};
use tracing::{
    Event, Level, Metadata, Subscriber,
    field::{Field, Visit},
    level_filters::LevelFilter,
};
use tracing_subscriber::{
    Layer,
    filter::Targets,
    layer::{Context, SubscriberExt},
};

const FILE: &str = "flectar-mail.log";
const OLD_FILE: &str = "flectar-mail.old.log";
/// The most one of the two files holds.
const FILE_BYTES: u64 = 512 * 1024;
/// How long a file is written to, and how long the old one stays after that.
const FILE_DAYS: TimeDelta = TimeDelta::days(7);
/// How much of the log's end is copied, which fits into one issue on GitHub
/// with room for words around it.
const COPIED_BYTES: usize = 48 * 1024;
/// A line that comes again within this is counted instead.
const REPEATS: TimeDelta = TimeDelta::seconds(60);
/// How many different lines are remembered for that.
const REMEMBERED: usize = 16;
/// How long a panic waits for the log.
const PANIC_WAIT: Duration = Duration::from_millis(100);

/// The crates whose events the log takes.
const OWN_CRATES: &[&str] = &[
    "flectar_mail",
    "flectar_mail_core",
    "flectar_mail_android",
    "flectar_mail_ohos",
];
/// Fields that hold a word of the app's own, such as an action's kind. They are
/// written as they are, so never put anything of the user's or a server's into
/// one, such as a folder's or a file's name. Any other field's text is dropped.
const OWN_WORDS: &[&str] = &[
    "auth",
    "dictionary",
    "freq",
    "icon",
    "kind",
    "method",
    "operation",
    "provider",
    "store",
    "table",
    "transport",
];
/// Fields that hold an error or an answer, of which `log_words` tells.
const ERRORS: &[&str] = &["error", "other", "reason", "reply", "sqlite", "why"];

static LOG: OnceLock<Arc<Mutex<Log>>> = OnceLock::new();

/// What `RUST_LOG` asks for. An empty one asks for nothing, though it parses as
/// errors alone.
fn levels_from(levels: &str) -> Option<Targets> {
    if levels.trim().is_empty() {
        return None;
    }
    levels.parse().ok()
}

/// Log to the terminal from here on, and to a file once [`keep`] says where.
pub(crate) fn install() {
    let levels = std::env::var("RUST_LOG")
        .ok()
        .and_then(|levels| levels_from(&levels));
    let log = Arc::new(Mutex::new(Log::default()));
    let layer = LogLayer::new(
        Arc::clone(&log),
        Box::new(to_stderr),
        levels,
        cfg!(debug_assertions),
    );
    // A test or an embedding program may have set up its own.
    if tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer)).is_err()
    {
        return;
    }
    let _ = LOG.set(log);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let (Some(log), Some(place)) = (LOG.get(), info.location()) {
            panicked(log, place);
        }
        previous(info);
    }));
}

/// Log to a phone's system log from here on, where `say` writes a line.
#[cfg(mobile)]
pub fn log_to_system(say: fn(&str)) {
    let layer = system_layer(say, cfg!(debug_assertions));
    if tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer)).is_ok() {
        started();
    }
}

#[cfg(any(mobile, test))]
fn system_layer(say: impl Fn(&str) + Send + Sync + 'static, in_full: bool) -> LogLayer {
    let levels = Targets::new().with_default(LevelFilter::INFO);
    let say = move |text: &str| text.lines().for_each(&say);
    LogLayer::new(Arc::default(), Box::new(say), Some(levels), in_full)
}

/// What a phone's system log may hold of a panic, which is its place. Its
/// message can hold anything, so only a debug build tells it.
#[cfg(mobile)]
pub fn said_of_panic(info: &std::panic::PanicHookInfo<'_>) -> String {
    if cfg!(debug_assertions) {
        return info.to_string();
    }
    info.location()
        .map_or_else(|| "an unknown place".to_owned(), place_of)
}

/// Write the log to files in `dir` as well. A launch that only hands over to
/// the running app doesn't. A folder that can't be written to leaves the terminal.
pub(crate) fn keep(dir: Option<PathBuf>) {
    let (Some(log), Some(dir)) = (LOG.get(), dir) else {
        return;
    };
    lock(log).files = Some(LogFiles::new(dir));
    started();
}

fn started() {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        system = std::env::consts::OS,
        architecture = std::env::consts::ARCH,
        "started"
    );
    if flectar_mail_core::outlook_web_trial() {
        tracing::info!("this build is for trying Outlook on the web");
    }
}

/// The end of the log, for a report, or nothing if there is none.
pub(crate) fn recent() -> String {
    LOG.get().map_or_else(String::new, |log| {
        let (terminal, end) = {
            let mut log = lock(log);
            let terminal = log.write_repeats(Utc::now());
            let end = log.files.as_mut().map_or_else(String::new, LogFiles::end);
            (terminal, end)
        };
        to_stderr(&terminal);
        end
    })
}

/// Delete the log with everything else the app holds.
pub(crate) fn delete() {
    if let Some(log) = LOG.get() {
        let mut log = lock(log);
        log.recent.clear();
        if let Some(files) = &mut log.files {
            files.delete();
        }
    }
}

/// How much room the log takes outside `counted`, folders whose files are
/// counted already.
pub(crate) fn bytes_outside(counted: &[&Path]) -> u64 {
    LOG.get().map_or(0, |log| {
        lock(log)
            .files
            .as_ref()
            .filter(|files| !counted.iter().any(|dir| files.dir.starts_with(dir)))
            .map_or(0, LogFiles::bytes)
    })
}

fn lock(log: &Mutex<Log>) -> MutexGuard<'_, Log> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Nobody may be reading the terminal, and one that is stopped takes nothing
/// more, so this comes after the log is unlocked and its errors don't matter.
fn to_stderr(text: &str) {
    if !text.is_empty() {
        let _ = io::stderr().write_all(text.as_bytes());
    }
}

/// Say where the app panicked. Its message can hold anything, and goes to the
/// terminal alone.
fn panicked(log: &Mutex<Log>, place: &std::panic::Location<'_>) {
    let Some(mut log) = lock_within(log, PANIC_WAIT) else {
        return;
    };
    let text = format!("panic at {}", place_of(place));
    let terminal = log.write(
        Line {
            level: Level::ERROR,
            text,
            full: None,
            terminal: false,
            file: true,
        },
        Utc::now(),
    );
    drop(log);
    to_stderr(&terminal);
}

fn place_of(place: &std::panic::Location<'_>) -> String {
    format!("{}:{}", in_crate(place.file()), place.line())
}

/// The log, unless it stays locked for `wait`. Another thread writes its line
/// in less, but this one may itself have been in the middle of one.
fn lock_within(log: &Mutex<Log>, wait: Duration) -> Option<MutexGuard<'_, Log>> {
    let start = Instant::now();
    loop {
        match log.try_lock() {
            Ok(log) => return Some(log),
            Err(TryLockError::Poisoned(log)) => return Some(log.into_inner()),
            Err(TryLockError::WouldBlock) if start.elapsed() < wait => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// A source file's path from its crate on, without the folders around it on
/// the machine that built the app.
fn in_crate(file: &str) -> String {
    let file = file.replace('\\', "/");
    // A phone's crate is a workspace of its own, so Cargo gives the compiler
    // the whole path of the app's and the core's files.
    let own = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
    let file = file
        .strip_prefix(&own)
        .and_then(|inside| inside.strip_prefix('/'))
        .unwrap_or(&file);
    let absolute = file.starts_with('/') || file.as_bytes().get(1) == Some(&b':');
    // Where Cargo and the compiler keep the sources of others, with the
    // number of folders before the crate's own: a registry's name, a
    // repository's and its commit's, or the compiler's commit.
    for (home, folders) in [
        ("/registry/src/", 1),
        ("/git/checkouts/", 2),
        ("/rustc/", 2),
    ] {
        if let Some((_, inside)) = file.split_once(home)
            && let Some(path) = inside.splitn(folders + 1, '/').nth(folders)
        {
            return path.to_owned();
        }
    }
    if absolute || file.contains("..") {
        return file.rsplit('/').next().unwrap_or_default().to_owned();
    }
    file.strip_prefix("crates/").unwrap_or(file).to_owned()
}

struct LogLayer {
    log: Arc<Mutex<Log>>,
    /// Writes to the terminal.
    say: Box<dyn Fn(&str) + Send + Sync>,
    terminal: Targets,
    file: Targets,
    /// Write errors in full to the terminal, for the one who built the app.
    in_full: bool,
}

impl LogLayer {
    fn new(
        log: Arc<Mutex<Log>>,
        say: Box<dyn Fn(&str) + Send + Sync>,
        levels: Option<Targets>,
        in_full: bool,
    ) -> Self {
        let all = |level: LevelFilter| levels.clone().unwrap_or(Targets::new().with_default(level));
        Self {
            log,
            say,
            terminal: all(LevelFilter::WARN),
            file: all(LevelFilter::INFO),
            in_full,
        }
    }

    fn outputs(&self, metadata: &Metadata<'_>) -> (bool, bool) {
        let target = metadata.target();
        let own = metadata.is_event()
            && OWN_CRATES.contains(&target.split("::").next().unwrap_or_default());
        let takes = |levels: &Targets| own && levels.would_enable(target, metadata.level());
        (takes(&self.terminal), takes(&self.file))
    }
}

impl<S: Subscriber> Layer<S> for LogLayer {
    fn enabled(&self, metadata: &Metadata<'_>, _: Context<'_, S>) -> bool {
        self.outputs(metadata) != (false, false)
    }

    /// Without this, every event of the libraries would be asked about.
    fn max_level_hint(&self) -> Option<LevelFilter> {
        let hint = |levels: &Targets| Layer::<S>::max_level_hint(levels);
        hint(&self.terminal).max(hint(&self.file))
    }

    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let metadata = event.metadata();
        let (terminal, file) = self.outputs(metadata);
        let mut said = Said {
            by_the_log: metadata.target() == module_path!(),
            by_the_window: metadata.target() == "flectar_mail::ui_message",
            message: String::new(),
            fields: String::new(),
            full: self.in_full.then(String::new),
        };
        event.record(&mut said);
        let place = format!("{}:{}", metadata.target(), metadata.line().unwrap_or(0));
        let line = Line {
            level: *metadata.level(),
            text: format!("{place} {}{}", said.message, said.fields),
            full: said.full.map(|full| format!("{place}{full}")),
            terminal,
            file,
        };
        let terminal = lock(&self.log).write(line, Utc::now());
        (self.say)(&terminal);
    }
}

/// What an event says, as the log may hold it.
struct Said {
    /// Whether the event is one of this file's.
    by_the_log: bool,
    /// Whether `ui_message` tells of a failure, in a text of the app's own.
    by_the_window: bool,
    message: String,
    fields: String,
    /// All of it, for a terminal that may show that.
    full: Option<String>,
}

impl Said {
    fn number(&mut self, field: &Field, value: &dyn fmt::Display) {
        let _ = write!(self.fields, " {field}={value}");
        if let Some(full) = &mut self.full {
            let _ = write!(full, " {field}={value}");
        }
    }

    fn text(&mut self, field: &Field, value: &dyn fmt::Debug, plain: &str) {
        if let Some(full) = &mut self.full {
            let _ = if field.name() == "message" {
                write!(full, " {value:?}")
            } else {
                write!(full, " {field}={value:?}")
            };
        }
        let name = field.name();
        if ERRORS.contains(&name) {
            let _ = write!(self.fields, " {name}=\"{}\"", log_words::known(plain));
        } else if OWN_WORDS.contains(&name) && log_words::is_identifier(plain) {
            let _ = write!(self.fields, " {name}={plain}");
        }
    }
}

impl Visit for Said {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.number(field, &value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.number(field, &value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.number(field, &value);
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.number(field, &value);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.number(field, &value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.number(field, &value);
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        // The start's line names the app's version and the system it is for.
        if self.by_the_log && matches!(field.name(), "version" | "system" | "architecture") {
            self.number(field, &value);
        } else if self.by_the_window && field.name() == "text" {
            self.number(field, &format_args!("{value:?}"));
        } else {
            self.text(field, &value, value);
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() != "message" {
            self.text(field, value, &format!("{value:?}"));
            return;
        }
        self.text(field, value, "");
        self.message = Sentence::of(value);
    }
}

/// An event's sentence, which is the program's own unless values are put into
/// it. Those come one by one, and a sentence without any comes whole. So does
/// a sentence that is one value and nothing else, which no event may have.
#[derive(Default)]
struct Sentence {
    text: String,
    parts: usize,
}

impl Sentence {
    fn of(message: &dyn fmt::Debug) -> String {
        let mut sentence = Self::default();
        let _ = write!(sentence, "{message:?}");
        if sentence.parts == 1 {
            sentence.text
        } else {
            "(a sentence with values, left out)".to_owned()
        }
    }
}

impl fmt::Write for Sentence {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        self.text.push_str(part);
        self.parts += 1;
        Ok(())
    }
}

struct Line {
    level: Level,
    text: String,
    full: Option<String>,
    terminal: bool,
    file: bool,
}

impl Line {
    /// The line at its longest, as the terminal shows it.
    fn shown(&self) -> &str {
        self.full.as_ref().unwrap_or(&self.text)
    }
}

/// A line written not long ago.
struct Recent {
    line: Line,
    written: DateTime<Utc>,
    /// How often it came again since.
    again: u32,
}

/// What was written, and what is still to be said on the terminal. That is
/// returned, to be written once nobody else has to wait for it.
#[derive(Default)]
struct Log {
    files: Option<LogFiles>,
    recent: VecDeque<Recent>,
}

impl Log {
    /// Write `line`, or count it if the same one was written just now.
    /// Returns what the terminal shows of it.
    #[must_use]
    fn write(&mut self, line: Line, now: DateTime<Utc>) -> String {
        let mut terminal = String::new();
        if let Some(at) = self
            .recent
            .iter()
            .position(|recent| recent.line.shown() == line.shown())
        {
            let age = now - self.recent[at].written;
            if age >= TimeDelta::zero() && age < REPEATS {
                self.recent[at].again += 1;
                return terminal;
            }
            self.forget(at, now, &mut terminal);
        }
        if self.recent.len() == REMEMBERED {
            self.forget(0, now, &mut terminal);
        }
        self.put(&line, 0, now, &mut terminal);
        self.recent.push_back(Recent {
            line,
            written: now,
            again: 0,
        });
        terminal
    }

    fn forget(&mut self, at: usize, now: DateTime<Utc>, terminal: &mut String) {
        if let Some(recent) = self.recent.remove(at)
            && recent.again > 0
        {
            self.put(&recent.line, recent.again, now, terminal);
        }
    }

    /// Say how often the lines of the last minute came again. Returns what the
    /// terminal shows of that.
    #[must_use]
    fn write_repeats(&mut self, now: DateTime<Utc>) -> String {
        let mut terminal = String::new();
        while !self.recent.is_empty() {
            self.forget(0, now, &mut terminal);
        }
        terminal
    }

    fn put(&mut self, line: &Line, again: u32, now: DateTime<Utc>, terminal: &mut String) {
        let head = format!(
            "{} {:5} ",
            now.to_rfc3339_opts(SecondsFormat::Millis, true),
            line.level.as_str()
        );
        let tail = if again > 0 {
            format!(" (again, {again} times)\n")
        } else {
            "\n".to_owned()
        };
        if line.terminal {
            for part in [head.as_str(), line.shown(), &tail] {
                terminal.push_str(part);
            }
        }
        if line.file
            && let Some(files) = &mut self.files
        {
            files.write(&format!("{head}{}{tail}", line.text), now);
        }
    }
}

/// The file the log is written to, and the one before it.
struct LogFiles {
    dir: PathBuf,
    open: Option<OpenFile>,
}

struct OpenFile {
    file: File,
    bytes: u64,
    started: DateTime<Utc>,
}

impl LogFiles {
    fn new(dir: PathBuf) -> Self {
        Self { dir, open: None }
    }

    fn write(&mut self, line: &str, now: DateTime<Utc>) {
        // Without a file there is no log, and nothing else is the worse for it.
        let _ = self.try_write(line, now);
    }

    fn try_write(&mut self, line: &str, now: DateTime<Utc>) -> io::Result<()> {
        // Someone may have deleted the file to start afresh.
        if self.open.is_none() || !self.dir.join(FILE).exists() {
            self.open = None;
            self.open = Some(self.open(now)?);
        }
        if self.open.as_ref().is_some_and(|open| {
            open.bytes > 0
                && (open.bytes + line.len() as u64 > FILE_BYTES || now - open.started >= FILE_DAYS)
        }) {
            // Windows renames no file that is open.
            self.open = None;
            fs::rename(self.dir.join(FILE), self.dir.join(OLD_FILE))?;
            self.open = Some(self.open(now)?);
        }
        self.drop_old(now);
        if let Some(open) = &mut self.open {
            open.file.write_all(line.as_bytes())?;
            open.bytes += line.len() as u64;
        }
        Ok(())
    }

    fn open(&self, now: DateTime<Utc>) -> io::Result<OpenFile> {
        make_private_dir(&self.dir)?;
        let path = self.dir.join(FILE);
        let mut options = File::options();
        options.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(&path)?;
        let bytes = file.metadata()?.len();
        Ok(OpenFile {
            file,
            bytes,
            started: first_time(&path).unwrap_or(now),
        })
    }

    /// Delete the old file once nobody wrote to it for long enough.
    fn drop_old(&self, now: DateTime<Utc>) {
        let old = self.dir.join(OLD_FILE);
        if fs::metadata(&old)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|written| now - DateTime::<Utc>::from(written) >= FILE_DAYS)
        {
            let _ = fs::remove_file(old);
        }
    }

    fn paths(&self) -> [PathBuf; 2] {
        [self.dir.join(OLD_FILE), self.dir.join(FILE)]
    }

    fn end(&mut self) -> String {
        let mut text = String::new();
        for path in self.paths() {
            if let Ok(bytes) = fs::read(path) {
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        if text.len() > COPIED_BYTES {
            let cut = text.ceil_char_boundary(text.len() - COPIED_BYTES);
            let line = text[cut..].find('\n').map_or(cut, |end| cut + end + 1);
            text.drain(..line);
        }
        text
    }

    fn bytes(&self) -> u64 {
        self.paths()
            .iter()
            .filter_map(|path| fs::metadata(path).ok())
            .map(|metadata| metadata.len())
            .sum()
    }

    fn delete(&mut self) {
        self.open = None;
        // What a build for trying Outlook on the web wrote down beside them.
        let trial = self.dir.join(flectar_mail_core::OUTLOOK_WEB_TRIAL_FILE);
        for path in self.paths().into_iter().chain([trial]) {
            let _ = fs::remove_file(path);
        }
    }
}

/// When the first line of a log was written.
fn first_time(path: &Path) -> Option<DateTime<Utc>> {
    let mut start = [0; 24];
    io::Read::read_exact(&mut File::open(path).ok()?, &mut start).ok()?;
    let time = DateTime::parse_from_rfc3339(std::str::from_utf8(&start).ok()?).ok()?;
    Some(time.to_utc())
}

/// Make a folder that only the user can look into, where the system has such.
fn make_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    #[cfg(unix)]
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use flectar_mail_core::error::CoreError;

    /// The terminal and the file after `events`.
    pub(crate) fn logged(
        levels: Option<&str>,
        in_full: bool,
        events: impl FnOnce(),
    ) -> (String, String) {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(Mutex::new(log_in(dir.path().join("logs"))));
        let terminal = Arc::new(Mutex::new(String::new()));
        let say = {
            let (log, terminal) = (Arc::clone(&log), Arc::clone(&terminal));
            Box::new(move |text: &str| {
                // A terminal that takes nothing more must hold up nobody else.
                assert!(log.try_lock().is_ok(), "the log is locked meanwhile");
                terminal.lock().unwrap().push_str(text);
            })
        };
        let levels = levels.map(|levels| levels.parse().unwrap());
        let layer = LogLayer::new(Arc::clone(&log), say, levels, in_full);
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), events);
        let mut log = lock(&log);
        let mut terminal = std::mem::take(&mut *terminal.lock().unwrap());
        terminal.push_str(&log.write_repeats(Utc::now()));
        let file = log.files.as_mut().unwrap().end();
        (terminal, file)
    }

    fn log_in(dir: PathBuf) -> Log {
        Log {
            files: Some(LogFiles::new(dir)),
            ..Log::default()
        }
    }

    /// The lines without their time, place and level.
    fn sentences(log: &str) -> Vec<&str> {
        log.lines()
            .map(|line| line.split_once("app_log::tests:").unwrap().1)
            .map(|line| line.split_once(' ').unwrap().1)
            .collect()
    }

    fn line(text: &str) -> Line {
        Line {
            level: Level::WARN,
            text: text.to_owned(),
            full: None,
            terminal: false,
            file: true,
        }
    }

    /// What a phone's system log gets from `events`.
    fn logged_by_system(in_full: bool, events: impl FnOnce()) -> String {
        let lines = Arc::new(Mutex::new(String::new()));
        let say = {
            let lines = Arc::clone(&lines);
            move |line: &str| {
                assert!(!line.is_empty() && !line.contains('\n'), "{line:?}");
                let mut lines = lines.lock().unwrap();
                lines.push_str(line);
                lines.push('\n');
            }
        };
        let layer = system_layer(say, in_full);
        tracing::subscriber::with_default(tracing_subscriber::registry().with(layer), events);
        std::mem::take(&mut *lines.lock().unwrap())
    }

    /// Every way a value can come into an event, with everything that must
    /// stay out of a log people send to others.
    #[test]
    fn nothing_of_the_users_gets_into_the_log() {
        const SECRETS: [&str; 10] = [
            "correct horse",
            "ya29.a0AfH6SMBx",
            "ana.lopez@example.com",
            "Biopsy results",
            "Dear Ana, the test came back",
            "/home/ana/Offer.pdf",
            "https://example.com/unsubscribe?u=9f8e7d",
            "invoice march",
            "mail.lopez.example",
            "482913",
        ];
        let events = || {
            for secret in SECRETS {
                let error = io::Error::other(format!("connect {secret}: timed out"));
                tracing::warn!(%error, reply = secret, reason = ?secret, "failed");
                tracing::warn!(subject = secret, folder = %secret, "failed as well");
                tracing::warn!(kind = secret, provider = %secret, store = ?secret, "named");
                tracing::warn!(version = secret, system = secret, "as at the start");
                tracing::warn!(options = ?Some(secret), list = ?[secret], "listed");
                tracing::warn!(error = &error as &dyn std::error::Error, "as an error");
                tracing::warn!("a sentence about {secret}");
                tracing::warn!("{secret}{secret}");
                tracing::warn!(message = %format_args!("{secret}: {error}"));
            }
        };
        let (terminal, file) = logged(None, false, events);
        let system = logged_by_system(false, events);
        for log in [&terminal, &file, &system] {
            assert!(log.lines().count() > 8);
            assert!(log.contains("timed out"));
            for secret in SECRETS {
                assert!(!log.contains(secret), "{secret} in {log}");
            }
            for part in ["ana", "Ana", "lopez", "invoice", "unsubscribe"] {
                assert!(!log.contains(part), "{part} in {log}");
            }
        }
        // The one who built the app sees all of it, though never in the file.
        let (terminal, file) = logged(None, true, events);
        let system = logged_by_system(true, events);
        for secret in SECRETS {
            assert!(terminal.contains(secret), "{secret}");
            assert!(system.contains(secret), "{secret}");
            assert!(!file.contains(secret), "{secret}");
        }
    }

    #[test]
    fn what_helps_is_written() {
        let (terminal, file) = logged(None, false, || {
            tracing::info!(account_id = 3, idle = true, "receive: connected");
            tracing::warn!(
                account_id = 3,
                kind = %"mark_read",
                error = %"imap error: NO [AUTHENTICATIONFAILED] Invalid credentials for ana",
                "sign-in failed"
            );
            tracing::debug!("nobody asked");
        });
        let failed = "sign-in failed account_id=3 kind=mark_read \
                      error=\"imap, AUTHENTICATIONFAILED, invalid credentials\"";
        assert_eq!(sentences(&terminal), [failed]);
        assert_eq!(
            sentences(&file),
            ["receive: connected account_id=3 idle=true", failed]
        );
        let (time, rest) = file.split_once(' ').unwrap();
        assert!(time.ends_with('Z') && time.len() == 24, "{time}");
        assert!(DateTime::parse_from_rfc3339(time).is_ok());
        assert!(
            rest.starts_with("INFO  flectar_mail::app_log::tests:"),
            "{rest}"
        );
    }

    /// The system's log takes what the app does as well, which only the file
    /// does on computers, and the events of the phones' own crates.
    #[test]
    fn a_phones_log_holds_what_the_file_holds() {
        let log = logged_by_system(false, || {
            tracing::info!(account_id = 3, "receive: connected");
            tracing::warn!(target: "flectar_mail_android::proxy", "a phone's");
            tracing::warn!(target: "flectar_mail_ohos", "another phone's");
            tracing::error!(target: "h2::codec", "a library's");
            tracing::debug!("nobody asked");
        });
        assert_eq!(log.lines().count(), 3, "{log}");
        assert!(log.contains("INFO  flectar_mail::app_log::tests:"), "{log}");
        assert!(log.contains("receive: connected account_id=3"), "{log}");
        assert!(log.contains("WARN  flectar_mail_android::proxy:"), "{log}");
        assert!(log.contains("WARN  flectar_mail_ohos:"), "{log}");
    }

    /// A phone's crate with a subscriber of its own could log everything.
    #[test]
    fn the_phones_log_through_this_file_alone() {
        for phone in ["android", "ohos/mail", "ohos/backend"] {
            let manifest = format!("{}/platform/{phone}/Cargo.toml", env!("CARGO_MANIFEST_DIR"));
            let manifest = fs::read_to_string(manifest).unwrap();
            assert!(manifest.contains("[dependencies]"), "{phone}");
            assert!(!manifest.contains("tracing-subscriber"), "{phone}");
        }
    }

    /// The form's message is gone with the form, so nothing else would tell.
    #[test]
    fn an_account_that_could_not_be_set_up_leaves_a_line() {
        let failed = |error| {
            logged(None, false, || {
                drop(crate::exchange_setup::setup_failed(error))
            })
            .1
        };
        let refused = failed(CoreError::Auth(
            "mail.lopez.example rejected the username ana or its password \
             ([AUTHENTICATIONFAILED] Invalid credentials for ana@example.com)"
                .into(),
        ));
        assert!(
            refused.ends_with(
                "an account could not be set up \
                 error=\"auth, AUTHENTICATIONFAILED, invalid credentials\"\n"
            ),
            "{refused}"
        );
        let closed = failed(CoreError::Imap(
            "Server closed before the IMAP greeting.".into(),
        ));
        assert!(
            closed.ends_with("error=\"imap, closed before the IMAP greeting\"\n"),
            "{closed}"
        );
    }

    /// Where the app's own code logs what the window tells of a failure, with
    /// the text it gives there.
    fn failures_told(dir: &Path, told: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                failures_told(&path, told);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs")
                || path.ends_with("app_log.rs")
                || path.ends_with("ui_message.rs")
            {
                continue;
            }
            let source = fs::read_to_string(&path).unwrap();
            // Its texts for OpenPGP keys are named in the test below.
            assert!(
                !source.contains("log_failure") || path.ends_with("account_mail_preferences.rs"),
                "use `failed` of `UiMessage` in {}, or name the texts in the test",
                path.display()
            );
            for (_, rest) in source
                .match_indices(concat!("UiMessage::", "failed("))
                .map(|(at, call)| source.split_at(at + call.len()))
            {
                let text = rest.trim_start().strip_prefix('"');
                let text = text.and_then(|text| text.split_once('"'));
                let (text, _) = text.unwrap_or_else(|| panic!("no text in {}", path.display()));
                told.push(text.to_owned());
            }
        }
    }

    /// Failures of something a person started, which only the window told.
    #[test]
    fn a_failure_told_in_the_window_leaves_a_line_with_nothing_of_the_users() {
        // The check of the texts takes `UiMessage` itself for one with a fixed text.
        use crate::ui_message::{UiMessage as Told, log_failure};
        let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut told = Vec::new();
        failures_told(&sources, &mut told);
        told.sort();
        told.dedup();
        for text in [
            "Certificate import failed: {}",
            "Could not change the default email app: {}",
            "Could not delete all local data: {}",
            "Could not export allowed senders: {}",
            "Could not export backup: {}",
            "Could not export contacts: {}",
            "Could not export database snapshot: {}",
            "Could not export mail: {}",
            "Could not import allowed senders: {}",
            "Could not import contacts: {}",
            "Could not read the contacts file: {}",
            "Could not save HTML source: {}",
            "Could not save the message: {}",
        ] {
            assert!(told.iter().any(|known| known == text), "{text}");
        }

        let error = "writing /home/ana/Biopsies/Offer.pdf for ana.lopez@example.com: \
                     Permission denied (os error 13)";
        let known = log_words::known("Permission denied (os error 13)");
        let line = |text: &'static str, tell: &dyn Fn()| {
            let (terminal, file) = logged(None, false, tell);
            let words = text.trim_end_matches(": {}").replace("{}", "...");
            let said = format!("told in the window text={words:?} error=\"{known}\"\n");
            for log in [terminal, file] {
                assert!(log.ends_with(&said), "{log}");
                for part in ["ana", "Biopsies", "Offer", "lopez", "home"] {
                    assert!(!log.contains(part), "{part} in {log}");
                }
            }
        };
        for text in told {
            let text: &'static str = text.leak();
            line(text, &|| {
                assert_eq!(Told::failed(text, error), Told::detail(text, error));
            });
        }
        // A value in the middle stays out as well.
        let text = "Could not save {} here";
        line(text, &|| drop(Told::failed(text, error)));
        for text in [
            "Could not import an OpenPGP key",
            "Could not export an OpenPGP key",
        ] {
            line(text, &|| log_failure(text, error));
        }
    }

    #[test]
    fn an_import_that_could_not_start_leaves_a_line() {
        let failed = |code, detail: &str| {
            let (_, file) = logged(None, false, || {
                crate::import_controller::log_not_started(code, detail);
            });
            let said = file.split_once("an import could not start").unwrap().1;
            said.trim_end().to_owned()
        };
        assert_eq!(failed("unknown-format", ""), " kind=unknown-format");
        assert_eq!(
            failed(
                "unreadable",
                "/home/ana/Offer.mbox: Permission denied (os error 13)"
            ),
            format!(
                " kind=unreadable error=\"{}\"",
                log_words::known("Permission denied (os error 13)")
            )
        );
    }

    #[test]
    fn rust_log_sets_the_level_of_the_apps_own_events_only() {
        let events = || {
            tracing::debug!("ours");
            tracing::error!(target: "h2::codec", "a library's");
            tracing::error!(target: "flectar_mail_other", "another crate's");
        };
        let (terminal, file) = logged(Some("trace"), false, events);
        assert_eq!(sentences(&terminal), ["ours"]);
        assert_eq!(sentences(&file), ["ours"]);
        let (terminal, file) = logged(Some("h2=trace,flectar_mail=error"), false, events);
        assert_eq!((terminal.as_str(), file.as_str()), ("", ""));
        assert!(levels_from("").is_none() && levels_from(" ").is_none());
        assert!(levels_from("debug").is_some());
    }

    #[test]
    fn a_line_that_keeps_coming_is_counted() {
        let start = Utc::now();
        let at = |seconds| start + TimeDelta::seconds(seconds);
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path().to_owned());
        // Two lines that take turns count as well as one alone does.
        for second in 0..90 {
            let _ = log.write(line("one"), at(second));
            let _ = log.write(line("two"), at(second));
        }
        let _ = log.write_repeats(at(90));
        let text = log.files.as_mut().unwrap().end();
        let said: Vec<&str> = text
            .lines()
            .map(|line| line.split_once("WARN  ").unwrap().1)
            .collect();
        assert_eq!(
            said,
            [
                "one",
                "two",
                "one (again, 59 times)",
                "one",
                "two (again, 59 times)",
                "two",
                "one (again, 29 times)",
                "two (again, 29 times)",
            ]
        );
    }

    #[test]
    fn the_files_stay_small_and_go_after_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let (file, old) = (dir.path().join(FILE), dir.path().join(OLD_FILE));
        let start = Utc::now();
        let mut log = log_in(dir.path().to_owned());
        let long = "x".repeat(1000);
        for number in 0..1500 {
            let _ = log.write(line(&format!("{number} {long}")), start);
        }
        let size = |path: &Path| fs::metadata(path).unwrap().len();
        assert!(size(&file) <= FILE_BYTES && size(&old) <= FILE_BYTES);
        assert_eq!(
            log.files.as_ref().unwrap().bytes(),
            size(&file) + size(&old)
        );
        let end = log.files.as_mut().unwrap().end();
        assert!(end.len() <= COPIED_BYTES && end.len() > COPIED_BYTES - 2000);
        assert!(end.ends_with(&format!("1499 {long}\n")));
        assert!(end.starts_with("20"), "the copy starts with a whole line");

        // The next start goes on in the same file, and sets it aside in time.
        log.files = Some(LogFiles::new(dir.path().to_owned()));
        let before = size(&file);
        let _ = log.write(line("the next start"), start);
        assert!(size(&file) > before);
        let _ = log.write(line("a week later"), start + FILE_DAYS);
        assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 1);
        assert!(
            fs::read_to_string(&old)
                .unwrap()
                .ends_with("the next start\n")
        );

        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86400);
        let aside = File::options().append(true).open(&old).unwrap();
        aside.set_modified(long_ago).unwrap();
        let _ = log.write(line("today"), Utc::now());
        assert!(!old.exists());

        log.files.as_mut().unwrap().delete();
        assert!(!file.exists());
        let _ = log.write(line("after everything was deleted"), Utc::now());
        assert!(file.exists());
    }

    #[test]
    fn a_file_that_was_deleted_is_begun_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = log_in(dir.path().to_owned());
        let _ = log.write(line("before"), Utc::now());
        fs::remove_file(dir.path().join(FILE)).unwrap();
        let _ = log.write(line("after"), Utc::now());
        let end = log.files.as_mut().unwrap().end();
        assert!(end.contains("after") && !end.contains("before"), "{end}");
    }

    #[test]
    fn a_panic_waits_for_another_threads_line() {
        let dir = tempfile::tempdir().unwrap();
        let log = Mutex::new(log_in(dir.path().to_owned()));
        let (locked, wait) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let _writing = lock(&log);
                locked.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            });
            wait.recv().unwrap();
            panicked(&log, std::panic::Location::caller());
        });
        let end = lock(&log).files.as_mut().unwrap().end();
        assert!(end.contains("panic at src/app_log.rs:"), "{end}");
        // A thread that panics while it writes itself doesn't wait forever.
        let _writing = lock(&log);
        assert!(lock_within(&log, Duration::from_millis(5)).is_none());
    }

    #[test]
    fn the_libraries_events_below_the_level_are_not_asked_about() {
        let hint = |levels: Option<&str>| {
            let levels = levels.map(|levels| levels.parse().unwrap());
            let layer = LogLayer::new(Arc::default(), Box::new(|_| {}), levels, false);
            Layer::<tracing_subscriber::Registry>::max_level_hint(&layer)
        };
        assert_eq!(hint(None), Some(LevelFilter::INFO));
        assert_eq!(hint(Some("flectar_mail=debug")), Some(LevelFilter::DEBUG));
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_reads_the_files() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("state/flectar-mail");
        LogFiles::new(dir.clone())
            .try_write("line\n", Utc::now())
            .unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join(FILE)), 0o600);
    }

    #[test]
    fn a_folder_that_cannot_be_made_disturbs_nothing() {
        let root = tempfile::tempdir().unwrap();
        let taken = root.path().join("taken");
        fs::write(&taken, "a file").unwrap();
        let mut log = log_in(taken.join("logs"));
        let _ = log.write(line("one"), Utc::now());
        assert_eq!(log.files.as_mut().unwrap().end(), "");
        assert_eq!(log.files.as_ref().unwrap().bytes(), 0);
    }

    #[test]
    fn a_panics_place_starts_at_its_crate() {
        let own = env!("CARGO_MANIFEST_DIR");
        for (file, said) in [
            (
                &*format!("{own}/src/sync_controller.rs"),
                "src/sync_controller.rs",
            ),
            (
                &*format!("{own}/crates/flectar-mail-core/src/sync/mod.rs"),
                "flectar-mail-core/src/sync/mod.rs",
            ),
            (&*format!("{own}-old/src/app.rs"), "app.rs"),
            ("src/main.rs", "src/main.rs"),
            (
                "crates/blitz-dom/src/node/mod.rs",
                "blitz-dom/src/node/mod.rs",
            ),
            (
                "/home/ana/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/url-2.5.8/src/lib.rs",
                "url-2.5.8/src/lib.rs",
            ),
            (
                "C:\\Users\\Ana\\.cargo\\registry\\src\\index.crates.io-1949\\url-2.5.8\\src\\lib.rs",
                "url-2.5.8/src/lib.rs",
            ),
            (
                "/home/ana/.cargo/git/checkouts/slint-1a2b/3c4d/internal/core/lib.rs",
                "internal/core/lib.rs",
            ),
            (
                "/rustc/0123abcd/library/core/src/option.rs",
                "core/src/option.rs",
            ),
            (
                "/home/ana/src/mail/target/release/build/x/out/app.rs",
                "app.rs",
            ),
            ("D:\\ana\\app.rs", "app.rs"),
        ] {
            assert_eq!(in_crate(file), said, "{file}");
        }
    }
}
