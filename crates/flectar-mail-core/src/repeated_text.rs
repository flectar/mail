//! Which message of its conversation a message may repeat at its end, as a
//! reply does that carries the message it answers below its own text. The
//! reader folds that end away.
//!
//! Marks in the HTML can't tell it alone: mail programs give a forwarded
//! message the same ones, people write between the lines of a quote, and a
//! sender can put them around anything. So the end has to be one whole quote,
//! from its first word on, and to repeat without a gap the words of a message
//! that is stored on this device, from the start of a line of it to the end of
//! one ([`same`]).
//!
//! A quote that repeats none, because it has changes or its message isn't
//! here, can fold behind words that say so ([`changed`]), but only one that a
//! mark holds which programs put around nothing else, and where nobody can
//! have written between its lines or below it.
//!
//! **This only finds candidates.** The words don't say how they look or
//! whether they show, so what is found here never decides alone that an end
//! may fold. That takes the app, which has its engine work out the styles of
//! both messages and compares what they show (`renderer/quotes/reading.rs`).

use crate::db::repo;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::mime::flowed::quote_marks;
use crate::mime::{has_reply_prefix, is_forward_subject, own_html};
use crate::models::{Address, MessageDetail};
use crate::translate::document::{Element, Node, parse};
use crate::{Core, InlineImageLimits};
use changed::{Likeness, likeness};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod changed;
mod same;
mod words;

pub use same::SameWords;
pub use words::{
    ComparedText, EMBEDDED_CLASS, is_block, is_embedded, is_hidden, is_inline, is_picture,
};

/// How many messages before this one are looked at, how many of their bodies
/// are compared, the newest first, and how many bytes those have together.
/// A longer body isn't compared either.
const EARLIER_MESSAGES: i64 = 50;
const EARLIER_BODIES: usize = 10;
const MOST_BYTES: usize = 512 * 1024;
/// How many quotes in one another are compared, the outermost first.
const MOST_QUOTES: usize = 32;
/// No further body is compared after this long.
const LONGEST_SEARCH: Duration = Duration::from_millis(100);

/// The words of a body's HTML, up to the messages shown inside it.
fn words_of_html(html: &str) -> Option<ComparedText> {
    let mut words = ComparedText::default();
    collect(&mut words, &parse(html)?);
    Some(words)
}

/// The words of a plain text body, whose quoted lines begin with ">".
fn words_of_text(text: &str) -> ComparedText {
    let mut words = ComparedText::default();
    for line in text.lines() {
        let (depth, line) = quote_marks(line);
        words.push_line(depth, line);
    }
    words
}

/// Returns false once a message shown inside this one begins.
fn collect(words: &mut ComparedText, element: &Element) -> bool {
    let attribute = |name: &str| {
        element
            .attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    if is_hidden(&element.name) {
        return true;
    }
    if is_embedded(attribute("class")) {
        return false;
    }
    let (opened, _) = words.open(&element.name, attribute, || content(element));
    let whole = element.children.iter().all(|child| match child {
        Node::Text(text) => {
            words.push_text(text);
            true
        }
        Node::Element(inner) => collect(words, inner),
    });
    words.close(opened);
    whole
}

/// The text in an element, as it is written.
fn content(element: &Element) -> String {
    fn collect(element: &Element, out: &mut String) {
        for child in &element.children {
            match child {
                Node::Text(text) => out.push_str(text),
                Node::Element(inner) => collect(inner, out),
            }
        }
    }
    let mut out = String::new();
    collect(element, &mut out);
    out
}

/// What a quote at the end of a message is to the messages before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Quotes {
    /// It repeats one of them.
    #[default]
    Same,
    /// It has one of them with changes.
    Changed,
    /// It has none of them.
    NotHere,
}

/// The quote that a message ends with.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QuotedEnd {
    /// As [`ComparedText::as_str`] has it.
    pub words: Arc<str>,
    pub quotes: Quotes,
}

