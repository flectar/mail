//! The encoding a message's text is read in when it names none, or not the
//! one it was written in.
//!
//! The parser reads each text part in the encoding its Content-Type names,
//! and everything else as UTF-8. So what names no encoding is given one
//! here: a copy of the message names the encoding its text turned out to be
//! in, and its header fields are written in UTF-8. Only header fields change,
//! at the places the parser found them.

use super::{decode_base64_transfer, lenient_qp_decode};
use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::Encoding;
use mail_parser::decoders::charsets::map::charset_decoder;
use mail_parser::{Encoding as Transfer, HeaderName, Message, MessagePart, MimeHeaders, PartType};
use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;

/// How much of an HTML text is searched for the encoding it names, as the
/// HTML standard has it ("prescan a byte stream to determine its encoding").
const PRESCAN: usize = 1024;

/// The names of US-ASCII (IANA character sets). Text that names it and holds
/// other bytes names no encoding.
const ASCII_NAMES: [&str; 11] = [
    "us-ascii",
    "ascii",
    "ansi_x3.4-1968",
    "ansi_x3.4-1986",
    "iso_646.irv:1991",
    "iso646-us",
    "iso-ir-6",
    "us",
    "ibm367",
    "cp367",
    "csascii",
];

/// How a message's text is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Reading {
    /// In the encoding it names. One is worked out for text that names none,
    /// an unknown one, or US-ASCII though it holds other bytes.
    #[default]
    AsNamed,
    /// In the encoding worked out from the text, whatever it names.
    Repaired,
}

/// What [`parsed`] read.
pub(super) struct Read<T> {
    pub value: T,
    /// A repair would read something of it in another encoding.
    pub repair_differs: bool,
    /// The message's own header held text in no encoding it named.
    pub header_reread: bool,
    /// The encoding a [`ReadPart::Section`] is read in, from the bytes as
    /// they came.
    pub section: Option<SectionEncoding>,
}

