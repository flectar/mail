//! Streaming notifications of Exchange Web Services, which tell of changes
//! to a mailbox as they happen ("Stream notifications about mailbox events
//! by using EWS in Exchange", [MS-OXWSNTIF]): a subscription to the events
//! of every folder, and a request whose answer the server keeps open for up
//! to 30 minutes, sending each batch of events as it comes and a status
//! event while nothing happens. The events only say where something
//! changed. A sync of those folders reads what, as Microsoft advises
//! ("Mailbox synchronization and EWS in Exchange").
//!
//! Exchange 2013 and later keep a subscription on the Mailbox server that
//! has the mailbox, which a client routes its requests to with
//! [`Client::with_affinity`].
//!
//! [MS-OXWSNTIF]: https://learn.microsoft.com/en-us/openspecs/exchange_server_protocols/ms-oxwsntif/

use super::mail::{id_of, outcome};
use super::xml::{self, Element};
use super::{Client, Problem, Streamed, soap};
use crate::error::{CoreError, Result};
use std::collections::HashSet;
use std::time::Duration;

/// The events a subscription asks for: each that changes mail or folders.
/// Status events come without being asked for, and free/busy changes are
/// the calendar's.
const EVENT_TYPES: [&str; 6] = [
    "NewMailEvent",
    "CreatedEvent",
    "DeletedEvent",
    "ModifiedEvent",
    "MovedEvent",
    "CopiedEvent",
];

/// The most the answer to a subscription, or to its end, may take.
const SUBSCRIPTION_ANSWER_LIMIT: usize = 64 * 1024;

/// The most one message of a stream of events may take. The server puts at
/// most 50 events in one, each of them a few ids.
const MESSAGE_LIMIT: usize = 1024 * 1024;

/// The longest a connection for events stays open, in minutes: the most
/// GetStreamingEvents takes ("ConnectionTimeout").
pub(crate) const MOST_MINUTES: u8 = 30;

/// What the server answers when a subscription is gone, as when it expired,
/// the server restarted or the mailbox moved. A new one takes its place, and
/// a sync finds what changed in between ("Handling notification-related
/// errors in EWS in Exchange").
const LOST: [&str; 9] = [
    "ErrorSubscriptionNotFound",
    "ErrorInvalidSubscription",
    "ErrorExpiredSubscription",
    "ErrorReadEventsFailed",
    "ErrorEventNotFound",
    "ErrorSubscriptionUnsubscribed",
    "ErrorProxyRequestNotAllowed",
    "ErrorProxiedSubscriptionCallFailure",
    "ErrorSubscriptionAccessDenied",
];

/// What the server answers when events were lost.
const MISSED: &str = "ErrorMissedNotificationEvents";

/// What the server sends on a connection for events once another one opened
/// for the same subscription.
const REPLACED: &str = "ErrorNewEventStreamConnectionOpened";

impl Client {
    /// Subscribe to the events of every folder of the mailbox, and return
    /// the subscription's id. It's kept on the Mailbox server that has the
    /// mailbox now, which the requests for its events then go to.
    pub(crate) async fn subscribe(&self) -> Result<String> {
        let types = EVENT_TYPES
            .iter()
            .map(|kind| format!("<t:EventType>{kind}</t:EventType>"))
            .collect::<String>();
        let operation = format!(
            concat!(
                "<m:Subscribe>",
                r#"<m:StreamingSubscriptionRequest SubscribeToAllFolders="true">"#,
                "<t:EventTypes>{types}</t:EventTypes>",
                "</m:StreamingSubscriptionRequest>",
                "</m:Subscribe>",
            ),
            types = types
        );
        self.forget_affinity();
        let answer = self.call(&operation, SUBSCRIPTION_ANSWER_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        outcome(&messages[0]).map_err(|problem| self.error(problem))?;
        messages[0]
            .text_of("SubscriptionId")
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| self.error(Problem::malformed("no subscription id")))
    }

