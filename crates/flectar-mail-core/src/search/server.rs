//! A query as servers search with it: IMAP `UID SEARCH` criteria, a JMAP
//! `Email/query` filter, Gmail's own search syntax, and Microsoft Graph's
//! `$search` or `$filter`. Each finds mail this device doesn't keep.
//!
//! A part a server can't search for widens what it finds rather than narrows
//! it, as finding a message too many is better than missing one: it matches
//! everything where it counts for a match, and nothing where it counts
//! against one, under a negation.

use super::{Expr, Filter, Text};
use chrono::{NaiveTime, TimeDelta, TimeZone};
use std::collections::HashMap;

/// A server's take on part of a query: it matches everything, nothing, or
/// what a criterion says.
#[derive(Debug, Clone, PartialEq)]
enum Part<T> {
    All,
    Nothing,
    Some(T),
}

impl<T> Part<T> {
    /// Parts that all have to match, joined by `join`.
    fn all_of(parts: Vec<Part<T>>, join: impl FnOnce(Vec<T>) -> T) -> Part<T> {
        let mut kept = Vec::new();
        for part in parts {
            match part {
                Part::All => {}
                Part::Nothing => return Part::Nothing,
                Part::Some(criterion) => kept.push(criterion),
            }
        }
        match kept.len() {
            0 => Part::All,
            1 => Part::Some(kept.remove(0)),
            _ => Part::Some(join(kept)),
        }
    }

    /// Parts any of which matches, joined by `join`.
    fn any_of(parts: Vec<Part<T>>, join: impl FnOnce(Vec<T>) -> T) -> Part<T> {
        let mut kept = Vec::new();
        for part in parts {
            match part {
                Part::All => return Part::All,
                Part::Nothing => {}
                Part::Some(criterion) => kept.push(criterion),
            }
        }
        match kept.len() {
            0 => Part::Nothing,
            1 => Part::Some(kept.remove(0)),
            _ => Part::Some(join(kept)),
        }
    }

    fn not(self, negate: impl FnOnce(T) -> T) -> Part<T> {
        match self {
            Part::All => Part::Nothing,
            Part::Nothing => Part::All,
            Part::Some(criterion) => Part::Some(negate(criterion)),
        }
    }

    /// What a part the server can't search for stands for: everything where
    /// it counts for a match, and nothing where it counts against one.
    fn unsearchable(widening: bool) -> Part<T> {
        if widening { Part::All } else { Part::Nothing }
    }
}

/// What an IMAP server searches for: `UID SEARCH` criteria, whether they need
/// `CHARSET UTF-8` for text outside ASCII, or nothing to search for at all.
/// The criteria are as RFC 3501 writes a command: a string a quoted string
/// can't hold is a literal, `{N}` and CRLF before its N bytes.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ImapSearch {
    Criteria { criteria: String, utf8: bool },
    Nothing,
}

/// Which folders of an account a search looks in, where one request covers a
/// single folder: an IMAP `UID SEARCH`, or a Graph list of a folder's mail.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Folders {
    /// The folders of these roles, which every match is in.
    Roles(Vec<&'static str>),
    /// Every folder, Trash and Spam too.
    All,
    /// Every folder but Trash and Spam, as mail lists leave those out.
    Usual,
}

/// The folders a search of `tree` looks in: those the query keeps every
/// match to, every one for `in:anywhere`, or the usual ones.
pub(crate) fn search_folders(tree: &Expr) -> Folders {
    if names(tree, &|filter| *filter == Filter::Anywhere) {
        return Folders::All;
    }
    let parts: &[Expr] = match tree {
        Expr::And(parts) => parts,
        other => std::slice::from_ref(other),
    };
    let roles = parts
        .iter()
        .filter_map(|part| match part {
            Expr::Filter(Filter::In(role)) => Some(*role),
            _ => None,
        })
        .collect::<Vec<_>>();
    if roles.is_empty() {
        Folders::Usual
    } else {
        Folders::Roles(roles)
    }
}

/// Whether `tree` has a filter that `wanted` picks, anywhere in it.
fn names(tree: &Expr, wanted: &dyn Fn(&Filter) -> bool) -> bool {
    match tree {
        Expr::Text(_) => false,
        Expr::Filter(filter) => wanted(filter),
        Expr::Not(inner) => names(inner, wanted),
        Expr::And(parts) | Expr::Or(parts) => parts.iter().any(|part| names(part, wanted)),
    }
}

/// The `UID SEARCH` criteria for `tree`, with dates as days in `zone`. Folders
/// the query names are left to [`search_folders`]; attachments, their names,
/// and folders named under `OR` or a negation widen the search.
pub(crate) fn imap<Tz: TimeZone>(tree: &Expr, zone: &Tz) -> ImapSearch {
    let mut utf8 = false;
    match imap_part(tree, zone, true, &mut utf8) {
        Part::All => ImapSearch::Criteria {
            criteria: "ALL".to_owned(),
            utf8: false,
        },
        Part::Nothing => ImapSearch::Nothing,
        Part::Some(criteria) => ImapSearch::Criteria { criteria, utf8 },
    }
}

/// `value` as an IMAP string: quoted, or a literal for text outside ASCII
/// or with a line break, which quoted strings can't hold (RFC 3501 section
/// 4.3).
fn imap_string(value: &str, utf8: &mut bool) -> String {
    if value.is_ascii() && !value.contains(['\r', '\n']) {
        return format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""));
    }
    *utf8 |= !value.is_ascii();
    format!("{{{}}}\r\n{value}", value.len())
}

/// The local day of `at`, in milliseconds, and whether `at` is that day's
/// start.
fn local_day<Tz: TimeZone>(at: i64, zone: &Tz) -> Option<(chrono::NaiveDate, bool)> {
    let local = zone.timestamp_millis_opt(at).single()?;
    Some((local.date_naive(), local.time() == NaiveTime::MIN))
}

fn imap_date(day: chrono::NaiveDate) -> String {
    day.format("%d-%b-%Y").to_string()
}