/// What the bytes handed to [`parsed`] are.
#[derive(Debug, Clone, Copy)]
pub(super) enum ReadPart<'a> {
    /// A message, or a file of one by itself.
    Whole,
    /// A message's header, with what is known of its text's encoding.
    Header(Option<&'a TextEncoding>),
    /// A message's header for rules, with the names of the fields they test.
    Tested(&'a [String]),
    /// One text part of a message, which doesn't say who sent it. `country`
    /// is the sender's, from [`country_of`].
    Section { country: Option<&'a str> },
}

/// Parse `raw` with its text in the encodings `reading` finds, and hand it
/// to `read`.
pub(super) fn parsed<T>(
    raw: &[u8],
    reading: Reading,
    part: ReadPart<'_>,
    read: impl FnOnce(&Message<'_>) -> T,
) -> Option<Read<T>> {
    let parser = mail_parser::MessageParser::default();
    let header_only = matches!(part, ReadPart::Header(_) | ReadPart::Tested(_));
    let message = if header_only {
        parser.parse_headers(raw)?
    } else {
        parser.parse(raw)?
    };
    let edits = edits(&message, raw, reading, part);
    let repair_differs =
        reading == Reading::AsNamed && edits != self::edits(&message, raw, Reading::Repaired, part);
    let section = match part {
        ReadPart::Section { country } => section_encoding(&message, raw, reading, country),
        _ => None,
    };
    if edits.is_empty() {
        return Some(Read {
            value: read(&message),
            repair_differs,
            header_reread: false,
            section,
        });
    }
    let starts: HashSet<usize> = edits.iter().map(|edit| edit.at.start).collect();
    let header_reread = message.parts.first().is_some_and(|root| {
        root.headers.iter().any(|header| {
            header.name != HeaderName::ContentType
                && starts.contains(&(header.offset_start as usize))
        })
    });
    drop(message);
    let raw = edited(raw, edits);
    let message = if header_only {
        parser.parse_headers(&raw)?
    } else {
        parser.parse(&raw)?
    };
    Some(Read {
        value: read(&message),
        repair_differs,
        header_reread,
        section,
    })
}

fn edits(message: &Message<'_>, raw: &[u8], reading: Reading, part: ReadPart<'_>) -> Vec<Edit> {
    let (country, body, tested): (_, _, &[String]) = match part {
        ReadPart::Whole => (None, None, &[]),
        // A repair goes by the letters of the text, not by its name alone.
        ReadPart::Header(body) => {
            let body = body.filter(|body| reading == Reading::AsNamed || body.is_shown());
            (None, body.cloned(), &[])
        }
        ReadPart::Tested(names) => (None, None, names),
        ReadPart::Section { country } => (country, None, &[]),
    };
    let mut edits = Vec::new();
    let mut waiting = vec![(message, country, body)];
    while let Some((message, country, body)) = waiting.pop() {
        let inside = collect_edits(message, raw, reading, country, body, tested, &mut edits);
        waiting.extend(inside.into_iter().map(|message| (message, None, None)));
    }
    edits
}

/// Whether header field `name` holds text to show, or is one of `tested`.
/// What servers write and what names messages stays as it came.
fn shows_text(name: &HeaderName<'_>, tested: &[String]) -> bool {
    match name {
        HeaderName::From
        | HeaderName::Sender
        | HeaderName::ReplyTo
        | HeaderName::To
        | HeaderName::Cc
        | HeaderName::Bcc
        | HeaderName::Subject
        | HeaderName::ContentType
        | HeaderName::ContentDisposition
        | HeaderName::ContentDescription => true,
        HeaderName::AuthenticationResults
        | HeaderName::ArcAuthenticationResults
        | HeaderName::Received
        | HeaderName::ReceivedSpf
        | HeaderName::ReturnPath
        | HeaderName::MessageId
        | HeaderName::InReplyTo
        | HeaderName::References => false,
        name => tested
            .iter()
            .any(|tested| tested.eq_ignore_ascii_case(name.as_str())),
    }
}

/// The top-level domain of `address`, by which the detector weighs the
/// encodings in use in a country. None when it isn't one it takes.
pub(crate) fn country_of(address: &str) -> Option<String> {
    let (_, domain) = address.rsplit_once('@')?;
    let last = domain.trim_end_matches('.').rsplit('.').next()?;
    let label = last.trim().to_ascii_lowercase();
    let fits = !label.is_empty()
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    fits.then_some(label)
}

#[derive(Debug, PartialEq, Eq)]
struct Edit {
    at: Range<usize>,
    with: Vec<u8>,
}

fn edited(raw: &[u8], mut edits: Vec<Edit>) -> Vec<u8> {
    edits.sort_by_key(|edit| (edit.at.start, edit.at.end));
    let grown: usize = edits.iter().map(|edit| edit.with.len()).sum();
    let mut out = Vec::with_capacity(raw.len() + grown);
    let mut done = 0;
    for edit in edits {
        // The parser hands each field out once, so edits don't overlap.
        if edit.at.start < done {
            continue;
        }
        out.extend_from_slice(&raw[done..edit.at.start]);
        out.extend_from_slice(&edit.with);
        done = edit.at.end;
    }
    out.extend_from_slice(&raw[done..]);
    out
}

/// The encoding of a message's text, which its header is in as well when it
/// names none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEncoding {
    /// The one it names, when that's a known one.
    named: Option<String>,
    /// The one it's read in.
    read: String,
    /// The text has letters that show it, not only a name.
    shown: bool,
}

impl TextEncoding {
    /// Text that names `name`, unless that says nothing of its letters.
    pub(crate) fn named(name: &str) -> Option<Self> {
        known(name).map(|name| Self {
            named: Some(name.clone()),
            read: name,
            shown: false,
        })
    }

    /// Whether the text has letters of it. A repair goes by no other.
    pub(crate) fn is_shown(&self) -> bool {
        self.shown
    }
}

/// Add the edits of `message` to `edits`, and return the messages inside it.
fn collect_edits<'a, 'x>(
    message: &'a Message<'x>,
    raw: &[u8],
    reading: Reading,
    country: Option<&str>,
    mut body: Option<TextEncoding>,
    tested: &[String],
    edits: &mut Vec<Edit>,
) -> Vec<&'a Message<'x>> {
    let mut inside = Vec::new();
    let sender = message
        .from()
        .and_then(|from| from.first())
        .and_then(|from| from.address())
        .and_then(country_of);
    let country = sender.as_deref().or(country);

    // What each text part has to name instead.
    let mut names: Vec<Option<String>> = vec![None; message.parts.len()];
    let shown = message.text_body.iter().chain(&message.html_body);
    let mut order: Vec<usize> = shown.map(|id| *id as usize).collect();
    order.extend(0..message.parts.len());
    let mut seen = vec![false; message.parts.len()];
    for id in order {
        let Some(part) = message.parts.get(id) else {
            continue;
        };
        if std::mem::replace(&mut seen[id], true) {
            continue;
        }
        let html = match &part.body {
            PartType::Html(_) => true,
            PartType::Text(_) => false,
            PartType::Message(inner) if part.encoding == Transfer::None => {
                inside.push(inner);
                continue;
            }
            _ => continue,
        };
        let named = part
            .content_type()
            .and_then(|content_type| content_type.attribute("charset"));
        let known = named.and_then(known);
        let (found, shows) = part_encoding(raw, part, named, html, reading, country);
        // A repair goes by letters alone, not by the name of a text that
        // has none.
        if body.is_none() && (shows || reading == Reading::AsNamed && known.is_some()) {
            let read = found.clone().or_else(|| known.clone());
            body = Some(TextEncoding {
                named: known,
                read: read.unwrap_or_else(|| "UTF-8".to_owned()),
                shown: shows,
            });
        }
        names[id] = found;
    }

    let fields = HeaderEncoding::new(message, raw, reading, country, body, tested);
    for (part, name) in message.parts.iter().zip(names) {
        let content_type = part
            .headers
            .iter()
            .rposition(|header| header.name == HeaderName::ContentType);
        for (at, header) in part.headers.iter().enumerate() {
            let range = field_range(raw, header.offset_start as usize);
            let value = &raw[range.clone()];
            // The parts are told apart by the boundary as it's written.
            let mut with = if names_boundary(header) || !shows_text(&header.name, tested) {
                None
            } else {
                fields
                    .reread(value)
                    .filter(|with| keeps_addresses(header, value, with))
            };
            if let Some(name) = &name
                && content_type == Some(at)
            {
                with = Some(naming(with.as_deref().unwrap_or(value), name));
            }
            if let Some(with) = with {
                edits.push(Edit { at: range, with });
            }
        }
        if let Some(name) = name
            && content_type.is_none()
        {
            let start = part.offset_header as usize;
            edits.push(Edit {
                at: start..start,
                with: format!("Content-Type: text/plain; charset={name}\r\n").into_bytes(),
            });
        }
    }
    inside
}

fn names_boundary(header: &mail_parser::Header<'_>) -> bool {
    header.name == HeaderName::ContentType
        && header
            .value
            .as_content_type()
            .is_some_and(|content_type| content_type.has_attribute("boundary"))
}

/// Whether header value `with` names the addresses `header` came with, as
/// `value`. Another encoding is for the names beside them: addresses are
/// written in ASCII or UTF-8 (RFC 5322 and RFC 6532). When none was found in
/// `value`, `with` may name the one it has room for. Only some fields hold
/// addresses, any other one keeps them.
fn keeps_addresses(header: &mail_parser::Header<'_>, value: &[u8], with: &[u8]) -> bool {
    if !matches!(
        header.name,
        HeaderName::From
            | HeaderName::Sender
            | HeaderName::ReplyTo
            | HeaderName::To
            | HeaderName::Cc
            | HeaderName::Bcc
    ) {
        return true;
    }
    let came = addresses(header.value.as_address());
    if !came.iter().any(|address| is_address(address)) {
        return value.iter().filter(|byte| **byte == b'@').count() <= 1;
    }
    let field = [b"From:", with, b"\r\n"].concat();
    let message = mail_parser::MessageParser::default().parse_headers(&field);
    came == addresses(message.as_ref().and_then(|message| message.from()))
}

fn addresses<'a>(field: Option<&'a mail_parser::Address<'_>>) -> Vec<&'a str> {
    let named = field.into_iter().flat_map(|field| field.iter());
    named.filter_map(|named| named.address()).collect()
}

fn is_address(address: &str) -> bool {
    address.rsplit_once('@').is_some_and(|(_, domain)| {
        !domain.is_empty()
            && domain
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '_' | '[' | ']' | ':'))
    })
}

