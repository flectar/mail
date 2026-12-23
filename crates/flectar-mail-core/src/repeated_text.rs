//! Which end of a message repeats an earlier message of its conversation, as
//! a reply does that carries the message it answers below its own text. The
//! reader folds that end away.
//!
//! Marks in the HTML can't tell it: mail programs give a forwarded message
//! the same ones, people write between the lines of a quote, and a sender can
//! put them around anything. So the end has to repeat, from its first word
//! and without a gap, a message that is stored on this device. What is new
//! never counts as repeated, in any language.

use crate::Core;
use crate::db::repo;
use crate::db::repo::sender_identities::OwnAddresses;
use crate::error::Result;
use crate::mime::is_forward_subject;
use crate::models::Address;
use crate::translate::document::{Element, Node, parse};
use rusqlite::{Connection, params};
use std::collections::HashSet;
use std::sync::Arc;

/// The class of a message shown inside another's body
/// ([`crate::mime::with_messages`]). It came as a file, so it is no quote.
pub const EMBEDDED_CLASS: &str = "flectar-embedded-message";

/// How many earlier messages are compared, the newest first, and how much of
/// their bodies is read for it.
const EARLIER_MESSAGES: usize = 20;
const EARLIER_BYTES: usize = 4 * 1024 * 1024;
/// A longer body isn't compared, nor one with more text than the reader shows.
const LONGEST_BODY: usize = 8 * 1024 * 1024;
const LONGEST_TEXT: usize = 1_000_000;
/// A repeated end this long, in bytes, is no coincidence, so older messages
/// needn't be read.
const CLEARLY_REPEATED: usize = 64;

/// Stands for a picture among the characters of a message.
const PICTURE: char = '\u{fffc}';

/// A message's words and pictures, in the form in which a message and its
/// quote are the same: without spaces and line breaks, which mail programs
/// set anew, and without the marks they put around quoted, bold and listed
/// text or change to typographic ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComparedText(String);

impl ComparedText {
    pub fn push_text(&mut self, text: &str) {
        self.0.extend(text.chars().filter(|&c| counts(c)));
    }

