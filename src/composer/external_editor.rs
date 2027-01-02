//! Edit a message's text in an external desktop editor.
//!
//! The composer writes the message as plain text, with the original a reply
//! or forward carries as quoted lines, to a file in a private folder and runs
//! the command from Settings on it. Until Done the message can't be changed
//! here, and each save there replaces its text as an edit that undo takes back.

#[cfg(desktop)]
mod left;

use super::*;
use crate::ExternalEditor;
#[cfg(desktop)]
use crate::shortcuts::{self, Press};
#[cfg(desktop)]
use std::ffi::OsString;
#[cfg(desktop)]
use std::path::Path;
#[cfg(desktop)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(desktop)]
use std::time::SystemTime;

/// Unique identifier for each external-editor launch, so background tasks can
/// route updates back to the right `ComposeSession` across window pop-outs.
#[cfg(desktop)]
static NEXT_EDIT_ID: AtomicU64 = AtomicU64::new(1);

/// How often the running editor's temporary file is checked for saves.
#[cfg(desktop)]
const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// Each edit has a folder of its own below the temporary files, which also
/// takes what the editor puts beside the message and goes as a whole.
#[cfg(desktop)]
const EDIT_FOLDER_PREFIX: &str = "message-in-editor-";
#[cfg(desktop)]
const FILE_NAME: &str = "message.eml";

#[cfg(desktop)]
thread_local! {
    /// When the app started. What is left from before is looked at once.
    static STARTED: Cell<Option<SystemTime>> = const { Cell::new(None) };
}

/// How long Settings waits after the last keystroke in the external editor
/// command field before writing it to disk.
#[cfg(desktop)]
const SAVE_DEBOUNCE: Duration = Duration::from_millis(200);

/// An external editor currently open for one composer session. Dropping it
/// stops watching the file and removes its folder.
#[cfg(desktop)]
pub(super) struct Active {
    id: u64,
    file: PathBuf,
    abort: tokio::task::AbortHandle,
    /// The last text written to or read from `file`, to tell whether it
    /// changed since.
    last_text: String,
    /// The editor saved something.
    has_saved: bool,
    /// The note beside the folder says so. It waits until the message is
    /// kept with that text, as the file has it until then.
    is_noted: bool,
    /// The folder stays for the next start.
    is_left: bool,
    account_id: i64,
    folder: tempfile::TempDir,
}

#[cfg(desktop)]
impl Active {
    fn note(&mut self) {
        left::Taken::open(self.account_id, &self.last_text).note(self.folder.path());
        self.is_noted = true;
    }

    /// Leaves the file for the next start, which has more than the app could
    /// read.
    fn leave_to_next_start(mut self) {
        self.note();
        self.folder.disable_cleanup(true);
        self.is_left = true;
    }
}

#[cfg(desktop)]
impl Drop for Active {
    fn drop(&mut self) {
        self.abort.abort();
        // An editor may make the folder again to save once more.
        if !self.is_left {
            left::Taken::closed(self.account_id, &self.last_text).note(self.folder.path());
        }
    }
}

/// The mail store opened: what editors saved after the app let go of it goes
/// to Drafts, which is told as for the messages that a crash left.
pub(crate) fn take_what_is_left(app: &AppWindow) {
    #[cfg(desktop)]
    with_composers(|composers| {
        let (Some(core), Some(start)) = (composers.core(), STARTED.take()) else {
            return;
        };
        let app = app.as_weak();
        let temp_dir = composers.temp_dir.clone();
        composers.runtime.spawn(async move {
            if !left::take(&core, temp_dir, start).await {
                return;
            }
            if let Err(error) = core.file_core().note_came_back().await {
                tracing::warn!(%error, "could not note that messages came back");
            }
            let _ = app.upgrade_in_event_loop(|app| tell_what_came_back(&app));
        });
    });
    #[cfg(mobile)]
    let _ = app;
}

/// Connects the external-editor preference in Settings and reports whether
/// this platform supports it.
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<ExternalEditor>();
    ui.set_available(is_available());
    answer_keys(&ui, &app.as_weak());

    #[cfg(desktop)]
    {
        STARTED.set(Some(SystemTime::now()));

        let pending = Rc::new(RefCell::new(None::<String>));
        // A command is there that wasn't before.
        let is_new = Rc::new(Cell::new(false));
        let debounce = Rc::new(Timer::default());

        let persist = {
            let weak = app.as_weak();
            let state = Rc::clone(state);
            let runtime = runtime.clone();
            let pending = Rc::clone(&pending);
            let is_new = Rc::clone(&is_new);
            Rc::new(move || {
                let Some(raw) = pending.borrow_mut().take() else {
                    return;
                };
                let trimmed = raw.trim().to_owned();
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let Some(core) = state.borrow().core.clone() else {
                    return;
                };
                if let Err(error) = runtime.block_on(core.set_external_editor(&trimmed)) {
                    crate::undo::warn(
                        &app,
                        UiMessage::detail(
                            "Could not save the external editor preference: {}",
                            error,
                        ),
                    );
                } else if is_new.take() {
                    tell_whose_key_it_is(&app);
                }
            })
        };

        let weak_for_edit = app.as_weak();
        let pending_for_edit = Rc::clone(&pending);
        let debounce_for_edit = Rc::clone(&debounce);
        let persist_for_edit = Rc::clone(&persist);
        ui.on_set_command(move |command| {
            let raw: String = command.into();
            if let Some(app) = weak_for_edit.upgrade() {
                let was_ready = is_ready(&app);
                apply(&app, &raw);
                is_new.set(is_ready(&app) && (is_new.get() || !was_ready));
            }
            *pending_for_edit.borrow_mut() = Some(raw);
            let persist = Rc::clone(&persist_for_edit);
            debounce_for_edit.start(slint::TimerMode::SingleShot, SAVE_DEBOUNCE, move || {
                persist()
            });
        });

        let debounce_for_flush = Rc::clone(&debounce);
        let persist_for_flush = Rc::clone(&persist);
        ui.on_flush(move || {
            debounce_for_flush.stop();
            persist_for_flush();
        });
    }

    #[cfg(mobile)]
    {
        let _ = (state, runtime);
        ui.on_set_command(|_| {});
        ui.on_flush(|| {});
    }
}

fn is_available() -> bool {
    can_start_programs(
        crate::exchange_setup::in_flatpak() || in_snap(std::env::var_os("SNAP_NAME")),
    )
}

/// Whether the app runs as our snap. Programs that another snap starts get
/// that one's name.
fn in_snap(name: Option<std::ffi::OsString>) -> bool {
    cfg!(linux_desktop) && name.is_some_and(|name| name == "flectar-mail")
}

/// Whether the app can start the person's own programs, which the sandboxes of
/// the Flatpak and the snap keep away.
fn can_start_programs(in_sandbox: bool) -> bool {
    cfg!(desktop) && !in_sandbox
}

fn is_ready(app: &AppWindow) -> bool {
    let command = app.global::<ExternalEditor>().get_command();
    is_available() && !command.trim().is_empty()
}

/// The menu item and the key show in every composer once a command is set.
fn offer(app: &AppWindow) {
    let is_ready = is_ready(app);
    app.global::<ExternalEditor>().set_ready(is_ready);
    crate::shortcuts::offer_external_editor(is_ready);
    with_composers(|composers| {
        for session in composers.sessions.borrow().iter() {
            if let Some(host) = session.host() {
                host.global::<ExternalEditor>().set_ready(is_ready);
            }
        }
    });
}

/// The editor's key is free while there is no command, so another action may
/// have it by now.
#[cfg(desktop)]
fn tell_whose_key_it_is(app: &AppWindow) {
    if let Some((action, keys)) = shortcuts::has_the_editors_key() {
        crate::undo::warn(
            app,
            UiMessage::arguments(
                "{} is already a shortcut for {}.",
                app.global::<KeyboardKeys>().invoke_text(keys),
                app.global::<Shortcuts>().invoke_title(action.into()),
            ),
        );
    }
}

/// Applies the saved external editor command to the main window's Settings.
pub(crate) fn apply(app: &AppWindow, command: &str) {
    app.global::<ExternalEditor>().set_command(command.into());
    offer(app);
}