fn imap_part<Tz: TimeZone>(
    expr: &Expr,
    zone: &Tz,
    widening: bool,
    utf8: &mut bool,
) -> Part<String> {
    match expr {
        Expr::Text(Text { words, column, .. }) => {
            let key = match column {
                Some("subject") => "SUBJECT",
                Some("body") => "BODY",
                _ => "TEXT",
            };
            Part::Some(format!("{key} {}", imap_string(words, utf8)))
        }
        Expr::Filter(filter) => match filter {
            Filter::From(from) => Part::Some(format!("FROM {}", imap_string(from, utf8))),
            Filter::To(to) => Part::Some(format!("TO {}", imap_string(to, utf8))),
            Filter::Unread => Part::Some("UNSEEN".to_owned()),
            Filter::Starred => Part::Some("FLAGGED".to_owned()),
            // IMAP dates are whole days: a time inside a day takes in all of
            // it to widen the search, or none of it to narrow it.
            Filter::Before(at) => match local_day(*at, zone) {
                Some((day, true)) => Part::Some(format!("BEFORE {}", imap_date(day))),
                Some((day, false)) if widening => day
                    .checked_add_signed(TimeDelta::days(1))
                    .map_or(Part::All, |next| {
                        Part::Some(format!("BEFORE {}", imap_date(next)))
                    }),
                Some((day, false)) => Part::Some(format!("BEFORE {}", imap_date(day))),
                None => Part::unsearchable(widening),
            },
            Filter::After(at) => match local_day(*at, zone) {
                Some((day, true)) => Part::Some(format!("SINCE {}", imap_date(day))),
                Some((day, false)) if widening => Part::Some(format!("SINCE {}", imap_date(day))),
                Some((day, false)) => day
                    .checked_add_signed(TimeDelta::days(1))
                    .map_or(Part::Nothing, |next| {
                        Part::Some(format!("SINCE {}", imap_date(next)))
                    }),
                None => Part::unsearchable(widening),
            },
            // LARGER is "more than": at least `size` is more than one less.
            Filter::Larger(size) => Part::Some(format!("LARGER {}", size.saturating_sub(1).max(0))),
            Filter::Smaller(size) => Part::Some(format!("SMALLER {size}")),
            Filter::MessageId(id) => Part::Some(format!(
                "HEADER Message-ID {}",
                imap_string(&format!("<{id}>"), utf8)
            )),
            // Every folder is every message, which a search of every folder finds.
            Filter::Anywhere => Part::All,
            Filter::In(_) | Filter::HasAttachment | Filter::Filename(_) => {
                Part::unsearchable(widening)
            }
        },
        Expr::Not(inner) => {
            imap_part(inner, zone, !widening, utf8).not(|inner| format!("NOT {inner}"))
        }
        Expr::And(parts) => Part::all_of(
            parts
                .iter()
                .map(|part| imap_part(part, zone, widening, utf8))
                .collect(),
            |parts| format!("({})", parts.join(" ")),
        ),
        Expr::Or(parts) => Part::any_of(
            parts
                .iter()
                .map(|part| imap_part(part, zone, widening, utf8))
                .collect(),
            |parts| {
                // OR takes two keys: the rest nest in the second.
                let mut parts = parts.into_iter().rev();
                let last = parts.next().unwrap_or_default();
                parts.fold(last, |rest, first| format!("OR {first} {rest}"))
            },
        ),
    }
}

/// A JMAP condition, and conditions joined by AND, OR or NOT.
pub(crate) type JmapFilter = jmap_client::core::query::Filter<jmap_client::email::query::Filter>;

/// What a JMAP server searches for: a filter, every message with none, or
/// nothing to search for at all.
#[derive(Debug)]
pub(crate) enum JmapSearch {
    Filter(Option<JmapFilter>),
    Nothing,
}

/// The JMAP `Email/query` filter for `tree`. `mailboxes` has the account's
/// mailbox ids by folder role, for folders the query names and for the Trash
/// and Spam a search without one leaves out. Attachment names widen the
/// search.
pub(crate) fn jmap(tree: &Expr, mailboxes: &HashMap<&str, Vec<String>>) -> JmapSearch {
    use jmap_client::email::query::Filter as Condition;
    let filter = match jmap_part(tree, mailboxes, true) {
        Part::All => None,
        Part::Nothing => return JmapSearch::Nothing,
        Part::Some(filter) => Some(filter),
    };
    if names(tree, &|filter| {
        matches!(filter, Filter::In(_) | Filter::Anywhere)
    }) {
        return JmapSearch::Filter(filter);
    }
    // Mail lists leave Trash and Spam out unless a search names them.
    let left_out = ["trash", "spam"]
        .iter()
        .filter_map(|role| mailboxes.get(role))
        .flatten()
        .cloned()
        .collect::<Vec<_>>();
    if left_out.is_empty() {
        return JmapSearch::Filter(filter);
    }
    let away = JmapFilter::from(Condition::in_mailbox_other_than(left_out));
    JmapSearch::Filter(Some(match filter {
        None => away,
        Some(filter) => JmapFilter::and([filter, away]),
    }))
}