/// How a message ends where it quotes: the end of its HTML, and of its text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepeatedEnd {
    pub html: Option<QuotedEnd>,
    pub text: Option<QuotedEnd>,
    /// The messages it quotes.
    pub messages: Vec<Quoted>,
    /// The conversation in which there is no such message.
    pub missing_in: Option<OtherMessages>,
    /// The look that the app compared both in, in its own terms.
    pub look: u64,
    /// The body that ends so, as the app shows it, in its own terms.
    pub shown: u64,
}

impl RepeatedEnd {
    pub fn is_none(&self) -> bool {
        self.html.is_none() && self.text.is_none()
    }
}

/// The messages of a conversation beside one of them, as they were.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OtherMessages {
    thread_id: i64,
    /// The one that isn't among them.
    message: i64,
    /// Tells its messages from others.
    number: u64,
}

/// A message that another repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quoted {
    pub id: i64,
    /// The body that was compared.
    pub body: u64,
    /// All of its words are repeated.
    pub whole: bool,
}

/// The words of `reply` from `start` on that `earlier` has too, one after the
/// other. The core has compared their pictures by then.
pub fn same_words(reply: &ComparedText, start: usize, earlier: &ComparedText) -> Option<SameWords> {
    let (own, others) = (same::words(reply), same::words(earlier));
    same::same_words(
        &same::Words::new(reply, &own),
        start,
        &same::Words::new(earlier, &others),
        &mut 0,
        |_, _| true,
    )
}

/// `html` with a short stand-in for the data of each picture in it, which
/// only tells it from others.
fn without_picture_data(html: &str) -> String {
    let mut out = String::with_capacity(html.len().min(MOST_BYTES));
    let mut rest = html;
    while let Some(at) = rest.find("\"data:image/") {
        let data = &rest[at + 1..];
        let end = data.find('"').unwrap_or(data.len());
        let mut hasher = DefaultHasher::new();
        data[..end].hash(&mut hasher);
        out.push_str(&rest[..=at]);
        out.push_str(&format!("data:{:x}", hasher.finish()));
        rest = &data[end..];
    }
    out.push_str(rest);
    out
}

/// A stored body.
#[derive(Clone, Debug, Default, Hash)]
struct Body {
    text: Option<String>,
    html: Option<String>,
}

impl Body {
    /// The version that the reader shows.
    fn shown(&self) -> Option<Written<'_>> {
        own_html(self.html.as_deref(), self.text.as_deref())
            .map(Written::Html)
            .or(self.text.as_deref().map(Written::Text))
    }

    /// Tells it from another one that is stored for the same message later.
    fn number(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }
}

/// One version of a message.
#[derive(Clone, Copy, Debug)]
pub enum Written<'a> {
    Html(&'a str),
    Text(&'a str),
}

impl Written<'_> {
    fn words(self) -> Option<ComparedText> {
        match self {
            Self::Html(html) => words_of_html(html),
            Self::Text(text) => Some(words_of_text(text)),
        }
    }
}

/// A version of a message that ends with words of an earlier one. Whether they
/// show alike in both is for the app to find out.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The version is the plain text.
    pub plain: bool,
    /// The earlier message.
    pub message: Quoted,
    /// How the version ends, as [`ComparedText::as_str`] has it.
    pub end: Arc<str>,
    /// The quote that this is, or is a part of, where nobody wrote anything
    /// beside it. That has changes if this shows in another way.
    pub changed: Option<Arc<str>>,
    reply: Arc<Body>,
    earlier: Arc<Body>,
}

impl Candidate {
    pub fn reply(&self) -> Option<Written<'_>> {
        if self.plain {
            self.reply.text.as_deref().map(Written::Text)
        } else {
            self.reply.html.as_deref().map(Written::Html)
        }
    }

    pub fn earlier(&self) -> Option<Written<'_>> {
        self.earlier.shown()
    }
}

