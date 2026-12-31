//! The browser that opens Outlook on the web: one that is installed.

use std::path::PathBuf;

/// Why no browser on this device can open Outlook on the web for this app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserMissing {
    /// This system isn't supported.
    System,
    NotInstalled,
}

impl std::fmt::Display for BrowserMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::System => "Flectar Mail can't open Outlook on the web on this system yet.",
            Self::NotInstalled => {
                "Outlook on the web needs Microsoft Edge, Google Chrome or Chromium. Install one of them."
            }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FoundBrowser {
    pub(super) program: PathBuf,
}

/// The browsers of this computer, the one to take first in front.
pub(super) fn browsers() -> Result<Vec<FoundBrowser>, BrowserMissing> {
    if !cfg!(all(unix, desktop)) {
        return Err(BrowserMissing::System);
    }
    let mac = [
        "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "Google Chrome.app/Contents/MacOS/Google Chrome",
        "Chromium.app/Contents/MacOS/Chromium",
    ];
    let commands = [
        "microsoft-edge-stable",
        "microsoft-edge",
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
    ];
    let programs: Vec<PathBuf> = if cfg!(target_os = "macos") {
        let folder = PathBuf::from("/Applications");
        mac.map(|program| folder.join(program)).into()
    } else {
        let folders = ["/usr/bin", "/usr/local/bin"].map(PathBuf::from);
        let all = commands.iter();
        all.flat_map(|command| folders.iter().map(move |folder| folder.join(command)))
            .collect()
    };
    let found = programs.into_iter().filter(|program| program.is_file());
    let found: Vec<_> = found.map(|program| FoundBrowser { program }).collect();
    match found.is_empty() {
        true => Err(BrowserMissing::NotInstalled),
        false => Ok(found),
    }
}
