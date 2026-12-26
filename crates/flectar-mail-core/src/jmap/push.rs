//! One push connection for each JMAP sign-in (RFC 8620 section 7.3).
//!
//! A server pushes the changes to every account a sign-in reaches over one
//! event source, and RFC 8620 asks clients to hold a single connection to
//! it. So the worker of an account and those of the shared mailboxes it opens
//! listen to the one hub of their sign-in, which holds the connection while
//! any of them listens, and each takes the changes to what it follows.

use crate::connectivity::Returned;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::sync::engine::SyncCtx;
use crate::sync::pacing;
use crate::waiting::large_step;
use futures::StreamExt;
use jmap_client::event_source::Changes;
use jmap_client::event_source::parser::{Event, EventParser, EventType};
use jmap_client::{DataType, PushObject};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot, watch};
use tokio::time::Instant;

/// The ping asked of the server, in seconds. A server may keep pings within
/// bounds of its own, but can't have a minimum above 30 seconds nor a
/// maximum below 300, so it sends them as asked. Under a minute, as reverse
/// proxies such as nginx end a response that sent nothing for that long by
/// default.
const PING: u32 = 30;
/// How long a connection may stay silent: two pings missed, and some to
/// spare. Until its first ping, those asked for; after, those it said.
const FIRST_SILENCE: Duration = Duration::from_secs(2 * PING as u64 + SPARE.as_secs());
const SPARE: Duration = Duration::from_secs(30);
/// How late a ping may come once the network came back.
const PING_SPARE: Duration = Duration::from_secs(5);
/// How long a connection that the server ends after each change may stay
/// silent. Behind a proxy that holds what the server sends until the end,
/// pings don't arrive either, so only a long silence opens it again.
const CHANGE_SILENCE: Duration = Duration::from_secs(30 * 60);
/// How long a connection must have stayed open for the next to open at
/// once when it ends: as long as its first ping takes to come. One that ends
/// sooner counts as a failure, so a server or proxy that ends each
/// connection at once is asked again only after a wait that grows each time.
const LASTED: Duration = Duration::from_secs(PING as u64);
/// How long before a connection ended its last ping must have come to show
/// that what the server sends comes at once. A proxy that holds it until the
/// end lets the pings through together with the end.
const HELD: Duration = Duration::from_secs(1);
/// What a hub keeps for a listener that falls behind.
const KEPT: usize = 64;

/// What a hub heard from the server.
#[derive(Debug, Clone)]
pub(crate) enum Heard {
    /// States changed on the server.
    Changed(Arc<Changes>),
    /// The connection opened at `at` with none open before it, so changes
    /// made before may have gone unheard.
    Opened { at: Instant },
}

/// The push connections of the app's JMAP sign-ins: one for each account
/// whose sign-in any worker listens with.
#[derive(Default)]
pub(crate) struct PushHubs {
    hubs: Mutex<HashMap<i64, Weak<Hub>>>,
    times: Times,
}

/// How long connections wait, which tests shorten.
#[derive(Debug, Clone, Copy)]
struct Times {
    /// How long a connection may stay silent, whatever its pings say.
    silence: Option<Duration>,
    /// See [`LASTED`].
    lasted: Duration,
    /// See [`HELD`].
    held: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            silence: None,
            lasted: LASTED,
            held: HELD,
        }
    }
}

/// The connection of one sign-in, held while it has listeners.
struct Hub {
    heard: broadcast::Sender<Heard>,
    /// Counts the checks that reached the server of the sign-in.
    reached: watch::Sender<u64>,
    /// Gone with the hub, which ends its connection.
    _stop: oneshot::Sender<()>,
}

/// A worker's ear on the hub of its sign-in, which stays open while it
/// listens.
pub(crate) struct Listener {
    heard: broadcast::Receiver<Heard>,
    _hub: Arc<Hub>,
}

impl Listener {
    /// What the hub heard next. `None` when this listener fell so far behind
    /// that some of it was lost.
    pub(crate) async fn next(&mut self) -> Option<Heard> {
        match self.heard.recv().await {
            Ok(heard) => Some(heard),
            Err(broadcast::error::RecvError::Lagged(_)) => None,
            // The hub sends while anyone listens, and this listener keeps it.
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }
}

impl PushHubs {
    /// Hubs whose connections wait as `times` says.
    #[cfg(test)]
    fn with_times(times: Times) -> Self {
        Self {
            times,
            ..Self::default()
        }
    }

