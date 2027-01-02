//! Sign-ins to Outlook on the web, in a browser that is installed.
//!
//! Each account has a browser profile of its own, in which the user signs in
//! to their mailbox in a window. From then on the browser opens the page
//! without a window when a new token is needed, takes it from the page's own
//! requests to Outlook (see [`page`]) and closes again. The token is kept in
//! memory only.

// Only the systems below start a browser.
#![cfg_attr(not(all(unix, desktop)), allow(dead_code))]

mod installed;
mod page;
#[cfg(test)]
pub(crate) mod tests;

pub use installed::BrowserMissing;

use super::settings::{self, Settings};
use super::{Client, SERVICE, Session, SignIn};
use crate::config::Paths;
use crate::error::{CoreError, Result};
use crate::models::AccountConfig;
use crate::net::proxy::{self, Chosen, Owner, ProxyKind};
use crate::sync::progress;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use installed::{FoundBrowser, Kind};
use page::{Event, Page, Place, Site, Stream};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, OwnedMutexGuard};
use tokio::time::Instant;

/// The most a browser keeps of the pages it opened, in bytes.
const CACHE_LIMIT: u64 = 50 * 1024 * 1024;
/// A token that ends sooner than this is as good as ended. The page asks for
/// a new one before that.
const TOKEN_LEFT: i64 = 2 * 60;
/// How long nothing starts a browser again after it brought no sign-in, by
/// how often that was so.
const PAUSES: [Duration; 4] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(60 * 60),
];

/// How long each part of a sign-in may take.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WaitLimits {
    /// Until the browser opens a tab. One that its policy keeps from this
    /// app never says so.
    first_answer: Duration,
    /// How long the tab stays on a page to sign in at before that page needs
    /// the user. It leads on by itself while the sign-in still holds.
    rest: Duration,
    /// How long after that a second browser decides whether it does.
    again: Duration,
    /// A sign-in without a window.
    hidden: Duration,
    /// A sign-in of the user in a window.
    window: Duration,
    /// How long the window stays at Outlook's page once the page's token was
    /// turned down.
    refused: Duration,
    /// Until the browser has closed.
    close: Duration,
}

impl Default for WaitLimits {
    fn default() -> Self {
        Self {
            first_answer: Duration::from_secs(30),
            rest: Duration::from_secs(30),
            again: Duration::from_secs(3 * 60),
            hidden: Duration::from_secs(3 * 60),
            window: Duration::from_secs(10 * 60),
            refused: Duration::from_secs(60),
            close: Duration::from_secs(5),
        }
    }
}

/// How a browser starts.
pub(crate) struct BrowserStart<'a> {
    browser: &'a FoundBrowser,
    profile: &'a Path,
    cache: &'a Path,
    window: bool,
    /// The proxy of the app's settings, as arguments.
    proxy: Vec<String>,
}

/// A started browser: what it speaks over, and its process.
pub(crate) struct Started {
    stream: Box<dyn Stream>,
    child: Option<tokio::process::Child>,
}

/// The browsers of this computer, or what stands in for them in tests.
#[async_trait::async_trait]
pub(crate) trait Browsers: Send + Sync {
    fn usable(&self) -> std::result::Result<Vec<FoundBrowser>, BrowserMissing>;
    fn start(&self, start: BrowserStart<'_>) -> Result<Started>;
    /// Whether Outlook on the web can be reached at all.
    async fn reachable(&self, owner: Owner) -> bool;
    fn site(&self) -> Site {
        Site::outlook()
    }
    fn limits(&self) -> WaitLimits {
        WaitLimits::default()
    }
}

pub(crate) struct Installed;

#[async_trait::async_trait]
impl Browsers for Installed {
    fn usable(&self) -> std::result::Result<Vec<FoundBrowser>, BrowserMissing> {
        installed::browsers()
    }

