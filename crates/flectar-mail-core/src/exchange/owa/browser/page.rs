//! Outlook on the web in a tab of a browser this app started, over the
//! DevTools protocol: <https://chromedevtools.github.io/devtools-protocol/>.
//!
//! The browser reports the requests that match [`patterns`] and nothing else
//! that a page asks for. It compares them itself. It also says where each tab
//! is, so this app sees the addresses and titles of the pages, but nothing that
//! is typed into them.

use super::super::{HOSTS, Session};
use crate::error::Result;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::time::Instant;

/// The most one message of the browser may hold. The page's requests come
/// with their bodies, such as a draft with a picture in it.
const MESSAGE_LIMIT: usize = 64 * 1024 * 1024;

pub(super) trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// What the tab opens, and whose requests are reported.
#[derive(Debug, Clone)]
pub(crate) struct Site {
    pub(super) start: String,
    pub(super) origins: Vec<String>,
    /// Makes a session of a request's address, token and mailbox.
    pub(super) session: fn(&str, String, Option<String>) -> Result<Session>,
}

impl Site {
    pub(super) fn outlook() -> Self {
        Self {
            // It leads on to Outlook's newer address.
            start: "https://outlook.office.com/mail/".into(),
            origins: HOSTS.map(|host| format!("https://{host}")).into(),
            session: Session::new,
        }
    }

    /// The requests to report: those of Outlook's own pages and workers to
    /// its service, which this app talks to as well.
    fn patterns(&self) -> Value {
        let kinds = self.origins.iter().flat_map(|origin| {
            // A script's request has the first type and, by the protocol's
            // documents, may have the second.
            ["XHR", "Fetch"].map(|kind| {
                json!({
                    "urlPattern": format!("{origin}/owa/*service.svc*"),
                    "resourceType": kind,
                })
            })
        });
        Value::Array(kinds.collect())
    }

    fn place(&self, url: &str) -> Place {
        let Ok(url) = url::Url::parse(url) else {
            return Place::Nowhere;
        };
        let origin = url.origin().ascii_serialization();
        match url.scheme() {
            "https" | "http" if self.origins.contains(&origin) => Place::Outlook,
            "https" | "http" => Place::Elsewhere,
            _ => Place::Nowhere,
        }
    }
}

/// Where the tab is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    /// It hasn't been anywhere yet.
    Nowhere,
    Outlook,
    /// Any other page, such as one to sign in at.
    Elsewhere,
}

#[derive(Debug)]
pub(super) enum Event {
    /// The tab is there, so the browser takes commands.
    Opened,
    /// A request of the page to Outlook's service carried this.
    Request(Session),
    /// A tab went to another page.
    Moved,
    /// The first page couldn't be reached.
    Unreachable,
    /// The last tab was closed.
    Closed,
    /// The browser ended or doesn't speak the protocol.
    Ended,
}

pub(super) struct Page {
    site: Site,
    reader: ReadHalf<Box<dyn Stream>>,
    writer: WriteHalf<Box<dyn Stream>>,
    input: Vec<u8>,
    /// How much of `input` holds no end of a message.
    searched: usize,
    output: VecDeque<u8>,
    last_id: u64,
    /// The commands that the first page waits for, and its session.
    clearing: Vec<u64>,
    first_session: String,
    /// The command that opens the first page.
    navigation: Option<u64>,
    /// The tabs by their ids, with where each is. The user may sign in in a
    /// second one that the page opens.
    tabs: HashMap<String, Place>,
    /// The tab that opens the first page, and since when it is where it is.
    first: Option<String>,
    moved: Instant,
}