/// The value of the header field that starts at `start`, with its folded
/// lines, up to its last line end.
fn field_range(raw: &[u8], start: usize) -> Range<usize> {
    let start = start.min(raw.len());
    let mut end = start;
    while let Some(line) = raw[end..].iter().position(|byte| *byte == b'\n') {
        end += line + 1;
        if !matches!(raw.get(end), Some(b' ' | b'\t')) {
            return start..end;
        }
    }
    start..raw.len()
}

/// Content-Type value `value` with `name` as its encoding. The parser takes
/// the first `charset` it finds.
fn naming(value: &[u8], name: &str) -> Vec<u8> {
    let end = value
        .iter()
        .position(|byte| matches!(byte, b';' | b'\r' | b'\n'))
        .unwrap_or(value.len());
    let mut out = Vec::with_capacity(value.len() + name.len() + 24);
    if value[..end].trim_ascii().is_empty() {
        out.extend_from_slice(b" text/plain");
    } else {
        out.extend_from_slice(&value[..end]);
    }
    out.extend_from_slice(b"; charset=");
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&value[end..]);
    out
}

/// The encoding text part `part` has to name, when that's another one than
/// it's read in already, and whether it has letters that show one.
fn part_encoding(
    raw: &[u8],
    part: &MessagePart<'_>,
    named: Option<&str>,
    html: bool,
    reading: Reading,
    country: Option<&str>,
) -> (Option<String>, bool) {
    let written = raw
        .get(part.offset_body as usize..part.offset_end as usize)
        .unwrap_or_default();
    let believed = reading == Reading::AsNamed && named.is_some_and(|name| known(name).is_some());
    // Of text that names its encoding only a byte order mark matters, which
    // is in its first bytes.
    let written = if believed {
        let start = written.len() - written.trim_ascii_start().len();
        &written[start..written.len().min(start + 12)]
    } else {
        written
    };
    let bytes = transferred(written, &part.encoding);
    let found = text_encoding(&bytes, named, html, reading, country);
    (found, !is_plain(&bytes))
}