    #[cfg(all(unix, desktop))]
    fn start(&self, start: BrowserStart<'_>) -> Result<Started> {
        use std::os::fd::{AsRawFd as _, OwnedFd};
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        let ours = tokio::net::UnixStream::from_std(ours)?;
        // The numbers the browser reads and writes at are taken in the new
        // process, so the socket mustn't have one of them already.
        // SAFETY: `theirs` is open, and the new descriptor belongs to no one.
        let theirs = unsafe {
            use std::os::fd::FromRawFd as _;
            let moved = libc::fcntl(theirs.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10);
            if moved < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            OwnedFd::from_raw_fd(moved)
        };
        let socket = theirs.as_raw_fd();
        let mut command = tokio::process::Command::new(&start.browser.program);
        command
            .args(arguments(&start))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // SAFETY: only dup2 runs in the new process, which may be called there.
        unsafe {
            command.pre_exec(move || {
                for number in [3, 4] {
                    if libc::dup2(socket, number) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok(Started {
            stream: Box::new(ours),
            child: Some(child),
        })
    }

    #[cfg(not(all(unix, desktop)))]
    fn start(&self, _: BrowserStart<'_>) -> Result<Started> {
        Err(missing(BrowserMissing::System))
    }

    async fn reachable(&self, owner: Owner) -> bool {
        let Ok(client) = super::http(owner) else {
            return false;
        };
        let asked = client
            .head(self.site().start)
            .timeout(Duration::from_secs(15))
            .send();
        // Any answer will do, as only its way here counts.
        asked.await.is_ok()
    }
}

/// The browser's switches, each as Chromium's own lists of them describe it.
fn arguments(start: &BrowserStart<'_>) -> Vec<OsString> {
    let folder = |name: &str, path: &Path| {
        let mut argument = OsString::from(name);
        argument.push(path);
        argument
    };
    let mut arguments = vec![
        "--remote-debugging-pipe".into(),
        folder("--user-data-dir=", start.profile),
        folder("--disk-cache-dir=", start.cache),
        format!("--disk-cache-size={CACHE_LIMIT}").into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        // The tab comes over the pipe.
        "--no-startup-window".into(),
        "--disable-sync".into(),
        "--disable-default-apps".into(),
        // A new profile would load parts of the browser this page never uses.
        "--disable-component-update".into(),
    ];
    arguments.extend(start.proxy.iter().map(OsString::from));
    if !start.window {
        arguments.push("--headless".into());
    }
    arguments
}

/// The proxy that the app's settings name, as the browser's switches. Without
/// one there the browser follows the system by itself.
fn proxy_arguments(owner: Owner) -> Result<Vec<String>> {
    let direct = || vec!["--no-proxy-server".into()];
    let proxy = match proxy::chosen(owner) {
        Chosen::System => return Ok(Vec::new()),
        Chosen::Direct => return Ok(direct()),
        Chosen::Manual(proxy) if proxy.bypass.skips_all() => return Ok(direct()),
        Chosen::Manual(proxy) => proxy,
    };
    let server = proxy.server;
    if server.credentials.is_some() {
        // No sign-in would help with this.
        return Err(CoreError::Exchange(
            "Outlook on the web can't be opened through a proxy that asks for a password.".into(),
        ));
    }
    let scheme = match server.kind {
        ProxyKind::Socks5 => "socks5",
        // The settings don't offer it. One of the system's never gets here, as
        // the browser takes that by itself.
        ProxyKind::Socks4a => "socks4",
        ProxyKind::Http => "http",
    };
    let mut arguments = vec![
        format!("--proxy-server={scheme}://{}", server.label()),
        // Calls between browsers would go past the proxy.
        "--webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
    ];
    // The page may lead to one of the organization's own to sign in at, which
    // the proxy may not reach.
    let exceptions = proxy.bypass.for_chromium();
    if !exceptions.is_empty() {
        arguments.push(format!("--proxy-bypass-list={exceptions}"));
    }
    Ok(arguments)
}

/// Who a mailbox belongs to: the user's object in their organization, which
/// stays the same when their address changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    user: String,
    organization: String,
}

impl Identity {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (user, organization) = text.split_once('@')?;
        let guid = |text: &str| {
            let hex = |b: u8| b.is_ascii_hexdigit();
            let whole = text.len() == 36
                && text.bytes().enumerate().all(|(at, b)| match at {
                    8 | 13 | 18 | 23 => b == b'-',
                    _ => hex(b),
                });
            whole.then(|| text.to_ascii_lowercase())
        };
        Some(Self {
            user: guid(user)?,
            organization: guid(organization)?,
        })
    }
}

impl std::fmt::Display for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.user, self.organization)
    }
}

/// What a sign-in brought.
#[derive(Clone)]
pub(crate) struct SignedIn {
    pub(crate) identity: Identity,
    session: Session,
    /// When its token ends, in seconds since 1970.
    ends: i64,
}

/// What signing in to a mailbox that is no account yet brought.
pub(crate) struct NewMailbox {
    pub(crate) signed_in: SignedIn,
    pub(crate) settings: Settings,
}