/// What the earlier messages tell of how a message ends.
#[derive(Clone, Debug, Default)]
pub struct QuotedMessages {
    pub candidates: Vec<Candidate>,
    /// The ends that repeat no message as it is, and whether each is the plain
    /// text's. A candidate for the same text is only a part of it.
    pub others: Vec<(bool, QuotedEnd)>,
    /// The messages that these have with changes.
    pub changed: Vec<Quoted>,
    pub missing_in: Option<OtherMessages>,
}

/// One version of the message, with what is compared of it.
struct Version {
    plain: bool,
    text: ComparedText,
    words: Vec<same::Word>,
    /// Where all of it is one quote and nobody wrote beside it.
    clear: Option<usize>,
    /// The message that this has with changes.
    changed: Option<Quoted>,
    /// None of the messages has anything to do with it so far.
    missing: bool,
}

impl Version {
    /// The quote says whom it is from, and it looks neither like something
    /// passed on nor as if the answer could stand in it. Only then can one be
    /// told that its message isn't here.
    fn is_of_a_message(&self) -> bool {
        self.clear.is_some_and(|start| {
            self.text.has_attribution(start)
                && !self.text.begins_with_header(start)
                && !self.text.can_hold_answers(start)
                && !self.text.has_marked_words(start)
        })
    }
}

/// The message in the versions that are compared, and what was found for each.
struct Shown {
    body: Arc<Body>,
    versions: Vec<Version>,
    found: Vec<Candidate>,
}

impl Shown {
    fn new(body: Body) -> Self {
        let html = own_html(body.html.as_deref(), body.text.as_deref()).and_then(words_of_html);
        let text = body.text.as_deref().map(words_of_text);
        let version = |plain, text| Version {
            plain,
            words: same::words(&text),
            clear: text.clear_quote(),
            text,
            changed: None,
            missing: true,
        };
        Self {
            versions: html
                .map(|text| version(false, text))
                .into_iter()
                .chain(text.map(|text| version(true, text)))
                .collect(),
            body: Arc::new(body),
            found: Vec::new(),
        }
    }

    /// Only looks whether the message has to do with a quote here. One that is
    /// `later` can quote the same message.
    fn compare_other(&mut self, other: &Body, later: bool) {
        let Some(text) = other.shown().and_then(Written::words) else {
            return;
        };
        let words = same::words(&text);
        let mut other = same::Words::new(&text, &words);
        if later {
            other = other.above_quote();
        }
        for version in self.versions.iter_mut().filter(|version| version.missing) {
            let own = same::Words::new(&version.text, &version.words);
            version.missing = version
                .clear
                .is_some_and(|start| likeness(&own, start, &other) == Likeness::Unlike);
        }
    }

    fn compare(&mut self, id: i64, body: u64, earlier: Body) {
        let Some(text) = earlier.shown().and_then(Written::words) else {
            return;
        };
        let words = same::words(&text);
        let other = same::Words::new(&text, &words);
        let earlier = Arc::new(earlier);
        let mut steps = 0;
        for version in &mut self.versions {
            let (plain, own) = (version.plain, &version.text);
            if self.found.iter().any(|found| found.plain == plain) {
                continue;
            }
            // Pictures that are only named here can be any. The words that
            // stand for one can be left out.
            let same_picture = |one, two| {
                let ((one, words), (two, others)) = (own.picture(one), text.picture(two));
                let same_words = words.is_empty() || words == others;
                one == two && same_words && !one.is_empty() && !one.starts_with("cid:")
            };
            let compared = same::Words::new(own, &version.words);
            let found = own.quotes().take(MOST_QUOTES).find_map(|start| {
                same::same_words(&compared, start, &other, &mut steps, same_picture)
                    .map(|same| (start, same))
            });
            if let Some(clear) = version.clear {
                let is_same = found.as_ref().is_some_and(|&(start, _)| start == clear);
                let like = if is_same {
                    version.changed = None;
                    Likeness::Mixed
                } else if version.changed.is_none() || version.missing {
                    likeness(&compared, clear, &other)
                } else {
                    Likeness::Mixed
                };
                version.missing &= like == Likeness::Unlike;
                if like == Likeness::Changed && version.changed.is_none() {
                    version.changed = Some(Quoted {
                        id,
                        body,
                        whole: false,
                    });
                }
            }
            self.found.extend(found.map(|(start, same)| Candidate {
                plain,
                message: Quoted {
                    id,
                    body,
                    whole: same.is_whole(),
                },
                end: Arc::from(&own.text[start..]),
                changed: None,
                reply: Arc::clone(&self.body),
                earlier: Arc::clone(&earlier),
            }));
        }
    }