/// `written` without its transfer encoding.
fn transferred<'a>(written: &'a [u8], encoding: &Transfer) -> Cow<'a, [u8]> {
    match encoding {
        Transfer::None => Cow::Borrowed(written),
        Transfer::QuotedPrintable => Cow::Owned(lenient_qp_decode(written)),
        Transfer::Base64 => {
            decode_base64_transfer(written).map_or(Cow::Borrowed(written), Cow::Owned)
        }
    }
}

/// Text `bytes`, which came without a message around them, in the encoding
/// they are in: what to read them by in place of `named`.
pub(crate) fn encoding_of(
    bytes: &[u8],
    named: Option<&str>,
    html: bool,
    country: Option<&str>,
) -> Option<String> {
    text_encoding(bytes, named, html, Reading::AsNamed, country)
}

/// Whether a repair might read `text`, which someone else decoded by the
/// name `named`, in another way.
pub(crate) fn may_be_misread(text: &str, named: Option<&str>) -> bool {
    !text.is_ascii()
        && (text.contains(char::REPLACEMENT_CHARACTER)
            || named
                .and_then(known)
                .is_some_and(|name| !name.starts_with("UTF-")))
}

/// The encoding a text section is read in, before its letters are known.
pub(super) struct SectionEncoding {
    named: Option<String>,
    read: String,
}

impl SectionEncoding {
    /// The encoding of the section, which reads as `text`.
    pub(super) fn of(self, text: &str) -> TextEncoding {
        TextEncoding {
            named: self.named,
            read: self.read,
            shown: !text.is_ascii(),
        }
    }
}