impl SignedIn {
    /// Reads whose the token of `session` is, and until when. None for one
    /// that doesn't say.
    fn read(session: Session) -> Option<Self> {
        let claims = session.token().split('.').nth(1)?;
        let claims = URL_SAFE_NO_PAD.decode(claims.trim_end_matches('=')).ok()?;
        let claims: serde_json::Value = serde_json::from_slice(&claims).ok()?;
        let text = |name: &str| claims[name].as_str();
        let identity = Identity::parse(&format!("{}@{}", text("oid")?, text("tid")?))?;
        Some(Self {
            identity,
            ends: claims["exp"].as_i64()?,
            session,
        })
    }

    fn holds(&self) -> bool {
        self.ends - chrono::Utc::now().timestamp() > TOKEN_LEFT
    }
}

fn missing(why: BrowserMissing) -> CoreError {
    CoreError::Auth(why.to_string())
}

fn no_answer() -> CoreError {
    CoreError::Exchange(
        "the browser doesn't answer Flectar Mail. Your organization may keep other apps from using it."
            .into(),
    )
}

fn browser_ended() -> CoreError {
    CoreError::Exchange("the browser closed before Outlook on the web opened".into())
}

fn not_understood() -> CoreError {
    CoreError::Exchange(format!(
        "{SERVICE} opened in the browser, but Flectar Mail couldn't connect to it"
    ))
}

fn clock_wrong() -> CoreError {
    CoreError::Exchange(format!(
        "the sign-in at {SERVICE} has expired by this computer's clock. Check the date and time."
    ))
}

fn took_too_long() -> CoreError {
    CoreError::Auth("the sign-in took too long. Try again.".into())
}

fn another_mailbox() -> CoreError {
    CoreError::Auth("you signed in to a different mailbox than this account's. Try again.".into())
}

/// The turn of the one browser that may use a profile.
struct Turn {
    _held: OwnedMutexGuard<()>,
    /// The profile of a mailbox that is no account yet, which goes before the
    /// turn does.
    leaves: Option<Home>,
}

impl From<OwnedMutexGuard<()>> for Turn {
    fn from(held: OwnedMutexGuard<()>) -> Self {
        Self {
            _held: held,
            leaves: None,
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(Err(error)) = self.leaves.take().map(|home| home.delete()) {
            tracing::warn!(%error, "a browser profile that no account has is left");
        }
    }
}

/// A browser that runs, with the turn of its profile. Dropped, it closes on
/// its own, and only then the profile is free again.
struct Running {
    page: Option<Page>,
    child: Option<tokio::process::Child>,
    turn: Option<Turn>,
    limit: Duration,
}

impl Running {
    fn page(&mut self) -> Result<&mut Page> {
        self.page.as_mut().ok_or_else(browser_ended)
    }

    /// Closes the browser and waits for its end. The turn stays with the
    /// caller, or ends after the browser when the caller is gone by then.
    async fn end(mut self) -> Option<Turn> {
        self.closing()?.await.ok()?
    }

    fn closing(&mut self) -> Option<tokio::task::JoinHandle<Option<Turn>>> {
        let (page, child, turn) = (self.page.take(), self.child.take(), self.turn.take());
        if turn.is_none() || tokio::runtime::Handle::try_current().is_err() {
            return None;
        }
        let limit = self.limit;
        Some(tokio::spawn(async move {
            close(page, child, limit).await;
            turn
        }))
    }
}

async fn close(page: Option<Page>, child: Option<tokio::process::Child>, limit: Duration) {
    if let Some(mut page) = page {
        page.close();
        let ended = async { while !matches!(page.next().await, Event::Ended) {} };
        let _ = tokio::time::timeout(limit, ended).await;
        // Without its other end the browser closes as well.
    }
    if let Some(mut child) = child
        && tokio::time::timeout(limit, child.wait()).await.is_err()
    {
        let _ = child.kill().await;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.closing();
    }
}

/// The folders of one account: its browser's profile and cache.
#[derive(Debug, Clone)]
struct Home {
    data: PathBuf,
    cache: PathBuf,
}

impl Home {
    fn profile(&self) -> PathBuf {
        self.data.join("profile")
    }

    /// The browser whose profile this is. Another one can't read it.
    fn browser(&self) -> Option<Kind> {
        Kind::named(&std::fs::read_to_string(self.data.join("browser")).ok()?)
    }

