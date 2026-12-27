//! Which message of its conversation a message may repeat at its end, as a
//! reply does that carries the message it answers below its own text. The
//! reader folds that end away.
//!
//! Marks in the HTML can't tell it alone: mail programs give a forwarded
//! message the same ones, people write between the lines of a quote, and a
//! sender can put them around anything. So the end has to be one whole quote,
//! from its first word on, and to repeat without a gap the words of a message
//! that is stored on this device, from that one's first word to the end of a
//! line of it.
//!
//! **This only finds candidates.** The words don't say how they look or
//! whether they show, so what is found here never decides alone that an end
//! may fold. That takes the app, which has its engine work out the styles of
//! both messages and compares what they show (`renderer/quotes/reading.rs`).

use crate::Core;
use crate::db::repo;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::mime::flowed::quote_marks;
use crate::mime::{is_forward_subject, own_html};
use crate::models::{Address, MessageDetail};
use crate::translate::document::{Element, Node, parse};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod words;

pub use words::{
    ComparedText, EMBEDDED_CLASS, is_block, is_embedded, is_hidden, is_inline, is_picture,
};

/// How many messages before this one are looked at, how many of their bodies
/// are compared, the newest first, and how many bytes those have together.
/// A longer body isn't compared either.
const EARLIER_MESSAGES: i64 = 50;
const EARLIER_BODIES: usize = 10;
const MOST_BYTES: usize = 512 * 1024;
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

/// The lengths of the ends of `text` that `earlier` starts with, the longest
/// first, in time linear in both (the prefix function of Knuth, Morris and
/// Pratt).
fn repeated_lengths(text: &str, earlier: &str) -> impl Iterator<Item = usize> + use<> {
    let longest = text.len().min(earlier.len());
    let (text, start) = (
        &text.as_bytes()[text.len() - longest..],
        &earlier.as_bytes()[..longest],
    );
    let mut back = vec![0u32; longest];
    let mut matched = 0;
    for index in 1..longest {
        while matched > 0 && start[index] != start[matched] {
            matched = back[matched - 1] as usize;
        }
        matched += usize::from(start[index] == start[matched]);
        back[index] = matched as u32;
    }
    matched = 0;
    for &byte in text {
        while matched > 0 && (matched == longest || byte != start[matched]) {
            matched = back[matched - 1] as usize;
        }
        matched += usize::from(longest > 0 && byte == start[matched]);
    }
    std::iter::successors(Some(matched), move |&length| {
        length.checked_sub(1).map(|last| back[last] as usize)
    })
    .take_while(|&length| length > 0)
}

/// How a message ends where it repeats an earlier one, as
/// [`ComparedText::as_str`] has it: the end of its HTML, and of its text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepeatedEnd {
    pub html: Option<Arc<str>>,
    pub text: Option<Arc<str>>,
    /// The messages it repeats.
    pub messages: Vec<Quoted>,
    /// The look that the app compared both in, in its own terms.
    pub look: u64,
    /// The body that ends so, as the app shows it, in its own terms.
    pub shown: u64,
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

/// A version of a message that ends with the words of an earlier one. Whether
/// they show alike in both is for the app to find out.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The version is the plain text.
    pub plain: bool,
    /// The earlier message.
    pub message: Quoted,
    /// The words that are the same, as [`ComparedText::as_str`] has them.
    pub end: Arc<str>,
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

/// The message in the versions that are compared, and what was found for each.
struct Shown {
    body: Arc<Body>,
    versions: Vec<(bool, ComparedText)>,
    found: Vec<Candidate>,
}

impl Shown {
    fn new(body: Body) -> Self {
        let html = own_html(body.html.as_deref(), body.text.as_deref()).and_then(words_of_html);
        let text = body.text.as_deref().map(words_of_text);
        Self {
            versions: html
                .map(|words| (false, words))
                .into_iter()
                .chain(text.map(|words| (true, words)))
                .collect(),
            body: Arc::new(body),
            found: Vec::new(),
        }
    }

    fn compare(&mut self, id: i64, earlier: Body) {
        let Some(words) = earlier.shown().and_then(Written::words) else {
            return;
        };
        let (body, earlier) = (earlier.number(), Arc::new(earlier));
        for (plain, own) in &self.versions {
            let (plain, len) = (*plain, own.text.len());
            if self.found.iter().any(|found| found.plain == plain) {
                continue;
            }
            let length = repeated_lengths(&own.text, &words.text)
                .find(|&length| own.quotes_from(len - length, &words, length));
            self.found.extend(length.map(|length| Candidate {
                plain,
                message: Quoted {
                    id,
                    body,
                    whole: length == words.text.len(),
                },
                end: Arc::from(&own.text[len - length..]),
                reply: Arc::clone(&self.body),
                earlier: Arc::clone(&earlier),
            }));
        }
    }

    /// Whether the quoted message was found, in the HTML where there is one.
    fn is_found(&self) -> bool {
        self.versions
            .first()
            .is_none_or(|&(plain, _)| self.found.iter().any(|found| found.plain == plain))
    }
}