/// The encoding the text section `raw`, parsed as `message`, is read in. None
/// when neither its name nor its letters say.
fn section_encoding(
    message: &Message<'_>,
    raw: &[u8],
    reading: Reading,
    country: Option<&str>,
) -> Option<SectionEncoding> {
    let part = message.parts.first()?;
    let html = match &part.body {
        PartType::Html(_) => true,
        PartType::Text(_) => false,
        _ => return None,
    };
    let named = part
        .content_type()
        .and_then(|content_type| content_type.attribute("charset"));
    let known = named.and_then(known);
    let (found, shows) = part_encoding(raw, part, named, html, reading, country);
    if !shows && (reading == Reading::Repaired || known.is_none()) {
        return None;
    }
    let read = found.or_else(|| known.clone());
    Some(SectionEncoding {
        named: known,
        read: read.unwrap_or_else(|| "UTF-8".to_owned()),
    })
}

#[cfg(test)]
/// The encoding text section `section`, a part's header fields and its text,
/// is read in. None when neither its name nor its letters say. `text` is what
/// it reads as.
pub(super) fn section_encoding_before(
    section: &[u8],
    text: &str,
    reading: Reading,
    country: Option<&str>,
) -> Option<TextEncoding> {
    let message = mail_parser::MessageParser::default().parse(section)?;
    let part = message.parts.first()?;
    let html = match &part.body {
        PartType::Html(_) => true,
        PartType::Text(_) => false,
        _ => return None,
    };
    let named = part
        .content_type()
        .and_then(|content_type| content_type.attribute("charset"));
    let known = named.and_then(known);
    let (found, shows) = part_encoding(section, part, named, html, reading, country);
    if !shows && (reading == Reading::Repaired || known.is_none()) {
        return None;
    }
    let read = found.or_else(|| known.clone());
    Some(TextEncoding {
        named: known,
        read: read.unwrap_or_else(|| "UTF-8".to_owned()),
        shown: !text.is_ascii(),
    })
}

/// The encoding `bytes` are in, when it's another one than `named`, which
/// they are read in otherwise.
///
/// The order is that of the HTML standard: a byte order mark, the name, and
/// then what the text itself shows. Text that is valid UTF-8 comes before
/// the name inside HTML, as hardly any other text is
/// (<https://html.spec.whatwg.org/multipage/parsing.html#determining-the-character-encoding>).
pub(super) fn text_encoding(
    bytes: &[u8],
    named: Option<&str>,
    html: bool,
    reading: Reading,
    country: Option<&str>,
) -> Option<String> {
    let known = named.and_then(known);
    let other = |found: &str| {
        // Without a known name the parser reads UTF-8, but as Windows-1252
        // what names US-ASCII.
        let read_in = known.as_deref().or(match named {
            Some(name) if is_ascii_name(name) => None,
            _ => Some("UTF-8"),
        });
        (read_in != Some(found)).then(|| found.to_owned())
    };
    let utf_16 = |name: &str| name.starts_with("UTF-16");
    if let Some((mark, _)) = Encoding::for_bom(bytes) {
        return match mark.name() {
            // The parser goes by the mark itself.
            name if utf_16(name) => {
                (!known.as_deref().is_some_and(utf_16)).then(|| "utf-16".to_owned())
            }
            name => other(name),
        };
    }
    if reading == Reading::AsNamed
        && let Some(known) = &known
    {
        // The HTML standard has names the parser doesn't.
        let read = known == "UTF-8" || named.is_some_and(parser_knows);
        return (!read).then(|| known.clone());
    }
    // These have no byte for a letter that shows a mistake.
    if known
        .as_deref()
        .is_some_and(|name| utf_16(name) || name == "utf-7")
    {
        return None;
    }
    if is_plain(bytes) {
        return None;
    }
    if bytes.is_ascii() {
        let found = guess(bytes, country);
        return (found == encoding_rs::ISO_2022_JP)
            .then(|| other(found.name()))
            .flatten();
    }
    if is_utf8(bytes) {
        return other("UTF-8");
    }
    // In a repair, only a name that says something else than the one the
    // text was read by.
    let inside = html
        .then(|| named_in_html(bytes))
        .flatten()
        .filter(|name| match reading {
            Reading::AsNamed => true,
            Reading::Repaired => known.as_deref().is_some_and(|known| known != name.name()),
        });
    // Text with a wrong name hasn't been weighed by its country yet. Text
    // without one has, which didn't help.
    let country = match reading {
        Reading::Repaired if known.is_none() => None,
        _ => country,
    };
    other(inside.unwrap_or_else(|| guess(bytes, country)).name())
}