    /// Listen to the hub of the sign-in of the account `owner`, which opens
    /// its connection when nothing listened to it yet.
    pub(crate) fn listen(&self, ctx: &SyncCtx, owner: i64) -> Listener {
        let mut hubs = self.hubs.lock().unwrap_or_else(PoisonError::into_inner);
        hubs.retain(|_, hub| hub.strong_count() > 0);
        if let Some(hub) = hubs.get(&owner).and_then(Weak::upgrade) {
            return Listener {
                heard: hub.heard.subscribe(),
                _hub: hub,
            };
        }
        let (heard, listening) = broadcast::channel(KEPT);
        let (stop, stopped) = oneshot::channel();
        let (reached, checks) = watch::channel(0);
        let hub = Arc::new(Hub {
            heard: heard.clone(),
            reached,
            _stop: stop,
        });
        hubs.insert(owner, Arc::downgrade(&hub));
        crate::tasks::spawn(run(
            ctx.clone(),
            owner,
            heard,
            Returned(checks),
            stopped,
            self.times,
        ));
        Listener {
            heard: listening,
            _hub: hub,
        }
    }

    /// Tells each time from now on that a check reached the server.
    #[cfg(test)]
    pub(crate) fn checks(&self, owner: i64) -> Returned {
        let hubs = self.hubs.lock().unwrap_or_else(PoisonError::into_inner);
        let hub = hubs.get(&owner).and_then(Weak::upgrade).unwrap();
        Returned(hub.reached.subscribe())
    }

    /// A check of an account that signs in as `owner` reached the server, so
    /// a hub that waits because it couldn't tries again.
    pub(crate) fn reached(&self, owner: i64) {
        let hubs = self.hubs.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hub) = hubs.get(&owner).and_then(Weak::upgrade) {
            hub.reached.send_modify(|count| *count += 1);
        }
    }
}

/// A hub with no connection, whose pushes a test sends.
#[cfg(test)]
pub(crate) fn stand_in() -> (broadcast::Sender<Heard>, Listener) {
    let (heard, listening) = broadcast::channel(KEPT);
    let (stop, _) = oneshot::channel();
    let hub = Arc::new(Hub {
        heard: heard.clone(),
        reached: watch::channel(0).0,
        _stop: stop,
    });
    (
        heard,
        Listener {
            heard: listening,
            _hub: hub,
        },
    )
}

/// Hold the connection of `owner`'s sign-in until the hub is gone.
async fn run(
    ctx: SyncCtx,
    owner: i64,
    heard: broadcast::Sender<Heard>,
    reached: Returned,
    stopped: oneshot::Receiver<()>,
    times: Times,
) {
    tokio::select! {
        _ = stopped => {}
        () = hold(&ctx, owner, &heard, reached, times) => {}
    }
}

/// How a connection ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// The server ended it after a change, as asked.
    AfterChange,
    /// It had worked, then ended or went silent: the server restarted, or
    /// the network changed.
    Dropped,
    /// It stayed silent from the start, as a proxy that holds what the
    /// server sends until the end makes it, or a server that sends no pings.
    NeverHeard,
    /// The server ended it before it lasted [`LASTED`], after a change or
    /// not.
    Soon,
}

