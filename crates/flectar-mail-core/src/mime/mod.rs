//! MIME parsing (mail-parser), HTML sanitization (ammonia), and outgoing
//! message construction (mail-builder).

use crate::error::{CoreError, Result};
use crate::models::{Address, Importance, SenderVerification};
use authentication::{AuthenticationResult, AuthenticationResults};
use mail_parser::{Encoding, MimeHeaders, PartType};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};

mod authentication;
mod calendar_files;
mod embedded;
pub mod flowed;
mod html_text;
pub mod msg;
mod nesting;
mod rtf;
mod seven_bit;
mod text_encoding;
pub mod tnef;

pub use seven_bit::{seven_bit, seven_bit_for_signing};

pub(crate) use calendar_files::{CalendarPart, Calendars, calendar_part};
pub use embedded::{
    EmbeddedHeaders, EmbeddedMessage, is_message_type, message_file_name, message_file_stem,
};
pub(crate) use embedded::{message_text, planned_messages, with_messages};
pub(crate) use html_text::{description_is_html, html_description, html_to_text};
pub use text_encoding::TextEncoding;
use text_encoding::{ReadPart, Reading};
pub(crate) use text_encoding::{country_of, encoding_of, may_be_misread};

/// Retains our submission identity when a provider replaces Message-ID.
pub const SUBMISSION_ID_HEADER: &str = "X-Flectar-Submission-ID";

#[derive(Debug, Clone, Default)]
pub struct ParsedHeaders {
    pub message_id: Option<String>,
    pub submission_id: Option<String>,
    pub subject: String,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    /// Where the author asks replies to go (RFC 5322 section 3.6.2), in
    /// place of From. Empty when the message names none.
    pub reply_to: Vec<Address>,
    pub date_ms: Option<i64>,
    /// The date of the topmost Received field: when the last server on the
    /// way, normally the recipient's own, took the message in (RFC 5322
    /// section 3.6.7). It is the closest the message comes to recording its
    /// arrival, as that server adds it on top of any a sender wrote.
    pub received_ms: Option<i64>,
    /// The Message-IDs of In-Reply-To, then those of References it lacks, in
    /// the order threading looks for them.
    pub references: Vec<String>,
    /// The same Message-IDs in the order a reply passes them on: References
    /// as written, oldest first, then those only In-Reply-To has (RFC 5322
    /// section 3.6.4).
    pub reference_chain: Vec<String>,
    pub is_automated: bool,
    /// It held text in no encoding it named, which was worked out. Someone
    /// else who read it may have read it otherwise.
    pub reread: bool,
    /// Of a header read alone: a repair of the text encoding would read
    /// something of it in another one, which may show the same.
    pub repair_differs: bool,
    /// Raw List-Unsubscribe header value, e.g. "<https://…>, <mailto:…>".
    pub list_unsubscribe: Option<String>,
    /// Raw List-Unsubscribe-Post header value; "List-Unsubscribe=One-Click"
    /// marks the HTTPS URI above as an RFC 8058 one-click endpoint.
    pub list_unsubscribe_post: Option<String>,
    /// The list's identifier from List-Id (RFC 2919), lowercase and without
    /// its description or angle brackets.
    pub list_id: Option<String>,
    /// The address that takes mail for the list, from List-Post.
    pub list_post: Option<String>,
    /// The party that actually transmitted the message, when its domain does
    /// NOT align with From: (mailing lists, ESPs, send-on-behalf - and mail
    /// whose From: is spoofed). First misaligned identity out of the RFC 5322
    /// Sender:, the receiver-stamped Return-Path, and the DKIM d= domain;
    /// None when everything aligns with From:.
    pub via: Option<String>,
    /// Strongest authentication result in the topmost Authentication-Results
    /// field, whoever wrote it.
    pub sender_verification: SenderVerification,
    /// That field, which counts only once `repo::messages::vouches` finds
    /// that the account's server wrote it.
    pub authentication_stamp: Option<AuthenticationStamp>,
    /// Where a read receipt was asked to go (RFC 8098
    /// Disposition-Notification-To). Empty when the message asks for none,
    /// or for one this client must not send.
    pub receipt_to: Vec<Address>,
    /// RFC 8098 section 2.1 wants the user's confirmation before a receipt
    /// goes out: there is no Return-Path, it differs from the receipt
    /// address, or several receipt addresses are listed.
    pub receipt_confirm: bool,
    /// The message is a read receipt that came back: a multipart/report
    /// (RFC 6522) of report-type disposition-notification. False when the
    /// fetch left Content-Type out.
    pub disposition_report: bool,
    /// How important the sender marked the message.
    pub importance: Importance,
}

/// A message's topmost Authentication-Results field. A server that adds one
/// to every message it receives puts its own there, above any the sender
/// wrote (RFC 8601 section 4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticationStamp {
    /// Who says they wrote it: the authserv-id (RFC 8601 section 2.2),
    /// lowercase. None when the field opens with a result instead, as
    /// Microsoft's servers long wrote theirs, and empty, which names no
    /// server, when the field doesn't read.
    pub authserv_id: Option<String>,
    /// What to note when this app puts the message in an account, to know the
    /// field again there: SHA-256 digests of the field, without comments or
    /// whitespace, together with the Message-ID, together with the Date, and
    /// as one that some message had. Microsoft writes the same field on much
    /// of a sender's mail, so the field alone would stand for all of it. It
    /// is noted alone only when the message lacks a plain Message-ID or Date,
    /// as a server may add its own.
    pub as_copied: Vec<[u8; 32]>,
    /// The notes that show the message may be such a copy: its Message-ID or
    /// its Date is enough, in case the server replaced the other. When it
    /// lacks one, the field on any copy is.
    pub known_by: Vec<[u8; 32]>,
}

#[derive(Debug, Clone)]
pub struct ParsedAttachment {
    pub part_id: String,
    pub filename: Option<String>,
    pub mime_type: Option<String>,
    pub size: i64,
    pub content_id: Option<String>,
    pub is_inline: bool,
    /// It's a file of a message that is one of the files, listed with them:
    /// it goes where that message goes (#257).
    pub inside_message: bool,
}

/// Schema version written into `messages.mime_plan_json`.
/// Bumped to 3 when `is_inline` stopped treating a bare Content-ID as proof of
/// an embedded part, to 4 when the body began showing the messages it
/// carries (#455), to 5 when a part that is all of its message's body began
/// to be read through that message, and a message that is all a forwarded
/// message began to number that message's parts below 1, and to 6 when
/// calendar files of other types than text/calendar, such as tickets sent as
/// application/octet-stream, began to be read for their events (#260), and to
/// 7 when file names a server sends in RFC 2231 form began to be read (#768),
/// and to 8 when the body began showing a message sent as an attachment too
/// (#257): plans stored under an older rule are rebuilt on demand.
pub const MIME_PLAN_VERSION: u8 = 8;

/// A compact, serializable description of the IMAP sections needed to make a
/// message readable without downloading unrelated attachment bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MimePlan {
    pub version: u8,
    #[serde(default)]
    pub text_sections: Vec<PlannedTextSection>,
    #[serde(default)]
    pub attachments: Vec<PlannedAttachment>,
    /// The messages inside the message that its body shows (#455), each
    /// after the message it is inside of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<PlannedMessage>,
}

impl Default for MimePlan {
    fn default() -> Self {
        Self {
            version: MIME_PLAN_VERSION,
            text_sections: Vec::new(),
            attachments: Vec::new(),
            messages: Vec::new(),
        }
    }
}

impl MimePlan {
    /// Where IMAP finds each of `text_sections`, for
    /// [`crate::imap::fetch_content_sections`].
    pub fn text_parts(&self) -> Vec<PartLocation> {
        self.text_sections
            .iter()
            .map(PlannedTextSection::location)
            .collect()
    }

    /// Where IMAP finds the planned part numbered `section`.
    pub fn part_location(&self, section: &str) -> Option<PartLocation> {
        self.attachments
            .iter()
            .map(PlannedAttachment::location)
            .chain(self.text_sections.iter().map(PlannedTextSection::location))
            .find(|location| location.section == section)
    }

    /// The paperclip signal deliberately excludes embedded CID images.
    pub fn has_file_attachments(&self) -> bool {
        self.attachments.iter().any(PlannedAttachment::is_file)
    }

    /// The message carries a read receipt's report (RFC 8098). The part is
    /// no text to read, so the plan lists it with the files. One inside a
    /// message the body shows is that message's.
    pub fn carries_disposition_report(&self) -> bool {
        self.attachments
            .iter()
            .any(|part| part.message.is_none() && is_disposition_report_part(&part.mime_type))
    }

    /// The encoded size of every planned part, each counted once. The parts
    /// of a message the body shows are inside that message's own.
    pub fn encoded_size(&self) -> u64 {
        let mut seen = std::collections::HashSet::new();
        self.text_sections
            .iter()
            .filter(|part| part.message.is_none())
            .map(|part| (&part.section, part.size))
            .chain(
                self.attachments
                    .iter()
                    .filter(|part| part.message.is_none())
                    .map(|part| (&part.section, part.size)),
            )
            .filter(|(section, _)| seen.insert(*section))
            .map(|(_, size)| u64::from(size))
            .sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSectionKind {
    Plain,
    Html,
    Calendar,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedTextSection {
    /// Numeric IMAP BODY section, for example `1` or `2.1`.
    pub section: String,
    pub kind: TextSectionKind,
    pub mime_type: String,
    pub charset: Option<String>,
    pub transfer_encoding: String,
    /// Encoded octet count reported by BODYSTRUCTURE.
    pub size: u32,
    /// The message in [`MimePlan::messages`] the section is the text of, or
    /// None for the message's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<u16>,
    /// See [`PartLocation::whole_body`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole_body: bool,
}

impl PlannedTextSection {
    /// Where IMAP finds the part.
    pub fn location(&self) -> PartLocation {
        PartLocation {
            section: self.section.clone(),
            whole_body: self.whole_body,
        }
    }
}

/// Where IMAP finds a planned part's MIME header and content.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartLocation {
    /// Numeric IMAP BODY section, for example `1` or `2.1`.
    pub section: String,
    /// The part is all of its message's body, the message being the one
    /// fetched or one inside it, rather than a part of a multipart body. Its
    /// MIME header is then the message's header (RFC 2045 section 3), read
    /// as that message's HEADER.FIELDS with the content as its TEXT (RFC
    /// 3501 section 6.4.5). Servers differ on what `<section>.MIME` holds
    /// for such a part, and some send the part's content.
    pub whole_body: bool,
}

/// A message inside the message that its body shows (#455).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedMessage {
    /// Numeric IMAP BODY section of its message/rfc822 part, for example `2`.
    pub section: String,
    /// The message in [`MimePlan::messages`] it is inside of, or None when it
    /// is the message's own.
    #[serde(default)]
    pub parent: Option<u16>,
    pub headers: EmbeddedHeaders,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedAttachment {
    /// Numeric IMAP BODY section, for example `2` or `3.1`.
    pub section: String,
    pub filename: Option<String>,
    pub mime_type: String,
    pub size: u32,
    pub content_id: Option<String>,
    pub is_inline: bool,
    pub transfer_encoding: String,
    /// The message in [`MimePlan::messages`] the file belongs to, or None
    /// for the message's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<u16>,
    /// See [`PartLocation::whole_body`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole_body: bool,
}

impl PlannedAttachment {
    /// Where IMAP finds the part.
    pub fn location(&self) -> PartLocation {
        PartLocation {
            section: self.section.clone(),
            whole_body: self.whole_body,
        }
    }
}

/// `text` without Unicode's bidirectional controls (its `Bidi_Control`
/// characters). They make a name read as something else, with a
/// right-to-left override `invoice_\u{202E}fdp.exe` shows as
/// `invoice_exe.pdf`. Right-to-left names read the same without them, since
/// the bidirectional algorithm orders their letters by itself. Joiners stay,
/// as Persian text and emoji need them.
pub fn without_bidi_controls(text: &str) -> std::borrow::Cow<'_, str> {
    fn is_bidi_control(c: char) -> bool {
        matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
    }
    if text.contains(is_bidi_control) {
        text.chars()
            .filter(|&c| !is_bidi_control(c))
            .collect::<String>()
            .into()
    } else {
        text.into()
    }
}

/// An attachment's stored name the way the app shows it and saves it under.
/// Rows synced before encoded-words were decoded get decoded here.
pub fn shown_attachment_name(stored: &str) -> String {
    without_bidi_controls(&decode_encoded_words(stored)).into_owned()
}

/// The name that the app gives attachment `id` when its shown name is empty.
pub(crate) fn unnamed_attachment_name(id: i64) -> String {
    format!("attachment-{id}")
}

/// A sender's or recipient's display name the way it is stored.
pub(crate) fn display_name(name: &str) -> Option<String> {
    Some(without_bidi_controls(name).trim().to_owned()).filter(|name| !name.is_empty())
}

/// Decode RFC 2047 encoded-words (`=?charset?enc?text?=`) embedded in a header
/// parameter value. IMAP BODYSTRUCTURE hands back `name`/`filename` parameters
/// verbatim, and many mailers place encoded-words there (even though RFC 2231
/// is the standard mechanism for non-ASCII parameters), so an attachment can
/// arrive named `=?utf-8?B?R2nhuqNp...?=`. Full-message parsing goes through
/// mail-parser, which already decodes these; this covers the BODYSTRUCTURE-only
/// path. Plain text and unrecognized tokens pass through unchanged, so this is
/// idempotent and safe to also apply when reading rows synced before the fix.
pub(crate) fn decode_encoded_words(value: &str) -> String {
    use mail_parser::parsers::MessageStream;

    // Cheap reject: no encoded-word can exist without this marker.
    if !value.contains("=?") {
        return value.to_string();
    }

    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut cursor = 0; // start of the plain-text run not yet copied to `out`
    let mut i = 0;
    // End index of the previously decoded encoded-word; RFC 2047 §6.2 says the
    // linear whitespace separating two adjacent encoded-words is not part of
    // the decoded text and must be dropped.
    let mut prev_word_end: Option<usize> = None;

    while i + 1 < bytes.len() {
        if bytes[i] == b'='
            && bytes[i + 1] == b'?'
            && let Some(end) = encoded_word_end(bytes, i)
        {
            // The decoder expects the stream positioned just past the
            // leading `=`, i.e. `?charset?enc?text?=`.
            if let Some(decoded) = MessageStream::new(&bytes[i + 1..end]).decode_rfc2047() {
                let gap = &value[cursor..i];
                if !(prev_word_end == Some(cursor) && gap.trim().is_empty()) {
                    out.push_str(gap);
                }
                out.push_str(&decoded);
                cursor = end;
                prev_word_end = Some(end);
                i = end;
                continue;
            }
        }
        i += 1;
    }

    out.push_str(&value[cursor..]);
    out
}

/// Byte index just past the closing `?=` of the encoded-word starting at
/// `start` (where `bytes[start..]` begins with `=?`), or None if malformed.
fn encoded_word_end(bytes: &[u8], start: usize) -> Option<usize> {
    let charset_end = find_byte(bytes, start + 2, b'?')?; // charset ... `?`
    let encoding_end = find_byte(bytes, charset_end + 1, b'?')?; // encoding ... `?`
    // Encoded-text never contains a literal `?` (Q-encoding escapes it as `=3F`,
    // the Base64 alphabet excludes it), so the next `?` is the terminator.
    let terminator = find_byte(bytes, encoding_end + 1, b'?')?;
    (bytes.get(terminator + 1) == Some(&b'=')).then_some(terminator + 2)
}

fn find_byte(bytes: &[u8], from: usize, target: u8) -> Option<usize> {
    bytes
        .get(from..)?
        .iter()
        .position(|&b| b == target)
        .map(|offset| from + offset)
}

/// Whether a part shows inside the message rather than as a file of its own,
/// from its Content-Disposition and whether it has a Content-ID. A Content-ID
/// alone does not make a part inline: Gmail and Exchange stamp one on every
/// part, including ordinary file attachments, so trusting it hid real
/// attachments (no paperclip, no footer chip). An explicit disposition is
/// authoritative; the Content-ID is only a fallback for parts that declare no
/// disposition at all.
pub fn part_is_inline(disposition: Option<&str>, has_content_id: bool) -> bool {
    match disposition {
        Some(value) if value.eq_ignore_ascii_case("attachment") => false,
        Some(value) if value.eq_ignore_ascii_case("inline") => true,
        _ => has_content_id,
    }
}

/// Whether a part counts as a file where no body is drawn: for the
/// paperclip, the chips, the Files library and agents. That is every part
/// but an inline image with a Content-ID, which an HTML body shows through a
/// `cid:` link (RFC 2392) and mail apps leave out of their lists. The reader,
/// which draws the body, knows which parts it shows
/// ([`crate::models::AttachmentMeta::in_body`]).
/// `crate::db::repo::is_a_file_part!` is the same rule in SQL.
pub fn is_file_part(is_inline: bool, content_id: Option<&str>, mime_type: Option<&str>) -> bool {
    !(is_inline
        && content_id.is_some_and(|id| !id.is_empty())
        && mime_type.is_some_and(|mime| {
            mime.as_bytes()
                .get(..6)
                .is_some_and(|family| family.eq_ignore_ascii_case(b"image/"))
        }))
}

impl ParsedAttachment {
    /// Whether the part is a file of its own, by [`is_file_part`].
    pub fn is_file(&self) -> bool {
        is_file_part(
            self.is_inline,
            self.content_id.as_deref(),
            self.mime_type.as_deref(),
        )
    }
}

impl PlannedAttachment {
    /// Whether the part is a file of its own, by [`is_file_part`].
    pub fn is_file(&self) -> bool {
        is_file_part(
            self.is_inline,
            self.content_id.as_deref(),
            Some(&self.mime_type),
        )
    }
}

mod parameters {
    pub(super) fn param<'a>(
        params: &'a async_imap::imap_proto::BodyParams<'_>,
        key: &str,
    ) -> Option<&'a str> {
        params.as_ref().and_then(|items| {
            items
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.as_ref())
        })
    }

    /// A parameter RFC 2231 extends: `key*` for a value in a charset, or
    /// `key*0*`, `key*1` and on for one split across lines. Servers hand it
    /// back in different shapes. Some pass the segments through as sent.
    /// Dovecot 2.3 joins them into `key*` after `charset'language'`, adding
    /// plain segments as they are with only `%` escaped, so spaces and quotes
    /// can follow the percent-encoded bytes. RFC 9051 asks for the value
    /// decoded to UTF-8 under `key*`, and Dovecot 2.4 decodes it into `key`,
    /// which `param` reads.
    ///
    /// The segments are read as Thunderbird reads them. They join in index
    /// order up to the first one missing, and encoded bytes join before they
    /// are decoded, so a character split between two segments reads whole. A
    /// value that doesn't decode in its charset is dropped, which leaves the
    /// plain parameter to name the part.
    fn extended_param(
        params: &async_imap::imap_proto::BodyParams<'_>,
        key: &str,
    ) -> Option<String> {
        let mut segments: Vec<(u32, bool, &str)> = params
            .iter()
            .flatten()
            .filter_map(|(name, value)| {
                let rest = name
                    .get(..key.len())
                    .filter(|head| head.eq_ignore_ascii_case(key))
                    .and_then(|_| name.get(key.len()..))?;
                let (index, encoded) = rest_2231(rest)?;
                Some((index, encoded, value.as_ref()))
            })
            .collect();
        segments.sort_by_key(|(index, ..)| *index);
        let mut charset = None;
        let mut text = String::new();
        let mut bytes = Vec::new();
        for (expected, (index, encoded, mut value)) in (0..).zip(segments) {
            if index != expected {
                break;
            }
            let mut as_sent = encoded;
            if encoded && index == 0 {
                if let Some((label, rest)) = charset_prefix(value) {
                    charset = Some(label);
                    value = rest;
                } else {
                    // A value the server decoded already has no charset in
                    // front, and isn't percent-encoded.
                    as_sent = is_percent_encoded(value);
                }
            }
            if as_sent {
                bytes.extend(percent_encoding::percent_decode_str(value));
            } else {
                text.push_str(&decode_2231(charset, &std::mem::take(&mut bytes))?);
                text.push_str(value);
            }
        }
        text.push_str(&decode_2231(charset, &bytes)?);
        Some(text).filter(|text| !text.is_empty())
    }

    /// The charset of an encoded first segment and what follows its
    /// language: `charset'language'percent-encoded`. A value a server decoded
    /// already can hold two quotes as well, as "O'Neil's notes.pdf" does, so
    /// the language must be a tag, and the charset blank or one the decoder
    /// knows unless what follows is percent-encoded.
    fn charset_prefix(value: &str) -> Option<(&str, &str)> {
        let (label, rest) = value.split_once('\'')?;
        let (language, rest) = rest.split_once('\'')?;
        let label_is_token = label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:+".contains(&byte));
        let language_is_tag = language
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        let known =
            label.is_empty() || encoding_rs::Encoding::for_label(label.as_bytes()).is_some();
        (label_is_token && language_is_tag && (known || is_percent_encoded(rest)))
            .then_some((label, rest))
    }

    /// Whether `value` is percent-encoded the way RFC 2231 writes it:
    /// printable ASCII with every `%` starting an escape. Text a server
    /// already decoded, with spaces or other characters, isn't.
    fn is_percent_encoded(value: &str) -> bool {
        let bytes = value.as_bytes();
        bytes.iter().enumerate().all(|(at, byte)| match byte {
            b'%' => bytes
                .get(at + 1..at + 3)
                .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit)),
            b'\'' => false,
            _ => byte.is_ascii_graphic(),
        })
    }

    /// Decoded bytes in the charset the value names, or in UTF-8 when it
    /// names none the decoder knows. Bytes that don't decode give no name.
    fn decode_2231(charset: Option<&str>, bytes: &[u8]) -> Option<String> {
        charset
            .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
            .unwrap_or(encoding_rs::UTF_8)
            .decode_without_bom_handling_and_without_replacement(bytes)
            .map(std::borrow::Cow::into_owned)
    }

    /// A plain parameter. Some servers send an RFC 2231 value there, with the
    /// star of `key*` dropped, so a value with a charset the decoder knows in
    /// front and percent escapes after it is decoded. Any other value is the
    /// name as it stands.
    fn plain_param(params: &async_imap::imap_proto::BodyParams<'_>, key: &str) -> Option<String> {
        let value = param(params, key)?;
        let decoded = charset_prefix(value)
            .filter(|(label, rest)| {
                encoding_rs::Encoding::for_label(label.as_bytes()).is_some()
                    && rest.contains('%')
                    && is_percent_encoded(rest)
            })
            .and_then(|(label, rest)| {
                let bytes: Vec<u8> = percent_encoding::percent_decode_str(rest).collect();
                decode_2231(Some(label), &bytes)
            });
        Some(decoded.unwrap_or_else(|| value.to_owned()))
    }

    /// The segment index and whether a continuation name is encoded:
    /// `*` is the whole encoded value, `*N` a plain segment and `*N*` an
    /// encoded one. Segments are joined in index order, so a server that
    /// lists them out of order still reads whole.
    fn rest_2231(rest: &str) -> Option<(u32, bool)> {
        match rest.strip_prefix('*')? {
            "" => Some((0, true)),
            rest => {
                let (digits, encoded) = match rest.strip_suffix('*') {
                    Some(digits) => (digits, true),
                    None => (rest, false),
                };
                digits.parse().ok().map(|index| (index, encoded))
            }
        }
    }

    /// A part's name: the filename of Content-Disposition, else the name of
    /// Content-Type, each read in its RFC 2231 form before its plain one, and
    /// with any RFC 2047 encoded-words in it decoded.
    pub(super) fn part_name(
        disposition: Option<&async_imap::imap_proto::BodyParams<'_>>,
        content_type: &async_imap::imap_proto::BodyParams<'_>,
    ) -> Option<String> {
        disposition
            .and_then(|params| {
                extended_param(params, "filename").or_else(|| plain_param(params, "filename"))
            })
            .or_else(|| {
                extended_param(content_type, "name").or_else(|| plain_param(content_type, "name"))
            })
            .map(|name| super::decode_encoded_words(&name))
    }

    /// A file's name in a whole message. mail-parser 0.11 converts the
    /// sections of an RFC 2231 parameter one at a time and reads all but the
    /// first as UTF-8, so a character split between two sections, or a later
    /// section in another charset, comes out wrong. When the field mail-parser
    /// names the part from is split into numbered sections, the part is named
    /// from the fields as written, the way a BODYSTRUCTURE plan names it.
    /// mail-parser 1.0 joins the sections before it converts them, so this
    /// can go with the move to it.
    pub(super) fn attachment_name(
        message: &mail_parser::Message<'_>,
        part: &mail_parser::MessagePart<'_>,
    ) -> Option<String> {
        use mail_parser::MimeHeaders;

        sectioned_name(message, part).or_else(|| part.attachment_name().map(str::to_owned))
    }

    /// The name of a part named by a field split into numbered sections. One
    /// that comes out with a control or replacement character in it is left
    /// to mail-parser.
    fn sectioned_name(
        message: &mail_parser::Message<'_>,
        part: &mail_parser::MessagePart<'_>,
    ) -> Option<String> {
        use mail_parser::MimeHeaders;

        // A field's parameters as written, from its last copy, the one
        // mail-parser reads.
        let params = |field: &str| {
            let header = part
                .headers()
                .iter()
                .rev()
                .find(|header| header.name().eq_ignore_ascii_case(field))?;
            let range = header.offset_start() as usize..header.offset_end() as usize;
            written_params(std::str::from_utf8(message.raw_message.get(range)?).ok()?)
        };
        // mail-parser names a part from Content-Disposition when that has a
        // filename, and from Content-Type otherwise.
        let name = if part
            .content_disposition()
            .is_some_and(|value| value.has_attribute("filename"))
        {
            let disposition =
                params("Content-Disposition").filter(|params| has_sections(params, "filename"))?;
            part_name(
                Some(&disposition),
                &params("Content-Type").unwrap_or_default(),
            )
        } else {
            let content_type =
                params("Content-Type").filter(|params| has_sections(params, "name"))?;
            part_name(None, &content_type)
        };
        name.filter(|name| {
            !name.contains(|c: char| c.is_control() || c == char::REPLACEMENT_CHARACTER)
        })
    }

    /// Whether `key` is split into numbered RFC 2231 sections in `params`.
    fn has_sections(params: &async_imap::imap_proto::BodyParams<'_>, key: &str) -> bool {
        params.iter().flatten().any(|(name, _)| {
            name.get(..key.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(key))
                && name
                    .get(key.len()..)
                    .is_some_and(|rest| rest != "*" && rest_2231(rest).is_some())
        })
    }

    /// The parameters of a header field as written: `name=value` after each
    /// `;` that follows the field's value, the value a token or a quoted
    /// string. Comments, quoted pairs, folds inside a value, a quote left
    /// open and other shapes give `None`, and leave the name to mail-parser.
    fn written_params(field: &str) -> Option<async_imap::imap_proto::BodyParams<'_>> {
        // A token as RFC 2045 defines it.
        let token = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&byte))
        };
        if field.contains('\\') {
            return None;
        }
        let mut quoted = false;
        let mut params = Vec::new();
        for param in field
            .split(|c| {
                quoted ^= c == '"';
                !quoted && c == ';'
            })
            .skip(1)
        {
            let param = param.trim();
            if param.is_empty() {
                continue;
            }
            let (name, value) = param.split_once('=')?;
            let (name, value) = (name.trim(), value.trim());
            let value = match value.strip_prefix('"') {
                Some(text) => text
                    .strip_suffix('"')
                    .filter(|text| !text.contains(|c: char| c == '"' || c.is_control()))?,
                None => Some(value).filter(|value| token(value))?,
            };
            if !token(name) {
                return None;
            }
            params.push((name.into(), value.into()));
        }
        (!quoted).then_some(Some(params))
    }
}

/// Build the selective-fetch plan directly from an IMAP BODYSTRUCTURE tree.
/// Only readable body parts (plain text, HTML, and calendars) enter
/// `text_sections`; PDFs, images, and other files are descriptors only.
pub fn plan_bodystructure(bs: &async_imap::imap_proto::BodyStructure<'_>) -> MimePlan {
    use async_imap::imap_proto::{
        BodyContentCommon, BodyContentSinglePart, BodyStructure, ContentEncoding,
    };

    use parameters::{param, part_name};

    fn encoding(value: &ContentEncoding<'_>) -> String {
        match value {
            ContentEncoding::SevenBit => "7bit".into(),
            ContentEncoding::EightBit => "8bit".into(),
            ContentEncoding::Binary => "binary".into(),
            ContentEncoding::Base64 => "base64".into(),
            ContentEncoding::QuotedPrintable => "quoted-printable".into(),
            ContentEncoding::Other(value) => value.to_ascii_lowercase(),
        }
    }

    fn section(path: &[u32]) -> String {
        if path.is_empty() {
            "1".into()
        } else {
            use std::fmt::Write;
            let mut section = String::new();
            for (index, number) in path.iter().enumerate() {
                if index > 0 {
                    section.push('.');
                }
                write!(&mut section, "{number}").expect("writing to a String cannot fail");
            }
            section
        }
    }

    /// One part. `message` is the message in `plan.messages` it belongs to,
    /// `unnamed` the name it has when it declares none, and `whole_body`
    /// whether it is all of its message's body.
    fn add_single(
        common: &BodyContentCommon<'_>,
        other: &BodyContentSinglePart<'_>,
        path: &[u32],
        plan: &mut MimePlan,
        message: Option<u16>,
        unnamed: Option<String>,
        whole_body: bool,
    ) {
        let section = section(path);
        // A type stored for a part can end up in the reader's markup.
        let mime_type = media_type(common.ty.ty.as_ref(), Some(common.ty.subtype.as_ref()))
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let filename = part_name(
            common.disposition.as_ref().map(|value| &value.params),
            &common.ty.params,
        );
        let disposition = common.disposition.as_ref().map(|value| value.ty.as_ref());
        let explicit_attachment = disposition
            .is_some_and(|value| value.eq_ignore_ascii_case("attachment"))
            || filename.is_some();
        let content_id = other.id.as_ref().map(|value| normalize_cid(value));
        let is_inline = part_is_inline(disposition, content_id.is_some());

        // The size of the part decoded: Base64 takes four characters for
        // every three bytes.
        let decoded_size = match other.transfer_encoding {
            ContentEncoding::Base64 => u64::from(other.octets) / 4 * 3,
            _ => u64::from(other.octets),
        };
        // A calendar inside a message the body shows is that message's, not
        // an invitation to the user: it stays a file.
        let calendar = calendar_part(&mime_type, filename.as_deref())
            .filter(|part| message.is_none() && part.reads(decoded_size));
        let kind = if mime_type == "text/plain" {
            Some(TextSectionKind::Plain)
        } else if mime_type == "text/html" {
            Some(TextSectionKind::Html)
        } else if calendar.is_some() {
            Some(TextSectionKind::Calendar)
        } else {
            None
        };

        // A named text file is an attachment, not the message body. Calendar
        // files are the exception: they are fetched for their events and also
        // remain visible as an attachment.
        if let Some(kind) =
            kind.filter(|kind| !explicit_attachment || matches!(kind, TextSectionKind::Calendar))
        {
            plan.text_sections.push(PlannedTextSection {
                section: section.clone(),
                kind,
                mime_type: mime_type.clone(),
                charset: param(&common.ty.params, "charset").map(str::to_owned),
                transfer_encoding: encoding(&other.transfer_encoding),
                size: other.octets,
                message,
                whole_body,
            });
        }

        let is_non_body_part = !mime_type.starts_with("text/")
            || explicit_attachment
            || (mime_type == "text/calendar" && message.is_some());
        if is_non_body_part || (mime_type == "text/calendar" && explicit_attachment) {
            plan.attachments.push(PlannedAttachment {
                section,
                filename: filename.or(unnamed),
                mime_type,
                size: other.octets,
                content_id,
                is_inline,
                transfer_encoding: encoding(&other.transfer_encoding),
                message,
                whole_body,
            });
        }
    }

    /// `message` is the message in `plan.messages` the part is inside of,
    /// `depth` how many messages deep that is, and `whole_body` whether the
    /// part is all of its message's body rather than a part of a multipart.
    fn walk(
        bs: &BodyStructure<'_>,
        path: &mut Vec<u32>,
        plan: &mut MimePlan,
        message: Option<u16>,
        depth: usize,
        whole_body: bool,
    ) {
        match bs {
            BodyStructure::Multipart { bodies, .. } => {
                for (index, body) in bodies.iter().enumerate() {
                    path.push((index + 1) as u32);
                    walk(body, path, plan, message, depth, false);
                    path.pop();
                }
            }
            BodyStructure::Basic { common, other, .. }
            | BodyStructure::Text { common, other, .. } => {
                add_single(common, other, path, plan, message, None, whole_body);
            }
            BodyStructure::Message {
                common,
                other,
                envelope,
                body,
                ..
            } => {
                // The message is a file of its own, named by its subject when
                // it declares no name.
                let headers = envelope_headers(envelope);
                add_single(
                    common,
                    other,
                    path,
                    plan,
                    message,
                    message_file_name(&headers.subject),
                    whole_body,
                );
                // The body shows it, sent as an attachment or not, and reads
                // it as the body is (#455, #257): its text sections are
                // fetched with the message's own, and its files are listed
                // with them. One deeper than the body shows stays a file,
                // whose bytes are fetched when it's opened.
                let mime_type = format!("{}/{}", common.ty.ty, common.ty.subtype);
                let Ok(index) = u16::try_from(plan.messages.len()) else {
                    return;
                };
                if depth >= embedded::MAX_DEPTH || !is_message_type(&mime_type) {
                    return;
                }
                plan.messages.push(PlannedMessage {
                    section: section(path),
                    parent: message,
                    headers,
                });
                // RFC 3501 section 6.4.5 numbers a message part's body below
                // it: the parts of a multipart body as N.1, N.2 and so on,
                // and any other body as N.1. A message that is all of the
                // message fetched is its part 1, so its parts are 1.1 and on.
                let alone = path.is_empty();
                if alone {
                    path.push(1);
                }
                if matches!(body.as_ref(), BodyStructure::Multipart { .. }) {
                    walk(body, path, plan, Some(index), depth + 1, true);
                } else {
                    path.push(1);
                    walk(body, path, plan, Some(index), depth + 1, true);
                    path.pop();
                }
                if alone {
                    path.pop();
                }
            }
        }
    }

    let mut plan = MimePlan::default();
    // A message that isn't multipart is all one part, its body (RFC 3501
    // section 6.4.5).
    walk(bs, &mut Vec::new(), &mut plan, None, 0, true);
    plan
}

/// The header lines of a message inside a message, from its BODYSTRUCTURE
/// envelope (RFC 3501 section 7.4.2), which says them as written.
fn envelope_headers(envelope: &async_imap::imap_proto::Envelope<'_>) -> EmbeddedHeaders {
    fn text(value: Option<&[u8]>) -> String {
        value
            .map(|bytes| decode_encoded_words(&String::from_utf8_lossy(bytes)))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }
    fn addresses(list: Option<&Vec<async_imap::imap_proto::Address<'_>>>) -> Vec<Address> {
        let list = list.map(Vec::as_slice).unwrap_or_default();
        let mut shown = Vec::new();
        for (index, address) in list.iter().enumerate() {
            match (address.mailbox.as_deref(), address.host.as_deref()) {
                (Some(mailbox), Some(host)) => shown.push(Address {
                    name: display_name(&text(address.name.as_deref())),
                    email: format!(
                        "{}@{}",
                        String::from_utf8_lossy(mailbox),
                        String::from_utf8_lossy(host)
                    ),
                }),
                // A group's start and end have no host, and its start names
                // it (RFC 3501 section 7.4.2). One without members shows by
                // its name, as when the message is read whole.
                (Some(group), None)
                    if list
                        .get(index + 1)
                        .is_none_or(|next| next.host.is_none() && next.mailbox.is_none()) =>
                {
                    shown.extend(embedded::named(Some(&text(Some(group)))));
                }
                _ => {}
            }
        }
        shown
    }
    let written = Some(text(envelope.date.as_deref())).filter(|date| !date.is_empty());
    // A date that isn't one keeps the words it was written in.
    let date = written
        .as_deref()
        .and_then(mail_parser::DateTime::parse_rfc822)
        .filter(mail_parser::DateTime::is_valid);
    EmbeddedHeaders {
        from: addresses(envelope.from.as_ref()),
        to: addresses(envelope.to.as_ref()),
        cc: addresses(envelope.cc.as_ref()),
        subject: text(envelope.subject.as_deref()),
        date: date
            .as_ref()
            .map(mail_parser::DateTime::to_rfc822)
            .or(written),
        date_iso: date.as_ref().map(mail_parser::DateTime::to_rfc3339),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTextSection {
    pub kind: TextSectionKind,
    /// Plain/calendar text, or sanitized HTML for `Html`.
    pub content: String,
    /// The encoding the text is read in, when its name or its letters say.
    pub encoding: Option<TextEncoding>,
    /// The section as a repair of its encoding reads it, when that's
    /// another way.
    pub repaired: Option<Box<DecodedTextSection>>,
}

fn section_entity(mime_header: &[u8], encoded_body: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(mime_header.len() + encoded_body.len() + 4);
    // A header without fields, which a server sends as the blank line alone
    // or as nothing, takes one line break. A second one would start the body.
    if mime_header.iter().all(u8::is_ascii_whitespace) {
        raw.extend_from_slice(b"\r\n");
        raw.extend_from_slice(encoded_body);
        return raw;
    }
    raw.extend_from_slice(mime_header);
    if !(mime_header.ends_with(b"\r\n\r\n") || mime_header.ends_with(b"\n\n")) {
        if mime_header.ends_with(b"\r\n") {
            raw.extend_from_slice(b"\r\n");
        } else if mime_header.ends_with(b"\n") {
            raw.extend_from_slice(b"\n");
        } else {
            raw.extend_from_slice(b"\r\n\r\n");
        }
    }
    raw.extend_from_slice(encoded_body);
    raw
}

/// Does the decoded output still read as raw quoted-printable? Counts
/// `=XX` escapes (uppercase hex, as QP mandates); legitimate prose rarely
/// has more than a couple.
fn qp_artifact_count(content: &str) -> usize {
    let bytes = content.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i + 2 < bytes.len() {
        let is_hex = |b: u8| b.is_ascii_digit() || (b'A'..=b'F').contains(&b);
        if bytes[i] == b'=' && is_hex(bytes[i + 1]) && is_hex(bytes[i + 2]) {
            count += 1;
            i += 3;
        } else {
            i += 1;
        }
    }
    count
}

/// Conservatively identify cached text that still contains a transfer-encoded
/// quoted-printable body. The threshold intentionally matches selective
/// decoding's repair gate: isolated `=XX` strings are common in legitimate
/// prose, while eight escapes strongly indicate an undecoded MIME part.
pub fn looks_like_undecoded_quoted_printable(content: &str) -> bool {
    qp_artifact_count(content) >= 8
}

/// Quoted-printable decoding that never fails: valid `=XX` escapes decode,
/// soft line breaks (`=` + optional transport padding + line end) vanish,
/// and anything malformed passes through literally. Mail gateways that
/// splice disclaimers into bodies (Exchange transport rules) routinely
/// produce QP that strict decoders refuse.
fn lenient_qp_decode(input: &[u8]) -> Vec<u8> {
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while let Some(plain) = memchr::memchr(b'=', &input[i..]) {
        out.extend_from_slice(&input[i..i + plain]);
        i += plain;
        // Soft break: '=' then optional spaces/tabs, then CRLF or LF.
        let mut j = i + 1;
        while j < input.len() && (input[j] == b' ' || input[j] == b'\t') {
            j += 1;
        }
        if input.get(j) == Some(&b'\r') && input.get(j + 1) == Some(&b'\n') {
            i = j + 2;
            continue;
        }
        if input.get(j) == Some(&b'\n') {
            i = j + 1;
            continue;
        }
        if let (Some(high), Some(low)) = (
            input.get(i + 1).copied().and_then(hex),
            input.get(i + 2).copied().and_then(hex),
        ) {
            out.push(high * 16 + low);
            i += 3;
            continue;
        }
        out.push(b'=');
        i += 1;
    }
    out.extend_from_slice(&input[i..]);
    out
}

/// The fetched header block with any Content-Transfer-Encoding lines (and
/// their folded continuations) replaced by `8bit` - for re-parsing a body
/// whose transfer encoding we have already undone by hand.
fn header_with_8bit_cte(
    mime_header: &[u8],
    kind: TextSectionKind,
    declared_mime_type: Option<&str>,
    declared_charset: Option<&str>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(mime_header.len() + 40);
    let mut dropping = false;
    for line in mime_header.split_inclusive(|&b| b == b'\n') {
        let is_continuation = line.first().is_some_and(|&b| b == b' ' || b == b'\t');
        if dropping && is_continuation {
            continue;
        }
        dropping = line
            .len()
            .checked_sub(26)
            .is_some_and(|_| line[..26].eq_ignore_ascii_case(b"content-transfer-encoding:"));
        if !dropping {
            out.extend_from_slice(line);
        }
    }
    while out.ends_with(b"\r\n") || out.ends_with(b"\n") {
        let cut = if out.ends_with(b"\r\n") { 2 } else { 1 };
        out.truncate(out.len() - cut);
    }
    if !out.is_empty() {
        out.extend_from_slice(b"\r\n");
    }
    let has_content_type = out
        .windows(b"content-type:".len())
        .any(|window| window.eq_ignore_ascii_case(b"content-type:"));
    if !has_content_type {
        let default_mime = match kind {
            TextSectionKind::Plain => "text/plain",
            TextSectionKind::Html => "text/html",
            TextSectionKind::Calendar => "text/calendar",
        };
        let mime_type = declared_mime_type.unwrap_or(default_mime);
        out.extend_from_slice(format!("Content-Type: {mime_type}").as_bytes());
        if let Some(charset) = declared_charset {
            out.extend_from_slice(format!("; charset=\"{charset}\"").as_bytes());
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Content-Transfer-Encoding: 8bit\r\n\r\n");
    out
}

fn header_declares_qp(mime_header: &[u8]) -> bool {
    mime_header
        .windows(b"quoted-printable".len())
        .any(|window| window.eq_ignore_ascii_case(b"quoted-printable"))
}

fn header_declares_base64(mime_header: &[u8]) -> bool {
    String::from_utf8_lossy(mime_header).lines().any(|line| {
        const PREFIX: &str = "content-transfer-encoding:";
        line.get(..PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
            && line
                .get(PREFIX.len()..)
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("base64"))
    })
}

fn decode_base64_transfer(input: &[u8]) -> Option<Vec<u8>> {
    use base64::Engine;

    let compact = if input.iter().any(u8::is_ascii_whitespace) {
        std::borrow::Cow::Owned(
            input
                .iter()
                .copied()
                .filter(|byte| !byte.is_ascii_whitespace())
                .collect::<Vec<_>>(),
        )
    } else {
        std::borrow::Cow::Borrowed(input)
    };
    if compact.is_empty() {
        return Some(Vec::new());
    }
    base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))
        .ok()
}

/// Whether `input` has only what Base64 is written with. HTML has something
/// else in its first letter.
fn may_be_base64(input: &[u8]) -> bool {
    input.iter().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(byte, b'+' | b'/' | b'=')
            || byte.is_ascii_whitespace()
    })
}

fn decoded_looks_like_html(decoded: &[u8]) -> bool {
    let decoded = decoded.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(decoded);
    let start = decoded
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(decoded.len());
    let probe = &decoded[start..decoded.len().min(start.saturating_add(1024))];
    let starts_with = |prefix: &[u8]| {
        probe
            .get(..prefix.len())
            .is_some_and(|value| value.eq_ignore_ascii_case(prefix))
    };
    [
        b"<!doctype html".as_slice(),
        b"<html",
        b"<head",
        b"<body",
        b"<meta",
        b"<style",
    ]
    .into_iter()
    .any(starts_with)
        || (starts_with(b"<?xml")
            && probe
                .windows(b"<html".len())
                .any(|value| value.eq_ignore_ascii_case(b"<html")))
}

fn decoded_looks_like_calendar(decoded: &[u8]) -> bool {
    let decoded = decoded.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(decoded);
    let start = decoded
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(decoded.len());
    decoded[start..]
        .get(..15)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"BEGIN:VCALENDAR"))
}

fn decoded_matches_kind(kind: TextSectionKind, decoded: &[u8]) -> bool {
    match kind {
        TextSectionKind::Html => decoded_looks_like_html(decoded),
        TextSectionKind::Calendar => decoded_looks_like_calendar(decoded),
        // Plain text can legitimately be a Base64 token, so never infer its
        // transfer encoding without BODYSTRUCTURE or a MIME header.
        TextSectionKind::Plain => false,
    }
}

/// Conservatively identify the bad-cache signature produced when a Base64
/// HTML part was stored literally. Intended for a one-shot recovery scan that
/// resets matching cached rows to `body_state = 'none'` for selective refetch.
pub fn looks_like_base64_encoded_html(content: &str) -> bool {
    if content.len() < 32 || content.as_bytes().contains(&b'<') {
        return false;
    }
    decode_base64_transfer(content.as_bytes())
        .is_some_and(|decoded| decoded_looks_like_html(&decoded))
}

/// Decode transfer encoding and charset for one fetched text MIME entity.
/// HTML is sanitized through the same allow-list as full-message parsing.
///
/// `declared_encoding` is the BODYSTRUCTURE's transfer encoding for the part.
/// It backstops gateway-mangled mail (Exchange disclaimer banners and the
/// like), where the part's own header and body drift out of sync: if the part
/// is quoted-printable by either account and the parsed output still reads as
/// raw QP, the body is decoded leniently by hand and re-parsed for charset.
pub fn decode_text_section(
    kind: TextSectionKind,
    declared_encoding: Option<&str>,
    mime_header: &[u8],
    encoded_body: &[u8],
) -> Result<DecodedTextSection> {
    TextSection {
        kind,
        declared_encoding,
        declared_mime_type: None,
        declared_charset: None,
        mime_header,
        encoded_body,
        country: None,
    }
    .decode()
}

/// Decode one text part from its own bytes, by the fields of its header.
/// `country` is the sender's ([`country_of`]).
pub(crate) fn decode_part_text(
    html: bool,
    mime_header: &[u8],
    encoded_body: &[u8],
    country: Option<&str>,
) -> Result<DecodedTextSection> {
    TextSection {
        kind: if html {
            TextSectionKind::Html
        } else {
            TextSectionKind::Plain
        },
        declared_encoding: None,
        declared_mime_type: None,
        declared_charset: None,
        mime_header,
        encoded_body,
        country,
    }
    .decode()
}

/// Decode a fetched text part using the complete BODYSTRUCTURE plan as the
/// authoritative fallback when Outlook omits `BODY[section.MIME]` or returns
/// it without Content-Transfer-Encoding. `country` is the sender's
/// ([`country_of`]), for text that names no encoding.
pub fn decode_planned_text_section(
    planned: &PlannedTextSection,
    mime_header: &[u8],
    encoded_body: &[u8],
    country: Option<&str>,
) -> Result<DecodedTextSection> {
    TextSection {
        kind: planned.kind,
        declared_encoding: Some(&planned.transfer_encoding),
        declared_mime_type: Some(&planned.mime_type),
        declared_charset: planned.charset.as_deref(),
        mime_header,
        encoded_body,
        country,
    }
    .decode()
}

/// A text part as a server hands it over on its own.
#[derive(Clone, Copy)]
struct TextSection<'a> {
    kind: TextSectionKind,
    declared_encoding: Option<&'a str>,
    declared_mime_type: Option<&'a str>,
    declared_charset: Option<&'a str>,
    mime_header: &'a [u8],
    encoded_body: &'a [u8],
    country: Option<&'a str>,
}

/// The text of a [`TextSection`], read one way.
struct SectionText {
    content: String,
    encoding: Option<TextEncoding>,
    repair_differs: bool,
}

impl TextSection<'_> {
    fn decode(self) -> Result<DecodedTextSection> {
        let read = self.read(Reading::AsNamed)?;
        let repaired = if read.repair_differs {
            Some(self.read(Reading::Repaired)?).filter(|repaired| repaired.content != read.content)
        } else {
            None
        };
        let section = |read: SectionText| DecodedTextSection {
            kind: self.kind,
            content: if self.kind == TextSectionKind::Html {
                sanitize_html(&read.content)
            } else {
                read.content
            },
            encoding: read.encoding,
            repaired: None,
        };
        Ok(DecodedTextSection {
            repaired: repaired.map(|repaired| Box::new(section(repaired))),
            ..section(read)
        })
    }

    fn read(&self, reading: Reading) -> Result<SectionText> {
        let base64_declared = header_declares_base64(self.mime_header)
            || self
                .declared_encoding
                .is_some_and(|value| value.eq_ignore_ascii_case("base64"));
        let decoded_base64 =
            if base64_declared {
                Some(decode_base64_transfer(self.encoded_body).ok_or_else(|| {
                    CoreError::Mime("invalid Base64 selective MIME section".into())
                })?)
            } else {
                // Legacy callers may not yet pass BODYSTRUCTURE metadata. Infer only
                // strong structured signatures; never guess for arbitrary plain text.
                (self.kind != TextSectionKind::Plain && may_be_base64(self.encoded_body))
                    .then(|| decode_base64_transfer(self.encoded_body))
                    .flatten()
                    .filter(|decoded| decoded_matches_kind(self.kind, decoded))
            };
        let fixed_header = || {
            header_with_8bit_cte(
                self.mime_header,
                self.kind,
                self.declared_mime_type,
                self.declared_charset,
            )
        };

        let mut text = match decoded_base64.as_deref() {
            Some(decoded) => self.parse(&fixed_header(), decoded, reading)?,
            None => self.parse(self.mime_header, self.encoded_body, reading)?,
        };

        let qp_declared = header_declares_qp(self.mime_header)
            || self
                .declared_encoding
                .is_some_and(|value| value.eq_ignore_ascii_case("quoted-printable"));
        if decoded_base64.is_none()
            && qp_declared
            && looks_like_undecoded_quoted_printable(&text.content)
        {
            let decoded = lenient_qp_decode(self.encoded_body);
            if let Ok(reparsed) = self.parse(&fixed_header(), &decoded, reading) {
                text = reparsed;
            }
        }
        Ok(text)
    }

    fn parse(&self, mime_header: &[u8], body: &[u8], reading: Reading) -> Result<SectionText> {
        let raw = section_entity(mime_header, body);
        let part = ReadPart::Section {
            country: self.country,
        };
        let read = text_encoding::parsed(&raw, reading, part, |msg| {
            let root = msg.root_part();
            let text = root
                .text_contents()
                .map(std::borrow::Cow::Borrowed)
                .unwrap_or_else(|| String::from_utf8_lossy(root.contents()));
            flowed::Format::of(root.content_type())
                .read(&text)
                .into_owned()
        })
        .ok_or_else(|| CoreError::Mime("unparseable MIME section".into()))?;
        Ok(SectionText {
            encoding: read.section.map(|section| section.of(&read.value)),
            content: read.value,
            repair_differs: read.repair_differs,
        })
    }
}

/// Decode one on-demand attachment MIME entity without parsing or retaining a
/// complete RFC 5322 message.
pub fn decode_attachment_section(mime_header: &[u8], encoded_body: &[u8]) -> Result<Vec<u8>> {
    let raw = section_entity(mime_header, encoded_body);
    text_encoding::parsed(&raw, Reading::AsNamed, ReadPart::Whole, |msg| {
        msg.root_part().contents().to_vec()
    })
    .map(|read| read.value)
    .ok_or_else(|| CoreError::Mime("unparseable attachment MIME section".into()))
}

/// An attachment's MIME section that needs no more than its transfer encoding
/// undone, so that it can be written out in pieces. The rest goes through
/// [`decode_attachment_section`], which holds it in memory three times.
pub(crate) struct PlainSection<'a> {
    encoded_body: &'a [u8],
    base64: bool,
}

impl<'a> PlainSection<'a> {
    /// How much of the body is decoded at a time.
    const PIECE: usize = 96 * 1024;

    /// The section, if the parser takes one with this header for a file whose
    /// bytes it leaves alone. It's asked with a body of four letters. None for
    /// text, which it converts, for messages and multiparts, which it takes
    /// apart, and for quoted-printable.
    pub(crate) fn of(mime_header: &[u8], encoded_body: &'a [u8]) -> Option<Self> {
        const LETTERS: &[u8] = b"AAAA";
        if encoded_body.is_empty() {
            return None;
        }
        let raw = section_entity(mime_header, LETTERS);
        let base64 = text_encoding::parsed(&raw, Reading::AsNamed, ReadPart::Whole, |msg| {
            let [part] = &msg.parts[..] else {
                return None;
            };
            let (PartType::Binary(content) | PartType::InlineBinary(content)) = &part.body else {
                return None;
            };
            // A header that ends early leaves some of itself to the body.
            let starts = part.offset_body as usize + LETTERS.len() == msg.raw_message.len();
            if !starts || part.is_encoding_problem {
                return None;
            }
            match part.encoding {
                Encoding::Base64 if content[..] == [0, 0, 0] => Some(true),
                Encoding::None if content[..] == *LETTERS => Some(false),
                _ => None,
            }
        })?
        .value?;
        Some(Self {
            encoded_body,
            base64,
        })
    }

    /// Writes the content to `out`. False when it's broken in a way that only
    /// [`decode_attachment_section`] handles. What was written is worth
    /// nothing then.
    pub(crate) fn write_to(&self, out: &mut impl std::io::Write) -> std::io::Result<bool> {
        if !self.base64 {
            out.write_all(self.encoded_body)?;
            return Ok(true);
        }
        let mut left = self.encoded_body;
        while !left.is_empty() {
            let (piece, rest) = left.split_at(whole_groups(left, Self::PIECE));
            // The decoder ends at this byte as if the content did.
            if piece.contains(&u8::MAX) {
                return Ok(false);
            }
            let Some(decoded) = mail_parser::decoders::base64::base64_decode(piece) else {
                return Ok(false);
            };
            out.write_all(&decoded)?;
            left = rest;
        }
        Ok(true)
    }
}

/// Where to cut base64 after `least` bytes or a few more, so that both sides
/// decode by themselves: behind a whole group of four letters, or behind the
/// padding that ends one. All of it when no such place follows.
fn whole_groups(encoded: &[u8], least: usize) -> usize {
    let mut letters = 0_u8;
    for (at, byte) in encoded.iter().enumerate() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => letters = (letters + 1) % 4,
            b'=' => letters = 0,
            _ => {}
        }
        if letters == 0 && at + 1 >= least {
            return at + 1;
        }
    }
    encoded.len()
}

#[cfg(test)]
mod plain_section_tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng, seq::IndexedRandom};

    /// What [`PlainSection`] writes, or None when it leaves the section to
    /// the parser.
    fn in_pieces(header: &[u8], body: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        PlainSection::of(header, body)?
            .write_to(&mut out)
            .unwrap()
            .then_some(out)
    }

    fn header(rng: &mut StdRng) -> Vec<u8> {
        let types: [&[u8]; 14] = [
            b"application/pdf; name=\"a.pdf\"",
            b"application/pdf",
            b"image/jpeg;\r\n\tname=\"a b.jpg\"",
            b"image/png; name=\"open",
            b"application/octet-stream; name=\"\xe4\xf6\xfc.bin\"",
            b"APPLICATION/ZIP",
            b"application",
            b"",
            b"text/plain; charset=iso-8859-1",
            b"text/html",
            b"text/csv; name=a.csv",
            b"message/rfc822",
            b"multipart/mixed; boundary=AAAA",
            b"multipart/mixed",
        ];
        let encodings: [&[u8]; 10] = [
            b"base64",
            b"BASE64",
            b" base64 ",
            b"base64 (as it is)",
            b"7bit",
            b"8bit",
            b"binary",
            b"quoted-printable",
            b"x-unknown",
            b"",
        ];
        let line: &[u8] = if rng.random_bool(0.8) { b"\r\n" } else { b"\n" };
        let mut fields = Vec::new();
        if rng.random_bool(0.95) {
            // Files more often than the rest.
            let few = if rng.random_bool(0.7) { 6 } else { types.len() };
            let value = types[..few].choose(rng).unwrap();
            fields.push([&b"Content-Type: "[..], *value].concat());
        }
        if rng.random_bool(0.95) {
            let few = if rng.random_bool(0.7) {
                2
            } else {
                encodings.len()
            };
            let value = encodings[..few].choose(rng).unwrap();
            fields.push([&b"Content-Transfer-Encoding: "[..], *value].concat());
        }
        let others: [&[u8]; 6] = [
            b"Content-Disposition: attachment; filename=\"a.pdf\"",
            b"Content-Disposition: inline",
            b"Content-ID: <a@b>",
            b"Content-Description: =?utf-8?B?w6Q=?=",
            b"a line that is no field",
            b"",
        ];
        for other in others {
            if rng.random_bool(0.15) {
                let at = rng.random_range(0..=fields.len());
                fields.insert(at, other.to_vec());
            }
        }
        let mut header = fields.join(line);
        for _ in 0..rng.random_range(0..3) {
            header.extend_from_slice(line);
        }
        header
    }

    /// Letters in lines, and sometimes with what doesn't belong there.
    fn body(rng: &mut StdRng) -> Vec<u8> {
        const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        // Long enough for several pieces now and then.
        let most = *[8, 200, 200, 5_000, 5_000, 5_000, 5_000, 300_000]
            .choose(rng)
            .unwrap();
        let length = rng.random_range(0..most);
        let width = *[4, 60, 75, 76, 1_000_000].choose(rng).unwrap();
        let line: &[u8] = if rng.random_bool(0.8) { b"\r\n" } else { b"\n" };
        // Over and over, as picking each one takes long.
        let letters: Vec<u8> = (0..997).map(|_| *LETTERS.choose(rng).unwrap()).collect();
        let mut body = Vec::with_capacity(length + length / 2);
        for at in 0..length {
            if at > 0 && at % width == 0 {
                body.extend_from_slice(line);
            }
            body.push(letters[at % letters.len()]);
        }
        let odd: &[&[u8]] = &[
            b"=",
            b"==",
            b"===",
            b" ",
            b"\t",
            b"\r",
            b"\n",
            b"\r\n\r\n",
            b"          ",
        ];
        let foreign: &[&[u8]] = &[
            b"-",
            b"--",
            b"_",
            b"*",
            b"\0",
            b"\xff",
            b"\xe4",
            b"\x0b",
            b"--AAAA",
            b"--AAAA--",
        ];
        for (chance, what) in [(0.5, odd), (0.25, foreign)] {
            if rng.random_bool(chance) {
                for _ in 0..rng.random_range(1..12) {
                    let at = rng.random_range(0..=body.len());
                    let inserted = what.choose(rng).unwrap().iter().copied();
                    drop(body.splice(at..at, inserted));
                }
            }
        }
        let ends: [&[u8]; 6] = [b"", b"=", b"==", b"\r\n", b"==\r\n", b"=\r\n\r\n"];
        body.extend_from_slice(ends.choose(rng).unwrap());
        body
    }

    /// Whatever comes, a section written in pieces is the parser's, byte for
    /// byte.
    #[test]
    fn pieces_hold_what_the_parser_reads() {
        let mut rng = StdRng::seed_from_u64(20_261_227);
        let (mut base64, mut as_it_is, mut left) = (0, 0, 0);
        for round in 0..3_000 {
            let (header, body) = (header(&mut rng), body(&mut rng));
            let Some(pieces) = in_pieces(&header, &body) else {
                left += 1;
                continue;
            };
            if pieces == body {
                as_it_is += 1;
            } else {
                base64 += 1;
            }
            let parsed = decode_attachment_section(&header, &body).unwrap();
            assert!(
                pieces == parsed,
                "round {round}: {} and {} bytes of {} with {:?}",
                pieces.len(),
                parsed.len(),
                body.len(),
                String::from_utf8_lossy(&header),
            );
        }
        // Each way is taken often enough to say something.
        assert!(
            base64 > 500 && as_it_is > 100 && left > 500,
            "{base64} {as_it_is} {left}"
        );
    }

    /// Every place a piece can end at, by moving the cut through a short
    /// text with everything the decoder skips or ends a group at.
    #[test]
    fn a_cut_changes_nothing() {
        for text in [
            &b"QUJD\r\nREVG R0hJ\tSktM"[..],
            b"QQ==QUI=QUJD=Q=QU==\r\nQUJ",
            b"=QUJDR\r\n\r\nEVG",
            b"Q U J D R E V G",
        ] {
            let whole = mail_parser::decoders::base64::base64_decode(text).unwrap();
            for least in 1..=text.len() + 1 {
                let mut pieces = Vec::new();
                let mut left = text;
                while !left.is_empty() {
                    let (piece, rest) = left.split_at(whole_groups(left, least));
                    pieces.extend(mail_parser::decoders::base64::base64_decode(piece).unwrap());
                    left = rest;
                }
                assert_eq!(
                    pieces,
                    whole,
                    "{least} of {:?}",
                    String::from_utf8_lossy(text)
                );
            }
        }
    }

    /// The usual files take the direct way, and what the parser changes or
    /// repairs doesn't.
    #[test]
    fn only_files_that_need_nothing_else_are_written_in_pieces() {
        let of = |kind: &str, encoding: &str, body: &[u8]| {
            let header =
                format!("Content-Type: {kind}\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n");
            in_pieces(header.as_bytes(), body)
        };
        let pdf = "application/pdf";
        assert_eq!(of(pdf, "base64", b"cGxh\r\nbg==\r\n").unwrap(), b"plan");
        assert_eq!(of("image/jpeg", "BASE64", b"cGxhbg").unwrap(), b"pla");
        for encoding in ["7bit", "8bit", "binary"] {
            assert_eq!(of(pdf, encoding, b"pl\xffn\r\n").unwrap(), b"pl\xffn\r\n");
        }
        for (kind, encoding, body) in [
            (pdf, "quoted-printable", &b"pl=61n"[..]),
            (pdf, "base64", &b""[..]),
            (pdf, "base64", &b"cGxh*bg=="[..]),
            (pdf, "base64", &b"cGxh\xffbg=="[..]),
            ("text/plain", "base64", &b"cGxhbg=="[..]),
            ("message/rfc822", "7bit", &b"Subject: plan\r\n\r\nplan"[..]),
            (
                "multipart/mixed; boundary=a",
                "7bit",
                &b"--a\r\n\r\nplan\r\n--a--"[..],
            ),
        ] {
            assert_eq!(of(kind, encoding, body), None, "{kind} {encoding}");
        }
    }
}

#[cfg(test)]
mod selective_section_tests {
    use super::*;
    use async_imap::imap_proto::{
        BodyContentCommon, BodyContentSinglePart, BodyStructure, ContentDisposition,
        ContentEncoding, ContentType,
    };
    use std::borrow::Cow;

    fn common(
        ty: &'static str,
        subtype: &'static str,
        params: &[(&'static str, &'static str)],
        disposition: Option<(&'static str, &'static str)>,
    ) -> BodyContentCommon<'static> {
        BodyContentCommon {
            ty: ContentType {
                ty: Cow::Borrowed(ty),
                subtype: Cow::Borrowed(subtype),
                params: (!params.is_empty()).then(|| {
                    params
                        .iter()
                        .map(|(key, value)| (Cow::Borrowed(*key), Cow::Borrowed(*value)))
                        .collect()
                }),
            },
            disposition: disposition.map(|(ty, filename)| ContentDisposition {
                ty: Cow::Borrowed(ty),
                params: Some(vec![(Cow::Borrowed("filename"), Cow::Borrowed(filename))]),
            }),
            language: None,
            location: None,
        }
    }

    fn other(
        id: Option<&'static str>,
        transfer_encoding: ContentEncoding<'static>,
        octets: u32,
    ) -> BodyContentSinglePart<'static> {
        BodyContentSinglePart {
            id: id.map(Cow::Borrowed),
            md5: None,
            description: None,
            transfer_encoding,
            octets,
        }
    }

    fn text(
        subtype: &'static str,
        params: &[(&'static str, &'static str)],
        disposition: Option<(&'static str, &'static str)>,
        encoding: ContentEncoding<'static>,
        octets: u32,
    ) -> BodyStructure<'static> {
        BodyStructure::Text {
            common: common("text", subtype, params, disposition),
            other: other(None, encoding, octets),
            lines: 1,
            extension: None,
        }
    }

    fn basic(
        ty: &'static str,
        subtype: &'static str,
        disposition: Option<(&'static str, &'static str)>,
        id: Option<&'static str>,
        octets: u32,
    ) -> BodyStructure<'static> {
        BodyStructure::Basic {
            common: common(ty, subtype, &[], disposition),
            other: other(id, ContentEncoding::Base64, octets),
            extension: None,
        }
    }

    #[test]
    fn bodystructure_plan_fetches_only_readable_sections() {
        let structure = BodyStructure::Multipart {
            common: common("multipart", "mixed", &[], None),
            bodies: vec![
                BodyStructure::Multipart {
                    common: common("multipart", "alternative", &[], None),
                    bodies: vec![
                        text(
                            "plain",
                            &[("charset", "iso-8859-1")],
                            None,
                            ContentEncoding::QuotedPrintable,
                            20,
                        ),
                        text("html", &[], None, ContentEncoding::Base64, 40),
                    ],
                    extension: None,
                },
                text(
                    "calendar",
                    &[("charset", "utf-8")],
                    Some(("attachment", "invite.ics")),
                    ContentEncoding::EightBit,
                    80,
                ),
                basic(
                    "image",
                    "png",
                    Some(("inline", "logo.png")),
                    Some("<logo@cid>"),
                    100,
                ),
                basic(
                    "application",
                    "pdf",
                    Some(("attachment", "report.pdf")),
                    None,
                    5_000,
                ),
            ],
            extension: None,
        };

        let plan = plan_bodystructure(&structure);
        assert_eq!(plan.version, MIME_PLAN_VERSION);
        assert_eq!(
            plan.text_parts(),
            ["1.1", "1.2", "2"].map(|section| PartLocation {
                section: section.into(),
                whole_body: false,
            })
        );
        assert_eq!(
            plan.text_sections
                .iter()
                .map(|part| part.kind)
                .collect::<Vec<_>>(),
            vec![
                TextSectionKind::Plain,
                TextSectionKind::Html,
                TextSectionKind::Calendar
            ]
        );
        assert_eq!(
            plan.attachments
                .iter()
                .map(|part| (part.section.as_str(), part.is_inline))
                .collect::<Vec<_>>(),
            vec![("2", false), ("3", true), ("4", false)]
        );
        assert_eq!(plan.attachments[1].content_id.as_deref(), Some("logo@cid"));
        assert!(plan.has_file_attachments());

        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(serde_json::from_str::<MimePlan>(&json).unwrap(), plan);
        assert!(!json.contains("whole_body"), "{json}");
    }

    #[test]
    fn calendar_files_are_fetched_for_their_events_while_small() {
        // The most Base64 a file can take and still be read, and four
        // characters more.
        let most = u32::try_from(calendar_files::CALENDAR_FILE_LIMIT / 3 * 4).unwrap();
        let file = |subtype, name, octets| {
            basic(
                "application",
                subtype,
                Some(("attachment", name)),
                None,
                octets,
            )
        };
        let structure = BodyStructure::Multipart {
            common: common("multipart", "mixed", &[], None),
            bodies: vec![
                text("plain", &[], None, ContentEncoding::SevenBit, 20),
                // A ticket of a type that says nothing, and Google's copy of
                // an invitation.
                file("octet-stream", "Ticket.ICS", 900),
                file("ics", "invite.ics", 900),
                file("octet-stream", "season.ics", most),
                file("octet-stream", "seasons.ics", most + 4),
                // Files that only have a calendar's name.
                text(
                    "plain",
                    &[],
                    Some(("attachment", "notes.ics")),
                    ContentEncoding::SevenBit,
                    40,
                ),
                basic(
                    "application",
                    "pdf",
                    Some(("attachment", "ticket.ics")),
                    None,
                    900,
                ),
                file("octet-stream", "data.bin", 900),
            ],
            extension: None,
        };
        let plan = plan_bodystructure(&structure);
        assert_eq!(
            plan.text_sections
                .iter()
                .map(|part| (part.section.as_str(), part.kind))
                .collect::<Vec<_>>(),
            [
                ("1", TextSectionKind::Plain),
                ("2", TextSectionKind::Calendar),
                ("3", TextSectionKind::Calendar),
                ("4", TextSectionKind::Calendar),
            ]
        );
        // They stay files the message lists.
        assert_eq!(
            plan.attachments
                .iter()
                .map(|part| part.section.as_str())
                .collect::<Vec<_>>(),
            ["2", "3", "4", "5", "6", "7", "8"]
        );
    }

    #[test]
    fn a_message_of_one_part_is_read_through_the_message() {
        // RFC 3501 section 6.4.5 gives a message that isn't multipart only
        // a part 1, and RFC 2045 section 3 puts its MIME header fields in
        // the message's own header.
        let html = text(
            "html",
            &[("charset", "utf-8")],
            None,
            ContentEncoding::QuotedPrintable,
            900,
        );
        let plan = plan_bodystructure(&html);
        assert_eq!(
            plan.text_parts(),
            [PartLocation {
                section: "1".into(),
                whole_body: true,
            }]
        );
        assert!(plan.attachments.is_empty());

        let scan = basic(
            "application",
            "pdf",
            Some(("attachment", "scan.pdf")),
            None,
            5_000,
        );
        let plan = plan_bodystructure(&scan);
        assert!(plan.text_sections.is_empty());
        assert_eq!(
            plan.part_location("1"),
            Some(PartLocation {
                section: "1".into(),
                whole_body: true,
            })
        );
        assert_eq!(plan.part_location("2"), None);

        // Each part of a multipart has a MIME header of its own, even when
        // it is the only one.
        let alone = BodyStructure::Multipart {
            common: common("multipart", "mixed", &[], None),
            bodies: vec![text("plain", &[], None, ContentEncoding::SevenBit, 20)],
            extension: None,
        };
        assert_eq!(
            plan_bodystructure(&alone).text_parts(),
            [PartLocation {
                section: "1".into(),
                whole_body: false,
            }]
        );
    }

    #[test]
    fn stored_plans_say_which_parts_are_a_whole_body() {
        let plan = plan_bodystructure(&text(
            "plain",
            &[],
            None,
            ContentEncoding::QuotedPrintable,
            10,
        ));
        let json = serde_json::to_string(&plan).unwrap();
        assert!(json.contains(r#""whole_body":true"#), "{json}");
        assert_eq!(serde_json::from_str::<MimePlan>(&json).unwrap(), plan);

        // A plan stored before the field reads as parts of a multipart, and
        // its older version has it rebuilt before use.
        let stored = r#"{"version":4,"text_sections":[{"section":"1","kind":"plain","mime_type":"text/plain","charset":null,"transfer_encoding":"quoted-printable","size":10}]}"#;
        let plan = serde_json::from_str::<MimePlan>(stored).unwrap();
        assert!(!plan.text_sections[0].whole_body);
        assert_ne!(plan.version, MIME_PLAN_VERSION);
    }

    #[test]
    fn a_header_without_fields_leaves_the_text_as_it_is() {
        // HEADER.FIELDS of a message with neither Content-Type nor
        // Content-Transfer-Encoding is only the blank line.
        for header in [&b"\r\n"[..], b"\n", b""] {
            let plain = decode_text_section(
                TextSectionKind::Plain,
                Some("7bit"),
                header,
                b"Hello\r\nthere\r\n",
            )
            .unwrap();
            assert_eq!(plain.content, "Hello\r\nthere\r\n");
        }
        let plain = decode_text_section(
            TextSectionKind::Plain,
            Some("7bit"),
            b"\r\n",
            b"\r\nAfter an empty line",
        )
        .unwrap();
        assert_eq!(plain.content, "\r\nAfter an empty line");
    }

    #[test]
    fn content_id_does_not_make_a_disposed_attachment_inline() {
        // Gmail and Exchange stamp a Content-ID on ordinary attachments; the
        // explicit disposition decides, so the paperclip still shows.
        let structure = BodyStructure::Multipart {
            common: common("multipart", "mixed", &[], None),
            bodies: vec![
                text("plain", &[], None, ContentEncoding::SevenBit, 20),
                basic(
                    "application",
                    "vnd.openxmlformats-officedocument.wordprocessingml.document",
                    Some(("attachment", "raport.docx")),
                    Some("<f_mqkxxopb0>"),
                    1_700_000,
                ),
            ],
            extension: None,
        };

        let plan = plan_bodystructure(&structure);
        assert_eq!(plan.attachments.len(), 1);
        assert!(!plan.attachments[0].is_inline);
        assert_eq!(
            plan.attachments[0].content_id.as_deref(),
            Some("f_mqkxxopb0")
        );
        assert!(plan.has_file_attachments());
    }

    #[test]
    fn content_id_without_a_disposition_still_reads_as_inline() {
        let structure = basic("image", "png", None, Some("<logo@cid>"), 100);
        let plan = plan_bodystructure(&structure);
        assert!(plan.attachments[0].is_inline);
        assert!(!plan.has_file_attachments());
    }

    #[test]
    fn decodes_rfc2047_attachment_filename() {
        // `w6nDqQ==` is the Base64 of the UTF-8 bytes for "éé".
        let structure = basic(
            "application",
            "pdf",
            Some(("attachment", "=?utf-8?B?w6nDqQ==?=")),
            None,
            5_000,
        );
        let plan = plan_bodystructure(&structure);
        assert_eq!(plan.attachments.len(), 1);
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("éé"));
    }

    /// A part with parameters given name by name, as a server sends the
    /// extended ones RFC 2231 writes.
    fn with_params(
        mime_type: (&'static str, &'static str),
        params: &[(&'static str, &'static str)],
        disposition: Option<(&'static str, &[(&'static str, &'static str)])>,
    ) -> BodyStructure<'static> {
        BodyStructure::Basic {
            common: BodyContentCommon {
                ty: ContentType {
                    ty: Cow::Borrowed(mime_type.0),
                    subtype: Cow::Borrowed(mime_type.1),
                    params: Some(
                        params
                            .iter()
                            .map(|(key, value)| (Cow::Borrowed(*key), Cow::Borrowed(*value)))
                            .collect(),
                    ),
                },
                disposition: disposition.map(|(ty, params)| ContentDisposition {
                    ty: Cow::Borrowed(ty),
                    params: Some(
                        params
                            .iter()
                            .map(|(key, value)| (Cow::Borrowed(*key), Cow::Borrowed(*value)))
                            .collect(),
                    ),
                }),
                language: None,
                location: None,
            },
            other: other(None, ContentEncoding::Base64, 1_000),
            extension: None,
        }
    }

    #[test]
    fn decodes_rfc2231_attachment_filename() {
        let structure = with_params(
            ("application", "pdf"),
            &[],
            Some((
                "attachment",
                &[("filename*", "UTF-8''%E8%AB%8B%E6%B1%82%E6%9B%B8.pdf")],
            )),
        );
        let plan = plan_bodystructure(&structure);
        assert_eq!(plan.attachments.len(), 1);
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("請求書.pdf"));
        assert!(plan.has_file_attachments());
    }

    #[test]
    fn joins_rfc2231_continuations_in_index_order() {
        // Split across lines, and listed second segment first.
        let structure = with_params(
            ("application", "pdf"),
            &[],
            Some((
                "attachment",
                &[
                    ("filename*1*", "%E6%9B%B8%2E%70%64%66"),
                    ("filename*0*", "UTF-8''%E8%AB%8B%E6%B1%82"),
                ],
            )),
        );
        let plan = plan_bodystructure(&structure);
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("請求書.pdf"));
    }

    #[test]
    fn a_named_inline_text_part_is_a_file_not_the_body() {
        let structure = with_params(
            ("text", "plain"),
            &[("name*", "UTF-8''%E3%83%A1%E3%83%A2.txt")],
            Some(("inline", &[])),
        );
        let plan = plan_bodystructure(&structure);
        assert!(plan.text_sections.is_empty());
        assert_eq!(plan.attachments.len(), 1);
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("メモ.txt"));
    }

    #[test]
    fn a_plain_parameter_still_names_the_part() {
        let structure = with_params(
            ("application", "pdf"),
            &[],
            Some(("attachment", &[("filename", "report.pdf")])),
        );
        let plan = plan_bodystructure(&structure);
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("report.pdf"));
    }

    /// The plan of the BODYSTRUCTURE in a FETCH reply as a server sent it.
    fn planned_reply(reply: &[u8]) -> MimePlan {
        use async_imap::imap_proto::{AttributeValue, Response};
        let (_, Response::Fetch(_, attributes)) = Response::parse(reply).unwrap() else {
            panic!("not a FETCH reply");
        };
        attributes
            .iter()
            .find_map(|attribute| match attribute {
                AttributeValue::BodyStructure(structure) => Some(plan_bodystructure(structure)),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn reads_rfc2231_names_as_dovecot_sends_them() {
        // Dovecot 2.3 joins the segments of a split name, but leaves it
        // encoded under `filename*` and `name*`.
        let plan = planned_reply(
            b"* 2 FETCH (BODYSTRUCTURE ((\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \
              \"7bit\" 10 0 NIL NIL NIL NIL)(\"application\" \"pdf\" NIL NIL NIL \"base64\" 12 \
              NIL (\"attachment\" (\"filename*\" \"UTF-8''%E8%AB%8B%E6%B1%82%E6%9B%B8.pdf\")) \
              NIL NIL) \"mixed\" (\"boundary\" \"b\") NIL NIL NIL))\r\n",
        );
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("請求書.pdf"));
        let plan = planned_reply(
            b"* 4 FETCH (BODYSTRUCTURE ((\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \
              \"7bit\" 10 0 NIL NIL NIL NIL)(\"text\" \"plain\" (\"charset\" \"utf-8\" \
              \"name*\" \"UTF-8''%E3%83%A1%E3%83%A2.txt\") NIL NIL \"7bit\" 9 0 NIL \
              (\"inline\" NIL) NIL NIL) \"mixed\" (\"boundary\" \"b\") NIL NIL NIL))\r\n",
        );
        assert_eq!(plan.text_sections.len(), 1);
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("メモ.txt"));
        // Dovecot 2.4 decodes it into `filename`, in a literal.
        let plan = planned_reply(
            "* 2 FETCH (BODYSTRUCTURE ((\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \
             \"7bit\" 10 0 NIL NIL NIL NIL)(\"application\" \"pdf\" NIL NIL NIL \"base64\" 12 \
             NIL (\"attachment\" (\"filename\" {13}\r\n請求書.pdf)) NIL NIL) \"mixed\" \
             (\"boundary\" \"b\") NIL NIL NIL))\r\n"
                .as_bytes(),
        );
        assert_eq!(plan.attachments[0].filename.as_deref(), Some("請求書.pdf"));
    }

    #[test]
    fn reads_each_shape_of_an_extended_name() {
        type Params = &'static [(&'static str, &'static str)];
        let cases: &[(Params, Option<&str>)] = &[
            // Decoded already, as RFC 9051 asks servers to send it.
            (&[("filename*", "請求書.pdf")], Some("請求書.pdf")),
            (
                &[("filename*", "it's Bob's file.pdf")],
                Some("it's Bob's file.pdf"),
            ),
            (
                &[("filename*", "O'Neil's notes.pdf")],
                Some("O'Neil's notes.pdf"),
            ),
            // A charset of its own, with a plain segment after.
            (
                &[
                    ("filename*0*", "iso-8859-1'fr'r%E9sum%E9"),
                    ("filename*1", ".pdf"),
                ],
                Some("résumé.pdf"),
            ),
            // Segments as Dovecot 2.3 joins them: plain ones as they are,
            // with only `%` escaped, and a blank charset when the first one
            // is plain. The first is RFC 2231's own example.
            (
                &[(
                    "filename*",
                    "us-ascii'en'This%20is%20even%20more%20%2A%2A%2Afun%2A%2A%2A%20isn't it!",
                )],
                Some("This is even more ***fun*** isn't it!"),
            ),
            (
                &[("filename*", "UTF-8''%E8%AB%8B 100%25.pdf")],
                Some("請 100%.pdf"),
            ),
            (&[("filename*", "''abc %E8%AB%8B.pdf")], Some("abc 請.pdf")),
            (
                &[("filename*", "Shift_JIS''%90%BF%8B%81%8F%91.pdf")],
                Some("請求書.pdf"),
            ),
            // A character split between two segments.
            (
                &[("filename*0*", "UTF-8''%E8%AB"), ("filename*1*", "%8B.pdf")],
                Some("請.pdf"),
            ),
            // No charset, as some senders write it.
            (&[("filename*", "%E8%AB%8B.pdf")], Some("請.pdf")),
            // Segments join up to the first one missing.
            (
                &[("filename*0*", "UTF-8''a"), ("filename*2*", "c.pdf")],
                Some("a"),
            ),
            (&[("filename*1*", "%E6%9B%B8.pdf")], None),
            // Bytes that don't decode in the charset name nothing, and leave
            // the plain parameter to name the part.
            (&[("filename*", "x-unknown''abc%E9.pdf")], None),
            (
                &[
                    ("filename", "report.pdf"),
                    ("filename*", "UTF-8''%E8%AB.pdf"),
                ],
                Some("report.pdf"),
            ),
            // Under the plain key, as a server that drops the star sends it.
            (
                &[("filename", "UTF-8''%E8%AB%8B%E6%B1%82%E6%9B%B8.pdf")],
                Some("請求書.pdf"),
            ),
            // A plain name with quotes but no escapes is the name itself.
            (
                &[("filename", "greek'n'roman.pdf")],
                Some("greek'n'roman.pdf"),
            ),
        ];
        for (params, expected) in cases {
            let structure = with_params(("application", "pdf"), &[], Some(("attachment", *params)));
            let plan = plan_bodystructure(&structure);
            assert_eq!(
                plan.attachments[0].filename.as_deref(),
                *expected,
                "{params:?}"
            );
        }
    }

    #[test]
    fn names_lose_bidirectional_controls() {
        assert_eq!(
            shown_attachment_name("invoice_\u{202E}fdp.exe"),
            "invoice_fdp.exe"
        );
        // `4oCu` is the Base64 of the UTF-8 bytes for U+202E.
        assert_eq!(shown_attachment_name("=?utf-8?B?4oCu?=fdp.exe"), "fdp.exe");
        for control in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert_eq!(without_bidi_controls(&format!("a{control}b")), "ab");
        }
        // Joiners belong to Persian words and emoji.
        let persian = "\u{645}\u{6CC}\u{200C}\u{62E}\u{648}\u{627}\u{647}\u{645}";
        assert_eq!(without_bidi_controls(persian), persian);
        assert!(matches!(
            without_bidi_controls("plain"),
            std::borrow::Cow::Borrowed("plain")
        ));
        assert_eq!(display_name(" \u{202E} "), None);

        let parsed = parse_message(
            "From: \"PayPal \u{202E}ecivres\" <x@example.com>\r\n\
             To: \"\u{2067}Ana\u{2069}\" <ana@example.com>\r\n\
             Subject: Hi\r\n\
             Content-Type: multipart/mixed; boundary=b\r\n\
             \r\n\
             --b\r\n\
             Content-Type: text/plain\r\n\
             \r\n\
             Hello\r\n\
             --b--\r\n"
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(
            parsed.headers.from.unwrap().name.as_deref(),
            Some("PayPal ecivres")
        );
        assert_eq!(parsed.headers.to[0].name.as_deref(), Some("Ana"));
    }

    #[test]
    fn decode_encoded_words_covers_common_shapes() {
        // Plain ASCII is returned untouched (fast path).
        assert_eq!(decode_encoded_words("report.pdf"), "report.pdf");
        // Base64 UTF-8.
        assert_eq!(
            decode_encoded_words("=?utf-8?b?VGjDrXMgw61zIHbDoWzDrWQgw5pURjg=?="),
            "Thís ís válíd ÚTF8"
        );
        // Quoted-printable with a non-UTF-8 charset.
        assert_eq!(
            decode_encoded_words("=?iso-8859-1?q?Olle_J=E4rnefors?="),
            "Olle Järnefors"
        );
        // Encoded-word surrounded by literal text.
        assert_eq!(
            decode_encoded_words("report-=?UTF-8?B?w6nDqQ==?=.pdf"),
            "report-éé.pdf"
        );
        // Whitespace between two adjacent encoded-words is dropped (RFC 2047 §6.2);
        // `w6k=` is the Base64 of the UTF-8 bytes for "é".
        assert_eq!(
            decode_encoded_words("=?utf-8?B?w6k=?= =?utf-8?B?w6k=?="),
            "éé"
        );
        // A malformed token is left verbatim rather than swallowing the tail.
        assert_eq!(decode_encoded_words("=?utf-8?bogus"), "=?utf-8?bogus");
    }

    #[test]
    fn reads_flowed_sections_back_into_paragraphs() {
        let body = "A paragraph that \r\ngoes on.\r\n> Quoted text that \r\n> flows\r\n";
        let plain = decode_text_section(
            TextSectionKind::Plain,
            Some("7bit"),
            b"Content-Type: text/plain; charset=utf-8; format=flowed\r\n\r\n",
            body.as_bytes(),
        )
        .unwrap();
        assert_eq!(
            plain.content,
            "A paragraph that goes on.\r\n> Quoted text that flows\r\n"
        );
        // A base64 section, here "Mid wo \r\nrd", keeps its format, and
        // DelSp=yes takes out the space its writer added.
        let encoded = "TWlkIHdvIA0KcmQ=\r\n";
        let plain = decode_text_section(
            TextSectionKind::Plain,
            Some("base64"),
            b"Content-Type: text/plain; format=flowed; delsp=yes\r\n\
              Content-Transfer-Encoding: base64\r\n\r\n",
            encoded.as_bytes(),
        )
        .unwrap();
        assert_eq!(plain.content, "Mid word");
        // Fixed text stays as it is.
        let plain = decode_text_section(
            TextSectionKind::Plain,
            Some("7bit"),
            b"Content-Type: text/plain; charset=utf-8\r\n\r\n",
            body.as_bytes(),
        )
        .unwrap();
        assert_eq!(plain.content, body);
    }

    #[test]
    fn decodes_charset_and_sanitizes_html_sections() {
        let plain = decode_text_section(
            TextSectionKind::Plain,
            Some("quoted-printable"),
            b"Content-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n",
            b"Ol=E1 mundo",
        )
        .unwrap();
        assert_eq!(plain.content, "Ol\u{e1} mundo");

        let html = decode_text_section(
            TextSectionKind::Html,
            Some("8bit"),
            b"Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n",
            b"<p onclick=\"steal()\">Hello</p><script>steal()</script>",
        )
        .unwrap();
        assert!(html.content.contains("<p>Hello</p>"));
        assert!(!html.content.contains("onclick"));
        assert!(!html.content.contains("<script"));
    }

    #[test]
    fn decodes_outlook_base64_html_when_mime_header_omits_cte() {
        use base64::Engine;

        let source = b"<html>\r\n<head><title>Outlook</title></head>\r\n<body><div>Hello from Outlook</div><script>bad()</script></body></html>";
        let encoded = base64::engine::general_purpose::STANDARD.encode(source);
        assert!(encoded.starts_with("PGh0bWw+DQo8"));
        let planned = PlannedTextSection {
            section: "1".into(),
            kind: TextSectionKind::Html,
            mime_type: "text/html".into(),
            charset: Some("utf-8".into()),
            transfer_encoding: "base64".into(),
            size: encoded.len() as u32,
            message: None,
            whole_body: false,
        };

        // Office 365 occasionally returns no BODY[1.MIME] data even though
        // BODYSTRUCTURE correctly reports BASE64. The plan must win.
        let decoded = decode_planned_text_section(&planned, b"", encoded.as_bytes(), None).unwrap();
        assert!(decoded.content.contains("Hello from Outlook"));
        assert!(!decoded.content.contains("PGh0bWw"));
        assert!(!decoded.content.contains("<script"));

        // Legacy callers without plan metadata remain recoverable, but only
        // because the decoded bytes carry a strong full-HTML signature.
        let inferred =
            decode_text_section(TextSectionKind::Html, None, b"", encoded.as_bytes()).unwrap();
        assert!(inferred.content.contains("Hello from Outlook"));
    }

    #[test]
    fn cached_base64_html_detection_is_conservative() {
        use base64::Engine;

        let encoded_html = base64::engine::general_purpose::STANDARD
            .encode(b"<html><body>A cached Outlook message</body></html>");
        let encoded_plain =
            base64::engine::general_purpose::STANDARD.encode(b"ordinary plain text payload");
        let encoded_meta = base64::engine::general_purpose::STANDARD
            .encode(b"<meta charset=\"utf-8\"><div>Outlook fragment</div>");
        assert!(looks_like_base64_encoded_html(&encoded_html));
        assert!(looks_like_base64_encoded_html(&encoded_meta));
        assert!(!looks_like_base64_encoded_html(&encoded_plain));
        assert!(!looks_like_base64_encoded_html(
            "<html><body>Already decoded</body></html>"
        ));
        assert!(!looks_like_base64_encoded_html("PGh0bWw+"));
    }

    #[test]
    fn recovers_gateway_mangled_quoted_printable() {
        // An Exchange-style disclaimer rewrite: the part header lost its
        // Content-Transfer-Encoding, the body kept hundreds of QP escapes,
        // and soft breaks picked up transport padding ("= " before the line
        // end). BODYSTRUCTURE still declares quoted-printable.
        let body = b"Qu=E1=BA=A3ng c=C3=A1o =E2=80=8D=E2=80=8D=E2=80=8D=E2=80=8D= \r\n=E2=80=8D=E2=80=8D=E2=80=8D=E2=80=8Dduy=E1=BB=87t"
            .to_vec();
        assert!(looks_like_undecoded_quoted_printable(
            std::str::from_utf8(&body).unwrap()
        ));
        assert!(!looks_like_undecoded_quoted_printable(
            "A legitimate short token =3D and price =20"
        ));
        let decoded = decode_text_section(
            TextSectionKind::Plain,
            Some("quoted-printable"),
            b"Content-Type: text/plain; charset=utf-8\r\n\r\n",
            &body,
        )
        .unwrap();
        assert!(decoded.content.starts_with("Qu\u{1ea3}ng c\u{e1}o"));
        assert!(decoded.content.ends_with("duy\u{1ec7}t"));
        assert!(!decoded.content.contains("=E1"));
        assert!(!decoded.content.contains("= "));
    }

    #[test]
    fn decodes_one_attachment_entity() {
        let bytes = decode_attachment_section(
            b"Content-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\r\n",
            b"AAEC/w==",
        )
        .unwrap();
        assert_eq!(bytes, vec![0, 1, 2, 255]);
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedBody {
    pub headers: ParsedHeaders,
    pub text: Option<String>,
    /// Sanitized HTML, safe for the native HTML renderer.
    pub html: Option<String>,
    /// The body as it was written, when the messages it carries show below
    /// its text (#455, #257).
    pub written: Option<WrittenBody>,
    pub snippet: String,
    pub attachments: Vec<ParsedAttachment>,
    /// Raw text of any text/calendar parts (meeting invites).
    pub calendar_parts: Vec<String>,
    /// The message is a read receipt that came back.
    pub disposition_report: Option<DispositionReport>,
    /// The message as a repair of its text encoding reads it, when that's
    /// another way.
    pub repaired: Option<Box<ParsedBody>>,
}

impl ParsedBody {
    /// Whether it shows the same as `other`.
    fn reads_as(&self, other: &Self) -> bool {
        let names = |body: &Self| -> Vec<Option<String>> {
            let files = body.attachments.iter();
            files.map(|file| file.filename.clone()).collect()
        };
        self.text == other.text
            && self.html == other.html
            && self.headers.reads_as(&other.headers)
            && names(self) == names(other)
    }
}

impl ParsedHeaders {
    /// Whether it shows the same as `other`.
    pub(crate) fn reads_as(&self, other: &Self) -> bool {
        self.subject == other.subject
            && self.from == other.from
            && self.to == other.to
            && self.cc == other.cc
    }
}

/// A body as it was written, without the messages it carries that show
/// below its text: what a reply quotes, and what a forward, Edit as New and a
/// draft take. Thunderbird's quote leaves such a message's text out too,
/// unless `mail.reply_quote_inline` is set (#257).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WrittenBody {
    pub text: Option<String>,
    /// Sanitized.
    pub html: Option<String>,
}

fn addr_from(a: &mail_parser::Addr) -> Option<Address> {
    a.address().map(|e| Address {
        name: a.name().and_then(display_name),
        email: e.to_string(),
    })
}

fn collect_addrs(value: Option<&mail_parser::Address>) -> Vec<Address> {
    let mut out = Vec::new();
    if let Some(addr) = value {
        match addr {
            mail_parser::Address::List(list) => {
                out.extend(list.iter().filter_map(addr_from));
            }
            mail_parser::Address::Group(groups) => {
                for g in groups {
                    out.extend(g.addresses.iter().filter_map(addr_from));
                }
            }
        }
    }
    out
}

/// Whether `url` is a `data:` URL, read the way URL parsers read it: they
/// skip spaces and control characters before it and tabs and newlines in it.
fn is_data_url(url: &str) -> bool {
    url.chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .skip_while(|c| *c <= ' ')
        .take(5)
        .map(|c| c.to_ascii_lowercase())
        .eq("data:".chars())
}

/// The URL schemes mail may link and load from. The app subscribes to a
/// calendar at a webcal address, and loads nothing from one in a message.
const MAIL_URL_SCHEMES: [&str; 8] = [
    "http", "https", "mailto", "tel", "cid", "data", "webcal", "webcals",
];

static SANITIZER: Lazy<ammonia::Builder<'static>> = Lazy::new(mail_sanitizer);

/// A `<body>`'s attributes, which are cleaned as a `<div>`'s, with its text
/// colour, background and margins kept as well, which browsers render.
pub(crate) static BODY_SANITIZER: Lazy<ammonia::Builder<'static>> = Lazy::new(|| {
    let mut b = mail_sanitizer();
    b.add_tag_attributes(
        "div",
        [
            "text",
            "background",
            "leftmargin",
            "topmargin",
            "marginwidth",
            "marginheight",
        ],
    );
    b
});

fn mail_sanitizer() -> ammonia::Builder<'static> {
    let mut b = ammonia::Builder::default();
    b.add_generic_attributes([
        "style",
        "class",
        "id",
        "align",
        "valign",
        "width",
        "height",
        "border",
        "cellpadding",
        "cellspacing",
        "bgcolor",
        "color",
        // Text direction, as on every element in browsers' and other mail
        // clients' sanitizers: right-to-left mail depends on it.
        "dir",
    ])
    .add_tags([
        "html", "head", "body", "meta", "title", "table", "thead", "tbody", "tfoot", "tr", "td",
        "th", "center", "font", "img", "style",
    ])
    // Elements that browsers render, which ammonia's defaults leave out and
    // other mail clients' sanitizers keep. Dropping one drops its box and its
    // style with it.
    .add_tags(["section", "main", "address", "big", "nobr", "dir", "menu"])
    // Not `http-equiv`, which can refresh or redirect the page it is in.
    .add_tag_attributes("meta", ["name", "content"])
    .add_tag_attributes("img", ["src", "alt", "width", "height"])
    .add_tag_attributes("font", ["face", "size", "color"])
    // An anchor's `name` is where a link to `#name` in the message lands.
    // Thunderbird, Roundcube and DOMPurify keep it too.
    .add_tag_attributes("a", ["href", "title", "name"])
    // Whether a collapsible section starts open, and the group of which only
    // one may be open at a time. DOMPurify keeps both too.
    .add_tag_attributes("details", ["open", "name"])
    // Presentational attributes that browsers render, as other mail
    // clients' sanitizers keep them.
    .add_tag_attributes("img", ["hspace", "vspace"])
    .add_tag_attributes("table", ["background", "frame", "rules"])
    .add_tag_attributes("thead", ["background"])
    .add_tag_attributes("tbody", ["background"])
    .add_tag_attributes("tfoot", ["background"])
    .add_tag_attributes("tr", ["background"])
    .add_tag_attributes("td", ["background", "nowrap"])
    .add_tag_attributes("th", ["background", "nowrap"])
    .add_tag_attributes("hr", ["noshade"])
    .add_tag_attributes("br", ["clear"])
    .add_tag_attributes("ol", ["type", "reversed"])
    .add_tag_attributes("ul", ["type"])
    .add_tag_attributes("li", ["type", "value"])
    // A `background` is an image URL, which ammonia checks only in `src`.
    // `data:` is for pictures a message carries. As a link target it is a
    // page the message wrote, which a browser shows at an address that
    // names no site, so links keep their text and lose such targets.
    // Ammonia takes one attribute filter, so it does both.
    .attribute_filter(|_element, attribute, value| {
        let keep = match attribute {
            "background" => is_mail_url(value),
            "href" => !is_data_url(value),
            _ => true,
        };
        keep.then_some(std::borrow::Cow::Borrowed(value))
    })
    .url_schemes(std::collections::HashSet::from(MAIL_URL_SCHEMES))
    // CSS is needed by the native Blitz renderer for email typography and
    // layout. It is still inert here because executable script content stays
    // stripped and the renderer does not execute HTML.
    .clean_content_tags(std::collections::HashSet::from(["script"]))
    .link_rel(Some("noopener noreferrer"));
    b
}

/// Whether ammonia would keep a URL in a `src`: one with a mail URL scheme,
/// or a relative one.
fn is_mail_url(value: &str) -> bool {
    match url::Url::parse(value) {
        Ok(url) => MAIL_URL_SCHEMES.contains(&url.scheme()),
        Err(url::ParseError::RelativeUrlWithoutBase) => true,
        Err(_) => false,
    }
}

/// How deeply HTML may nest for the sanitizer to keep its markup, counted
/// as the elements the HTML parser holds open. Messages stay far below it,
/// and the reader shows anything nested more than 96 levels deep as text.
const MAX_SANITIZED_NESTING: usize = 256;

pub fn sanitize_html(html: &str) -> String {
    sanitized_document(html).unwrap_or_else(|| {
        // Markup nested deeper than that keeps only its text, which is flat,
        // so it never comes back here.
        let text = html_to_text(html);
        sanitized_document(&mail_parser::decoders::html::text_to_html(&text)).unwrap_or_default()
    })
}

/// `html` cleaned by the sanitizer, unless it nests deeper than
/// [`MAX_SANITIZED_NESTING`]: the parser's work grows with the square of the
/// nesting, so such markup is never handed to it whole.
fn clean(html: &str) -> Option<String> {
    (!nesting::deeper_than(html, MAX_SANITIZED_NESTING)).then(|| SANITIZER.clean(html).to_string())
}

fn sanitized_document(html: &str) -> Option<String> {
    let Some(body) = html_document_section(html, "body") else {
        return clean(html);
    };

    // Ammonia intentionally returns an HTML fragment. Passing it a complete
    // document therefore discards html/body attributes and unwraps the head;
    // text from metadata such as <title> then becomes visible body content.
    // Sanitize the inert head and renderable body independently, then restore
    // their semantic boundary. This also keeps class/id hooks meaningful for
    // the sanitized stylesheet without special-casing email template names.
    // A head whose end tag is left out ends where the body begins, as the
    // HTML parser ends it, or it would hold the body a second time.
    let head = match html_document_section(&html[..body.start], "head") {
        Some(section) => clean(section.content)?,
        None => String::new(),
    };
    // No end tag ends the body: a parser puts what comes after one into the
    // body, too (HTML, 13.2.6.4.17 and 13.2.6.4.20). The one that cleans it
    // tells such tags from the same words elsewhere, and leaves them out.
    let body_start = html_tag_end(html, body.start)? + 1;
    let body_content = clean(&html[body_start..])?;
    let body_attributes = sanitize_container_attributes(body.attributes, &BODY_SANITIZER);
    let html_attributes = html_document_section(html, "html")
        .map(|section| sanitize_container_attributes(section.attributes, &SANITIZER))
        .unwrap_or_default();

    let capacity = "<html><head></head><body></body></html>".len()
        + html_attributes.len()
        + head.len()
        + body_attributes.len()
        + body_content.len();
    let mut sanitized = String::with_capacity(capacity);
    for part in [
        "<html",
        &html_attributes,
        "><head>",
        &head,
        "</head><body",
        &body_attributes,
        ">",
        &body_content,
        "</body></html>",
    ] {
        sanitized.push_str(part);
    }
    Some(sanitized)
}

#[derive(Clone, Copy)]
struct HtmlDocumentSection<'a> {
    /// Where its start tag starts.
    start: usize,
    attributes: &'a str,
    content: &'a str,
}

/// Locate one top-level HTML document element without trying to sanitize with
/// string substitution. Tag ends honor quoted attribute values, and ASCII
/// case-folding preserves byte offsets into the original UTF-8 source.
fn html_document_section<'a>(html: &'a str, tag: &str) -> Option<HtmlDocumentSection<'a>> {
    let open_start = find_html_tag(html, tag, 0, false)?;
    let open_end = html_tag_end(html, open_start)?;
    let name_end = open_start + 1 + tag.len();
    let attributes = html.get(name_end..open_end)?;

    // The html element normally encloses the whole document and its explicit
    // closing tag is optional. Its content is not used by the caller, but the
    // same representation keeps attribute extraction consistent.
    let close_start = find_html_tag(html, tag, open_end + 1, true).unwrap_or(html.len());
    let content = html.get(open_end + 1..close_start)?;
    Some(HtmlDocumentSection {
        start: open_start,
        attributes,
        content,
    })
}

fn find_html_tag(html: &str, tag: &str, from: usize, closing: bool) -> Option<usize> {
    let bytes = html.as_bytes();
    let name_offset = if closing { 2 } else { 1 };
    let mut cursor = from;
    while let Some(relative) = memchr::memchr(b'<', bytes.get(cursor..)?) {
        let start = cursor + relative;
        let name_start = start + name_offset;
        let name_end = name_start.checked_add(tag.len())?;
        let closing_matches = !closing || bytes.get(start + 1) == Some(&b'/');
        if closing_matches
            && bytes
                .get(name_start..name_end)
                .is_some_and(|name| name.eq_ignore_ascii_case(tag.as_bytes()))
            && bytes
                .get(name_end)
                .is_none_or(|byte| *byte == b'>' || *byte == b'/' || byte.is_ascii_whitespace())
        {
            return Some(start);
        }
        cursor = start + 1;
    }
    None
}

fn html_tag_end(html: &str, start: usize) -> Option<usize> {
    let mut quote = None;
    for (relative, byte) in html.as_bytes().get(start..)?.iter().copied().enumerate() {
        match (quote, byte) {
            (None, b'\'' | b'"') => quote = Some(byte),
            (Some(active), value) if active == value => quote = None,
            (None, b'>') => return Some(start + relative),
            _ => {}
        }
    }
    None
}

/// A tag in markup the sanitizer wrote: where it starts, where it ends (at
/// its `>`), and its name.
struct SanitizedTag<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    closing: bool,
}

/// The tags of markup the sanitizer wrote, in order. Its serializer escapes
/// `<` in text, so a `<` starts a tag, except inside a quoted attribute
/// value or the text of a `<style>` element. Searching such markup for a
/// substring instead could find a tag inside either, and splitting it there
/// would turn stylesheet text into markup.
fn sanitized_tags(html: &str) -> impl Iterator<Item = SanitizedTag<'_>> {
    let bytes = html.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        loop {
            let start = at + bytes.get(at..)?.iter().position(|&byte| byte == b'<')?;
            if bytes[start..].starts_with(b"<!--") {
                at = bytes[start + 4..]
                    .windows(3)
                    .position(|window| window == b"-->")
                    .map_or(bytes.len(), |end| start + 4 + end + 3);
                continue;
            }
            let closing = bytes.get(start + 1) == Some(&b'/');
            let name_start = start + 1 + usize::from(closing);
            let name_length = bytes[name_start..]
                .iter()
                .take_while(|byte| byte.is_ascii_alphanumeric())
                .count();
            let end = html_tag_end(html, start)?;
            at = end + 1;
            if name_length == 0 {
                // A doctype or processing instruction.
                continue;
            }
            let name = &html[name_start..name_start + name_length];
            if !closing && name.eq_ignore_ascii_case("style") {
                at = style_text_end(bytes, at);
            }
            return Some(SanitizedTag {
                start,
                end,
                name,
                closing,
            });
        }
    })
}

/// Where the text of a `<style>` element starting at `from` ends: at the
/// first `</style` followed by whitespace, `/` or `>`, as the HTML tokenizer
/// ends it.
fn style_text_end(bytes: &[u8], from: usize) -> usize {
    let mut at = from;
    while let Some(relative) = bytes.get(at..).and_then(|rest| {
        rest.windows(7)
            .position(|window| window.eq_ignore_ascii_case(b"</style"))
    }) {
        let start = at + relative;
        if bytes
            .get(start + 7)
            .is_none_or(|byte| matches!(byte, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ' | b'/' | b'>'))
        {
            return start;
        }
        at = start + 1;
    }
    bytes.len()
}

/// The section of a document the sanitizer wrote that `tag` encloses. Unlike
/// [`html_document_section`], which splits raw HTML before it is sanitized,
/// this reads only real tags, so text that looks like one stays text.
fn sanitized_section<'a>(html: &'a str, tag: &str) -> Option<HtmlDocumentSection<'a>> {
    let mut tags = sanitized_tags(html);
    let open = tags.find(|found| !found.closing && found.name.eq_ignore_ascii_case(tag))?;
    let close = tags
        .find(|found| found.closing && found.name.eq_ignore_ascii_case(tag))
        .map_or(html.len(), |found| found.start);
    Some(HtmlDocumentSection {
        start: open.start,
        attributes: html.get(open.start + 1 + tag.len()..open.end)?,
        content: html.get(open.end + 1..close)?,
    })
}

/// Where a document [`sanitize_html`] wrote holds its body a second time, in
/// its head. Before a head left open ended where the body begins, such a
/// head ran to the end of the document: it held its own content, then the
/// body's, which showed twice. The range runs from that copy to the end of
/// the head. None when the head holds no copy.
pub(crate) fn body_copied_into_head(html: &str) -> Option<std::ops::Range<usize>> {
    let mut tags = sanitized_tags(html);
    let named = |tag: &SanitizedTag, name: &str, closing: bool| {
        tag.closing == closing && tag.name.eq_ignore_ascii_case(name)
    };
    tags.next().filter(|tag| named(tag, "html", false))?;
    let head = tags.next().filter(|tag| named(tag, "head", false))?;
    let head_end = tags.find(|tag| named(tag, "head", true))?;
    let body = tags
        .next()
        .filter(|tag| named(tag, "body", false) && tag.start == head_end.end + 1)?;
    let body_content = html
        .get(body.end + 1..)?
        .strip_suffix("</body></html>")?
        .trim_end();
    let head_content = html.get(head.end + 1..head_end.start)?.trim_end();
    (!body_content.trim_start().is_empty() && head_content.ends_with(body_content))
        .then(|| head.end + 1 + head_content.len() - body_content.len()..head_end.start)
}

/// Where the first end tag named `tag` starts in markup the sanitizer wrote.
fn sanitized_end_tag(html: &str, tag: &str) -> Option<usize> {
    sanitized_tags(html)
        .find(|found| found.closing && found.name.eq_ignore_ascii_case(tag))
        .map(|found| found.start)
}

/// Reuse Ammonia's attribute policy by cleaning the attributes on an allowed
/// neutral element, then transplanting the serialized safe attributes onto
/// html/body. Event handlers and other unknown attributes never pass through.
fn sanitize_container_attributes(attributes: &str, sanitizer: &ammonia::Builder) -> String {
    if attributes.trim().is_empty() {
        return String::new();
    }
    let probe = format!("<div{attributes}></div>");
    let cleaned = sanitizer.clean(&probe).to_string();
    let Some(start) = find_html_tag(&cleaned, "div", 0, false) else {
        return String::new();
    };
    let Some(end) = html_tag_end(&cleaned, start) else {
        return String::new();
    };
    cleaned[start + 4..end].to_owned()
}

pub(crate) fn collapse_whitespace(text: &str, max_chars: Option<usize>) -> String {
    let limit = max_chars.unwrap_or(usize::MAX);
    let mut output = String::with_capacity(text.len().min(limit));
    let mut written = 0_usize;
    let mut pending_space = false;
    for character in text.chars() {
        if character.is_whitespace() {
            pending_space = !output.is_empty();
            continue;
        }
        if pending_space {
            if written == limit {
                break;
            }
            output.push(' ');
            written += 1;
            pending_space = false;
        }
        if written == limit {
            break;
        }
        output.push(character);
        written += 1;
    }
    output
}

/// The start of `text` on one line. Words of nothing but invisible characters
/// are left out: newsletters add a hundred of them after their preview text to
/// keep the rest of the message out of mail lists.
pub fn make_snippet(text: &str) -> String {
    const MAX_CHARS: usize = 140;
    let invisible =
        |c| crate::mailto::is_invisible_format(c) || crate::shapes_words(c) || crate::is_blank(c);
    let mut snippet = String::new();
    let mut room = MAX_CHARS;
    for word in text.split_whitespace() {
        if word.chars().all(invisible) {
            continue;
        }
        if !snippet.is_empty() {
            snippet.push(' ');
            room -= 1;
        }
        for character in word.chars().take(room) {
            snippet.push(character);
            room -= 1;
        }
        if room == 0 {
            break;
        }
    }
    snippet
}

/// Convert HTML into readable preview text before applying the normal snippet
/// length and whitespace rules. `ammonia::clean_text` is an HTML *escaper*,
/// not a tag stripper, and caused previews such as `&#10;&lt;div...`.
pub fn make_html_snippet(html: &str) -> String {
    make_snippet(&html_to_text(html))
}

/// Build a preview with the same precedence everywhere. A whitespace-only
/// plain alternative carries no useful preview, so fall back to HTML.
pub fn make_body_snippet(text: Option<&str>, html: Option<&str>) -> String {
    body_text(text, html)
        .map(|text| make_snippet(&text))
        .unwrap_or_default()
}

/// The readable text of a body, chosen the way previews are.
pub fn body_text<'a>(
    text: Option<&'a str>,
    html: Option<&str>,
) -> Option<std::borrow::Cow<'a, str>> {
    text.filter(|value| !value.trim().is_empty())
        .map(std::borrow::Cow::Borrowed)
        .or_else(|| html.map(|html| std::borrow::Cow::Owned(html_to_text(html))))
}

/// A `cid:` reference in a body: its Content-ID, and the range of the body
/// that the image's URL replaces, with the text written before and after
/// the URL. An attribute's whole value is replaced, quotes included.
struct CidReference<'h> {
    id: &'h str,
    range: std::ops::Range<usize>,
    before: &'static str,
    after: &'static str,
    /// An image's `src`, as opposed to a background.
    source: bool,
}

/// The `cid:` references to inline images in a body, from first to last: an
/// image's `src` or a `background` attribute, or a CSS `url()`, as in a style
/// sheet or a `style` attribute, where serialized HTML writes a double quote as
/// `&quot;`. Each is found by its `cid:`, with what stands around it.
///
/// By hand, as a pattern keeps its tables, and a cache for each thread that used
/// it, until the app ends.
fn cid_references(html: &str) -> impl Iterator<Item = CidReference<'_>> {
    // From where the next reference may start, and where to look for its `cid:`.
    let (mut from, mut at) = (0, 0);
    std::iter::from_fn(move || {
        while let Some(colon) = html[at..].find(':').map(|colon| at + colon) {
            at = colon + 1;
            if !ends_with_word(&html[from..colon], "cid") {
                continue;
            }
            if let Some((reference, end)) = cid_reference(html, from, colon - "cid".len()) {
                (from, at) = (end, end);
                return Some(reference);
            }
        }
        None
    })
}

/// The reference with its `cid:` at `cid`, if it starts at `from` or later, and
/// where it ends.
fn cid_reference(html: &str, from: usize, cid: usize) -> Option<(CidReference<'_>, usize)> {
    let start = cid + "cid:".len();
    let (before, rest) = (&html[from..cid], &html[start..]);
    let in_url = |before: &str| ends_with_word(before.trim_end(), "url(");
    let in_css = |length: usize, close: usize| {
        let reference = CidReference {
            id: &rest[..length],
            range: cid..start + length,
            before: "",
            after: "",
            source: false,
        };
        (length > 0).then_some((reference, start + length + close))
    };
    if let Some(quote) = before
        .chars()
        .next_back()
        .filter(|c| matches!(c, '"' | '\''))
    {
        let length = rest.find(quote)?;
        let before = &before[..before.len() - 1];
        let Some(name) = before.trim_end().strip_suffix('=').map(str::trim_end) else {
            return in_css(length, 1).filter(|_| in_url(before));
        };
        let source = ends_with_word(name, "src");
        if length == 0 || !(source || ends_with_word(name, "background")) {
            return None;
        }
        let word = if source { "src" } else { "background" };
        let end = start + length + 1;
        let reference = CidReference {
            id: &rest[..length],
            range: from + name.len() - word.len()..end,
            before: if source { "src=\"" } else { "background=\"" },
            after: "\"",
            source,
        };
        Some((reference, end))
    } else if ends_with_word(before, "&quot;") {
        let length = rest.find('&')?;
        let closes = rest.as_bytes()[length..]
            .get(.."&quot;".len())
            .is_some_and(|close| close.eq_ignore_ascii_case(b"&quot;"));
        in_css(length, "&quot;".len())
            .filter(|_| closes && in_url(&before[..before.len() - "&quot;".len()]))
    } else if in_url(before) {
        let ends = |c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'');
        in_css(rest.find(ends).unwrap_or(rest.len()), 0)
    } else {
        None
    }
}

/// Whether `text` ends with `word`, which is ASCII, in upper or lower case.
fn ends_with_word(text: &str, word: &str) -> bool {
    text.len()
        .checked_sub(word.len())
        .is_some_and(|start| text.as_bytes()[start..].eq_ignore_ascii_case(word.as_bytes()))
}

/// The attribute that names the attachment an image shows, which the reader
/// opens and saves from its menu. The core writes it only into an `<img>`
/// whose `src` it fills, or whose image is over its limits and has a `src`
/// of only `cid:`, and the sanitizer keeps no `data-` attribute of a
/// sender's, so the body can't name another file.
pub const IMAGE_ATTACHMENT_ATTRIBUTE: &str = "data-attachment";

/// Normalize a Content-ID / `cid:` reference for matching (drop `<>` + spaces).
pub fn normalize_cid(id: &str) -> String {
    id.trim().trim_matches(|c| c == '<' || c == '>').to_string()
}

/// Normalized Content-IDs that are actually referenced by image sources and
/// backgrounds. Callers use this before loading attachment blobs so unrelated
/// inline parts never consume I/O or memory merely because they share the
/// message.
pub fn referenced_cids(html: &str) -> std::collections::HashSet<String> {
    cid_references(html)
        .map(|reference| normalize_cid(reference.id))
        .collect()
}

/// Replace each `cid:` reference that `image` finds an image for with the
/// image's URL, which is `url_len` bytes long and which `write_url` writes.
/// An image's `src` is followed by the attachment `mark` names for it, if
/// any.
fn rewrite_cid_references<V>(
    html: &str,
    image: impl Fn(&str) -> Option<V>,
    url_len: impl Fn(&V) -> usize,
    mut write_url: impl FnMut(&mut String, &V),
    mark: impl Fn(&V) -> Option<i64>,
) -> String {
    let image_for = |reference: &CidReference| {
        image(reference.id.trim().trim_matches(|c| c == '<' || c == '>'))
    };
    let mark_for = |reference: &CidReference, image: &V| {
        reference
            .source
            .then(|| mark(image))
            .flatten()
            .map(|id| format!(" {IMAGE_ATTACHMENT_ATTRIBUTE}=\"{id}\""))
    };
    let mut capacity = html.len();
    let mut found = false;
    for reference in cid_references(html) {
        let Some(image) = image_for(&reference) else {
            continue;
        };
        found = true;
        let mark_len = mark_for(&reference, &image).map_or(0, |text| text.len());
        capacity = capacity
            .checked_add(
                reference.before.len() + url_len(&image) + reference.after.len() + mark_len,
            )
            .and_then(|size| size.checked_sub(reference.range.len()))
            .expect("rewritten CID HTML length overflow");
    }
    if !found {
        return html.to_owned();
    }
    let mut rewritten = String::with_capacity(capacity);
    let mut offset = 0;
    for reference in cid_references(html) {
        let Some(image) = image_for(&reference) else {
            continue;
        };
        rewritten.push_str(&html[offset..reference.range.start]);
        rewritten.push_str(reference.before);
        write_url(&mut rewritten, &image);
        rewritten.push_str(reference.after);
        if let Some(text) = mark_for(&reference, &image) {
            rewritten.push_str(&text);
        }
        offset = reference.range.end;
    }
    rewritten.push_str(&html[offset..]);
    rewritten
}

/// Rewrite inline `cid:<id>` image sources and backgrounds to `data:` URIs
/// using `map` (keyed by [`normalize_cid`]). Unknown cids are left untouched -
/// the browser still can't fetch them, but nothing else is changed.
pub fn rewrite_cid_src(html: &str, map: &std::collections::HashMap<String, String>) -> String {
    rewrite_cid_references(
        html,
        |id| map.get(id),
        |data_uri| data_uri.len(),
        |rewritten, data_uri| rewritten.push_str(data_uri),
        |_| None,
    )
}

/// An image of a message that its body names by Content-ID.
#[derive(Debug, Clone)]
pub struct CidImage {
    /// The attachment it is.
    pub attachment_id: i64,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// Whether a part's type is missing or says nothing about what it holds.
fn is_generic_type(mime_type: Option<&str>) -> bool {
    let mime_type = mime_type.unwrap_or_default().split(';').next();
    let mime_type = mime_type.unwrap_or_default().trim();
    ["", "application/octet-stream", "binary/octet-stream"]
        .iter()
        .any(|generic| mime_type.eq_ignore_ascii_case(generic))
}

/// Whether a part that the body names by Content-ID may be an image it shows,
/// as far as its type `mime_type` tells before the part is read (#1594).
pub(crate) fn may_be_image(mime_type: Option<&str>) -> bool {
    is_generic_type(mime_type) || mime_type.and_then(image_media_type).is_some()
}

/// The image type to show such a part with: the one it has, or the one its
/// first bytes tell when that is missing or generic. `None` when it's no image.
pub(crate) fn shown_image_type(mime_type: Option<&str>, bytes: &[u8]) -> Option<String> {
    if is_generic_type(mime_type) {
        sniffed_image_type(bytes).map(str::to_owned)
    } else {
        mime_type.and_then(image_media_type)
    }
}

/// The type of an image by its first bytes, from the table in section 6.1 of
/// the MIME Sniffing standard. Cursors and BMP are left out, as the reader
/// doesn't draw them. SVG isn't in it.
fn sniffed_image_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        _ if bytes.starts_with(b"RIFF") && bytes.get(8..14) == Some(b"WEBPVP") => {
            Some("image/webp")
        }
        [0, 0, 1, 0, ..] => Some("image/x-icon"),
        _ => None,
    }
}

/// Has each image of `over_limits` (attachments, keyed by [`normalize_cid`])
/// name its attachment ([`IMAGE_ATTACHMENT_ATTRIBUTE`]) though the HTML can't
/// hold it.
pub fn name_cid_images_over_limits(
    html: &str,
    over_limits: &std::collections::HashMap<String, i64>,
) -> String {
    rewrite_cid_references(
        html,
        |id| over_limits.get(id).copied(),
        |_| "cid:".len(),
        // Not the sender's ID, which can hold quotes.
        |rewritten, _| rewritten.push_str("cid:"),
        |attachment| Some(*attachment),
    )
}

/// Writes for each image of `addresses`, keyed by [`normalize_cid`], its address
/// into the HTML, as [`rewrite_cid_src_with_images`] writes the image itself.
pub(crate) fn rewrite_cid_src_with_addresses(
    html: &str,
    addresses: &std::collections::HashMap<String, (String, i64)>,
    mark: bool,
) -> (String, std::collections::HashSet<i64>) {
    let mut shown = std::collections::HashSet::new();
    let html = rewrite_cid_references(
        html,
        |id| addresses.get(id),
        |(address, _)| address.len(),
        |rewritten, (address, attachment_id)| {
            shown.insert(*attachment_id);
            rewritten.push_str(address);
        },
        |(_, attachment_id)| mark.then_some(*attachment_id),
    );
    (html, shown)
}

/// Write cached CID image bytes directly into the final HTML. This avoids a
/// second set of large base64 strings while the rewritten document is built.
/// Also says which attachments the HTML now shows. With `mark`, each image's
/// `src` names its attachment ([`IMAGE_ATTACHMENT_ATTRIBUTE`]).
pub fn rewrite_cid_src_with_images(
    html: &str,
    map: &std::collections::HashMap<String, CidImage>,
    mark: bool,
) -> (String, std::collections::HashSet<i64>) {
    use base64::Engine;

    let mut shown = std::collections::HashSet::new();
    // The type is written into the URL as it is, so only a plain image type
    // ever is: a stored one can hold quotes and markup.
    let html = rewrite_cid_references(
        html,
        |id| {
            let image = map.get(id)?;
            Some((image_media_type(&image.mime_type)?, image))
        },
        |(mime, image)| {
            let encoded_len = base64::encoded_len(image.bytes.len(), true)
                .expect("bounded inline CID image cannot overflow base64 length");
            "data:;base64,".len() + mime.len() + encoded_len
        },
        |rewritten, (mime, image)| {
            shown.insert(image.attachment_id);
            rewritten.push_str("data:");
            rewritten.push_str(mime);
            rewritten.push_str(";base64,");
            base64::engine::general_purpose::STANDARD.encode_string(&image.bytes, rewritten);
        },
        |(_, image)| mark.then_some(image.attachment_id),
    );
    (html, shown)
}

#[cfg(test)]
mod media_type_tests {
    use super::{media_type, parse_message, sanitize_html};

    #[test]
    fn media_types_are_tokens_in_lower_case() {
        assert_eq!(
            media_type("Image", Some("PNG")).as_deref(),
            Some("image/png")
        );
        assert_eq!(media_type("text", None).as_deref(), Some("text"));
        assert_eq!(
            media_type("application", Some("vnd.ms-excel")).as_deref(),
            Some("application/vnd.ms-excel")
        );
        assert_eq!(media_type("image", Some("png\"><svg")), None);
        assert_eq!(media_type("image", Some("png x")), None);
        assert_eq!(media_type("", Some("png")), None);
    }

    #[test]
    fn a_part_whose_type_is_not_one_is_stored_without_one() {
        let raw = "From: a@example.com\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: multipart/related; boundary=\"B\"\r\n\
            \r\n\
            --B\r\n\
            Content-Type: text/html\r\n\
            \r\n\
            <p>hi</p><img src=\"cid:x@y\">\r\n\
            --B\r\n\
            Content-Type: image/png\"><svg><image href=\"/x.png\"/></svg><img src=\"x\r\n\
            Content-ID: <x@y>\r\n\
            Content-Disposition: inline\r\n\
            Content-Transfer-Encoding: base64\r\n\
            \r\n\
            AQID\r\n\
            --B--\r\n";
        let parsed = parse_message(raw.as_bytes()).unwrap();
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].mime_type, None);
    }

    #[test]
    fn markup_nested_too_deeply_keeps_its_text() {
        let deep = format!(
            "<html><body>{}hello{}</body></html>",
            "<div>".repeat(1_000),
            "</div>".repeat(1_000)
        );
        let clean = sanitize_html(&deep);
        assert!(clean.contains("hello"), "{clean}");
        assert!(!clean.contains("<div"), "{clean}");
        // Parsed whole, this took minutes.
        let deeper = format!(
            "{}hello{}",
            "<div>".repeat(200_000),
            "</div>".repeat(200_000)
        );
        assert!(sanitize_html(&deeper).contains("hello"));
        let shallow = format!("<div>{}hello{}</div>", "<b>".repeat(10), "</b>".repeat(10));
        assert!(sanitize_html(&shallow).contains("<b><b>"));
    }
}

#[cfg(test)]
mod cid_tests {
    use super::{
        CidImage, name_cid_images_over_limits, normalize_cid, referenced_cids, rewrite_cid_src,
        rewrite_cid_src_with_images,
    };
    use std::collections::{HashMap, HashSet};

    fn image(attachment_id: i64, mime_type: &str, bytes: &[u8]) -> CidImage {
        CidImage {
            attachment_id,
            mime_type: mime_type.to_owned(),
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn only_plain_image_types_are_written_into_the_markup() {
        let map = HashMap::from([
            (
                "a".to_owned(),
                image(
                    1,
                    "image/png\"><svg><image href=\"/x.png\"/></svg><img src=\"x",
                    &[1, 2, 3],
                ),
            ),
            ("b".to_owned(), image(2, "IMAGE/PNG", &[1, 2, 3])),
            (
                "c".to_owned(),
                image(3, "application/octet-stream", &[1, 2, 3]),
            ),
        ]);
        let html = "<img src=\"cid:a\"><img src=\"cid:b\"><img src=\"cid:c\">";
        let (rewritten, shown) = rewrite_cid_src_with_images(html, &map, false);
        assert_eq!(
            rewritten,
            "<img src=\"cid:a\"><img src=\"data:image/png;base64,AQID\"><img src=\"cid:c\">"
        );
        // Only the image the HTML now draws counts as shown.
        assert_eq!(shown, HashSet::from([2]));
    }

    #[test]
    fn marks_each_image_source_with_its_attachment() {
        let map = HashMap::from([
            ("logo@x".to_owned(), image(7, "image/png", &[1, 2, 3])),
            ("unused@x".to_owned(), image(8, "image/png", &[4])),
        ]);
        let html = concat!(
            r#"<img SRC='cid:<logo@x>' alt="Logo"><td background="cid:logo@x">"#,
            r#"<p style="background:url(cid:logo@x)"><img src="cid:gone@x">"#,
        );
        let (rewritten, shown) = rewrite_cid_src_with_images(html, &map, true);
        assert_eq!(
            rewritten,
            concat!(
                r#"<img src="data:image/png;base64,AQID" data-attachment="7" alt="Logo">"#,
                r#"<td background="data:image/png;base64,AQID">"#,
                r#"<p style="background:url(data:image/png;base64,AQID)"><img src="cid:gone@x">"#,
            )
        );
        assert_eq!(rewritten.capacity(), rewritten.len());
        // An image the HTML never names isn't shown, whatever the map holds.
        assert_eq!(shown, HashSet::from([7]));
        // Unmarked, the same images are drawn without naming attachments.
        let (unmarked, shown) = rewrite_cid_src_with_images(html, &map, false);
        assert!(!unmarked.contains("data-attachment"));
        assert_eq!(shown, HashSet::from([7]));
    }

    #[test]
    fn names_the_attachments_of_images_over_the_limits() {
        let over_limits = HashMap::from([("big\"@x".to_owned(), 7)]);
        let html = concat!(
            r#"<img src='cid:<big"@x>' alt="Chart"><img src="cid:logo@x">"#,
            r#"<td background='cid:big"@x'>"#,
        );
        let named = name_cid_images_over_limits(html, &over_limits);
        assert_eq!(
            named,
            concat!(
                r#"<img src="cid:" data-attachment="7" alt="Chart"><img src="cid:logo@x">"#,
                r#"<td background="cid:">"#,
            )
        );
        // The images that fit are drawn next, and leave these as they are.
        let map = HashMap::from([("logo@x".to_owned(), image(8, "image/png", &[1, 2, 3]))]);
        let (rewritten, shown) = rewrite_cid_src_with_images(&named, &map, true);
        assert!(rewritten.contains(r#"<img src="cid:" data-attachment="7""#));
        assert_eq!(shown, HashSet::from([8]));
    }

    #[test]
    fn draws_nothing_without_a_named_image() {
        let map = HashMap::from([("logo@x".to_owned(), image(7, "image/png", &[1]))]);
        let html = "<img src=\"cid:other@x\">";
        let (rewritten, shown) = rewrite_cid_src_with_images(html, &map, true);
        assert_eq!(rewritten, html);
        assert!(shown.is_empty());
    }

    #[test]
    fn a_missing_or_generic_type_gives_way_to_the_first_bytes() {
        use super::{may_be_image, shown_image_type};

        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".as_slice();
        for generic in [
            None,
            Some(""),
            Some("application/octet-stream"),
            Some("Application/Octet-Stream; name=\"chart.png\""),
            Some("binary/octet-stream"),
        ] {
            assert!(may_be_image(generic), "{generic:?}");
            for (bytes, expected) in [
                (png, Some("image/png")),
                (b"\xff\xd8\xff\xe0\0\x10JFIF", Some("image/jpeg")),
                (b"GIF87a\x01\0", Some("image/gif")),
                (b"GIF89a\x01\0", Some("image/gif")),
                (b"RIFF\x24\0\0\0WEBPVP8 ", Some("image/webp")),
                (b"\0\0\x01\0\x01\0", Some("image/x-icon")),
                // Not drawn: a cursor, a BMP, a sound, text and next to nothing.
                (b"\0\0\x02\0\x01\0", None),
                (b"BM\x46\0\0\0", None),
                (b"RIFF\x24\0\0\0WAVEfmt ", None),
                (b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", None),
                (b"<?xml version=\"1.0\"?><svg/>", None),
                (b"\x89PNG", None),
                (b"", None),
            ] {
                let shown = shown_image_type(generic, bytes);
                assert_eq!(shown.as_deref(), expected, "{generic:?} {bytes:?}");
            }
        }
        // A part that says what it is stays that.
        for other in ["text/html", "text/plain", "application/pdf", "image/a b"] {
            assert!(!may_be_image(Some(other)), "{other}");
            assert_eq!(shown_image_type(Some(other), png), None, "{other}");
        }
        assert!(may_be_image(Some("image/png")));
        let shown = shown_image_type(Some("image/png"), b"GIF89a");
        assert_eq!(shown.as_deref(), Some("image/png"));
    }

    #[test]
    fn rewrites_known_cid_and_leaves_unknown() {
        let mut map = HashMap::new();
        map.insert(
            "logo@x".to_string(),
            "data:image/png;base64,AAAA".to_string(),
        );
        let html = r#"<img src="cid:logo@x"><img src='cid:missing@y'>"#;
        let out = rewrite_cid_src(html, &map);
        assert!(out.contains(r#"src="data:image/png;base64,AAAA""#));
        assert!(
            out.contains("cid:missing@y"),
            "unknown cid untouched: {out}"
        );
    }

    #[test]
    fn byte_rewrite_matches_string_rewrite_with_repeated_and_unknown_cids() {
        use base64::Engine;

        let mut bytes = HashMap::new();
        bytes.insert("logo@x".to_string(), image(1, "image/png", &[0, 1, 2, 255]));
        let uri = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode([0, 1, 2, 255])
        );
        let strings = HashMap::from([("logo@x".to_string(), uri)]);
        let html = "é<img src='cid:<logo@x>'><img SRC=\"cid:logo@x\"><img src='cid:unknown'>尾";
        assert_eq!(
            rewrite_cid_src_with_images(html, &bytes, false).0,
            rewrite_cid_src(html, &strings)
        );
    }

    #[test]
    fn collects_only_cids_used_by_image_sources() {
        let cids = referenced_cids(
            r#"<a href="cid:not-an-image">x</a><img src='cid:<used@host>'><img SRC="cid:two">"#,
        );
        assert_eq!(cids.len(), 2);
        assert!(cids.contains("used@host"));
        assert!(cids.contains("two"));
    }

    #[test]
    fn matches_angle_bracketed_content_id() {
        let mut map = HashMap::new();
        map.insert(
            normalize_cid("<abc@host>"),
            "data:image/gif;base64,BBBB".to_string(),
        );
        let out = rewrite_cid_src(r#"<img src="cid:abc@host">"#, &map);
        assert!(out.contains("data:image/gif;base64,BBBB"));
    }

    #[test]
    fn rewrites_background_attributes_and_css_urls() {
        let map = HashMap::from([("bg@x".to_string(), "data:image/png;base64,AA".to_string())]);
        let html = concat!(
            r#"<body BACKGROUND='cid:bg@x'><table background="cid:<bg@x>">"#,
            r#"<td style="background:url(cid:bg@x) top;background-image:url(&quot;cid:bg@x&quot;)">"#,
            r#"<style>p{background:url( 'cid:bg@x' )}i{background:url("cid:gone")}</style>"#,
        );
        assert_eq!(
            rewrite_cid_src(html, &map),
            concat!(
                r#"<body background="data:image/png;base64,AA"><table background="data:image/png;base64,AA">"#,
                r#"<td style="background:url(data:image/png;base64,AA) top;background-image:url(&quot;data:image/png;base64,AA&quot;)">"#,
                r#"<style>p{background:url( 'data:image/png;base64,AA' )}i{background:url("cid:gone")}</style>"#,
            )
        );
        let cids = referenced_cids(html);
        assert_eq!(cids.len(), 2);
        assert!(cids.contains("bg@x") && cids.contains("gone"));
    }
}

/// The signing domain of a DKIM-Signature header, its `d=` tag. By hand, like
/// [`cid_references`].
fn signing_domain(signature: &str) -> Option<&str> {
    signature.match_indices('=').find_map(|(at, _)| {
        let before = signature[..at].trim_end().strip_suffix(['d', 'D'])?;
        // The end of a longer name.
        if before.ends_with(|c: char| c.is_alphanumeric() || c == '_') {
            return None;
        }
        let value = signature[at + 1..].trim_start();
        let other = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
        let domain = &value[..value.find(other).unwrap_or(value.len())];
        (!domain.is_empty()).then_some(domain)
    })
}

/// Domain part of an email, or the input itself when it's already a bare domain.
fn domain_of(addr_or_domain: &str) -> &str {
    addr_or_domain.rsplit('@').next().unwrap_or(addr_or_domain)
}

/// Relaxed alignment (as in DMARC): equal, or one is a subdomain of the other
/// (`mailer.substack.com` aligns with `substack.com`). Case-insensitive.
fn domains_aligned(a: &str, b: &str) -> bool {
    let a = a.trim().trim_end_matches('.');
    let b = b.trim().trim_end_matches('.');
    fn subdomain(candidate: &str, parent: &str) -> bool {
        candidate
            .len()
            .checked_sub(parent.len())
            .is_some_and(|offset| {
                offset > 0
                    && candidate.as_bytes()[offset - 1] == b'.'
                    && candidate.as_bytes()[offset..].eq_ignore_ascii_case(parent.as_bytes())
            })
    }
    a.eq_ignore_ascii_case(b) || subdomain(a, b) || subdomain(b, a)
}

/// The transmitting party to show as "via", when it doesn't align with From:.
/// Order: Sender: (self-declared), Return-Path (envelope sender, stamped by
/// the receiving server - a forged From: can't easily hide it), DKIM d=.
fn resolve_via(msg: &mail_parser::Message, from: Option<&Address>) -> Option<String> {
    let from_domain = from.map(|a| domain_of(&a.email));

    let sender_email = msg
        .sender()
        .and_then(|s| s.first())
        .and_then(|address| address.address());
    let return_path = match msg.return_path() {
        mail_parser::HeaderValue::Text(t) => Some(t.trim_matches(['<', '>', ' '])),
        mail_parser::HeaderValue::TextList(l) => l.last().map(|t| t.trim_matches(['<', '>', ' '])),
        _ => None,
    }
    .filter(|s| !s.is_empty());
    let dkim_domain = msg
        .header("DKIM-Signature")
        .and_then(|h| h.as_text())
        .and_then(signing_domain);

    [sender_email, return_path, dkim_domain]
        .into_iter()
        .flatten()
        .find(|cand| match from_domain {
            Some(fd) => !domains_aligned(domain_of(cand), fd),
            None => true,
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod search_by_hand_tests {
    use super::{cid_references, signing_domain};

    /// Texts put together at random from `pieces`, with a `|` between them, but
    /// the same in each run.
    fn texts(pieces: &str) -> impl Iterator<Item = String> {
        let pieces: Vec<_> = pieces.split('|').collect();
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as usize % below
        };
        (0..20_000).map(move |_| {
            (0..1 + random(24))
                .map(|_| pieces[random(pieces.len())])
                .collect()
        })
    }

    #[test]
    fn references_are_those_of_the_pattern() {
        // Names and `cid:` in ASCII alone, as HTML and CSS have them.
        let pattern = regex::Regex::new(
            r#"(?x) ((?i-u:src|background)) \s*=\s* (?: "(?i-u:cid):([^"]+)" | '(?i-u:cid):([^']+)' )
            | (?i-u:url)\(\s* (?: "(?i-u:cid):([^"]+)" | '(?i-u:cid):([^']+)'
                | (?i-u:&quot;cid):([^&]+)(?i-u:&quot;) | (?i-u:cid):([^)\s"']+) )"#,
        )
        .unwrap();
        let mut found = 0;
        for html in texts(concat!(
            "src|SRC|background|\u{17f}rc|=|=| |\n|\u{a0}|\"|\"|'|'|cid:|cid:|CID:|cid|:|",
            "a@b|\u{e9}|&quot;|&QUOT;|&|)|url(|Url(|>|src=\"cid:|url(cid:|url( 'cid:|",
            "url(&quot;cid:|background = 'cid:"
        )) {
            let by_hand: Vec<_> = cid_references(&html)
                .map(|r| (r.id, r.range, r.before, r.after, r.source))
                .collect();
            let by_pattern: Vec<_> = pattern
                .captures_iter(&html)
                .map(|caps| {
                    let id = (2..=7).find_map(|group| caps.get(group)).unwrap();
                    match caps.get(1).map(|name| name.as_str().to_ascii_lowercase()) {
                        Some(name) if name == "src" => (
                            id.as_str(),
                            caps.get(0).unwrap().range(),
                            "src=\"",
                            "\"",
                            true,
                        ),
                        Some(_) => (
                            id.as_str(),
                            caps.get(0).unwrap().range(),
                            "background=\"",
                            "\"",
                            false,
                        ),
                        None => (id.as_str(), id.start() - 4..id.end(), "", "", false),
                    }
                })
                .collect();
            assert_eq!(by_hand, by_pattern, "{html:?}");
            found += by_hand.len();
        }
        assert!(found > 5_000, "{found}");
    }

    #[test]
    fn the_signing_domain_is_that_of_the_pattern() {
        let pattern = regex::Regex::new(r"\b[dD]\s*=\s*((?-u:[A-Za-z0-9._-])+)").unwrap();
        let mut found = 0;
        for signature in texts(concat!(
            "d|d|D|=|=| |\t|\u{3000}|;|; d=|b|bh=|_|\u{e9}|\u{44f}|7|example.com|-|.|",
            "\u{17f}|\u{212a}|\"|+/"
        )) {
            let by_hand = signing_domain(&signature);
            let by_pattern = pattern
                .captures(&signature)
                .map(|caps| caps.get(1).unwrap().as_str());
            assert_eq!(by_hand, by_pattern, "{signature:?}");
            found += usize::from(by_hand.is_some());
        }
        assert!(found > 2_000, "{found}");
        let signature = "v=1; a=rsa-sha256; c=relaxed/relaxed;\r\n\td=news.example.com; s=s1; \
            h=from:to; bh=q1d=; b=AbCd=";
        assert_eq!(signing_domain(signature), Some("news.example.com"));
    }
}

#[cfg(test)]
mod read_receipt_tests {
    use super::{ReadReceipt, build_read_receipt};
    use crate::models::Address;

    fn build(user_agreed: bool, original_message_id: Option<&str>) -> String {
        let recipient = Address {
            name: Some("Me".into()),
            email: "me@example.org".into(),
        };
        let to = [Address {
            name: Some("Ana".into()),
            email: "ana@example.com".into(),
        }];
        let (id, raw) = build_read_receipt(&ReadReceipt {
            recipient: &recipient,
            to: &to,
            original_subject: "Quarterly plan",
            original_message_id,
            user_agreed,
            reporting_domain: "example.org",
        })
        .unwrap();
        assert!(id.starts_with('<') && id.ends_with("@example.org>"));
        String::from_utf8(raw).unwrap()
    }

    #[test]
    fn a_receipt_is_a_disposition_report_about_the_original() {
        let raw = build(true, Some("<plan@example.com>"));
        assert!(raw.contains("multipart/report"));
        assert!(
            raw.contains("report-type=\"disposition-notification\"")
                || raw.contains("report-type=disposition-notification")
        );
        assert!(raw.contains("Content-Type: message/disposition-notification"));
        assert!(raw.contains("Reporting-UA: example.org; Flectar Mail\r\n"));
        assert!(raw.contains("Final-Recipient: rfc822; me@example.org\r\n"));
        assert!(raw.contains("Original-Message-ID: <plan@example.com>\r\n"));
        assert!(raw.contains("Disposition: manual-action/MDN-sent-manually; displayed\r\n"));
        assert!(raw.contains("In-Reply-To: <plan@example.com>"));
        assert!(raw.contains("Subject: Read: Quarterly plan"));
        assert!(
            raw.contains("To: \"Ana\" <ana@example.com>")
                || raw.contains("To: Ana <ana@example.com>")
        );
        assert!(!raw.contains("Auto-Submitted"));
        assert!(!raw.contains("Disposition-Notification-To"));
    }

    #[test]
    fn a_receipt_keeps_the_original_subject_on_one_line() {
        let recipient = Address {
            name: None,
            email: "me@example.org".into(),
        };
        let to = [Address {
            name: None,
            email: "ana@example.com".into(),
        }];
        let (_, raw) = build_read_receipt(&ReadReceipt {
            recipient: &recipient,
            to: &to,
            original_subject: "Plan\r\nBcc: third@example.net",
            original_message_id: Some("<plan\r\nBcc: third@example.net>"),
            user_agreed: true,
            reporting_domain: "example.org",
        })
        .unwrap();
        let parsed = mail_parser::MessageParser::default()
            .parse(&raw[..])
            .unwrap();
        assert!(parsed.bcc().is_none());
        let raw = String::from_utf8_lossy(&raw);
        assert!(
            raw.contains("Subject: Read: Plan  Bcc: third@example.net\r\n"),
            "{raw}"
        );
        assert!(!raw.contains("Original-Message-ID"), "{raw}");

        let to = [Address {
            name: None,
            email: "ana@example.com>, <third@example.net".into(),
        }];
        assert!(
            build_read_receipt(&ReadReceipt {
                recipient: &recipient,
                to: &to,
                original_subject: "Plan",
                original_message_id: None,
                user_agreed: true,
                reporting_domain: "example.org",
            })
            .is_err()
        );
    }

    #[test]
    fn a_receipt_settings_sent_says_so_and_marks_itself_automatic() {
        let raw = build(false, None);
        assert!(raw.contains("Disposition: manual-action/MDN-sent-automatically; displayed\r\n"));
        assert!(raw.contains("Auto-Submitted: auto-replied"));
        // Without a Message-ID there is none to name.
        assert!(!raw.contains("Original-Message-ID"));
        assert!(!raw.contains("In-Reply-To"));
    }

    #[test]
    fn the_report_part_stays_7bit() {
        let raw = build(true, Some("<plan@example.com>"));
        let report = &raw[raw
            .find("Content-Type: message/disposition-notification")
            .unwrap()..];
        let headers = &report[..report.find("\r\n\r\n").unwrap()];
        assert!(
            headers.contains("Content-Transfer-Encoding: 7bit"),
            "{headers}"
        );
    }
}

#[cfg(test)]
mod returned_receipt_tests {
    use super::{ReadReceipt, build_read_receipt, parse_header_block, parse_message};
    use crate::models::{Address, Disposition};

    fn receipt(report_type: &str, report: &str, extra_headers: &str) -> Vec<u8> {
        format!(
            "Message-ID: <receipt@example.com>\r\n\
             From: Ana Ruiz <ana@example.com>\r\n\
             To: me@example.org\r\n\
             Subject: Read: Plan\r\n\
             Date: Tue, 01 Sep 2026 12:30:00 +0000\r\n\
             {extra_headers}\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/report; report-type=disposition-notification; boundary=\"b\"\r\n\
             \r\n\
             --b\r\n\
             Content-Type: text/plain\r\n\
             \r\n\
             Your message was displayed.\r\n\
             --b\r\n\
             Content-Type: {report_type}\r\n\
             \r\n\
             {report}\r\n\
             --b--\r\n"
        )
        .into_bytes()
    }

    fn report_of(raw: &[u8]) -> Option<super::DispositionReport> {
        parse_message(raw).unwrap().disposition_report
    }

    #[test]
    fn a_receipt_this_client_sends_reads_back() {
        let recipient = Address {
            name: Some("Me".into()),
            email: "me@example.org".into(),
        };
        let to = [Address {
            name: None,
            email: "ana@example.com".into(),
        }];
        let (_, raw) = build_read_receipt(&ReadReceipt {
            recipient: &recipient,
            to: &to,
            original_subject: "Plan",
            original_message_id: Some("<plan@example.com>"),
            user_agreed: true,
            reporting_domain: "example.org",
        })
        .unwrap();
        let report = report_of(&raw).unwrap();
        assert_eq!(report.original_message_id, "plan@example.com");
        assert_eq!(report.recipient, recipient);
        assert_eq!(report.disposition, Disposition::Displayed);
        assert!(report.reported_at.is_some());
    }

    #[test]
    fn a_report_names_the_message_recipient_and_what_happened() {
        let raw = receipt(
            "message/disposition-notification",
            "Reporting-UA: example.com; Mailer\r\n\
             Original-Recipient: rfc822;team@example.com\r\n\
             Final-Recipient: rfc822; Ana.Ruiz@Example.com\r\n\
             Original-Message-ID: <plan@example.org>\r\n\
             Disposition: automatic-action/MDN-sent-automatically; deleted (by a rule)",
            "",
        );
        let report = report_of(&raw).unwrap();
        assert_eq!(report.original_message_id, "plan@example.org");
        // Final-Recipient, in its own case, and without the From name: the
        // receipt came from another address.
        assert_eq!(
            report.recipient,
            Address {
                name: None,
                email: "Ana.Ruiz@Example.com".into()
            }
        );
        assert_eq!(report.disposition, Disposition::Deleted);
        assert_eq!(report.reported_at, Some(1_788_265_800_000));
    }

    #[test]
    fn missing_fields_fall_back_to_the_receipts_own() {
        // As FairEmail writes them: no Final-Recipient, no
        // Original-Message-ID.
        let raw = receipt(
            "message/disposition-notification; name=\"MDNPart2.txt\"",
            "Reporting-UA: eu.faircode.email; FairEmail\r\n\
             Original-Recipient: rfc822;ana@example.com\r\n\
             Disposition: manual-action/MDN-sent-manually; displayed",
            "In-Reply-To: <plan@example.org>\r\nReferences: <start@example.org> <plan@example.org>\r\n",
        );
        let report = report_of(&raw).unwrap();
        assert_eq!(report.original_message_id, "plan@example.org");
        assert_eq!(
            report.recipient,
            Address {
                name: Some("Ana Ruiz".into()),
                email: "ana@example.com".into()
            }
        );
        // Nothing but the receipt's From to go on.
        let raw = receipt(
            "message/disposition-notification",
            "Original-Message-ID: <plan@example.org>\r\n\
             Disposition: manual-action/MDN-sent-manually; displayed",
            "",
        );
        assert_eq!(report_of(&raw).unwrap().recipient.email, "ana@example.com");
    }

    #[test]
    fn errors_and_refusals_report_nothing() {
        for disposition in [
            "manual-action/MDN-sent-manually; displayed/error",
            "manual-action/MDN-sent-manually; denied",
            "automatic-action/MDN-sent-automatically; failed",
            "manual-action/MDN-sent-manually",
        ] {
            let raw = receipt(
                "message/disposition-notification",
                &format!(
                    "Final-Recipient: rfc822; ana@example.com\r\n\
                     Original-Message-ID: <plan@example.org>\r\n\
                     Disposition: {disposition}"
                ),
                "",
            );
            assert_eq!(report_of(&raw), None, "{disposition}");
        }
        // No message to put it on.
        let raw = receipt(
            "message/disposition-notification",
            "Final-Recipient: rfc822; ana@example.com\r\n\
             Disposition: manual-action/MDN-sent-manually; displayed",
            "",
        );
        assert_eq!(report_of(&raw), None);
    }

    #[test]
    fn addresses_outside_ascii_come_through() {
        let raw = receipt(
            "message/global-disposition-notification",
            "Final-Recipient: utf-8; jörg@exämple.de\r\n\
             Original-Message-ID: <plan@example.org>\r\n\
             Disposition: manual-action/MDN-sent-manually; processed",
            "",
        );
        let report = report_of(&raw).unwrap();
        assert_eq!(report.recipient.email, "jörg@exämple.de");
        assert_eq!(report.disposition, Disposition::Processed);
        let raw = receipt(
            "message/disposition-notification",
            "Final-Recipient: utf-8; j\\x{F6}rg@example.de\r\n\
             Original-Message-ID: <plan@example.org>\r\n\
             Disposition: manual-action/MDN-sent-manually; dispatched",
            "",
        );
        let report = report_of(&raw).unwrap();
        assert_eq!(report.recipient.email, "jörg@example.de");
        assert_eq!(report.disposition, Disposition::Dispatched);
    }

    #[test]
    fn only_a_report_itself_counts() {
        let report = "Final-Recipient: rfc822; ana@example.com\r\n\
                      Original-Message-ID: <plan@example.org>\r\n\
                      Disposition: manual-action/MDN-sent-manually; displayed";
        // The same part in ordinary mail.
        let mixed = String::from_utf8(receipt("message/disposition-notification", report, ""))
            .unwrap()
            .replace(
                "multipart/report; report-type=disposition-notification",
                "multipart/mixed",
            );
        assert_eq!(report_of(mixed.as_bytes()), None);
        // A receipt forwarded inside another message.
        let forwarded = format!(
            "From: Ben <ben@example.com>\r\n\
             To: me@example.org\r\n\
             Subject: Fwd: Read: Plan\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
             \r\n\
             --outer\r\n\
             Content-Type: text/plain\r\n\
             \r\n\
             See below.\r\n\
             --outer\r\n\
             Content-Type: message/rfc822\r\n\
             \r\n\
             {}\r\n\
             --outer--\r\n",
            String::from_utf8(receipt("message/disposition-notification", report, "")).unwrap()
        );
        assert_eq!(report_of(forwarded.as_bytes()), None);
    }

    #[test]
    fn headers_tell_a_receipt_from_other_reports() {
        let headers = |content_type: &str| {
            parse_header_block(
                format!("From: a@example.com\r\nContent-Type: {content_type}\r\n\r\n").as_bytes(),
            )
            .unwrap()
            .disposition_report
        };
        assert!(headers(
            "multipart/report; report-type=disposition-notification; boundary=b"
        ));
        assert!(headers(
            "Multipart/Report; Report-Type=\"Disposition-Notification\"; boundary=b"
        ));
        assert!(!headers(
            "multipart/report; report-type=delivery-status; boundary=b"
        ));
        assert!(!headers("multipart/mixed; boundary=b"));
    }
}

#[cfg(test)]
mod receipt_request_tests {
    use super::parse_message;

    fn request(headers: &str) -> (Vec<String>, bool) {
        let raw = format!(
            "{headers}From: Ana <ana@example.com>\r\nTo: me@example.org\r\nSubject: hi\r\n\r\nbody"
        );
        let parsed = parse_message(raw.as_bytes()).unwrap().headers;
        (
            parsed.receipt_to.into_iter().map(|a| a.email).collect(),
            parsed.receipt_confirm,
        )
    }

    #[test]
    fn a_request_to_the_return_path_needs_no_confirmation() {
        let (to, confirm) = request(
            "Return-Path: <ana@EXAMPLE.com>\r\nDisposition-Notification-To: Ana <ana@example.com>\r\n",
        );
        assert_eq!(to, ["ana@example.com"]);
        assert!(!confirm, "the domain compares without case");
    }

    #[test]
    fn rfc_8098_section_2_1_cases_need_confirmation() {
        // No Return-Path.
        assert!(request("Disposition-Notification-To: ana@example.com\r\n").1);
        // A null Return-Path is no address.
        assert!(request("Return-Path: <>\r\nDisposition-Notification-To: ana@example.com\r\n").1);
        // Another address than the Return-Path; the local part keeps its case.
        assert!(request("Return-Path: <bounce@example.com>\r\nDisposition-Notification-To: ana@example.com\r\n").1);
        assert!(
            request(
                "Return-Path: <Ana@example.com>\r\nDisposition-Notification-To: ana@example.com\r\n"
            )
            .1
        );
        // Several receipt addresses.
        let (to, confirm) = request(
            "Return-Path: <ana@example.com>\r\nDisposition-Notification-To: ana@example.com, boss@example.com\r\n",
        );
        assert_eq!(to.len(), 2);
        assert!(confirm);
    }

    #[test]
    fn quoting_is_undone_before_comparing() {
        let (_, confirm) = request(
            "Return-Path: <\"ana\"@example.com>\r\nDisposition-Notification-To: ana@example.com\r\n",
        );
        assert!(!confirm);
    }

    #[test]
    fn a_required_option_stops_the_receipt_and_no_header_asks_for_none() {
        let (to, _) = request(
            "Return-Path: <ana@example.com>\r\nDisposition-Notification-To: ana@example.com\r\nDisposition-Notification-Options: signed-receipt=required,pkcs7-signature\r\n",
        );
        assert!(to.is_empty());
        let (to, _) = request(
            "Return-Path: <ana@example.com>\r\nDisposition-Notification-To: ana@example.com\r\nDisposition-Notification-Options: signed-receipt=optional,pkcs7-signature\r\n",
        );
        assert_eq!(to, ["ana@example.com"]);
        assert_eq!(
            request("Return-Path: <ana@example.com>\r\n"),
            (Vec::new(), false)
        );
    }

    #[test]
    fn the_same_address_twice_is_one_receipt_address() {
        let (to, confirm) = request(
            "Return-Path: <ana@example.com>\r\nDisposition-Notification-To: ana@example.com\r\nDisposition-Notification-To: Ana <ana@EXAMPLE.COM>\r\n",
        );
        assert_eq!(to, ["ana@example.com"]);
        assert!(!confirm);
    }

    #[test]
    fn receipt_addresses_keep_their_order_and_the_first_of_each() {
        let (to, confirm) = request(
            "Return-Path: <b@example.com>\r\nDisposition-Notification-To: b@example.com, a@example.com, B@example.com, a@EXAMPLE.com, b@example.com\r\n",
        );
        assert_eq!(to, ["b@example.com", "a@example.com", "B@example.com"]);
        assert!(confirm);
        // Without a domain there is nothing to compare, so each stays.
        let (to, _) = request("Disposition-Notification-To: <ana>, <ana>\r\n");
        assert_eq!(to, ["ana", "ana"]);
    }

    #[test]
    fn many_receipt_addresses_are_read_quickly() {
        let expected = (0..8_000)
            .map(|n| format!("{n}@example.com"))
            .collect::<Vec<_>>();
        let field = expected.join(",\r\n ");
        let started = std::time::Instant::now();
        let (to, _) = request(&format!("Disposition-Notification-To: {field}\r\n"));
        assert!(to == expected);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn many_return_paths_are_compared_quickly() {
        let (paths, quotes) = (" <a@b>".repeat(32_000), "\"".repeat(100_000));
        let started = std::time::Instant::now();
        let (to, confirm) = request(&format!(
            "Return-Path:{paths}\r\nDisposition-Notification-To: <{quotes}a@b>\r\n"
        ));
        assert_eq!(to.len(), 1);
        // Quotes don't count, so they are all the same address.
        assert!(!confirm);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn an_address_without_a_domain_equals_no_return_path() {
        for (path, to) in [
            ("ana", "ana"),
            ("ana", "ana@example.com"),
            ("ana@example.com", "ana"),
        ] {
            let (_, confirm) = request(&format!(
                "Return-Path: <{path}>\r\nDisposition-Notification-To: <{to}>\r\n"
            ));
            assert!(confirm, "{path} {to}");
        }
    }
}

#[cfg(test)]
mod via_tests {
    use super::parse_message;

    fn via_of(raw: &str) -> Option<String> {
        parse_message(raw.as_bytes()).unwrap().headers.via
    }

    #[test]
    fn spoofed_from_surfaces_return_path() {
        // Claims to be next.com but was accepted from evil.example: the
        // receiver-stamped Return-Path exposes the real transmitting party.
        let raw = "Return-Path: <bounce@evil.example>\r\nFrom: Next <next@next.com>\r\nTo: a@b.com\r\nSubject: hi\r\n\r\nbody";
        assert_eq!(via_of(raw).as_deref(), Some("bounce@evil.example"));
    }

    #[test]
    fn aligned_subdomain_return_path_is_quiet() {
        let raw = "Return-Path: <bounces@mailer.next.com>\r\nFrom: next@next.com\r\nSubject: hi\r\n\r\nbody";
        assert_eq!(via_of(raw), None);
    }

    #[test]
    fn no_transmit_headers_is_quiet() {
        let raw = "From: next@next.com\r\nSubject: hi\r\n\r\nbody";
        assert_eq!(via_of(raw), None);
    }

    #[test]
    fn misaligned_dkim_domain_shows() {
        let raw = "DKIM-Signature: v=1; a=rsa-sha256; d=esp.example; s=sel; bh=xx\r\nFrom: news@next.com\r\nSubject: hi\r\n\r\nbody";
        assert_eq!(via_of(raw).as_deref(), Some("esp.example"));
    }

    #[test]
    fn sender_header_wins_over_return_path() {
        let raw = "Sender: list@groups.example\r\nReturn-Path: <b+tok@groups.example>\r\nFrom: alice@corp.com\r\nSubject: hi\r\n\r\nbody";
        assert_eq!(via_of(raw).as_deref(), Some("list@groups.example"));
    }
}

#[cfg(test)]
mod automated_tests {
    use super::{parse_message, robot_sender};

    fn automated(raw: &str) -> bool {
        parse_message(raw.as_bytes()).unwrap().headers.is_automated
    }

    #[test]
    fn robot_local_part_is_automated_without_bulk_headers() {
        assert!(automated(
            "From: noreply@binh.ong\r\nSubject: New booking\r\n\r\nbody"
        ));
        assert!(automated(
            "From: notifications@example.com\r\nSubject: You've joined the group\r\n\r\nbody"
        ));
    }

    #[test]
    fn exchange_ndr_is_automated() {
        // Exchange NDR sender local-part, no bulk headers.
        assert!(automated(
            "From: MicrosoftExchange329e71ec88ae4615bbc36ab6ce41109e@corp.com\r\nSubject: Undeliverable: hi\r\n\r\nbody"
        ));
        // DSN envelope content type.
        assert!(automated(
            "From: odd-sender@corp.com\r\nContent-Type: multipart/report; report-type=delivery-status; boundary=b\r\nSubject: Undeliverable: hi\r\n\r\nbody"
        ));
    }

    #[test]
    fn plain_human_mail_is_not_automated() {
        assert!(!automated(
            "From: alice@example.com\r\nSubject: Lunch tomorrow?\r\n\r\nbody"
        ));
        // RFC 3834 defines the literal value "no" as explicitly not
        // automatically submitted. Some human-mail clients include it, so
        // treating mere header presence as automated would suppress a real
        // new-mail notification.
        assert!(!automated(
            "From: alice@example.com\r\nAuto-Submitted: no\r\nSubject: Still human\r\n\r\nbody"
        ));
    }

    #[test]
    fn generated_auto_submitted_mail_is_automated() {
        assert!(automated(
            "From: service@example.com\r\nAuto-Submitted: auto-generated\r\nSubject: Report\r\n\r\nbody"
        ));
    }

    #[test]
    fn robot_prefix_before_plus_only() {
        assert!(robot_sender("alerts+prod@x.com"));
        assert!(!robot_sender("alice+noreply@x.com"));
    }
}

/// Robot senders whose mail is automated even when it carries none of the
/// bulk-mail headers `is_automated` checks (cloud monitoring alarms, CI
/// notifications, and Exchange NDRs are often plain SMTP with a noreply-style
/// local-part).
pub fn robot_sender(email: &str) -> bool {
    let local = email
        .split('@')
        .next()
        .unwrap_or("")
        .split('+')
        .next()
        .unwrap_or("");
    const PREFIXES: &[&str] = &[
        "noreply",
        "no-reply",
        "no_reply",
        "donotreply",
        "do-not-reply",
        "notification",
        "notify",
        "alert",
        "alarm",
        "mailer-daemon",
        "postmaster",
        "bounce",
        "microsoftexchange",
    ];
    PREFIXES.iter().any(|prefix| {
        local
            .as_bytes()
            .get(..prefix.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix.as_bytes()))
    })
}

/// Raw (unparsed) header value with folding whitespace collapsed, or None when
/// absent/empty. Needed for headers mail-parser types as something other than
/// text (List-Unsubscribe parses as an Address, so as_text() is always None).
fn raw_header(msg: &mail_parser::Message, name: &str) -> Option<String> {
    let raw = msg.header_raw(name)?;
    let unfolded = collapse_whitespace(raw, None);
    (!unfolded.is_empty()).then_some(unfolded)
}

/// The topmost Authentication-Results field as it was written, folds and
/// all, or nothing. `mail-parser`'s single-header accessor intentionally
/// returns the last occurrence, which is appropriate for many ordinary fields
/// but unsafe for this one: a receiving MTA prepends its trusted result above
/// any older field.
fn topmost_authentication_results(msg: &mail_parser::Message) -> String {
    msg.header_as("Authentication-Results", mail_parser::HeaderForm::Raw)
        .into_iter()
        .next()
        .and_then(|field| field.into_text())
        .unwrap_or_default()
        .into_owned()
}

/// Remove RFC-style comments. Nothing a trust decision rests on is read this
/// way, as it knows no quoted strings (see [`authentication`]).
fn without_comments(value: &str) -> std::borrow::Cow<'_, str> {
    if !value.contains(['(', '\\']) {
        return std::borrow::Cow::Borrowed(value);
    }
    let mut output = String::with_capacity(value.len());
    let mut depth = 0u32;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            if depth == 0 {
                output.push(ch);
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        match ch {
            '(' => depth = depth.saturating_add(1),
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => output.push(ch),
            _ => {}
        }
    }
    std::borrow::Cow::Owned(output)
}

/// The stamp of `msg`, whose topmost Authentication-Results field is `field`
/// and reads as `read`, or None when there is no field.
fn authentication_stamp(
    msg: &mail_parser::Message,
    field: &str,
    read: Option<&AuthenticationResults>,
) -> Option<AuthenticationStamp> {
    use sha2::Digest as _;
    let field = without_comments(field);
    // Without whitespace or case, a server that refolds the field on its way
    // into an account leaves it the same.
    let mut normalized: Vec<u8> = field
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if normalized.is_empty() {
        return None;
    }
    normalized.make_ascii_lowercase();
    let field: [u8; 32] = sha2::Sha256::digest(&normalized).into();
    let with = |kind: &str, value: &str| -> [u8; 32] {
        let digest = sha2::Sha256::new().chain_update(field);
        digest
            .chain_update(kind)
            .chain_update(value)
            .finalize()
            .into()
    };
    let id = sole_message_id(msg).map(|id| with("message-id", &id));
    let date = sole_date(msg).map(|date| with("date", &date.to_string()));
    let of_some_message = with("message", "");
    let (as_copied, known_by) = match (id, date) {
        (Some(id), Some(date)) => (vec![id, date, of_some_message], vec![field, id, date]),
        _ => {
            let known_by = [Some(field), Some(of_some_message), id, date];
            (vec![field], known_by.into_iter().flatten().collect())
        }
    };
    Some(AuthenticationStamp {
        authserv_id: match read {
            Some(read) => read.authserv_id.as_deref().map(str::to_ascii_lowercase),
            None => Some(String::new()),
        },
        as_copied,
        known_by,
    })
}

/// The Message-ID of a message that has exactly one, in the plain form every
/// server leaves alone, lowercase. One that a server might replace, add or
/// write differently is none.
fn sole_message_id(msg: &mail_parser::Message) -> Option<String> {
    let fields = msg.header_as("Message-ID", mail_parser::HeaderForm::Raw);
    let [field] = fields.as_slice() else {
        return None;
    };
    let id = field.as_text()?.trim();
    let (local, domain) = id.strip_prefix('<')?.strip_suffix('>')?.split_once('@')?;
    let plain = |part: &str| {
        let odd = |byte: u8| !byte.is_ascii_graphic() || b"<>()[]\\\",;:@".contains(&byte);
        !part.is_empty() && !part.bytes().any(odd)
    };
    (id.len() <= 250 && plain(local) && plain(domain)).then(|| id.to_ascii_lowercase())
}

/// The Date of a message that has exactly one, as a Unix time.
fn sole_date(msg: &mail_parser::Message) -> Option<i64> {
    let fields = msg.header_as("Date", mail_parser::HeaderForm::Raw);
    let date = msg.date().filter(|date| date.is_valid())?;
    (fields.len() == 1).then(|| date.to_timestamp())
}

/// The domain a passing DKIM result names its signature by: the signing
/// domain (header.d), else the domain of the signature's identity
/// (header.i), which is the signing domain or a subdomain of it (RFC 6376
/// section 3.5). Gmail reports only the identity.
fn dkim_domain<'a>(result: &'a AuthenticationResult) -> Option<&'a str> {
    result
        .property("header.d")
        .or_else(|| result.property("header.i").map(domain_of))
        .filter(|domain| !domain.is_empty())
}

/// Classify only strong, receiver-reported authentication. SPF alone never
/// qualifies: it authenticates the envelope sender and survives neither From
/// spoofing nor many forwarding paths. Every result needs both DMARC and a
/// DKIM signature aligned with the visible From domain, a logo too: DMARC
/// also passes on an aligned SPF result alone (RFC 7489 section 4.2), which
/// anyone sending through the same servers may get.
fn sender_verification(
    results: &[AuthenticationResult<'_>],
    from: Option<&Address>,
) -> SenderVerification {
    let Some(from_domain) = from
        .map(|address| domain_of(&address.email))
        .filter(|domain| !domain.is_empty())
    else {
        return SenderVerification::None;
    };

    let dmarc_pass = results.iter().any(|result| {
        result.passed("dmarc")
            && result
                .property("header.from")
                .is_some_and(|domain| domains_aligned(domain, from_domain))
    });
    let aligned_dkim_pass = results.iter().any(|result| {
        result.passed("dkim")
            && dkim_domain(result).is_some_and(|domain| domains_aligned(domain, from_domain))
    });
    // A logo means something only for mail that passed DMARC for its From
    // domain, which BIMI asks receivers to check before they look for one.
    // A bimi=pass on its own is anyone's claim.
    if dmarc_pass
        && aligned_dkim_pass
        && let Some(bimi) = results.iter().find(|result| {
            result.passed("bimi")
                && result
                    .property("header.d")
                    .is_none_or(|domain| domains_aligned(domain, from_domain))
        })
    {
        return if bimi
            .property("policy.authority")
            .is_some_and(|value| value.eq_ignore_ascii_case("pass"))
        {
            SenderVerification::Brand
        } else {
            SenderVerification::Bimi
        };
    }
    if dmarc_pass && aligned_dkim_pass {
        return SenderVerification::Domain;
    }

    if results.iter().any(|result| result.passed("compauth")) {
        return SenderVerification::Microsoft;
    }

    SenderVerification::None
}

/// Finds the next `sign` in `text` from places that only move forward,
/// reading the text once however many places there are.
#[derive(Clone)]
struct NextSign<'a> {
    text: &'a str,
    sign: char,
    /// Where the last search ended: at a sign, or at the end of the text.
    found: Option<usize>,
}

impl<'a> NextSign<'a> {
    fn new(text: &'a str, sign: char) -> Self {
        Self {
            text,
            sign,
            found: None,
        }
    }

    /// Where the first sign at `place` or after it is.
    fn at_or_after(&mut self, place: usize) -> Option<usize> {
        let found = match self.found {
            Some(found) if found >= place => found,
            _ => {
                let rest = &self.text[place..];
                let length = rest.find(self.sign).unwrap_or(rest.len());
                place + length
            }
        };
        self.found = Some(found);
        (found < self.text.len()).then_some(found)
    }
}

/// Split a List-Unsubscribe header into its URIs. RFC 2369 wraps each URI in
/// angle brackets; tolerate bare comma-separated values from sloppy senders.
/// Any nonempty bracketed URI suppresses the bare fallback.
pub(crate) fn unsubscribe_uris(raw: &str) -> impl Iterator<Item = &str> + Clone {
    let mut closing = NextSign::new(raw, '>');
    // The last closing bracket, and where the text before it ends.
    let mut last = (0, 0);
    let mut bracketed = raw
        .match_indices('<')
        .filter_map(move |(open, _)| {
            let start = open + 1;
            let close = closing.at_or_after(start)?;
            // Brackets opened inside others share the closing one. The space
            // before it ends at the last of them at the latest.
            if last.0 != close {
                let end = start + raw[start..close].trim_end().len();
                last = (close, end);
            }
            let uri = raw[start..last.1].trim_start();
            (!uri.is_empty()).then_some(uri)
        })
        .peekable();
    let has_bracketed = bracketed.peek().is_some();
    let mut bare = raw.split(',').map(str::trim).filter(|s| !s.is_empty());
    std::iter::from_fn(move || {
        if has_bracketed {
            bracketed.next()
        } else {
            bare.next()
        }
    })
}

/// RFC 8058 §3.1: the header value must be exactly "List-Unsubscribe=One-Click"
/// (compared case-insensitively; some senders add stray whitespace).
pub fn is_one_click_post(raw: &str) -> bool {
    raw.trim()
        .eq_ignore_ascii_case("List-Unsubscribe=One-Click")
}

/// Whether a message's header block asks for an RFC 8058 one-click
/// unsubscribe that its sender signed. Section 4 requires a valid DKIM
/// signature whose h= tag covers both List-Unsubscribe and
/// List-Unsubscribe-Post; without one, receivers should not offer one-click.
///
/// Signatures are not verified here. As with the verified-sender badge, the
/// result in the topmost Authentication-Results field (RFC 8601) decides,
/// once the caller knows the account's server wrote it
/// (`repo::messages::vouches`), and its header.b (RFC 6008) tells which
/// signature passed. When a server reports only the signing domain, every
/// signature of that domain has to cover both fields. Each field has to
/// appear exactly once: RFC 2369 allows no more, and a signature that covers
/// one instance says nothing about another (RFC 6376 section 8.15).
pub fn one_click_signed(raw: &[u8]) -> bool {
    let Some(msg) = mail_parser::MessageParser::default().parse_headers(raw) else {
        return false;
    };
    let fields = |name: &'static str| msg.header_as(name, mail_parser::HeaderForm::Raw);
    let post = fields("List-Unsubscribe-Post");
    if fields("List-Unsubscribe").len() != 1
        || post.len() != 1
        || !post[0].as_text().is_some_and(is_one_click_post)
    {
        return false;
    }
    let signatures: Vec<DkimSignature> = fields("DKIM-Signature")
        .iter()
        .filter_map(|value| value.as_text().and_then(DkimSignature::parse))
        .collect();
    let field = topmost_authentication_results(&msg);
    let read = AuthenticationResults::read(&field).unwrap_or_default();
    read.results
        .iter()
        .filter(|result| result.passed("dkim"))
        .filter_map(ReportedSignature::of)
        .any(|passed| {
            let mut reported = signatures
                .iter()
                .filter(|signature| passed.is(signature))
                .peekable();
            reported.peek().is_some() && reported.all(DkimSignature::covers_one_click)
        })
}

/// The DKIM-Signature tags that say who signed which fields (RFC 6376
/// section 3.5).
struct DkimSignature {
    /// The signing domain, without a dot at its end.
    domain: String,
    /// Signed field names, lowercase.
    signed: Vec<String>,
    /// The signature, without folding whitespace.
    signature: String,
}

impl DkimSignature {
    fn parse(value: &str) -> Option<Self> {
        let (mut domain, mut signed, mut signature) = (None, None, None);
        for tag in value.split(';') {
            let Some((name, value)) = tag.split_once('=') else {
                continue;
            };
            let compact = || -> String { value.split_ascii_whitespace().collect() };
            // Tag names are case-sensitive.
            match name.trim() {
                "d" => domain = Some(compact()),
                "h" => {
                    signed = Some(
                        compact()
                            .split(':')
                            .map(str::to_ascii_lowercase)
                            .collect::<Vec<_>>(),
                    )
                }
                "b" => signature = Some(compact()),
                _ => {}
            }
        }
        let domain = domain.filter(|domain| !domain.is_empty())?;
        Some(Self {
            domain: domain.trim_end_matches('.').to_owned(),
            signed: signed?,
            signature: signature.filter(|signature| !signature.is_empty())?,
        })
    }

    fn covers_one_click(&self) -> bool {
        ["list-unsubscribe", "list-unsubscribe-post"]
            .iter()
            .all(|name| self.signed.iter().any(|signed| signed == name))
    }
}

/// What the receiver's result says of the signature it is about: the start of
/// its b= value (matched case-sensitively, RFC 6008), else the domain it
/// reports. An i= identity names the signing domain or a subdomain. The
/// domains are without a dot at their end.
enum ReportedSignature<'a> {
    Start(&'a str),
    Domain(&'a str),
    Identity(&'a str),
}

impl<'a> ReportedSignature<'a> {
    /// Read from the result once, as a message can have many signatures to
    /// compare it with.
    fn of(result: &'a AuthenticationResult<'_>) -> Option<Self> {
        let without_dot = |domain: &'a str| domain.trim_end_matches('.');
        if let Some(start) = result.property("header.b") {
            return Some(Self::Start(start));
        }
        if let Some(domain) = result.property("header.d") {
            return Some(Self::Domain(without_dot(domain)));
        }
        let identity = result.property("header.i")?;
        Some(Self::Identity(without_dot(domain_of(identity))))
    }

    fn is(&self, signature: &DkimSignature) -> bool {
        let domain = signature.domain.as_str();
        match *self {
            Self::Start(start) => !start.is_empty() && signature.signature.starts_with(start),
            Self::Domain(reported) => domain.eq_ignore_ascii_case(reported),
            Self::Identity(identity) => {
                identity.eq_ignore_ascii_case(domain)
                    || identity
                        .len()
                        .checked_sub(domain.len() + 1)
                        .is_some_and(|dot| {
                            identity.as_bytes()[dot] == b'.'
                                && identity[dot + 1..].eq_ignore_ascii_case(domain)
                        })
            }
        }
    }
}

/// The Message-IDs of `fields` in order, each once.
fn message_ids(fields: [&[std::borrow::Cow<'_, str>]; 2]) -> Vec<String> {
    let mut seen = std::collections::HashSet::<&str>::new();
    let mut ids = Vec::new();
    for id in fields.into_iter().flatten() {
        if seen.insert(id.as_ref()) {
            ids.push(id.to_string());
        }
    }
    ids
}

fn parse_headers(msg: &mail_parser::Message) -> ParsedHeaders {
    let in_reply_to = msg.in_reply_to().as_text_list().unwrap_or_default();
    let references = msg.references().as_text_list().unwrap_or_default();
    let refs = message_ids([in_reply_to, references]);
    let reference_chain = message_ids([references, in_reply_to]);

    let from = msg.from().and_then(|f| f.first()).and_then(addr_from);
    let via = resolve_via(msg, from.as_ref());
    // Receiving MTAs prepend their result; older fields may be untrusted.
    let field = topmost_authentication_results(msg);
    let read = AuthenticationResults::read(&field);
    let authentication_stamp = authentication_stamp(msg, &field, read.as_ref());
    let sender_verification = sender_verification(&read.unwrap_or_default().results, from.as_ref());
    let (receipt_to, receipt_confirm) = receipt_request(msg);

    // multipart/report is the DSN/MDN envelope: bounces and read receipts.
    let is_report = msg
        .content_type()
        .map(|ct| {
            ct.ctype().eq_ignore_ascii_case("multipart")
                && ct
                    .subtype()
                    .is_some_and(|s| s.eq_ignore_ascii_case("report"))
        })
        .unwrap_or(false);

    let disposition_report = is_report
        && msg
            .content_type()
            .and_then(|ct| ct.attributes())
            .into_iter()
            .flatten()
            .any(|attribute| {
                attribute.name.eq_ignore_ascii_case("report-type")
                    && attribute
                        .value
                        .eq_ignore_ascii_case("disposition-notification")
            });

    let is_automated = msg.header("List-Id").is_some()
        || msg.header("List-Unsubscribe").is_some()
        || msg
            .header("Precedence")
            .and_then(|h| h.as_text())
            .map(|v| {
                ["bulk", "list", "junk"]
                    .iter()
                    .any(|kind| v.eq_ignore_ascii_case(kind))
            })
            .unwrap_or(false)
        || msg
            .header("Auto-Submitted")
            .and_then(|header| header.as_text())
            .is_some_and(|value| !value.trim().eq_ignore_ascii_case("no"))
        || msg.header("X-Autoreply").is_some()
        || msg.header("X-Failed-Recipients").is_some()
        || is_report
        || from.as_ref().is_some_and(|a| robot_sender(&a.email));

    ParsedHeaders {
        message_id: msg.message_id().map(|s| s.to_string()),
        submission_id: raw_header(msg, SUBMISSION_ID_HEADER)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty() && !value.chars().any(char::is_whitespace)),
        subject: header_text(msg.subject().unwrap_or_default()).into_owned(),
        from,
        to: collect_addrs(msg.to()),
        cc: collect_addrs(msg.cc()),
        bcc: collect_addrs(msg.bcc()),
        reply_to: collect_addrs(msg.reply_to()),
        date_ms: msg.date().map(|d| d.to_timestamp() * 1000),
        received_ms: msg
            .received_all()
            .next()
            .and_then(|received| received.date.as_ref())
            .map(|date| date.to_timestamp() * 1000),
        references: refs,
        reference_chain,
        is_automated,
        reread: false,
        repair_differs: false,
        // mail-parser types List-Unsubscribe as an Address header, so as_text()
        // is always None; read the raw value and unfold it ourselves.
        list_unsubscribe: raw_header(msg, "List-Unsubscribe"),
        list_unsubscribe_post: raw_header(msg, "List-Unsubscribe-Post"),
        list_id: raw_header(msg, "List-Id").and_then(|raw| list_id(&raw)),
        list_post: raw_header(msg, "List-Post").and_then(|raw| list_post(&raw)),
        via,
        sender_verification,
        authentication_stamp,
        receipt_to,
        receipt_confirm,
        disposition_report,
        importance: importance(
            raw_header(msg, "Importance").as_deref(),
            raw_header(msg, "X-Priority").as_deref(),
            raw_header(msg, "X-MSMail-Priority").as_deref(),
            raw_header(msg, "Priority").as_deref(),
        ),
    }
}

/// How important a message's sender marked it, from the headers mail
/// programs use for it: Importance (RFC 2156), which Outlook reads first,
/// then the first digit of X-Priority, then X-MSMail-Priority, then
/// Priority, whose "non-urgent" also says "urgent".
pub fn importance(
    importance: Option<&str>,
    x_priority: Option<&str>,
    x_msmail_priority: Option<&str>,
    priority: Option<&str>,
) -> Importance {
    let word = |value: Option<&str>| value.map(|value| value.trim().to_ascii_lowercase());
    let level = |value: Option<String>| match value.as_deref() {
        Some("high") => Some(Importance::High),
        Some("low") => Some(Importance::Low),
        Some("normal") => Some(Importance::Normal),
        _ => None,
    };
    level(word(importance))
        .or_else(|| match word(x_priority)?.chars().next()? {
            '1' | '2' => Some(Importance::High),
            '3' => Some(Importance::Normal),
            '4' | '5' => Some(Importance::Low),
            _ => None,
        })
        .or_else(|| level(word(x_msmail_priority)))
        .or_else(|| match word(priority)?.as_str() {
            "non-urgent" => Some(Importance::Low),
            "urgent" => Some(Importance::High),
            "normal" => Some(Importance::Normal),
            _ => None,
        })
        .unwrap_or_default()
}

/// A read receipt request (RFC 8098 section 2): where the receipt goes, and
/// whether section 2.1 wants the user's confirmation first.
fn receipt_request(msg: &mail_parser::Message) -> (Vec<Address>, bool) {
    // RFC 8098 defines no options. One a receiver must understand to answer
    // stops the receipt, as RFC 3798 answered such a request with "failed".
    if raw_header(msg, "Disposition-Notification-Options")
        .is_some_and(|options| requires_unknown_option(&options))
    {
        return (Vec::new(), false);
    }
    let mut to = Vec::<Address>::new();
    let mut seen = std::collections::HashSet::new();
    for value in msg.header_as(
        "Disposition-Notification-To",
        mail_parser::HeaderForm::Addresses,
    ) {
        if let mail_parser::HeaderValue::Address(addresses) = value {
            for address in collect_addrs(Some(&addresses)) {
                // One without a domain equals none, itself included.
                if receipt_address_parts(&address.email).is_none_or(|parts| seen.insert(parts)) {
                    to.push(address);
                }
            }
        }
    }
    let Some(first) = to.first() else {
        return (to, false);
    };
    let return_paths = match msg.return_path() {
        mail_parser::HeaderValue::Text(path) => vec![path.as_ref()],
        mail_parser::HeaderValue::TextList(paths) => paths.iter().map(AsRef::as_ref).collect(),
        _ => Vec::new(),
    }
    .into_iter()
    .map(|path| {
        path.trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim()
    })
    .filter(|path| !path.is_empty())
    .collect::<Vec<_>>();
    // Several Return-Path fields that disagree count as a mismatch.
    let confirm = to.len() > 1
        || return_paths.is_empty()
        || receipt_address_parts(&first.email).is_none_or(|first| {
            return_paths
                .iter()
                .any(|path| receipt_address_parts(path).as_ref() != Some(&first))
        });
    (to, confirm)
}

/// Whether a Disposition-Notification-Options value has an attribute marked
/// `required`; RFC 8098 defines none, so any is one this client doesn't know.
fn requires_unknown_option(options: &str) -> bool {
    options.split(';').any(|option| {
        option
            .split_once('=')
            .and_then(|(_, value)| value.split(',').next())
            .is_some_and(|importance| importance.trim().eq_ignore_ascii_case("required"))
    })
}

/// What RFC 8098 section 2.1 compares of an address: the local part exactly,
/// once quoting is undone, and the domain without regard to case. None for
/// one without a domain, which equals no address.
fn receipt_address_parts(address: &str) -> Option<(String, String)> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    let mut unquoted = String::with_capacity(local.len());
    let mut chars = local.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {}
            '\\' => unquoted.extend(chars.next()),
            c => unquoted.push(c),
        }
    }
    Some((unquoted, domain.to_ascii_lowercase()))
}

/// A read receipt that came back (RFC 8098 section 3): the message it's
/// about, whom it reports for, and what happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionReport {
    /// The Message-ID of the message it's about, without angle brackets, as
    /// messages keep theirs.
    pub original_message_id: String,
    /// The recipient it reports for. The name is the receipt's sender's,
    /// when the receipt came from that address.
    pub recipient: Address,
    pub disposition: crate::models::Disposition,
    /// When it was written: the receipt's Date field.
    pub reported_at: Option<i64>,
}

/// The MIME types of a report part: RFC 8098's, and RFC 6533's for
/// addresses that aren't ASCII.
pub fn is_disposition_report_part(mime_type: &str) -> bool {
    [
        "message/disposition-notification",
        "message/global-disposition-notification",
    ]
    .iter()
    .any(|report| mime_type.eq_ignore_ascii_case(report))
}

/// Read a report part. The receipt's own fields stand in for what some
/// reporters leave out: In-Reply-To for Original-Message-ID, and From for
/// both recipient fields. A report of an error, or one that says nothing
/// happened ("denied", "failed"), is no receipt.
pub fn disposition_report(
    report: &[u8],
    in_reply_to: Option<&str>,
    from: Option<&Address>,
    date_ms: Option<i64>,
) -> Option<DispositionReport> {
    let fields = mail_parser::MessageParser::default().parse_headers(report)?;
    let disposition = report_disposition(&raw_header(&fields, "Disposition")?)?;
    let original_message_id = raw_header(&fields, "Original-Message-ID")
        .and_then(|value| bare_message_id(&value))
        .or_else(|| in_reply_to.and_then(bare_message_id))?;
    let email = ["Final-Recipient", "Original-Recipient"]
        .iter()
        .find_map(|field| raw_header(&fields, field).and_then(|value| report_address(&value)))
        .or_else(|| from.map(|from| from.email.clone()))?;
    let name = from
        .filter(|from| from.email.eq_ignore_ascii_case(&email))
        .and_then(|from| from.name.clone())
        .filter(|name| !name.trim().is_empty());
    Some(DispositionReport {
        original_message_id,
        recipient: Address { name, email },
        disposition,
        reported_at: date_ms,
    })
}

/// The disposition type of a Disposition field (RFC 8098 section 3.2.6):
/// `manual-action/MDN-sent-manually; displayed`, maybe with modifiers after
/// a slash, of which "error" undoes it.
fn report_disposition(value: &str) -> Option<crate::models::Disposition> {
    let value = without_comments(value);
    let (_, outcome) = value.split_once(';')?;
    let (kind, modifiers) = outcome.split_once('/').unwrap_or((outcome, ""));
    if modifiers
        .split(',')
        .any(|modifier| modifier.trim().eq_ignore_ascii_case("error"))
    {
        return None;
    }
    crate::models::Disposition::parse(kind.trim())
}

/// The address in a Final-Recipient or Original-Recipient field, `rfc822;
/// ana@example.com`. RFC 6533's utf-8 type writes characters outside ASCII
/// as `\x{HEX}` in a plain report part.
fn report_address(value: &str) -> Option<String> {
    let (kind, address) = value.split_once(';')?;
    let kind = kind.trim();
    if !kind.eq_ignore_ascii_case("rfc822") && !kind.eq_ignore_ascii_case("utf-8") {
        return None;
    }
    let address = address.trim();
    let address = match (address.rfind('<'), address.rfind('>')) {
        (Some(start), Some(end)) if start < end => &address[start + 1..end],
        _ => address,
    };
    let address = unescape_utf8_xtext(address.trim());
    (address.contains('@') && !address.contains(char::is_whitespace)).then_some(address)
}

/// Undo RFC 6533's `\x{HEX}` escapes; anything else stays as it is.
fn unescape_utf8_xtext(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut closing = NextSign::new(value, '}');
    let mut at = 0;
    while let Some(length) = value[at..].find("\\x{") {
        output.push_str(&value[at..at + length]);
        let digits = at + length + 3;
        let decoded = closing.at_or_after(digits).and_then(|close| {
            u32::from_str_radix(&value[digits..close], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|ch| (ch, close + 1))
        });
        match decoded {
            Some((ch, after)) => {
                output.push(ch);
                at = after;
            }
            None => {
                output.push_str("\\x{");
                at = digits;
            }
        }
    }
    output.push_str(&value[at..]);
    output
}

/// A msg-id without its angle brackets: the first `<...>` in the value, or
/// the whole value when it has none.
fn bare_message_id(value: &str) -> Option<String> {
    let value = value.trim();
    let id = match value.find('<') {
        Some(start) => {
            let rest = &value[start + 1..];
            &rest[..rest.find('>')?]
        }
        None => value,
    };
    let id = id.trim();
    (!id.is_empty() && !id.contains(char::is_whitespace)).then(|| id.to_string())
}

/// The identifier in a List-Id value: `Weekly news <news.example.com>` names
/// the list `news.example.com`. Older lists sometimes send the bare
/// identifier. RFC 2919 limits it to 255 characters.
pub fn list_id(raw: &str) -> Option<String> {
    let id = match (raw.rfind('<'), raw.rfind('>')) {
        (Some(start), Some(end)) if start < end => &raw[start + 1..end],
        _ => raw,
    };
    let id = id.trim();
    (!id.is_empty() && id.len() <= 255 && !id.contains(char::is_whitespace))
        .then(|| id.to_ascii_lowercase())
}

/// The address a List-Post value names (RFC 2369 section 3.4). None for a
/// list that takes no mail, or takes it on a website only. The value is URLs
/// in angle brackets with commas between them, and what stands before or
/// after those means nothing (section 2).
pub fn list_post(raw: &str) -> Option<String> {
    let mut rest = raw;
    loop {
        let (url, after) = past_comments(rest).strip_prefix('<')?.split_once('>')?;
        let mailbox = crate::mailto::parse(url).and_then(|message| message.to.into_iter().next());
        if let Some(mailbox) = mailbox {
            return Some(mailbox.email);
        }
        rest = past_comments(after).strip_prefix(',')?;
    }
}

/// `text` from the first letter that isn't blank space or in a comment, which
/// stands in parentheses and can hold others (RFC 5322 section 3.2.2).
fn past_comments(text: &str) -> &str {
    let mut depth = 0_usize;
    let mut letters = text.char_indices();
    while let Some((at, letter)) = letters.next() {
        match letter {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            '\\' if depth > 0 => {
                letters.next();
            }
            _ if depth > 0 || letter.is_whitespace() => {}
            _ => return &text[at..],
        }
    }
    ""
}

/// Parse a full raw RFC 5322 message.
/// The message with its Date header set to `date`. A message that goes out
/// later than it was written says when it went: recipients sort mail by it.
pub fn with_date(raw: &[u8], date: &str) -> Vec<u8> {
    // The header block ends at the first empty line.
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 2)
        .or_else(|| {
            raw.windows(2)
                .position(|window| window == b"\n\n")
                .map(|at| at + 1)
        })
        .unwrap_or(raw.len());
    let (head, rest) = raw.split_at(end);
    let line = format!("Date: {date}\r\n");
    let mut out = Vec::with_capacity(raw.len() + line.len());
    let mut replaced = false;
    let mut skipping = false;
    for header in head.split_inclusive(|byte| *byte == b'\n') {
        // A folded header continues on lines that start with blank space.
        let continuation = matches!(header.first(), Some(b' ' | b'\t'));
        if skipping && continuation {
            continue;
        }
        skipping = false;
        if !continuation && header.len() >= 5 && header[..5].eq_ignore_ascii_case(b"date:") {
            if !replaced {
                out.extend_from_slice(line.as_bytes());
                replaced = true;
            }
            skipping = true;
            continue;
        }
        out.extend_from_slice(header);
    }
    if !replaced {
        out.splice(0..0, line.bytes());
    }
    out.extend_from_slice(rest);
    out
}

/// A short stand-in for a message: its own headers, as encoded, and the
/// start of its text, without attachments. Other devices show it while the
/// message itself waits in storage.
pub fn preview(raw: &[u8], text: &str) -> Vec<u8> {
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 2)
        .or_else(|| {
            raw.windows(2)
                .position(|window| window == b"\n\n")
                .map(|at| at + 1)
        })
        .unwrap_or(raw.len());
    let mut out = Vec::with_capacity(end + text.len() + 64);
    let mut content = false;
    for header in raw[..end].split_inclusive(|byte| *byte == b'\n') {
        if !matches!(header.first(), Some(b' ' | b'\t')) {
            content = header.len() >= 8 && header[..8].eq_ignore_ascii_case(b"content-");
        }
        if !content {
            out.extend_from_slice(header);
        }
    }
    out.extend_from_slice(b"Content-Type: text/plain; charset=utf-8\r\n");
    out.extend_from_slice(b"Content-Transfer-Encoding: 8bit\r\n\r\n");
    out.extend_from_slice(text.as_bytes());
    out
}

/// The text of `message`'s first text body, with a format=flowed part's
/// paragraphs each back on one line (RFC 3676). A message without a plain
/// part reads as its HTML, converted as every HTML body is.
pub(crate) fn first_body_text(message: &mail_parser::Message<'_>) -> Option<String> {
    let part = message.text_part(0)?;
    match &part.body {
        mail_parser::PartType::Text(text) => Some(
            flowed::Format::of(part.content_type())
                .read(text)
                .into_owned(),
        ),
        mail_parser::PartType::Html(html) => Some(html_to_text(html)),
        _ => None,
    }
}

/// The sanitized HTML of `message`'s first body, None when that is plain text.
/// The parser would turn the text into HTML, and the message would then no
/// longer show as the plain text it is.
fn first_body_html(message: &mail_parser::Message<'_>) -> Option<String> {
    match &message.html_part(0)?.body {
        mail_parser::PartType::Html(html) => Some(sanitize_html(html)),
        _ => None,
    }
}

pub fn parse_message(raw: &[u8]) -> Result<ParsedBody> {
    let read = text_encoding::parsed(raw, Reading::AsNamed, ReadPart::Whole, parsed_body)
        .ok_or_else(|| CoreError::Mime("unparseable message".into()))?;
    let mut parsed = read.value;
    parsed.headers.reread = read.header_reread;
    if read.repair_differs {
        parsed.repaired =
            text_encoding::parsed(raw, Reading::Repaired, ReadPart::Whole, parsed_body)
                .map(|read| read.value)
                .filter(|repaired| !repaired.reads_as(&parsed))
                .map(Box::new);
    }
    Ok(parsed)
}

fn parsed_body(msg: &mail_parser::Message<'_>) -> ParsedBody {
    let headers = parse_headers(msg);

    let text = first_body_text(msg);
    let html = first_body_html(msg);
    // The messages it carries show below its own text (#455, #257).
    let shown = embedded::shown_in(msg, 0);
    let written = (!shown.is_empty()).then(|| WrittenBody {
        text: text.clone(),
        html: html.clone(),
    });
    let (text, html) = with_messages(text, html, &shown);

    let snippet = make_body_snippet(text.as_deref(), html.as_deref());

    let mut attachments = Vec::new();
    let mut calendars = Calendars::default();
    collect_attachments(msg, "", 0, &mut attachments, Some(&mut calendars));
    let disposition_report = returned_receipt(msg, &headers);
    // Invites are often an *alternative* body part rather than an attachment.
    for part in msg.text_bodies() {
        let is_cal = part.content_type().is_some_and(|ct| {
            ct.subtype()
                .is_some_and(|s| s.eq_ignore_ascii_case("calendar"))
        });
        if is_cal {
            calendars.add(
                CalendarPart::Declared,
                String::from_utf8_lossy(part.contents()).into_owned(),
            );
        }
    }

    ParsedBody {
        headers,
        text,
        html,
        written,
        snippet,
        attachments,
        calendar_parts: calendars.into_vec(),
        disposition_report,
        repaired: None,
    }
}

/// The files of a whole message as [`parse_message`] lists them, without
/// reading its text. Sending stores these for the message it sent.
pub(crate) fn attachments_of(raw: &[u8]) -> Result<Vec<ParsedAttachment>> {
    text_encoding::parsed(raw, Reading::AsNamed, ReadPart::Whole, |msg| {
        let mut attachments = Vec::new();
        collect_attachments(msg, "", 0, &mut attachments, None);
        attachments
    })
    .map(|read| read.value)
    .ok_or_else(|| CoreError::Mime("unparseable message".into()))
}

/// The files of `message`, each by its index among the message's
/// attachments after `prefix`, the ids of the messages it is inside of: part
/// `2.0` is the first file of the message that is the third. A message the
/// body shows lists its files with the message's own, as Thunderbird lists
/// them (#455, #257). The calendars of the message itself join `calendars`;
/// one inside a message it carries is that message's, not an invitation.
fn collect_attachments(
    message: &mail_parser::Message,
    prefix: &str,
    depth: usize,
    attachments: &mut Vec<ParsedAttachment>,
    mut calendars: Option<&mut Calendars>,
) {
    for (i, part) in message.attachments().enumerate() {
        let part_id = format!("{prefix}{i}");
        let media_type = embedded::part_media_type(part);
        let filename = parameters::attachment_name(message, part);
        if let Some(calendars) = calendars.as_deref_mut()
            && let Some(calendar) = calendar_part(&media_type, filename.as_deref())
            && calendar.reads(part.contents().len() as u64)
        {
            calendars.add(
                calendar,
                String::from_utf8_lossy(part.contents()).into_owned(),
            );
        }
        let mime_type = (!media_type.is_empty()).then_some(media_type);
        let content_id = part.content_id().map(|s| s.to_string());
        let is_inline = part_is_inline(embedded::disposition(part), content_id.is_some());
        let inner = part.message();
        // A message without a name of its own is named by its subject.
        let filename = filename.or_else(|| {
            inner.and_then(|inner| message_file_name(inner.subject().unwrap_or_default()))
        });
        let shown = inner.filter(|_| {
            depth < embedded::MAX_DEPTH && is_message_type(mime_type.as_deref().unwrap_or_default())
        });
        attachments.push(ParsedAttachment {
            part_id: part_id.clone(),
            filename,
            mime_type,
            size: part.contents().len() as i64,
            is_inline,
            content_id,
            inside_message: depth > 0,
        });
        if let Some(inner) = shown {
            collect_attachments(inner, &format!("{part_id}."), depth + 1, attachments, None);
        }
    }
}

/// The read receipt a message is, when it's a multipart/report (RFC 6522)
/// carrying a disposition report. One forwarded inside another message
/// isn't the message itself, and isn't one.
fn returned_receipt(
    msg: &mail_parser::Message,
    headers: &ParsedHeaders,
) -> Option<DispositionReport> {
    let content_type = msg.content_type()?;
    if !content_type.ctype().eq_ignore_ascii_case("multipart")
        || !content_type
            .subtype()
            .is_some_and(|subtype| subtype.eq_ignore_ascii_case("report"))
    {
        return None;
    }
    let report = msg.attachments().find(|part| {
        part.content_type().is_some_and(|ct| {
            ct.ctype().eq_ignore_ascii_case("message")
                && ct.subtype().is_some_and(|subtype| {
                    is_disposition_report_part(&format!("message/{subtype}"))
                })
        })
    })?;
    let in_reply_to = msg
        .in_reply_to()
        .as_text_list()
        .and_then(|ids| ids.first().map(|id| id.to_string()));
    disposition_report(
        report.contents(),
        in_reply_to.as_deref(),
        headers.from.as_ref(),
        headers.date_ms,
    )
}

/// Every header field in `raw`, a header block or a whole message, by name
/// and value: text as decoded, any other value as written, unfolded. For
/// rules on any header (#238), which test the fields `tested`.
pub fn header_fields(raw: &[u8], tested: &[String]) -> Vec<(String, String)> {
    text_encoding::parsed(raw, Reading::AsNamed, ReadPart::Tested(tested), |message| {
        let raw = message.raw_message();
        let headers = message.headers().iter();
        headers.map(|header| header_field(raw, header)).collect()
    })
    .map(|read| read.value)
    .unwrap_or_default()
}

fn header_field(raw: &[u8], header: &mail_parser::Header<'_>) -> (String, String) {
    let value = match header.value() {
        mail_parser::HeaderValue::Text(text) => text.to_string(),
        mail_parser::HeaderValue::TextList(list) => list.join(", "),
        _ => {
            let (start, end) = (header.offset_start() as usize, header.offset_end() as usize);
            let written = raw.get(start..end.max(start)).unwrap_or_default();
            String::from_utf8_lossy(written).into_owned()
        }
    };
    // Unfolded, as a header of no known kind keeps its line breaks.
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    (header.name().to_owned(), value)
}

/// Parse only headers (from a HEADER.FIELDS fetch).
pub fn parse_header_block(raw: &[u8]) -> Result<ParsedHeaders> {
    parse_header_block_with(raw, None)
}

/// [`parse_header_block`] of a message whose text is in `encoding`, as far as
/// that's known: a sender or a subject that names no encoding is in the same.
pub(crate) fn parse_header_block_with(
    raw: &[u8],
    encoding: Option<&TextEncoding>,
) -> Result<ParsedHeaders> {
    read_header_block(raw, encoding, Reading::AsNamed)
}

/// [`parse_header_block_with`] as a repair of the text encoding reads it.
pub(crate) fn repaired_header_block(
    raw: &[u8],
    encoding: Option<&TextEncoding>,
) -> Result<ParsedHeaders> {
    read_header_block(raw, encoding, Reading::Repaired)
}

fn read_header_block(
    raw: &[u8],
    encoding: Option<&TextEncoding>,
    reading: Reading,
) -> Result<ParsedHeaders> {
    let read = text_encoding::parsed(raw, reading, ReadPart::Header(encoding), parse_headers)
        .ok_or_else(|| CoreError::Mime("unparseable headers".into()))?;
    let mut headers = read.value;
    headers.reread = read.header_reread;
    headers.repair_differs = read.repair_differs;
    Ok(headers)
}

/// Extract one attachment's bytes from a raw message by its part id: its
/// index among the message's attachments, after those of the messages it is
/// inside of, as [`parse_message`] numbers them.
pub fn extract_attachment(raw: &[u8], part_id: &str) -> Result<(Vec<u8>, Option<String>)> {
    text_encoding::parsed(raw, Reading::AsNamed, ReadPart::Whole, |msg| {
        attachment_in(msg, part_id)
    })
    .ok_or_else(|| CoreError::Mime("unparseable message".into()))?
    .value
}

fn attachment_in<'a>(
    mut message: &'a mail_parser::Message<'a>,
    part_id: &str,
) -> Result<(Vec<u8>, Option<String>)> {
    let mut indexes = part_id.split('.').peekable();
    while let Some(index) = indexes.next() {
        let index: usize = index
            .parse()
            .map_err(|_| CoreError::Mime("bad part id".into()))?;
        let part = message
            .attachments()
            .nth(index)
            .ok_or_else(|| CoreError::NotFound("attachment".into()))?;
        if indexes.peek().is_none() {
            return Ok((
                part.contents().to_vec(),
                parameters::attachment_name(message, part),
            ));
        }
        message = part
            .message()
            .ok_or_else(|| CoreError::NotFound("attachment".into()))?;
    }
    Err(CoreError::Mime("bad part id".into()))
}

/// Whether an attachment of `media_type` named `filename` holds files that
/// list in its place once it's read (#257): a winmail.dat, or an Outlook
/// message, which lists as the message it holds and that message's files.
pub fn holds_files(media_type: Option<&str>, filename: Option<&str>) -> bool {
    tnef::is_tnef(media_type, filename) || msg::is_msg(media_type, filename)
}

/// An Outlook message file read as the message it holds (#257).
pub(crate) struct MessageFile {
    /// The Internet message it stands for.
    pub eml: Vec<u8>,
    /// What the body of the mail it came with shows of it, below its own
    /// text, as it shows a message forwarded inside it.
    pub shown: EmbeddedMessage,
    /// The message's files, as [`parse_message`] lists those of a message
    /// the body shows, each by its part id in `eml`.
    pub files: Vec<ParsedAttachment>,
}

/// Outlook message file `bytes` read as the message it holds, or None when
/// it isn't one.
pub(crate) fn message_file(bytes: &[u8]) -> Option<MessageFile> {
    let eml = msg::to_eml(bytes)?;
    let (shown, files) = {
        let message = mail_parser::MessageParser::default().parse(&eml)?;
        let mut files = Vec::new();
        collect_attachments(&message, "", 1, &mut files, None);
        (EmbeddedMessage::of(&message, 0), files)
    };
    Some(MessageFile { eml, shown, files })
}

pub struct OutgoingAttachment {
    pub filename: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

pub struct OutgoingMessage<'a> {
    pub from: Address,
    /// Reply-To from the sender identity, when it differs from `from`.
    pub reply_to: Option<Address>,
    pub to: &'a [Address],
    pub cc: &'a [Address],
    pub bcc: &'a [Address],
    pub subject: &'a str,
    pub body_text: &'a str,
    /// Rich body. Embedded `data:` images are converted to inline CID parts.
    pub body_html: Option<&'a str>,
    /// Message-ID of the message being replied to.
    pub in_reply_to: Option<&'a str>,
    /// Full reference chain (oldest first), including in_reply_to last.
    pub references: &'a [String],
    /// Stable RFC 5322 Message-ID for retries/draft revisions. When absent a
    /// fresh id is generated and returned by [`build_message`].
    pub message_id: Option<&'a str>,
    pub message_id_domain: &'a str,
    pub attachments: Vec<OutgoingAttachment>,
    /// Who the message asks to send a read receipt to
    /// (Disposition-Notification-To, RFC 8098), if anyone.
    pub receipt_to: &'a [Address],
    pub importance: Importance,
}

/// An image extracted from the HTML body, to be sent as an inline CID part.
struct InlineImage {
    mime_type: String,
    cid: String,
    filename: String,
    bytes: Vec<u8>,
}

/// The media type of an embedded image, lowercased, when it's a plain
/// `image/<subtype>` that can go in a part's header as it is.
/// `type/subtype`, or `type` alone when no subtype is named, in lower case,
/// when each is an RFC 2045 token. Anything else isn't a media type, so
/// quotes, spaces and angle brackets are never stored as one.
pub(crate) fn media_type(ty: &str, subtype: Option<&str>) -> Option<String> {
    // RFC 2045 section 5.1: any character but spaces, controls and
    // `()<>@,;:\"/[]?=`, with RFC 6838's limit of 127 characters.
    let token = |value: &str| {
        (1..=127).contains(&value.len())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&byte))
    };
    if !token(ty) || subtype.is_some_and(|subtype| !token(subtype)) {
        return None;
    }
    let mut value = match subtype {
        Some(subtype) => format!("{ty}/{subtype}"),
        None => ty.to_owned(),
    };
    value.make_ascii_lowercase();
    Some(value)
}

/// An image media type in lower case, when `value` is one written only with
/// letters, digits, `.`, `+` and `-`, which can go into markup as it is.
pub(crate) fn image_media_type(value: &str) -> Option<String> {
    let value = value.split(';').next()?.trim().to_ascii_lowercase();
    let subtype = value.strip_prefix("image/")?;
    let valid = (1..=64).contains(&subtype.len())
        && subtype
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'));
    valid.then_some(value)
}

/// A file name for the `index`th image of a message, for mail programs that
/// list inline images or save them.
fn inline_image_filename(index: usize, mime_type: &str) -> String {
    let subtype = mime_type.strip_prefix("image/").unwrap_or_default();
    let extension = match subtype {
        "jpeg" | "pjpeg" => "jpg",
        "svg+xml" => "svg",
        "x-icon" | "vnd.microsoft.icon" => "ico",
        other if !other.is_empty() && other.bytes().all(|byte| byte.is_ascii_alphanumeric()) => {
            other
        }
        _ => "img",
    };
    format!("image{index}.{extension}")
}

/// How much of an HTML body its embedded `data:` images take.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EmbeddedImages {
    /// The bytes of the `data:` addresses in the HTML.
    pub(crate) source_bytes: usize,
    /// The size of the images they hold, once decoded.
    pub(crate) image_bytes: usize,
}

/// The `src="data:image/...;base64,..."` images of `html`: where each one's
/// address is, its media type and its base64 data, not decoded.
fn data_uri_images(html: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str, &str)> {
    const SRC: &str = "src=\"";
    let mut offset = 0;
    std::iter::from_fn(move || {
        loop {
            let start = offset + html[offset..].find("src=\"data:image/")? + SRC.len();
            let uri = start..start + html[start..].find('"')?;
            offset = uri.end + 1;
            let address = &html[uri.start + "data:".len()..uri.end];
            if let Some((media_type, data)) = address.split_once(";base64,") {
                return Some((uri, media_type, data));
            }
        }
    })
}

/// The `data:` images of `html` that [`build_message`] sends as parts of their
/// own, numbered as they go out: where each one's address is, its file name,
/// its media type and its bytes.
fn images_to_send(
    html: &str,
) -> impl Iterator<Item = (std::ops::Range<usize>, String, String, Vec<u8>)> {
    use base64::Engine;

    data_uri_images(html)
        .filter_map(|(uri, media_type, data)| {
            let mime_type = image_media_type(media_type)?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .ok()?;
            Some((uri, mime_type, bytes))
        })
        .enumerate()
        .map(|(index, (uri, mime_type, bytes))| {
            let filename = inline_image_filename(index + 1, &mime_type);
            (uri, filename, mime_type, bytes)
        })
}

/// Measures the `data:` images of `html` without decoding them.
pub(crate) fn embedded_images(html: &str) -> EmbeddedImages {
    let mut found = EmbeddedImages::default();
    for (uri, _, data) in data_uri_images(html) {
        found.source_bytes = found.source_bytes.saturating_add(uri.len());
        found.image_bytes = found.image_bytes.saturating_add(data.trim().len() / 4 * 3);
    }
    found
}

/// Which of a sent message's own parts, `parts` by file name, the images in
/// `html`, its local copy, are: that keeps them as `data:` addresses. With
/// `mark`, each image's `src` then names its part
/// ([`IMAGE_ATTACHMENT_ATTRIBUTE`]).
pub(crate) fn sent_images_shown(
    html: &mut String,
    parts: &std::collections::HashMap<String, i64>,
    mark: bool,
) -> std::collections::HashSet<i64> {
    // Where each image's `src` ends, and the part it is.
    let images = images_to_send(html)
        .filter_map(|(uri, filename, ..)| Some((uri.end + 1, *parts.get(&filename)?)))
        .collect::<Vec<_>>();
    if mark && !images.is_empty() {
        let marks = images
            .iter()
            .map(|(_, id)| format!(" {IMAGE_ATTACHMENT_ATTRIBUTE}=\"{id}\""))
            .collect::<Vec<_>>();
        let marks_len = marks.iter().map(String::len).sum::<usize>();
        let mut marked = String::with_capacity(html.len() + marks_len);
        let mut copied = 0;
        for ((src_end, _), mark) in images.iter().zip(&marks) {
            marked.push_str(&html[copied..*src_end]);
            marked.push_str(mark);
            copied = *src_end;
        }
        marked.push_str(&html[copied..]);
        *html = marked;
    }
    images.into_iter().map(|(_, id)| id).collect()
}

/// Replace `src="data:image/...;base64,..."` with `src="cid:..."` and return
/// the decoded images. Editors embed pasted screenshots as data URIs, but
/// many mail clients (Gmail included) strip those - CID parts survive. Each
/// Content-ID is unique and ends in `domain`, as RFC 2392 asks.
fn extract_data_uri_images<'h>(
    html: &'h str,
    domain: &str,
) -> (std::borrow::Cow<'h, str>, Vec<InlineImage>) {
    let mut out = String::new();
    let mut images = Vec::new();
    let mut copied = 0;
    for (uri, filename, mime_type, bytes) in images_to_send(html) {
        let cid = format!("img{}.{}@{domain}", images.len() + 1, rand_token());
        out.push_str(&html[copied..uri.start]);
        out.push_str("cid:");
        out.push_str(&cid);
        copied = uri.end;
        images.push(InlineImage {
            filename,
            mime_type,
            cid,
            bytes,
        });
    }
    if images.is_empty() {
        return (std::borrow::Cow::Borrowed(html), images);
    }
    out.push_str(&html[copied..]);
    (std::borrow::Cow::Owned(out), images)
}

/// The HTML part of a message with the images it shows: on their own, the
/// HTML, and with images a multipart/related holding the HTML first and then
/// each image as an inline part (RFC 2387), as mail programs expect.
fn html_with_images<'a>(
    html: std::borrow::Cow<'a, str>,
    images: Vec<InlineImage>,
) -> mail_builder::mime::MimePart<'a> {
    use mail_builder::headers::content_type::ContentType;
    use mail_builder::mime::{BodyPart, MimePart};

    let html = MimePart::new("text/html", BodyPart::Text(html));
    if images.is_empty() {
        return html;
    }
    let mut parts = Vec::with_capacity(images.len() + 1);
    parts.push(html);
    for image in images {
        parts.push(
            MimePart::new(
                ContentType::new(image.mime_type).attribute("name", image.filename.clone()),
                BodyPart::Binary(std::borrow::Cow::Owned(image.bytes)),
            )
            .header(
                "Content-Disposition",
                ContentType::new("inline").attribute("filename", image.filename),
            )
            .cid(image.cid),
        );
    }
    MimePart::new(
        ContentType::new("multipart/related").attribute("type", "text/html"),
        parts,
    )
}

struct MessageAttachment<'a> {
    filename: std::borrow::Cow<'a, str>,
    mime_type: std::borrow::Cow<'a, str>,
    bytes: std::borrow::Cow<'a, [u8]>,
}

/// The METHOD of an attachment marked as an iMIP calendar part (RFC 6047
/// §2.4): `text/calendar` with a `method` parameter. A calendar file the
/// user attached has none, and goes out as a plain attachment.
fn imip_method(mime_type: &str) -> Option<&str> {
    let mut parts = mime_type.split(';');
    if !parts.next()?.trim().eq_ignore_ascii_case("text/calendar") {
        return None;
    }
    parts
        .find_map(|parameter| {
            let (name, value) = parameter.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("method")
                .then(|| value.trim().trim_matches('"'))
        })
        .filter(|method| !method.is_empty())
}

/// The body of an iMIP message (RFC 6047 §2.4 and §4.2): the text, any HTML
/// and the calendar as alternatives of one another, so mail programs that
/// don't read calendars show the text. The calendar is attached again as
/// invite.ics for programs that only look at attachments, followed by any
/// other attachments.
fn imip_body<'a>(
    out: &'a OutgoingMessage<'_>,
    calendar: MessageAttachment<'a>,
    attachments: Vec<MessageAttachment<'a>>,
) -> mail_builder::mime::MimePart<'a> {
    use mail_builder::headers::content_type::ContentType;
    use mail_builder::mime::{BodyPart, MimePart};

    let method = imip_method(&calendar.mime_type)
        .unwrap_or_default()
        .to_ascii_uppercase();
    let mut alternatives = vec![plain_text_part(out.body_text)];
    if let Some(html) = out.body_html.filter(|html| !html.trim().is_empty()) {
        alternatives.push(MimePart::new("text/html", html));
    }
    alternatives.push(MimePart::new(
        ContentType::new("text/calendar")
            .attribute("method", method)
            .attribute("charset", "UTF-8"),
        String::from_utf8_lossy(&calendar.bytes).into_owned(),
    ));
    let mut parts = vec![MimePart::new("multipart/alternative", alternatives)];
    parts.push(
        MimePart::new(
            ContentType::new("application/ics").attribute("name", calendar.filename.clone()),
            BodyPart::Binary(calendar.bytes),
        )
        .attachment(calendar.filename),
    );
    parts.extend(attachments.into_iter().map(attachment_part));
    MimePart::new("multipart/mixed", parts)
}

/// The message's text as a text/plain part in format=flowed (RFC 3676), which
/// mail apps that read it show at any width, and the rest as lines that fit
/// 78 columns. It goes as it is, in 7bit or 8bit: section 4.2 asks not to
/// use quoted-printable only to keep the trailing spaces that say a line
/// goes on. Only a line SMTP can't carry makes it base64.
fn plain_text_part(text: &str) -> mail_builder::mime::MimePart<'static> {
    use mail_builder::headers::content_type::ContentType;
    use mail_builder::mime::MimePart;

    let flowed = flowed::encode(text);
    let encoding = flowed::transfer_encoding(&flowed);
    let body = match encoding {
        flowed::TransferEncoding::Base64 => base64_lines(flowed.as_bytes()),
        flowed::TransferEncoding::SevenBit | flowed::TransferEncoding::EightBit => flowed,
    };
    let content_type = ContentType::new("text/plain")
        .attribute("charset", "utf-8")
        .attribute("format", "flowed")
        .attribute("delsp", "no");
    MimePart::new(content_type, body).transfer_encoding(encoding.as_str())
}

/// `bytes` in base64, in lines of 76 characters.
pub(crate) fn base64_lines(bytes: &[u8]) -> String {
    let mut encoded = Vec::with_capacity(bytes.len() / 3 * 4 + bytes.len() / 57 * 2 + 4);
    mail_builder::encoders::Base64Encoder::new()
        .wrap_lines()
        .encode_to_writer(bytes, &mut encoded)
        .expect("writing to a Vec doesn't fail");
    String::from_utf8(encoded).expect("base64 is ASCII")
}

/// An attachment's part, as mail-builder writes those it adds itself.
fn attachment_part(attachment: MessageAttachment<'_>) -> mail_builder::mime::MimePart<'_> {
    use mail_builder::headers::content_type::ContentType;
    use mail_builder::mime::{BodyPart, MimePart};

    // A forwarded message goes in as it is: RFC 2046 lets a message/rfc822 body be only 7bit,
    // 8bit or binary, so mail apps show it as a message rather than a file.
    let message = is_message_type(&attachment.mime_type)
        .then(|| message_part(&attachment.bytes))
        .flatten();
    match message {
        Some((bytes, encoding)) => MimePart::new(
            ContentType::new(attachment.mime_type),
            BodyPart::Binary(bytes.into()),
        )
        .attachment(attachment.filename)
        .transfer_encoding(encoding),
        None => MimePart::new(
            ContentType::new(attachment.mime_type),
            BodyPart::Binary(attachment.bytes),
        )
        .attachment(attachment.filename),
    }
}

/// A forwarded message's bytes with its lines ending in CRLF, as mail carries them, and its
/// transfer encoding: 7bit when it's all ASCII, and 8bit otherwise. `None` leaves it to base64,
/// for a message with NUL bytes, carriage returns of their own, or lines longer than the 998
/// characters RFC 5322 allows, which only binary transport carries.
fn message_part(bytes: &[u8]) -> Option<(Vec<u8>, &'static str)> {
    let mut lines = Vec::with_capacity(bytes.len() + bytes.len() / 64);
    let mut eight_bit = false;
    let mut length = 0usize;
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        match byte {
            0 => return None,
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => {
                lines.extend_from_slice(b"\r\n");
                length = 0;
                index += 2;
                continue;
            }
            b'\r' => return None,
            b'\n' => {
                lines.extend_from_slice(b"\r\n");
                length = 0;
            }
            _ => {
                length += 1;
                if length > 998 {
                    return None;
                }
                eight_bit |= !byte.is_ascii();
                lines.push(byte);
            }
        }
        index += 1;
    }
    Some((lines, if eight_bit { "8bit" } else { "7bit" }))
}

/// `raw`, a whole message, without its Bcc field: a copy of mail sent from here keeps the
/// addresses it was blind copied to, which its recipients never saw, and which a forward
/// mustn't show either.
pub fn without_bcc(raw: &[u8]) -> Vec<u8> {
    let mut kept = Vec::with_capacity(raw.len());
    let mut rest = raw;
    let mut skipping = false;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(rest.len(), |at| at + 1);
        let (line, after) = rest.split_at(end);
        rest = after;
        // The header ends at its first empty line, and the body stays as it is.
        if line == b"\r\n" || line == b"\n" {
            kept.extend_from_slice(line);
            kept.extend_from_slice(rest);
            break;
        }
        let folded = line
            .first()
            .is_some_and(|byte| *byte == b' ' || *byte == b'\t');
        if !folded {
            skipping = line
                .get(..4)
                .is_some_and(|name| name.eq_ignore_ascii_case(b"bcc:"));
        }
        if !skipping {
            kept.extend_from_slice(line);
        }
    }
    kept
}

/// Build a raw RFC 5322 message. Returns (message_id, raw_bytes).
/// What a read receipt reports (RFC 8098 section 3).
pub struct ReadReceipt<'a> {
    /// The account the message reached: the receipt's From and its
    /// Final-Recipient.
    pub recipient: &'a Address,
    /// The Disposition-Notification-To addresses.
    pub to: &'a [Address],
    pub original_subject: &'a str,
    pub original_message_id: Option<&'a str>,
    /// The user agreed to this receipt, rather than Settings sending it on
    /// its own.
    pub user_agreed: bool,
    /// Reporting-UA's name part: the account's mail domain, which says no
    /// more about the device than the From address does.
    pub reporting_domain: &'a str,
}

/// `address` as a header of a message has it: without a name, the address
/// alone in angle brackets (RFC 5322 section 3.4), and not an empty name that
/// its readers would see.
fn header_address(address: &Address) -> mail_builder::headers::address::Address<'_> {
    let name = address.name.as_deref();
    mail_builder::headers::address::Address::new_address(
        name.filter(|name| !name.trim().is_empty()),
        address.email.as_str(),
    )
}

fn header_addresses(addresses: &[Address]) -> mail_builder::headers::address::Address<'_> {
    let addresses = addresses.iter().map(header_address).collect();
    mail_builder::headers::address::Address::new_list(addresses)
}

/// A read receipt: multipart/report with a sentence for people and the
/// message/disposition-notification part for programs. The message was
/// "displayed", which RFC 8098 is careful to say doesn't mean read or
/// understood. Returns its Message-ID and bytes.
pub fn build_read_receipt(receipt: &ReadReceipt) -> Result<(String, Vec<u8>)> {
    use mail_builder::headers::content_type::ContentType;
    use mail_builder::mime::{BodyPart, MimePart};
    check_addresses(std::iter::once(receipt.recipient).chain(receipt.to))?;
    let msg_id = new_message_id(receipt.reporting_domain)
        .trim_matches(['<', '>'])
        .to_owned();
    let original_id = receipt.original_message_id.and_then(plain_message_id);
    // Section 3: "manual-action" even when the user set the client to send
    // on its own; MDN-sent-manually only for one they agreed to.
    let sending_mode = if receipt.user_agreed {
        "MDN-sent-manually"
    } else {
        "MDN-sent-automatically"
    };
    // The report part must be 7bit; RFC 6533 carries an address that isn't
    // ASCII in message/global-disposition-notification instead.
    let ascii = receipt.recipient.email.is_ascii()
        && original_id.is_none_or(|id| id.is_ascii())
        && receipt.reporting_domain.is_ascii();
    let mut report = format!(
        "Reporting-UA: {}; Flectar Mail\r\nFinal-Recipient: {}; {}\r\n",
        receipt.reporting_domain,
        if ascii { "rfc822" } else { "utf-8" },
        receipt.recipient.email,
    );
    if let Some(id) = original_id {
        report.push_str(&format!("Original-Message-ID: <{id}>\r\n"));
    }
    report.push_str(&format!(
        "Disposition: manual-action/{sending_mode}; displayed\r\n"
    ));
    let text = format!(
        "This is a receipt for the message you sent to {} with the subject \"{}\". \
         It was displayed on the recipient's screen. That doesn't say it was \
         read or understood.\r\n",
        receipt.recipient.email, receipt.original_subject,
    );
    let report_part = MimePart::new(
        if ascii {
            "message/disposition-notification"
        } else {
            "message/global-disposition-notification"
        },
        BodyPart::Text(report.into()),
    );
    let report_part = if ascii {
        report_part.transfer_encoding("7bit")
    } else {
        report_part
    };
    let mut builder = mail_builder::MessageBuilder::new()
        .message_id(msg_id.clone())
        .from(header_address(receipt.recipient))
        .to(header_addresses(receipt.to))
        .subject(format!("Read: {}", header_text(receipt.original_subject)))
        .body(MimePart::new(
            ContentType::new("multipart/report")
                .attribute("report-type", "disposition-notification"),
            vec![
                MimePart::new("text/plain", BodyPart::Text(text.into())),
                report_part,
            ],
        ));
    if let Some(id) = original_id {
        builder = builder.in_reply_to(id).references(id);
    }
    if !receipt.user_agreed {
        // RFC 3834: other automatic responders shouldn't answer it.
        builder = builder.header(
            "Auto-Submitted",
            mail_builder::headers::raw::Raw::new("auto-replied"),
        );
    }
    let raw = builder
        .write_to_vec()
        .map_err(|error| CoreError::Mime(format!("building a read receipt: {error}")))?;
    Ok((format!("<{msg_id}>"), raw))
}

pub fn build_message(out: &OutgoingMessage) -> Result<(String, Vec<u8>)> {
    build_message_with_attachments(
        out,
        out.attachments.iter().map(|att| MessageAttachment {
            filename: std::borrow::Cow::Borrowed(att.filename.as_str()),
            mime_type: std::borrow::Cow::Borrowed(att.mime_type.as_str()),
            bytes: std::borrow::Cow::Borrowed(att.bytes.as_slice()),
        }),
    )
}

/// Build a message while transferring attachment buffers into the MIME builder.
/// Send paths should use this when the attachments will not be needed again.
pub fn build_message_owned(mut out: OutgoingMessage<'_>) -> Result<(String, Vec<u8>)> {
    let attachments = std::mem::take(&mut out.attachments);
    build_message_with_attachments(
        &out,
        attachments.into_iter().map(|att| MessageAttachment {
            filename: std::borrow::Cow::Owned(att.filename),
            mime_type: std::borrow::Cow::Owned(att.mime_type),
            bytes: std::borrow::Cow::Owned(att.bytes),
        }),
    )
}

fn build_message_with_attachments<'a>(
    out: &'a OutgoingMessage<'_>,
    attachments: impl IntoIterator<Item = MessageAttachment<'a>>,
) -> Result<(String, Vec<u8>)> {
    // A large binary part expands predictably under MIME base64. Reserve near
    // the final size so Vec growth does not leave substantial unused capacity
    // in the complete message held through protection and provider upload.
    const MIN_PREALLOCATED_BINARY_BYTES: usize = 1024 * 1024;
    const MAX_PREALLOCATED_MIME_BYTES: usize = 64 * 1024 * 1024;
    fn encoded_binary_len(bytes: usize) -> usize {
        let encoded = bytes.div_ceil(3).saturating_mul(4);
        encoded.saturating_add(encoded.div_ceil(76).saturating_mul(2))
    }
    let mut binary_output_bytes = 0usize;
    let mut other_source_bytes = out.body_text.len();
    let mut part_count = 0usize;
    let mut attachments: Vec<MessageAttachment<'a>> = attachments.into_iter().collect();
    let calendar = attachments
        .iter()
        .position(|attachment| imip_method(&attachment.mime_type).is_some())
        .map(|index| attachments.remove(index));
    check_addresses(
        std::iter::once(&out.from)
            .chain(&out.reply_to)
            .chain(out.to)
            .chain(out.cc)
            .chain(out.bcc)
            .chain(out.receipt_to),
    )?;
    let stable_id = out.message_id.and_then(plain_message_id);
    let msg_id = stable_id
        .map(|value| format!("<{value}>"))
        .unwrap_or_else(|| new_message_id(out.message_id_domain));

    let mut builder = mail_builder::MessageBuilder::new()
        .message_id(msg_id.trim_matches(['<', '>']))
        .header(
            SUBMISSION_ID_HEADER,
            mail_builder::headers::raw::Raw::new(msg_id.trim_matches(['<', '>'])),
        )
        .from(header_address(&out.from))
        .subject(header_text(out.subject).into_owned());
    builder.text_body = Some(plain_text_part(out.body_text));
    if let Some(reply_to) = &out.reply_to {
        builder = builder.reply_to(header_address(reply_to));
    }

    let mut html_body = None;
    if let Some(html) = out.body_html
        && !html.trim().is_empty()
        && calendar.is_none()
    {
        let (html, inline_images) = extract_data_uri_images(html, out.message_id_domain);
        other_source_bytes = other_source_bytes.saturating_add(html.len());
        for img in &inline_images {
            binary_output_bytes =
                binary_output_bytes.saturating_add(encoded_binary_len(img.bytes.len()));
            part_count += 1;
        }
        if inline_images.is_empty() {
            builder = builder.html_body(html);
        } else {
            html_body = Some(html_with_images(html, inline_images));
        }
    }

    if !out.to.is_empty() {
        builder = builder.to(header_addresses(out.to));
    } else if out.cc.is_empty() && !out.bcc.is_empty() {
        // Sent only to Bcc, the message says its recipients aren't shown
        // (RFC 5322 appendix A.1.3) rather than leave out the To field that
        // spam filters expect.
        builder = builder.header(
            "To",
            mail_builder::headers::raw::Raw::new("undisclosed-recipients:;"),
        );
    }
    if !out.cc.is_empty() {
        builder = builder.cc(header_addresses(out.cc));
    }
    if !out.bcc.is_empty() {
        builder = builder.bcc(header_addresses(out.bcc));
    }
    if !out.receipt_to.is_empty() {
        builder = builder.header(
            "Disposition-Notification-To",
            header_addresses(out.receipt_to),
        );
    }
    // Importance for Outlook, X-Priority for Thunderbird and webmail, which
    // read only that. Normal needs neither.
    let importance = match out.importance {
        Importance::High => Some(("High", "2 (High)")),
        Importance::Low => Some(("Low", "4 (Low)")),
        Importance::Normal => None,
    };
    if let Some((importance, priority)) = importance {
        builder = builder
            .header(
                "Importance",
                mail_builder::headers::raw::Raw::new(importance),
            )
            .header("X-Priority", mail_builder::headers::raw::Raw::new(priority));
    }
    for att in &attachments {
        if att
            .mime_type
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("text/"))
        {
            other_source_bytes = other_source_bytes.saturating_add(att.bytes.len());
        } else {
            binary_output_bytes =
                binary_output_bytes.saturating_add(encoded_binary_len(att.bytes.len()));
        }
        part_count += 1;
    }
    if let Some(calendar) = calendar {
        // The calendar goes out twice: inline and as invite.ics.
        other_source_bytes = other_source_bytes
            .saturating_add(out.body_html.map_or(0, str::len))
            .saturating_add(calendar.bytes.len().saturating_mul(2));
        part_count += 3;
        builder = builder.body(imip_body(out, calendar, attachments));
    } else if let Some(html) = html_body {
        // The text, and the HTML with its images, as alternatives of one
        // another, followed by any attachments.
        use mail_builder::mime::MimePart;
        let alternative = MimePart::new(
            "multipart/alternative",
            vec![plain_text_part(out.body_text), html],
        );
        builder = builder.body(if attachments.is_empty() {
            alternative
        } else {
            let mut parts = Vec::with_capacity(attachments.len() + 1);
            parts.push(alternative);
            parts.extend(attachments.into_iter().map(attachment_part));
            MimePart::new("multipart/mixed", parts)
        });
    } else if !attachments.is_empty() {
        builder
            .attachments
            .get_or_insert_with(Vec::new)
            .extend(attachments.into_iter().map(attachment_part));
    }
    if let Some(irt) = out.in_reply_to.and_then(plain_message_id) {
        builder = builder.in_reply_to(irt);
    }
    let references: Vec<&str> = out
        .references
        .iter()
        .filter_map(|reference| plain_message_id(reference))
        .collect();
    if !references.is_empty() {
        builder = builder.references(mail_builder::headers::message_id::MessageId::new_list(
            references.into_iter(),
        ));
    }

    // Quoted-printable and UTF-8 text may expand during serialization.
    let reserve = binary_output_bytes
        .saturating_add(other_source_bytes.saturating_mul(4))
        .saturating_add(64 * 1024)
        .saturating_add(part_count.saturating_mul(1024));
    let raw = if binary_output_bytes >= MIN_PREALLOCATED_BINARY_BYTES
        && other_source_bytes <= binary_output_bytes / 64
        && reserve <= MAX_PREALLOCATED_MIME_BYTES
    {
        let mut raw = Vec::with_capacity(reserve);
        builder
            .write_to(&mut raw)
            .map_err(|e| CoreError::Mime(e.to_string()))?;
        raw
    } else {
        builder
            .write_to_vec()
            .map_err(|e| CoreError::Mime(e.to_string()))?
    };
    Ok((msg_id, raw))
}

/// `value` on one line, for a header such as Subject. A subject copied from
/// received mail can carry encoded line breaks, and mail-builder writes a
/// short ASCII value as it is, so a line break would start a header of the
/// sender's choosing.
pub fn header_text(value: &str) -> std::borrow::Cow<'_, str> {
    let breaks =
        |character: char| character.is_control() || matches!(character, '\u{2028}' | '\u{2029}');
    if value.chars().any(breaks) {
        std::borrow::Cow::Owned(
            value
                .chars()
                .map(|character| if breaks(character) { ' ' } else { character })
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(value)
    }
}

/// A Message-ID without its angle brackets, when it can go into a header as
/// it is: one taken from received mail can hold line breaks.
fn plain_message_id(value: &str) -> Option<&str> {
    let value = value.trim().trim_matches(['<', '>']);
    (!value.is_empty()
        && !value.chars().any(|character| {
            character.is_control() || character.is_whitespace() || matches!(character, '<' | '>')
        }))
    .then_some(value)
}

/// Whether `email` can go between `<` and `>` as it is. A control character
/// would end the header line, and one of RFC 5322's specials or a space would
/// end the address or start something else, except in a quoted local part
/// or in the brackets of a domain that is an IP address. Dots may stand
/// anywhere, as real addresses have two in a row. Some addresses come straight
/// from received mail, such as where a read receipt goes.
pub(crate) fn plain_address(email: &str) -> bool {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return false;
    };
    let quoted = local
        .strip_prefix('"')
        .and_then(|local| local.strip_suffix('"'));
    let literal = domain
        .strip_prefix('[')
        .and_then(|domain| domain.strip_suffix(']'));
    !email.chars().any(char::is_control)
        && quoted.map_or_else(|| plain_atoms(local), plain_quoted)
        && literal.map_or_else(
            || plain_atoms(domain),
            |literal| plain_atoms(&literal.replace(':', "")),
        )
}

/// Whether `part` of an address has only characters that need no quotation
/// marks (RFC 5322 section 3.2.3), or dots.
fn plain_atoms(part: &str) -> bool {
    !part.is_empty()
        && !part.chars().any(|character| {
            character.is_whitespace()
                || matches!(
                    character,
                    '<' | '>' | ',' | ';' | '"' | '(' | ')' | '[' | ']' | ':' | '\\' | '@'
                )
        })
}

/// Whether `inner` can stand between quotation marks as it is: one in it
/// needs a backslash before it, and a backslash a character after it (RFC
/// 5321 section 4.1.2). Angle brackets and parentheses can't, with a backslash
/// or without: signs that some programs read as the end of the address.
fn plain_quoted(inner: &str) -> bool {
    if inner.is_empty() || inner.contains(['<', '>', '(', ')']) {
        return false;
    }
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => return false,
            '\\' if characters.next().is_none() => return false,
            _ => {}
        }
    }
    true
}

/// Fails unless every address can go into the message's headers as it is.
pub fn check_addresses<'a>(addresses: impl IntoIterator<Item = &'a Address>) -> Result<()> {
    match addresses
        .into_iter()
        .find(|address| !plain_address(&address.email))
    {
        // The sender of a message that isn't sent reads this.
        Some(address) => Err(CoreError::Other(format!(
            "{} is not an address a message can go to",
            address.email.replace(char::is_control, " ")
        ))),
        None => Ok(()),
    }
}

/// A new Message-ID for `domain`, in angle brackets. Its left part is random:
/// one made from the time would tell every recipient when the message was
/// written, which a scheduled message is often meant not to.
fn new_message_id(domain: &str) -> String {
    use rand::Rng;
    let mut rng = rand::rng();
    let token: String = (0..26)
        .map(|_| char::from_digit(rng.random_range(0..36), 36).unwrap_or('0'))
        .collect();
    format!("<{token}@{domain}>")
}

pub(crate) fn rand_token() -> String {
    use rand::Rng;
    let mut rng = rand::rng();
    (0..10)
        .map(|_| {
            let c: u8 = rng.random_range(0..36);
            if c < 10 {
                (b'0' + c) as char
            } else {
                (b'a' + c - 10) as char
            }
        })
        .collect()
}

/// Quote a message body for reply/forward.
pub fn quote_body(original_text: &str, from: &Address, date_ms: i64) -> String {
    let when = chrono::DateTime::from_timestamp_millis(date_ms)
        .map(|d| d.format("%a, %b %-d, %Y at %-I:%M %p").to_string())
        .unwrap_or_default();
    let who = from.name.as_deref().unwrap_or(&from.email);
    let prefix = format!("\n\nOn {when}, {who} <{}> wrote:\n", from.email);
    let quoted_len = original_text.lines().fold(0usize, |bytes, line| {
        bytes.saturating_add(line.len()).saturating_add(3)
    });
    let mut quoted = String::with_capacity(prefix.len().saturating_add(quoted_len));
    quoted.push_str(&prefix);
    for line in original_text.lines() {
        quoted.push_str("> ");
        quoted.push_str(line);
        quoted.push('\n');
    }
    quoted
}

/// A subject's base subject as RFC 5256 section 2.1 defines it, in lower
/// case.
///
/// Re:, Fwd: and Fw: prefixes go, and so do a "(fwd)" ending and a
/// "[Fwd: ...]" wrapper. The prefixes mail apps write in other languages,
/// such as AW: and WG: in German, go too. A prefix may have a counter or tag
/// before its colon, as in Re[2]:, and a full-width colon, as in 回复：.
/// Leading tags in brackets go as well, before the prefixes or after them,
/// unless nothing would be left. Runs of whitespace become single spaces.
///
/// The pass reads each character a bounded number of times, however many
/// tags a subject has.
pub(crate) fn base_subject(subject: &str) -> String {
    base_subject_as_written(subject).to_lowercase()
}

/// What a message is about, to title something made from it, such as an
/// event: its base subject as `base_subject` finds it, in the subject's own
/// letters. "RE: [EXT] Lunch on Friday" is "Lunch on Friday".
pub fn subject_without_markers(subject: &str) -> String {
    base_subject_as_written(subject)
}

fn base_subject_as_written(subject: &str) -> String {
    let spaced = subject.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut base = spaced.as_str();
    loop {
        base = base.trim_end();
        while let Some(rest) = strip_suffix_ignore_case(base, "(fwd)") {
            base = rest.trim_end();
        }
        loop {
            base = base.trim_start();
            let mut untagged = base;
            let mut last_tag = None;
            while let Some(rest) = strip_tag(untagged) {
                last_tag = Some(untagged);
                untagged = rest;
            }
            if let Some(rest) = strip_reply_prefix(untagged) {
                // The prefix goes with the tags before it.
                base = rest;
                continue;
            }
            // Without a prefix after them the tags go too, but the last stays
            // when nothing follows it, as it is the subject then.
            base = match last_tag {
                Some(tag) if untagged.is_empty() => tag,
                _ => untagged,
            };
            break;
        }
        // A whole "[Fwd: ...]", then the same steps again inside it.
        match strip_prefix_ignore_case(base, "[fwd:").and_then(|inner| inner.strip_suffix(']')) {
            Some(inner) => base = inner,
            None => break,
        }
    }
    base.to_owned()
}

/// What a subject is about, to tell whether a reply kept to the topic of the
/// message it answers: its base subject without tags in brackets anywhere,
/// without labels at its start and without whitespace. A subject that didn't
/// decode, with a replacement character in it, tells no topic.
///
/// A label is a word and a colon, such as the Created: and Updated: of
/// issue trackers or a reply prefix this module doesn't know. Tags go
/// wherever they are, as lists and mail filters add them at the end too, and
/// whitespace goes as clients fold long subjects differently. So the topic
/// changes only when the words of the subject do.
pub(crate) fn subject_topic(subject: &str) -> String {
    if subject.contains(char::REPLACEMENT_CHARACTER) {
        return String::new();
    }
    let untagged = without_tags(&base_subject(subject));
    let mut topic = untagged.trim_start();
    while let Some(rest) = strip_label(topic) {
        topic = rest.trim_start();
    }
    topic.chars().filter(|c| !c.is_whitespace()).collect()
}

/// `text` without its tags in brackets, inner ones first. A bracket without
/// its pair stays.
fn without_tags(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut opened = Vec::new();
    for c in text.chars() {
        match (c, opened.last()) {
            ('[', _) => {
                opened.push(kept.len());
                kept.push(c);
            }
            (']', Some(&start)) => {
                opened.pop();
                kept.truncate(start);
            }
            _ => kept.push(c),
        }
    }
    kept
}

/// What follows a label at the start: a word of anything but whitespace,
/// brackets and colons, then a colon, unless two slashes follow the colon as
/// in a link.
fn strip_label(text: &str) -> Option<&str> {
    let end = text.find(|c: char| {
        c.is_whitespace() || matches!(c, '[' | ']') || PREFIX_COLONS.contains(&c)
    })?;
    let rest = text[end..].trim_start().strip_prefix(PREFIX_COLONS)?;
    (end > 0 && !rest.starts_with("//")).then_some(rest)
}

/// The HTML a message has of its own: not empty, and not its text in a `<pre>`,
/// which is how the Gmail sync stores a message that has only text, so that it
/// shows as plain-text mail from other accounts does.
pub fn own_html<'a>(html: Option<&'a str>, text: Option<&str>) -> Option<&'a str> {
    html.filter(|value| !value.trim().is_empty())
        .filter(|value| !text.is_some_and(|text| is_text_in_pre(value, text)))
}

/// Whether `html` is `text` in a bare `<pre>`, escaped as the Gmail sync
/// escapes it.
fn is_text_in_pre(html: &str, text: &str) -> bool {
    html.strip_prefix("<pre>")
        .and_then(|html| html.strip_suffix("</pre>"))
        .is_some_and(|inner| {
            inner.len() >= text.len()
                && inner
                    == text
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
        })
}

/// The HTML of a kept body that was read from a whole message, without the one
/// the parser made of a message's plain text, which was kept with it up to
/// 0.1.0-beta.2.
pub(crate) fn without_parsed_text(html: Option<String>, text: Option<&str>) -> Option<String> {
    html.filter(|html| !text.is_some_and(|text| is_parsed_text(html, text)))
}

/// Whether `html` is what the parser made of the plain text that reads as
/// `text`: the text itself, or the format=flowed lines it was read from. The
/// parser leaves out each CR. HTML that may be the sender's own and shows
/// more than the text does isn't.
fn is_parsed_text(html: &str, text: &str) -> bool {
    let Some(inner) = html
        .strip_prefix(PARSED_TEXT_START)
        .and_then(|html| html.strip_suffix(PARSED_TEXT_END))
    else {
        return false;
    };
    if inner.contains('\n')
        || inner
            .match_indices('<')
            .any(|(at, _)| !inner[at..].starts_with("<br>"))
    {
        return false;
    }
    // A message with HTML alone has the text read from it, which has no CR.
    if !text.contains('\r') && html_to_text(html) == text {
        return false;
    }
    let as_it_stands = lines_as_html(&text.replace('\r', ""));
    if as_it_stands == html {
        return true;
    }
    // From here the HTML shows other lines or letters than the text. A
    // sender whose text is their HTML without its tags has it on one line,
    // or with the character references left in.
    if !text.contains('\n') || has_character_reference(text) {
        return false;
    }
    // The parser leaves `&` as it is, and some names after one are read as a
    // character without a semicolon, as `&section=2` in a link is.
    let made = if text.contains(['&', '\0', '\u{feff}']) {
        embedded::text_html(text)
    } else {
        as_it_stands
    };
    if made == html {
        return true;
    }
    let lines = inner
        .replace("<br>", "\n")
        .replace("&nbsp;", "\u{a0}")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    [false, true]
        .into_iter()
        .any(|delete_space| lines_as_html(&flowed::decode(&lines, delete_space)) == made)
}

/// Whether `text` has what reads as a character reference in HTML, such as
/// `&nbsp;` or `&#8364;`, with its semicolon.
fn has_character_reference(text: &str) -> bool {
    text.split('&').skip(1).any(|rest| {
        rest.split_once(';').is_some_and(|(name, _)| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte == b'#' || byte.is_ascii_alphanumeric())
        })
    })
}

const PARSED_TEXT_START: &str = "<html><head></head><body>";
const PARSED_TEXT_END: &str = "</body></html>";

/// `text` as the parser and the sanitizer write it.
fn lines_as_html(text: &str) -> String {
    let inner = text
        .replace('&', "&amp;")
        .replace('\u{a0}', "&nbsp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\n', "<br>");
    format!("{PARSED_TEXT_START}{inner}{PARSED_TEXT_END}")
}

/// The words reply and forward prefixes are made of, in lower case. Re, Fwd
/// and Fw come first, then the ones mail apps write in other languages.
const PREFIX_WORDS: [&str; 29] = [
    "re",
    "fwd",
    "fw",
    "aw",         // German reply
    "antwort",    // German reply
    "wg",         // German forward
    "antw",       // Dutch reply
    "sv",         // Danish, Norwegian and Swedish reply
    "vs",         // Danish and Norwegian forward, Finnish reply
    "vb",         // Swedish forward
    "videresend", // Norwegian forward
    "vl",         // Finnish forward
    "rv",         // Spanish forward
    "tr",         // French forward
    "rif",        // Italian reply, besides R and I below
    "res",        // Portuguese reply
    "enc",        // Portuguese forward
    "odp",        // Polish reply
    "odp.",       // Polish and Czech reply
    "pd",         // Polish forward
    "redir.",     // Romanian forward
    "ynt",        // Turkish reply
    "ilt",        // Turkish forward, written İLT, which `fold_case` reads as ilt
    "απ",         // Greek reply
    "回复",       // Chinese reply
    "答复",       // Chinese reply
    "转发",       // Chinese forward
    "回覆",       // Chinese reply, in traditional characters
    "轉寄",       // Chinese forward, in traditional characters
];

/// Those of [`PREFIX_WORDS`] that a forward's subject starts with. "vs" is a
/// reply in Finnish too. The last six are no prefixes there: they only keep a
/// message whole ([`crate::repeated_text`]), which does no harm in doubt.
const FORWARD_WORDS: [&str; 21] = [
    "fwd",
    "fw",
    "wg",
    "vs",
    "vb",
    "videresend",
    "vl",
    "rv",
    "tr",
    "enc",
    "pd",
    "redir.",
    "ilt",
    "转发",
    "轉寄",
    "doorst",
    "πρθ",
    "továbbítás",
    "trs",
    "הועבר",
    "إعادة توجيه",
];

/// Whether a subject says that its message forwards another: the first
/// prefix after any tags is a forward's, as in "[team] Fwd: Re: Lunch", or
/// it ends with "(fwd)".
pub(crate) fn is_forward_subject(subject: &str) -> bool {
    let mut subject = subject.trim();
    if strip_suffix_ignore_case(subject, "(fwd)").is_some()
        || strip_prefix_ignore_case(subject, "[fwd:").is_some()
    {
        return true;
    }
    while let Some(rest) = strip_tag(subject) {
        subject = rest;
    }
    let prefixed = |rest: &str| {
        let rest = rest.trim_start();
        strip_tag(rest).unwrap_or(rest).starts_with(PREFIX_COLONS)
    };
    subject
        .strip_prefix('I')
        .is_some_and(|rest| rest.starts_with(PREFIX_COLONS))
        || FORWARD_WORDS
            .into_iter()
            .any(|word| strip_word(subject, word).is_some_and(prefixed))
}

/// Whether a subject says that its message answers or forwards another: a
/// prefix follows any tags, as in "[team] Re: Lunch".
pub(crate) fn has_reply_prefix(subject: &str) -> bool {
    let mut subject = subject.trim();
    while let Some(rest) = strip_tag(subject) {
        subject = rest;
    }
    strip_reply_prefix(subject).is_some()
}

/// The Italian reply and forward prefixes. Being a single letter, each
/// counts only as mail apps write it, in upper case with the colon right
/// after, as it could start a real subject otherwise.
const LETTER_PREFIXES: [&str; 2] = ["R", "I"];

/// The colons a prefix may end with, the ASCII one and the full-width ones
/// Chinese mail apps write.
const PREFIX_COLONS: [char; 3] = [':', '：', '︰'];

/// What follows a reply or forward prefix at the start, such as "Re[2]: ".
fn strip_reply_prefix(subject: &str) -> Option<&str> {
    let lettered = LETTER_PREFIXES
        .into_iter()
        .find_map(|letter| subject.strip_prefix(letter)?.strip_prefix(PREFIX_COLONS));
    lettered.or_else(|| {
        PREFIX_WORDS.into_iter().find_map(|word| {
            let rest = strip_word(subject, word)?.trim_start();
            strip_tag(rest).unwrap_or(rest).strip_prefix(PREFIX_COLONS)
        })
    })
}

/// What follows `word` at the start of `text`, with letters matched in
/// either case. `word` is in lower case.
fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let mut rest = text.chars();
    for expected in word.chars() {
        if fold_case(rest.next()?) != expected {
            return None;
        }
    }
    Some(rest.as_str())
}

/// A letter in lower case, with the Turkish İ and ı read as a plain i, so
/// that İLT, ILT and ılt all match ilt.
fn fold_case(letter: char) -> char {
    match letter {
        'İ' | 'ı' => 'i',
        _ => letter.to_lowercase().next().unwrap_or(letter),
    }
}

/// What follows a tag in brackets at the start, such as a mailing list puts
/// before its subjects, without the whitespace after it. A tag holds no
/// brackets of its own.
fn strip_tag(subject: &str) -> Option<&str> {
    let inside = subject.strip_prefix('[')?;
    let end = inside.find(['[', ']'])?;
    inside[end..].strip_prefix(']').map(str::trim_start)
}

/// `text` without `prefix` at its start, ASCII letters matched in either case.
fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, rest) = text.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

/// `text` without `suffix` at its end, ASCII letters matched in either case.
fn strip_suffix_ignore_case<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let (rest, tail) = text.split_at_checked(text.len().checked_sub(suffix.len())?)?;
    tail.eq_ignore_ascii_case(suffix).then_some(rest)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_preview_keeps_the_headers_and_the_start_of_the_text() {
        let raw = b"Message-ID: <big@example.test>\r\nSubject: =?utf-8?q?Caf=C3=A9?=\r\n\
            Content-Type: multipart/mixed;\r\n boundary=\"x\"\r\nTo: a@example.test\r\n\r\n\
            --x\r\nContent-Type: text/plain\r\n\r\nHello\r\n--x--\r\n";
        let preview = preview(raw, "Hello");
        let parsed = parse_message(&preview).unwrap();
        assert_eq!(
            parsed.headers.message_id.as_deref(),
            Some("big@example.test")
        );
        assert_eq!(parsed.headers.subject, "Café");
        assert_eq!(parsed.headers.to[0].email, "a@example.test");
        assert_eq!(parsed.text.as_deref().map(str::trim), Some("Hello"));
        assert!(parsed.attachments.is_empty());
        assert!(!String::from_utf8_lossy(&preview).contains("boundary"));
    }

    #[test]
    fn a_message_sent_later_says_when_it_went() {
        let raw = b"From: a@example.test\r\nDate: Mon, 2 Nov 2026 09:00:00 +0100\r\n\tfolded\r\nSubject: Hi\r\n\r\nDate: in the body stays\r\n";
        let dated = with_date(raw, "Sun, 8 Nov 2026 08:00:00 +0100");
        assert_eq!(
            dated,
            b"From: a@example.test\r\nDate: Sun, 8 Nov 2026 08:00:00 +0100\r\nSubject: Hi\r\n\r\nDate: in the body stays\r\n"
        );
        // A message without a date gains one.
        assert_eq!(
            with_date(b"Subject: Hi\n\nBody", "Sun, 8 Nov 2026 08:00:00 +0100"),
            b"Date: Sun, 8 Nov 2026 08:00:00 +0100\r\nSubject: Hi\n\nBody"
        );
    }

    use super::*;

    #[test]
    fn submission_marker_survives_message_id_rewrite() {
        let mut message = outgoing("content", None);
        message.message_id = Some("stable-submission@test.dev");
        let (id, raw) = build_message(&message).unwrap();
        let raw = String::from_utf8(raw).unwrap();
        let rewritten = raw.replace(
            &format!("Message-ID: {id}"),
            "Message-ID: <rewritten@server>",
        );
        let parsed = parse_header_block(rewritten.as_bytes()).unwrap();
        assert_eq!(parsed.message_id.as_deref(), Some("rewritten@server"));
        assert_eq!(
            parsed.submission_id.as_deref(),
            Some("stable-submission@test.dev")
        );
    }

    #[test]
    fn image_extraction_preserves_invalid_neighbors_and_unterminated_tail() {
        let invalid = "<img src=\"data:image/png;base64,%%%\">";
        assert!(matches!(
            extract_data_uri_images(invalid, "example.com").0,
            std::borrow::Cow::Borrowed(_)
        ));
        let tail = "<img src=\"data:image/png;base64,unterminated";
        let html = format!("é{invalid}<img src=\"data:image/png;base64,AAE=\">{invalid}{tail}");
        let (rewritten, images) = extract_data_uri_images(&html, "example.com");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].bytes, [0, 1]);
        assert_eq!(
            rewritten,
            format!(
                "é{invalid}<img src=\"cid:{}\">{invalid}{tail}",
                images[0].cid
            )
        );
    }

    #[test]
    fn borrowed_attachment_keeps_source_and_round_trips_large_bytes() {
        let mut message = outgoing("body", None);
        message.attachments.push(OutgoingAttachment {
            filename: "é-large.bin".into(),
            mime_type: "application/octet-stream".into(),
            bytes: vec![0x93; 1024 * 1024],
        });
        let pointer = message.attachments[0].bytes.as_ptr();
        let (_, raw) = build_message(&message).unwrap();
        assert_eq!(message.attachments[0].bytes.as_ptr(), pointer);
        let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let part = parsed.attachments().next().unwrap();
        assert_eq!(part.attachment_name(), Some("é-large.bin"));
        assert_eq!(part.contents(), message.attachments[0].bytes);
    }

    #[test]
    fn header_fields_list_every_header_unfolded_and_decoded() {
        let raw = b"Subject: =?utf-8?q?R=C3=A9sum=C3=A9?=\r\nX-Spam-Flag: YES\r\nX-Folded: one\r\n two\r\nTo: Ana <ana@test.dev>\r\n\r\nbody";
        let fields = header_fields(raw, &[]);
        let value = |name: &str| {
            fields
                .iter()
                .find(|(field, _)| field.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(value("subject"), Some("Résumé"));
        assert_eq!(value("x-spam-flag"), Some("YES"));
        assert_eq!(value("X-Folded"), Some("one two"));
        assert_eq!(value("To"), Some("Ana <ana@test.dev>"));
        assert_eq!(value("X-Missing"), None);
    }

    #[test]
    fn parsed_body_retains_decoded_unicode_and_generated_html_text() {
        let raw = b"From: alice@example.com\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nH=C3=A9llo";
        let parsed = parse_message(raw).unwrap();
        assert_eq!(parsed.text.as_deref(), Some("Héllo"));
        assert_eq!(parsed.html, None);
        let raw = b"From: alice@example.com\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hello <b>mail</b></p>";
        let parsed = parse_message(raw).unwrap();
        assert!(parsed.text.unwrap().contains("Hello mail"));
        assert!(parsed.html.unwrap().contains("<b>mail</b>"));
    }

    /// The body of `raw` as it was kept up to 0.1.0-beta.2: its text, and the
    /// HTML the parser gives for it.
    fn kept_before(raw: &str) -> (String, String) {
        let html = text_encoding::parsed(
            raw.as_bytes(),
            Reading::AsNamed,
            ReadPart::Whole,
            |message| sanitize_html(&message.body_html(0).unwrap()),
        )
        .unwrap()
        .value;
        (parse_message(raw.as_bytes()).unwrap().text.unwrap(), html)
    }

    #[test]
    fn html_the_parser_made_of_plain_text_is_left_out() {
        let text = "Hi <Ana> & Bo,\r\n\r\n  two  spaces\u{a0}and AT&T\r\n\
                    https://example.com/?a=1&section=2&b=3\r\n\
                    > quoted \r\n> > earlier \r\n> back\r\n\r\nA long line that \r\ngoes \r\n\
                    on\r\n-- \r\nPat\r\n";
        for kind in [
            "",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "Content-Type: text/plain; charset=utf-8; format=flowed\r\n",
            "Content-Type: text/plain; charset=utf-8; format=flowed; delsp=yes\r\n",
        ] {
            for text in [text.to_owned(), text.replace("\r\n", "\n"), "Hi\r\n".into()] {
                let (text, html) = kept_before(&format!("From: a@example.com\r\n{kind}\r\n{text}"));
                assert_eq!(
                    without_parsed_text(Some(html.clone()), Some(&text)),
                    None,
                    "{kind}{text}\n{html}"
                );
            }
        }
    }

    #[test]
    fn html_a_sender_wrote_stays_however_plain() {
        let text = "Hello Ana,\r\nsee you";
        for html in [
            "<html><body>Hello Ana,<br>\r\nsee you</body></html>",
            "<html><body>Hello Ana,\r\nsee you</body></html>",
            "<html><body>Hello <b>Ana</b>,<br>see you</body></html>",
            "<html><body style=\"color:#123456\">Hello Ana,<br>see you</body></html>",
            "<html><head><style>p{}</style></head><body>Hello Ana,<br>see you</body></html>",
            "<html><body>Hello Ana,<br>see you soon</body></html>",
            "Hello Ana,<br>see you",
        ] {
            let html = sanitize_html(html);
            let kept = without_parsed_text(Some(html.clone()), Some(text));
            assert_eq!(kept.as_deref(), Some(html.as_str()));
        }
        // HTML that shows line breaks or letters which the text beside it
        // has not.
        for (text, body) in [
            (
                "Dear Bo, your order 12 is ready. Thanks",
                "Dear Bo, <br>your order 12 is ready. <br>Thanks",
            ),
            ("10&nbsp;&euro; &copy; Shop", "10&nbsp;&euro; &copy; Shop"),
            (
                "It is 10&nbsp;&#8364;\r\nThanks",
                "It is 10&nbsp;&#8364;<br>Thanks",
            ),
        ] {
            let html = sanitize_html(&format!("<html><body>{body}</body></html>"));
            let kept = without_parsed_text(Some(html.clone()), Some(text));
            assert_eq!(kept.as_deref(), Some(html.as_str()));
        }
        // Mail with HTML alone, whose text is read from it.
        let raw = "From: a@example.com\r\nContent-Type: text/html\r\n\r\n\
                   <html><body>Hello Ana,<br>see you</body></html>";
        let parsed = parse_message(raw.as_bytes()).unwrap();
        let kept = without_parsed_text(parsed.html.clone(), parsed.text.as_deref());
        assert!(kept.is_some());
        assert_eq!(kept, parsed.html);
    }

    #[test]
    fn cid_rewrite_preserves_unknown_markup_and_reuses_repeated_payload() {
        let uri = format!("data:image/png;base64,{}", "A".repeat(4096));
        let map = std::collections::HashMap::from([("logo".to_owned(), uri.clone())]);
        let html = "é<img SRC='cid: <logo> '><img src=\"cid:logo\"><img src='cid: missing '>";
        let expected = format!("é<img src=\"{uri}\"><img src=\"{uri}\"><img src='cid: missing '>");
        let rewritten = rewrite_cid_src(html, &map);
        assert_eq!(rewritten, expected);
        assert_eq!(rewritten.capacity(), rewritten.len());
        assert_eq!(
            rewrite_cid_src(html, &std::collections::HashMap::new()),
            html
        );
    }

    #[test]
    fn a_reply_chain_keeps_the_references_order_then_adds_in_reply_to() {
        let chain = |raw: &[u8]| parse_message(raw).unwrap().headers.reference_chain;
        assert_eq!(
            chain(b"From: a@example.com\r\nIn-Reply-To: <latest@example.com>\r\nReferences: <root@example.com> <latest@example.com> <root@example.com> <middle@example.com>\r\n\r\nbody"),
            ["root@example.com", "latest@example.com", "middle@example.com"]
        );
        // Without References, In-Reply-To stands for them (RFC 5322 section
        // 3.6.4), and what only In-Reply-To names comes after them.
        assert_eq!(
            chain(b"From: a@example.com\r\nIn-Reply-To: <parent@example.com>\r\n\r\nbody"),
            ["parent@example.com"]
        );
        assert_eq!(
            chain(b"From: a@example.com\r\nIn-Reply-To: <other@example.com>\r\nReferences: <root@example.com> <parent@example.com>\r\n\r\nbody"),
            ["root@example.com", "parent@example.com", "other@example.com"]
        );
        assert!(chain(b"From: a@example.com\r\n\r\nbody").is_empty());
    }

    #[test]
    fn thread_references_preserve_reply_order_and_skip_repeated_ancestors() {
        let raw = b"From: a@example.com\r\nIn-Reply-To: <latest@example.com>\r\nReferences: <root@example.com> <latest@example.com> <root@example.com> <middle@example.com>\r\n\r\nbody";
        assert_eq!(
            parse_message(raw).unwrap().headers.references,
            [
                "latest@example.com",
                "root@example.com",
                "middle@example.com"
            ]
        );
    }

    #[test]
    fn repeated_references_match_exactly_and_broken_ones_stay() {
        let ids = |raw: &str| {
            let headers = parse_message(raw.as_bytes()).unwrap().headers;
            (headers.references, headers.reference_chain)
        };
        // Case and spelling count, across both fields too.
        let (references, chain) = ids(
            "From: a@example.com\r\nIn-Reply-To: <B@example.com> <b@example.com>\r\nReferences: <a@example.com> <A@example.com> <b@example.com>\r\n <a@example.com> <b@example.com>\r\n\r\nbody",
        );
        assert_eq!(
            references,
            [
                "B@example.com",
                "b@example.com",
                "a@example.com",
                "A@example.com"
            ]
        );
        assert_eq!(
            chain,
            [
                "a@example.com",
                "A@example.com",
                "b@example.com",
                "B@example.com"
            ]
        );
        // An entry that isn't a Message-ID is kept as it is, once.
        let fields = |ids: &[&'static str]| ids.iter().map(|id| (*id).into()).collect::<Vec<_>>();
        assert_eq!(
            message_ids([
                &fields(&["no-at", "", "a b", "no-at"]),
                &fields(&["", "a b ", "a b", "é", "e\u{301}"]),
            ]),
            ["no-at", "", "a b", "a b ", "é", "e\u{301}"]
        );
        // Empty fields name nothing.
        let empty = "From: a@example.com\r\nIn-Reply-To: \r\nReferences:\r\n\r\nbody";
        assert_eq!(ids(empty), (Vec::new(), Vec::new()));
        assert!(message_ids([&[], &[]]).is_empty());
    }

    #[test]
    fn a_long_references_field_is_read_quickly() {
        let expected = (0..80_000)
            .map(|n| format!("{n}@example.com"))
            .collect::<Vec<_>>();
        let field = expected
            .iter()
            .map(|id| format!("<{id}>"))
            .collect::<Vec<_>>()
            .join("\r\n ");
        let raw = format!(
            "From: a@example.com\r\nIn-Reply-To: <79999@example.com>\r\nReferences: {field}\r\n <0@example.com>\r\n\r\nbody"
        );
        let started = std::time::Instant::now();
        let headers = parse_header_block(raw.as_bytes()).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(headers.reference_chain == expected);
        assert_eq!(headers.references.len(), expected.len());
        assert_eq!(headers.references[0], "79999@example.com");
        assert!(headers.references[1..] == expected[..79_999]);
    }

    #[test]
    fn html_signature_recognizes_bom_case_and_xml_without_decoding() {
        assert!(decoded_looks_like_html(
            b"\xef\xbb\xbf \r\n<HTML><body>mail"
        ));
        assert!(decoded_looks_like_html(b"<?XML version='1.0'?><HTML>\xff"));
        assert!(!decoded_looks_like_html(b"\xff<HTML>"));
        assert!(!decoded_looks_like_html(b"plain <html> text"));
        let mut xml = b"<?xml".to_vec();
        xml.resize(1024, b' ');
        xml.extend_from_slice(b"<html>");
        assert!(!decoded_looks_like_html(&xml));
    }

    #[test]
    fn transfer_header_detection_preserves_line_and_unicode_boundaries() {
        assert!(header_declares_base64(
            "Content-Transfer-Encoding: \u{2003}BaSe64\u{2003}\r\n".as_bytes()
        ));
        assert!(!header_declares_base64(
            b"X-Content-Transfer-Encoding: base64\r\n"
        ));
        assert!(!header_declares_base64(
            "éContent-Transfer-Encoding: base64".as_bytes()
        ));
        assert!(header_declares_qp(
            b"Content-Transfer-Encoding: QUOTED-PRINTABLE\r\n"
        ));
        assert!(header_declares_qp(b"\xff quoted-printable"));
    }

    #[test]
    fn base64_transfer_accepts_wrapping_and_missing_padding() {
        for encoded in [b"aGVsbG8=".as_slice(), b"aGVsbG8", b"aG Vs\r\nbG8=\t"] {
            assert_eq!(
                decode_base64_transfer(encoded).as_deref(),
                Some(b"hello".as_slice())
            );
        }
        assert_eq!(decode_base64_transfer(b" \r\n\t"), Some(Vec::new()));
        assert!(decode_base64_transfer(b"%%%invalid").is_none());
    }

    #[test]
    fn automated_sender_prefixes_preserve_case_tags_and_utf8() {
        for email in [
            "NoReply+ticket@example.com",
            "MAILER-DAEMON@example.com",
            "ALERTé@example.com",
        ] {
            assert!(robot_sender(email), "{email}");
        }
        for email in [
            "éalert@example.com",
            "alice+NOREPLY@example.com",
            "no@example.com",
        ] {
            assert!(!robot_sender(email), "{email}");
        }
        let raw = b"From: alice@example.com\r\nPrecedence: BuLk\r\n\r\nbody";
        assert!(parse_message(raw).unwrap().headers.is_automated);
    }

    #[test]
    fn aligned_sender_falls_through_to_misaligned_transmitter() {
        let raw = b"From: Alice <alice@corp.com>\r\nSender: Delegate <sender@MAIL.corp.COM>\r\nReturn-Path: <bounce@esp.example>\r\nDKIM-Signature: v=1; d=dkim.example;\r\n\r\nbody";
        assert_eq!(
            parse_message(raw).unwrap().headers.via.as_deref(),
            Some("bounce@esp.example")
        );
        let raw = b"From: alice@corp.com\r\nSender: sender@mail.corp.com\r\nReturn-Path: <bounce@corp.com>\r\nDKIM-Signature: v=1; d=dkim.example;\r\n\r\nbody";
        assert_eq!(
            parse_message(raw).unwrap().headers.via.as_deref(),
            Some("dkim.example")
        );
    }

    #[test]
    fn subjects_lose_their_markers_but_keep_their_letters() {
        assert_eq!(
            subject_without_markers("RE: [EXT] Lunch on  Friday"),
            "Lunch on Friday"
        );
        assert_eq!(
            subject_without_markers("AW: WG: Planung Q3 (fwd)"),
            "Planung Q3"
        );
        assert_eq!(subject_without_markers("回复：周五开会"), "周五开会");
        assert_eq!(
            subject_without_markers("[Fwd: Re: Dinner at Noma]"),
            "Dinner at Noma"
        );
        assert_eq!(subject_without_markers("[Announce]"), "[Announce]");
        assert_eq!(subject_without_markers("Re:"), "");
    }

    #[test]
    fn a_forward_is_known_by_the_first_prefix_of_its_subject() {
        for subject in [
            "Fwd: Lunch",
            "FW: Lunch",
            "[team] fwd: Re: Lunch",
            "WG: Mittag",
            "TR : Déjeuner",
            "I: Pranzo",
            "İLT: Öğle",
            "转发：午饭",
            "Doorst: Lunch",
            "ΠΡΘ: Lunch",
            "[Fwd: Lunch]",
            "Lunch (fwd)",
        ] {
            assert!(super::is_forward_subject(subject), "{subject}");
        }
        for subject in [
            "Lunch",
            "Re: Fwd: Lunch",
            "Forward: march",
            "I think: yes",
            "Trip: x",
            "",
        ] {
            assert!(!super::is_forward_subject(subject), "{subject}");
        }
    }

    #[test]
    fn a_subject_gives_its_base_subject() {
        for (subject, base) in [
            // New mail, with tags or without.
            ("", ""),
            (" \t", ""),
            ("Hello World", "hello world"),
            ("[team] Standup", "standup"),
            ("[Shop A] [#42] Shipped", "shipped"),
            ("[team][ops] Standup", "standup"),
            ("  [team]\u{a0}\u{3000}Standup", "standup"),
            ("[a\nb] across lines", "across lines"),
            ("[] empty", "empty"),
            ("[日本] x", "x"),
            // A tag stays when nothing would be left, or when it isn't one.
            ("[team]", "[team]"),
            ("[a] [b]", "[b]"),
            ("[team", "[team"),
            ("[a [b] x", "[a [b] x"),
            ("] [team] x", "] [team] x"),
            ("x [team] later", "x [team] later"),
            // Prefixes, in any case, with counters and spaces.
            ("Re: Re: Hello World", "hello world"),
            ("FW: RE: x", "x"),
            ("Fwd: [team] Standup", "standup"),
            ("RE[2]: x", "x"),
            ("Re [list] : x", "x"),
            ("re :x", "x"),
            ("AW: Hallo", "hallo"),
            ("Sv:Hej", "hej"),
            ("Re：x", "x"),
            // Prefixes in other languages, as mail apps write them.
            ("WG: AW: Angebot", "angebot"),
            ("Antwort: Re: x", "x"),
            ("Antw: x", "x"),
            ("VS: SV: x", "x"),
            ("VB: Sv: x", "x"),
            ("Videresend: x", "x"),
            ("VL: VS: x", "x"),
            ("RV: x", "x"),
            ("TR : RE : x", "x"),
            ("Re\u{a0}: x", "x"),
            ("R: I: x", "x"),
            ("RIF: Rif: x", "x"),
            ("ENC: RES: x", "x"),
            ("Res: Enc: x", "x"),
            ("PD: ODP: Odp.: x", "x"),
            ("Redir.: x", "x"),
            ("İLT: YNT: x", "x"),
            ("İlt: Ynt: x", "x"),
            ("ILT: x", "x"),
            ("ΑΠ: Απ: x", "x"),
            ("答复: x", "x"),
            ("回复：回复：[DISCUSS] x", "x"),
            ("Re:回复：[ANN] x", "x"),
            ("转发: x", "x"),
            ("回覆︰ 轉寄︰ x", "x"),
            ("回覆： x", "x"),
            // Tags before a prefix, as some lists write them.
            ("[team] Re: Standup", "standup"),
            ("[lists] [team] Fwd: Standup", "standup"),
            ("Re: [team] Re: Standup", "standup"),
            ("[team] Re:", ""),
            ("Re: [team]", "[team]"),
            // Older forward markers.
            ("Lunch (fwd)", "lunch"),
            ("Lunch (FWD) (fwd)", "lunch"),
            ("é(fwd)", "é"),
            ("[Fwd: Re: Lunch]", "lunch"),
            ("[team] [Fwd: Lunch ]", "lunch"),
            // Whitespace runs count as one space.
            ("Re:  Lunch \t at  noon ", "lunch at noon"),
            // Words that only start like a prefix.
            ("Reply: x", "reply: x"),
            ("Awesome: news", "awesome: news"),
            ("Fwd x", "fwd x"),
            ("Re[2 x", "re[2 x"),
            ("Ré: x", "ré: x"),
            ("(fwd)é", "(fwd)é"),
            ("Antworten: x", "antworten: x"),
            ("Trip: x", "trip: x"),
            ("Pdf: x", "pdf: x"),
            ("Odp.x: y", "odp.x: y"),
            ("Video: x", "video: x"),
            ("Info: x", "info: x"),
            ("回复 x", "回复 x"),
            // The one-letter prefixes count only as written.
            ("r: x", "r: x"),
            ("i: x", "i: x"),
            ("R : x", "r : x"),
            ("I[2]: x", "i[2]: x"),
        ] {
            assert_eq!(base_subject(subject), base, "{subject:?}");
        }
    }

    #[test]
    fn a_subject_of_many_tags_takes_one_pass() {
        // Read in a pass per tag, these would take minutes, not milliseconds.
        let tags = "[a] ".repeat(100_000);
        let started = std::time::Instant::now();
        assert_eq!(base_subject(&format!("{tags}x")), "x");
        assert_eq!(base_subject(&format!("{tags}Re: x")), "x");
        assert_eq!(base_subject(&tags), "[a]");
        assert_eq!(
            base_subject(&format!(
                "{}x{}",
                "[Fwd: ".repeat(100_000),
                "]".repeat(100_000)
            )),
            "x"
        );
        assert_eq!(
            base_subject(&format!("{}x", "Antwort: 回复：R: ".repeat(100_000))),
            "x"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn a_tag_of_any_length_goes() {
        for fill in ["a", "é", "日", "😀"] {
            let tag = format!("[{}]", fill.repeat(80));
            assert_eq!(base_subject(&format!("{tag} x")), "x");
            assert_eq!(base_subject(&format!("{tag} Re: x")), "x");
            assert_eq!(base_subject(&tag), tag.to_lowercase());
        }
    }

    #[test]
    fn a_subject_topic_leaves_out_tags_labels_and_whitespace() {
        for (subject, topic) in [
            ("Re: Budget 2027", "budget2027"),
            // Issue trackers name what happened in a label.
            (
                "[jira] Updated: (DERBY-2077) Fails on ibm142",
                "(derby-2077)failsonibm142",
            ),
            ("[Bug 51400] New: Use of new String", "useofnewstring"),
            // Reply prefixes this module doesn't know, and the colon spacing
            // of French.
            ("Bls: 答复: how to use lucene", "howtouselucene"),
            ("Отв: Бюджет", "бюджет"),
            ("Accepté : Réunion", "réunion"),
            ("Undeliverable: Re: Budget", "budget"),
            // Tags anywhere, inner ones first. A bracket without its pair
            // stays.
            ("Re: Cannot post [solved]", "cannotpost"),
            ("Re: Error [EXTERNAL] [SUSPICIOUS] in run", "errorinrun"),
            ("x [a [b] c] y", "xy"),
            ("x ] y [ z", "x]y[z"),
            // Clients fold long subjects at different spaces.
            ("ProxyPass über einen Proxy", "proxypassübereinenproxy"),
            ("ProxyPassüber einen Proxy", "proxypassübereinenproxy"),
            // A label is one word, and a link is no label.
            ("Meeting notes: Budget", "meetingnotes:budget"),
            ("http://example.com/a", "http://example.com/a"),
            // Nothing is left of these, and nothing can be told of a subject
            // that didn't decode.
            ("Re: ", ""),
            ("[team]", ""),
            ("Note:", ""),
            ("", ""),
            ("Re: accent characters \u{fffd}", ""),
        ] {
            assert_eq!(subject_topic(subject), topic, "{subject:?}");
        }
    }

    #[test]
    fn a_subject_topic_takes_one_pass() {
        let started = std::time::Instant::now();
        let subject = format!(
            "{}x{}",
            "Updated: [a ".repeat(100_000),
            "] b".repeat(100_000)
        );
        assert_eq!(subject_topic(&subject), "b");
        assert_eq!(subject_topic(&"Label: ".repeat(100_000)), "");
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn parses_simple_message() {
        let raw = b"Message-ID: <abc@example.com>\r\nFrom: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>\r\nSubject: Hi\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\nContent-Type: text/plain\r\n\r\nHello Bob!\r\n";
        let parsed = parse_message(raw).unwrap();
        assert_eq!(parsed.headers.subject, "Hi");
        assert_eq!(
            parsed.headers.from.as_ref().unwrap().email,
            "alice@example.com"
        );
        assert!(parsed.text.unwrap().contains("Hello Bob"));
    }

    /// A message carrying one file under `headers`, after a text part.
    fn with_file(headers: &str) -> String {
        format!(
            "Content-Type: multipart/mixed; boundary=b\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nHello\r\n\
             --b\r\n{headers}\r\n\r\nPDF\r\n--b--\r\n"
        )
    }

    #[test]
    fn whole_message_joins_rfc2231_sections_before_decoding() {
        let file = "Content-Type: application/octet-stream\r\nContent-Disposition: attachment;";
        for (headers, expected) in [
            (
                "Content-Type: application/pdf; name*0*=UTF-8''%E8%AB;\r\n name*1*=%8B.pdf\r\n\
                 Content-Disposition: attachment"
                    .to_owned(),
                "請.pdf",
            ),
            (
                "Content-Type: application/pdf; name*0*=UTF-8''%E8%AB; name*1*=%8B.pdf".to_owned(),
                "請.pdf",
            ),
            (
                "Content-Type: application/pdf; name=fallback.pdf\r\n\
                 Content-Disposition: attachment; FILENAME*0*=UTF-8''%E8;\r\n filename*1*=%AB%8B; filename*2=.pdf"
                    .to_owned(),
                "請.pdf",
            ),
            (
                "Content-Type: application/pdf; name*0*=UTF-8''%E8%AB; name*1*=%8B.pdf\r\n\
                 Content-Disposition: attachment; filename=\"selected;name.pdf\""
                    .to_owned(),
                "selected;name.pdf",
            ),
            // The example in RFC 2231 section 4.1.
            (
                format!(
                    "{file} filename*0*=us-ascii'en'This%20is%20even%20more%20;\r\n \
                     filename*1*=%2A%2A%2Afun%2A%2A%2A%20;\r\n filename*2=\"isn't it!\""
                ),
                "This is even more ***fun*** isn't it!",
            ),
            // Every section is in the charset of the first.
            (
                format!("{file} filename*0*=iso-8859-1''caf%E9; filename*1*=%20d%E9j%E0.txt"),
                "café déjà.txt",
            ),
            (
                format!("{file} filename*0*=shift_jis''%82; filename*1*=%A0.txt"),
                "あ.txt",
            ),
            (
                format!(
                    "{file} filename*0*=iso-2022-jp''%1B%24B%24%22%24;\r\n \
                     filename*1*=%24%1B%28B.txt"
                ),
                "あい.txt",
            ),
            // A later section in a 7-bit charset reads as ASCII on its own.
            (
                format!(
                    "{file} filename*0*=iso-2022-jp''%1B%24B%24%22;\r\n \
                     filename*1*=%24%24%1B%28B.txt"
                ),
                "あい.txt",
            ),
            // Sections come before a plain parameter of the same name.
            (
                format!(
                    "{file} filename=\"request.pdf\"; filename*0*=UTF-8''%E8%AB%8B; filename*1*=.pdf"
                ),
                "請.pdf",
            ),
            // Encoded-words are decoded once the sections are joined.
            (
                format!("{file} filename*0=\"=?UTF-8?B?6KuL?=\"; filename*1=\"=?UTF-8?B?5rGC?=.pdf\""),
                "請求.pdf",
            ),
            // Sections join up to the first one missing.
            (
                format!("{file} filename*0*=UTF-8''first; filename*2*=last"),
                "first",
            ),
            // mail-parser reads the last copy of a field.
            (
                format!(
                    "{file} filename*0*=UTF-8''first; filename*1*=.pdf\r\n\
                     Content-Disposition: attachment; filename*0*=UTF-8''%E8%AB; filename*1*=%8B.pdf"
                ),
                "請.pdf",
            ),
            // A quoted value is one value, whatever it holds.
            (
                "Content-Type: application/octet-stream; other=\"x; name*0*=UTF-8''a; y\";\r\n \
                 name*0*=UTF-8''%E8%AB; name*1*=%8B.pdf"
                    .to_owned(),
                "請.pdf",
            ),
            // A filename that doesn't decode leaves the name to Content-Type.
            (
                "Content-Type: application/octet-stream; name=plain.pdf\r\n\
                 Content-Disposition: attachment; filename*0*=UTF-8''%E8; filename*1*=%AB"
                    .to_owned(),
                "plain.pdf",
            ),
        ] {
            let raw = with_file(&headers);
            let parsed = parse_message(raw.as_bytes()).unwrap();
            let file = &parsed.attachments[0];
            assert_eq!(file.filename.as_deref(), Some(expected), "{headers}");
            let (bytes, name) = extract_attachment(raw.as_bytes(), &file.part_id).unwrap();
            assert_eq!(name.as_deref(), Some(expected), "{headers}");
            assert_eq!(bytes, b"PDF");
        }
    }

    #[test]
    fn whole_message_leaves_unusual_rfc2231_sections_to_mail_parser() {
        use mail_parser::MimeHeaders;

        let file = "Content-Type: application/octet-stream\r\nContent-Disposition: attachment;";
        for params in [
            // Bytes that aren't UTF-8, and no other name.
            "filename*0*=UTF-8''%E8; filename*1*=%AB",
            // A control character.
            "filename*0*=UTF-8''%E8%AB%8B%00; filename*1*=.pdf",
            // A comment.
            "filename*0*=UTF-8''%E8%AB; (note) filename*1*=%8B.pdf",
        ] {
            let raw = with_file(&format!("{file} {params}"));
            let message = mail_parser::MessageParser::default()
                .parse(raw.as_bytes())
                .unwrap();
            let expected = message
                .attachments()
                .next()
                .and_then(|part| part.attachment_name());
            assert!(expected.is_some(), "{params}");
            let parsed = parse_message(raw.as_bytes()).unwrap();
            assert_eq!(
                parsed.attachments[0].filename.as_deref(),
                expected,
                "{params}"
            );
            let (_, name) = extract_attachment(raw.as_bytes(), "0").unwrap();
            assert_eq!(name.as_deref(), expected, "{params}");
        }
    }

    #[test]
    fn a_forwarded_message_joins_rfc2231_sections_too() {
        use base64::Engine;

        let inner = "Content-Type: multipart/mixed; boundary=i\r\n\r\n\
                     --i\r\nContent-Type: text/plain\r\n\r\nInside\r\n\
                     --i\r\nContent-Type: application/octet-stream; name*0*=UTF-8''%E8%AB;\r\n \
                     name*1*=%8B.pdf\r\n\r\nPDF\r\n--i--\r\n";
        for (encoding, body) in [
            ("7bit", inner.to_owned()),
            (
                "base64",
                base64::engine::general_purpose::STANDARD.encode(inner),
            ),
        ] {
            let raw = format!(
                "Content-Type: multipart/mixed; boundary=b\r\n\r\n\
                 --b\r\nContent-Type: text/plain\r\n\r\nHello\r\n\
                 --b\r\nContent-Type: message/rfc822\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n\
                 {body}\r\n--b--\r\n"
            );
            let parsed = parse_message(raw.as_bytes()).unwrap();
            let file = parsed
                .attachments
                .iter()
                .find(|file| file.part_id == "0.0")
                .unwrap();
            assert_eq!(file.filename.as_deref(), Some("請.pdf"), "{encoding}");
            let (bytes, name) = extract_attachment(raw.as_bytes(), "0.0").unwrap();
            assert_eq!(name.as_deref(), Some("請.pdf"), "{encoding}");
            assert_eq!(bytes, b"PDF");
        }
    }

    #[test]
    fn attachment_with_content_id_is_not_inline() {
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Raport\r\nContent-Type: multipart/mixed; boundary=b1\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\nHi\r\n--b1\r\nContent-Type: application/msword; name=\"raport.docx\"\r\nContent-Disposition: attachment; filename=\"raport.docx\"\r\nContent-ID: <f_mqkxxopb0>\r\nContent-Transfer-Encoding: base64\r\n\r\nAAAA\r\n--b1--\r\n";
        let parsed = parse_message(raw).unwrap();
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(
            parsed.attachments[0].filename.as_deref(),
            Some("raport.docx")
        );
        assert!(!parsed.attachments[0].is_inline);
    }

    #[test]
    fn embedded_image_with_content_id_stays_inline() {
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Newsletter\r\nContent-Type: multipart/related; boundary=b1\r\n\r\n--b1\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:logo@cid\">\r\n--b1\r\nContent-Type: image/png\r\nContent-Disposition: inline; filename=\"logo.png\"\r\nContent-ID: <logo@cid>\r\nContent-Transfer-Encoding: base64\r\n\r\nAAAA\r\n--b1--\r\n";
        let parsed = parse_message(raw).unwrap();
        assert_eq!(parsed.attachments.len(), 1);
        assert!(parsed.attachments[0].is_inline);
    }

    #[test]
    fn captures_raw_list_unsubscribe_headers() {
        // mail-parser types List-Unsubscribe as an Address header, which once
        // made as_text() return None and left the DB column empty. The value
        // here is folded across lines to exercise unfolding too.
        let raw = b"From: news@example.com\r\nTo: bob@example.com\r\nSubject: Weekly\r\nList-Unsubscribe: <https://example.com/unsub?u=1>,\r\n <mailto:leave@example.com>\r\nList-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nContent-Type: text/plain\r\n\r\nhi\r\n";
        let parsed = parse_message(raw).unwrap();
        assert_eq!(
            parsed.headers.list_unsubscribe.as_deref(),
            Some("<https://example.com/unsub?u=1>, <mailto:leave@example.com>")
        );
        assert_eq!(
            parsed.headers.list_unsubscribe_post.as_deref(),
            Some("List-Unsubscribe=One-Click")
        );
    }

    #[test]
    fn unsubscribe_links_end_at_the_next_closing_bracket() {
        for (field, links) in [
            (
                "<https://a.example>, < mailto:b@a.example\t>",
                &["https://a.example", "mailto:b@a.example"][..],
            ),
            // A bracket opened inside another starts a link too.
            ("<a < b > <c>", &["a < b", "b", "c"]),
            ("<<<a  > >", &["<<a", "<a", "a"]),
            ("<é <日 >", &["é <日", "日"]),
            // Without a closing bracket, or anything in them, they hold none.
            ("<a> <b", &["a"]),
            ("<> < > <a>", &["a"]),
            ("> <a>", &["a"]),
            // Then the field is a list of bare links.
            ("<a, b", &["<a", "b"]),
            (" a ,, b ", &["a", "b"]),
            ("< >", &["< >"]),
            ("", &[]),
        ] {
            let found: Vec<_> = unsubscribe_uris(field).collect();
            assert_eq!(found, links, "{field:?}");
        }
    }

    #[test]
    fn a_long_unsubscribe_field_is_read_quickly() {
        let open = "<".repeat(700_000);
        let spaces = "<".repeat(30_000) + &" ".repeat(30_000) + ">";
        let started = std::time::Instant::now();
        assert_eq!(unsubscribe_uris(&format!("{open}>")).count(), 699_999);
        assert_eq!(unsubscribe_uris(&open).count(), 1);
        assert_eq!(unsubscribe_uris(&spaces).count(), 29_999);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn escapes_in_a_report_address_are_undone_one_by_one() {
        for (escaped, address) in [
            (r"j\x{F6}rg@b\x{fc}cher.example", "jörg@bücher.example"),
            (r"\x{1F600}\x{41}", "😀A"),
            // What isn't a character's number stays, and the next still counts.
            (r"\x{\x{41}}", r"\x{A}"),
            (r"\x{}\x{zz}\x{D800}\x{41}", r"\x{}\x{zz}\x{D800}A"),
            (r"é\x{41", r"é\x{41"),
            (r"}\x{41}}", "}A}"),
            ("", ""),
        ] {
            assert_eq!(unescape_utf8_xtext(escaped), address, "{escaped}");
        }
    }

    #[test]
    fn a_long_report_address_is_read_quickly() {
        let open = r"\x{".repeat(400_000);
        let closed = format!("{open}}}");
        let started = std::time::Instant::now();
        assert!(unescape_utf8_xtext(&open) == open);
        assert!(unescape_utf8_xtext(&closed) == closed);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    fn one_click_message(authentication: &str, signatures: &[&str]) -> String {
        let mut raw = format!("Authentication-Results: {authentication}\r\n");
        for signature in signatures {
            raw.push_str(&format!("DKIM-Signature: {signature}\r\n"));
        }
        raw.push_str(concat!(
            "From: News <news@news.example>\r\n",
            "List-Unsubscribe: <https://news.example/u/1>\r\n",
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
            "Subject: Weekly\r\n\r\nbody"
        ));
        raw
    }

    const COVERING: &str = "v=1; a=rsa-sha256; d=news.example; s=s1;\r\n\th=From:Subject:\r\n List-Unsubscribe:List-Unsubscribe-Post; bh=x;\r\n\tb=AbCdEfGh12\r\n 345";
    const PARTIAL: &str = "v=1; a=rsa-sha256; d=news.example; s=s2; h=From:Subject:List-Unsubscribe; bh=x; b=ZyXwVuTs999";

    #[test]
    fn one_click_needs_the_passing_signature_to_cover_both_fields() {
        // Gmail names the signature that passed by the start of its b= tag.
        let gmail = "mx.google.com; dkim=pass header.i=@news.example header.s=s1 header.b=AbCdEfGh";
        assert!(one_click_signed(
            one_click_message(gmail, &[PARTIAL, COVERING]).as_bytes()
        ));
        // The case of the b= prefix matters (RFC 6008).
        let wrong_case = "mx.google.com; dkim=pass header.b=abcdefgh";
        assert!(!one_click_signed(
            one_click_message(wrong_case, &[COVERING]).as_bytes()
        ));
        // Only the signature that passed counts, not one that covers both.
        let partial_passed = "mx.example; dkim=pass header.b=ZyXwVuTs; dkim=fail header.b=AbCdEfGh";
        assert!(!one_click_signed(
            one_click_message(partial_passed, &[PARTIAL, COVERING]).as_bytes()
        ));
        // A claimed pass inside a comment is not a result.
        let comment = "mx.example; dkim=none (dkim=pass header.b=AbCdEfGh)";
        assert!(!one_click_signed(
            one_click_message(comment, &[COVERING]).as_bytes()
        ));
        assert!(!one_click_signed(
            one_click_message("mx.example; dkim=pass header.b=AbCdEfGh", &[]).as_bytes()
        ));
    }

    #[test]
    fn one_click_by_domain_needs_every_signature_of_that_domain() {
        // Microsoft reports only the signing domain.
        let microsoft = "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=news.example; dkim=pass (signature was verified) header.d=news.example;dmarc=pass action=none header.from=news.example;compauth=pass reason=100";
        assert!(one_click_signed(
            one_click_message(microsoft, &[COVERING]).as_bytes()
        ));
        assert!(!one_click_signed(
            one_click_message(microsoft, &[COVERING, PARTIAL]).as_bytes()
        ));
        let other_domain = "mx.example; dkim=pass header.d=esp.example";
        assert!(!one_click_signed(
            one_click_message(other_domain, &[COVERING]).as_bytes()
        ));
        // An identity in a subdomain still names the signing domain.
        let identity = "mx.example; dkim=pass header.i=@mail.news.example";
        assert!(one_click_signed(
            one_click_message(identity, &[COVERING]).as_bytes()
        ));
        let lookalike = "mx.example; dkim=pass header.i=@evilnews.example";
        assert!(!one_click_signed(
            one_click_message(lookalike, &[COVERING]).as_bytes()
        ));
    }

    #[test]
    fn one_click_leaves_out_the_dot_at_the_end_of_a_domain() {
        let dotted = COVERING.replace("d=news.example;", "d=news.example.;");
        for reported in [
            "header.d=News.Example",
            "header.d=news.example..",
            "header.i=@mail.news.example.",
        ] {
            let field = format!("mx.example; dkim=pass {reported}");
            for signature in [COVERING, &dotted] {
                let message = one_click_message(&field, &[signature]);
                assert!(one_click_signed(message.as_bytes()), "{reported}");
            }
        }
        for reported in ["header.d=.", "header.i=@.", "header.b=\"\"", "header.s=s1"] {
            let field = format!("mx.example; dkim=pass {reported}");
            let message = one_click_message(&field, &[COVERING]);
            assert!(!one_click_signed(message.as_bytes()), "{reported}");
        }
    }

    #[test]
    fn one_click_compares_many_signatures_quickly() {
        let dots = ".".repeat(60_000);
        let signatures = vec![COVERING; 15_000];
        let started = std::time::Instant::now();
        for reported in ["header.d=news.example", "header.i=@news.example"] {
            let field = format!("mx.example; dkim=pass {reported}{dots}");
            let message = one_click_message(&field, &signatures);
            assert!(one_click_signed(message.as_bytes()), "{reported}");
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn one_click_needs_exactly_one_of_each_field() {
        let gmail = "mx.google.com; dkim=pass header.b=AbCdEfGh";
        let signed = one_click_message(gmail, &[COVERING]);
        let added = signed.replacen(
            "List-Unsubscribe:",
            "List-Unsubscribe: <https://elsewhere.example/u>\r\nList-Unsubscribe:",
            1,
        );
        assert!(!one_click_signed(added.as_bytes()));
        let twice = signed.replacen(
            "List-Unsubscribe-Post:",
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nList-Unsubscribe-Post:",
            1,
        );
        assert!(!one_click_signed(twice.as_bytes()));
        let other_value = signed.replace(
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click",
            "List-Unsubscribe-Post: List-Unsubscribe=Later",
        );
        assert!(!one_click_signed(other_value.as_bytes()));
    }

    #[test]
    fn list_id_keeps_only_the_identifier() {
        assert_eq!(
            list_id("Weekly news <News.Example.COM>").as_deref(),
            Some("news.example.com")
        );
        assert_eq!(
            list_id("list.example.org").as_deref(),
            Some("list.example.org")
        );
        assert_eq!(list_id("<>"), None);
        assert_eq!(list_id("just words"), None);
        let raw = b"From: a@b.example\r\nList-Id: \"Dev list\"\r\n <dev.lists.example>\r\nSubject: x\r\n\r\nbody";
        assert_eq!(
            parse_message(raw).unwrap().headers.list_id.as_deref(),
            Some("dev.lists.example")
        );
    }

    #[test]
    fn list_post_names_the_address_that_takes_the_lists_mail() {
        for (raw, address) in [
            (
                "<mailto:users@lists.example?subject=Hello>",
                Some("users@lists.example"),
            ),
            (
                "<https://lists.example/post>, <MAILTO:users@lists.example> (Moderated)",
                Some("users@lists.example"),
            ),
            (
                " (A (nested\\)) note) <mailto:users@lists.example>",
                Some("users@lists.example"),
            ),
            ("NO (posting not allowed)", None),
            ("NO, ask <mailto:owner@lists.example>", None),
            (
                "<https://lists.example/post> or <mailto:owner@lists.example>",
                None,
            ),
            ("<https://lists.example/post>", None),
            ("<mailto:>", None),
            ("", None),
        ] {
            assert_eq!(list_post(raw).as_deref(), address, "{raw}");
        }
        let raw = b"From: a@b.example\r\nList-Post:\r\n <mailto:users@lists.example>\r\n\r\nbody";
        assert_eq!(
            parse_message(raw).unwrap().headers.list_post.as_deref(),
            Some("users@lists.example")
        );
    }

    #[test]
    fn accepts_receiver_stamped_bimi_pass() {
        let raw = concat!(
            "Authentication-Results: mx.example; dkim=pass header.d=brand.example;\r\n",
            " dmarc=pass header.from=brand.example; bimi=pass header.d=brand.example\r\n",
            "From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
        );
        let headers = parse_message(raw.as_bytes()).unwrap().headers;
        assert_eq!(headers.sender_verification, SenderVerification::Bimi);
    }

    #[test]
    fn bimi_authority_pass_is_a_verified_brand() {
        let raw = concat!(
            "Authentication-Results: mx.example; dkim=pass header.d=brand.example; ",
            "dmarc=pass header.from=brand.example; ",
            "bimi=pass header.d=brand.example header.selector=default policy.authority=pass\r\n",
            "From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
        );
        let headers = parse_message(raw.as_bytes()).unwrap().headers;
        assert_eq!(headers.sender_verification, SenderVerification::Brand);
    }

    /// DMARC passes on an aligned SPF result too, which a sender using the
    /// same servers as the brand may get. A logo needs the brand's DKIM
    /// signature as well.
    #[test]
    fn bimi_without_an_aligned_dkim_pass_verifies_nothing() {
        for dkim in ["", "dkim=none; ", "dkim=pass header.d=attacker.example; "] {
            let raw = format!(
                "Authentication-Results: mx.example; {dkim}spf=pass smtp.mailfrom=brand.example; \
                 dmarc=pass header.from=brand.example; \
                 bimi=pass header.d=brand.example policy.authority=pass\r\n\
                 From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
            );
            assert_eq!(
                parse_message(raw.as_bytes())
                    .unwrap()
                    .headers
                    .sender_verification,
                SenderVerification::None,
                "{dkim}"
            );
        }
    }

    #[test]
    fn bimi_without_an_aligned_dmarc_pass_verifies_nothing() {
        for results in [
            "bimi=pass header.d=brand.example policy.authority=pass",
            "bimi=pass header.d=attacker.example policy.authority=pass; dmarc=fail header.from=brand.example",
            "dmarc=pass header.from=brand.example; bimi=pass header.d=attacker.example policy.authority=pass",
        ] {
            let raw = format!(
                "Authentication-Results: attacker.example; {results}\r\n\
                 From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
            );
            let headers = parse_message(raw.as_bytes()).unwrap().headers;
            assert!(
                !matches!(
                    headers.sender_verification,
                    SenderVerification::Brand | SenderVerification::Bimi
                ),
                "{results}"
            );
            let stamp = headers.authentication_stamp.unwrap();
            assert_eq!(stamp.authserv_id.as_deref(), Some("attacker.example"));
        }
        let raw = "From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody";
        assert!(
            parse_message(raw.as_bytes())
                .unwrap()
                .headers
                .authentication_stamp
                .is_none()
        );
    }

    #[test]
    fn aligned_dmarc_and_dkim_authenticate_the_visible_domain() {
        let raw = concat!(
            "Authentication-Results: mx.example; dkim=pass header.d=brand.example; ",
            "dmarc=pass header.from=brand.example\r\n",
            "From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
        );
        assert_eq!(
            parse_message(raw.as_bytes())
                .unwrap()
                .headers
                .sender_verification,
            SenderVerification::Domain
        );
    }

    #[test]
    fn a_dkim_identity_in_the_visible_domain_authenticates_it() {
        // As Gmail writes it, naming the signature by its identity alone.
        let gmail = concat!(
            "Authentication-Results: mx.google.com;\r\n",
            "       dkim=pass header.i=@brand.example header.s=selector1 header.b=NaHRSJOb;\r\n",
            "       spf=pass (google.com: domain of hello@brand.example designates 192.0.2.1 as permitted sender) smtp.mailfrom=hello@brand.example;\r\n",
            "       dmarc=pass (p=REJECT sp=REJECT dis=NONE) header.from=brand.example\r\n",
        );
        for (identity, verified) in [
            ("@brand.example", SenderVerification::Domain),
            ("hello@news.brand.example", SenderVerification::Domain),
            ("@attacker.example", SenderVerification::None),
            ("@evilbrand.example", SenderVerification::None),
            ("@", SenderVerification::None),
        ] {
            let raw = format!(
                "{}From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody",
                gmail.replace("@brand.example header.s", &format!("{identity} header.s"))
            );
            assert_eq!(
                parse_message(raw.as_bytes())
                    .unwrap()
                    .headers
                    .sender_verification,
                verified,
                "{identity}"
            );
        }
    }

    #[test]
    fn microsoft_compauth_pass_authenticates_sender() {
        let raw = concat!(
            "Authentication-Results: spf=pass smtp.mailfrom=sender.example; ",
            "dkim=none; dmarc=none; compauth=pass reason=109\r\n",
            "From: Sender <hello@sender.example>\r\nSubject: hi\r\n\r\nbody"
        );
        assert_eq!(
            parse_message(raw.as_bytes())
                .unwrap()
                .headers
                .sender_verification,
            SenderVerification::Microsoft
        );
    }

    #[test]
    fn spf_or_unaligned_dkim_never_earn_a_badge() {
        for authentication in [
            "spf=pass smtp.mailfrom=brand.example",
            "dmarc=pass header.from=brand.example; dkim=none",
            "dmarc=pass header.from=brand.example; dkim=pass header.d=attacker.example",
        ] {
            let raw = format!(
                "Authentication-Results: mx.example; {authentication}\r\nFrom: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
            );
            assert_eq!(
                parse_message(raw.as_bytes())
                    .unwrap()
                    .headers
                    .sender_verification,
                SenderVerification::None,
                "unexpected verification for {authentication}"
            );
        }
    }

    #[test]
    fn ignores_a_lower_forged_authentication_results_field() {
        let raw = concat!(
            "Authentication-Results: mx.receiver.example; dmarc=fail header.from=brand.example\r\n",
            "Authentication-Results: attacker.example; dkim=pass header.d=brand.example; ",
            "dmarc=pass header.from=brand.example; bimi=pass policy.authority=pass\r\n",
            "From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
        );
        let headers = parse_message(raw.as_bytes()).unwrap().headers;
        assert_eq!(headers.sender_verification, SenderVerification::None);
    }

    /// The topmost field of a message with `field` above another one.
    fn topmost_stamp(field: &str) -> AuthenticationStamp {
        let raw = format!(
            "Authentication-Results: {field}\r\n\
             Authentication-Results: below.example; dkim=pass header.d=example.com\r\n\
             From: a@example.com\r\nSubject: hi\r\n\r\nbody"
        );
        parse_message(raw.as_bytes())
            .unwrap()
            .headers
            .authentication_stamp
            .unwrap()
    }

    #[test]
    fn names_the_server_of_the_topmost_authentication_results_field() {
        let id = |field: &str| topmost_stamp(field).authserv_id;
        let named = |id: &str| Some(id.to_owned());
        assert_eq!(
            id("mx.google.com;\r\n       dkim=pass header.i=@example.com"),
            named("mx.google.com")
        );
        // A version may follow the name (RFC 8601 section 2.2).
        assert_eq!(
            id("MX.Microsoft.com 1; spf=pass smtp.mailfrom=example.com"),
            named("mx.microsoft.com")
        );
        assert_eq!(
            id("(the receiver) \"mx.example\"; dkim=pass"),
            named("mx.example")
        );
        // Microsoft's servers long opened theirs with a result.
        assert_eq!(
            id("spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=example.com; dmarc=pass"),
            None
        );
        // A field that doesn't read names no server.
        assert_eq!(id("mx.google.com example; dkim=pass"), named(""));
        assert_eq!(id("; dkim=pass"), named(""));
        assert_eq!(id("mx.google.com; dkim=pass (a"), named(""));
    }

    #[test]
    fn a_refolded_authentication_results_field_keeps_its_digests() {
        let digests = |field: &str| topmost_stamp(field).as_copied;
        let field = digests("mx.google.com; dkim=pass header.i=@example.com; dmarc=pass");
        assert_eq!(
            digests(concat!(
                "MX.Google.com;\r\n\tdkim=pass (good signature)\r\n",
                "  header.i=@Example.com; dmarc=pass"
            )),
            field
        );
        assert_ne!(
            digests("mx.google.com; dkim=pass header.i=@example.org; dmarc=pass"),
            field
        );
    }

    #[test]
    fn rejects_receiver_stamped_bimi_failure() {
        let raw = concat!(
            "Authentication-Results: mx.example; dmarc=fail header.from=brand.example; ",
            "bimi=fail header.d=brand.example\r\n",
            "From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
        );
        assert_eq!(
            parse_message(raw.as_bytes())
                .unwrap()
                .headers
                .sender_verification,
            SenderVerification::None
        );
    }

    #[test]
    fn does_not_mistake_bimi_pass_in_a_comment_for_a_result() {
        let raw = concat!(
            "Authentication-Results: mx.example; dmarc=pass header.from=brand.example ",
            "(upstream said; bimi=pass policy.authority=pass)\r\n",
            "From: Brand <hello@brand.example>\r\nSubject: hi\r\n\r\nbody"
        );
        assert_eq!(
            parse_message(raw.as_bytes())
                .unwrap()
                .headers
                .sender_verification,
            SenderVerification::None
        );
    }

    /// Newsletters follow their preview text with invisible characters, so
    /// that a mail list shows nothing of what comes after it.
    #[test]
    fn snippets_leave_out_invisible_filler() {
        let filler = "&#847; &zwnj; &nbsp; &#8199; &shy; &#65279; ".repeat(60);
        let html =
            format!("<div>Your order shipped</div><div>{filler}</div><p>It arrives on Friday.</p>");
        assert_eq!(
            make_html_snippet(&html),
            "Your order shipped It arrives on Friday."
        );
        assert_eq!(make_snippet(" \u{200C} \u{FEFF}\u{A0}\u{34F} "), "");
        // The Hangul filler, the empty Braille cell and a lone variation selector.
        assert_eq!(
            make_snippet("Sale \u{3164} \u{2800}\u{2800} \u{FE0F} today"),
            "Sale today"
        );
        // Within a word they belong to it: Persian, an emoji, a soft hyphen.
        for word in [
            "می\u{200C}خواهم",
            "👩\u{200D}💻",
            "❤\u{FE0F}",
            "🏴\u{E0067}\u{E0062}\u{E0073}\u{E0063}\u{E0074}\u{E007F}",
            "한\u{3164}글",
            "\u{200F}سلام!\u{200F}",
            "news\u{AD}letter",
        ] {
            assert_eq!(
                make_snippet(&format!("{word}  {word}")),
                format!("{word} {word}")
            );
        }
        assert_eq!(make_snippet(&"a ".repeat(200)).chars().count(), 140);
        assert_eq!(make_snippet(&"a".repeat(200)).chars().count(), 140);
    }

    #[test]
    fn html_snippets_extract_readable_text_without_double_decoding() {
        let html = "\n<div style=\"font-weight:bold\">Dear <b>Alice</b> &amp; Bob<br>Welcome</div><script>hidden()</script>";
        let snippet = make_html_snippet(html);
        assert_eq!(snippet, "Dear Alice & Bob Welcome");
        assert!(!snippet.contains("&#"));
        assert!(!snippet.contains("&lt;"));
        assert!(!snippet.contains('<'));
        assert!(!snippet.contains("hidden"));

        // Only one HTML entity layer is decoded. This preserves text that is
        // intentionally displaying the literal string "&lt;div&gt;".
        assert_eq!(
            make_html_snippet("<div>&amp;lt;div&amp;gt;</div>"),
            "&lt;div&gt;"
        );
        assert_eq!(make_snippet("2 < 3 &amp; 4"), "2 < 3 &amp; 4");
        assert_eq!(
            make_body_snippet(Some("\r\n\t"), Some("<p>HTML fallback</p>")),
            "HTML fallback"
        );
    }

    #[test]
    fn html_only_mail_keeps_its_words_apart() {
        // As a Google Scholar alert comes: no plain part, a style sheet with
        // a type in a head with a language, and blocks with nothing between.
        let raw = "From: Scholar Alerts <alerts@scholar.example>\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: text/html; charset=utf-8\r\n\
            \r\n\
            <html><head lang=\"en\"><style type=\"text/css\">.gse{padding:0}</style></head>\
            <body><h3>Sparse attention</h3><div>A Smith&nbsp;- arXiv, 2026</div>\
            <table><tr><td>Save</td><td>Twitter</td></tr></table></body></html>";
        let parsed = parse_message(raw.as_bytes()).unwrap();
        assert_eq!(
            parsed.text.as_deref(),
            Some("Sparse attention\nA Smith\u{a0}- arXiv, 2026\nSave Twitter\n")
        );
        assert_eq!(
            parsed.snippet,
            "Sparse attention A Smith - arXiv, 2026 Save Twitter"
        );
        assert_eq!(
            make_html_snippet("<div>New articles</div><div>Citations</div>"),
            "New articles Citations"
        );
    }

    #[test]
    fn sanitizing_html_keeps_css_but_removes_scripts() {
        let cleaned = sanitize_html(
            r#"<style>body { font-family: Georgia, serif; }</style><script>alert(1)</script><p>Mail</p>"#,
        );

        assert!(
            cleaned.contains("font-family: Georgia"),
            "cleaned: {cleaned}"
        );
        assert!(!cleaned.contains("<script"), "cleaned: {cleaned}");
        assert!(!cleaned.contains("alert(1)"), "cleaned: {cleaned}");
        assert!(cleaned.contains("<p>Mail</p>"), "cleaned: {cleaned}");
    }

    #[test]
    fn sanitizing_html_drops_data_links_and_refreshes() {
        let cleaned = sanitize_html(
            "<html><head><meta http-equiv=\"refresh\" content=\"0;url=https://evil.example\">\
             <meta name=\"viewport\" content=\"width=device-width\"></head><body>\
             <a href=\"data:text/html,<p>Sign in</p>\">One</a>\
             <a href=\" \tDa\nTa:text/html,x\">Two</a>\
             <a href=\"https://example.com/data:x\">Three</a>\
             <a href=\"webcal://example.com/games.ics\">Four</a>\
             <img src=\"data:image/png;base64,iVBORw0KGgo=\" alt=\"Logo\"></body></html>",
        );
        // Without `http-equiv` the refresh's content is inert text.
        assert!(!cleaned.contains("http-equiv"), "cleaned: {cleaned}");
        assert!(cleaned.contains("name=\"viewport\""), "cleaned: {cleaned}");
        assert!(!cleaned.contains("text/html"), "cleaned: {cleaned}");
        assert!(cleaned.contains(">One</a>"), "cleaned: {cleaned}");
        assert!(cleaned.contains(">Two</a>"), "cleaned: {cleaned}");
        assert!(
            cleaned.contains("href=\"https://example.com/data:x\""),
            "cleaned: {cleaned}"
        );
        assert!(
            cleaned.contains("href=\"webcal://example.com/games.ics\""),
            "cleaned: {cleaned}"
        );
        assert!(
            cleaned.contains("src=\"data:image/png;base64,iVBORw0KGgo=\""),
            "cleaned: {cleaned}"
        );
    }

    #[test]
    fn document_tag_scan_preserves_case_boundaries_and_quoted_angles() {
        let html = "é界<HTML class='a'><HEAD><TITLE>x</TITLE></HEAD><bodyguard>skip</bodyguard><BoDy data-test='>'>👩‍🚀</bOdY></HTML>";
        let body = html_document_section(html, "body").unwrap();
        assert_eq!(body.attributes, " data-test='>'");
        assert_eq!(body.content, "👩‍🚀");
        assert_eq!(
            html_document_section(html, "head").unwrap().content,
            "<TITLE>x</TITLE>"
        );
        assert!(html_document_section("<bodyguard>x</bodyguard>", "body").is_none());
        assert_eq!(
            html_document_section("<BODY>unterminated é", "body")
                .unwrap()
                .content,
            "unterminated é"
        );
        assert!(find_html_tag("é<body>x</body>", "body", 1, false).is_some());
    }

    #[test]
    fn sanitizing_complete_html_preserves_document_css_boundary_and_safe_hooks() {
        let cleaned = sanitize_html(
            r#"<!doctype html><html class="mail" style="margin:0"><head>
                <title>Preview metadata</title>
                <meta name="viewport" content="width=device-width">
                <style>.hidden{display:none}.content{height:40px}</style>
                <script>document.body.remove()</script>
            </head><body id="message" class="campaign" style="margin:0" onload="steal()">
                <span class="hidden">Hidden preview</span><div class="content">Visible body</div>
            </body></html>"#,
        );

        assert!(cleaned.starts_with("<html"), "cleaned: {cleaned}");
        assert!(cleaned.contains("<head>"), "cleaned: {cleaned}");
        assert!(
            cleaned.contains("<title>Preview metadata</title>"),
            "cleaned: {cleaned}"
        );
        assert!(cleaned.contains("class=\"hidden\""), "cleaned: {cleaned}");
        assert!(cleaned.contains("id=\"message\""), "cleaned: {cleaned}");
        assert!(cleaned.contains("class=\"campaign\""), "cleaned: {cleaned}");
        assert!(cleaned.contains("style=\"margin:0\""), "cleaned: {cleaned}");
        assert!(!cleaned.contains("onload"), "cleaned: {cleaned}");
        assert!(!cleaned.contains("document.body"), "cleaned: {cleaned}");
        assert!(!cleaned.contains("steal()"), "cleaned: {cleaned}");
        assert!(
            cleaned.find("</head>").expect("head should close")
                < cleaned
                    .find("Hidden preview")
                    .expect("body should follow head"),
            "cleaned: {cleaned}"
        );
    }

    #[test]
    fn a_head_left_open_ends_where_the_body_begins() {
        // The end tag of a head is optional, and some mail leaves it out.
        let cleaned = sanitize_html(
            "<html><head><title>Receipt</title><style>.total{font-weight:bold}</style>\
             <body class=\"mail\"><p class=\"total\">Total 12.00</p></body></html>",
        );
        assert_eq!(
            cleaned,
            "<html><head><title>Receipt</title><style>.total{font-weight:bold}</style></head>\
             <body class=\"mail\"><p class=\"total\">Total 12.00</p></body></html>"
        );
    }

    #[test]
    fn what_comes_after_the_end_of_the_body_is_kept() {
        let body = |html: &str| {
            let cleaned = sanitize_html(html);
            let content = cleaned.strip_suffix("</body></html>").unwrap();
            let (_, content) = content.split_once("<body>").unwrap();
            assert!(!content.contains("body"), "cleaned: {cleaned}");
            content.to_owned()
        };
        for (html, expected) in [
            // A footer that a server added.
            (
                "<html><body><p>Hello</p></body></html><p>Sent to the list</p>",
                "<p>Hello</p><p>Sent to the list</p>",
            ),
            (
                "<html><body><p>Hello</p></body>Sent to the list</html>",
                "<p>Hello</p>Sent to the list",
            ),
            // A whole document quoted in the middle.
            (
                "<html><body><p>Yes</p><blockquote><html><head></head><body><p>Lunch?</p></body>\
                 </html></blockquote><p>Ana</p></body></html>",
                "<p>Yes</p><blockquote><p>Lunch?</p></blockquote><p>Ana</p>",
            ),
            // One after the end.
            (
                "<html><body><p>Yes</p></body></html><!DOCTYPE html><html><head><style>p{margin:0}\
                 </style></head><BODY class=\"mail\"><p>Lunch?</p></BODY></html>",
                "<p>Yes</p><style>p{margin:0}</style><p>Lunch?</p>",
            ),
            // The words where they are no tag.
            (
                "<html><body><!-- </body> --><p>One</p></body></html><p>Two</p>",
                "<p>One</p><p>Two</p>",
            ),
            (
                "<html><body><p onclick=\"'</body>'\">One</p><script>'</body>'</script><p>Two</p>\
                 </body></html>",
                "<p>One</p><p>Two</p>",
            ),
            ("<html><body><p>One</p><p>Two</p>", "<p>One</p><p>Two</p>"),
        ] {
            assert_eq!(body(html), expected, "{html}");
        }
        // In the text of an attribute, and in a text.
        let cleaned = sanitize_html(
            "<html><body><img alt=\"</body>\"><p>&lt;/body&gt;</p><p>Two</p></body></html>",
        );
        assert!(cleaned.contains("<p>&lt;/body&gt;</p><p>Two</p></body></html>"));
        assert_eq!(cleaned.matches("<p>").count(), 2, "cleaned: {cleaned}");
    }

    #[test]
    fn what_comes_after_the_end_of_the_body_is_cleaned() {
        let cleaned = sanitize_html(
            "<html><body><p>Hello</p></body></html><script>go()</script>\
             <p onclick=\"go()\">Footer</p><a href=\"javascript:go()\">Link</a>\
             <iframe src=\"https://example.com\"></iframe>",
        );
        assert!(cleaned.contains("<p>Footer</p>"), "cleaned: {cleaned}");
        for left_out in ["go()", "script", "iframe"] {
            assert!(!cleaned.contains(left_out), "cleaned: {cleaned}");
        }
    }

    #[test]
    fn a_message_reads_to_its_end_after_the_end_of_the_body() {
        let raw = "Subject: Lunch\r\nMIME-Version: 1.0\r\n\
            Content-Type: text/html; charset=utf-8\r\n\r\n\
            <html><head><title>Mail</title></head><body>Yes</body></html>\
            <html><head><title>Mail</title></head><body><p>Lunch?</p></body></html>";
        let parsed = parse_message(raw.as_bytes()).unwrap();
        assert_eq!(parsed.snippet, "Yes Lunch?");
        let html = parsed.html.unwrap();
        assert_eq!(make_html_snippet(&html), "Yes Lunch?");
        // Cleaned once more, as a quote is, it stays the same.
        assert_eq!(sanitize_html(&html), html);
    }

    #[test]
    fn many_ends_of_a_body_take_no_longer_than_other_tags() {
        // The shortest of three, as other work can hold one of them up.
        let time = |html: &str| {
            let run = |_| {
                let started = std::time::Instant::now();
                let cleaned = sanitize_html(html);
                assert_eq!(cleaned.matches("line").count(), 40_000);
                started.elapsed()
            };
            (0..3).map(run).min().unwrap()
        };
        let long = |end: &str| {
            let line = format!("<p>line</p>{end}");
            format!("<html><body>{}", line.repeat(40_000))
        };
        let (other, ends) = (time(&long("</span></div>")), time(&long("</body></html>")));
        assert!(ends < other * 8, "{ends:?} against {other:?}");
    }

    #[test]
    fn the_copy_of_a_body_a_head_left_open_held_is_found() {
        let html = "<html><head><title>Receipt</title><style>.total{font-weight:bold}</style>\n\
             <body class=\"mail\">\n<p class=\"total\">Total 12.00</p>\n</body>\n</html>\n";
        // As it was kept before: its head read to the end of the document.
        let body = html_document_section(html, "body").unwrap();
        let kept = format!(
            "<html><head>{}</head><body{}>{}</body></html>",
            clean(&html[html.find("<head>").unwrap() + "<head>".len()..]).unwrap(),
            sanitize_container_attributes(body.attributes, &BODY_SANITIZER),
            clean(body.content).unwrap(),
        );
        assert_eq!(kept.matches("Total 12.00").count(), 2, "{kept}");
        let mut repaired = kept.clone();
        repaired.replace_range(body_copied_into_head(&kept).unwrap(), "");
        // The line breaks after the end of the body are the body's as well now.
        let without_end = |html: &str| {
            let content = html.strip_suffix("</body></html>").unwrap();
            content.trim_end().to_owned()
        };
        assert_eq!(without_end(&repaired), without_end(&sanitize_html(html)));
        // A head with its own content alone holds no copy.
        assert_eq!(body_copied_into_head(&repaired), None);
        assert_eq!(
            body_copied_into_head(&sanitize_html(
                "<html><head><title>Total 12.00</title></head><body>Total 12.00</body></html>"
            )),
            None
        );
        assert_eq!(body_copied_into_head(&sanitize_html("<p>Total</p>")), None);
    }

    #[test]
    fn sanitizing_html_keeps_text_direction() {
        let cleaned = sanitize_html(
            r#"<html dir="rtl"><body dir="rtl"><p dir="rtl">שלום</p><div dir="ltr">Hello</div><span dir="auto">x</span></body></html>"#,
        );

        assert!(
            cleaned.starts_with(r#"<html dir="rtl">"#),
            "cleaned: {cleaned}"
        );
        assert!(
            cleaned.contains(r#"<body dir="rtl">"#),
            "cleaned: {cleaned}"
        );
        assert!(cleaned.contains(r#"<p dir="rtl">"#), "cleaned: {cleaned}");
        assert!(cleaned.contains(r#"<div dir="ltr">"#), "cleaned: {cleaned}");
        assert!(
            cleaned.contains(r#"<span dir="auto">"#),
            "cleaned: {cleaned}"
        );
    }

    #[test]
    fn sanitizing_html_keeps_automatic_direction_and_isolation_without_active_content() {
        let cleaned = sanitize_html(
            r#"<div dir="auto"><bdi>Ada</bdi> مرحباً (<a href="mailto:ada@example.org" dir="ltr" onclick="bad()">ada@example.org!</a>)<script>bad()</script></div>"#,
        );
        assert!(
            cleaned.contains(r#"<div dir="auto"><bdi>Ada</bdi> مرحباً ("#),
            "{cleaned}"
        );
        assert!(
            cleaned.contains(r#"href="mailto:ada@example.org""#),
            "{cleaned}"
        );
        assert!(cleaned.contains(r#"dir="ltr""#), "{cleaned}");
        assert!(!cleaned.contains("bad()"), "{cleaned}");
    }

    #[test]
    fn sanitizing_html_keeps_presentational_attributes_browsers_render() {
        let cleaned = sanitize_html(
            r##"<html><body text="#333333" background="https://example.com/bg.png" leftmargin="0" topmargin="0" marginwidth="0" marginheight="0" link="#00f" onload="x()">
            <table background="cid:bg@mail" frame="box" rules="all" bordercolor="red"><tr background="https://e.com/r.png"><td nowrap background="data:image/png;base64,AAAA">a</td><th nowrap>b</th></tr></table>
            <hr noshade size="1" color="#ccc"><br clear="all"><img src="https://e.com/i.png" hspace="10" vspace="5" align="left">
            <ol type="a" start="3" reversed><li type="I" value="7">x</li></ol><ul type="square"><li>y</li></ul>
            <div type="x" value="y" nowrap background="https://e.com/d.png">d</div>
            </body></html>"##,
        );
        for kept in [
            r##"<body text="#333333" background="https://example.com/bg.png" leftmargin="0" topmargin="0" marginwidth="0" marginheight="0">"##,
            r#"<table background="cid:bg@mail" frame="box" rules="all">"#,
            r#"<tr background="https://e.com/r.png">"#,
            r#"<td nowrap="" background="data:image/png;base64,AAAA">"#,
            r#"<th nowrap="">"#,
            r##"<hr noshade="" size="1" color="#ccc">"##,
            r#"<br clear="all">"#,
            r#"hspace="10""#,
            r#"vspace="5""#,
            r#"<ol type="a" start="3" reversed="">"#,
            r#"<li type="I" value="7">"#,
            r#"<ul type="square">"#,
            "<div>d</div>",
        ] {
            assert!(cleaned.contains(kept), "{kept} missing in {cleaned}");
        }
        for dropped in ["bordercolor", "onload", "link="] {
            assert!(!cleaned.contains(dropped), "{dropped} kept in {cleaned}");
        }
    }

    #[test]
    fn sanitizing_html_keeps_the_boxes_browsers_render() {
        let cleaned = sanitize_html(
            r#"<main style="max-width:600px"><section class="hero" style="padding:24px">Hi <big>big</big> <nobr>no break</nobr></section><address>Street 1</address><dir><li>a</li></dir><menu><li>b</li></menu></main>"#,
        );
        for kept in [
            r#"<main style="max-width:600px">"#,
            r#"<section class="hero" style="padding:24px">"#,
            "<big>big</big>",
            "<nobr>no break</nobr>",
            "<address>Street 1</address>",
            "<dir><li>a</li></dir>",
            "<menu><li>b</li></menu>",
        ] {
            assert!(cleaned.contains(kept), "{kept} missing in {cleaned}");
        }
    }

    #[test]
    fn background_urls_keep_only_mail_schemes() {
        let cleaned = sanitize_html(
            r#"<table background="javascript:alert(1)"><tr><td background="vbscript:x">a</td><td background="images/bg.png">b</td></tr></table>"#,
        );
        assert!(!cleaned.contains("javascript:"), "cleaned: {cleaned}");
        assert!(!cleaned.contains("vbscript:"), "cleaned: {cleaned}");
        assert!(
            cleaned.contains(r#"<td background="images/bg.png">"#),
            "cleaned: {cleaned}"
        );
        assert!(is_mail_url("cid:part1@mail"));
        assert!(!is_mail_url("file:///etc/passwd"));
    }

    #[test]
    fn sanitizing_html_keeps_collapsible_sections() {
        let cleaned = sanitize_html(
            r#"<details open name="faq" ontoggle="steal()"><summary>Question</summary><p>Answer</p></details><details><summary><h3>Changelog</h3></summary><ul><li>Fix</li></ul></details>"#,
        );

        assert!(
            cleaned.contains(
                r#"<details open="" name="faq"><summary>Question</summary><p>Answer</p></details>"#
            ),
            "cleaned: {cleaned}"
        );
        assert!(
            cleaned.contains(
                "<details><summary><h3>Changelog</h3></summary><ul><li>Fix</li></ul></details>"
            ),
            "cleaned: {cleaned}"
        );
        assert!(!cleaned.contains("ontoggle"), "cleaned: {cleaned}");
    }

    #[test]
    fn sanitizing_html_keeps_anchor_names() {
        let cleaned = sanitize_html(
            r##"<a href="#part2">Part 2</a><p>One</p><a name="part2"></a><h2>Part 2</h2>"##,
        );
        assert!(
            cleaned.contains(r#"<a name="part2" "#),
            "cleaned: {cleaned}"
        );
    }

    #[test]
    fn importance_reads_outlooks_header_first_then_the_others() {
        assert_eq!(
            importance(Some("High"), Some("5"), None, None),
            Importance::High
        );
        assert_eq!(
            importance(None, Some("1 (Highest)"), None, None),
            Importance::High
        );
        assert_eq!(
            importance(None, Some(" 4 (Low)"), None, None),
            Importance::Low
        );
        assert_eq!(
            importance(None, Some("3"), Some("High"), None),
            Importance::Normal
        );
        assert_eq!(importance(None, None, Some("low"), None), Importance::Low);
        assert_eq!(
            importance(None, None, None, Some("non-urgent")),
            Importance::Low
        );
        assert_eq!(
            importance(None, None, None, Some("Urgent")),
            Importance::High
        );
        assert_eq!(
            importance(Some("soon"), Some("x"), None, None),
            Importance::Normal
        );
        let headers =
            parse_header_block(b"Subject: Now\r\nX-Priority: 1 (Highest)\r\n\r\n").unwrap();
        assert_eq!(headers.importance, Importance::High);
    }

    #[test]
    fn the_topmost_received_field_dates_the_arrival() {
        let headers = parse_header_block(
            b"Received: from mx.example.net by mail.example.org with LMTP;\r\n \
              Tue, 15 Dec 2026 10:00:05 +0100\r\n\
              Received: from sender.example.com by mx.example.net;\r\n \
              Mon, 14 Dec 2026 09:00:00 +0000\r\n\
              Date: Sun, 13 Dec 2026 08:00:00 +0000\r\n\
              Subject: Late\r\n\r\n",
        )
        .unwrap();
        assert_eq!(headers.received_ms, Some(1_797_325_205_000));
        assert_eq!(headers.date_ms, Some(1_797_148_800_000));
        // A message that never passed a server records no arrival.
        let headers = parse_header_block(b"Subject: Draft\r\n\r\n").unwrap();
        assert_eq!(headers.received_ms, None);
    }

    #[test]
    fn importance_goes_out_for_outlook_and_thunderbird_alike() {
        let high = OutgoingMessage {
            importance: Importance::High,
            ..outgoing("Hi", None)
        };
        let text = String::from_utf8(build_message(&high).unwrap().1).unwrap();
        assert!(text.contains("Importance: High\r\n"), "{text}");
        assert!(text.contains("X-Priority: 2 (High)\r\n"), "{text}");
        let low = OutgoingMessage {
            importance: Importance::Low,
            ..outgoing("Hi", None)
        };
        let text = String::from_utf8(build_message(&low).unwrap().1).unwrap();
        assert!(text.contains("Importance: Low\r\n") && text.contains("X-Priority: 4 (Low)\r\n"));
        let text = String::from_utf8(build_message(&outgoing("Hi", None)).unwrap().1).unwrap();
        assert!(!text.contains("Importance") && !text.contains("X-Priority"));
    }

    #[test]
    fn a_message_asks_for_a_read_receipt_at_the_address_given() {
        let me = [Address {
            name: Some("Me".into()),
            email: "me@example.com".into(),
        }];
        let asking = OutgoingMessage {
            receipt_to: &me,
            ..outgoing("Hi", None)
        };
        let (_, raw) = build_message(&asking).unwrap();
        let text = String::from_utf8(raw).unwrap();
        let header = text
            .lines()
            .find(|line| line.starts_with("Disposition-Notification-To: "))
            .unwrap_or_default();
        assert!(header.ends_with("<me@example.com>"), "{text}");
        let (_, raw) = build_message(&outgoing("Hi", None)).unwrap();
        assert!(
            !String::from_utf8(raw)
                .unwrap()
                .contains("Disposition-Notification-To")
        );
    }

    #[test]
    fn an_address_goes_out_only_when_each_part_is_whole() {
        for email in [
            "a@x.test",
            "a..b@x.test",
            "a.@x.test",
            "o'neil+list=x@x.test",
            "zoë@bücher.test",
            r#""a b"@x.test"#,
            r#""a\"b"@x.test"#,
            r#""a\\"@x.test"#,
            r#""a@b"@x.test"#,
            r#""a,b"@x.test"#,
            r#""a;b:c"@x.test"#,
            "a@[192.0.2.1]",
            "a@[IPv6:2001:db8::1]",
        ] {
            assert!(super::plain_address(email), "{email}");
        }
        for email in [
            r#""a"b"@x.test"#,
            r#""a\"@x.test"#,
            r#"""@x.test"#,
            r#"""""@x.test"#,
            r#""a>b"@x.test"#,
            r#""a\>b"@x.test"#,
            r#""a<b"@x.test"#,
            r#""a(b"@x.test"#,
            r#""a\(b"@x.test"#,
            r#""a)b"@x.test"#,
            r#""a@x.test"#,
            r#"a"@x.test"#,
            r#"a"b"@x.test"#,
            "a(b@x.test",
            "a)b@x.test",
            "a[b@x.test",
            "a]b@x.test",
            "a:b@x.test",
            r"a\b@x.test",
            "a@b@x.test",
            "a b@x.test",
            "a@x.test(b",
            "a@x:test",
            "a@[192.0.2.1",
            "a@[]",
            "a@",
            "@x.test",
            "a",
        ] {
            assert!(!super::plain_address(email), "{email}");
        }
    }

    /// Names with letters outside ASCII and punctuation.
    const NAMES: [&str; 3] = [
        "Jörg \"JJ\" Bücher",
        "Müller, Anna (Büro)",
        "Zoë \"Zo\" Smith, Sales (Berlin)",
    ];

    /// Each address in the header field `field` of `raw` has its name in one
    /// encoded word, without quotation marks around it or signs in it that
    /// RFC 2047 section 5 (3) doesn't allow in a name.
    fn assert_encoded_names(raw: &[u8], field: &str, count: usize) {
        let text = String::from_utf8(raw.to_vec()).unwrap();
        let (headers, _) = text.split_once("\r\n\r\n").unwrap();
        let headers = headers.replace("\r\n\t", " ").replace("\r\n ", " ");
        let start = format!("{field}: ");
        let value = headers
            .lines()
            .find_map(|line| line.strip_prefix(start.as_str()))
            .unwrap_or_else(|| panic!("no {field} in {headers}"));
        let entries: Vec<_> = value.split(',').map(str::trim).collect();
        assert_eq!(entries.len(), count, "{field}: {value}");
        for entry in entries {
            let (name, address) = entry.split_once(' ').unwrap();
            assert!(
                address.starts_with('<') && address.ends_with("@example.com>"),
                "{field}: {value}"
            );
            let word = name
                .strip_prefix("=?utf-8?")
                .and_then(|word| word.strip_suffix("?="))
                .unwrap_or_else(|| panic!("{field}: {value}"));
            assert!(!word.contains(['"', '<', '>', ',', '(', ')']), "{value}");
        }
    }

    #[test]
    fn names_with_accents_and_signs_go_out_as_encoded_words() {
        let people = NAMES.map(|name| Address {
            name: Some(name.into()),
            email: "someone@example.com".into(),
        });
        for person in &people {
            let one = std::slice::from_ref(person);
            let (_, raw) = build_message(&OutgoingMessage {
                from: person.clone(),
                reply_to: Some(person.clone()),
                to: &people,
                cc: one,
                bcc: one,
                receipt_to: one,
                ..outgoing("Hi", None)
            })
            .unwrap();
            assert_encoded_names(&raw, "To", NAMES.len());
            for field in [
                "From",
                "Reply-To",
                "Cc",
                "Bcc",
                "Disposition-Notification-To",
            ] {
                assert_encoded_names(&raw, field, 1);
            }
            let headers = parse_header_block(&raw).unwrap();
            assert_eq!(headers.from.as_ref(), Some(person));
            assert_eq!(headers.to, people);
            for read in [&headers.reply_to, &headers.cc, &headers.bcc] {
                assert_eq!(read, one);
            }

            let (_, raw) = build_read_receipt(&ReadReceipt {
                recipient: person,
                to: one,
                original_subject: "Plan",
                original_message_id: None,
                user_agreed: true,
                reporting_domain: "example.com",
            })
            .unwrap();
            assert_encoded_names(&raw, "From", 1);
            assert_encoded_names(&raw, "To", 1);
            let headers = parse_header_block(&raw).unwrap();
            assert_eq!(headers.from.as_ref(), Some(person));
            assert_eq!(headers.to, one);
        }
    }

    /// An empty name would go out as `""`, for everyone to see (#1519).
    #[test]
    fn an_address_without_a_name_goes_out_alone() {
        let header = |raw: &[u8], field: &str| {
            // A long one goes on in the next line.
            let text = std::str::from_utf8(raw).unwrap().replace("\r\n\t", "");
            let start = format!("{field}: ");
            let line = text.lines().find_map(|line| line.strip_prefix(&start));
            line.unwrap_or_default().to_owned()
        };
        let mut wrong = Vec::new();
        for name in [None, Some(""), Some("  ")] {
            let person = |email: &str| Address {
                name: name.map(str::to_owned),
                email: email.into(),
            };
            let me = person("me@example.com");
            let two = [person("ana@example.com"), person("bo@example.com")];
            let (_, message) = build_message(&OutgoingMessage {
                from: me.clone(),
                reply_to: Some(me.clone()),
                to: &two,
                cc: &two,
                bcc: &two,
                receipt_to: &two,
                ..outgoing("Hi", None)
            })
            .unwrap();
            let (_, receipt) = build_read_receipt(&ReadReceipt {
                recipient: &me,
                to: &two,
                original_subject: "Plan",
                original_message_id: None,
                user_agreed: true,
                reporting_domain: "example.com",
            })
            .unwrap();
            let one = "<me@example.com>";
            let both = "<ana@example.com>, <bo@example.com>";
            for (raw, field, expected) in [
                (&message, "From", one),
                (&message, "Reply-To", one),
                (&message, "To", both),
                (&message, "Cc", both),
                (&message, "Bcc", both),
                (&message, "Disposition-Notification-To", both),
                (&receipt, "From", one),
                (&receipt, "To", both),
            ] {
                let found = header(raw, field);
                if found != expected {
                    wrong.push(format!("{name:?} {field}: {found}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn base64_goes_in_lines_of_76_characters() {
        use base64::Engine as _;
        let bytes: Vec<u8> = (0..=255).cycle().take(200).collect();
        let lines = base64_lines(&bytes);
        assert!(lines.lines().all(|line| line.len() <= 76), "{lines}");
        assert!(lines.lines().count() > 1 && !lines.replace("\r\n", "").contains('\n'));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(lines.replace("\r\n", ""))
                .unwrap(),
            bytes
        );
    }

    #[test]
    fn a_message_only_to_bcc_says_its_recipients_are_undisclosed() {
        let people = [Address {
            name: Some("Grace".into()),
            email: "grace@example.com".into(),
        }];
        let to_header = |message: OutgoingMessage| {
            let (_, raw) = build_message(&message).unwrap();
            let text = String::from_utf8(raw).unwrap();
            text.lines()
                .find(|line| line.starts_with("To: "))
                .map(str::to_owned)
        };
        let blind = || OutgoingMessage {
            bcc: &people,
            ..outgoing("Hi", None)
        };
        assert_eq!(
            to_header(blind()).as_deref(),
            Some("To: undisclosed-recipients:;")
        );
        let (_, raw) = build_message(&blind()).unwrap();
        let headers = parse_header_block(&raw).unwrap();
        assert!(
            headers.to.is_empty(),
            "the group holds no one: {:?}",
            headers.to
        );
        assert_eq!(headers.bcc.len(), 1);

        // Anyone in To or Cc is shown instead, and a message to no one says nothing.
        assert_eq!(
            to_header(OutgoingMessage {
                cc: &people,
                ..blind()
            }),
            None
        );
        assert_eq!(
            to_header(OutgoingMessage {
                to: &people,
                ..blind()
            })
            .as_deref(),
            Some("To: \"Grace\" <grace@example.com>")
        );
        assert_eq!(to_header(outgoing("Hi", None)), None);
    }

    fn outgoing<'a>(text: &'a str, html: Option<&'a str>) -> OutgoingMessage<'a> {
        OutgoingMessage {
            from: Address {
                name: Some("Me".into()),
                email: "me@example.com".into(),
            },
            reply_to: None,
            to: &[],
            cc: &[],
            bcc: &[],
            subject: "s",
            body_text: text,
            body_html: html,
            in_reply_to: None,
            references: &[],
            message_id: None,
            message_id_domain: "example.com",
            attachments: Vec::new(),
            receipt_to: &[],
            importance: Importance::Normal,
        }
    }

    #[test]
    fn reads_flowed_messages_back_into_paragraphs() {
        let raw = "From: a@example.com\r\nSubject: Hi\r\n\
                   Content-Type: text/plain; charset=utf-8; format=flowed; delsp=yes\r\n\r\n\
                   A paragraph that wraps mid wo \r\nrd and  \r\ngoes on.\r\n\
                   > Quoted text that  \r\n> flows\r\n";
        let parsed = parse_message(raw.as_bytes()).unwrap();
        assert_eq!(
            parsed.text.as_deref(),
            Some("A paragraph that wraps mid word and goes on.\r\n> Quoted text that flows\r\n")
        );
    }

    #[test]
    fn text_goes_out_flowed() {
        let text = "word ".repeat(40);
        let text = text.trim_end();
        let (_, raw) = build_message(&outgoing(text, None)).unwrap();
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let content_type = message.text_part(0).unwrap().content_type().unwrap();
        assert_eq!(content_type.attribute("charset"), Some("utf-8"));
        assert_eq!(content_type.attribute("format"), Some("flowed"));
        assert_eq!(content_type.attribute("delsp"), Some("no"));
        let written = String::from_utf8(raw.clone()).unwrap();
        let (_, body) = written.split_once("\r\n\r\n").unwrap();
        assert!(
            written.contains("Content-Transfer-Encoding: 7bit\r\n"),
            "{written}"
        );
        assert!(body.split("\r\n").all(|line| line.len() <= 72), "{body}");
        assert_eq!(parse_message(&raw).unwrap().text.as_deref(), Some(text));

        // Beyond ASCII it goes as 8bit, not quoted-printable (RFC 3676
        // section 4.2).
        let (_, raw) = build_message(&outgoing("Grüße aus Berlin", None)).unwrap();
        let written = String::from_utf8(raw).unwrap();
        assert!(
            written.contains("Content-Transfer-Encoding: 8bit\r\n\r\nGrüße aus Berlin"),
            "{written}"
        );

        // So does the text beside HTML.
        let (_, raw) = build_message(&outgoing(text, Some("<p>rich</p>"))).unwrap();
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let content_type = message.text_part(0).unwrap().content_type().unwrap();
        assert_eq!(content_type.attribute("format"), Some("flowed"));
        let parsed = parse_message(&raw).unwrap();
        assert_eq!(parsed.text.as_deref().map(str::trim_end), Some(text));
    }

    #[test]
    fn html_body_builds_multipart_alternative() {
        let (_, raw) = build_message(&outgoing("plain", Some("<b>rich</b>"))).unwrap();
        let s = String::from_utf8_lossy(&raw);
        assert!(s.contains("multipart/alternative"), "raw:\n{s}");
        assert!(s.contains("text/html"));
        assert!(s.contains("text/plain"));
    }

    const ANSWER: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:evt-1@example.com\r\nSEQUENCE:0\r\nORGANIZER:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn part_types(raw: &[u8]) -> Vec<String> {
        let message = mail_parser::MessageParser::default().parse(raw).unwrap();
        message
            .parts
            .iter()
            .map(|part| {
                let content_type = part.content_type().unwrap();
                let mut kind = format!(
                    "{}/{}",
                    content_type.ctype(),
                    content_type.subtype().unwrap_or_default()
                );
                for name in ["method", "charset", "name"] {
                    if let Some(value) = content_type.attribute(name) {
                        kind.push_str(&format!(";{name}={value}"));
                    }
                }
                kind.to_ascii_lowercase()
            })
            .collect()
    }

    #[test]
    fn a_calendar_part_goes_out_as_an_imip_message() {
        let mut message = outgoing("Accepted: Design review", None);
        message.attachments = vec![
            OutgoingAttachment {
                filename: "invite.ics".into(),
                mime_type: "text/calendar; method=reply; charset=UTF-8".into(),
                bytes: ANSWER.as_bytes().to_vec(),
            },
            OutgoingAttachment {
                filename: "agenda.pdf".into(),
                mime_type: "application/pdf".into(),
                bytes: b"%PDF-1.7".to_vec(),
            },
        ];
        let (_, raw) = build_message(&message).unwrap();
        // RFC 6047 §2.4: the method parameter matches METHOD, and the text
        // stands in for mail programs that don't read calendars.
        assert_eq!(
            part_types(&raw),
            [
                "multipart/mixed",
                "multipart/alternative",
                "text/plain;charset=utf-8",
                "text/calendar;method=reply;charset=utf-8",
                "application/ics;name=invite.ics",
                "application/pdf",
            ]
        );
        let parsed = parse_message(&raw).unwrap();
        assert_eq!(
            parsed.calendar_parts.len(),
            1,
            "the attached copy isn't read twice"
        );
        assert!(parsed.calendar_parts[0].contains("UID:evt-1@example.com"));
        assert_eq!(parsed.text.as_deref(), Some("Accepted: Design review"));
    }

    #[test]
    fn attached_messages_go_in_unencoded() {
        let original = "From: Ana <ana@example.org>\nTo: me@example.com\nSubject: Café plans\n\
                        Content-Type: text/plain; charset=utf-8\n\nSee you at the café.\n";
        // Plain text, HTML, and HTML with pictures of its own put their parts together each
        // their own way.
        let picture = "<p>Here it is</p><img src=\"data:image/png;base64,AAE=\">";
        for html in [None, Some("<p>Here it is</p>"), Some(picture)] {
            let mut message = outgoing("Here it is", html);
            message.attachments.push(OutgoingAttachment {
                filename: "Café plans.eml".into(),
                mime_type: "message/rfc822".into(),
                bytes: original.as_bytes().to_vec(),
            });
            let (_, raw) = build_message(&message).unwrap();
            let text = String::from_utf8_lossy(&raw);
            // RFC 2046 lets a message/rfc822 body be only 7bit, 8bit or binary, and mail
            // carries its lines ending in CRLF.
            assert!(text.contains("Subject: Café plans\r\n"), "{text}");
            assert!(text.contains("\r\n\r\nSee you at the café.\r\n"), "{text}");
            assert_eq!(
                part_types(&raw).last().map(String::as_str),
                Some("message/rfc822")
            );
            let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
            let attached = parsed
                .attachments()
                .find(|part| part.attachment_name() == Some("Café plans.eml"))
                .unwrap();
            assert_eq!(attached.content_transfer_encoding(), Some("8bit"), "{text}");
            let inner = attached
                .message()
                .expect("the attachment reads as a message");
            assert_eq!(inner.subject(), Some("Café plans"));
        }

        let (bytes, encoding) = message_part(b"Subject: x\r\n\r\nplain\r\n").unwrap();
        assert_eq!(
            (bytes.as_slice(), encoding),
            (&b"Subject: x\r\n\r\nplain\r\n"[..], "7bit")
        );
        // Only binary transport carries NUL bytes, bare carriage returns and lines past 998
        // characters, so those go in base64.
        assert!(message_part(b"Subject: x\r\n\r\na\0b").is_none());
        assert!(message_part(b"Subject: x\r\n\r\na\rb").is_none());
        assert!(
            message_part(format!("Subject: x\r\n\r\n{}", "a".repeat(999)).as_bytes()).is_none()
        );
        assert!(
            message_part(format!("Subject: x\r\n\r\n{}", "a".repeat(998)).as_bytes()).is_some()
        );
    }

    #[test]
    fn forwarded_copies_leave_out_their_bcc_field() {
        let raw = b"From: me@example.com\r\nBcc: secret@example.org,\r\n  other@example.org\r\n\
                    To: ana@example.org\r\nbcc: more@example.org\r\nSubject: Plans\r\n\r\n\
                    Bcc: in the body stays\r\n";
        assert_eq!(
            without_bcc(raw),
            b"From: me@example.com\r\nTo: ana@example.org\r\nSubject: Plans\r\n\r\n\
              Bcc: in the body stays\r\n"
        );
        let lf = b"From: me@example.com\nBcc: secret@example.org\nSubject: Plans\n\nBody\n";
        assert_eq!(
            without_bcc(lf),
            b"From: me@example.com\nSubject: Plans\n\nBody\n"
        );
    }

    /// A message from a ticket shop: its text, then `files`, each a
    /// Content-Type, a file name and the file's content in Base64.
    fn order_with(files: &[(&str, &str, &str)]) -> String {
        let mut raw = String::from(
            "From: tickets@example.com\r\nTo: me@example.com\r\nSubject: Your tickets\r\n\
             MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nYour order.\r\n",
        );
        for (media_type, name, content) in files {
            raw.push_str(&format!(
                "--b\r\nContent-Type: {media_type}; name=\"{name}\"\r\n\
                 Content-Disposition: attachment; filename=\"{name}\"\r\n\
                 Content-Transfer-Encoding: base64\r\n\r\n{content}\r\n"
            ));
        }
        raw.push_str("--b--\r\n");
        raw
    }

    fn base64(text: &str) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    const TICKET: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Tickets//EN\r\n\
                          BEGIN:VEVENT\r\nUID:ticket-1@example.com\r\n\
                          DTSTART:20270115T190000Z\r\nSUMMARY:Concert\r\nEND:VEVENT\r\n\
                          END:VCALENDAR\r\n";

    #[test]
    fn tickets_attached_as_calendar_files_are_read_for_their_events() {
        let booking = TICKET.replace("ticket-1", "booking-1");
        let raw = order_with(&[
            ("application/octet-stream", "Ticket.ics", &base64(TICKET)),
            ("application/ics", "booking.ics", &base64(&booking)),
            // Not a calendar, whatever its name, and a calendar sent as
            // plain text, which RFC 6047 section 2.6 has read by its type.
            (
                "application/octet-stream",
                "seat.ics",
                &base64("PK\u{3}\u{4}"),
            ),
            (
                "text/plain",
                "copy.ics",
                &base64(&TICKET.replace("ticket-1", "copy-1")),
            ),
        ]);
        let parsed = parse_message(raw.as_bytes()).unwrap();
        assert_eq!(parsed.calendar_parts, [TICKET.to_owned(), booking]);
        assert_eq!(
            parsed
                .attachments
                .iter()
                .map(|file| file.filename.as_deref().unwrap_or_default())
                .collect::<Vec<_>>(),
            ["Ticket.ics", "booking.ics", "seat.ics", "copy.ics"]
        );
    }

    #[test]
    fn a_calendar_file_past_the_limit_stays_only_a_file() {
        let big = TICKET.replace(
            "SUMMARY:Concert",
            &format!(
                "SUMMARY:Concert\r\nDESCRIPTION:{}",
                "x".repeat(calendar_files::CALENDAR_FILE_LIMIT as usize)
            ),
        );
        let parsed =
            parse_message(order_with(&[("application/ics", "big.ics", &base64(&big))]).as_bytes())
                .unwrap();
        assert!(parsed.calendar_parts.is_empty());
        assert_eq!(parsed.attachments.len(), 1);
    }

    #[test]
    fn a_calendar_file_the_user_attached_stays_an_attachment() {
        let mut message = outgoing("The event", None);
        message.attachments.push(OutgoingAttachment {
            filename: "event.ics".into(),
            mime_type: "text/calendar".into(),
            bytes: ANSWER.as_bytes().to_vec(),
        });
        let (_, raw) = build_message(&message).unwrap();
        assert_eq!(
            part_types(&raw),
            [
                "multipart/mixed",
                "text/plain;charset=utf-8",
                "text/calendar"
            ]
        );
    }

    #[test]
    fn text_only_message_stays_plain() {
        let (_, raw) = build_message(&outgoing("plain", None)).unwrap();
        let s = String::from_utf8_lossy(&raw);
        assert!(!s.contains("text/html"));
        assert!(!s.contains("Reply-To:"));
    }

    #[test]
    fn identity_reply_to_is_written_as_a_header() {
        let mut message = outgoing("plain", None);
        message.reply_to = Some(Address {
            name: None,
            email: "desk@example.com".into(),
        });
        let (_, raw) = build_message(&message).unwrap();
        let s = String::from_utf8_lossy(&raw);
        assert!(s.contains("Reply-To: <desk@example.com>"), "raw:\n{s}");
    }

    #[test]
    fn caller_supplied_message_id_is_stable_and_header_safe() {
        let mut message = outgoing("plain", None);
        message.message_id = Some("<stable.retry@example.com>");
        let (first_id, first) = build_message(&message).unwrap();
        let (second_id, second) = build_message(&message).unwrap();
        assert_eq!(first_id, "<stable.retry@example.com>");
        assert_eq!(first_id, second_id);
        assert!(String::from_utf8_lossy(&first).contains("stable.retry@example.com"));
        assert!(String::from_utf8_lossy(&second).contains("stable.retry@example.com"));

        message.message_id = Some("bad\r\nBcc: injected@example.com");
        let (generated, raw) = build_message(&message).unwrap();
        assert_ne!(generated, "<bad\r\nBcc: injected@example.com>");
        assert!(!String::from_utf8_lossy(&raw).contains("Bcc: injected@example.com"));
    }

    #[test]
    fn received_subjects_stay_on_one_line() {
        let raw = "From: a@example.com\r\n\
            Subject: =?us-ascii?Q?Invoice=0D=0ABcc:_spy@example.net?=\r\n\
            \r\n\
            body\r\n";
        let parsed = parse_message(raw.as_bytes()).unwrap();
        assert_eq!(parsed.headers.subject, "Invoice  Bcc: spy@example.net");
    }

    #[test]
    fn line_breaks_from_received_mail_never_start_a_header() {
        let references = [
            "orig@example.com".to_owned(),
            "a\rBcc: x@example.net".to_owned(),
        ];
        let mut message = outgoing("plain", None);
        message.subject = "Re: Invoice 4471\r\nCc: spy@example.net\r\n\r\n.";
        message.in_reply_to = Some("orig\r\nBcc: x@example.net");
        message.references = &references;
        let (_, raw) = build_message(&message).unwrap();
        let parsed = mail_parser::MessageParser::default()
            .parse(&raw[..])
            .unwrap();
        assert!(parsed.cc().is_none());
        assert!(parsed.bcc().is_none());
        assert!(parsed.in_reply_to().is_empty());
        assert_eq!(parsed.body_text(0).as_deref(), Some("plain"));
        let raw = String::from_utf8_lossy(&raw);
        assert!(
            raw.contains("Subject: Re: Invoice 4471  Cc: spy@example.net    .\r\n"),
            "{raw}"
        );
        assert!(raw.contains("References: <orig@example.com>\r\n"), "{raw}");
    }

    #[test]
    fn an_address_that_would_break_its_header_is_refused() {
        for email in [
            "boss@example.com>, <spy@example.net",
            "x\rBcc: y@example.net",
            "a b@example.com",
            "no-at-sign",
        ] {
            let to = [Address {
                name: None,
                email: email.into(),
            }];
            let mut message = outgoing("plain", None);
            message.to = &to;
            assert!(build_message(&message).is_err(), "{email}");
        }
        let to = [Address {
            name: None,
            email: "\"Doe, Jane\"@example.com".into(),
        }];
        let mut message = outgoing("plain", None);
        message.to = &to;
        assert!(build_message(&message).is_ok());
    }

    #[test]
    fn new_message_ids_say_nothing_about_when_a_message_was_written() {
        let (first, _) = build_message(&outgoing("plain", None)).unwrap();
        let (second, _) = build_message(&outgoing("plain", None)).unwrap();
        assert_ne!(first, second);
        for id in [first, second] {
            let local = id
                .trim_matches(['<', '>'])
                .split('@')
                .next()
                .unwrap()
                .to_owned();
            assert_eq!(local.len(), 26, "{id}");
            assert!(!local.contains('.'), "{id}");
            assert!(id.ends_with("@example.com>"), "{id}");
        }
    }

    #[test]
    fn owned_attachment_builder_preserves_attachment_content() {
        let mut message = outgoing("body", None);
        message.message_id = Some("stable.attachment@example.com");
        message.attachments.push(OutgoingAttachment {
            filename: "binary.bin".into(),
            mime_type: "application/octet-stream".into(),
            bytes: vec![0, 1, 2, 127, 128, 255],
        });
        let (borrowed_id, borrowed) = build_message(&message).unwrap();
        let (owned_id, owned) = build_message_owned(message).unwrap();
        assert_eq!(borrowed_id, owned_id);
        for raw in [&borrowed, &owned] {
            let parsed = mail_parser::MessageParser::default().parse(raw).unwrap();
            let parts: Vec<_> = parsed.attachments().collect();
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0].attachment_name(), Some("binary.bin"));
            assert_eq!(parts[0].contents(), &[0, 1, 2, 127, 128, 255]);
        }
    }

    #[test]
    fn large_owned_attachment_round_trips_without_truncation() {
        let mut message = outgoing("body", None);
        message.message_id = Some("stable.large@example.com");
        let payload = vec![0x5a; 1024 * 1024];
        message.attachments.push(OutgoingAttachment {
            filename: "large.bin".into(),
            mime_type: "application/octet-stream".into(),
            bytes: payload.clone(),
        });
        let (message_id, raw) = build_message_owned(message).unwrap();
        assert_eq!(message_id, "<stable.large@example.com>");
        let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let part = parsed.attachments().next().unwrap();
        assert_eq!(part.attachment_name(), Some("large.bin"));
        assert_eq!(part.contents(), payload);
    }

    #[test]
    fn streamed_reply_quote_matches_original_for_unicode_and_line_endings() {
        for text in ["", "\n", "one", "one\n", "é\r\n界\n\n👩‍🚀", "one\r"] {
            for name in [None, Some("é界".to_owned())] {
                let from = Address {
                    name,
                    email: "sender@example.test".into(),
                };
                let timestamp = 1_700_000_000_000;
                let when = chrono::DateTime::from_timestamp_millis(timestamp)
                    .unwrap()
                    .format("%a, %b %-d, %Y at %-I:%M %p")
                    .to_string();
                let who = from.name.as_deref().unwrap_or(&from.email);
                let body: String = text.lines().map(|line| format!("> {line}\n")).collect();
                let expected = format!("\n\nOn {when}, {who} <{}> wrote:\n{body}", from.email);
                assert_eq!(quote_body(text, &from, timestamp), expected);
            }
        }
    }

    #[test]
    fn borrowed_domain_alignment_matches_case_and_dot_boundaries() {
        for (a, b) in [
            ("Sub.Example.COM.", " example.com "),
            ("badexample.com", "example.com"),
            ("é.EXAMPLE.com", "example.COM"),
            ("", "."),
            ("abc.", ""),
            ("é.com", "É.com"),
        ] {
            let old_a = a.trim().trim_end_matches('.').to_ascii_lowercase();
            let old_b = b.trim().trim_end_matches('.').to_ascii_lowercase();
            let expected = old_a == old_b
                || old_a.ends_with(&format!(".{old_b}"))
                || old_b.ends_with(&format!(".{old_a}"));
            assert_eq!(domains_aligned(a, b), expected, "{a} / {b}");
        }
    }

    #[test]
    fn outgoing_borrowed_headers_preserve_unicode_and_references() {
        let to = [Address {
            name: Some("é界".into()),
            email: "to@example.test".into(),
        }];
        let cc = [Address {
            name: None,
            email: "cc@example.test".into(),
        }];
        let bcc = [Address {
            name: Some("Hidden".into()),
            email: "bcc@example.test".into(),
        }];
        let references = vec!["<first@example.test>".into(), "second@example.test".into()];
        let mut message = outgoing("body", None);
        message.to = &to;
        message.cc = &cc;
        message.bcc = &bcc;
        message.in_reply_to = Some("<second@example.test>");
        message.references = &references;
        message.message_id = Some("<stable@example.test>");
        let (id, raw) = build_message_owned(message).unwrap();
        let parsed = parse_message(&raw).unwrap();
        assert_eq!(id, "<stable@example.test>");
        assert_eq!(parsed.headers.to[0].name.as_deref(), Some("é界"));
        assert_eq!(parsed.headers.cc[0].email, "cc@example.test");
        assert_eq!(parsed.headers.bcc[0].email, "bcc@example.test");
        assert!(
            parsed
                .headers
                .references
                .contains(&"first@example.test".to_owned())
        );
        assert!(
            parsed
                .headers
                .references
                .contains(&"second@example.test".to_owned())
        );
    }

    #[test]
    fn outgoing_html_without_embedded_images_is_borrowed() {
        let html = "<p>é界👩‍🚀</p>".repeat(100_000);
        let (rewritten, images) = extract_data_uri_images(&html, "example.com");
        assert!(matches!(rewritten, std::borrow::Cow::Borrowed(_)));
        assert_eq!(rewritten.as_ptr(), html.as_ptr());
        assert!(images.is_empty());
    }

    #[test]
    fn embedded_image_rewrite_does_not_retain_base64_sized_capacity() {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(vec![7; 1024 * 1024]);
        let html = format!("<img src=\"data:image/png;base64,{encoded}\">");
        let (rewritten, images) = extract_data_uri_images(&html, "example.com");
        let std::borrow::Cow::Owned(rewritten) = rewritten else {
            panic!("image must be rewritten")
        };
        assert_eq!(images[0].bytes.len(), 1024 * 1024);
        assert!(rewritten.capacity() < 1024);
        let invalid = "<img src=\"data:image/png;base64,invalid!\">";
        let (unchanged, images) = extract_data_uri_images(invalid, "example.com");
        assert!(matches!(unchanged, std::borrow::Cow::Borrowed(_)));
        assert_eq!(unchanged.as_ptr(), invalid.as_ptr());
        assert!(images.is_empty());
    }

    #[test]
    fn data_uri_images_become_cid_inline_parts() {
        // 1x1 transparent PNG
        let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
        let html = format!(r#"before <img src="data:image/png;base64,{png_b64}" alt="dot"> after"#);
        let (rewritten, images) = extract_data_uri_images(&html, "example.com");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].mime_type, "image/png");
        assert!(rewritten.contains(&format!("src=\"cid:{}\"", images[0].cid)));
        assert!(!rewritten.contains("data:image/"));
        // PNG magic bytes survived the round-trip
        assert_eq!(&images[0].bytes[..4], &[0x89, b'P', b'N', b'G']);

        // And the full message embeds it as an inline part with a Content-ID.
        let (_, raw) = build_message(&outgoing("plain", Some(&html))).unwrap();
        let s = String::from_utf8_lossy(&raw);
        assert!(s.contains("Content-ID"), "raw:\n{s}");
        assert!(s.contains("image/png"));
        assert!(s.contains("inline"));
    }

    #[test]
    fn images_go_with_the_html_they_belong_to() {
        let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
        let html = format!(
            r#"<p>Chart <img src="data:image/png;base64,{png}"> and photo <img src="data:image/jpeg;base64,/9j/"></p>"#
        );
        for attached in [false, true] {
            let mut message = outgoing("Chart [image] and photo [image]", Some(&html));
            if attached {
                message.attachments.push(OutgoingAttachment {
                    filename: "notes.pdf".into(),
                    mime_type: "application/pdf".into(),
                    bytes: b"%PDF-1.7".to_vec(),
                });
            }
            let (_, raw) = build_message(&message).unwrap();
            let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
            let types: Vec<String> = parsed
                .parts
                .iter()
                .map(|part| {
                    let content_type = part.content_type().unwrap();
                    format!(
                        "{}/{}",
                        content_type.ctype(),
                        content_type.subtype().unwrap_or_default()
                    )
                })
                .collect();
            let mut expected = vec![
                "multipart/alternative",
                "text/plain",
                "multipart/related",
                "text/html",
                "image/png",
                "image/jpeg",
            ];
            if attached {
                expected.insert(0, "multipart/mixed");
                expected.push("application/pdf");
            }
            assert_eq!(types, expected, "attached: {attached}");

            let related = parsed
                .parts
                .iter()
                .find(|part| part.content_type().unwrap().subtype() == Some("related"))
                .unwrap();
            assert_eq!(
                related.content_type().unwrap().attribute("type"),
                Some("text/html")
            );
            let html = parsed.body_html(0).unwrap();
            for (index, extension) in [(1, "png"), (2, "jpg")] {
                let image = parsed
                    .parts
                    .iter()
                    .find(|part| {
                        part.attachment_name() == Some(format!("image{index}.{extension}").as_str())
                    })
                    .unwrap();
                let cid = image.content_id().unwrap();
                assert!(cid.starts_with(&format!("img{index}.")), "{cid}");
                assert!(cid.ends_with("@example.com"), "{cid}");
                assert!(html.contains(&format!("src=\"cid:{cid}\"")));
                let disposition = image.content_disposition().unwrap();
                assert_eq!(disposition.ctype(), "inline");
                assert_eq!(
                    disposition.attribute("filename"),
                    Some(format!("image{index}.{extension}").as_str())
                );
            }
            assert!(!html.contains("data:"));
            assert_eq!(
                parsed.body_text(0).unwrap(),
                "Chart [image] and photo [image]"
            );
        }
    }

    #[test]
    fn embedded_images_are_measured_without_decoding() {
        let html = concat!(
            r#"<p>a <img src="data:image/png;base64,AAAAAAAA"> b "#,
            r#"<img src="https://example.com/x.png"> <img src="data:image/gif;base64,AAAA"></p>"#,
        );
        assert_eq!(
            embedded_images(html),
            EmbeddedImages {
                source_bytes: "data:image/png;base64,AAAAAAAA".len()
                    + "data:image/gif;base64,AAAA".len(),
                image_bytes: 9,
            }
        );
        assert_eq!(embedded_images("<p>none</p>"), EmbeddedImages::default());
    }

    /// The images in a sent message's own copy name the parts they went out
    /// as. An image that didn't go out doesn't count.
    #[test]
    fn embedded_images_name_the_parts_they_are_sent_as() {
        let html = concat!(
            r#"<img src="data:image/png;base64,AQID"><img src="data:image/;base64,AQID">"#,
            r#"<img src="data:image/png;base64,invalid!"><img src="https://example.com/x.png">"#,
            r#"<img src="data:image/JPEG;base64,/9j/" alt="é">"#,
        );
        let (_, images) = extract_data_uri_images(html, "example.com");
        let sent = Vec::from_iter(images.into_iter().map(|image| image.filename));
        assert_eq!(sent, ["image1.png", "image2.jpg"]);

        let parts = std::collections::HashMap::from_iter(sent.into_iter().zip([7, 8]));
        let both = std::collections::HashSet::from([7, 8]);
        let mut unmarked = html.to_owned();
        assert_eq!(sent_images_shown(&mut unmarked, &parts, false), both);
        assert_eq!(unmarked, html);
        let mut marked = html.to_owned();
        assert_eq!(sent_images_shown(&mut marked, &parts, true), both);
        assert_eq!(
            marked,
            concat!(
                r#"<img src="data:image/png;base64,AQID" data-attachment="7">"#,
                r#"<img src="data:image/;base64,AQID">"#,
                r#"<img src="data:image/png;base64,invalid!"><img src="https://example.com/x.png">"#,
                r#"<img src="data:image/JPEG;base64,/9j/" data-attachment="8" alt="é">"#,
            )
        );
        let mut other = html.to_owned();
        assert!(sent_images_shown(&mut other, &Default::default(), true).is_empty());
        assert_eq!(other, html);
    }

    #[test]
    fn only_plain_image_types_become_parts() {
        let html = concat!(
            r#"<img src="data:image/png;charset=x;base64,AAE=">"#,
            r#"<img src="data:image/svg+xml;base64,PHN2Zy8+">"#,
            r#"<img src="data:image/png&#13;&#10;X-Evil: 1;base64,AAE=">"#,
            "<img src=\"data:image/png\r\nX-Evil: 1;base64,AAE=\">",
            r#"<img src="data:image/;base64,AAE=">"#,
        );
        let (rewritten, images) = extract_data_uri_images(html, "example.com");
        let found: Vec<_> = images
            .iter()
            .map(|image| (image.mime_type.as_str(), image.filename.as_str()))
            .collect();
        assert_eq!(
            found,
            [("image/png", "image1.png"), ("image/svg+xml", "image2.svg")]
        );
        assert_eq!(rewritten.matches("data:image/").count(), 3);
    }

    #[test]
    fn malformed_data_uri_is_left_alone() {
        let html = r#"<img src="data:image/png;base64,@@notbase64@@">"#;
        let (rewritten, images) = extract_data_uri_images(html, "example.com");
        assert!(images.is_empty());
        assert_eq!(rewritten, html);
    }

    /// The decoder as it was, a byte at a time.
    fn qp_decode_by_bytes(input: &[u8]) -> Vec<u8> {
        let hex = |b: u8| -> Option<u8> {
            match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'A'..=b'F' => Some(b - b'A' + 10),
                b'a'..=b'f' => Some(b - b'a' + 10),
                _ => None,
            }
        };
        let mut out = Vec::with_capacity(input.len());
        let mut i = 0;
        while i < input.len() {
            if input[i] != b'=' {
                out.push(input[i]);
                i += 1;
                continue;
            }
            // Soft break: '=' then optional spaces/tabs, then CRLF or LF.
            let mut j = i + 1;
            while j < input.len() && (input[j] == b' ' || input[j] == b'\t') {
                j += 1;
            }
            if input.get(j) == Some(&b'\r') && input.get(j + 1) == Some(&b'\n') {
                i = j + 2;
                continue;
            }
            if input.get(j) == Some(&b'\n') {
                i = j + 1;
                continue;
            }
            if let (Some(high), Some(low)) = (
                input.get(i + 1).copied().and_then(hex),
                input.get(i + 2).copied().and_then(hex),
            ) {
                out.push(high * 16 + low);
                i += 3;
                continue;
            }
            out.push(b'=');
            i += 1;
        }
        out
    }

    /// The search as it was, a byte at a time.
    fn find_html_tag_by_bytes(html: &str, tag: &str, from: usize, closing: bool) -> Option<usize> {
        let bytes = html.as_bytes();
        let name_offset = if closing { 2 } else { 1 };
        let mut cursor = from;
        while let Some(relative) = bytes.get(cursor..)?.iter().position(|&byte| byte == b'<') {
            let start = cursor + relative;
            let name_start = start + name_offset;
            let name_end = name_start.checked_add(tag.len())?;
            let closing_matches = !closing || bytes.get(start + 1) == Some(&b'/');
            if closing_matches
                && bytes
                    .get(name_start..name_end)
                    .is_some_and(|name| name.eq_ignore_ascii_case(tag.as_bytes()))
                && bytes
                    .get(name_end)
                    .is_none_or(|byte| *byte == b'>' || *byte == b'/' || byte.is_ascii_whitespace())
            {
                return Some(start);
            }
            cursor = start + 1;
        }
        None
    }

    /// `count` of `pieces` in an order that is the same in every run.
    fn made_up(pieces: &[&str], count: usize, state: &mut u64) -> String {
        (0..count)
            .map(|_| {
                *state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                pieces[(*state >> 33) as usize % pieces.len()]
            })
            .collect()
    }

    #[test]
    fn quoted_printable_decodes_as_it_did_byte_by_byte() {
        let same = |input: &[u8]| {
            assert_eq!(
                lenient_qp_decode(input),
                qp_decode_by_bytes(input),
                "{:?}",
                String::from_utf8_lossy(input)
            );
        };
        let long = "a long line ".repeat(5_000);
        for input in [
            "",
            "=",
            "==",
            "a=",
            "a=4",
            "a=4g",
            "=C3=a9",
            "a= \t\r\nb",
            "a= \t\nb",
            "a= \t",
            "a=\rb",
            "a=\r",
            "no escapes at all\r\n",
            &long,
            &format!("{long}={long}=\r\n="),
        ] {
            same(input.as_bytes());
        }
        assert_eq!(lenient_qp_decode(b"a=3Db= \r\nc=zz="), b"a=bc=zz=");
        let pieces = [
            "=", "=", "=", " ", "\t", "\r", "\n", "\r\n", "3", "D", "e", "g", "text", "=C3=A9", "é",
        ];
        let mut state = 188;
        for round in 0..5_000 {
            same(made_up(&pieces, round % 40, &mut state).as_bytes());
        }
        for _ in 0..500 {
            let bytes: Vec<u8> = (0..200)
                .map(|_| match rand::random::<u8>() {
                    0..=80 => b'=',
                    byte => byte,
                })
                .collect();
            same(&bytes);
        }
    }

    #[test]
    fn html_tags_are_found_where_they_were_byte_by_byte() {
        let same = |html: &str| {
            for tag in ["html", "body", "div"] {
                for closing in [false, true] {
                    for from in [0, 1, html.len() / 2, html.len(), html.len() + 1] {
                        assert_eq!(
                            find_html_tag(html, tag, from, closing),
                            find_html_tag_by_bytes(html, tag, from, closing),
                            "{tag} {closing} {from} {html:?}"
                        );
                    }
                }
            }
        };
        for html in [
            "",
            "<",
            "</",
            "<body",
            "</body",
            "<body>",
            "text</body>",
            "no tags",
        ] {
            same(html);
        }
        let first = "<body title='<body>'><script>'</body>'</script></body>";
        assert_eq!(find_html_tag(first, "body", 1, true), Some(30));
        let pieces = [
            "<",
            "</",
            ">",
            "/",
            " ",
            "body",
            "BODY",
            "html",
            "div",
            "bodyguard",
            "<body>",
            "</body>",
            "</BoDy >",
            "<div title='<body>'>",
            "<!-- </body> -->",
            "é",
            "text ",
            "<script>'</html>'</script>",
        ];
        let mut state = 188;
        for round in 0..3_000 {
            same(&made_up(&pieces, round % 30, &mut state));
        }
    }
}