/// Whether `bytes` read the same in every encoding: ASCII without the escape
/// sequences of ISO-2022-JP (RFC 1468).
fn is_plain(bytes: &[u8]) -> bool {
    bytes.is_ascii() && !bytes.contains(&0x1b)
}

/// Whether `bytes` are UTF-8, give or take a letter that broke on the way.
///
/// Text cut in the middle of its last letter only misses that one. For places
/// that are broken otherwise, there have to be [`LETTERS_PER_BREAK`] whole
/// letters each.
fn is_utf8(bytes: &[u8]) -> bool {
    let bytes = bytes.trim_ascii_end();
    let Err(error) = std::str::from_utf8(bytes) else {
        return true;
    };
    if error.error_len().is_none() {
        return !bytes[..error.valid_up_to()].is_ascii();
    }
    let (mut letters, mut broken) = (0usize, 0usize);
    for chunk in bytes.utf8_chunks() {
        letters += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        broken += usize::from(!chunk.invalid().is_empty());
    }
    letters >= broken * LETTERS_PER_BREAK
}

/// Two bytes of a letter in GBK, Big5 or EUC-KR can be a letter in UTF-8 as
/// well, so a short text in one of those has some by chance. This is the
/// smallest number that tells the texts of the tests apart, and their first
/// characters.
const LETTERS_PER_BREAK: usize = 3;

fn guess(bytes: &[u8], country: Option<&str>) -> &'static Encoding {
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Allow);
    detector.feed(bytes, true);
    detector.guess(country.map(str::as_bytes), Utf8Detection::Allow)
}

fn is_ascii_name(name: &str) -> bool {
    let name = name.trim();
    ASCII_NAMES
        .iter()
        .any(|ascii| name.eq_ignore_ascii_case(ascii))
}

fn parser_knows(name: &str) -> bool {
    charset_decoder(name.trim().as_bytes()).is_some()
}

/// The encoding `name` stands for, by the name both the parser and the
/// decoder know it by. None for one that is unknown, and for US-ASCII, which
/// says nothing about the bytes it doesn't have.
fn known(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || is_ascii_name(name) {
        return None;
    }
    match Encoding::for_label(name.as_bytes()) {
        Some(encoding) => Some(encoding.name().to_owned()),
        None => parser_knows(name).then(|| name.to_ascii_lowercase()),
    }
}

fn decode(name: &str, bytes: &[u8]) -> String {
    match charset_decoder(name.as_bytes()) {
        Some(decoder) => decoder(bytes),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The encoding an HTML text names in a `<meta>` element.
fn named_in_html(bytes: &[u8]) -> Option<&'static Encoding> {
    let start = bytes[..bytes.len().min(PRESCAN)].to_ascii_lowercase();
    let mut rest = start.as_slice();
    while let Some(at) = rest.iter().position(|byte| *byte == b'<') {
        rest = &rest[at..];
        if rest.starts_with(b"<!--") {
            let end = find(&rest[4..], b"-->")?;
            rest = &rest[4 + end + 3..];
            continue;
        }
        let end = rest.iter().position(|byte| *byte == b'>');
        let tag = &rest[..end.unwrap_or(rest.len())];
        if tag.starts_with(b"<meta")
            && let Some(encoding) = named_in_meta(tag)
        {
            // Read as a page, such text can't be in UTF-16, or it wouldn't
            // have shown this.
            return Some(match encoding.name() {
                "UTF-16LE" | "UTF-16BE" => encoding_rs::UTF_8,
                "x-user-defined" => encoding_rs::WINDOWS_1252,
                _ => encoding,
            });
        }
        rest = &rest[1..];
    }
    None
}

fn named_in_meta(tag: &[u8]) -> Option<&'static Encoding> {
    let mut rest = tag;
    while let Some(at) = find(rest, b"charset") {
        rest = &rest[at + b"charset".len()..];
        let Some(value) = rest.trim_ascii_start().strip_prefix(b"=") else {
            continue;
        };
        let value = value.trim_ascii_start();
        let value = value.strip_prefix(b"\"").unwrap_or(value);
        let value = value.strip_prefix(b"'").unwrap_or(value);
        let end = value
            .iter()
            .position(|byte| byte.is_ascii_whitespace() || b"\"';/".contains(byte))
            .unwrap_or(value.len());
        return Encoding::for_label(&value[..end]);
    }
    None
}