    /// Makes the folders, which only the user may read.
    fn make(&self, browser: Kind) -> Result<()> {
        let new = !self.data.exists();
        for folder in [&self.data, &self.profile(), &self.cache] {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(folder)?;
        }
        if let Some(all) = self.data.parent().filter(|_| new) {
            leave_out_of_backups(all);
        }
        std::fs::write(self.data.join("browser"), browser.name())?;
        Ok(())
    }

    fn delete(&self) -> std::io::Result<()> {
        for folder in [&self.data, &self.cache] {
            match std::fs::remove_dir_all(folder) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    }

    /// Makes this the home of what `from` holds.
    fn take(&self, from: &Self) -> std::io::Result<()> {
        self.delete()?;
        std::fs::rename(&from.data, &self.data)?;
        // The browser fills an empty cache again.
        let _ = std::fs::rename(&from.cache, &self.cache);
        Ok(())
    }
}

/// Tells backups to leave the profiles in `folder` out. The user signs in
/// again after a restore.
fn leave_out_of_backups(folder: &Path) {
    // Time Machine marks the folder itself.
    #[cfg(target_os = "macos")]
    let told = {
        let mut command = std::process::Command::new("/usr/bin/tmutil");
        command.arg("addexclusion").arg(folder);
        command
            .output()
            .and_then(|output| match output.status.success() {
                true => Ok(()),
                false => Err(std::io::Error::other(
                    String::from_utf8_lossy(&output.stderr).into_owned(),
                )),
            })
    };
    // Elsewhere backup programs look for this file when they are told to:
    // <https://bford.info/cachedir/>.
    #[cfg(not(target_os = "macos"))]
    let told = std::fs::write(
        folder.join("CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n\
         # Browser profiles of Flectar Mail. Each account makes its own again.\n",
    );
    if let Err(error) = told {
        tracing::warn!(%error, "browser profiles aren't left out of backups");
    }
}

#[derive(Default)]
struct State {
    held: Option<SignedIn>,
    /// The session with which the mailbox's settings left it open.
    admitted: Option<Session>,
    /// The page waits for the user to sign in.
    needs_user: bool,
    /// The last hidden browser found that too, so the next one decides.
    seemed_to: bool,
    /// How often a hidden browser was in vain.
    tries: usize,
    pause: Option<Pause>,
}

/// While it lasts, no hidden browser starts.
struct Pause {
    until: Instant,
    why: Why,
}

enum Why {
    /// A network that is slow or away.
    Network,
    /// The next browser makes sure that only the user gets on.
    SecondLook,
    /// This went wrong.
    Failed(String),
}

impl Pause {
    fn after(wait: Duration, error: &CoreError) -> Self {
        Self {
            until: Instant::now() + wait,
            why: match error {
                CoreError::Offline => Why::Network,
                CoreError::Exchange(why) => Why::Failed(why.clone()),
                other => Why::Failed(other.to_string()),
            },
        }
    }
}

impl State {
    /// Notes that only the user seems to get on. A slow network or the
    /// browser's own update can look like that for a moment, so a second time
    /// `again` later decides.
    fn seems_to_need_user(&mut self, again: Duration) -> CoreError {
        if self.seemed_to {
            self.needs_user = true;
            return CoreError::NeedsReauth;
        }
        self.seemed_to = true;
        self.pause = Some(Pause {
            until: Instant::now() + again,
            why: Why::SecondLook,
        });
        CoreError::Offline
    }
}

/// The sign-in of one account.
pub(crate) struct Account {
    browsers: Arc<dyn Browsers>,
    home: Home,
    owner: Owner,
    identity: Identity,
    state: Mutex<State>,
    /// Held by the one browser that may use the profile.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// Ends the browser that runs.
    stop: Notify,
    /// Held by the one hidden browser that runs, whatever account it is for.
    hidden: Arc<tokio::sync::Mutex<()>>,
    /// How many windows are open or about to be.
    windows: AtomicUsize,
    /// The account is removed.
    gone: AtomicBool,
    trial: Option<PathBuf>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Account {
    /// What is there without a browser: a session, or why there is none.
    fn at_hand(&self, rejected: Option<&str>) -> Option<Result<Session>> {
        let state = lock(&self.state);
        if let Some(held) = &state.held
            && held.holds()
            && rejected != Some(held.session.token())
        {
            return Some(Ok(held.session.clone()));
        }
        if self.gone.load(Ordering::SeqCst)
            || self.windows.load(Ordering::SeqCst) > 0
            || state.needs_user
        {
            return Some(Err(CoreError::NeedsReauth));
        }
        let pause = state.pause.as_ref()?;
        (Instant::now() < pause.until).then(|| {
            Err(match &pause.why {
                Why::Network | Why::SecondLook => CoreError::Offline,
                Why::Failed(why) => CoreError::Exchange(why.clone()),
            })
        })
    }

    /// The next request needs a new token.
    #[cfg(test)]
    pub(crate) fn forget(&self) {
        let mut state = lock(&self.state);
        (state.held, state.admitted) = (None, None);
    }

    /// The user asks for a check: a second look doesn't wait any longer. What
    /// went wrong keeps its pause.
    fn look_again(&self) {
        let mut state = lock(&self.state);
        if matches!(&state.pause, Some(pause) if matches!(pause.why, Why::SecondLook)) {
            state.pause = None;
        }
    }

    /// Opens the page without a window for a new token.
    async fn renew(&self, rejected: Option<&str>) -> Result<Session> {
        // Each of the browsers before this one has an end, and no check stands
        // still for waiting its turn.
        let turn = progress::own_limits(self.turn.clone().lock_owned()).await;
        let turn = Turn::from(turn);
        // Another request may have done it meanwhile.
        if let Some(ready) = self.at_hand(rejected) {
            return ready;
        }
        // Without a network nothing starts, and nothing is held against it.
        let ready = async {
            let alone = self.hidden.clone().lock_owned().await;
            let reachable = self.browsers.reachable(self.owner).await;
            reachable.then_some(alone)
        };
        let ready = async {
            tokio::select! {
                ready = ready => ready.ok_or(CoreError::Offline),
                () = self.stop.notified() => Err(CoreError::NeedsReauth),
            }
        };
        let _alone = progress::own_limits(ready).await?;
        // The user may have asked for a window meanwhile.
        if let Some(ready) = self.at_hand(rejected) {
            return ready;
        }
        let limits = self.browsers.limits();
        let Some(kept) = self.home.browser() else {
            // There is no profile.
            lock(&self.state).needs_user = true;
            return Err(CoreError::NeedsReauth);
        };
        // No sign-in would help with this.
        let missing = |why: BrowserMissing| CoreError::Exchange(why.to_string());
        let usable = self.browsers.usable().map_err(missing)?;
        let Some(browser) = usable.iter().find(|browser| browser.kind == kept) else {
            return Err(lock(&self.state).seems_to_need_user(limits.again));
        };
        let mut running = self.start(browser, false, turn)?;
        let outcome = tokio::select! {
            outcome = self.watch_hidden(&mut running, rejected, limits) => outcome,
            () = self.stop.notified() => {
                running.end().await;
                return Err(CoreError::NeedsReauth);
            }
        };
        let _turn = running.end().await;
        let mut state = lock(&self.state);
        match outcome {
            Ok(None) => Err(state.seems_to_need_user(limits.again)),
            Ok(Some(signed_in)) => {
                let session = signed_in.session.clone();
                *state = State {
                    held: Some(signed_in),
                    ..State::default()
                };
                Ok(session)
            }
            Err(CoreError::NeedsReauth) => {
                state.needs_user = true;
                Err(CoreError::NeedsReauth)
            }
            Err(error) => {
                // A network that is slow now is no reason to wait longer.
                let wait = if matches!(error, CoreError::Offline) {
                    PAUSES[0]
                } else {
                    state.tries += 1;
                    PAUSES[state.tries.min(PAUSES.len()) - 1]
                };
                state.pause = Some(Pause::after(wait, &error));
                Err(error)
            }
        }
    }

    fn start(&self, browser: &FoundBrowser, window: bool, turn: Turn) -> Result<Running> {
        start(
            &*self.browsers,
            &self.home,
            self.owner,
            browser,
            window,
            turn,
        )
    }

    /// The page's sign-in, or none when it rests on a page to sign in at.
    async fn watch_hidden(
        &self,
        running: &mut Running,
        rejected: Option<&str>,
        limits: WaitLimits,
    ) -> Result<Option<SignedIn>> {
        let page = running.page()?;
        opened(page, limits).await?;
        let end = Instant::now() + limits.hidden;
        let mut ended = false;
        loop {
            let (place, since) = page.place();
            let rests = match place {
                Place::Elsewhere => since + limits.rest,
                Place::Nowhere | Place::Outlook => end,
            };
            let Ok(event) = tokio::time::timeout_at(rests.min(end), page.next()).await else {
                // A slow network keeps the tab on its way as well.
                if place == Place::Nowhere || !self.browsers.reachable(self.owner).await {
                    return Err(CoreError::Offline);
                }
                return match place {
                    Place::Elsewhere => Ok(None),
                    _ if ended => Err(clock_wrong()),
                    _ => Err(not_understood()),
                };
            };
            match event {
                Event::Request(session) if rejected != Some(session.token()) => {
                    match SignedIn::read(session) {
                        Some(signed_in) if !signed_in.holds() => ended = true,
                        Some(signed_in) if signed_in.identity == self.identity => {
                            return Ok(Some(signed_in));
                        }
                        Some(_) => return Err(CoreError::NeedsReauth),
                        None => {}
                    }
                }
                Event::Request(_) | Event::Opened | Event::Moved => {}
                Event::Unreachable => return Err(CoreError::Offline),
                Event::Closed | Event::Ended => return Err(browser_ended()),
            }
        }
    }

    /// Opens a window for the user to sign in.
    pub(crate) async fn sign_in(&self) -> Result<()> {
        struct Open<'a>(&'a AtomicUsize);
        impl Drop for Open<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.windows.fetch_add(1, Ordering::SeqCst);
        let _open = Open(&self.windows);
        // The user doesn't wait for a hidden browser, which can't do it.
        let turn = self.take_turn().await;
        if self.gone.load(Ordering::SeqCst) {
            return Err(CoreError::NeedsReauth);
        }
        let usable = self.browsers.usable().map_err(missing)?;
        let kept = self.home.browser();
        let same = usable.iter().find(|browser| Some(browser.kind) == kept);
        let browser = match same.or(usable.first()) {
            Some(browser) => browser,
            None => return Err(missing(BrowserMissing::NotInstalled)),
        };
        if same.is_none() {
            // A profile is of no use to another browser.
            self.home.delete()?;
        }
        let mut running = self.start(browser, true, turn)?;
        let outcome = tokio::select! {
            outcome = watch_window(&mut running, self.owner, self.browsers.limits(), self.trial.as_deref()) => outcome,
            () = self.stop.notified() => Err(CoreError::NeedsReauth),
        };
        let _turn = running.end().await;
        let signed_in = outcome?.signed_in;
        if signed_in.identity != self.identity {
            // The profile would open that mailbox from now on.
            lock(&self.state).needs_user = true;
            self.home.delete()?;
            return Err(another_mailbox());
        }
        *lock(&self.state) = State {
            held: Some(signed_in),
            ..State::default()
        };
        Ok(())
    }

    /// Ends the browser that uses the profile, and takes its turn.
    async fn take_turn(&self) -> Turn {
        let mut turn = std::pin::pin!(self.turn.clone().lock_owned());
        loop {
            // One that is only just starting isn't listening yet.
            self.stop.notify_waiters();
            if let Ok(turn) = tokio::time::timeout(Duration::from_millis(250), &mut turn).await {
                return turn.into();
            }
        }
    }

    /// Ends the account's browser and deletes what it left.
    async fn remove(&self) -> Result<()> {
        self.gone.store(true, Ordering::SeqCst);
        lock(&self.state).held = None;
        let _turn = self.take_turn().await;
        Ok(self.home.delete()?)
    }
}

#[async_trait::async_trait]
impl SignIn for Account {
    async fn session(&self, rejected: Option<&str>) -> Result<Session> {
        match self.at_hand(rejected) {
            Some(ready) => ready,
            None => self.renew(rejected).await,
        }
    }

    fn admitted(&self, session: &Session) -> bool {
        lock(&self.state).admitted.as_ref() == Some(session)
    }

    fn admit(&self, session: &Session) {
        lock(&self.state).admitted = Some(session.clone());
    }

    fn trial(&self) -> Option<&Path> {
        self.trial.as_deref()
    }
}

fn start(
    browsers: &dyn Browsers,
    home: &Home,
    owner: Owner,
    browser: &FoundBrowser,
    window: bool,
    turn: Turn,
) -> Result<Running> {
    let site = browsers.site();
    let proxy = proxy_arguments(owner)?;
    home.make(browser.kind)?;
    let started = browsers.start(BrowserStart {
        browser,
        profile: &home.profile(),
        cache: &home.cache,
        window,
        proxy,
    })?;
    Ok(Running {
        page: Some(Page::new(started.stream, site)),
        child: started.child,
        turn: Some(turn),
        limit: browsers.limits().close,
    })
}

/// Waits for the browser's tab.
async fn opened(page: &mut Page, limits: WaitLimits) -> Result<()> {
    let opened = async {
        loop {
            match page.next().await {
                Event::Opened => return Ok(()),
                Event::Ended | Event::Closed => return Err(browser_ended()),
                _ => {}
            }
        }
    };
    match tokio::time::timeout(limits.first_answer, opened).await {
        Ok(opened) => opened,
        Err(_) => Err(no_answer()),
    }
}

/// Watches the window until the user's mailbox opens in it, and this app can
/// read that with the page's token.
async fn watch_window(
    running: &mut Running,
    owner: Owner,
    limits: WaitLimits,
    trial: Option<&Path>,
) -> Result<NewMailbox> {
    let page = running.page()?;
    opened(page, limits).await?;
    let limit = Instant::now() + limits.window;
    let mut refused: Vec<Session> = Vec::new();
    let mut refused_since: Option<Instant> = None;
    let mut waiting: Option<Session> = None;
    let mut ended = false;
    loop {
        // The page goes on while its token is tried, as its requests wait for
        // this app.
        let tried = waiting.clone();
        let mut check = std::pin::pin!(async {
            match &tried {
                Some(session) => Client::settings(owner, session, trial).await,
                None => std::future::pending().await,
            }
        });
        let answer = loop {
            let end = refused_since.map_or(limit, |since| limit.min(since + limits.refused));
            tokio::select! {
                answer = &mut check => break answer,
                event = page.next() => match event {
                    Event::Request(session) if tried.is_none() && !refused.contains(&session) => {
                        waiting = Some(session);
                        break Ok(None);
                    }
                    // The page goes on with a token that was turned down.
                    Event::Request(session) if refused.contains(&session) && !page.elsewhere() => {
                        refused_since.get_or_insert_with(Instant::now);
                    }
                    // The page has let that token go, and the user signs in.
                    Event::Moved if page.elsewhere() => refused_since = None,
                    // The user reads what the window says of the network.
                    Event::Request(_) | Event::Opened | Event::Moved | Event::Unreachable => {}
                    // As the user closed it.
                    Event::Closed | Event::Ended => return Err(CoreError::NeedsReauth),
                },
                () = tokio::time::sleep_until(end) => {
                    return Err(match refused_since {
                        Some(_) if ended => clock_wrong(),
                        Some(_) => not_understood(),
                        None => took_too_long(),
                    });
                }
            }
        };
        let Some(session) = tried.clone() else {
            continue;
        };
        waiting = None;
        match answer {
            Ok(settings) => {
                let signed_in = settings.zip(SignedIn::read(session.clone()));
                match signed_in {
                    Some((settings, signed_in)) if signed_in.holds() => {
                        return Ok(NewMailbox {
                            signed_in,
                            settings,
                        });
                    }
                    signed_in => ended = signed_in.is_some(),
                }
                refused.push(session);
                if !page.elsewhere() {
                    refused_since.get_or_insert_with(Instant::now);
                }
            }
            // The page sends the token again with its next request.
            Err(error) => tracing::debug!(%error, "a sign-in couldn't be tried"),
        }
    }
}

/// A mailbox the user signed in to that is no account yet. Dropped, it leaves
/// nothing.
pub(crate) struct Added {
    pub(crate) mailbox: NewMailbox,
    home: Home,
    sign_ins: Arc<Shared>,
    _turn: Turn,
}

impl Added {
    /// Makes this the sign-in of the account `config`.
    pub(crate) async fn keep(self, config: &AccountConfig) -> Result<()> {
        let home = self.sign_ins.home(&config.id.to_string());
        home.take(&self.home)?;
        let account = self.sign_ins.account(config)?;
        lock(&account.state).held = Some(self.mailbox.signed_in.clone());
        Ok(())
    }
}

struct Shared {
    browsers: Arc<dyn Browsers>,
    data: PathBuf,
    cache: PathBuf,
    accounts: Mutex<HashMap<i64, Arc<Account>>>,
    /// See [`Account::hidden`].
    hidden: Arc<tokio::sync::Mutex<()>>,
    /// See [`settings::trial_file`].
    trial: Option<PathBuf>,
}

impl Shared {
    fn home(&self, name: &str) -> Home {
        Home {
            data: self.data.join(name),
            cache: self.cache.join(name),
        }
    }

    fn account(&self, config: &AccountConfig) -> Result<Arc<Account>> {
        let identity = Identity::parse(&config.username).ok_or(CoreError::NeedsReauth)?;
        let mut accounts = lock(&self.accounts);
        let account = accounts.entry(config.id).or_insert_with(|| {
            Arc::new(Account {
                browsers: self.browsers.clone(),
                home: self.home(&config.id.to_string()),
                owner: config.proxy_owner(),
                identity,
                state: Mutex::default(),
                turn: Arc::default(),
                stop: Notify::new(),
                hidden: self.hidden.clone(),
                windows: AtomicUsize::new(0),
                gone: AtomicBool::new(false),
                trial: self.trial.clone(),
            })
        });
        Ok(account.clone())
    }
}

/// The browser sign-ins of all accounts.
pub(crate) struct SignIns {
    shared: Arc<Shared>,
    adding: Arc<tokio::sync::Mutex<()>>,
}

/// The name of the profile a mailbox is added with.
const NEW: &str = "new";

impl SignIns {
    pub(crate) fn new(browsers: Arc<dyn Browsers>, paths: &Paths) -> Self {
        Self::of_build(browsers, paths, settings::trial_file(paths))
    }

    pub(crate) fn trial(&self) -> bool {
        self.shared.trial.is_some()
    }

    /// The same in a build for a trial, which has a file, or in any other.
    pub(crate) fn of_build(
        browsers: Arc<dyn Browsers>,
        paths: &Paths,
        trial: Option<PathBuf>,
    ) -> Self {
        let shared = Arc::new(Shared {
            browsers,
            data: paths.data_dir.join("outlook-web"),
            cache: paths.cache_dir.join("outlook-web"),
            accounts: Mutex::default(),
            hidden: Arc::default(),
            trial,
        });
        // An adding that this app didn't live to see the end of.
        if let Err(error) = shared.home(NEW).delete() {
            tracing::warn!(%error, "a browser profile that no account has is left");
        }
        Self {
            shared,
            adding: Arc::default(),
        }
    }

    /// The sign-in of the account `config`.
    pub(crate) fn of(&self, config: &AccountConfig) -> Result<Arc<Account>> {
        self.shared.account(config)
    }

    /// The user asks for a check of these accounts, or of all (see
    /// [`Account::look_again`]).
    pub(crate) fn look_again(&self, ids: Option<&[i64]>) {
        for (id, account) in &*lock(&self.shared.accounts) {
            if ids.is_none_or(|ids| ids.contains(id)) {
                account.look_again();
            }
        }
    }

    /// Opens a window for the user to sign in to a mailbox that is no account
    /// yet.
    pub(crate) async fn add(&self) -> Result<Added> {
        let mut turn = Turn::from(self.adding.clone().lock_owned().await);
        let browsers = &*self.shared.browsers;
        let usable = browsers.usable().map_err(missing)?;
        let browser = usable
            .first()
            .ok_or_else(|| missing(BrowserMissing::NotInstalled))?;
        let home = self.shared.home(NEW);
        home.delete()?;
        turn.leaves = Some(home.clone());
        let mut running = start(browsers, &home, Owner::App, browser, true, turn)?;
        let outcome = watch_window(
            &mut running,
            Owner::App,
            browsers.limits(),
            self.shared.trial.as_deref(),
        )
        .await;
        let Some(turn) = running.end().await else {
            return Err(browser_ended());
        };
        Ok(Added {
            mailbox: outcome?,
            home,
            sign_ins: self.shared.clone(),
            _turn: turn,
        })
    }

    /// Ends the browser of the account `id` and deletes its sign-in.
    pub(crate) async fn remove(&self, id: i64) -> Result<()> {
        let account = lock(&self.shared.accounts).remove(&id);
        match account {
            Some(account) => account.remove().await,
            None => Ok(self.shared.home(&id.to_string()).delete()?),
        }
    }

    #[cfg(test)]
    pub(crate) fn profile(&self, id: i64) -> PathBuf {
        self.shared.home(&id.to_string()).profile()
    }
}

/// Whether this computer has a browser that can open Outlook on the web for
/// this app, or why not.
pub fn browser_usable() -> std::result::Result<(), BrowserMissing> {
    installed::browsers().map(|_| ())
}