/// Whether something in a body could mark a quote. Most mail holds nothing
/// of the kind, and costs no more than this.
fn may_quote(text: Option<&str>, html: Option<&str>) -> bool {
    const SIGNS: [&str; 9] = [
        "<blockquote",
        "flectar-quote",
        "gmail_quote",
        "yahoo_quoted",
        "divRplyFwdMsg",
        "appendonsend",
        "OLK_SRC_BODY_SECTION",
        "mail-editor-reference-message",
        "border-top",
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

/// The earlier messages of the conversation that `recipients` may be sent the
/// quote of, the newest first, and no more than may be read. It reads how long
/// their bodies are, and not the bodies.
fn earlier_messages(
    conn: &Connection,
    thread_id: i64,
    date: i64,
    recipients: &HashSet<String>,
) -> Result<Vec<i64>> {
    let addresses = |json: Option<String>| -> HashSet<String> {
        json.and_then(|json| serde_json::from_str::<Vec<Address>>(&json).ok())
            .unwrap_or_default()
            .iter()
            .map(|address| lower(&address.email))
            .collect()
    };
    let mut statement = conn.prepare_cached(
        "SELECT m.id, m.from_addr, m.reply_to, m.to_json, m.cc_json,
                m.list_unsubscribe IS NOT NULL,
                COALESCE(octet_length(b.html_body), 0) + COALESCE(octet_length(b.text_body), 0)
         FROM messages m JOIN message_bodies b ON b.message_id = m.id
         WHERE m.thread_id = ?1 AND m.date < ?2 AND m.is_draft = 0 AND m.body_state = 'cached'
           AND NOT EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'spam')
           AND NOT EXISTS (SELECT 1 FROM message_folders mf JOIN folders f ON f.id = mf.folder_id
                           WHERE mf.message_id = m.id AND f.role = 'spam')
         ORDER BY m.date DESC, m.id DESC LIMIT ?3",
    )?;
    let earlier = statement
        .query_map(params![thread_id, date, EARLIER_MESSAGES], |row| {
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
    if earlier.is_empty() {
        return Ok(Vec::new());
    }
    let writers: HashSet<String> = earlier
        .iter()
        .filter_map(|message| message.author().map(str::to_owned))
        .collect();
    let own = repo::sender_identities::own_addresses_of_all(conn)?;
    let mut left = MOST_BYTES;
    Ok(earlier
        .iter()
        .filter(|message| message.is_answered_by(recipients, &writers, &own))
        .filter(|message| {
            let fits = message.bytes <= left;
            left -= if fits { message.bytes } else { 0 };
            fits
        })
        .take(EARLIER_BODIES)
        .map(|message| message.id)
        .collect())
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
    thread_id: i64,
    date: i64,
    recipients: HashSet<String>,
    body: Body,
}

impl ReplyBody {
    /// `message`, unless it quotes nothing, forwards a message, or is too
    /// long to be compared while it opens.
    pub fn of(message: &MessageDetail) -> Option<Self> {
        Self::of_page(message, message.html_body.as_ref().map_or(0, String::len))
    }

    /// The same of one whose HTML has `html_len` bytes with its pictures in it.
    pub fn of_page(message: &MessageDetail, html_len: usize) -> Option<Self> {
        let within = |body: &Option<String>, len: usize| {
            body.as_ref().filter(|_| len <= MOST_BYTES).cloned()
        };
        let text_len = message.text_body.as_ref().map_or(0, String::len);
        let body = Body {
            text: within(&message.text_body, text_len),
            html: within(&message.html_body, html_len),
        };
        let quotes = !message.is_draft
            && message.body_state == "cached"
            && !is_forward_subject(&message.subject)
            && may_quote(body.text.as_deref(), body.html.as_deref());
        quotes.then(|| Self {
            thread_id: message.thread_id,
            date: message.date,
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

    /// The earlier messages of its conversation, stored on this device, whose
    /// words a message ends with: at most one for each version of it. They are
    /// candidates only, see the top of this file. It reads one body after the
    /// other until it finds the quoted one, so nothing else that asks the
    /// database waits long.
    ///
    /// Nobody may have seen the messages yet ([`Core::are_read`]).
    pub async fn quoted_messages(&self, reply: ReplyBody) -> Vec<Candidate> {
        let started = Instant::now();
        let ReplyBody {
            thread_id,
            date,
            recipients,
            body,
        } = reply;
        let earlier = self
            .db
            .read(move |conn| earlier_messages(conn, thread_id, date, &recipients))
            .await
            .unwrap_or_default();
        if earlier.is_empty() {
            return Vec::new();
        }
        let Ok(mut shown) = crate::tasks::spawn_blocking(move || Shown::new(body)).await else {
            return Vec::new();
        };
        for (compared, id) in earlier.into_iter().enumerate() {
            if compared > 0 && started.elapsed() > LONGEST_SEARCH {
                break;
            }
            let Ok(Some(earlier)) = self.db.read(move |conn| stored_body(conn, id)).await else {
                continue;
            };
            // The database has one reader, which needn't wait for this.
            let compared = crate::tasks::spawn_blocking(move || {
                shown.compare(id, earlier);
                shown
            });
            match compared.await {
                Ok(compared) => shown = compared,
                Err(_) => return Vec::new(),
            }
            if shown.is_found() {
                break;
            }
        }
        shown.found
    }
}

#[cfg(test)]
#[path = "repeated_text_tests.rs"]
mod tests;