fn find(bytes: &[u8], what: &[u8]) -> Option<usize> {
    bytes.windows(what.len()).position(|window| window == what)
}

/// The encoding of header text that names none: names and subjects written
/// as they are (RFC 5322 allows only ASCII, RFC 6532 only UTF-8), and
/// encoded words of an unknown one.
struct HeaderEncoding {
    reading: Reading,
    body: Option<TextEncoding>,
    /// What the header is in when the text doesn't say.
    alone: Option<String>,
}

impl HeaderEncoding {
    fn new(
        message: &Message<'_>,
        raw: &[u8],
        reading: Reading,
        country: Option<&str>,
        body: Option<TextEncoding>,
        tested: &[String],
    ) -> Self {
        let mut sample = Vec::new();
        let mut named = false;
        let headers = message.parts.iter().flat_map(|part| &part.headers);
        for header in headers.filter(|header| shows_text(&header.name, tested)) {
            let value = &raw[field_range(raw, header.offset_start as usize)];
            if !reads_as_is(value) {
                sample.extend_from_slice(value);
            }
            for word in encoded_words(value) {
                let bytes = word.bytes(value);
                let names_one = known(word.name(value)).is_some();
                let weighed = reading == Reading::Repaired || !names_one;
                if weighed && !is_plain(&bytes) && !is_utf8(&bytes) {
                    named |= names_one;
                    sample.extend_from_slice(&bytes);
                    sample.push(b'\n');
                }
            }
        }
        // As with text, the country was no help the first time, unless a
        // name was believed.
        let country = country.filter(|_| reading == Reading::AsNamed || named);
        let alone = (!sample.is_empty()).then(|| guess(&sample, country).name().to_owned());
        Self {
            reading,
            body,
            alone,
        }
    }

    /// `bytes` in the encoding of the text, or in the one they show
    /// themselves when they can't be in that.
    fn decode(&self, bytes: &[u8]) -> Option<String> {
        // A header in one of the UTF encodings would have read as it is, or
        // not at all.
        self.body
            .as_ref()
            .filter(|body| !body.read.to_ascii_lowercase().starts_with("utf-"))
            .map(|body| decode(&body.read, bytes))
            .filter(|text| !text.contains('\u{fffd}'))
            .or_else(|| self.alone.as_deref().map(|name| decode(name, bytes)))
    }

    /// Header value `value` in UTF-8 on one line (RFC 5322, section 2.2.3),
    /// with the line end it came with.
    fn decode_value(&self, value: &[u8]) -> Option<Vec<u8>> {
        let (text, line_end) = value.split_at(value.trim_ascii_end().len());
        let mut decoded = self.decode(text)?.replace(['\r', '\n'], "").into_bytes();
        decoded.extend_from_slice(line_end);
        Some(decoded)
    }

    /// Header value `value` in UTF-8. None when it reads as it is.
    fn reread(&self, value: &[u8]) -> Option<Vec<u8>> {
        let decoded = (!reads_as_is(value))
            .then(|| self.decode_value(value))
            .flatten();
        let value = decoded.as_deref().unwrap_or(value);
        let mut out = Vec::new();
        let mut done = 0;
        for word in encoded_words(value) {
            if let Some(text) = self.word(value, &word) {
                out.extend_from_slice(&value[done..word.at.start]);
                out.extend_from_slice(b"=?utf-8?B?");
                out.extend_from_slice(base64(text.as_bytes()).as_bytes());
                out.extend_from_slice(b"?=");
                done = word.at.end;
            }
        }
        if done == 0 {
            return decoded;
        }
        out.extend_from_slice(&value[done..]);
        Some(out)
    }

