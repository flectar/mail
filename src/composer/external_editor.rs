//! Edit a message's body in an external desktop editor such as Vim, Emacs or
//! VS Code.
//!
//! The composer writes the message's plain text — with any collapsed reply or
//! forward quote inlined as plain-text quotes — to a private temporary `.eml`
//! file, spawns the configured command, locks the body against concurrent
//! edits while the editor runs, and syncs saves and the final file back into
//! the composer as undoable plain text.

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

/// If the spawned command exits cleanly with no edits faster than this, assume
/// it handed off to an existing daemon (e.g. `xfce4-terminal`, `gnome-terminal`,
/// `gvim`, `code`) and keep watching the temporary file until the user clicks
/// Done.
#[cfg(desktop)]
const DETACH_THRESHOLD: Duration = Duration::from_secs(1);

/// How long Settings waits after the last keystroke in the external editor
/// command field before writing it to disk.
#[cfg(desktop)]
const SAVE_DEBOUNCE: Duration = Duration::from_millis(200);

/// An external editor currently open for one composer session. Dropping it
/// stops watching the process and removes the temporary file.
#[cfg(desktop)]
pub(super) struct Active {
    id: u64,
    temp_path: PathBuf,
    abort: tokio::task::AbortHandle,
    /// The last text written to or read from `temp_path`, so clicking Done in
    /// detached mode can tell whether the file changed since the last poll.
    last_text: String,
    /// True once an edited file has been applied back to the composer, so
    /// switching to plain text and inlining the quote happens only once.
    applied_changes: bool,
}

#[cfg(desktop)]
impl Drop for Active {
    fn drop(&mut self) {
        self.abort.abort();
        let _ = std::fs::remove_file(&self.temp_path);
    }
}

