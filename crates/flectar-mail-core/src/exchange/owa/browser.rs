//! Signing in to Outlook on the web in a browser of its own.
//!
//! The user signs in on Microsoft's page, in the Chrome, Edge or Chromium
//! this computer has, with a profile made for the account. The app never sees
//! the password. It watches the page's requests over Chrome's debugging pipe,
//! which only this app holds the other end of, and takes the token the page
//! sends to the mailbox. The token stays in memory; the profile keeps the
//! sign-in as a browser does.
//!
//! In the background the page is opened without a window, which is enough
//! while Microsoft still knows the sign-in. A window opens only when the user
//! asks to sign in (see [`Browser::sign_in`]).

use super::{Client, Session, SignIn};
use crate::error::{CoreError, Result};
use crate::models::AccountConfig;
use crate::net::proxy::Owner;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, timeout, timeout_at};

#[cfg(test)]
pub(crate) mod tests;

const START: &str = "https://outlook.office.com/mail/";
/// A token this close to its end isn't used any more. The page renews its own
/// five minutes before the end.
const MARGIN_MS: i64 = 4 * 60_000;
/// How long a page without a window, and one the user signs in to, may take.
/// Whoever refreshes the mail waits for the first, so it is shorter than the
/// app waits for a refresh.
const HIDDEN: Duration = Duration::from_secs(30);
const VISIBLE: Duration = Duration::from_secs(10 * 60);
/// How long the browser may take to save its profile and close.
const CLOSING: Duration = Duration::from_secs(5);
/// The largest message read from the browser. Page contents aren't asked for.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// Whose mailbox a sign-in opens: the organization and the user in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub(crate) tenant: String,
    pub(crate) user: String,
}

/// Kept as the user name of the account.
impl std::fmt::Display for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.tenant, self.user)
    }
}