    /// What was found, with what none of the `others` has, where all of them
    /// were compared.
    fn finish(mut self, others: Option<OtherMessages>) -> QuotedMessages {
        let mut quoted = QuotedMessages::default();
        for version in &self.versions {
            let candidate = self
                .found
                .iter_mut()
                .find(|found| found.plain == version.plain);
            let words = version.clear.map(|start| &version.text.as_str()[start..]);
            // With only the line above it in the same mark, or something else
            // that stays on the screen.
            let same_message = candidate.filter(|candidate| {
                words == Some(&*candidate.end)
                    || version
                        .changed
                        .is_some_and(|changed| changed.id == candidate.message.id)
            });
            if let Some(candidate) = same_message {
                candidate.changed = words.map(Arc::from);
                continue;
            }
            let candidate = self.found.iter().find(|found| found.plain == version.plain);
            let quotes = if let Some(changed) = version.changed {
                quoted.changed.push(changed);
                Quotes::Changed
            } else if candidate.is_none()
                && version.missing
                && version.is_of_a_message()
                && others.is_some()
            {
                quoted.missing_in = others;
                Quotes::NotHere
            } else {
                continue;
            };
            let words = Arc::from(words.unwrap_or_default());
            quoted
                .others
                .push((version.plain, QuotedEnd { words, quotes }));
        }
        quoted.candidates = self.found;
        quoted
    }

    fn can_be_missing(&self) -> bool {
        self.versions
            .iter()
            .any(|version| version.missing && version.is_of_a_message())
    }

    /// Whether the quoted message was found, in the HTML where there is one.
    fn is_found(&self) -> bool {
        self.versions
            .first()
            .is_none_or(|first| self.found.iter().any(|found| found.plain == first.plain))
    }
}

/// Whether something in a body could mark a quote. Most mail holds nothing
/// of the kind, and costs no more than this.
fn may_quote(text: Option<&str>, html: Option<&str>) -> bool {
    const SIGNS: [&str; 11] = [
        "<blockquote",
        "flectar-quote",
        "gmail_quote",
        "yahoo_quoted",
        "divRplyFwdMsg",
        "appendonsend",
        "OLK_SRC_BODY_SECTION",
        "mail-editor-reference-message",
        "border-top",
        "border-left",
        "----",
    ];
    html.is_some_and(|html| SIGNS.iter().any(|sign| html.contains(sign)))
        || text.is_some_and(|text| text.starts_with('>') || text.contains("\n>"))
}

/// Who an earlier message is from and who got it.
struct Earlier {
    id: i64,
    bytes: usize,
    from: String,
    from_list: bool,
    reply_to: HashSet<String>,
    recipients: HashSet<String>,
}

impl Earlier {
    /// The address of a person who wrote it. Some mailing lists put their own
    /// there, to which the message went as well.
    fn author(&self) -> Option<&str> {
        (!(self.from_list && self.recipients.contains(&self.from))).then_some(&self.from)
    }