impl Page {
    pub(super) fn new(stream: Box<dyn Stream>, site: Site) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        let mut page = Self {
            site,
            reader,
            writer,
            input: Vec::new(),
            searched: 0,
            output: VecDeque::new(),
            last_id: 0,
            clearing: Vec::new(),
            first_session: String::new(),
            navigation: None,
            tabs: HashMap::new(),
            first: None,
            moved: Instant::now(),
        };
        let kinds = |kinds: &[&str]| {
            let mut filter: Vec<_> = kinds.iter().map(|kind| json!({ "type": kind })).collect();
            filter.push(json!({ "exclude": true }));
            filter
        };
        page.send(
            None,
            "Target.setDiscoverTargets",
            json!({ "discover": true, "filter": kinds(&["page"]) }),
        );
        // A page's requests can come from its workers. Each waits until its
        // requests are reported.
        page.send(
            None,
            "Target.setAutoAttach",
            json!({
                "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true,
                "filter": kinds(&["page", "service_worker", "shared_worker"]),
            }),
        );
        // A hidden browser opens a tab only in a window of its own.
        page.send(
            None,
            "Target.createTarget",
            json!({ "url": "about:blank", "newWindow": true }),
        );
        page
    }

    /// Where the tab is, and since when.
    pub(super) fn place(&self) -> (Place, Instant) {
        let first = self.first.as_ref().and_then(|id| self.tabs.get(id));
        (first.copied().unwrap_or(Place::Nowhere), self.moved)
    }

    /// Whether a tab is at another page than Outlook's, as while the user signs
    /// in.
    pub(super) fn elsewhere(&self) -> bool {
        self.tabs.values().any(|place| *place == Place::Elsewhere)
    }

    /// Asks the browser to close, which keeps its cookies on the disk.
    pub(super) fn close(&mut self) {
        self.send(None, "Browser.close", json!({}));
    }

    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> u64 {
        self.last_id += 1;
        let mut message = json!({ "id": self.last_id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        self.output.extend(message.to_string().as_bytes());
        // Each message ends with a zero byte.
        self.output.push_back(0);
        self.last_id
    }

    /// The next thing that happens. It may be dropped at any time and asked
    /// for again.
    pub(super) async fn next(&mut self) -> Event {
        loop {
            while let Some(message) = self.message() {
                let Ok(message) = serde_json::from_slice(&message) else {
                    return Event::Ended;
                };
                if let Some(event) = self.take(message) {
                    return event;
                }
            }
            if self.input.len() > MESSAGE_LIMIT {
                return Event::Ended;
            }
            let moved = tokio::select! {
                read = self.reader.read_buf(&mut self.input) => read,
                written = self.writer.write_buf(&mut self.output), if !self.output.is_empty() => written,
            };
            if !moved.is_ok_and(|bytes| bytes > 0) {
                return Event::Ended;
            }
        }
    }

    /// The next whole message that came.
    fn message(&mut self) -> Option<Vec<u8>> {
        let end = self.input[self.searched..].iter().position(|b| *b == 0);
        let Some(end) = end.map(|at| self.searched + at) else {
            self.searched = self.input.len();
            return None;
        };
        let rest = self.input.split_off(end + 1);
        let mut message = std::mem::replace(&mut self.input, rest);
        message.pop();
        self.searched = 0;
        Some(message)
    }

    fn take(&mut self, message: Value) -> Option<Event> {
        let params = &message["params"];
        let target = &params["targetInfo"];
        match message["method"].as_str() {
            Some("Target.attachedToTarget") => {
                let session = params["sessionId"].as_str()?;
                let first = target["type"] == "page" && self.first.is_none();
                self.report(session);
                if first {
                    self.first = target["targetId"].as_str().map(str::to_owned);
                    self.moved = Instant::now();
                    self.clear(session);
                    return Some(Event::Opened);
                }
                None
            }
            Some("Fetch.requestPaused") => {
                let session = message["sessionId"].as_str()?;
                let request = json!({ "requestId": params["requestId"] });
                self.send(Some(session), "Fetch.continueRequest", request);
                carried(&params["request"], &self.site).map(Event::Request)
            }
            Some("Target.targetCreated" | "Target.targetInfoChanged") => {
                let id = target["targetId"].as_str()?;
                let place = self.site.place(target["url"].as_str().unwrap_or_default());
                self.tabs.insert(id.to_owned(), place);
                if self.first.as_deref() == Some(id) {
                    // It says so for a new title too, and a page that goes on
                    // to another one of the same site isn't at rest either.
                    self.moved = Instant::now();
                }
                Some(Event::Moved)
            }
            Some("Target.targetDestroyed") => {
                self.tabs.remove(params["targetId"].as_str()?);
                self.tabs.is_empty().then_some(Event::Closed)
            }
            None if !self.clearing.is_empty() => {
                let id = message["id"].as_u64()?;
                self.clearing.retain(|waits| *waits != id);
                if self.clearing.is_empty() {
                    self.open();
                }
                None
            }
            None if self.navigation.is_some() && message["id"].as_u64() == self.navigation => {
                let error = message["result"]["errorText"].as_str()?;
                // Another page took the place of this one.
                (error != "net::ERR_ABORTED").then_some(Event::Unreachable)
            }
            _ => None,
        }
    }

    /// Has the requests of the page or worker of `session` reported, and lets
    /// it go on.
    fn report(&mut self, session: &str) {
        let session = Some(session);
        self.send(
            session,
            "Fetch.enable",
            json!({ "patterns": self.site.patterns() }),
        );
        self.send(session, "Runtime.runIfWaitingForDebugger", json!({}));
    }

    /// Readies the browser for the first page in the tab of `session`.
    fn clear(&mut self, session: &str) {
        // A service worker kept from an earlier start sends its first request
        // before the browser can report it. The page adds it again.
        for origin in self.site.origins.clone() {
            let cleared = self.send(
                Some(session),
                "Storage.clearDataForOrigin",
                json!({ "origin": origin, "storageTypes": "service_workers" }),
            );
            self.clearing.push(cleared);
        }
        self.first_session = session.to_owned();
    }

    /// Opens the first page.
    fn open(&mut self) {
        let session = self.first_session.clone();
        let page = json!({ "url": self.site.start });
        self.navigation = Some(self.send(Some(&session), "Page.navigate", page));
    }
}

/// What `request` of the page carried, if it was one that is signed in.
fn carried(request: &Value, site: &Site) -> Option<Session> {
    let header = |wanted: &str| {
        let mut headers = request["headers"].as_object()?.iter();
        let (_, value) = headers.find(|(name, _)| name.eq_ignore_ascii_case(wanted))?;
        value.as_str().map(str::trim)
    };
    let (scheme, token) = header("authorization")?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.trim().is_empty() {
        return None;
    }
    let anchor = header("x-anchormailbox").map(str::to_owned);
    (site.session)(request["url"].as_str()?, token.trim().to_owned(), anchor).ok()
}