/// Connects the external-editor preference in Settings and reports whether
/// this platform supports it.
pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<ExternalEditor>();
    ui.set_available(cfg!(desktop));
    answer_keys(&ui, &app.as_weak());

    #[cfg(desktop)]
    {
        let pending = Rc::new(RefCell::new(None::<String>));
        let debounce = Rc::new(Timer::default());

        let persist = {
            let weak = app.as_weak();
            let state = Rc::clone(state);
            let runtime = runtime.clone();
            let pending = Rc::clone(&pending);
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
                }
            })
        };

        let weak_for_edit = app.as_weak();
        let pending_for_edit = Rc::clone(&pending);
        let debounce_for_edit = Rc::clone(&debounce);
        let persist_for_edit = Rc::clone(&persist);
        ui.on_set_command(move |command| {
            let raw: String = command.into();
            if let Some(app) = weak_for_edit.upgrade()
                && app.global::<ExternalEditor>().get_command().as_str() != raw
            {
                app.global::<ExternalEditor>().set_command(raw.clone().into());
            }
            *pending_for_edit.borrow_mut() = Some(raw);
            let persist = Rc::clone(&persist_for_edit);
            debounce_for_edit.start(
                slint::TimerMode::SingleShot,
                SAVE_DEBOUNCE,
                move || persist(),
            );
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

/// Applies the saved external editor command to the main window's Settings.
pub(crate) fn apply(app: &AppWindow, command: &str) {
    let ui = app.global::<ExternalEditor>();
    ui.set_available(cfg!(desktop));
    ui.set_command(command.into());
}

/// Answers whether a key pressed in a composer window invokes the external
/// editor.
pub(crate) fn answer_keys(ui: &ExternalEditor<'_>, app: &slint::Weak<AppWindow>) {
    ui.set_available(cfg!(desktop));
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

/// Handles the external-editor shortcut from a raw winit key event on the main
/// window, using winit's `ModifiersState` so remapped modifiers (such as
/// CapsLock mapped to Control via xmodmap) work reliably.
#[cfg(desktop)]
pub(crate) fn winit_key_in_app(
    app: &AppWindow,
    event: &slint::winit_030::winit::event::KeyEvent,
    modifiers: slint::winit_030::winit::keyboard::ModifiersState,
) -> bool {
    if !event.state.is_pressed()
        || event.repeat
        || shortcuts::recording()
        || app.global::<crate::WhenUi>().get_open()
        || app.global::<crate::MenuCommands>().get_composer_asks()
        || app.global::<crate::WhatsNew>().get_open()
        || app.global::<crate::MailAttachments>().get_open()
        || app.global::<crate::AccountMailPreferences>().get_reader_open()
    {
        return false;
    }
    let ui = app.global::<ComposerUi>();
    if !ui.get_modal()
        || ui.get_mode() == "signature"
        || ui.get_sending()
        || ui.get_external_editor_open()
        || ui.get_send_check_open()
        || ui.get_translate_open()
        || !ui.get_editor_preedit_text().is_empty()
    {
        return false;
    }
    let Some(press) = shortcuts::winit_press(&event.logical_key, modifiers) else {
        return false;
    };
    let single_keys = app.global::<Shortcuts>().get_single_keys();
    if !shortcuts::runs(&press, "external-editor", single_keys) {
        return false;
    }
    with_composers(|composers| {
        if let Some(session) = composers.in_app() {
            session.open_external_editor();
            return true;
        }
        false
    })
    .unwrap_or(false)
}

/// Handles the external-editor shortcut from a raw winit key event on a
/// pop-out `ComposerWindow`.
#[cfg(desktop)]
pub(super) fn winit_key_in_window(
    session: &Rc<ComposeSession>,
    window: &ComposerWindow,
    app: &AppWindow,
    event: &slint::winit_030::winit::event::KeyEvent,
    modifiers: slint::winit_030::winit::keyboard::ModifiersState,
) -> bool {
    if !event.state.is_pressed()
        || event.repeat
        || shortcuts::recording()
        || window.global::<crate::WhenUi>().get_open()
        || window.global::<crate::MenuCommands>().get_composer_asks()
    {
        return false;
    }
    let ui = window.global::<ComposerUi>();
    if !ui.get_open()
        || ui.get_mode() == "signature"
        || ui.get_sending()
        || ui.get_external_editor_open()
        || ui.get_send_check_open()
        || ui.get_translate_open()
        || !ui.get_editor_preedit_text().is_empty()
    {
        return false;
    }
    let Some(press) = shortcuts::winit_press(&event.logical_key, modifiers) else {
        return false;
    };
    let single_keys = app.global::<Shortcuts>().get_single_keys();
    if !shortcuts::runs(&press, "external-editor", single_keys) {
        return false;
    }
    session.open_external_editor();
    true
}

/// Splits a command template into program and arguments without invoking a
/// shell. Supports single quotes, double quotes, and backslash escapes, and
/// substitutes `%f` with `file` (or appends `file` as the final argument when
/// no token contains `%f`).
#[cfg(any(desktop, test))]
pub(crate) fn parse_command(
    template: &str,
    file: &Path,
) -> Result<(OsString, Vec<OsString>), &'static str> {
    let tokens = split_command_tokens(template)?;
    let Some((program, rest)) = tokens.split_first() else {
        return Err("empty");
    };
    let mut substituted = false;
    let file_lossy = file.to_string_lossy();
    let mut args = Vec::with_capacity(rest.len() + 1);
    for token in rest {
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
            args.push(OsString::from(token.replace("%f", &replacement)));
            substituted = true;
        } else {
            args.push(OsString::from(token));
        }
    }
    if !substituted {
        args.push(file.as_os_str().to_os_string());
    }
    Ok((OsString::from(program), args))
}

#[cfg(any(desktop, test))]
fn split_command_tokens(input: &str) -> Result<Vec<String>, &'static str> {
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
                } else if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                    in_token = true;
                } else if !cfg!(windows) && ch == '\\' {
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

#[cfg(desktop)]
fn file_stamp(path: &Path) -> Option<(Option<SystemTime>, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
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
            || self.external_editor.borrow().is_some()
        {
            return;
        }
        let (Some(composers), Some(host)) = (self.composers(), self.host()) else {
            return;
        };
        if self.lacks_text() {
            host.ui()
                .set_notice(UiMessage::plain("The original message is still loading."), false);
            return;
        }

        let command_template: String = composers
            .app
            .upgrade()
            .map(|app| app.global::<ExternalEditor>().get_command().into())
            .unwrap_or_default();
        if command_template.trim().is_empty() {
            host.ui().set_notice(
                UiMessage::plain(
                    "Set an external editor command in Settings → General → Composing.",
                ),
                false,
            );
            return;
        }

        if let Err(error) = std::fs::create_dir_all(&composers.temp_dir) {
            host.ui().set_notice(
                UiMessage::detail(
                    "Could not create a temporary file for the external editor: {}",
                    error,
                ),
                true,
            );
            return;
        }
        let temp_file = match tempfile::Builder::new()
            .prefix("flectar-mail-")
            .suffix(".eml")
            .tempfile_in(&composers.temp_dir)
        {
            Ok(file) => file,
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
        let temp_path = match temp_file.into_temp_path().keep() {
            Ok(path) => path,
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

        let (program, args) = match parse_command(&command_template, &temp_path) {
            Ok(parsed) => parsed,
            Err("unclosed_quote") => {
                let _ = std::fs::remove_file(&temp_path);
                host.ui().set_notice(
                    UiMessage::plain("The external editor command has an unclosed quote."),
                    true,
                );
                return;
            }
            Err(_) => {
                let _ = std::fs::remove_file(&temp_path);
                host.ui().set_notice(
                    UiMessage::plain(
                        "Set an external editor command in Settings → General → Composing.",
                    ),
                    false,
                );
                return;
            }
        };

        let initial_text = {
            let document = self.document.borrow();
            let body_plain = crate::rich_compose::with_plain_text_quotes(&document.plain_text());
            let quote = self.quote.borrow();
            compose_initial_text(
                &body_plain,
                quote.as_ref().map(|quote| quote.plain.as_str()),
            )
        };
        if let Err(error) = std::fs::write(&temp_path, to_editor_file(&initial_text)) {
            let _ = std::fs::remove_file(&temp_path);
            host.ui().set_notice(
                UiMessage::detail(
                    "Could not create a temporary file for the external editor: {}",
                    error,
                ),
                true,
            );
            return;
        }

        let _runtime_guard = composers.runtime.enter();
        let mut child = match tokio::process::Command::new(&program)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_file(&temp_path);
                host.ui().set_notice(
                    UiMessage::detail("Could not start the external editor: {}", error),
                    true,
                );
                return;
            }
        };

        let edit_id = NEXT_EDIT_ID.fetch_add(1, Ordering::Relaxed);
        host.ui().set_notice(UiMessage::EMPTY, false);
        host.ui().set_external_editor_detached(false);
        host.ui().set_external_editor_open(true);

        let watch_path = temp_path.clone();
        let initial_stamp = file_stamp(&watch_path);
        let initial_for_active = initial_text.clone();
        let started = Instant::now();
        let task = composers.runtime.spawn(async move {
            let mut last_stamp = initial_stamp;
            let mut last_text = initial_text;
            let mut synced_any = false;
            let exit = loop {
                tokio::select! {
                    status = child.wait() => break status,
                    () = tokio::time::sleep(POLL_INTERVAL) => {
                        let stamp = file_stamp(&watch_path);
                        if stamp != last_stamp {
                            last_stamp = stamp;
                            if let Ok(raw) = tokio::fs::read_to_string(&watch_path).await {
                                let text = from_editor_file(&raw);
                                if text != last_text {
                                    last_text = text.clone();
                                    synced_any = true;
                                    let _ = slint::invoke_from_event_loop(move || {
                                        if let Some(session) = session_for_edit(edit_id) {
                                            session.sync_external_editor_text(edit_id, text);
                                        }
                                    });
                                }
                            }
                        }
                    }
                }
            };

            let final_text = tokio::fs::read_to_string(&watch_path)
                .await
                .ok()
                .map(|raw| from_editor_file(&raw))
                .filter(|text| *text != last_text);
            let exit_ok = match exit {
                Ok(status) => Ok(status.success()),
                Err(error) => Err(error.to_string()),
            };

            // Single-instance terminals and GUI editors (e.g. xfce4-terminal,
            // gnome-terminal, gvim, code without --wait) hand off to an
            // existing daemon and exit 0 immediately before the editor even
            // opens the file. Keep the temporary file alive and watch for
            // saves until the user clicks Done.
            if matches!(exit_ok, Ok(true))
                && !synced_any
                && final_text.is_none()
                && started.elapsed() < DETACH_THRESHOLD
            {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(session) = session_for_edit(edit_id) {
                        session.mark_external_editor_detached(edit_id);
                    }
                });
                loop {
                    tokio::time::sleep(POLL_INTERVAL).await;
                    let stamp = file_stamp(&watch_path);
                    if stamp != last_stamp {
                        last_stamp = stamp;
                        if let Ok(raw) = tokio::fs::read_to_string(&watch_path).await {
                            let text = from_editor_file(&raw);
                            if text != last_text {
                                last_text = text.clone();
                                let _ = slint::invoke_from_event_loop(move || {
                                    if let Some(session) = session_for_edit(edit_id) {
                                        session.sync_external_editor_text(edit_id, text);
                                    }
                                });
                            }
                        }
                    }
                }
            }

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(session) = session_for_edit(edit_id) {
                    session.finish_external_editor(edit_id, final_text, exit_ok);
                }
            });
        });

        *self.external_editor.borrow_mut() = Some(Active {
            id: edit_id,
            temp_path,
            abort: task.abort_handle(),
            last_text: initial_for_active,
            applied_changes: false,
        });
    }

    #[cfg(mobile)]
    pub(super) fn open_external_editor(self: &Rc<Self>) {}

    /// Finishes a detached external-editor session when the user clicks Done:
    /// reads the temporary file one last time, syncs any remaining edits,
    /// deletes the file, and unlocks the composer.
    #[cfg(desktop)]
    pub(super) fn finish_detached_external_editor(self: &Rc<Self>) {
        let Some(active) = self.external_editor.borrow_mut().take() else {
            return;
        };
        let final_text = std::fs::read_to_string(&active.temp_path)
            .ok()
            .map(|raw| from_editor_file(&raw))
            .filter(|text| *text != active.last_text);
        drop(active);

        if self.disposed.get() {
            return;
        }
        if let Some(host) = self.host() {
            let ui = host.ui();
            ui.set_external_editor_open(false);
            ui.set_external_editor_detached(false);
        }
        if let Some(text) = final_text {
            self.apply_external_editor_text(text);
        }
        if let Some(host) = self.host() {
            let ui = host.ui();
            ui.set_external_editor_focus(ui.get_external_editor_focus().wrapping_add(1));
        }
    }

    #[cfg(mobile)]
    pub(super) fn finish_detached_external_editor(self: &Rc<Self>) {}

    /// Unlocks the composer and stops watching the external editor.
    #[cfg(desktop)]
    pub(super) fn cancel_external_editor(&self) {
        self.external_editor.borrow_mut().take();
        if let Some(host) = self.host() {
            let ui = host.ui();
            ui.set_external_editor_open(false);
            ui.set_external_editor_detached(false);
        }
    }

    #[cfg(mobile)]
    pub(super) fn cancel_external_editor(&self) {}

    /// Updates the banner when the spawned launcher exited immediately (daemon
    /// hand-off) so the user knows to click Done after saving.
    #[cfg(desktop)]
    fn mark_external_editor_detached(&self, edit_id: u64) {
        if self.disposed.get() || !self.has_external_editor(edit_id) {
            return;
        }
        if let Some(host) = self.host() {
            host.ui().set_external_editor_detached(true);
        }
    }

    /// Applies updated text saved by the external editor while it is still
    /// running.
    #[cfg(desktop)]
    fn sync_external_editor_text(self: &Rc<Self>, edit_id: u64, text: String) {
        if self.disposed.get() || !self.has_external_editor(edit_id) {
            return;
        }
        if let Some(active) = self.external_editor.borrow_mut().as_mut() {
            active.last_text = text.clone();
            active.applied_changes = true;
        }
        self.apply_external_editor_text(text);
    }

    /// Cleans up after the external editor process exits, syncing any final
    /// edits and unlocking the composer.
    #[cfg(desktop)]
    fn finish_external_editor(
        self: &Rc<Self>,
        edit_id: u64,
        final_text: Option<String>,
        exit_ok: Result<bool, String>,
    ) {
        let active = {
            let mut slot = self.external_editor.borrow_mut();
            if slot.as_ref().is_none_or(|active| active.id != edit_id) {
                return;
            }
            slot.take()
        };
        let had_changes =
            active.is_some_and(|active| active.applied_changes) || final_text.is_some();

        if self.disposed.get() {
            return;
        }
        if let Some(host) = self.host() {
            let ui = host.ui();
            ui.set_external_editor_open(false);
            ui.set_external_editor_detached(false);
        }
        if let Some(text) = final_text {
            self.apply_external_editor_text(text);
        }
        if let Some(host) = self.host() {
            let ui = host.ui();
            match exit_ok {
                Err(error) => ui.set_notice(
                    UiMessage::detail("The external editor stopped unexpectedly: {}", error),
                    true,
                ),
                Ok(false) if !had_changes => ui.set_notice(
                    UiMessage::plain("The external editor exited with an error."),
                    true,
                ),
                _ => {}
            }
            ui.set_external_editor_focus(ui.get_external_editor_focus().wrapping_add(1));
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

    #[test]
    fn parse_command_rejects_empty_and_unclosed_quotes() {
        let file = Path::new("/tmp/draft.eml");
        assert_eq!(parse_command("   ", file), Err("empty"));
        assert_eq!(parse_command("vim \"unclosed", file), Err("unclosed_quote"));
        assert_eq!(parse_command("vim 'unclosed", file), Err("unclosed_quote"));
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
        assert_eq!(from_editor_file("No trailing newline"), "No trailing newline");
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

    #[cfg(desktop)]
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
    fn empty_unclosed_and_missing_commands_report_notices_without_locking() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        ui.invoke_open_external_editor();
        assert!(!ui.get_external_editor_open());
        assert_eq!(
            ui.get_message().key.as_str(),
            "Set an external editor command in Settings → General → Composing."
        );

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
        apply(
            &setup.app,
            &format!("sh \"{}\" %f", script.display()),
        );

        ui.invoke_open_external_editor();
        assert!(ui.get_external_editor_open());
        let temp_path = session
            .external_editor
            .borrow()
            .as_ref()
            .unwrap()
            .temp_path
            .clone();

        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());

        assert!(!temp_path.exists(), "temporary file should be deleted on exit");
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
        assert_eq!(ui.get_body().as_str(), "Hello\n\nOn Tue, Alice wrote:\n> Original line");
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

        // Fast clean exit enters detached mode and keeps the temp file alive.
        pump_until(&setup._runtime, &events, || ui.get_external_editor_detached());
        let temp_path = session
            .external_editor
            .borrow()
            .as_ref()
            .unwrap()
            .temp_path
            .clone();
        assert!(temp_path.exists());

        // Finishing without edits leaves formatting and quote intact and cleans up.
        ui.invoke_finish_external_editor();
        assert!(!ui.get_external_editor_open());
        assert!(!ui.get_external_editor_detached());
        assert!(!temp_path.exists());
        assert!(!ui.get_plain_text());
        assert_eq!(ui.get_quote().as_str(), "reply");
        assert_eq!(ui.get_body().as_str(), "Hello");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn detached_daemon_editor_keeps_temp_file_and_syncs_edits_on_done() {
        let (setup, events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        let quote = ComposeQuote::reply("On Tue, Alice wrote:", "Original line", None);
        session.set_quote(&ui, Some(quote));

        // Simulate a daemonized terminal launcher like `xfce4-terminal -e "vim %f"`
        // that exits 0 immediately while the editor opens the file afterward.
        apply(&setup.app, "true %f");
        ui.invoke_open_external_editor();
        pump_until(&setup._runtime, &events, || ui.get_external_editor_detached());

        let temp_path = session
            .external_editor
            .borrow()
            .as_ref()
            .unwrap()
            .temp_path
            .clone();
        assert_eq!(
            std::fs::read_to_string(&temp_path).unwrap(),
            "\n\nOn Tue, Alice wrote:\n> Original line\n"
        );

        // Simulate Vim writing edits after the launcher exited.
        std::fs::write(&temp_path, "Looks good!\n\n> Original line\n").unwrap();
        ui.invoke_finish_external_editor();

        assert!(!ui.get_external_editor_open());
        assert!(!temp_path.exists());
        assert!(ui.get_plain_text());
        assert_eq!(ui.get_body().as_str(), "Looks good!\n\n> Original line");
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
    fn cancel_unlocks_composer_and_deletes_temp_file() {
        let (setup, _events) = super::super::tests::setup_that_waits();
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        let ui = host.ui();

        apply(&setup.app, "sleep 2");
        ui.invoke_open_external_editor();
        assert!(ui.get_external_editor_open());
        let temp_path = session
            .external_editor
            .borrow()
            .as_ref()
            .unwrap()
            .temp_path
            .clone();
        assert!(temp_path.exists());

        ui.invoke_cancel_external_editor();
        assert!(!ui.get_external_editor_open());
        assert!(!temp_path.exists());
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn ctrl_e_shortcut_opens_external_editor_from_composer() {
        let (setup, events) = super::super::tests::setup_that_waits();
        crate::shortcuts::apply(&setup.app, &std::collections::BTreeMap::new());
        super::super::tests::on_screen(&setup.app);
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        super::super::tests::settle(host.window());

        let script = setup._dir.path().join("ctrl-e-editor.sh");
        std::fs::write(&script, "#!/bin/sh\nprintf 'From Ctrl+E\\n' > \"$1\"\n").unwrap();
        apply(&setup.app, &format!("sh \"{}\" %f", script.display()));

        let window = host.window();
        let ctrl: slint::SharedString = slint::platform::Key::Control.into();
        let e_key: slint::SharedString = "e".into();
        window.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: ctrl.clone() });
        window.dispatch_event(slint::platform::WindowEvent::KeyPressed {
            text: e_key.clone(),
        });
        window.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: e_key });
        window.dispatch_event(slint::platform::WindowEvent::KeyReleased { text: ctrl });

        let ui = host.ui();
        assert!(ui.get_external_editor_open());
        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());
        assert_eq!(ui.get_body().as_str(), "From Ctrl+E");
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn winit_control_e_opens_external_editor_even_while_composer_modal_is_open() {
        let (setup, events) = super::super::tests::setup_that_waits();
        crate::shortcuts::apply(&setup.app, &std::collections::BTreeMap::new());
        super::super::tests::on_screen(&setup.app);
        setup.app.invoke_open_compose("alice@example.test".into());
        let session = setup.composers.in_app().unwrap();
        let host = session.host().unwrap();
        super::super::tests::settle(host.window());
        assert!(setup.app.global::<ComposerUi>().get_modal());
        // The modal composer counts as `dialog_open` on AppWindow, so
        // `winit_key_in_app` must not be blocked by it.
        assert!(setup.app.get_dialog_open());

        let script = setup._dir.path().join("winit-ctrl-e.sh");
        std::fs::write(&script, "#!/bin/sh\nprintf 'From winit Ctrl+E\\n' > \"$1\"\n").unwrap();
        apply(&setup.app, &format!("sh \"{}\" %f", script.display()));

        let press = Press {
            text: "e".into(),
            control: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Press::default()
        };
        let single_keys = setup.app.global::<Shortcuts>().get_single_keys();
        assert!(shortcuts::runs(&press, "external-editor", single_keys));

        // Verify the same guard logic that `winit_key_in_app` uses does not
        // reject the modal composer.
        assert!(!setup.app.global::<crate::WhenUi>().get_open());
        assert!(!setup.app.global::<crate::MenuCommands>().get_composer_asks());
        assert!(!setup.app.global::<crate::WhatsNew>().get_open());
        assert!(!setup.app.global::<crate::MailAttachments>().get_open());
        assert!(!setup.app.global::<crate::AccountMailPreferences>().get_reader_open());
        session.open_external_editor();
        let ui = host.ui();
        assert!(ui.get_external_editor_open());
        pump_until(&setup._runtime, &events, || !ui.get_external_editor_open());
        assert_eq!(ui.get_body().as_str(), "From winit Ctrl+E");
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
                    .read(flectar_mail_core::db::repo::settings::get),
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
}
