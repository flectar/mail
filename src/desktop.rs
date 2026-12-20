#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(app_executable)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Answered before anything starts, so they print and exit without
    // opening a window or touching the app's data.
    if let Some(text) = command_line_answer(std::env::args_os().nth(1).as_deref()) {
        use std::io::Write as _;
        // A closed or missing stdout, as for a Windows GUI program started
        // without a console, is no reason to fail.
        let _ = std::io::stdout().write_all(text.as_bytes());
        return Ok(());
    }
    #[cfg(all(glibc, target_arch = "aarch64"))]
    flectar_mail::allocator_restart::restart_with_small_heap_steps();
    #[cfg(glibc)]
    tune_allocator();
    // Slint 1.19 keeps the native window and its rendering surface when
    // hidden on X11 and Windows. Use its window recreation path for tray mode,
    // as it already does on Wayland, so a hidden window holds no surface.
    // macOS keeps its window: AppKit attributes set after creation would be
    // lost on recreation.
    #[cfg(any(linux_desktop, target_os = "windows"))]
    if std::env::var_os("SLINT_DESTROY_WINDOW_ON_HIDE").is_none() {
        // SAFETY: the desktop entry point has not started any threads or
        // initialized libraries yet. Never mutate this from a tray callback.
        unsafe { std::env::set_var("SLINT_DESTROY_WINDOW_ON_HIDE", "1") };
    }
    // SAFETY: as above, no other thread exists yet.
    #[cfg(desktop)]
    unsafe {
        flectar_mail::take_launch_activation_token()
    };
    #[cfg(desktop)]
    if let Some(code) = flectar_mail::pdf_preview::run_worker_if_requested() {
        std::process::exit(code);
    }
    #[cfg(desktop)]
    if let Some(code) = flectar_mail::agents::run_bridge_if_requested() {
        std::process::exit(code);
    }
    #[cfg(linux_desktop)]
    if let Some(code) = flectar_mail::spelling::run_index_worker_if_requested() {
        std::process::exit(code);
    }
    flectar_mail::run_desktop(flectar_mail::platform::launch_context()?)
}

/// What `--help` or `--version` prints, when the launch asks for it. Only
/// the first argument counts. A `--mailto` launch's link comes second, so a
/// link that broke out of its quotes can't turn the launch into this.
#[cfg(any(app_executable, test))]
fn command_line_answer(first: Option<&std::ffi::OsStr>) -> Option<String> {
    let version = env!("CARGO_PKG_VERSION");
    match first?.to_str()? {
        "-h" | "--help" => Some(format!(
            "Flectar Mail {version}
Email, calendars and contacts.

Usage: flectar-mail [OPTIONS] [MAILTO-LINK]...

Options:
      --background     Start with the window closed
      --mailto <LINK>  Open a new message from a mailto: link
  -h, --help           Print this help
  -V, --version        Print the version
"
        )),
        "-V" | "--version" => Some(format!("Flectar Mail {version}\n")),
        _ => None,
    }
}

/// The platform starts the app from a host of its own and never runs this
/// binary. Cargo still builds it there for the tests.
#[cfg(not(app_executable))]
fn main() {
    eprintln!("On this platform Flectar Mail starts from its host app, not from this binary.");
    std::process::exit(2);
}

/// The mail shell has a small number of worker threads. One glibc allocation
/// arena is enough and prevents per-thread arenas from retaining render/sync
/// scratch memory after a burst of work. Set in-process rather than through
/// the environment, which the browser and other launched programs would
/// inherit. Explicit user tuning wins.
#[cfg(glibc)]
fn tune_allocator() {
    let tunables = std::env::var("GLIBC_TUNABLES").unwrap_or_default();
    let user_set = |variable: &str, tunable: &str| {
        std::env::var_os(variable).is_some() || tunables.contains(tunable)
    };
    // SAFETY: mallopt only adjusts allocator parameters; no pointers change.
    unsafe {
        if !user_set("MALLOC_ARENA_MAX", "glibc.malloc.arena_max") {
            libc::mallopt(libc::M_ARENA_MAX, 1);
        }
        if !user_set("MALLOC_TRIM_THRESHOLD_", "glibc.malloc.trim_threshold") {
            libc::mallopt(libc::M_TRIM_THRESHOLD, 64 * 1024);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::command_line_answer;
    use std::ffi::OsStr;

    fn answer(first: &str) -> Option<String> {
        command_line_answer(Some(OsStr::new(first)))
    }

    #[test]
    fn help_and_version_print_instead_of_starting() {
        let version = format!("Flectar Mail {}\n", env!("CARGO_PKG_VERSION"));
        assert_eq!(answer("--version").as_deref(), Some(version.as_str()));
        assert_eq!(answer("-V").as_deref(), Some(version.as_str()));
        for help in ["--help", "-h"] {
            let text = answer(help).unwrap();
            assert!(text.starts_with(&version), "{text}");
            assert!(
                text.contains("--background") && text.contains("--mailto <LINK>"),
                "{text}"
            );
        }
    }

    #[test]
    fn other_launches_start_the_app() {
        assert_eq!(command_line_answer(None), None);
        for first in [
            "--background",
            "--mailto",
            "mailto:a@example.com",
            "--render-pdf-page",
            "",
            "-help",
        ] {
            assert_eq!(answer(first), None, "{first}");
        }
    }
}
