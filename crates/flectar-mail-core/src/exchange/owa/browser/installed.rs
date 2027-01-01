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
                "A browser installed as a Snap doesn't work for Outlook on the web. Install Microsoft Edge or Google Chrome from its website."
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
            Self::Edge => ("etc/opt/edge/policies", "com.microsoft.Edge"),
            Self::Chrome => ("etc/opt/chrome/policies", "com.google.Chrome"),
            Self::Chromium => ("etc/chromium/policies", "org.chromium.Chromium"),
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

    /// Whether the organization's policy for `kind` keeps this app from it, or
    /// may do so.
    fn ruled_out(&self, kind: Kind) -> bool {
        if self.enrolled(kind) {
            return true;
        }
        let (folder, settings) = kind.policies();
        if !self.mac {
            return match std::fs::read_dir(self.root.join(folder).join("managed")) {
                // The browser reads every file there.
                Ok(files) => files.into_iter().any(|file| {
                    let path = file.map(|file| file.path());
                    // It also understands comments and the like, which this
                    // doesn't. Such a file may say anything.
                    path.is_ok_and(|path| {
                        !path.is_dir() && policy(&path).is_none_or(|p| rules_out(&p))
                    })
                }),
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
            };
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

    /// Whether the organization manages `kind` on this computer from the
    /// cloud. The browser gets those policies only once it runs, and keeps
    /// them in the profile, so with a new one nobody can tell what they say.
    /// Edge has this on Windows only, see `EdgeManagementEnrollmentToken`.
    fn enrolled(&self, kind: Kind) -> bool {
        let token = match (kind, self.mac) {
            (Kind::Edge, _) | (Kind::Chromium, true) => return false,
            (Kind::Chrome, true) => "Library/Google/Chrome/CloudManagementEnrollmentToken".into(),
            (Kind::Chrome | Kind::Chromium, false) => {
                format!(
                    "{}/enrollment/CloudManagementEnrollmentToken",
                    kind.policies().0
                )
            }
        };
        // On a Mac, Chrome keeps what it got for the token for each user, also
        // once the token is gone.
        let got =
            self.home.as_ref().filter(|_| self.mac).map(|home| {
                home.join("Library/Application Support/Google/Chrome Cloud Enrollment")
            });
        let kept = got.is_some_and(|folder| match std::fs::read_dir(folder) {
            Ok(mut files) => files.next().is_some(),
            Err(error) => error.kind() != std::io::ErrorKind::NotFound,
        });
        // One that can't be looked at may be there.
        kept || self.root.join(token).try_exists().unwrap_or(true)
    }
}

/// The policies that decide whether this app can use a browser.
const POLICIES: [&str; 10] = [
    "RemoteDebuggingAllowed",
    "DeveloperToolsAvailability",
    "DeveloperToolsAvailabilityAllowlist",
    "DeveloperToolsAvailabilityBlocklist",
    "DeveloperToolsDisabled",
    "HeadlessModeEnabled",
    "HeadlessMode",
    "UserDataDir",
    "CloudManagementEnrollmentToken",
    "EdgeManagementEnrollmentToken",
];

/// Whether `policy` closes the way this app uses a browser: remote debugging,
/// a browser without a window, or a folder of the app's own for its profile.
/// One that enrolls the browser for policies from the cloud may do so.
pub(super) fn rules_out(policy: &serde_json::Value) -> bool {
    POLICIES.into_iter().any(|name| {
        policy
            .get(name)
            .is_some_and(|value| !leaves_open(name, value))
    })
}

/// Whether the policy `name` with `value` lets this app use the browser. A
/// value this app doesn't know may mean anything.
fn leaves_open(name: &str, value: &serde_json::Value) -> bool {
    let is = |on: bool| value.as_bool() == Some(on) || value.as_i64() == Some(on.into());
    match name {
        "RemoteDebuggingAllowed" | "HeadlessModeEnabled" => is(true),
        "DeveloperToolsDisabled" => is(false),
        // 2 is "Disallow usage of the Developer Tools" and "Do not allow use
        // of the Headless Mode".
        "DeveloperToolsAvailability" => matches!(value.as_i64(), Some(0 | 1)),
        "HeadlessMode" => value.as_i64() == Some(1),
        // The lists name addresses whose pages may be looked into or not.
        // Nobody knows those of the page to sign in at beforehand.
        _ => {
            value.as_array().is_some_and(Vec::is_empty) || value.as_str().is_some_and(str::is_empty)
        }
    }
}

/// The policies in `file`, if this app understands it.
fn policy(file: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read(file).ok()?;
    if text.trim_ascii().is_empty() {
        // As a package leaves one to hold the folder.
        return Some(serde_json::json!({}));
    }
    let policy: serde_json::Value = serde_json::from_slice(&text).ok()?;
    policy.is_object().then_some(policy)
}

/// The policies in a property list, by the Mac's own tool for them.
fn property_list(file: &Path) -> Option<serde_json::Value> {
    // As XML, since JSON has no dates and no raw data.
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "xml1", "-o", "-"])
        .arg(file)
        .output()
        .ok()?;
    let xml = output.status.success().then_some(output.stdout)?;
    Some(policies_in(&String::from_utf8(xml).ok()?))
}

/// The values of [`POLICIES`] in a property list's XML, null for one of
/// another kind.
pub(super) fn policies_in(xml: &str) -> serde_json::Value {
    let read = |rest: &str| {
        let text = |tag: &str| {
            let inner = rest.strip_prefix(&format!("<{tag}>"))?;
            Some(inner.split_once(&format!("</{tag}>"))?.0)
        };
        Some(if rest.starts_with("<true/>") {
            true.into()
        } else if rest.starts_with("<false/>") {
            false.into()
        } else if rest.starts_with("<array/>") {
            serde_json::json!([])
        } else if let Some(number) = text("integer") {
            number.trim().parse::<i64>().ok()?.into()
        } else {
            text("string")?.into()
        })
    };
    let value = |name: &str| {
        let (_, rest) = xml.split_once(&format!("<key>{name}</key>"))?;
        Some(read(rest.trim_start()).unwrap_or_default())
    };
    let found = POLICIES
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), value(name)?)));
    serde_json::Value::Object(found.collect())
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