fn jmap_part(
    expr: &Expr,
    mailboxes: &HashMap<&str, Vec<String>>,
    widening: bool,
) -> Part<JmapFilter> {
    use jmap_client::email::query::Filter as Condition;
    let condition = |condition: Condition| Part::Some(JmapFilter::from(condition));
    // JMAP sizes are 32-bit: anything larger is as large as they go.
    let size = |size: i64| u32::try_from(size.max(0)).unwrap_or(u32::MAX);
    match expr {
        Expr::Text(Text { words, column, .. }) => condition(match column {
            Some("subject") => Condition::subject(words.as_str()),
            Some("body") => Condition::body(words.as_str()),
            _ => Condition::text(words.as_str()),
        }),
        Expr::Filter(filter) => match filter {
            Filter::From(from) => condition(Condition::from(from.as_str())),
            Filter::To(to) => condition(Condition::to(to.as_str())),
            Filter::In(role) => match mailboxes.get(role).map(Vec::as_slice) {
                Some([id]) => condition(Condition::in_mailbox(id.as_str())),
                Some(ids) => Part::Some(JmapFilter::or(
                    ids.iter().map(|id| Condition::in_mailbox(id.as_str())),
                )),
                None => Part::unsearchable(widening),
            },
            Filter::Anywhere => Part::All,
            Filter::Unread => condition(Condition::not_keyword("$seen")),
            Filter::Starred => condition(Condition::has_keyword("$flagged")),
            Filter::HasAttachment => condition(Condition::has_attachment(true)),
            Filter::Before(at) => condition(Condition::before(at.div_euclid(1000))),
            Filter::After(at) => condition(Condition::after(at.div_euclid(1000))),
            Filter::Larger(bytes) => condition(Condition::min_size(size(*bytes))),
            Filter::Smaller(bytes) => condition(Condition::max_size(size(*bytes))),
            Filter::MessageId(id) => {
                condition(Condition::header("Message-ID", Some(format!("<{id}>"))))
            }
            Filter::Filename(_) => Part::unsearchable(widening),
        },
        Expr::Not(inner) => {
            jmap_part(inner, mailboxes, !widening).not(|inner| JmapFilter::not([inner]))
        }
        Expr::And(parts) => Part::all_of(
            parts
                .iter()
                .map(|part| jmap_part(part, mailboxes, widening))
                .collect(),
            JmapFilter::and,
        ),
        Expr::Or(parts) => Part::any_of(
            parts
                .iter()
                .map(|part| jmap_part(part, mailboxes, widening))
                .collect(),
            JmapFilter::or,
        ),
    }
}

/// `tree` in Gmail's search syntax, with times in seconds since the epoch so
/// Gmail doesn't read days in its own time zone.
pub(crate) fn gmail(tree: &Expr) -> String {
    gmail_part(tree, false)
}

/// A value as Gmail reads one word, quoted when it has spaces.
fn gmail_word(value: &str) -> String {
    let value = value.replace('"', "");
    if value.contains(char::is_whitespace) {
        format!("\"{value}\"")
    } else {
        value
    }
}

fn gmail_part(expr: &Expr, nested: bool) -> String {
    match expr {
        Expr::Text(Text {
            words,
            column,
            phrase,
            ..
        }) => {
            // Quoted, punctuation in a word is no operator or group to Gmail.
            let plain = |c: char| c.is_alphanumeric() || matches!(c, '@' | '.' | '-' | '_');
            let words = if *phrase || !words.chars().all(plain) {
                format!("\"{}\"", words.replace('"', ""))
            } else {
                gmail_word(words)
            };
            // Gmail has no operator for the body alone: it searches it anyway.
            match column {
                Some("subject") => format!("subject:{words}"),
                _ => words,
            }
        }
        Expr::Filter(filter) => match filter {
            Filter::From(from) => format!("from:{}", gmail_word(from)),
            Filter::To(to) => format!("to:{}", gmail_word(to)),
            Filter::In("archive") => "-in:inbox".to_owned(),
            Filter::In(role) => format!("in:{role}"),
            Filter::Anywhere => "in:anywhere".to_owned(),
            Filter::Unread => "is:unread".to_owned(),
            Filter::Starred => "is:starred".to_owned(),
            Filter::HasAttachment => "has:attachment".to_owned(),
            Filter::Before(at) => format!("before:{}", at.div_euclid(1000)),
            // With seconds, Gmail's `after:` leaves its own second out.
            Filter::After(at) => format!("after:{}", at.div_euclid(1000) - 1),
            Filter::Larger(size) => format!("larger:{size}"),
            Filter::Smaller(size) => format!("smaller:{size}"),
            Filter::Filename(name) => format!("filename:{}", gmail_word(name)),
            Filter::MessageId(id) => format!("rfc822msgid:{}", gmail_word(id)),
        },
        // Groups come back in parentheses when nested.
        Expr::Not(inner) => format!("-{}", gmail_part(inner, true)),
        Expr::And(parts) => {
            let joined = parts
                .iter()
                .map(|part| gmail_part(part, true))
                .collect::<Vec<_>>()
                .join(" ");
            if nested {
                format!("({joined})")
            } else {
                joined
            }
        }
        Expr::Or(parts) => format!(
            "({})",
            parts
                .iter()
                .map(|part| gmail_part(part, true))
                .collect::<Vec<_>>()
                .join(" OR ")
        ),
    }
}

/// How Microsoft Graph lists what a search looks for. Its messages take
/// `$search` or `$filter`, never both: `$search` alone looks in text,
/// addresses, file names and sizes, and `$filter` alone knows flags, and
/// goes on past the 1,000 messages a `$search` gives. What the one it takes
/// can't say widens it, and [`may_match`] checks that in what comes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GraphSearch {
    /// A query in the Keyword Query Language (KQL), for `$search`.
    Search(String),
    /// An OData expression for `$filter`, which starts with the time
    /// received, as a list sorted by it has to.
    Filter(String),
    Nothing,
}

/// Every message's size, in KQL. A query that only leaves mail out needs
/// something to leave it out of.
const EVERY_SIZE: &str = "size>0";

/// Part of a KQL query, and whether it's what a match must not have.
struct Keyword {
    text: String,
    excluded: bool,
}

/// The Graph request for `tree`. Folders the query names are left to
/// [`search_folders`] and [`may_match`].
pub(crate) fn graph(tree: &Expr) -> GraphSearch {
    if needs_keywords(tree) {
        match keyword_part(tree, false) {
            Part::Some(query) => return GraphSearch::Search(standing_alone(query)),
            Part::Nothing => return GraphSearch::Nothing,
            // Nothing is left to search for, as when `OR` joins words to a
            // flag: every message is listed, without `$search`'s limit.
            Part::All => {}
        }
    }
    let from_the_start = "receivedDateTime ge 1900-01-01T00:00:00Z";
    match graph_filter_part(tree, false) {
        Part::All => GraphSearch::Filter(from_the_start.to_owned()),
        Part::Some(filter) => GraphSearch::Filter(format!("{from_the_start} and {filter}")),
        Part::Nothing => GraphSearch::Nothing,
    }
}