/// Answers whether a key pressed in a composer window invokes the external
/// editor.
pub(crate) fn answer_keys(ui: &ExternalEditor<'_>, app: &slint::Weak<AppWindow>) {
    ui.set_ready(app.upgrade().is_some_and(|app| is_ready(&app)));
    #[cfg(desktop)]
    {
        let app = app.clone();
        ui.on_has_key(move |text, control, alt, shift, meta| {
            let Some(app) = app.upgrade() else {
                return false;
            };
            let press = Press {
                text: text.into(),
                control,
                alt,
                shift,
                meta,
            };
            let single_keys = app.global::<Shortcuts>().get_single_keys();
            shortcuts::runs(&press, "external-editor", single_keys)
        });
    }
    #[cfg(mobile)]
    {
        let _ = app;
        ui.on_has_key(|_, _, _, _, _| false);
    }
}

/// Splits a command template into program and arguments without invoking a
/// shell. Supports double quotes, and outside Windows, where paths have them,
/// single quotes and backslash escapes. A `~/` at the start of one is the home
/// folder. Puts `file` where `%f` stands, or at the end without one.
#[cfg(any(desktop, test))]
pub(crate) fn parse_command(
    template: &str,
    file: &Path,
) -> Result<(OsString, Vec<OsString>), &'static str> {
    let tokens = split_command_tokens(template, cfg!(windows))?;
    if tokens.is_empty() {
        return Err("empty");
    }
    let mut substituted = false;
    let file_lossy = file.to_string_lossy();
    let mut args = Vec::with_capacity(tokens.len() + 1);
    for token in &tokens {
        if token == "%f" {
            args.push(file.as_os_str().to_os_string());
            substituted = true;
        } else if token.contains("%f") {
            // If `%f` is embedded inside a multi-word sub-command string (such as
            // `xfce4-terminal -e "vim %f"`) and the file path contains whitespace,
            // quote the path so the sub-command parser keeps it as one argument.
            let replacement = if token.contains(char::is_whitespace)
                && file_lossy.contains(char::is_whitespace)
            {
                if cfg!(windows) {
                    format!("\"{}\"", file_lossy.replace('"', "\\\""))
                } else {
                    format!("'{}'", file_lossy.replace('\'', "'\\''"))
                }
            } else {
                file_lossy.to_string()
            };
            args.push(in_home(&token.replace("%f", &replacement)));
            substituted = true;
        } else {
            args.push(in_home(token));
        }
    }
    if !substituted {
        args.push(file.as_os_str().to_os_string());
    }
    let program = args.remove(0);
    Ok((program, args))
}

/// `token` with a `~` at its start as the person's home folder, as a shell
/// puts it.
#[cfg(any(desktop, test))]
fn in_home(token: &str) -> OsString {
    token
        .strip_prefix("~/")
        .and_then(|rest| Some(std::env::home_dir()?.join(rest).into_os_string()))
        .unwrap_or_else(|| OsString::from(token))
}

#[cfg(any(desktop, test))]
fn split_command_tokens(input: &str, windows: bool) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\'
                    && let Some(&next) = chars.peek()
                    && (next == '"' || next == '\\')
                {
                    current.push(chars.next().unwrap());
                } else {
                    current.push(ch);
                }
            }
            None => {
                if ch.is_whitespace() {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if ch == '"' || (ch == '\'' && !windows) {
                    quote = Some(ch);
                    in_token = true;
                } else if !windows && ch == '\\' {
                    in_token = true;
                    if let Some(next) = chars.next() {
                        current.push(next);
                    } else {
                        current.push('\\');
                    }
                } else {
                    current.push(ch);
                    in_token = true;
                }
            }
            Some(_) => unreachable!(),
        }
    }

    if quote.is_some() {
        return Err("unclosed_quote");
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// The command script that `program` names, as `code` does `code.cmd`, unless
/// there is a program of that name. Windows itself looks for `.exe` only.
#[cfg(any(windows, test))]
fn command_script(program: &Path, folders: &[PathBuf]) -> Option<PathBuf> {
    if program.extension().is_some() {
        return None;
    }
    // A program with a path stays at that place.
    let has_folder = program.components().nth(1).is_some();
    let own = [PathBuf::new()];
    let folders = if has_folder { &own[..] } else { folders };
    for folder in folders {
        let named = |extension| folder.join(program).with_extension(extension);
        if named("exe").is_file() {
            return None;
        }
        if let Some(script) = ["cmd", "bat"].map(named).into_iter().find(|s| s.is_file()) {
            return Some(script);
        }
    }
    None
}

/// Where other programs find `file`, which Windows keeps in the private
/// folder of the Microsoft Store package `family`.
#[cfg(any(windows, test))]
fn outside_package(file: &Path, local_app_data: &Path, family: &str) -> Option<PathBuf> {
    let rest = file.strip_prefix(local_app_data).ok()?;
    Some(
        local_app_data
            .join("Packages")
            .join(family)
            .join("LocalCache")
            .join("Local")
            .join(rest),
    )
}

/// The path of `file` as the editor gets it.
#[cfg(desktop)]
fn path_for_editor(file: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(family) = crate::platform::windows_install::package_family_name()
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
        && let Some(path) = outside_package(file, Path::new(&local), &family)
        && path.is_file()
    {
        return path;
    }
    file.to_path_buf()
}

#[cfg(desktop)]
fn editor_command(program: &std::ffi::OsStr) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let folders: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        if let Some(script) = command_script(Path::new(program), &folders) {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut command = tokio::process::Command::new(script);
            // Or the script's empty console stays open beside the editor.
            command.creation_flags(CREATE_NO_WINDOW);
            return command;
        }
    }
    tokio::process::Command::new(program)
}

/// Formats composer text for the temporary file with a POSIX trailing newline
/// so terminal editors such as Vim don't warn about missing end-of-line.
#[cfg(any(desktop, test))]
pub(crate) fn to_editor_file(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("{text}\n")
    }
}

/// Normalizes line endings read back from an external editor and removes the
/// single trailing POSIX newline added by [`to_editor_file`] or the editor.
#[cfg(any(desktop, test))]
pub(crate) fn from_editor_file(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .strip_suffix('\n')
        .unwrap_or(&normalized)
        .to_owned()
}

/// Builds the initial plain text to hand to the external editor from the
/// current document body and any collapsed reply/forward quote.
#[cfg(any(desktop, test))]
fn compose_initial_text(body_plain: &str, quote_plain: Option<&str>) -> String {
    match quote_plain {
        Some(quote) => {
            let written = body_plain.trim_end_matches('\n');
            format!("{written}\n\n{quote}")
        }
        None => body_plain.to_owned(),
    }
}

/// What the editor left in the message's file.
#[cfg(any(desktop, test))]
#[derive(Debug, PartialEq, Eq)]
enum Saved {
    Text(String),
    Unreadable,
    Gone,
}