    /// End the subscription `id`, so the server stops keeping its events.
    pub(crate) async fn unsubscribe(&self, id: &str) -> Result<()> {
        let operation = format!(
            "<m:Unsubscribe><m:SubscriptionId>{}</m:SubscriptionId></m:Unsubscribe>",
            xml::escape(id)
        );
        let answer = self.call(&operation, SUBSCRIPTION_ANSWER_LIMIT).await?;
        let messages = self.response_messages(&answer, 1)?;
        outcome(&messages[0]).map_err(|problem| self.error(problem))
    }

    /// Open the connection the events of the subscription `id` come on,
    /// which the server ends after `minutes`, from 1 to [`MOST_MINUTES`].
    pub(crate) async fn events(&self, id: &str, minutes: u8) -> Result<Events> {
        let operation = format!(
            concat!(
                "<m:GetStreamingEvents>",
                "<m:SubscriptionIds><t:SubscriptionId>{id}</t:SubscriptionId></m:SubscriptionIds>",
                "<m:ConnectionTimeout>{minutes}</m:ConnectionTimeout>",
                "</m:GetStreamingEvents>",
            ),
            id = xml::escape(id),
            minutes = minutes.clamp(1, MOST_MINUTES),
        );
        Ok(Events {
            stream: self.stream(&operation).await?,
            messages: Messages::default(),
            authority: self.server.authority.clone(),
        })
    }
}

/// The events of a subscription as the server sends them.
pub(crate) struct Events {
    stream: Streamed,
    messages: Messages,
    /// The server, for errors.
    authority: String,
}

impl Events {
    /// What the server told next, or `None` once the connection ended
    /// without the server saying it closed it. Fails when the connection
    /// broke, or when nothing came for `quiet`, as the server tells of
    /// itself while nothing happens.
    pub(crate) async fn next(&mut self, quiet: Duration) -> Result<Option<Notice>> {
        loop {
            if let Some(message) = self.messages.next().map_err(|what| self.malformed(what))? {
                if let Some(problem) = soap::fault(&message) {
                    return Ok(Some(Notice {
                        trouble: Some(trouble(problem)),
                        ..Notice::default()
                    }));
                }
                let envelope = xml::parse(&message).ok_or_else(|| self.malformed("isn't XML"))?;
                return notice(&envelope)
                    .map(Some)
                    .ok_or_else(|| self.malformed("holds no events"));
            }
            match self.stream.next(quiet).await? {
                Some(bytes) => self.messages.push(&bytes),
                None => return Ok(None),
            }
        }
    }

    /// The error for the app that `problem` stands for.
    pub(crate) fn error(&self, problem: Problem) -> CoreError {
        problem.into_error(&self.authority)
    }

    fn malformed(&self, what: &str) -> CoreError {
        CoreError::Exchange(format!("{}: the answer with events {what}", self.authority))
    }
}

/// What one message of a stream of events told.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Notice {
    /// What changed.
    pub(crate) changes: Changes,
    /// The server ended the connection, as it does once its time is up.
    pub(crate) closed: bool,
    /// What went wrong, as the server said.
    pub(crate) trouble: Option<Trouble>,
}

/// Where events said mail or folders changed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Changes {
    /// The folders whose mail changed, by id.
    pub(crate) folders: HashSet<String>,
    /// Folders were made, removed, moved, copied or changed themselves.
    pub(crate) tree: bool,
}

impl Changes {
    /// Whether nothing changed, as status events tell.
    pub(crate) fn is_empty(&self) -> bool {
        self.folders.is_empty() && !self.tree
    }

    /// Adds what `other` tells.
    pub(crate) fn add(&mut self, other: Changes) {
        self.folders.extend(other.folders);
        self.tree |= other.tree;
    }
}

