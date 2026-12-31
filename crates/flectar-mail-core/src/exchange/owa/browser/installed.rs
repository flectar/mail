//! The browser that opens Outlook on the web: one that is installed, and that
//! neither the way this app is packaged nor the organization keeps from it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Why no browser on this device can open Outlook on the web for this app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserMissing {
    /// This system isn't supported.
    System,
    /// This app runs in a sandbox that starts no other programs.
    Sandboxed,
    /// The organization's policy for a browser rules it out.
    Policy,
    /// The only one installed is a Snap, which can't use this app's folders.
    OnlySnap,
    NotInstalled,
}

impl std::fmt::Display for BrowserMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::System => "Flectar Mail can't open Outlook on the web on this system yet.",
            Self::Sandboxed => {
                "This version of Flectar Mail can't start a browser. Outlook on the web needs one."
            }
            Self::Policy => {
                "Your organization doesn't let other apps use the browser on this computer. Outlook on the web needs it."
            }
            Self::OnlySnap => {
                "The browser installed as a Snap can't be used for Outlook on the web. Install Microsoft Edge or Google Chrome as a package of your system."
            }
            Self::NotInstalled => {
                "Outlook on the web needs Microsoft Edge, Google Chrome or Chromium. Install one of them."
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Edge,
    Chrome,
    Chromium,
}