#[cfg(any(desktop, test))]
fn read_saved(file: &Path) -> Saved {
    match std::fs::read(file) {
        Ok(bytes) => decode(&bytes).map_or(Saved::Unreadable, |text| {
            Saved::Text(from_editor_file(&text))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved::Gone,
        Err(_) => Saved::Unreadable,
    }
}

/// The text in `bytes`, as UTF-8 or as UTF-16 that starts with its byte order
/// mark. UTF-16 without the mark can pass for UTF-8 full of NULs.
#[cfg(any(desktop, test))]
fn decode(bytes: &[u8]) -> Option<String> {
    let utf16 = |bytes: &[u8], to_unit: fn([u8; 2]) -> u16| {
        let (units, rest) = bytes.as_chunks::<2>();
        if !rest.is_empty() {
            return None;
        }
        char::decode_utf16(units.iter().map(|pair| to_unit(*pair)))
            .collect::<Result<String, _>>()
            .ok()
    };
    if let Some(rest) = bytes.strip_prefix(b"\xff\xfe") {
        return utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xfe\xff") {
        return utf16(rest, u16::from_be_bytes);
    }
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).ok()?;
    (!text.contains('\0')).then(|| text.to_owned())
}

#[cfg(desktop)]
async fn read_saved_soon(file: &Path) -> Saved {
    let file = file.to_path_buf();
    tokio::task::spawn_blocking(move || read_saved(&file))
        .await
        .unwrap_or(Saved::Unreadable)
}

#[cfg(desktop)]
type FileStamp = Option<(Option<SystemTime>, u64)>;

#[cfg(desktop)]
fn file_stamp(path: &Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

/// Runs `then` on the message that edit `edit_id` belongs to, if it's still
/// open.
#[cfg(desktop)]
fn tell(edit_id: u64, then: impl FnOnce(&Rc<ComposeSession>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(session) = session_for_edit(edit_id) {
            then(&session);
        }
    });
}

/// Takes each save over into the message, until the editor closes after one
/// or the person says they're done. Many commands only hand the file to an
/// editor that runs already and end at once, others take a while for that.
/// So a command that ended with nothing saved doesn't mean the editor closed.
#[cfg(desktop)]
async fn watch(
    mut editor: tokio::process::Child,
    file: PathBuf,
    edit_id: u64,
    mut stamp: FileStamp,
    mut known: String,
) {
    let mut runs = true;
    let mut has_saved = false;
    // An editor may be caught between emptying the file and writing it, so
    // an empty or unreadable one counts once it is the same a moment later.
    let mut doubtful = false;
    loop {
        let ended = tokio::select! {
            ended = editor.wait(), if runs => Some(ended.is_ok_and(|status| status.success())),
            () = tokio::time::sleep(POLL_INTERVAL) => None,
        };
        let now = file_stamp(&file);
        if let Some(succeeded) = ended {
            runs = false;
            let text = match read_saved_soon(&file).await {
                Saved::Unreadable => {
                    (stamp, doubtful) = (now, false);
                    tell(edit_id, |session| session.show_unreadable_save(true));
                    continue;
                }
                // The message has an earlier save, which is told.
                Saved::Gone => has_saved.then(String::new),
                Saved::Text(text) => (text != known).then_some(text),
            };
            if succeeded && !has_saved && text.is_none() {
                continue;
            }
            let succeeded = succeeded || has_saved;
            tell(edit_id, move |session| {
                session.external_editor_closed(text, succeeded);
            });
            return;
        }
        if now == stamp && !doubtful {
            continue;
        }
        let is_same = now == stamp;
        stamp = now;
        match read_saved_soon(&file).await {
            Saved::Text(text) if text == known => {
                doubtful = false;
                tell(edit_id, |session| session.show_unreadable_save(false));
            }
            Saved::Text(text) if !text.is_empty() || (doubtful && is_same) => {
                doubtful = false;
                has_saved = true;
                known.clone_from(&text);
                tell(edit_id, move |session| session.take_external_save(text));
            }
            Saved::Unreadable if doubtful && is_same => {
                doubtful = false;
                tell(edit_id, |session| session.show_unreadable_save(true));
            }
            Saved::Gone => doubtful = false,
            Saved::Text(_) | Saved::Unreadable => doubtful = true,
        }
    }
}

/// Runs `command` on `file`, or says in the message why it can't.
#[cfg(desktop)]
fn start_editor(
    composers: &Composers,
    host: &HostRef,
    command: &str,
    file: &Path,
) -> Option<(tokio::process::Child, FileStamp)> {
    let Ok((program, args)) = parse_command(command, &path_for_editor(file)) else {
        host.ui().set_notice(
            UiMessage::plain("The external editor command has an unclosed quote."),
            true,
        );
        return None;
    };
    // From before the editor starts, which may save at once.
    let stamp = file_stamp(file);
    let _runtime_guard = composers.runtime.enter();
    let editor = match editor_command(&program)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(editor) => editor,
        Err(error) => {
            host.ui().set_notice(
                UiMessage::detail("Could not start the external editor: {}", error),
                true,
            );
            return None;
        }
    };
    Some((editor, stamp))
}

#[cfg(desktop)]
fn session_for_edit(edit_id: u64) -> Option<Rc<ComposeSession>> {
    with_composers(|composers| {
        composers
            .sessions
            .borrow()
            .iter()
            .find(|session| session.has_external_editor(edit_id))
            .cloned()
    })
    .flatten()
}

impl ComposeSession {
    #[cfg(desktop)]
    fn has_external_editor(&self, edit_id: u64) -> bool {
        self.external_editor
            .borrow()
            .as_ref()
            .is_some_and(|active| active.id == edit_id)
    }

    /// Launches the configured external editor with the message's plain text
    /// and any collapsed reply/forward quote.
    #[cfg(desktop)]
    pub(super) fn open_external_editor(self: &Rc<Self>) {
        if self.disposed.get()
            || self.send_action.get().is_some()
            || self.signature_target.borrow().is_some()
        {
            return;
        }
        // The account's signature would come too late for the file.
        if self.preferences_loading.get() {
            self.external_editor_waits.set(true);
            return;
        }
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        if self.lacks_text() {
            host.ui().set_notice(
                UiMessage::plain("The original message is still loading."),
                false,
            );
            return;
        }

        let command: String = composers
            .app
            .upgrade()
            .map(|app| app.global::<ExternalEditor>().get_command().into())
            .unwrap_or_default();
        if !is_available() || command.trim().is_empty() {
            return;
        }

        if self.external_editor.borrow().is_some() {
            self.open_external_editor_again(&composers, &host, &command);
            return;
        }

        let initial_text = {
            let document = self.document.borrow();
            // As the message becomes plain text, without what stands for pictures.
            let body = document.plain_text_in(0..document.text().len());
            let quote = self.quote.borrow();
            compose_initial_text(
                &crate::rich_compose::with_plain_text_quotes(&body),
                quote.as_ref().map(|quote| quote.plain.as_str()),
            )
        };
        let made = std::fs::create_dir_all(&composers.temp_dir)
            .and_then(|()| {
                tempfile::Builder::new()
                    .prefix(EDIT_FOLDER_PREFIX)
                    .tempdir_in(&composers.temp_dir)
            })
            .and_then(|folder| {
                let file = folder.path().join(FILE_NAME);
                std::fs::write(&file, to_editor_file(&initial_text))?;
                Ok((folder, file))
            });
        let (folder, file) = match made {
            Ok(made) => made,
            Err(error) => {
                host.ui().set_notice(
                    UiMessage::detail(
                        "Could not create a temporary file for the external editor: {}",
                        error,
                    ),
                    true,
                );
                return;
            }
        };

        let Some((editor, stamp)) = start_editor(&composers, &host, &command, &file) else {
            return;
        };

        let id = NEXT_EDIT_ID.fetch_add(1, Ordering::Relaxed);
        host.ui().set_notice(UiMessage::EMPTY, false);
        host.ui().set_external_editor_unreadable(false);
        host.ui().set_external_editor_open(true);
        let task =
            composers
                .runtime
                .spawn(watch(editor, file.clone(), id, stamp, initial_text.clone()));
        let mut active = Active {
            id,
            file,
            abort: task.abort_handle(),
            last_text: initial_text,
            has_saved: false,
            is_noted: false,
            is_left: false,
            account_id: i64::from(host.ui().get_account_id()),
            folder,
        };
        active.note();
        *self.external_editor.borrow_mut() = Some(active);
    }

    /// Opens the same file again, which can't be read as it was saved. The
    /// editor may be closed.
    #[cfg(desktop)]
    fn open_external_editor_again(&self, composers: &Composers, host: &HostRef, command: &str) {
        let mut active = self.external_editor.borrow_mut();
        let Some(active) = active
            .as_mut()
            .filter(|_| host.ui().get_external_editor_unreadable())
        else {
            return;
        };
        let Some((editor, stamp)) = start_editor(composers, host, command, &active.file) else {
            return;
        };
        active.abort.abort();
        active.id = NEXT_EDIT_ID.fetch_add(1, Ordering::Relaxed);
        active.abort = composers
            .runtime
            .spawn(watch(
                editor,
                active.file.clone(),
                active.id,
                stamp,
                active.last_text.clone(),
            ))
            .abort_handle();
    }

    /// The account's preferences are here, or couldn't be read.
    pub(super) fn open_waiting_external_editor(self: &Rc<Self>) {
        if self.external_editor_waits.take() {
            self.open_external_editor();
        }
    }

    #[cfg(mobile)]
    pub(super) fn open_external_editor(self: &Rc<Self>) {}

    /// Whether the text belongs to an external editor for now, whose next save
    /// replaces all of it.
    #[cfg(desktop)]
    pub(crate) fn is_edited_outside(&self) -> bool {
        self.external_editor.borrow().is_some() && !self.takes_external_save.get()
    }

    #[cfg(mobile)]
    pub(crate) fn is_edited_outside(&self) -> bool {
        false
    }