/// What went wrong with a subscription or its connection.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// The subscription is gone, with the code the server gave. A new one
    /// takes its place, and a sync finds what changed in between.
    Lost(String),
    /// Events were lost. A sync finds what they told, under a new
    /// subscription, as Microsoft advises.
    Missed,
    /// Another connection took over the subscription's events.
    Replaced,
    /// Anything else, such as a server over its limits.
    Failed(Problem),
}

/// What the envelope of one message of a stream of events tells. `None`
/// when it holds no answer to GetStreamingEvents.
fn notice(envelope: &Element) -> Option<Notice> {
    let response = envelope.child("Body")?.children.first()?;
    let messages = response.child("ResponseMessages")?;
    let mut notice = Notice::default();
    for message in &messages.children {
        if message.text_of("ConnectionStatus").map(str::trim) == Some("Closed") {
            notice.closed = true;
        }
        if let Err(problem) = outcome(message) {
            notice.trouble.get_or_insert(trouble(problem));
            continue;
        }
        let notifications = message.child("Notifications").into_iter();
        for notification in notifications.flat_map(|list| list.children_named("Notification")) {
            for event in &notification.children {
                notice.changes.add(changes_of(event));
            }
        }
    }
    Some(notice)
}

fn trouble(problem: Problem) -> Trouble {
    match problem.code() {
        code if LOST.contains(&code) => Trouble::Lost(code.to_owned()),
        MISSED => Trouble::Missed,
        REPLACED => Trouble::Replaced,
        _ => Trouble::Failed(problem),
    }
}

/// Where one event says something changed. Status events, which the server
/// sends while nothing happens, and the notification's other parts say
/// nothing.
fn changes_of(event: &Element) -> Changes {
    let mut changes = Changes::default();
    if !EVENT_TYPES.contains(&event.name.as_str()) {
        return changes;
    }
    match id_of(event, "FolderId") {
        // A folder's own event: it was made, removed, moved, copied, renamed,
        // or its counts changed. Its mail is synced too, as a copy brings
        // mail with it.
        Some(folder) => {
            changes.tree = true;
            changes.folders.insert(folder);
        }
        // An item's: where it is, and where it was before a move or copy.
        None => changes.folders.extend(
            ["ParentFolderId", "OldParentFolderId"]
                .into_iter()
                .filter_map(|name| id_of(event, name)),
        ),
    }
    changes
}

/// The messages of a streamed answer, which holds one SOAP envelope after
/// another, cut wherever the network cut it. Where each ends is found by
/// following its markup, once over each byte.
#[derive(Debug, Default)]
struct Messages {
    buffer: Vec<u8>,
    /// How much of `buffer` was followed.
    at: usize,
    markup: Markup,
    /// How many elements are open at `at`.
    depth: usize,
}

/// Where in the markup the bytes followed so far end.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Markup {
    #[default]
    Text,
    /// Just after `<`.
    Open,
    /// In a tag, an end tag when `end`, with the quote an attribute's value
    /// is in, and whether a `/` came last.
    Tag {
        end: bool,
        quote: Option<u8>,
        slash: bool,
    },
    /// In `<?…?>`, just after a `?` when `question`.
    Instruction { question: bool },
    /// Just after `<!`.
    Bang,
    /// Just after `<!-`.
    CommentStart,
    /// In a comment, after this many `-`, up to two.
    Comment { dashes: u8 },
    /// After `<!` and this many bytes of [`CDATA`].
    CDataStart(usize),
    /// In a CDATA section, after this many `]`, up to two.
    CData { brackets: u8 },
}

const CDATA: &[u8] = b"[CDATA[";

/// The bytes of a byte order mark, which may come before a message.
const BYTE_ORDER_MARK: [u8; 3] = [0xEF, 0xBB, 0xBF];