/// The KQL `query` among the mail sent up to the end of `day`.
pub(crate) fn sent_until(query: &str, day: &str) -> String {
    format!("{query} AND sent<={day}")
}

/// The day of [`sent_until`] that takes in all mail sent up to `at`, or None
/// for a time KQL can't name.
pub(crate) fn last_day_sent(at: i64) -> Option<String> {
    keyword_day(at, 1)
}

/// Whether `$filter` can't look for all that `tree` names.
fn needs_keywords(tree: &Expr) -> bool {
    match tree {
        Expr::Text(_) => true,
        Expr::Filter(filter) => matches!(
            filter,
            Filter::From(_)
                | Filter::To(_)
                | Filter::Filename(_)
                | Filter::Larger(_)
                | Filter::Smaller(_)
        ),
        Expr::Not(inner) => needs_keywords(inner),
        Expr::And(parts) | Expr::Or(parts) => parts.iter().any(needs_keywords),
    }
}

/// The parts of a KQL query that all have to match. `NOT` follows what it
/// leaves mail out of.
fn all_keywords(parts: Vec<Keyword>) -> Keyword {
    let (excluded, mut wanted): (Vec<_>, Vec<_>) =
        parts.into_iter().partition(|part| part.excluded);
    if wanted.is_empty() {
        wanted.push(Keyword {
            text: EVERY_SIZE.to_owned(),
            excluded: false,
        });
    }
    let mut text = wanted
        .into_iter()
        .map(|part| part.text)
        .collect::<Vec<_>>()
        .join(" AND ");
    for part in excluded {
        text.push_str(" AND NOT ");
        text.push_str(&part.text);
    }
    Keyword {
        text: format!("({text})"),
        excluded: false,
    }
}

/// `part` as a query of its own.
fn standing_alone(part: Keyword) -> String {
    if part.excluded {
        all_keywords(vec![part]).text
    } else {
        part.text
    }
}

fn any_keyword(parts: Vec<Keyword>) -> Keyword {
    let parts = parts.into_iter().map(standing_alone).collect::<Vec<_>>();
    Keyword {
        text: format!("({})", parts.join(" OR ")),
        excluded: false,
    }
}

/// `value` as KQL takes a value: a word on its own, which also finds the
/// longer words it starts, or in quotes, where colons, parentheses and the
/// words `AND`, `OR` and `NOT` are text. A quote or backslash can't be in
/// one, and Exchange reads either as the space between two words. It takes
/// no curly quotes and no marks for the direction of text either
/// (https://learn.microsoft.com/exchange/policy-and-compliance/ediscovery/message-properties-and-search-operators).
/// None when nothing is left to look for.
fn keyword_value(value: &str, phrase: bool) -> Option<String> {
    let value = value
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{61c}'
                    | '\u{200e}'
                    | '\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{feff}'
            )
        })
        .map(|c| match c {
            '\u{2018}'..='\u{201b}' => '\'',
            c => c,
        })
        .collect::<String>();
    let words = value
        .split(|c: char| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '"' | '\\' | '*' | '\u{201c}'..='\u{201f}')
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if words.chars().all(|c| c.is_ascii_punctuation() || c == ' ') {
        return None;
    }
    let operator = ["AND", "OR", "NOT", "NEAR", "ONEAR", "XRANK", "WORDS"]
        .iter()
        .any(|operator| words.eq_ignore_ascii_case(operator));
    if !phrase && !operator && words.chars().all(char::is_alphanumeric) {
        return Some(format!("{words}*"));
    }
    Some(format!("\"{words}\""))
}

/// The day of `at` in UTC, as KQL reads dates, moved by `days`. A day of
/// room each way takes in every time zone the server could mean.
fn keyword_day(at: i64, days: i64) -> Option<String> {
    use chrono::Datelike;
    let day = chrono::DateTime::from_timestamp_millis(at)?
        .date_naive()
        .checked_add_signed(TimeDelta::days(days))?;
    (1000..=9999)
        .contains(&day.year())
        .then(|| day.format("%Y-%m-%d").to_string())
}

/// `expr`, or with `negated` what it leaves out, in KQL. Negations end at the
/// words they are for, so a part KQL can't say always widens the search.
fn keyword_part(expr: &Expr, negated: bool) -> Part<Keyword> {
    let keyword = |text: Option<String>, excluded: bool| match text {
        Some(text) => Part::Some(Keyword { text, excluded }),
        None => Part::All,
    };
    let named = |property: &str, value: &str| {
        keyword(
            keyword_value(value, false).map(|value| format!("{property}:{value}")),
            negated,
        )
    };
    match expr {
        Expr::Text(Text {
            words,
            column,
            phrase,
            ..
        }) => keyword(
            keyword_value(words, *phrase).map(|value| match column {
                Some(column) => format!("{column}:{value}"),
                // A search without a property leaves the recipients out.
                None => format!("({value} OR recipients:{value})"),
            }),
            negated,
        ),
        Expr::Filter(filter) => match filter {
            Filter::From(from) => named("from", from),
            Filter::To(to) => named("to", to),
            Filter::Filename(name) => named("attachment", name),
            Filter::HasAttachment => keyword(Some(format!("hasAttachments:{}", !negated)), false),
            Filter::Before(at) if !negated => keyword(
                keyword_day(*at, 1).map(|day| format!("received<={day}")),
                false,
            ),
            Filter::After(at) if negated => keyword(
                keyword_day(*at, 1).map(|day| format!("received<={day}")),
                false,
            ),
            Filter::Before(at) | Filter::After(at) => keyword(
                keyword_day(*at, -1).map(|day| format!("received>={day}")),
                false,
            ),
            Filter::Larger(size) if !negated => {
                keyword(Some(format!("size>={}", size.max(&0))), false)
            }
            Filter::Smaller(size) if negated => {
                keyword(Some(format!("size>={}", size.max(&0))), false)
            }
            Filter::Larger(size) | Filter::Smaller(size) => {
                keyword(Some(format!("size<{}", size.max(&0))), false)
            }
            Filter::Anywhere if negated => Part::Nothing,
            Filter::Anywhere
            | Filter::In(_)
            | Filter::Unread
            | Filter::Starred
            | Filter::MessageId(_) => Part::All,
        },
        Expr::Not(inner) => keyword_part(inner, !negated),
        Expr::And(parts) | Expr::Or(parts) => {
            let all = matches!(expr, Expr::And(_)) != negated;
            let parts = parts
                .iter()
                .map(|part| keyword_part(part, negated))
                .collect();
            if all {
                Part::all_of(parts, all_keywords)
            } else {
                Part::any_of(parts, any_keyword)
            }
        }
    }
}