    /// Done with the external editor: reads the file once more and gives the
    /// message free. A file that can't be read stays, as does the editor.
    #[cfg(desktop)]
    pub(super) fn finish_external_editor(self: &Rc<Self>) {
        let text = match self.external_editor.borrow().as_ref() {
            None => return,
            Some(active) => match read_saved(&active.file) {
                Saved::Unreadable => None,
                Saved::Gone => Some(Some(String::new())),
                Saved::Text(text) => Some((text != active.last_text).then_some(text)),
            },
        };
        match text {
            Some(text) => self.external_editor_closed(text, true),
            None => self.show_unreadable_save(true),
        }
    }

    #[cfg(mobile)]
    pub(super) fn finish_external_editor(self: &Rc<Self>) {}

    /// The message is kept as it is now, with what the editor saved.
    #[cfg(desktop)]
    pub(super) fn note_external_save(&self) {
        if let Some(active) = self.external_editor.borrow_mut().as_mut()
            && !active.is_noted
        {
            active.note();
        }
    }

    /// The app ends. A file that can't be read stays for the next start.
    pub(super) fn leave_file_to_next_start(&self) {
        #[cfg(desktop)]
        if let Some(active) = self.external_editor.borrow_mut().take() {
            active.leave_to_next_start();
        }
    }

    /// Closing the message while an external editor has it: what was saved
    /// there goes to Drafts, as the editor may be open with it. False when
    /// nothing was, so that closing asks.
    #[cfg(desktop)]
    pub(super) fn close_external_editor(self: &Rc<Self>) -> bool {
        let has_saved = self
            .external_editor
            .borrow()
            .as_ref()
            .is_some_and(|active| {
                active.has_saved
                    || match read_saved(&active.file) {
                        Saved::Text(text) => !text.is_empty() && text != active.last_text,
                        Saved::Unreadable => true,
                        Saved::Gone => false,
                    }
            });
        if !has_saved {
            return false;
        }
        self.save_to_drafts();
        if self.disposed.get()
            && let Some(app) = self
                .composers()
                .and_then(|composers| composers.app.upgrade())
        {
            crate::undo::warn(&app, mailto_links::saved_previous_notice());
        }
        true
    }

    #[cfg(mobile)]
    pub(super) fn close_external_editor(self: &Rc<Self>) -> bool {
        false
    }

    /// Gives the message free as it is, and removes the editor's file.
    #[cfg(desktop)]
    pub(super) fn leave_external_editor(&self) {
        let left = self.external_editor.borrow_mut().take();
        if left.is_none() {
            return;
        }
        if let Some(host) = self.host() {
            let ui = host.ui();
            ui.set_external_editor_open(false);
            ui.set_external_editor_unreadable(false);
            ui.set_external_editor_focus(ui.get_external_editor_focus().wrapping_add(1));
        }
    }

    #[cfg(mobile)]
    pub(super) fn leave_external_editor(&self) {}

    #[cfg(desktop)]
    fn show_unreadable_save(&self, unreadable: bool) {
        if let Some(host) = self.host() {
            host.ui().set_external_editor_unreadable(unreadable);
        }
    }

    /// A full disk leaves an empty file, as may an editor that puts a new one
    /// in its place. The next save with a text ends it.
    #[cfg(desktop)]
    fn show_empty_save(&self, empty: bool) {
        let Some(host) = self.host() else {
            return;
        };
        let ui = host.ui();
        let notice = UiMessage::plain(
            "The file in your editor is empty or gone, so the message keeps the text it had.",
        );
        if empty {
            ui.set_notice(notice, true);
        } else if ui.get_message().key == notice.key() {
            ui.set_notice(UiMessage::EMPTY, false);
        }
    }

    /// A save in the editor, which goes on.
    #[cfg(desktop)]
    fn take_external_save(self: &Rc<Self>, text: String) {
        self.show_unreadable_save(false);
        self.show_empty_save(text.is_empty());
        if text.is_empty() {
            return;
        }
        if let Some(active) = self.external_editor.borrow_mut().as_mut() {
            active.last_text.clone_from(&text);
            active.has_saved = true;
            active.is_noted = false;
        }
        self.takes_external_save.set(true);
        self.apply_external_editor_text(text);
        self.takes_external_save.set(false);
    }

    /// The editor closed, or the person is done with it. `text` is what it
    /// saved since the last look.
    #[cfg(desktop)]
    fn external_editor_closed(self: &Rc<Self>, text: Option<String>, succeeded: bool) {
        if self.disposed.get() {
            return;
        }
        let is_changed = text.is_some();
        let is_empty = text.as_ref().is_some_and(String::is_empty);
        let text = text.filter(|text| !text.is_empty());
        if let Some(text) = &text
            && let Some(active) = self.external_editor.borrow_mut().as_mut()
        {
            active.last_text.clone_from(text);
        }
        self.leave_external_editor();
        if let Some(text) = text {
            self.apply_external_editor_text(text);
            // The editor's file is gone.
            self.keep_now(kept::Upload::No);
        }
        if is_changed {
            self.show_empty_save(is_empty);
        }
        if !succeeded
            && !is_changed
            && let Some(host) = self.host()
        {
            host.ui().set_notice(
                UiMessage::plain("The external editor exited with an error."),
                true,
            );
        }
    }