impl Messages {
    fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The next whole message, once it came. Fails on what isn't one.
    fn next(&mut self) -> std::result::Result<Option<String>, &'static str> {
        while let Some(&byte) = self.buffer.get(self.at) {
            self.at += 1;
            if self.follow(byte)? {
                let message = self.buffer.drain(..self.at).collect::<Vec<_>>();
                self.at = 0;
                let message = String::from_utf8(message).map_err(|_| "isn't UTF-8")?;
                let start = message
                    .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\u{feff}');
                return Ok(Some(start.to_owned()));
            }
        }
        if self.buffer.len() > MESSAGE_LIMIT {
            return Err("holds a message larger than 1 MiB");
        }
        Ok(None)
    }

    /// Follow `byte`. True when it ended a message.
    fn follow(&mut self, byte: u8) -> std::result::Result<bool, &'static str> {
        let mut ended = false;
        self.markup = match (self.markup, byte) {
            (Markup::Text, b'<') => Markup::Open,
            (Markup::Text, byte) => {
                let between = self.depth == 0;
                if between && !byte.is_ascii_whitespace() && !BYTE_ORDER_MARK.contains(&byte) {
                    return Err("holds something other than XML between its messages");
                }
                Markup::Text
            }
            (Markup::Open, b'/') => Markup::Tag {
                end: true,
                quote: None,
                slash: false,
            },
            (Markup::Open, b'?') => Markup::Instruction { question: false },
            (Markup::Open, b'!') => Markup::Bang,
            (Markup::Open, byte) if byte == b'>' || byte == b'<' || byte.is_ascii_whitespace() => {
                return Err("holds a tag without a name");
            }
            (Markup::Open, _) => Markup::Tag {
                end: false,
                quote: None,
                slash: false,
            },
            (
                Markup::Tag {
                    end,
                    quote: Some(quote),
                    ..
                },
                byte,
            ) => Markup::Tag {
                end,
                quote: (byte != quote).then_some(quote),
                slash: false,
            },
            (
                Markup::Tag {
                    end, quote: None, ..
                },
                b'"' | b'\'',
            ) => Markup::Tag {
                end,
                quote: Some(byte),
                slash: false,
            },
            (
                Markup::Tag {
                    end,
                    quote: None,
                    slash,
                },
                b'>',
            ) => {
                if end {
                    self.depth = self
                        .depth
                        .checked_sub(1)
                        .ok_or("holds an end tag without its start")?;
                    ended = self.depth == 0;
                } else if slash {
                    ended = self.depth == 0;
                } else {
                    self.depth += 1;
                }
                Markup::Text
            }
            (
                Markup::Tag {
                    end, quote: None, ..
                },
                byte,
            ) => Markup::Tag {
                end,
                quote: None,
                slash: byte == b'/',
            },
            (Markup::Instruction { question: true }, b'>') => Markup::Text,
            (Markup::Instruction { .. }, byte) => Markup::Instruction {
                question: byte == b'?',
            },
            (Markup::Bang, b'-') => Markup::CommentStart,
            (Markup::CommentStart, b'-') => Markup::Comment { dashes: 0 },
            (Markup::Bang, b'[') => Markup::CDataStart(1),
            (Markup::CDataStart(matched), byte) if CDATA.get(matched) == Some(&byte) => {
                if matched + 1 == CDATA.len() {
                    Markup::CData { brackets: 0 }
                } else {
                    Markup::CDataStart(matched + 1)
                }
            }
            (Markup::Bang | Markup::CommentStart | Markup::CDataStart(_), _) => {
                return Err("holds a declaration SOAP doesn't allow");
            }
            (Markup::Comment { dashes: 2 }, b'>') => Markup::Text,
            (Markup::Comment { dashes }, b'-') => Markup::Comment {
                dashes: (dashes + 1).min(2),
            },
            (Markup::Comment { .. }, _) => Markup::Comment { dashes: 0 },
            (Markup::CData { brackets: 2 }, b'>') => Markup::Text,
            (Markup::CData { brackets }, b']') => Markup::CData {
                brackets: (brackets + 1).min(2),
            },
            (Markup::CData { .. }, _) => Markup::CData { brackets: 0 },
        };
        Ok(ended)
    }
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
mod tests;