/// Keep a connection of `owner`'s sign-in open, opening it again whenever
/// it ends. Once a check `reached` the server, a wait because it couldn't be
/// reached is over.
async fn hold(
    ctx: &SyncCtx,
    owner: i64,
    heard: &broadcast::Sender<Heard>,
    mut reached: Returned,
    times: Times,
) {
    let mut backoff = pacing::Backoff::default();
    let mut stream = Stream {
        connected: None,
        after_change: false,
        last_event_id: None,
        pings: None,
        opened: false,
        times,
    };
    let mut announce = true;
    // A check brought the last attempt forward. When that fails too, though
    // the check went through, the next comes in its time.
    let mut brought_forward = false;
    let mut returned = ctx.pace.returned(owner);
    loop {
        let pace = ctx.pace.account(owner);
        if let Some(pause) = pace.paused() {
            // The device may have slept through the rest of the wait.
            tokio::select! {
                () = tokio::time::sleep_until(pause.until) => {}
                () = returned.wait() => {}
            }
            continue;
        }
        // A return from here on has the next attempt made at once, and so has
        // a check that reaches the server.
        returned.take();
        reached.take();
        let outcome = if pace.waits_to_sign_in() {
            Err(CoreError::NeedsReauth)
        } else {
            stream
                .listen(ctx, owner, heard, announce, &mut returned)
                .await
        };
        announce = true;
        let refused = matches!(outcome, Err(CoreError::Auth(_) | CoreError::NeedsReauth));
        // One that opened did reach the server. When it broke, it may do so
        // each time, and each brings a check that would open the next at once.
        let unreached =
            !stream.opened && matches!(&outcome, Err(error) if super::client::is_unreached(error));
        if stream.opened {
            brought_forward = false;
        }
        let wait = match outcome {
            Ok(Ended::AfterChange) => {
                backoff.reset();
                // Nothing went unheard but what changed in the moment it
                // took to open again, which a server that keeps event ids
                // sends then.
                announce = false;
                continue;
            }
            Ok(Ended::Dropped) => {
                backoff.reset();
                continue;
            }
            Ok(Ended::NeverHeard) if !stream.after_change => {
                tracing::debug!(
                    owner,
                    "JMAP push stayed silent; asking the server to end it after each change"
                );
                stream.after_change = true;
                continue;
            }
            Ok(Ended::NeverHeard) => continue,
            // Waits as after a failure. What changes meanwhile goes unheard,
            // so the next connection tells its listeners.
            Ok(Ended::Soon) => {
                let wait = backoff
                    .after(&CoreError::Network(
                        "JMAP push ended soon after it opened".into(),
                    ))
                    .duration;
                tracing::debug!(
                    owner,
                    ?wait,
                    "JMAP push ended soon after it opened; opening it again later"
                );
                wait
            }
            Err(error) => {
                match &error {
                    CoreError::Auth(_) | CoreError::NeedsReauth if !pace.waits_to_sign_in() => {
                        pace.sign_in_refused();
                    }
                    CoreError::RateLimited { .. } => {
                        crate::sync::engine::note_limit(ctx, owner, &error);
                    }
                    _ => {}
                }
                let wait = backoff.after(&error).duration;
                tracing::debug!(owner, %error, ?wait, "JMAP push unavailable; checking at intervals");
                wait
            }
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = returned.wait(), if !refused => brought_forward = false,
            () = reached.wait(), if unreached && !brought_forward => brought_forward = true,
        }
    }
}

/// How a hub asks the server for pushes.
struct Stream {
    /// The Session of the last connection, kept when the server ended it
    /// after a change as asked, for the next.
    connected: Option<super::client::ConnectedClient>,
    /// Whether the server ends each connection after a change. RFC 8620 has
    /// a client ask that when pings don't arrive, as behind a proxy that
    /// holds what the server sends until the end (section 7.3).
    after_change: bool,
    /// The id of the last change, for a server that sends what changed since
    /// (RFC 8620 section 7.3).
    last_event_id: Option<String>,
    /// How often the server said it pings.
    pings: Option<Duration>,
    /// Whether the last connection opened.
    opened: bool,
    times: Times,
}