    /// The text of an encoded word that doesn't read right as it's named.
    fn word(&self, value: &[u8], word: &EncodedWord) -> Option<String> {
        let bytes = word.bytes(value);
        if is_plain(&bytes) {
            return None;
        }
        let known = known(word.name(value));
        if is_utf8(&bytes) {
            let reads = known.as_deref() == Some("UTF-8")
                || known.is_none() && !is_ascii_name(word.name(value))
                || known.is_some() && self.reading == Reading::AsNamed;
            return (!reads).then(|| String::from_utf8_lossy(&bytes).into_owned());
        }
        let Some(known) = known else {
            return self.decode(&bytes);
        };
        if self.reading == Reading::AsNamed {
            return None;
        }
        // A name is taken for wrong when the text has the same wrong one,
        // when it can't be right, or when the text says nothing.
        match &self.body {
            Some(body) if body.named.as_ref() == Some(&known) => {
                (body.read != known).then(|| self.decode(&bytes)).flatten()
            }
            Some(_) if !decode(&known, &bytes).contains('\u{fffd}') => None,
            _ => self.decode(&bytes),
        }
    }
}

/// Whether header text needs no other encoding: it is ASCII or UTF-8, and
/// has no escape sequence that starts Japanese (RFC 1468).
fn reads_as_is(value: &[u8]) -> bool {
    let japanese = [b"\x1b$B".as_slice(), b"\x1b$@", b"\x1b(J"]
        .iter()
        .any(|escape| find(value, escape).is_some());
    !japanese && std::str::from_utf8(value).is_ok()
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// An encoded word, `=?charset?B?text?=` (RFC 2047), by its places in a
/// header value.
struct EncodedWord {
    at: Range<usize>,
    name: Range<usize>,
    base64: bool,
    text: Range<usize>,
}

impl EncodedWord {
    fn name<'a>(&self, value: &'a [u8]) -> &'a str {
        let name = std::str::from_utf8(&value[self.name.clone()]).unwrap_or_default();
        // A language may follow the name (RFC 2231, section 5).
        name.split('*').next().unwrap_or_default()
    }

    fn bytes(&self, value: &[u8]) -> Vec<u8> {
        let text = &value[self.text.clone()];
        if self.base64 {
            return decode_base64_transfer(text).unwrap_or_default();
        }
        let spaced: Vec<u8> = text
            .iter()
            .map(|byte| if *byte == b'_' { b' ' } else { *byte })
            .collect();
        lenient_qp_decode(&spaced)
    }
}

fn encoded_words(value: &[u8]) -> Vec<EncodedWord> {
    let mut words = Vec::new();
    let mut from = 0;
    while let Some(at) = find(&value[from..], b"=?") {
        let start = from + at;
        let Some(word) = encoded_word(value, start) else {
            from = start + 2;
            continue;
        };
        from = word.at.end;
        words.push(word);
    }
    words
}

/// The encoded word at `start`. It ends before a space or a line end, which
/// it can't hold (RFC 2047, section 2), and before the next one begins.
fn encoded_word(value: &[u8], start: usize) -> Option<EncodedWord> {
    let name = start + 2;
    let name_end = name + word_end(&value[name..], |rest| rest.starts_with(b"?"))?;
    let base64 = match value.get(name_end + 1)? {
        b'b' | b'B' => true,
        b'q' | b'Q' => false,
        _ => return None,
    };
    if value.get(name_end + 2) != Some(&b'?') {
        return None;
    }
    let text = name_end + 3;
    let text_end = text + word_end(&value[text..], |rest| rest.starts_with(b"?="))?;
    (name_end > name).then_some(EncodedWord {
        at: start..text_end + 2,
        name: name..name_end,
        base64,
        text: text..text_end,
    })
}

/// Where in `word`, the rest of an encoded word, `ends` holds first.
fn word_end(word: &[u8], ends: impl Fn(&[u8]) -> bool) -> Option<usize> {
    for at in 0..word.len() {
        let rest = &word[at..];
        if ends(rest) {
            return Some(at);
        }
        let begins = rest.starts_with(b"=?") && !rest.starts_with(b"=?=");
        if begins || rest[0].is_ascii_whitespace() {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests;