impl Kind {
    /// In the order they are taken. Edge is the one that Microsoft lets
    /// organizations require a managed device in on every system.
    const ALL: [Self; 3] = [Self::Edge, Self::Chrome, Self::Chromium];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
        }
    }

    pub(super) fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name() == name.trim())
    }

    fn commands(self) -> &'static [&'static str] {
        match self {
            Self::Edge => &["microsoft-edge-stable", "microsoft-edge"],
            Self::Chrome => &["google-chrome-stable", "google-chrome"],
            Self::Chromium => &["chromium", "chromium-browser"],
        }
    }

    /// The app on a Mac and its program.
    fn bundle(self) -> (&'static str, &'static str) {
        match self {
            Self::Edge => ("Microsoft Edge.app", "Microsoft Edge"),
            Self::Chrome => ("Google Chrome.app", "Google Chrome"),
            Self::Chromium => ("Chromium.app", "Chromium"),
        }
    }

    /// Where an organization's policies for it are: a folder on Linux, and the
    /// name of its settings on a Mac.
    fn policies(self) -> (&'static str, &'static str) {
        match self {
            Self::Edge => ("etc/opt/edge/policies/managed", "com.microsoft.Edge"),
            Self::Chrome => ("etc/opt/chrome/policies/managed", "com.google.Chrome"),
            Self::Chromium => ("etc/chromium/policies/managed", "org.chromium.Chromium"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FoundBrowser {
    pub(super) kind: Kind,
    pub(super) program: PathBuf,
}

/// The computer as far as it matters here. Tests make one up.
pub(super) struct Computer {
    pub(super) root: PathBuf,
    pub(super) home: Option<PathBuf>,
    pub(super) path: Option<OsString>,
    pub(super) mac: bool,
    pub(super) sandboxed: bool,
}

impl Computer {
    fn this() -> Self {
        Self {
            root: "/".into(),
            home: std::env::var_os("HOME").map(PathBuf::from),
            path: std::env::var_os("PATH"),
            mac: cfg!(target_os = "macos"),
            sandboxed: sandboxed(),
        }
    }

    /// The browsers that can be used, the one to take first in front.
    pub(super) fn browsers(&self) -> Result<Vec<FoundBrowser>, BrowserMissing> {
        if self.sandboxed {
            return Err(BrowserMissing::Sandboxed);
        }
        // An organization that rules it out for one browser means it, also
        // where another one is installed that it says nothing of.
        if Kind::ALL.into_iter().any(|kind| self.ruled_out(kind)) {
            return Err(BrowserMissing::Policy);
        }
        let mut snap = false;
        let mut found = Vec::new();
        for kind in Kind::ALL {
            let mut programs = self.programs(kind).into_iter().filter(|path| {
                let is_snap = is_snap(path);
                snap |= is_snap;
                !is_snap
            });
            if let Some(program) = programs.next() {
                found.push(FoundBrowser { kind, program });
            }
        }
        match found.is_empty() {
            true if snap => Err(BrowserMissing::OnlySnap),
            true => Err(BrowserMissing::NotInstalled),
            false => Ok(found),
        }
    }

    /// Where `kind` is installed, the system's own folders first.
    fn programs(&self, kind: Kind) -> Vec<PathBuf> {
        let places: Vec<PathBuf> = if self.mac {
            let (bundle, program) = kind.bundle();
            let home = self.home.iter().map(|home| home.join("Applications"));
            std::iter::once(self.root.join("Applications"))
                .chain(home)
                .map(|folder| folder.join(bundle).join("Contents/MacOS").join(program))
                .collect()
        } else {
            let usual = ["usr/bin", "usr/local/bin"].map(|folder| self.root.join(folder));
            let path = self.path.iter().flat_map(std::env::split_paths);
            let folders: Vec<_> = usual
                .into_iter()
                .chain(path.filter(|folder| folder.is_absolute()))
                .collect();
            let commands = kind.commands();
            folders
                .iter()
                .flat_map(|folder| commands.iter().map(|command| folder.join(command)))
                .collect()
        };
        places.into_iter().filter(|path| path.is_file()).collect()
    }

    /// Whether the organization's policy for `kind` keeps this app from it.
    /// Policies from the cloud aren't in files. With those the browser doesn't
    /// answer (see `FIRST_ANSWER` in the module above).
    fn ruled_out(&self, kind: Kind) -> bool {
        let (folder, settings) = kind.policies();
        if !self.mac {
            let files = std::fs::read_dir(self.root.join(folder));
            return files.into_iter().flatten().flatten().any(|file| {
                // The browser reads every file there, and leaves out one that
                // it doesn't understand.
                let policy = std::fs::read(file.path()).ok();
                policy
                    .and_then(|policy| serde_json::from_slice(&policy).ok())
                    .is_some_and(|policy| rules_out(&policy))
            });
        }
        let managed = self.root.join("Library/Managed Preferences");
        let user = self.home.as_ref().and_then(|home| home.file_name());
        let file = format!("{settings}.plist");
        let for_user = user.map(|user| managed.join(user).join(&file));
        std::iter::once(managed.join(&file))
            .chain(for_user)
            .filter(|file| file.exists())
            // One that can't be read may say anything.
            .any(|file| property_list(&file).is_none_or(|policy| rules_out(&policy)))
    }
}

/// Whether `policy` closes the way this app uses a browser: remote debugging,
/// a browser without a window, or a folder of the app's own for its profile.
fn rules_out(policy: &serde_json::Value) -> bool {
    let off = |name: &str| {
        let value = &policy[name];
        value.as_bool() == Some(false) || value.as_i64() == Some(0)
    };
    off("RemoteDebuggingAllowed")
        || off("HeadlessModeEnabled")
        // 2 is "Do not allow use of the Headless Mode".
        || policy["HeadlessMode"].as_i64() == Some(2)
        || policy["UserDataDir"].as_str().is_some_and(|dir| !dir.is_empty())
}

/// A property list as JSON, by the Mac's own tool for them.
fn property_list(file: &Path) -> Option<serde_json::Value> {
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(file)
        .output()
        .ok()?;
    serde_json::from_slice(&output.stdout).ok()
}

/// Whether this app runs where it can start no browser of the computer.
fn sandboxed() -> bool {
    let snap = || {
        let snap = std::env::var_os("SNAP").filter(|snap| !snap.is_empty())?;
        // A terminal that is a Snap itself hands its variables on.
        Some(std::env::current_exe().ok()?.starts_with(snap))
    };
    Path::new("/.flatpak-info").exists()
        || snap() == Some(true)
        || (cfg!(target_os = "macos") && std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some())
}

/// Whether `program` is a Snap or a script that starts one, as Ubuntu's
/// `chromium-browser` is. A Snap doesn't get into hidden folders.
fn is_snap(program: &Path) -> bool {
    use std::io::Read as _;
    let leads_to_snap = |path: &Path| {
        path.starts_with("/snap") || path.file_name().is_some_and(|name| name == "snap")
    };
    if leads_to_snap(program) || program.canonicalize().is_ok_and(|to| leads_to_snap(&to)) {
        return true;
    }
    let mut start = Vec::new();
    let read =
        std::fs::File::open(program).and_then(|file| file.take(4096).read_to_end(&mut start));
    read.is_ok()
        && start.starts_with(b"#!")
        && String::from_utf8_lossy(&start).contains("/snap/bin/")
}

/// The browsers of this computer that can open Outlook on the web.
pub(super) fn browsers() -> Result<Vec<FoundBrowser>, BrowserMissing> {
    if !cfg!(all(unix, desktop)) {
        return Err(BrowserMissing::System);
    }
    Computer::this().browsers()
}