impl Identity {
    pub(crate) fn parse(username: &str) -> Option<Self> {
        let (tenant, user) = username.trim().split_once('/')?;
        (!tenant.is_empty() && !user.is_empty()).then(|| Self {
            tenant: tenant.to_owned(),
            user: user.to_owned(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SignedIn {
    pub(crate) identity: Identity,
    /// The user's sign-in name, mostly their address.
    pub(crate) name: Option<String>,
}

pub(crate) trait Pipe: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Pipe for T {}

/// A running browser. It ends when this is dropped.
pub(crate) struct Running {
    pipe: Box<dyn Pipe>,
    _child: Option<tokio::process::Child>,
}

/// What a sign-in needs of the world, which tests stand in for.
#[async_trait::async_trait]
pub(crate) trait Host: Send + Sync {
    fn open(&self, profile: &Path, hidden: bool) -> Result<Running>;
    /// Whether the mailbox opens with `session`.
    async fn opens(&self, owner: Owner, session: &Session) -> Result<bool>;
}

#[derive(Default)]
struct State {
    session: Option<(Session, i64)>,
    identity: Option<Identity>,
    /// The page without a window asked for the user. Nothing changes until
    /// they sign in, so it isn't opened again before that.
    needs_user: bool,
}

/// The sign-in of one account.
pub(crate) struct Browser {
    host: Arc<dyn Host>,
    owner: Owner,
    profile: PathBuf,
    start: String,
    state: tokio::sync::Mutex<State>,
}

impl Browser {
    /// `identity` is the one the account was added with. Another user's
    /// sign-in is refused, so two mailboxes never mix.
    pub(crate) fn new(
        host: Arc<dyn Host>,
        owner: Owner,
        profile: PathBuf,
        address: Option<&str>,
        identity: Option<Identity>,
    ) -> Result<Self> {
        let mut start = url::Url::parse(START)
            .map_err(|error| CoreError::Other(format!("invalid built-in address: {error}")))?;
        // Leads past Microsoft's own page to the organization's.
        if let Some((_, domain)) = address.and_then(|address| address.rsplit_once('@')) {
            start
                .query_pairs_mut()
                .append_pair("realm", domain)
                .append_pair("login_hint", address.unwrap_or_default());
        }
        Ok(Self {
            host,
            owner,
            profile,
            start: start.into(),
            state: tokio::sync::Mutex::new(State {
                identity,
                ..State::default()
            }),
        })
    }

    /// Opens a window for the user to sign in, and waits until the mailbox
    /// opens or the window is closed.
    pub(crate) async fn sign_in(&self) -> Result<SignedIn> {
        let mut state = self.state.lock().await;
        self.renew(&mut state, None, false)
            .await?
            .ok_or(CoreError::NeedsReauth)
    }

    async fn renew(
        &self,
        state: &mut State,
        rejected: Option<&str>,
        hidden: bool,
    ) -> Result<Option<SignedIn>> {
        state.session = None;
        let Some((session, expires_ms)) = self.capture(rejected, hidden).await? else {
            return Ok(None);
        };
        let claims = claims(session.token()).unwrap_or_default();
        let own = |name: &str| claims[name].as_str().map(str::to_owned);
        let (Some(tenant), Some(user)) = (own("tid"), own("oid").or_else(|| own("puid"))) else {
            return Err(CoreError::Auth(
                "the sign-in doesn't say whose mailbox it opens".into(),
            ));
        };
        let identity = Identity { tenant, user };
        match &state.identity {
            Some(known) if *known != identity => {
                return Err(CoreError::Auth(
                    "you signed in to another mailbox than this account's".into(),
                ));
            }
            _ => state.identity = Some(identity.clone()),
        }
        state.session = Some((session, expires_ms));
        state.needs_user = false;
        Ok(Some(SignedIn {
            identity,
            name: own("upn").or_else(|| own("unique_name")),
        }))
    }

    /// The first session of the page that opens the mailbox. `None` when the
    /// time is over or the window was closed.
    async fn capture(
        &self,
        rejected: Option<&str>,
        hidden: bool,
    ) -> Result<Option<(Session, i64)>> {
        let until = Instant::now() + if hidden { HIDDEN } else { VISIBLE };
        let mut page = Page::new(self.host.open(&self.profile, hidden)?, &self.start);
        let mut seen: HashSet<String> = rejected.into_iter().map(str::to_owned).collect();
        page.begin().await?;
        let found = loop {
            let session = match timeout_at(until, page.next_session()).await {
                Err(_) | Ok(Ok(None)) => break Ok(None),
                Ok(Ok(Some(session))) => session,
                Ok(Err(error)) => break Err(error),
            };
            if !seen.insert(session.token().to_owned()) {
                continue;
            }
            // One that doesn't say when it ends is used for half an hour.
            let now = crate::models::now_ms();
            let expires_ms = claims(session.token())
                .and_then(|claims| claims["exp"].as_i64())
                .map_or(now + 30 * 60_000, |seconds| seconds.saturating_mul(1000));
            if expires_ms - now <= MARGIN_MS {
                continue;
            }
            match self.host.opens(self.owner, &session).await {
                Ok(true) => break Ok(Some((session, expires_ms))),
                // The page has tokens for other services too.
                Ok(false) => {}
                Err(error) => break Err(error),
            }
        };
        page.close().await;
        found
    }
}

#[async_trait::async_trait]
impl SignIn for Browser {
    async fn session(&self, rejected: Option<&str>) -> Result<Session> {
        let mut state = self.state.lock().await;
        if let Some((session, expires_ms)) = &state.session
            && Some(session.token()) != rejected
            && expires_ms - crate::models::now_ms() > MARGIN_MS
        {
            return Ok(session.clone());
        }
        if !state.needs_user && self.renew(&mut state, rejected, true).await?.is_none() {
            state.needs_user = true;
        }
        match &state.session {
            Some((session, _)) => Ok(session.clone()),
            None => Err(CoreError::NeedsReauth),
        }
    }
}

/// What a token says of itself. The server checks it; here it only tells
/// whose it is and until when.
fn claims(token: &str) -> Option<Value> {
    let part = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The browser's side of the debugging pipe: JSON messages, each ended by a
/// zero byte.
struct Page {
    running: Running,
    start: String,
    buffer: Vec<u8>,
    /// How much of `buffer` has no end of a message in it.
    searched: usize,
    last_id: u64,
    /// The request that opens the page, once a tab is there.
    navigation: Option<u64>,
}

fn broken() -> CoreError {
    CoreError::Auth("the browser for the sign-in didn't answer as expected".into())
}

impl Page {
    fn new(running: Running, start: &str) -> Self {
        Self {
            running,
            start: start.to_owned(),
            buffer: Vec::new(),
            searched: 0,
            last_id: 0,
            navigation: None,
        }
    }

    async fn send(&mut self, tab: Option<&str>, method: &str, params: Value) -> Result<u64> {
        self.last_id += 1;
        let mut message = json!({ "id": self.last_id, "method": method, "params": params });
        if let Some(tab) = tab {
            message["sessionId"] = tab.into();
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        // It fails once the window is closed, which reading then finds.
        let _ = self.running.pipe.write_all(&bytes).await;
        Ok(self.last_id)
    }

    /// Every tab, frame and worker waits until its requests are watched.
    async fn watch(&mut self, tab: Option<&str>) -> Result<()> {
        let params = json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true });
        self.send(tab, "Target.setAutoAttach", params).await?;
        Ok(())
    }

    async fn begin(&mut self) -> Result<()> {
        self.watch(None).await
    }

    /// The next message, or `None` once the browser is closed. Dropping this
    /// before it is done loses nothing.
    async fn message(&mut self) -> Result<Option<Value>> {
        loop {
            if let Some(at) = self.buffer[self.searched..].iter().position(|b| *b == 0) {
                let end = self.searched + at;
                let message = serde_json::from_slice(&self.buffer[..end]).map_err(|_| broken());
                self.buffer.drain(..=end);
                self.searched = 0;
                return message.map(Some);
            }
            self.searched = self.buffer.len();
            if self.searched > MAX_MESSAGE {
                return Err(broken());
            }
            match self.running.pipe.read_buf(&mut self.buffer).await {
                Ok(0) | Err(_) => return Ok(None),
                Ok(_) => {}
            }
        }
    }

    /// The session of the next request to the mailbox that carries one.
    async fn next_session(&mut self) -> Result<Option<Session>> {
        while let Some(message) = self.message().await? {
            if message["id"].as_u64().is_some() && message["id"].as_u64() == self.navigation {
                let failed = message["result"]["errorText"].as_str();
                // A page that leads on right away ends its first load itself.
                if failed.is_some_and(|text| text != "net::ERR_ABORTED") {
                    return Err(CoreError::Offline);
                }
                continue;
            }
            match message["method"].as_str() {
                Some("Target.attachedToTarget") => self.attached(&message["params"]).await?,
                Some("Network.requestWillBeSent") => {
                    if let Some(session) = session_of(&message["params"]["request"]) {
                        return Ok(Some(session));
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    async fn attached(&mut self, params: &Value) -> Result<()> {
        let Some(tab) = params["sessionId"].as_str() else {
            return Err(broken());
        };
        self.send(Some(tab), "Network.enable", json!({})).await?;
        self.watch(Some(tab)).await?;
        self.send(Some(tab), "Runtime.runIfWaitingForDebugger", json!({}))
            .await?;
        if self.navigation.is_none() && params["targetInfo"]["type"] == "page" {
            let params = json!({ "url": self.start });
            self.navigation = Some(self.send(Some(tab), "Page.navigate", params).await?);
        }
        Ok(())
    }

    /// Lets the browser save the sign-in in its profile.
    async fn close(mut self) {
        let _ = timeout(CLOSING, async {
            self.send(None, "Browser.close", json!({})).await?;
            while self.message().await?.is_some() {}
            Ok::<_, CoreError>(())
        })
        .await;
        if let Some(child) = &mut self.running._child {
            let _ = timeout(CLOSING, child.wait()).await;
        }
    }
}

/// The session of a request the page sends to the mailbox. Published
/// calendars are at `/owa/` too, with a token that opens no mailbox.
fn session_of(request: &Value) -> Option<Session> {
    let url = url::Url::parse(request["url"].as_str()?).ok()?;
    let path = url.path().to_ascii_lowercase();
    if !path.starts_with("/owa/") || path.starts_with("/owa/published/") {
        return None;
    }
    let headers = request["headers"].as_object()?;
    let header = |wanted: &str| {
        headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(wanted))
            .and_then(|(_, value)| value.as_str())
    };
    let (scheme, token) = header("authorization")?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let anchor = header("x-anchormailbox").map(str::to_owned);
    let origin = url.origin().ascii_serialization();
    Session::new(&origin, token.trim().to_owned(), anchor).ok()
}

/// The browser of this computer.
pub(crate) struct Installed;

/// Where a browser that can do this may be.
#[cfg(all(unix, desktop))]
fn browsers() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let folders = [Some(PathBuf::from("/")), home];
        let apps = [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "Chromium.app/Contents/MacOS/Chromium",
        ];
        return apps
            .iter()
            .flat_map(|app| {
                let folders = folders.iter().flatten();
                folders.map(move |folder| folder.join("Applications").join(app))
            })
            .collect();
    }
    let names = [
        "google-chrome-stable",
        "google-chrome",
        "microsoft-edge-stable",
        "microsoft-edge",
        "chromium",
        "chromium-browser",
    ];
    let path = std::env::var_os("PATH").unwrap_or_default();
    let folders: Vec<_> = std::env::split_paths(&path).collect();
    names
        .iter()
        .flat_map(|name| folders.iter().map(move |folder| folder.join(name)))
        .collect()
}

#[async_trait::async_trait]
impl Host for Installed {
    #[cfg(all(unix, desktop))]
    fn open(&self, profile: &Path, hidden: bool) -> Result<Running> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::DirBuilderExt;

        let program = browsers()
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| {
                CoreError::Auth(
                    "signing in to Outlook on the web needs Google Chrome, Microsoft Edge or Chromium"
                        .into(),
                )
            })?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(profile)?;
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        let mut command = tokio::process::Command::new(program);
        let mut data = std::ffi::OsString::from("--user-data-dir=");
        data.push(profile);
        command
            .arg(data)
            .args([
                "--remote-debugging-pipe",
                "--no-first-run",
                "--no-default-browser-check",
                "--hide-crash-restore-bubble",
            ])
            .args(hidden.then_some("--headless=new"))
            .arg("about:blank")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let theirs_fd = theirs.as_raw_fd();
        // SAFETY: between fork and exec only fcntl and dup2 run, which are
        // async-signal-safe, on a descriptor that `theirs` keeps open. Chrome
        // reads its commands from descriptor 3 and answers on 4. The copy
        // first moves out of their way, as `theirs` could be one of them.
        unsafe {
            command.pre_exec(move || {
                let copy = libc::fcntl(theirs_fd, libc::F_DUPFD_CLOEXEC, 10);
                if copy < 0 || libc::dup2(copy, 3) < 0 || libc::dup2(copy, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        // Reading ends with the browser only if no copy of its end is left.
        drop(theirs);
        Ok(Running {
            pipe: Box::new(tokio::net::UnixStream::from_std(ours)?),
            _child: Some(child),
        })
    }

    #[cfg(not(all(unix, desktop)))]
    fn open(&self, _profile: &Path, _hidden: bool) -> Result<Running> {
        Err(CoreError::Auth(
            "signing in to Outlook on the web isn't available on this system yet".into(),
        ))
    }

    async fn opens(&self, owner: Owner, session: &Session) -> Result<bool> {
        Client::opens(owner, session).await
    }
}

/// The sign-ins of the accounts. A profile takes one browser at a time, so all
/// workers of an account share its one.
pub(crate) struct SignIns {
    host: Arc<dyn Host>,
    /// Holds a profile for each account, named by its number.
    folder: PathBuf,
    open: std::sync::Mutex<HashMap<i64, Arc<Browser>>>,
    /// One account is added at a time.
    adding: tokio::sync::Mutex<()>,
}

/// A sign-in of an account that isn't stored yet.
pub(crate) struct Added<'a> {
    pub(crate) signed_in: SignedIn,
    sign_ins: &'a SignIns,
    browser: Browser,
    _one: tokio::sync::MutexGuard<'a, ()>,
}

/// Where the profile of an account that is being added is.
const NEW: &str = "new";

impl SignIns {
    pub(crate) fn new(host: Arc<dyn Host>, paths: &crate::config::Paths) -> Self {
        Self {
            host,
            folder: paths.data_dir.join("outlook-web"),
            open: std::sync::Mutex::default(),
            adding: tokio::sync::Mutex::default(),
        }
    }

    pub(crate) fn profile(&self, account_id: i64) -> PathBuf {
        self.folder.join(account_id.to_string())
    }

    /// The sign-in of the account `config`.
    pub(crate) fn of(&self, config: &AccountConfig) -> Result<Arc<Browser>> {
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(browser) = open.get(&config.id) {
            return Ok(browser.clone());
        }
        // An account that doesn't say whose it is could open anyone's.
        let identity = Identity::parse(&config.username)
            .ok_or_else(|| CoreError::Auth("the account names no mailbox to sign in to".into()))?;
        let browser = Arc::new(Browser::new(
            self.host.clone(),
            config.proxy_owner(),
            self.profile(config.id),
            Some(&config.email),
            Some(identity),
        )?);
        open.insert(config.id, browser.clone());
        Ok(browser)
    }

    /// Has the user sign in to the mailbox of `address`, which is about to be
    /// added.
    pub(crate) async fn add(&self, address: &str) -> Result<Added<'_>> {
        let one = self.adding.lock().await;
        let profile = self.folder.join(NEW);
        // What an account that wasn't added in the end left.
        remove(&profile).await?;
        let browser = Browser::new(
            self.host.clone(),
            Owner::App,
            profile.clone(),
            Some(address),
            None,
        )?;
        match browser.sign_in().await {
            Ok(signed_in) => Ok(Added {
                signed_in,
                sign_ins: self,
                browser,
                _one: one,
            }),
            Err(error) => {
                let _ = remove(&profile).await;
                Err(error)
            }
        }
    }

    /// Forgets the sign-in of a removed account, with its profile.
    pub(crate) async fn remove(&self, account_id: i64) -> Result<()> {
        self.open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&account_id);
        remove(&self.profile(account_id)).await
    }
}

impl Added<'_> {
    /// Gives the sign-in to the account `config`, now that it is stored. The
    /// session goes along: some organizations have a browser forget the
    /// sign-in once it closes, so its profile alone wouldn't do.
    pub(crate) async fn keep(self, config: &AccountConfig) -> Result<()> {
        let own = self.sign_ins.of(config)?;
        own.state.lock().await.session = self.browser.state.lock().await.session.take();
        let kept = self.sign_ins.profile(config.id);
        remove(&kept).await?;
        // A stand-in browser makes no profile.
        match tokio::fs::rename(&self.browser.profile, &kept).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

async fn remove(profile: &Path) -> Result<()> {
    match tokio::fs::remove_dir_all(profile).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}