    /// A picture, with the words that stand for it.
    pub fn push_picture(&mut self, words: &str) {
        self.0.push(PICTURE);
        self.push_text(words);
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Of a body's HTML, up to the messages shown inside it.
    fn of_html(html: &str) -> Option<Self> {
        let mut text = Self::default();
        text.collect(&parse(html)?);
        Some(text)
    }

    fn of_text(text: &str) -> Self {
        let mut compared = Self::default();
        compared.push_text(text);
        compared
    }

    /// Returns false once a message shown inside this one begins.
    fn collect(&mut self, element: &Element) -> bool {
        if matches!(
            element.name.as_str(),
            "head" | "style" | "script" | "title" | "template"
        ) {
            return true;
        }
        let attribute = |name: &str| {
            element
                .attrs
                .iter()
                .find(|(key, _)| key == name)
                .map_or("", |(_, value)| value.as_str())
        };
        if attribute("class")
            .split_ascii_whitespace()
            .any(|class| class == EMBEDDED_CLASS)
        {
            return false;
        }
        if element.name == "img" {
            self.push_picture(attribute("alt"));
        }
        element.children.iter().all(|child| match child {
            Node::Text(text) => {
                self.push_text(text);
                true
            }
            Node::Element(inner) => self.collect(inner),
        })
    }

    fn without_pictures(&self) -> Option<Self> {
        self.0
            .contains(PICTURE)
            .then(|| Self(self.0.chars().filter(|&c| c != PICTURE).collect()))
    }
}

/// Whether `c` tells a message from its quote. Everything does that a person
/// could answer with, a lone "?" or "+1" too.
fn counts(c: char) -> bool {
    !(c.is_whitespace()
        || c.is_control()
        || matches!(c, '-' | '>' | '*' | '_' | '|' | '"' | '\'' | '`' | PICTURE)
        // Soft hyphen, directional and zero-width marks, typographic dashes,
        // quotation marks and bullets, and the byte order mark.
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{2000}'..='\u{206f}' | '\u{feff}'))
}

/// The length of the longest end of `text` that `earlier` starts with, in
/// time linear in both (the prefix function of Knuth, Morris and Pratt).
fn repeated_length(text: &str, earlier: &str) -> usize {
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
    matched
}

/// A stored body.
#[derive(Default)]
struct Body {
    text: Option<String>,
    html: Option<String>,
}

impl Body {
    fn bytes(&self) -> usize {
        self.text.as_ref().map_or(0, String::len) + self.html.as_ref().map_or(0, String::len)
    }

    fn compared(&self) -> [Option<ComparedText>; 2] {
        [
            self.html.as_deref().and_then(ComparedText::of_html),
            self.text.as_deref().map(ComparedText::of_text),
        ]
    }

    /// Whether something in it could begin a quote. Most mail holds nothing
    /// of the kind, and isn't compared.
    fn may_quote(&self) -> bool {
        const MARKS: [&str; 10] = [
            "<blockquote",
            "gmail_quote",
            "yahoo_quoted",
            "RplyFwdMsg",
            "eplyfwdmessage",
            "appendonsend",
            "OLK_SRC_BODY_SECTION",
            "mail-editor-reference-message",
            "border-top:solid",
            "<hr",
        ];
        self.html
            .as_deref()
            .is_some_and(|html| MARKS.iter().any(|mark| html.contains(mark)))
            || self
                .text
                .as_deref()
                .is_some_and(|text| text.starts_with('>') || text.contains("\n>"))
    }
}

/// The ends of `body` that repeat one of `earlier`, the longest of its HTML
/// and the longest of its text, as [`ComparedText`].
fn repeated_ends(body: &Body, earlier: &[Body]) -> Vec<Arc<str>> {
    let mut own: Vec<(ComparedText, usize)> = body
        .compared()
        .into_iter()
        .flatten()
        .filter(|text| text.0.len() <= LONGEST_TEXT)
        .map(|text| (text, 0))
        .collect();
    for body in earlier {
        for version in body.compared().into_iter().flatten() {
            // Some programs leave the pictures out of what they quote. An
            // end with a picture never repeats a message without its own.
            let bare = version.without_pictures();
            for (text, longest) in &mut own {
                for version in std::iter::once(&version).chain(&bare) {
                    *longest = repeated_length(&text.0, &version.0).max(*longest);
                }
            }
        }
        if own.iter().all(|&(_, longest)| longest >= CLEARLY_REPEATED) {
            break;
        }
    }
    let mut ends: Vec<Arc<str>> = own
        .iter()
        .filter(|&&(_, longest)| longest > 0)
        .map(|(text, longest)| Arc::from(&text.0[text.0.len() - longest..]))
        .collect();
    ends.sort_by_key(|end| std::cmp::Reverse(end.len()));
    ends.dedup();
    ends
}

/// Who a message is from and who got it.
struct People {
    from: String,
    reply_to: Vec<Address>,
    to: Vec<Address>,
    cc: Vec<Address>,
}

/// Whether a message to `recipients` goes on with `earlier` rather than
/// showing it to someone else: it goes to its author, to where its answers
/// go, or to another address it went to as well, such as a mailing list.
/// One's own addresses don't count among those, as a message that a colleague
/// forwards to a person who has it already goes to them too.
fn goes_on_with(recipients: &HashSet<String>, earlier: &People, own: &OwnAddresses) -> bool {
    let addressed = |email: &str| recipients.contains(&email.trim().to_lowercase());
    addressed(&earlier.from)
        || earlier.reply_to.iter().any(|to| addressed(&to.email))
        || earlier
            .to
            .iter()
            .chain(&earlier.cc)
            .any(|to| addressed(&to.email) && !own.contains(&to.email))
}

/// The body of `message_id` and those of the earlier messages it may quote,
/// or none when it quotes nothing.
fn stored_bodies(conn: &Connection, message_id: i64) -> Result<Option<(Body, Vec<Body>)>> {
    let body = |id: i64| {
        conn.prepare_cached(
            "SELECT text_body, html_body FROM message_bodies WHERE message_id = ?1",
        )?
        .query_row([id], |row| {
            Ok(Body {
                text: row.get(0)?,
                html: row.get(1)?,
            })
        })
    };
    let addresses = |json: Option<String>| -> Vec<Address> {
        json.and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    };
    let (thread_id, date, subject, draft, to, cc): (Option<i64>, i64, String, bool, _, _) = conn
        .query_row(
            "SELECT thread_id, date, subject, is_draft, to_json, cc_json
             FROM messages WHERE id = ?1 AND body_state = 'cached'",
            [message_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )?;
    let Some(thread_id) = thread_id.filter(|_| !draft && !is_forward_subject(&subject)) else {
        return Ok(None);
    };
    let recipients: HashSet<String> = addresses(to)
        .iter()
        .chain(&addresses(cc))
        .map(|address| address.email.trim().to_lowercase())
        .collect();
    let own = repo::sender_identities::own_addresses_of_all(conn)?;
    let mut statement = conn.prepare_cached(
        "SELECT m.id, m.from_addr, m.reply_to, m.to_json, m.cc_json FROM messages m
         WHERE m.thread_id = ?1 AND m.date < ?2 AND m.is_draft = 0 AND m.body_state = 'cached'
           AND NOT EXISTS (SELECT 1 FROM folders f WHERE f.id = m.folder_id AND f.role = 'spam')
         ORDER BY m.date DESC, m.id DESC",
    )?;
    let earlier: Vec<i64> = statement
        .query_map(params![thread_id, date], |row| {
            Ok((
                row.get(0)?,
                People {
                    from: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    reply_to: addresses(row.get(2)?),
                    to: addresses(row.get(3)?),
                    cc: addresses(row.get(4)?),
                },
            ))
        })?
        .filter(|row| {
            row.as_ref()
                .map_or(true, |(_, people)| goes_on_with(&recipients, people, &own))
        })
        .take(EARLIER_MESSAGES)
        .map(|row| row.map(|(id, _)| id))
        .collect::<rusqlite::Result<_>>()?;
    if earlier.is_empty() {
        return Ok(None);
    }
    let shown = body(message_id)?;
    if shown.bytes() > LONGEST_BODY || !shown.may_quote() {
        return Ok(None);
    }
    let mut read = 0;
    let mut bodies = Vec::new();
    for id in earlier {
        let earlier = body(id)?;
        read += earlier.bytes();
        if read > EARLIER_BYTES {
            break;
        }
        bodies.push(earlier);
    }
    Ok(Some((shown, bodies)))
}

impl Core {
    /// How the message ends where it repeats an earlier message of its
    /// conversation that is stored on this device, as [`ComparedText`] of
    /// its HTML and of its text. Empty when it doesn't, when it forwards a
    /// message, and when that can't be told.
    pub async fn repeated_ends(&self, message_id: i64) -> Vec<Arc<str>> {
        let bodies = self
            .db
            .read(move |conn| stored_bodies(conn, message_id))
            .await;
        let Ok(Some((body, earlier))) = bodies else {
            return Vec::new();
        };
        // The database has one reader, which needn't wait for this.
        tokio::task::spawn_blocking(move || repeated_ends(&body, &earlier))
            .await
            .unwrap_or_default()
    }
}

#[cfg(test)]
#[path = "repeated_text_tests.rs"]
mod tests;