/// `expr`, or with `negated` what it leaves out, for `$filter`.
fn graph_filter_part(expr: &Expr, negated: bool) -> Part<String> {
    let equals = |property: &str, value: &str| {
        Part::Some(format!(
            "{property} {} {value}",
            if negated { "ne" } else { "eq" }
        ))
    };
    let received = |operator: &str, at: i64| {
        use chrono::Datelike;
        match chrono::DateTime::from_timestamp_millis(at)
            .filter(|at| (1000..=9999).contains(&at.year()))
        {
            Some(at) => Part::Some(format!(
                "receivedDateTime {operator} {}",
                at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            )),
            None => Part::All,
        }
    };
    match expr {
        Expr::Text(_) => Part::All,
        Expr::Filter(filter) => match filter {
            Filter::Unread => equals("isRead", "false"),
            Filter::Starred => equals("flag/flagStatus", "'flagged'"),
            Filter::HasAttachment => equals("hasAttachments", "true"),
            Filter::MessageId(id) => equals(
                "internetMessageId",
                &format!("'<{}>'", id.replace('\'', "''")),
            ),
            Filter::Before(at) => received(if negated { "ge" } else { "lt" }, *at),
            Filter::After(at) => received(if negated { "lt" } else { "ge" }, *at),
            Filter::Anywhere if negated => Part::Nothing,
            Filter::Anywhere
            | Filter::In(_)
            | Filter::From(_)
            | Filter::To(_)
            | Filter::Filename(_)
            | Filter::Larger(_)
            | Filter::Smaller(_) => Part::All,
        },
        Expr::Not(inner) => graph_filter_part(inner, !negated),
        Expr::And(parts) | Expr::Or(parts) => {
            let all = matches!(expr, Expr::And(_)) != negated;
            let parts = parts
                .iter()
                .map(|part| graph_filter_part(part, negated))
                .collect();
            let join = |connector: &'static str| {
                move |parts: Vec<String>| format!("({})", parts.join(connector))
            };
            if all {
                Part::all_of(parts, join(" and "))
            } else {
                Part::any_of(parts, join(" or "))
            }
        }
    }
}

/// What a message a server listed says of itself.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Listed<'a> {
    /// The purpose of the folder it's in.
    pub role: Option<&'a str>,
    pub unread: bool,
    pub starred: bool,
    pub has_attachments: bool,
    pub received_ms: Option<i64>,
    pub message_id: Option<&'a str>,
}

/// Whether `message` can match `tree`, as far as what the server says of it
/// tells. The text, names and sizes it was found by are the server's to
/// match.
pub(crate) fn may_match(tree: &Expr, message: &Listed) -> bool {
    matches(tree, message) != Some(false)
}