impl Stream {
    /// Open a connection of `owner`'s sign-in, and pass on what it hears
    /// until it ends. Tells the listeners when it opened if `announce`. Once
    /// the network `returned`, the server's next ping must come in time.
    async fn listen(
        &mut self,
        ctx: &SyncCtx,
        owner: i64,
        heard: &broadcast::Sender<Heard>,
        announce: bool,
        returned: &mut Returned,
    ) -> Result<Ended> {
        self.opened = false;
        let connected = match self.connected.take() {
            Some(connected) => connected,
            None => {
                let config = ctx
                    .db
                    .read(move |conn| repo::accounts::get_config(conn, owner))
                    .await?
                    .ok_or_else(|| CoreError::NotFound(format!("account {owner}")))?;
                let connect = super::client::connect_signed_in(&ctx.db, &ctx.credentials, &config);
                large_step(connect).await?
            }
        };
        let types = types(&connected);
        let after_change = self.after_change;
        let response = connected
            .event_source(&types, after_change, PING, self.last_event_id.as_deref())
            .await
            .map_err(super::client::map_error)?;
        let opened = Instant::now();
        self.opened = true;
        if announce {
            let _ = heard.send(Heard::Opened { at: opened });
        }
        let lasted = self.times.lasted;
        let soon = || opened.elapsed() < lasted;
        let mut body = response.bytes_stream();
        let mut parser = EventParser::default();
        let mut heard_any = false;
        let mut quiet_since = opened;
        // When the last ping came.
        let mut pinged: Option<Instant> = None;
        let mut changed = false;
        // When a connection from before the network came back counts as dead.
        let mut proof: Option<Instant> = None;
        // What can't be read may be anything: the connection opens again,
        // and its listeners check everything.
        let unreadable = |error: &dyn std::fmt::Display| {
            CoreError::Jmap(format!("the server pushed what couldn't be read: {error}"))
        };
        let ended = loop {
            let silence = if after_change && pinged.is_none() {
                CHANGE_SILENCE
            } else {
                self.times.silence.unwrap_or_else(|| {
                    self.pings
                        .map_or(FIRST_SILENCE, |pings| pings.saturating_mul(2) + SPARE)
                })
            };
            let silent = quiet_since + silence;
            let next =
                tokio::time::timeout_at(proof.map_or(silent, |by| by.min(silent)), body.next());
            let next = tokio::select! {
                next = next => next,
                () = returned.wait() => {
                    let ping = self.pings.unwrap_or(Duration::from_secs(PING.into()));
                    proof = Some(Instant::now() + ping + PING_SPARE);
                    continue;
                }
            };
            let bytes = match next {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(None) if changed && after_change => {
                    self.connected = Some(connected);
                    break if soon() {
                        Ended::Soon
                    } else {
                        Ended::AfterChange
                    };
                }
                Ok(None | Some(Err(_))) if heard_any && soon() => break Ended::Soon,
                Ok(None | Some(Err(_))) | Err(_) if heard_any => break Ended::Dropped,
                Err(_) if proof.is_some() => break Ended::Dropped,
                Err(_) => break Ended::NeverHeard,
                Ok(None) => {
                    return Err(CoreError::Jmap(
                        "the server ended push before it sent anything".into(),
                    ));
                }
                Ok(Some(Err(error))) => {
                    return Err(CoreError::Network(format!(
                        "JMAP push failed: {}",
                        error.without_url()
                    )));
                }
            };
            heard_any = true;
            quiet_since = Instant::now();
            proof = None;
            parser.push_bytes(bytes.to_vec());
            for event in parser.by_ref() {
                let Event { event, id, data } = event.map_err(|error| unreadable(&error))?;
                // A blank line or a comment, as some servers and proxies
                // send to keep the connection open, dispatches nothing.
                if data.is_empty() {
                    continue;
                }
                match event {
                    EventType::Ping => {
                        let interval = serde_json::from_slice::<serde_json::Value>(&data)
                            .ok()
                            .and_then(|ping| ping["interval"].as_u64());
                        if let Some(interval) = interval {
                            self.pings = Some(Duration::from_secs(interval.clamp(1, 3600)));
                        }
                        pinged = Some(Instant::now());
                    }
                    EventType::State => match serde_json::from_slice::<PushObject>(&data) {
                        Ok(PushObject::StateChange { changed: states }) => {
                            let id =
                                (!id.is_empty()).then(|| String::from_utf8_lossy(&id).into_owned());
                            if id.is_some() {
                                self.last_event_id.clone_from(&id);
                            }
                            changed = true;
                            let _ = heard.send(Heard::Changed(Arc::new(Changes::new(id, states))));
                        }
                        // Pushes of other kinds tell of nothing a worker
                        // follows.
                        Ok(_) => {}
                        Err(error) => return Err(unreadable(&error)),
                    },
                    EventType::CalendarAlert => {}
                }
            }
        };
        // Pings that came a while before the end came as the server sent
        // them, so the next connection can stay open.
        if after_change && pinged.is_some_and(|at| at.elapsed() >= self.times.held) {
            self.after_change = false;
        }
        Ok(ended)
    }
}

/// The kinds of change a hub asks pushes of: mail always, and contacts
/// (RFC 9610) and calendars (draft-ietf-jmap-calendars) when the server
/// offers them. Each worker takes those of the accounts it follows.
fn types(connected: &super::client::ConnectedClient) -> Vec<DataType> {
    let session = connected.client.session();
    let mut types = vec![
        DataType::Email,
        DataType::Mailbox,
        DataType::EmailSubmission,
    ];
    if session.has_capability(super::contacts::CAPABILITY) {
        types.extend([DataType::AddressBook, DataType::ContactCard]);
    }
    if session.has_capability(super::calendars::CAPABILITY) {
        types.extend([DataType::Calendar, DataType::CalendarEvent]);
    }
    types
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