    /// Whether a message to `recipients` goes on with this one rather than
    /// showing it to someone else: it goes to its author, to where the author
    /// wants answers, or to someone who got it and has written in the
    /// conversation. Anything else can be the address of a group, to which
    /// people also forward what some of it have, or one's own.
    fn is_answered_by(
        &self,
        recipients: &HashSet<String>,
        writers: &HashSet<String>,
        own: &OwnAddresses,
    ) -> bool {
        self.author().is_some_and(|from| recipients.contains(from))
            || self
                .reply_to
                .difference(&self.recipients)
                .any(|to| recipients.contains(to))
            || self
                .recipients
                .iter()
                .any(|to| recipients.contains(to) && writers.contains(to) && !own.contains(to))
    }
}

fn lower(email: &str) -> String {
    email.trim().to_lowercase()
}

/// The messages of a conversation that another one may quote.
struct EarlierMessages {
    /// Those that may be quoted, the newest first, and no more than may be
    /// read.
    quoted: Vec<i64>,
    /// The rest, and whether each is later. A clock can have been ahead.
    others: Vec<(i64, bool)>,
    /// All of them, where each is on this device and can be read.
    all: Option<OtherMessages>,
}

/// The number of the messages in a conversation beside `message`, and what
/// tells them from others. Another one can come later, or its body.
fn other_messages(
    conn: &Connection,
    thread_id: i64,
    message: i64,
) -> Result<(usize, OtherMessages)> {
    let messages = conn
        .prepare_cached(
            "SELECT id, body_state = 'cached' FROM messages
             WHERE thread_id = ?1 AND id <> ?2 AND is_draft = 0 ORDER BY id",
        )?
        .query_map([thread_id, message], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(i64, bool)>>>()?;
    let mut hasher = DefaultHasher::new();
    messages.hash(&mut hasher);
    let others = OtherMessages {
        thread_id,
        message,
        number: hasher.finish(),
    };
    Ok((messages.len(), others))
}

/// The earlier messages of the conversation, and which of them `recipients`
/// may be sent the quote of. It reads how long their bodies are, and not the
/// bodies.
fn earlier_messages(
    conn: &Connection,
    thread_id: i64,
    message: i64,
    date: i64,
    recipients: &HashSet<String>,
) -> Result<EarlierMessages> {
    let addresses = |json: Option<String>| -> HashSet<String> {
        json.and_then(|json| serde_json::from_str::<Vec<Address>>(&json).ok())
            .unwrap_or_default()
            .iter()
            .map(|address| lower(&address.email))
            .collect()
    };
    let read = |later: bool| {
        let (which, order) = if later { (">=", "ASC") } else { ("<", "DESC") };
        let mut statement = conn.prepare_cached(&format!(
            "SELECT m.id, m.from_addr, m.reply_to, m.to_json, m.cc_json,
                m.list_unsubscribe IS NOT NULL,
                COALESCE(octet_length(b.html_body), 0) + COALESCE(octet_length(b.text_body), 0)
         FROM messages m JOIN message_bodies b ON b.message_id = m.id
         WHERE m.thread_id = ?1 AND m.date {which} ?2 AND m.id <> ?4 AND m.is_draft = 0
           AND m.body_state = 'cached'
           AND NOT EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'spam')
           AND NOT EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                           WHERE mf.message_id = m.id AND f.role = 'spam')
         ORDER BY m.date {order}, m.id {order} LIMIT ?3",
        ))?;
        let messages = statement
            .query_map(params![thread_id, date, EARLIER_MESSAGES, message], |row| {
                let mut to = addresses(row.get(3)?);
                to.extend(addresses(row.get(4)?));
                Ok(Earlier {
                    id: row.get(0)?,
                    from: lower(&row.get::<_, Option<String>>(1)?.unwrap_or_default()),
                    reply_to: addresses(row.get(2)?),
                    recipients: to,
                    from_list: row.get(5)?,
                    bytes: usize::try_from(row.get::<_, i64>(6)?).unwrap_or(usize::MAX),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, crate::error::CoreError>(messages)
    };
    let (earlier, later) = (read(false)?, read(true)?);
    let (count, all) = other_messages(conn, thread_id, message)?;
    let writers: HashSet<String> = earlier
        .iter()
        .filter_map(|message| message.author().map(str::to_owned))
        .collect();
    let own = repo::sender_identities::own_addresses_of_all(conn)?;
    let mut left = MOST_BYTES;
    let quoted: Vec<i64> = earlier
        .iter()
        .filter(|message| message.is_answered_by(recipients, &writers, &own))
        .filter(|message| {
            let fits = message.bytes <= left;
            left -= if fits { message.bytes } else { 0 };
            fits
        })
        .take(EARLIER_BODIES)
        .map(|message| message.id)
        .collect();
    let both = || earlier.iter().chain(&later);
    let bytes = both().fold(0_usize, |all, message| all.saturating_add(message.bytes));
    let others = both()
        .enumerate()
        .map(|(index, message)| (message.id, index >= earlier.len()))
        .filter(|(id, _)| !quoted.contains(id));
    Ok(EarlierMessages {
        others: others.collect(),
        all: (count == both().count() && bytes <= MOST_BYTES).then_some(all),
        quoted,
    })
}

fn stored_body(conn: &Connection, message_id: i64) -> Result<Option<Body>> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT b.text_body, b.html_body, {}
             FROM message_bodies b JOIN messages m ON m.id = b.message_id
             WHERE b.message_id = ?1",
            repo::messages::READ_WHOLE
        ))?
        .query_row([message_id], |row| {
            let (text, html) = repo::messages::kept_body(row)?;
            Ok(Body { text, html })
        })
        .optional()?)
}