/// Whether `message` matches `expr`, or None when that can't be told.
fn matches(expr: &Expr, message: &Listed) -> Option<bool> {
    let settled_by = |parts: &[Expr], settles: bool| {
        let mut unknown = false;
        for part in parts {
            match matches(part, message) {
                Some(matched) if matched == settles => return Some(settles),
                Some(_) => {}
                None => unknown = true,
            }
        }
        (!unknown).then_some(!settles)
    };
    match expr {
        Expr::Text(_) => None,
        Expr::Filter(filter) => match filter {
            Filter::From(_)
            | Filter::To(_)
            | Filter::Filename(_)
            | Filter::Larger(_)
            | Filter::Smaller(_) => None,
            Filter::Anywhere => Some(true),
            Filter::In(role) => Some(message.role == Some(role)),
            Filter::Unread => Some(message.unread),
            Filter::Starred => Some(message.starred),
            Filter::HasAttachment => Some(message.has_attachments),
            Filter::Before(at) => message.received_ms.map(|received| received < *at),
            Filter::After(at) => message.received_ms.map(|received| received >= *at),
            Filter::MessageId(id) => Some(
                message
                    .message_id
                    .is_some_and(|own| own.trim().trim_matches(['<', '>']) == id),
            ),
        },
        Expr::Not(inner) => matches(inner, message).map(|matched| !matched),
        Expr::And(parts) => settled_by(parts, false),
        Expr::Or(parts) => settled_by(parts, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::parse_at;
    use chrono::{DateTime, FixedOffset};
    use serde_json::{Value, json};

    fn now() -> DateTime<FixedOffset> {
        FixedOffset::east_opt(3600)
            .unwrap()
            .with_ymd_and_hms(2026, 11, 16, 15, 30, 0)
            .unwrap()
    }

    fn tree(query: &str) -> Expr {
        parse_at(query, &now()).tree.expect("a query")
    }

    fn imap_criteria(query: &str) -> ImapSearch {
        imap(&tree(query), &FixedOffset::east_opt(3600).unwrap())
    }

    fn criteria(query: &str) -> String {
        match imap_criteria(query) {
            ImapSearch::Criteria { criteria, .. } => criteria,
            ImapSearch::Nothing => panic!("{query} searches for nothing"),
        }
    }

    #[test]
    fn imap_criteria_say_the_query_as_search_keys() {
        assert_eq!(
            criteria("invoice from:ana is:unread"),
            "(TEXT \"invoice\" FROM \"ana\" UNSEEN)"
        );
        assert_eq!(
            criteria("subject:plan body:\"next week\""),
            "(SUBJECT \"plan\" BODY \"next week\")"
        );
        assert_eq!(
            criteria("from:a OR from:b OR from:c"),
            "OR FROM \"a\" OR FROM \"b\" FROM \"c\""
        );
        assert_eq!(
            criteria("report -(draft OR old)"),
            "(TEXT \"report\" NOT OR TEXT \"draft\" TEXT \"old\")"
        );
        assert_eq!(
            criteria("larger:1M smaller:5M"),
            "(LARGER 999999 SMALLER 5000000)"
        );
        assert_eq!(criteria("is:starred"), "FLAGGED");
        // Backslashes are escaped; text outside ASCII goes as a literal,
        // in UTF-8.
        assert_eq!(
            imap_criteria("from:a\\b café"),
            ImapSearch::Criteria {
                criteria: "(FROM \"a\\\\b\" TEXT {5}\r\ncafé)".to_owned(),
                utf8: true,
            }
        );
        assert_eq!(
            criteria("仕事 OR from:Déjà"),
            "OR TEXT {6}\r\n仕事 FROM {6}\r\nDéjà"
        );
    }

    #[test]
    fn imap_dates_are_whole_days_widened_by_times_inside_them() {
        // Days from the query are whole days in the local zone.
        assert_eq!(
            criteria("after:2026/01/05 before:2026/02/01"),
            "(SINCE 05-Jan-2026 BEFORE 01-Feb-2026)"
        );
        // Three days ago at 15:30: since the whole of that day, and before
        // the end of it.
        assert_eq!(criteria("newer_than:3d"), "SINCE 13-Nov-2026");
        assert_eq!(criteria("older_than:3d"), "BEFORE 14-Nov-2026");
        // Negated, the days narrow instead, so the search still widens.
        assert_eq!(criteria("-newer_than:3d"), "NOT SINCE 14-Nov-2026");
    }

    #[test]
    fn what_imap_cant_search_for_widens_the_search() {
        assert_eq!(criteria("invoice has:attachment"), "TEXT \"invoice\"");
        assert_eq!(criteria("filename:pdf"), "ALL");
        // Negated, it still widens: every message rather than none.
        assert_eq!(criteria("invoice -has:attachment"), "TEXT \"invoice\"");
        assert_eq!(criteria("invoice OR has:attachment"), "ALL");
        assert_eq!(criteria("-(invoice has:attachment)"), "ALL");
        assert_eq!(imap_criteria("-in:anywhere"), ImapSearch::Nothing);
    }

    #[test]
    fn imap_searches_the_folders_a_query_keeps_to() {
        assert_eq!(search_folders(&tree("invoice")), Folders::Usual);
        assert_eq!(
            search_folders(&tree("in:sent invoice")),
            Folders::Roles(vec!["sent"])
        );
        assert_eq!(search_folders(&tree("in:anywhere invoice")), Folders::All);
        // Under OR the folder doesn't keep every match: the usual folders.
        assert_eq!(search_folders(&tree("in:sent OR from:ana")), Folders::Usual);
        assert_eq!(criteria("in:sent invoice"), "TEXT \"invoice\"");
    }

    fn mailboxes() -> HashMap<&'static str, Vec<String>> {
        [("inbox", "m1"), ("trash", "m7"), ("spam", "m8")]
            .into_iter()
            .map(|(role, id)| (role, vec![id.to_owned()]))
            .collect()
    }

    /// The filter JMAP gets for `query`, as JSON; `null` for every message.
    fn jmap_json(query: &str, mailboxes: &HashMap<&str, Vec<String>>) -> Option<Value> {
        match jmap(&tree(query), mailboxes) {
            JmapSearch::Filter(filter) => Some(serde_json::to_value(filter).unwrap()),
            JmapSearch::Nothing => None,
        }
    }

    #[test]
    fn jmap_filters_say_the_query_and_leave_out_trash_and_spam() {
        assert_eq!(
            jmap_json("invoice from:ana", &mailboxes()),
            Some(json!({"operator": "AND", "conditions": [
                {"operator": "AND", "conditions": [{"text": "invoice"}, {"from": "ana"}]},
                {"inMailboxOtherThan": ["m7", "m8"]},
            ]}))
        );
        assert_eq!(
            jmap_json(
                "in:archive",
                &HashMap::from([("archive", vec!["m2".to_owned(), "m3".to_owned()])])
            ),
            Some(json!({"operator": "OR", "conditions": [
                {"inMailbox": "m2"}, {"inMailbox": "m3"}
            ]}))
        );
        assert_eq!(
            jmap_json("in:inbox is:unread larger:2K", &mailboxes()),
            Some(json!({"operator": "AND", "conditions": [
                {"inMailbox": "m1"}, {"notKeyword": "$seen"}, {"minSize": 2000},
            ]}))
        );
        assert_eq!(
            jmap_json("in:anywhere -subject:draft", &mailboxes()),
            Some(json!({"operator": "NOT", "conditions": [{"subject": "draft"}]}))
        );
        assert_eq!(
            jmap_json("in:trash OR is:starred", &mailboxes()),
            Some(json!({"operator": "OR", "conditions": [
                {"inMailbox": "m7"}, {"hasKeyword": "$flagged"},
            ]}))
        );
        assert_eq!(
            jmap_json("in:anywhere after:2026/01/05", &mailboxes()),
            Some(json!({"after": "2026-01-04T23:00:00Z"}))
        );
        // An attachment name widens: every message of the account.
        assert_eq!(
            jmap_json("filename:pdf", &HashMap::new()),
            Some(Value::Null)
        );
        assert_eq!(
            jmap_json("filename:pdf", &mailboxes()),
            Some(json!({"inMailboxOtherThan": ["m7", "m8"]}))
        );
        assert_eq!(jmap_json("-in:anywhere", &mailboxes()), None);
    }

    #[test]
    fn gmail_searches_with_its_own_syntax_and_exact_times() {
        assert_eq!(
            gmail(&tree("invoice from:ana has:attachment")),
            "invoice from:ana has:attachment"
        );
        assert_eq!(
            gmail(&tree("l'offre subject:a:b")),
            "\"l'offre\" subject:\"a:b\""
        );
        assert_eq!(
            gmail(&tree("subject:\"next week\" body:plan \"two words\"")),
            "subject:\"next week\" plan \"two words\""
        );
        assert_eq!(
            gmail(&tree("dinner OR movie friday")),
            "(dinner OR movie) friday"
        );
        assert_eq!(
            gmail(&tree("report -(draft OR old) -from:billing")),
            "report -(draft OR old) -from:billing"
        );
        assert_eq!(
            gmail(&tree("after:2026/01/05 larger:10M filename:pdf in:archive")),
            "after:1767567599 larger:10000000 filename:pdf -in:inbox"
        );
        assert_eq!(
            gmail(&tree("in:anywhere is:starred")),
            "in:anywhere is:starred"
        );
    }

    #[test]
    fn graph_looks_for_words_with_search_and_for_flags_with_filter() {
        let search = |query: &str| match graph(&tree(query)) {
            GraphSearch::Search(query) => query,
            other => panic!("{query} gives {other:?}"),
        };
        assert_eq!(
            search("invoice from:ana has:attachment"),
            "((invoice* OR recipients:invoice*) AND from:ana* AND hasAttachments:true)"
        );
        assert_eq!(
            search("subject:\"next week\" body:plan filename:pdf to:ben@one.example"),
            "(subject:\"next week\" AND body:plan* AND attachment:pdf* AND to:\"ben@one.example\")"
        );
        assert_eq!(
            search("(from:ana OR from:ben) -subject:draft"),
            "((from:ana* OR from:ben*) AND NOT subject:draft*)"
        );
        // Dates are days in UTC with one of room; sizes are bytes.
        assert_eq!(
            search("from:ana after:2026/01/05 before:2026/02/01"),
            "(from:ana* AND received>=2026-01-03 AND received<=2026-02-01)"
        );
        assert_eq!(
            search("larger:1M smaller:5M"),
            "(size>=1000000 AND size<5000000)"
        );
        // A query that only leaves out says what from, in an OR too.
        assert_eq!(search("-from:ana"), "(size>0 AND NOT from:ana*)");
        assert_eq!(
            search("from:ben OR -from:ana"),
            "(from:ben* OR (size>0 AND NOT from:ana*))"
        );
        assert_eq!(
            search("-(from:ana larger:1M)"),
            "((size>0 AND NOT from:ana*) OR size<1000000)"
        );

        let filter = |query: &str| match graph(&tree(query)) {
            GraphSearch::Filter(filter) => filter
                .strip_prefix("receivedDateTime ge 1900-01-01T00:00:00Z")
                .expect("the sorted property comes first")
                .to_owned(),
            other => panic!("{query} gives {other:?}"),
        };
        assert_eq!(filter("in:inbox"), "");
        assert_eq!(
            filter("is:unread -is:starred has:attachment"),
            " and (isRead eq false and flag/flagStatus ne 'flagged' and hasAttachments eq true)"
        );
        assert_eq!(
            filter("after:2026/01/05 OR -after:2025/01/05"),
            " and (receivedDateTime ge 2026-01-04T23:00:00.000Z or receivedDateTime lt 2025-01-04T23:00:00.000Z)"
        );
        assert_eq!(
            filter("rfc822msgid:<o'neil@one.example>"),
            " and internetMessageId eq '<o''neil@one.example>'"
        );
        assert_eq!(graph(&tree("-in:anywhere")), GraphSearch::Nothing);
        assert_eq!(graph(&tree("invoice -in:anywhere")), GraphSearch::Nothing);
    }

    #[test]
    fn what_graph_cant_search_for_widens_the_search() {
        let words = "(invoice* OR recipients:invoice*)";
        for query in [
            "invoice is:unread",
            "invoice -is:starred",
            "invoice in:sent",
            "invoice rfc822msgid:a@one.example",
            "invoice (is:unread OR from:ana)",
        ] {
            assert_eq!(
                graph(&tree(query)),
                GraphSearch::Search(words.to_owned()),
                "{query}"
            );
        }
        // Either part can match, so every message is listed.
        assert_eq!(
            graph(&tree("invoice OR is:unread")),
            GraphSearch::Filter("receivedDateTime ge 1900-01-01T00:00:00Z".into())
        );
    }

    #[test]
    fn text_stays_text_in_a_graph_search() {
        let from = |value: &str| {
            let tree = Expr::Filter(Filter::From(value.to_owned()));
            match graph(&tree) {
                GraphSearch::Search(query) => query,
                other => panic!("{value} gives {other:?}"),
            }
        };
        assert_eq!(from("a\" OR from:\"b"), "from:\"a OR from: b\"");
        assert_eq!(from("a\\b"), "from:\"a b\"");
        assert_eq!(from("a\\"), "from:a*");
        assert_eq!(from("re:(plan)"), "from:\"re:(plan)\"");
        assert_eq!(from("not"), "from:\"not\"");
        assert_eq!(from("\u{201c}ana\u{201d}"), "from:ana*");
        assert_eq!(from("O\u{2019}Neil"), "from:\"O'Neil\"");
        assert_eq!(from("\u{200f}שלום\u{200e}"), "from:שלום*");
        assert_eq!(from("仕事"), "from:仕事*");
        assert_eq!(from("Déjà vu"), "from:\"Déjà vu\"");
        assert_eq!(from("Привет"), "from:Привет*");
        assert_eq!(from("🎉"), "from:\"🎉\"");
        // Nothing to look for is no reason to leave a message out.
        assert_eq!(
            graph(&Expr::Filter(Filter::From("\"*\"".into()))),
            GraphSearch::Filter("receivedDateTime ge 1900-01-01T00:00:00Z".into())
        );
    }

    #[test]
    fn what_a_message_says_of_itself_settles_what_the_server_left_open() {
        let message = Listed {
            role: Some("sent"),
            unread: false,
            starred: true,
            has_attachments: false,
            received_ms: Some(1_790_000_000_000),
            message_id: Some("<a@one.example>"),
        };
        for (query, matched) in [
            ("invoice", true),
            ("invoice is:starred in:sent", true),
            ("invoice is:unread", false),
            ("invoice -is:starred", false),
            ("invoice in:inbox", false),
            ("invoice OR is:unread", true),
            ("is:unread OR in:inbox", false),
            ("-(invoice is:starred)", true),
            ("-(invoice OR is:starred)", false),
            ("invoice rfc822msgid:a@one.example", true),
            ("invoice rfc822msgid:b@one.example", false),
            ("invoice before:1790000000", false),
            ("invoice after:1790000000", true),
            ("invoice -in:anywhere", false),
        ] {
            assert_eq!(may_match(&tree(query), &message), matched, "{query}");
        }
    }

    #[test]
    fn a_message_id_names_its_message_on_every_server() {
        assert_eq!(
            criteria("rfc822msgid:<CAF=x+y@mail.example.com>"),
            "HEADER Message-ID \"<CAF=x+y@mail.example.com>\""
        );
        assert_eq!(
            jmap_json("in:anywhere rfc822msgid:abc.123@example.com", &mailboxes()),
            Some(json!({"header": ["Message-ID", "<abc.123@example.com>"]}))
        );
        assert_eq!(
            gmail(&tree("rfc822msgid:abc.123@example.com in:anywhere")),
            "rfc822msgid:abc.123@example.com in:anywhere"
        );
    }
}

#[cfg(test)]
mod core_tests {
    use crate::Core;
    use crate::accounts::credentials::DevelopmentFileCredentialStore;
    use crate::config::Paths;
    use std::sync::Arc;

    /// What a search of the servers found shows in the same search of the
    /// mail list, whether or not the copy kept here matches it, until it goes
    /// to Trash. Flags still count.
    #[tokio::test]
    async fn the_mail_list_shows_what_the_server_found() {
        let directory = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        ));
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
                .await
                .unwrap();
        let (thread_id, message_id) = core
            .db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                let seeded =
                    crate::db::testutil::seed_message(conn, "ana@one.dev", "Numbers", false);
                crate::db::repo::search::index_message(conn, seeded.1)?;
                Ok(seeded)
            })
            .await
            .unwrap();
        let threads = |query: &str| {
            let core = core.clone();
            let query = query.to_owned();
            async move {
                let page = core
                    .search_chronological_page(query.clone(), None, None, 20)
                    .await
                    .unwrap();
                let messages = core
                    .search_messages_page(query, Some(1), None, 20)
                    .await
                    .unwrap();
                (
                    page.threads
                        .iter()
                        .map(|thread| thread.id)
                        .collect::<Vec<_>>(),
                    messages
                        .messages
                        .iter()
                        .map(|message| message.id)
                        .collect::<Vec<_>>(),
                )
            }
        };
        assert_eq!(threads("invoice").await, (vec![], vec![]));

        // The server matched its body, which isn't here.
        core.remember_found(" invoice ", &[message_id]);
        core.remember_found("is:starred invoice", &[message_id]);
        assert_eq!(
            threads("invoice").await,
            (vec![thread_id], vec![message_id])
        );
        assert_eq!(threads("receipt").await, (vec![], vec![]));
        // Its size isn't known here, so the server's word counts.
        core.remember_found("larger:5M invoice", &[message_id]);
        assert_eq!(
            threads("larger:5M invoice").await,
            (vec![thread_id], vec![message_id])
        );
        // A download given up says only the least its size can be. The whole
        // message then tells.
        let sized = |size: i64, body: &'static str| {
            let db = core.db.clone();
            async move {
                db.write(move |conn| {
                    conn.execute(
                        "UPDATE messages SET ews_id = 'm', size = ?2, body_state = ?3
                         WHERE id = ?1",
                        rusqlite::params![message_id, size, body],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            }
        };
        core.remember_found("larger:30M invoice", &[message_id]);
        sized(26_214_401, "none").await;
        assert_eq!(
            threads("larger:30M invoice").await,
            (vec![thread_id], vec![message_id])
        );
        sized(26_214_401, "cached").await;
        assert_eq!(threads("larger:30M invoice").await, (vec![], vec![]));
        // Starred is checked here, and it isn't.
        assert_eq!(threads("is:starred invoice").await, (vec![], vec![]));

        core.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Trash', 'trash')",
                    [],
                )?;
                conn.execute(
                    "UPDATE messages SET folder_id = 2 WHERE id = ?1",
                    [message_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(threads("invoice").await, (vec![], vec![]));
    }

    /// Accounts with no server to search say so, and one that isn't
    /// connected says why, without holding up the rest.
    #[tokio::test]
    async fn accounts_that_cant_be_searched_say_so() {
        let directory = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        ));
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
                .await
                .unwrap();
        core.db
            .write(|conn| {
                crate::db::testutil::seed_account(conn);
                conn.execute(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                     incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                     mail_protocol, ews_url, settings_json)
                     VALUES (2, 'pop@test.dev', 'generic', 'password', 'pop', 'h', 995,
                             'h', 587, 0, 'pop3', '', '{}'),
                            (4, 'ews@one.example', 'generic', 'password', 'ews', '', 0,
                             '', 0, 0, 'exchange', 'https://mail.one.example/ews', '{}'),
                            (5, 'graph@one.example', 'microsoft', 'oauth2', 'graph', '', 0,
                             '', 0, 0, 'graph', '', '{}')",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let page = core
            .search_server("invoice".into(), vec![1, 2, 3, 4, 5], Vec::new(), 25)
            .await
            .unwrap();
        // 3 is no account at all.
        assert_eq!(page.unsearchable, [2, 3, 4]);
        let offline = "The account isn't connected.".to_owned();
        assert_eq!(page.failed, [(1, offline.clone()), (5, offline)]);
        assert!(page.threads.is_empty() && page.messages.is_empty() && page.cursors.is_empty());

        // An empty search has nothing to look for.
        let page = core
            .search_server("  ".into(), vec![1, 2], Vec::new(), 25)
            .await
            .unwrap();
        assert!(page.unsearchable.is_empty() && page.failed.is_empty());
    }
}