    /// Switches to plain text, inlines any collapsed quote, and replaces the
    /// composer document with `text` as an undoable edit.
    #[cfg(desktop)]
    fn apply_external_editor_text(self: &Rc<Self>, text: String) {
        if !self.plain_text.get() {
            self.set_plain_text(true);
        }
        if self.quote.borrow().is_some() {
            self.edit_quote();
        }
        self.edit_outside_field(|document| {
            let end = document.text().len();
            document.replace_unformatted(0..end, &text, 0)
        });
        self.message_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn parse_command_appends_file_when_placeholder_is_omitted() {
        let file = Path::new("/tmp/flectar-mail-1.eml");
        let (program, args) = parse_command("alacritty -e vim", file).unwrap();
        assert_eq!(program, OsString::from("alacritty"));
        assert_eq!(
            args,
            vec![
                OsString::from("-e"),
                OsString::from("vim"),
                OsString::from("/tmp/flectar-mail-1.eml"),
            ]
        );
    }

    #[test]
    fn parse_command_substitutes_placeholder_and_preserves_quotes() {
        let file = Path::new("/tmp/my draft.eml");
        let (program, args) =
            parse_command(r#""/opt/My Terminal/term" -e nvim "+set ft=mail" %f"#, file).unwrap();
        assert_eq!(program, OsString::from("/opt/My Terminal/term"));
        assert_eq!(
            args,
            vec![
                OsString::from("-e"),
                OsString::from("nvim"),
                OsString::from("+set ft=mail"),
                OsString::from("/tmp/my draft.eml"),
            ]
        );
    }

    #[test]
    fn parse_command_substitutes_embedded_placeholder() {
        let file = Path::new("/tmp/draft.eml");
        let (program, args) = parse_command("editor --file=%f --wait", file).unwrap();
        assert_eq!(program, OsString::from("editor"));
        assert_eq!(
            args,
            vec![
                OsString::from("--file=/tmp/draft.eml"),
                OsString::from("--wait"),
            ]
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn a_command_names_the_file_twice_and_the_home_folder() {
        let file = Path::new("/tmp/draft.eml");
        let home = std::env::home_dir().unwrap();
        let (program, args) =
            parse_command("~/bin/edit %f ~/notes ~/old%f a~/b --copy=%f", file).unwrap();
        assert_eq!(program, home.join("bin/edit"));
        assert_eq!(
            args,
            [
                "/tmp/draft.eml".into(),
                home.join("notes").into_os_string(),
                home.join("old/tmp/draft.eml").into_os_string(),
                "a~/b".into(),
                "--copy=/tmp/draft.eml".into(),
            ]
        );
        let (program, args) = parse_command("/opt/edit-%f", file).unwrap();
        assert_eq!(program, "/opt/edit-/tmp/draft.eml");
        assert!(args.is_empty());
    }

    #[test]
    fn parse_command_rejects_empty_and_unclosed_quotes() {
        let file = Path::new("/tmp/draft.eml");
        assert_eq!(parse_command("   ", file), Err("empty"));
        assert_eq!(parse_command("vim \"unclosed", file), Err("unclosed_quote"));
        assert_eq!(
            split_command_tokens("vim 'unclosed", false),
            Err("unclosed_quote")
        );
    }

    #[test]
    fn sandboxes_and_phones_have_no_external_editor() {
        assert!(!can_start_programs(true));
        assert_eq!(can_start_programs(false), cfg!(desktop));
        assert_eq!(in_snap(Some("flectar-mail".into())), cfg!(linux_desktop));
        // The app itself, started by a program from a snap.
        assert!(!in_snap(Some("other".into())));
        assert!(!in_snap(None));
    }

    #[test]
    fn a_single_quote_belongs_to_a_path_on_windows() {
        assert_eq!(
            split_command_tokens(r"C:\Users\O'Neil\editor.exe --wait", true).unwrap(),
            [r"C:\Users\O'Neil\editor.exe", "--wait"]
        );
    }

    #[test]
    fn a_name_without_a_program_finds_its_command_script() {
        let dir = tempfile::tempdir().unwrap();
        let folders = ["first", "second"].map(|name| dir.path().join(name));
        for folder in &folders {
            std::fs::create_dir(folder).unwrap();
        }
        let script = folders[1].join("code.cmd");
        std::fs::write(&script, "").unwrap();
        let find = |program: &Path| command_script(program, &folders);
        assert_eq!(find(Path::new("code")).as_ref(), Some(&script));
        assert_eq!(find(&folders[1].join("code")).as_ref(), Some(&script));
        assert_eq!(find(&folders[0].join("code")), None);
        assert_eq!(find(Path::new("code.cmd")), None);
        // A program comes first.
        std::fs::write(folders[0].join("code.exe"), "").unwrap();
        assert_eq!(find(Path::new("code")), None);
    }

    #[test]
    fn a_store_package_names_the_folder_that_others_see() {
        let local = Path::new("Local");
        assert_eq!(
            outside_package(&local.join("Flectar").join("message.eml"), local, "Mail_1"),
            Some(
                [
                    "Local",
                    "Packages",
                    "Mail_1",
                    "LocalCache",
                    "Local",
                    "Flectar",
                    "message.eml"
                ]
                .iter()
                .collect()
            )
        );
        assert_eq!(outside_package(Path::new("other"), local, "Mail_1"), None);
    }

    #[test]
    fn saves_are_read_as_utf_8_or_as_utf_16_with_its_mark() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("message.eml");
        assert_eq!(read_saved(&file), Saved::Gone);
        let text = "Grüße 🙂";
        let utf16 = |mark: &[u8], bytes: fn(u16) -> [u8; 2]| {
            let mut all = mark.to_vec();
            all.extend(text.encode_utf16().flat_map(bytes));
            all
        };
        for bytes in [
            text.as_bytes().to_vec(),
            [b"\xef\xbb\xbf", text.as_bytes()].concat(),
            utf16(b"\xff\xfe", u16::to_le_bytes),
            utf16(b"\xfe\xff", u16::to_be_bytes),
        ] {
            std::fs::write(&file, bytes).unwrap();
            assert_eq!(read_saved(&file), Saved::Text(text.into()));
        }
        for bytes in [
            &b"Gr\xfc\xdfe"[..],
            b"G\0r\0",
            b"\xff\xfeG",
            b"\xff\xfe\x00\xd8",
        ] {
            std::fs::write(&file, bytes).unwrap();
            assert_eq!(read_saved(&file), Saved::Unreadable);
        }
    }

    #[test]
    fn editor_file_roundtrips_newlines_cleanly() {
        assert_eq!(to_editor_file(""), "");
        assert_eq!(from_editor_file(""), "");
        assert_eq!(from_editor_file("\n"), "");

        let body = "Hello\n\n> Quoted line";
        let on_disk = to_editor_file(body);
        assert_eq!(on_disk, "Hello\n\n> Quoted line\n");
        assert_eq!(from_editor_file(&on_disk), body);

        assert_eq!(from_editor_file("Line 1\r\nLine 2\r\n"), "Line 1\nLine 2");
        assert_eq!(
            from_editor_file("No trailing newline"),
            "No trailing newline"
        );
    }

    #[test]
    fn compose_initial_text_inlines_quote_matching_edit_quote() {
        assert_eq!(
            compose_initial_text("", Some("On Tue, Alice wrote:\n> hi")),
            "\n\nOn Tue, Alice wrote:\n> hi"
        );
        assert_eq!(
            compose_initial_text("Thanks!\n\n", Some("On Tue, Alice wrote:\n> hi")),
            "Thanks!\n\nOn Tue, Alice wrote:\n> hi"
        );
        assert_eq!(compose_initial_text("Plain body", None), "Plain body");
    }

    #[cfg(all(desktop, unix))]
    fn file_of(session: &ComposeSession) -> PathBuf {
        session
            .external_editor
            .borrow()
            .as_ref()
            .unwrap()
            .file
            .clone()
    }

    /// Lets the watcher look at the file a few times.
    #[cfg(all(desktop, unix))]
    fn pump_for(
        setup: &super::super::tests::Setup,
        events: &std::sync::mpsc::Receiver<super::super::tests::Event>,
        time: Duration,
    ) {
        let until = Instant::now() + time;
        pump_until(&setup._runtime, events, || Instant::now() > until);
    }

    #[cfg(all(desktop, unix))]
    fn pump_until(
        runtime: &tokio::runtime::Runtime,
        events: &std::sync::mpsc::Receiver<super::super::tests::Event>,
        mut done: impl FnMut() -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for external editor event"
            );
            runtime.block_on(async {
                tokio::time::sleep(Duration::from_millis(15)).await;
            });
            while let Ok(event) = events.try_recv() {
                event();
            }
        }
    }

    #[cfg(desktop)]
    #[test]
    fn commands_that_cannot_start_say_so_without_locking() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        apply(&setup.app, "vim \"unclosed");
        ui.invoke_open_external_editor();
        assert!(!ui.get_external_editor_open());
        assert_eq!(
            ui.get_message().key.as_str(),
            "The external editor command has an unclosed quote."
        );

        apply(&setup.app, "/nonexistent-flectar-editor-binary-xyz %f");
        ui.invoke_open_external_editor();
        assert!(!ui.get_external_editor_open());
        assert_eq!(
            ui.get_message().key.as_str(),
            "Could not start the external editor: {}"
        );
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn external_editor_inlines_quote_switches_to_plain_text_and_supports_undo() {
        let (setup, events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        // Start with formatted text and a collapsed reply quote.
        session.edit(|document| {
            document.load("Hello", 0, 0);
            document.format("bold", "Hello", 0, 5)
        });
        let quote = ComposeQuote::reply("On Tue, Alice wrote:", "Original line", None);
        session.set_quote(&ui, Some(quote));
        assert!(!ui.get_plain_text());
        assert_eq!(ui.get_quote().as_str(), "reply");

        // Script verifies the initial file contains both body and inlined quote,
        // then writes an edited inline reply back.
        let capture = setup._dir.path().join("seen.txt");
        let script = setup._dir.path().join("mock-editor.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ncp \"$1\" \"{}\"\nprintf 'Reply line\\n\\n> Original line\\nInline answer\\n' > \"$1\"\n",
                capture.display()
            ),
        )
        .unwrap();
        apply(&setup.app, &format!("sh \"{}\" %f", script.display()));

        ui.invoke_open_external_editor();
        assert!(ui.get_external_editor_open());
        let file = file_of(&session);

        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());

        assert!(
            !file.parent().unwrap().exists(),
            "temporary file should be deleted on exit"
        );
        let seen = std::fs::read_to_string(&capture).unwrap();
        assert_eq!(seen, "Hello\n\nOn Tue, Alice wrote:\n> Original line\n");
        assert!(ui.get_plain_text());
        assert_eq!(ui.get_quote().as_str(), "");
        assert_eq!(
            ui.get_body().as_str(),
            "Reply line\n\n> Original line\nInline answer"
        );

        // Undoing reverts the external edit, then quote inlining, then plain-text switch.
        session.history("undo");
        assert_eq!(
            ui.get_body().as_str(),
            "Hello\n\nOn Tue, Alice wrote:\n> Original line"
        );
        session.history("undo");
        assert_eq!(ui.get_quote().as_str(), "reply");
        session.history("undo");
        assert!(!ui.get_plain_text());
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn unchanged_external_edit_leaves_formatting_and_quote_intact() {
        let (setup, events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        session.edit(|document| {
            document.load("Hello", 0, 0);
            document.format("bold", "Hello", 0, 5)
        });
        let quote = ComposeQuote::reply("On Tue, Alice wrote:", "Original line", None);
        session.set_quote(&ui, Some(quote));

        apply(&setup.app, "true %f");
        ui.invoke_open_external_editor();
        assert!(ui.get_external_editor_open());

        // The command ended well with nothing saved, so the editor may be open.
        pump_for(&setup, &events, Duration::from_secs(1));
        assert!(ui.get_external_editor_open());
        let file = file_of(&session);
        assert!(file.exists());

        // Finishing without edits leaves formatting and quote intact and cleans up.
        ui.invoke_finish_external_editor();
        assert!(!ui.get_external_editor_open());
        assert!(!file.parent().unwrap().exists());
        assert!(!ui.get_plain_text());
        assert_eq!(ui.get_quote().as_str(), "reply");
        assert_eq!(ui.get_body().as_str(), "Hello");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_command_that_hands_the_file_over_slowly_keeps_it_until_done() {
        let (setup, events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        let quote = ComposeQuote::reply("On Tue, Alice wrote:", "Original line", None);
        session.set_quote(&ui, Some(quote));

        // As a launcher does that hands the file to an editor that runs already.
        apply(&setup.app, "sh -c 'sleep 1.5' %f");
        ui.invoke_open_external_editor();
        pump_for(&setup, &events, Duration::from_millis(2500));
        assert!(ui.get_external_editor_open());

        let file = file_of(&session);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "\n\nOn Tue, Alice wrote:\n> Original line\n"
        );

        // A save shows at once, and the editor goes on.
        std::fs::write(&file, "Looks good!\n\n> Original line\n").unwrap();
        pump_until(&setup._runtime, &events, || {
            ui.get_body() == "Looks good!\n\n> Original line"
        });
        assert!(ui.get_external_editor_open());
        assert!(ui.get_plain_text());

        // Done takes what was saved a moment before.
        std::fs::write(&file, "Looks great!\n").unwrap();
        ui.invoke_finish_external_editor();
        assert!(!ui.get_external_editor_open());
        assert!(!file.parent().unwrap().exists());
        assert_eq!(ui.get_body().as_str(), "Looks great!");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn nonzero_exit_without_changes_reports_error_and_unlocks() {
        let (setup, events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        apply(&setup.app, "false %f");
        ui.invoke_open_external_editor();
        assert!(ui.get_external_editor_open());

        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());
        assert_eq!(
            ui.get_message().key.as_str(),
            "The external editor exited with an error."
        );
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_save_that_cannot_be_read_keeps_the_file_and_the_lock() {
        let (setup, events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        // An editor that runs until the edit is over.
        apply(
            &setup.app,
            r#"sh -c 'while [ -e "$0" ]; do sleep 0.1; done' %f"#,
        );
        ui.invoke_open_external_editor();
        let file = file_of(&session);
        std::fs::write(&file, "First\n").unwrap();
        pump_until(&setup._runtime, &events, || ui.get_body() == "First");

        std::fs::write(&file, b"Gr\xfc\xdfe\n").unwrap();
        pump_until(&setup._runtime, &events, || {
            ui.get_external_editor_unreadable()
        });
        ui.invoke_finish_external_editor();
        assert!(ui.get_external_editor_open());
        assert!(file.exists());
        assert_eq!(ui.get_body().as_str(), "First");

        std::fs::write(&file, "Grüße\n").unwrap();
        pump_until(&setup._runtime, &events, || {
            !ui.get_external_editor_unreadable()
        });
        assert_eq!(ui.get_body().as_str(), "Grüße");

        // Discarding leaves what came over before.
        std::fs::write(&file, b"\xff").unwrap();
        ui.invoke_finish_external_editor();
        assert!(ui.get_external_editor_unreadable());
        ui.invoke_leave_external_editor();
        assert!(!ui.get_external_editor_open());
        assert!(!ui.get_external_editor_unreadable());
        assert!(!file.parent().unwrap().exists());
        assert_eq!(ui.get_body().as_str(), "Grüße");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn nothing_here_changes_a_text_that_is_in_the_editor() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        let writing = super::super::cursor_tests::Writing::on(setup, "cat and cat");
        let app = &writing._setup.app;
        let (session, ui) = (&writing.session, writing.host.ui());
        session.edit(|document| document.replace_unformatted(0..0, "A ", 0));
        apply(app, "true %f");
        ui.invoke_open_external_editor();
        assert!(ui.get_external_editor_open());

        session.history("undo");
        session.edit_outside_field(|document| document.replace_unformatted(0..1, "B", 0));
        let find = writing.host.global::<crate::FindInText>();
        find.invoke_find("cat".into(), 0);
        find.invoke_replace("cat".into(), "dog".into());
        find.invoke_replace_all("cat".into(), "dog".into());
        let revision = session.document.borrow().revision();
        writing.translated(revision, 0..5, "Eine Katze");
        assert_eq!(ui.get_translate_failure().as_str(), "changed");
        session.improved(revision, 0..5, false, Ok(Ok("One cat".into())));
        assert!(ui.notice_is(&UiMessage::plain(
            "The text changed while the AI server worked, so it stays as it is.",
        )));
        assert!(!session.paste_html_now(&writing.host, "<b>bold</b>", PastedLayout::Merge));
        let preferences = writing.host.preferences();
        let choice = |email: &str| crate::SenderIdentityChoice {
            email: email.into(),
            label: email.into(),
        };
        preferences.set_composer_sender_identities(ModelRc::new(VecModel::from(vec![
            choice("me@example.test"),
            choice("sasha@example.test"),
        ])));
        preferences.set_composer_sender_email("me@example.test".into());
        session.choose_sender(1);
        assert_eq!(
            preferences.get_composer_sender_email().as_str(),
            "me@example.test"
        );
        session
            .signatures
            .replace(vec![super::super::tests::signature("<div>Alex</div>")]);
        session.choose_signature(1);
        assert_eq!(preferences.get_composer_signature_index(), 0);
        assert_eq!(ui.get_body().as_str(), "A cat and cat");

        // A picture is attached, for plain text has no place for it.
        writing.drop_pictures(1);
        assert_eq!(ui.get_body().as_str(), "A cat and cat");
        assert_eq!(ui.get_attachments().row_count(), 1);
        let picked = writing._setup._dir.path().join("picked.png");
        image::RgbaImage::new(4, 4).save(&picked).unwrap();
        session.place_images(Ok(vec![documents::ImportedDocument::source(picked)]));
        assert_eq!(ui.get_body().as_str(), "A cat and cat");
        assert_eq!(ui.get_attachments().row_count(), 2);

        ui.invoke_finish_external_editor();
        session.history("undo");
        assert_eq!(ui.get_body().as_str(), "cat and cat");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn quitting_takes_what_the_editor_saved_last() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();

        apply(&setup.app, "true %f");
        host.ui().invoke_open_external_editor();
        let file = file_of(&session);
        std::fs::write(&file, "Last words\n").unwrap();
        super::super::save_open_messages(Duration::ZERO);
        assert_eq!(host.ui().get_body().as_str(), "Last words");
        assert!(!file.exists());
    }

    /// The note of what the app has says which text a crash would leave here alone.
    #[cfg(all(desktop, unix))]
    #[test]
    fn a_save_counts_as_taken_once_the_message_is_kept_with_it() {
        let (setup, core) = super::super::kept_drafts_tests::setup_with_core();
        let app = &setup.app;
        let (session, file) = in_editor(app, &setup.composers);
        let folder = file.parent().unwrap().to_path_buf();
        let is_left = || {
            let later = SystemTime::now() + Duration::from_secs(60);
            let other = tempfile::tempdir().unwrap();
            let copy = other.path().join(folder.file_name().unwrap());
            std::fs::create_dir(&copy).unwrap();
            std::fs::copy(&file, copy.join(FILE_NAME)).unwrap();
            let _ = std::fs::copy(folder.with_extension("taken"), copy.with_extension("taken"));
            let taken = left::take(&core, other.path().to_path_buf(), later);
            setup._runtime.block_on(taken)
        };
        assert!(!is_left());
        std::fs::write(&file, "Saved\n").unwrap();
        session.take_external_save("Saved".into());
        assert!(is_left());
        session.keep_now(super::super::kept::Upload::No);
        session.settle_kept();
        assert!(!is_left());
        std::fs::write(&file, "Later\n").unwrap();
        assert!(is_left());
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn the_last_save_is_kept_at_once() {
        use super::super::kept_drafts_tests::{drafts, html_of, setup_with_core};
        let (setup, core) = setup_with_core();
        let (session, file) = in_editor(&setup.app, &setup.composers);
        std::fs::write(&file, "Last save\n").unwrap();
        session.finish_external_editor();
        assert!(!file.exists());
        // No pause in writing was waited for.
        session.settle_kept();
        let [draft] = drafts(&setup, &core)[..] else {
            panic!("one draft");
        };
        assert_eq!(html_of(&setup, &core, draft).0, "Last save");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn quitting_leaves_a_file_that_cannot_be_read_to_the_next_start() {
        let (setup, core) = super::super::kept_drafts_tests::setup_with_core();
        let (session, file) = in_editor(&setup.app, &setup.composers);
        std::fs::write(&file, b"Gr\xfc\xdfe\n").unwrap();
        super::super::save_open_messages(Duration::ZERO);
        // The app ends, which lets go of everything that is left.
        session.leave_external_editor();
        assert!(file.exists());
        let temp = file.parent().unwrap().parent().unwrap().to_path_buf();
        let later = SystemTime::now() + Duration::from_secs(60);
        assert!(setup._runtime.block_on(left::take(&core, temp, later)));
        assert!(!file.exists());
        let drafts = super::super::kept_drafts_tests::drafts(&setup, &core);
        assert_eq!(drafts.len(), 1);
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_picture_leaves_nothing_in_the_file() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        let writing = super::super::cursor_tests::Writing::on(setup, "See it");
        writing.drop_pictures(1);
        assert_eq!(writing.body(), "See it\u{fffc}");
        apply(&writing._setup.app, "true %f");
        writing.host.ui().invoke_open_external_editor();
        let text = std::fs::read_to_string(file_of(&writing.session)).unwrap();
        assert_eq!(text, "See it\n");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn ctrl_e_opens_the_editor_once_settings_have_a_command() {
        let (setup, events) = super::super::tests::setup_that_waits();
        crate::shortcuts::apply(&setup.app, &std::collections::BTreeMap::new());
        super::super::tests::on_screen(&setup.app);
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        super::super::tests::settle(host.window());

        let press_ctrl_e = || {
            let window = host.window();
            let ctrl: slint::SharedString = slint::platform::Key::Control.into();
            window.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: ctrl.clone() });
            super::super::tests::press_key(window, "e");
            window.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: ctrl });
        };
        let ui = host.ui();

        // Nothing of it is there before Settings have a command.
        for command in ["", "  "] {
            apply(&setup.app, command);
            assert!(!host.global::<ExternalEditor>().get_ready());
            press_ctrl_e();
            ui.invoke_open_external_editor();
            assert!(!ui.get_external_editor_open());
            assert_eq!(ui.get_message().key.as_str(), "");
        }

        let script = setup._dir.path().join("ctrl-e-editor.sh");
        std::fs::write(&script, "#!/bin/sh\nprintf 'From Ctrl+E\\n' > \"$1\"\n").unwrap();
        apply(&setup.app, &format!("sh \"{}\" %f", script.display()));

        assert!(host.global::<ExternalEditor>().get_ready());
        press_ctrl_e();
        assert!(ui.get_external_editor_open());
        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());
        assert_eq!(ui.get_body().as_str(), "From Ctrl+E");
    }

    #[cfg(desktop)]
    #[test]
    fn external_editor_command_persists_to_settings_on_flush_and_reloads() {
        let (setup, core) = super::super::kept_drafts_tests::setup_with_core();
        let ext = setup.app.global::<ExternalEditor>();

        ext.invoke_set_command("  ghostty -e vim %f  ".into());
        assert_eq!(ext.get_command().as_str(), "  ghostty -e vim %f  ");
        ext.invoke_flush();

        let saved = setup
            ._runtime
            .block_on(
                core.file_core()
                    .db
                    .read(|conn| flectar_mail_core::db::repo::settings::get(conn)),
            )
            .unwrap()
            .external_editor;
        assert_eq!(saved, "ghostty -e vim %f");

        // Reloading settings into a fresh UI state restores the saved command.
        apply(&setup.app, "");
        assert_eq!(ext.get_command().as_str(), "");
        apply(&setup.app, &saved);
        assert_eq!(ext.get_command().as_str(), "ghostty -e vim %f");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_new_command_tells_who_has_the_editors_key() {
        let (setup, _core) = super::super::kept_drafts_tests::setup_with_core();
        let app = &setup.app;
        notices(&setup);
        app.global::<KeyboardKeys>()
            .on_chord(crate::keyboard_keys::chord);
        let ext = app.global::<ExternalEditor>();
        let told = |command: &str| {
            let notice = app.global::<crate::Notice>();
            notice.set_message(Default::default());
            ext.invoke_set_command(command.into());
            ext.invoke_flush();
            notice.get_message()
        };
        let give = |keys: &[(&str, &[&[&str]])]| {
            let saved = keys.iter().map(|(action, keys)| {
                let keys = keys
                    .iter()
                    .map(|key| key.iter().map(|part| (*part).to_owned()).collect());
                ((*action).to_owned(), keys.collect())
            });
            let saved = [(shortcuts::system().to_owned(), saved.collect())];
            crate::shortcuts::apply(app, &saved.into());
        };
        give(&[]);
        assert_eq!(told("vim %f").key, "");
        assert_eq!(told("").key, "");

        // Whoever gave the key away in Settings has both saved.
        give(&[
            ("external-editor", &[]),
            ("send-and-archive", &[&["Control", "E"]]),
        ]);
        let message = told("vim %f");
        assert_eq!(message.key, "{} is already a shortcut for {}.");
        assert!(message.argument.ends_with('E'), "{message:?}");
        assert_eq!(message.second_argument, "Send and archive");
        // Only once.
        assert_eq!(told("vim -n %f").key, "");

        // Nobody else has it.
        assert_eq!(told("").key, "");
        give(&[("external-editor", &[])]);
        assert_eq!(told("vim %f").key, "");
    }

    /// A message open in an editor that runs until the edit is over.
    #[cfg(all(desktop, unix))]
    fn in_editor(app: &AppWindow, composers: &Composers) -> (Rc<ComposeSession>, PathBuf) {
        app.invoke_open_compose("".into());
        let session = composers.sessions.borrow()[0].clone();
        apply(app, r#"sh -c 'while [ -e "$0" ]; do sleep 0.1; done' %f"#);
        session.host().unwrap().ui().invoke_open_external_editor();
        let file = file_of(&session);
        (session, file)
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_message_in_the_editor_stays_for_a_new_message_and_a_mail_link() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        let app = &setup.app;
        notices(&setup);
        // Nothing was written yet, so it would count as blank.
        let (session, file) = in_editor(app, &setup.composers);
        let ui = app.global::<ComposerUi>();
        assert!(!session.is_blank());

        ui.set_minimized(true);
        assert!(setup.composers.open(app).is_none());
        assert!(!ui.get_minimized());
        assert!(ui.get_external_editor_open());

        app.set_startup_ready(true);
        app.window().set_size(slint::PhysicalSize::new(1400, 900));
        mailto_links::install(app, Rc::clone(&setup.composers));
        mailto_links::open(app, "message", ["mailto:ana@example.test"]);
        super::super::tests::settle(app.window());
        assert!(!session.disposed.get());
        assert_eq!(ui.get_to().as_str(), "");
        assert!(file.exists());
        assert_eq!(
            app.global::<crate::Notice>().get_message().key,
            "The email link will open when you close this."
        );
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn closing_a_message_in_the_editor_keeps_what_was_saved_there() {
        let (setup, core) = super::super::kept_drafts_tests::setup_with_core();
        let app = &setup.app;
        notices(&setup);
        app.set_compose_in_window(true);
        let (session, file) = in_editor(app, &setup.composers);
        let host = session.host().unwrap();
        let (ui, window) = (host.ui(), host.window());
        window.set_size(slint::PhysicalSize::new(1400, 900));
        super::super::tests::settle(window);
        let close = || window.dispatch_event(slint::platform::WindowEvent::CloseRequested);
        // Nothing to keep, so closing asks.
        close();
        super::super::tests::settle(window);
        super::super::tests::click_button(window, "Keep");
        super::super::tests::settle(window);
        assert!(!session.disposed.get());

        std::fs::write(&file, b"Gr\xfc\xdfe").unwrap();
        close();
        assert!(!session.disposed.get());
        assert!(ui.get_external_editor_unreadable());

        // A save of this moment goes along.
        std::fs::write(&file, "Written for ten minutes\n").unwrap();
        close();
        assert!(session.disposed.get());
        assert!(!file.exists());
        let drafts = super::super::kept_drafts_tests::drafts(&setup, &core);
        let [draft] = drafts[..] else {
            panic!("{drafts:?}");
        };
        let (text, _) = super::super::kept_drafts_tests::html_of(&setup, &core, draft);
        assert_eq!(text, "Written for ten minutes");
        assert_eq!(
            app.global::<crate::Notice>().get_message().key,
            "The message you were writing was saved to Drafts."
        );
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_save_while_closing_asks_is_not_discarded() {
        use super::super::tests::{click_button, settle};
        let (setup, core) = super::super::kept_drafts_tests::setup_with_core();
        let app = &setup.app;
        notices(&setup);
        app.set_compose_in_window(true);
        let (session, file) = in_editor(app, &setup.composers);
        let host = session.host().unwrap();
        let window = host.window();
        window.set_size(slint::PhysicalSize::new(1400, 900));
        settle(window);
        let close = || {
            window.dispatch_event(slint::platform::WindowEvent::CloseRequested);
            settle(window);
        };
        let asks = || {
            use i_slint_core::accessibility::AccessibleStringProperty;
            super::super::tests::find_item(window, |item| {
                item.accessible_string_property(AccessibleStringProperty::Label)
                    .is_some_and(|label| label == "Discard")
            })
            .is_some()
        };
        // The editor saves and closes, and the question is over.
        close();
        assert!(asks());
        session.external_editor_closed(Some("First".into()), true);
        settle(window);
        assert!(!asks() && !session.disposed.get());

        host.ui().invoke_open_external_editor();
        let file = {
            assert!(!file.exists());
            file_of(&session)
        };
        settle(window);
        close();
        assert!(asks());
        std::fs::write(&file, "Second\n").unwrap();
        click_button(window, "Discard");
        assert!(session.disposed.get());
        let drafts = super::super::kept_drafts_tests::drafts(&setup, &core);
        let [draft] = drafts[..] else {
            panic!("{drafts:?}");
        };
        let (text, _) = super::super::kept_drafts_tests::html_of(&setup, &core, draft);
        assert_eq!(text, "Second");
    }

    /// Shows the notices of the main window.
    #[cfg(all(desktop, unix))]
    fn notices(setup: &super::super::tests::Setup) {
        crate::undo::install(
            &setup.app,
            &setup.composers.state,
            setup._runtime.handle(),
            ExternalUrlOpener::default(),
        );
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn an_empty_or_missing_file_leaves_the_text_as_it_was() {
        const KEPT: &str =
            "The file in your editor is empty or gone, so the message keeps the text it had.";
        let (setup, events) = super::super::tests::setup_that_waits();
        let app = &setup.app;
        let (_session, file) = in_editor(app, &setup.composers);
        let ui = app.global::<ComposerUi>();
        std::fs::write(&file, "First\n").unwrap();
        pump_until(&setup._runtime, &events, || ui.get_body() == "First");

        // As a full disk leaves it.
        std::fs::write(&file, "").unwrap();
        pump_until(&setup._runtime, &events, || ui.get_message().key == KEPT);
        assert!(ui.get_external_editor_open());
        assert_eq!(ui.get_body().as_str(), "First");
        std::fs::write(&file, "Second\n").unwrap();
        pump_until(&setup._runtime, &events, || ui.get_body() == "Second");
        assert_ne!(ui.get_message().key, KEPT);

        for leave in [
            |file: &Path| std::fs::write(file, "").unwrap(),
            |file: &Path| std::fs::remove_file(file).unwrap(),
        ] {
            ui.set_notice(UiMessage::EMPTY, false);
            if !ui.get_external_editor_open() {
                ui.invoke_open_external_editor();
            }
            leave(&file_of(&setup.composers.in_app().unwrap()));
            ui.invoke_finish_external_editor();
            assert!(!ui.get_external_editor_open());
            assert_eq!(ui.get_message().key, KEPT);
            assert_eq!(ui.get_body().as_str(), "Second");
        }
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_file_that_goes_with_the_editor_after_a_save_is_told() {
        let (setup, events) = super::super::tests::setup_that_waits();
        let app = &setup.app;
        app.invoke_open_compose("".into());
        let ui = app.global::<ComposerUi>();
        apply(app, r#"sh -c 'echo First > "$0"; sleep 1.5; rm "$0"' %f"#);
        ui.invoke_open_external_editor();
        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());
        assert_eq!(ui.get_body().as_str(), "First");
        assert_eq!(
            ui.get_message().key,
            "The file in your editor is empty or gone, so the message keeps the text it had."
        );
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn a_file_that_cannot_be_read_opens_in_the_editor_again() {
        let (setup, events) = super::super::tests::setup_that_waits();
        let app = &setup.app;
        app.set_compose_in_window(true);
        app.invoke_open_compose("".into());
        let session = setup.composers.sessions.borrow()[0].clone();
        let host = session.host().unwrap();
        let (ui, window) = (host.ui(), host.window());
        apply(app, r#"sh -c 'printf "Gr\\374\\337e\\n" > "$0"' %f"#);
        ui.invoke_open_external_editor();
        pump_until(&setup._runtime, &events, || {
            ui.get_external_editor_unreadable()
        });
        let file = file_of(&session);

        // The editor has closed. This one gets the same file, and saves it as it should be.
        apply(
            app,
            r#"sh -c 'test "$(wc -c < "$0")" = 6 && echo Again > "$0"' %f"#,
        );
        window.set_size(slint::PhysicalSize::new(1400, 900));
        super::super::tests::settle(window);
        super::super::tests::click_button(window, "Edit in external editor");
        assert_eq!(file_of(&session), file);
        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());
        assert_eq!(ui.get_body().as_str(), "Again");
        assert!(!file.exists());
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn the_editor_waits_for_the_accounts_signature() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        let app = &setup.app;
        app.invoke_open_compose("".into());
        let session = setup.composers.in_app().unwrap();
        let ui = app.global::<ComposerUi>();
        apply(app, "true %f");
        session.preferences_loading.set(true);
        ui.invoke_open_external_editor();
        assert!(!ui.get_external_editor_open());

        session.preferences_loading.set(false);
        session
            .signatures
            .replace(vec![super::super::tests::signature("<div>Alex</div>")]);
        session.choose_signature(1);
        session.open_waiting_external_editor();
        assert!(ui.get_external_editor_open());
        let text = std::fs::read_to_string(file_of(&session)).unwrap();
        assert!(text.contains("Alex"), "{text:?}");
        ui.invoke_finish_external_editor();
        session.open_waiting_external_editor();
        assert!(!ui.get_external_editor_open());
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn typing_on_changes_nothing_while_the_editor_opens() {
        use i_slint_core::{input::FocusReason, items::TextInput, window::WindowInner};
        let (setup, _events) = super::super::tests::setup_that_waits();
        let writing = super::super::cursor_tests::Writing::on(setup, "Hello");
        let (ui, window) = (writing.host.ui(), writing.host.window());
        apply(&writing._setup.app, "true %f");
        ui.invoke_open_external_editor();
        writing.settle();
        for key in [" ", "a", "\n"] {
            writing.key(key);
            assert!(ui.get_external_editor_open(), "{key:?}");
        }
        writing.key(slint::platform::Key::Tab);
        writing.key(" ");
        assert!(!ui.get_external_editor_open());
        writing.key("!");
        assert_eq!(ui.get_body().as_str(), "Hello!");

        ui.set_subject("Plans".into());
        writing.settle();
        let subject = super::super::tests::find_item(window, |item| {
            item.downcast::<TextInput>()
                .is_some_and(|input| input.as_pin_ref().text() == "Plans")
        })
        .unwrap();
        let window = WindowInner::from_pub(window);
        window.set_focus_item(&subject, true, FocusReason::PointerClick);
        writing.key(slint::platform::Key::End);
        ui.invoke_open_external_editor();
        writing.settle();
        writing.key("1");
        ui.invoke_finish_external_editor();
        writing.settle();
        writing.key("2");
        assert_eq!(ui.get_subject().as_str(), "Plans12");
        assert_eq!(ui.get_body().as_str(), "Hello!");
    }
}