/// A message whose end may repeat an earlier one, from
/// [`ReplyBody::of`].
pub struct ReplyBody {
    id: i64,
    thread_id: i64,
    date: i64,
    recipients: HashSet<String>,
    /// Its subject says that it answers a message.
    answers: bool,
    body: Body,
}

impl ReplyBody {
    /// `message`, unless it quotes nothing, forwards a message, or is too
    /// long to be compared while it opens.
    pub fn of(message: &MessageDetail) -> Option<Self> {
        let within = |body: String| Some(body).filter(|body| body.len() <= MOST_BYTES);
        let body = Body {
            text: message.text_body.clone().and_then(within),
            html: message
                .html_body
                .as_deref()
                .map(without_picture_data)
                .and_then(within),
        };
        let quotes = !message.is_draft
            && message.body_state == "cached"
            && !is_forward_subject(&message.subject)
            && may_quote(body.text.as_deref(), body.html.as_deref());
        quotes.then(|| Self {
            id: message.id,
            thread_id: message.thread_id,
            date: message.date,
            answers: has_reply_prefix(&message.subject),
            recipients: message
                .to
                .iter()
                .chain(&message.cc)
                .map(|address| lower(&address.email))
                .collect(),
            body,
        })
    }

    /// Tells the body from another one of the same message.
    pub fn number(&self) -> u64 {
        self.body.number()
    }
}

impl Core {
    /// The HTML of message `id` with a stand-in for each of its pictures that
    /// is on this device, as [`without_picture_data`] has it.
    async fn with_pictures(&self, id: i64, html: Option<String>) -> Option<String> {
        let limits = InlineImageLimits::READER;
        let drawn = self.draw_cid_images(id, html?, limits, false).await;
        Some(without_picture_data(&drawn.html))
    }

    /// The messages of a conversation that others sent and that are unread.
    pub async fn unread_in_thread(&self, thread_id: i64) -> Result<Vec<i64>> {
        self.db
            .read(move |conn| {
                Ok(conn
                    .prepare_cached(
                        "SELECT id FROM messages
                         WHERE thread_id = ?1 AND is_read = 0 AND is_outgoing = 0",
                    )?
                    .query_map([thread_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
    }

    /// Whether all of these messages are here with the bodies that were
    /// compared, and none is unread.
    pub async fn are_read(&self, messages: Vec<Quoted>) -> bool {
        self.db
            .read(move |conn| {
                let mut statement = conn.prepare_cached(
                    "SELECT is_read = 1 OR is_outgoing = 1 FROM messages WHERE id = ?1",
                )?;
                for message in messages {
                    let read = statement
                        .query_row([message.id], |row| row.get(0))
                        .optional()?;
                    let body = stored_body(conn, message.id)?.map(|body| body.number());
                    if read != Some(true) || body != Some(message.body) {
                        return Ok(false);
                    }
                }
                Ok(true)
            })
            .await
            .unwrap_or(false)
    }

    /// Whether the conversation still has the messages that it had.
    pub async fn is_as_before(&self, before: OtherMessages) -> bool {
        let now = self
            .db
            .read(move |conn| other_messages(conn, before.thread_id, before.message))
            .await;
        now.is_ok_and(|(_, now)| now == before)
    }

    /// The earlier messages of its conversation, stored on this device, whose
    /// words a message ends with: at most one for each version of it. They are
    /// candidates only, see the top of this file. Where a quote repeats none of
    /// them, it tells whether one of them has it otherwise. It reads one body
    /// after the other until it finds the quoted one, so nothing else that
    /// asks the database waits long.
    ///
    /// Nobody may have seen the messages yet ([`Core::are_read`]).
    pub async fn quoted_messages(&self, reply: ReplyBody) -> QuotedMessages {
        let started = Instant::now();
        let ReplyBody {
            id,
            thread_id,
            date,
            recipients,
            answers,
            body,
        } = reply;
        let earlier = self
            .db
            .read(move |conn| earlier_messages(conn, thread_id, id, date, &recipients))
            .await;
        let Ok(earlier) = earlier else {
            return QuotedMessages::default();
        };
        // One that isn't on this device yet can be the one quoted.
        let mut others = earlier.all.filter(|_| answers);
        if earlier.quoted.is_empty() && others.is_none() {
            return QuotedMessages::default();
        }
        // Its pictures stand in it, and a stored body only names them.
        let draws = body
            .html
            .as_deref()
            .is_some_and(|html| html.contains("\"data:"));
        let Ok(mut shown) = tokio::task::spawn_blocking(move || Shown::new(body)).await else {
            return QuotedMessages::default();
        };
        for (compared, id) in earlier.quoted.into_iter().enumerate() {
            if compared > 0 && started.elapsed() > LONGEST_SEARCH {
                others = None;
                break;
            }
            let Ok(Some(mut earlier)) = self.db.read(move |conn| stored_body(conn, id)).await
            else {
                others = None;
                continue;
            };
            let number = earlier.number();
            if draws {
                earlier.html = self.with_pictures(id, earlier.html).await;
            }
            // The database has one reader, which needn't wait for this.
            let compared = tokio::task::spawn_blocking(move || {
                shown.compare(id, number, earlier);
                shown
            });
            match compared.await {
                Ok(compared) => shown = compared,
                Err(_) => return QuotedMessages::default(),
            }
            if shown.is_found() {
                break;
            }
        }
        for (id, later) in earlier.others {
            if others.is_none() || !shown.can_be_missing() {
                break;
            }
            let body = self.db.read(move |conn| stored_body(conn, id)).await;
            let (Ok(Some(other)), true) = (body, started.elapsed() < LONGEST_SEARCH) else {
                others = None;
                break;
            };
            let compared = tokio::task::spawn_blocking(move || {
                shown.compare_other(&other, later);
                shown
            });
            match compared.await {
                Ok(compared) => shown = compared,
                Err(_) => return QuotedMessages::default(),
            }
        }
        shown.finish(others)
    }
}

#[cfg(test)]
#[path = "repeated_text_tests.rs"]
mod tests;
