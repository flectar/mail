//! The Rich Text bodies of Outlook's .msg files (#257). Outlook keeps a
//! message's RTF compressed ([MS-OXRTFCP]), and when the message was written
//! in HTML or plain text it keeps that inside the RTF, which gives it back
//! ([MS-OXRTFEX]). RTF written as RTF only gives its text.

use encoding_rs::Encoding;

/// What a compressed body's dictionary starts with ([MS-OXRTFCP] 2.1.2.1).
const PRELOAD: &[u8; 207] =
    b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \
\\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier\
{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

/// COMPTYPE of a compressed body, "LZFu", and of one kept as it is, "MELA"
/// ([MS-OXRTFCP] 2.1.3.1.1).
const COMPRESSED: u32 = 0x7546_5A4C;
const UNCOMPRESSED: u32 = 0x414C_454D;

/// The dictionary is a ring of 4096 bytes ([MS-OXRTFCP] 2.1.3.1.4).
const DICTIONARY: usize = 4096;

/// The RTF a body of PidTagRtfCompressed holds ([MS-OXRTFCP] 2.2), or None
/// when it's damaged, as one whose checksum is wrong is, or would be longer
/// than `max` bytes.
pub(crate) fn decompress(bytes: &[u8], max: usize) -> Option<Vec<u8>> {
    let field = |at: usize| {
        let field = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes(field.try_into().ok()?))
    };
    let size = usize::try_from(field(0)?).ok()?;
    let raw_size = usize::try_from(field(4)?).ok()?;
    let kind = field(8)?;
    let crc = field(12)?;
    if raw_size > max {
        return None;
    }
    match kind {
        UNCOMPRESSED => {
            let contents = bytes.get(16..)?;
            Some(contents[..raw_size.min(contents.len())].to_vec())
        }
        COMPRESSED => {
            // COMPSIZE counts what follows it, the rest of the header too.
            let contents = bytes.get(16..size.checked_add(4)?)?;
            (checksum(contents) == crc).then(|| expand(contents, raw_size))
        }
        _ => None,
    }
}

/// The `raw_size` bytes of RTF the runs in `contents` hold
/// ([MS-OXRTFCP] 2.2.1): each control byte says, low bit first, whether
/// each of the next eight tokens is a byte as it is or a reference to bytes
/// already written to the dictionary. A reference to where the next byte
/// goes ends them.
fn expand(contents: &[u8], raw_size: usize) -> Vec<u8> {
    let mut dictionary = [0_u8; DICTIONARY];
    dictionary[..PRELOAD.len()].copy_from_slice(PRELOAD);
    let mut write = PRELOAD.len();
    let mut out = Vec::with_capacity(raw_size.min(contents.len().saturating_mul(8)));
    let mut at = 0;
    'runs: while out.len() < raw_size {
        let Some(&control) = contents.get(at) else {
            break;
        };
        at += 1;
        for bit in 0..8 {
            let (offset, length) = if control & (1 << bit) == 0 {
                let Some(&byte) = contents.get(at) else {
                    break 'runs;
                };
                at += 1;
                dictionary[write] = byte;
                (write, 1)
            } else {
                let Some(&[high, low]) = contents.get(at..at + 2) else {
                    break 'runs;
                };
                at += 2;
                let reference = u16::from_be_bytes([high, low]);
                let offset = usize::from(reference >> 4);
                if offset == write {
                    break 'runs;
                }
                (offset, usize::from(reference & 0xF) + 2)
            };
            for index in 0..length {
                let byte = dictionary[(offset + index) % DICTIONARY];
                out.push(byte);
                dictionary[write] = byte;
                write = (write + 1) % DICTIONARY;
            }
            if out.len() >= raw_size {
                break 'runs;
            }
        }
    }
    out.truncate(raw_size);
    out
}

/// The CRC of a compressed body: CRC-32's reflected polynomial, starting
/// from zero, with no final XOR ([MS-OXRTFCP] 2.1.3.2).
fn checksum(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0_u32; 256];
        let mut index = 0;
        while index < 256 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 8 {
                value = if value & 1 == 1 {
                    (value >> 1) ^ 0xEDB8_8320
                } else {
                    value >> 1
                };
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    bytes.iter().fold(0, |crc, byte| {
        TABLE[((crc ^ u32::from(*byte)) & 0xFF) as usize] ^ (crc >> 8)
    })
}

/// What an RTF body was written as before Outlook kept it as RTF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Html,
    Text,
    Rtf,
}

/// What `rtf` was written as, from the first 10 tokens of a document that
/// starts as RTF does, which name \fromhtml1 or \fromtext when it holds
/// HTML or plain text ([MS-OXRTFEX] 2.2.3.1). Anything but a group's start
/// or a control word among them makes it RTF.
pub(crate) fn origin(rtf: &[u8]) -> Origin {
    if !rtf.starts_with(b"{\\rtf1") {
        return Origin::Rtf;
    }
    let mut lexer = Lexer::new(rtf);
    for _ in 0..10 {
        match lexer.next() {
            Some(Token::Open) => {}
            Some(Token::Word(b"fromhtml", Some(1))) => return Origin::Html,
            Some(Token::Word(b"fromtext", _)) => return Origin::Text,
            Some(Token::Word(..)) => {}
            _ => return Origin::Rtf,
        }
    }
    Origin::Rtf
}

/// The HTML document `rtf` holds ([MS-OXRTFEX] 2.2.3.2).
pub(crate) fn html(rtf: &[u8]) -> String {
    read(rtf, Mode::Html)
}

/// The text of `rtf`: the plain text it holds, or the text it shows
/// ([MS-OXRTFEX] 2.2.3.3).
pub(crate) fn text(rtf: &[u8]) -> String {
    read(rtf, Mode::Text)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Html,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Open,
    Close,
    /// A control word and its parameter.
    Word(&'a [u8], Option<i32>),
    /// A control symbol, a backslash and the character after it.
    Symbol(u8),
    /// A byte written as \'hh.
    Hex(u8),
    /// Bytes of text, up to the next token.
    Text(&'a [u8]),
    /// The data of \binN, which is no RTF.
    Binary,
}

/// The tokens of an RTF document ([MSFT-RTF] "Conventions of an RTF
/// Reader"). Line ends in it are no text.
struct Lexer<'a> {
    rtf: &'a [u8],
    at: usize,
}

impl<'a> Lexer<'a> {
    fn new(rtf: &'a [u8]) -> Self {
        Self { rtf, at: 0 }
    }

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let byte = *self.rtf.get(self.at)?;
            self.at += 1;
            match byte {
                b'{' => return Some(Token::Open),
                b'}' => return Some(Token::Close),
                b'\\' => return self.control(),
                b'\r' | b'\n' => {}
                _ => {
                    let start = self.at - 1;
                    while let Some(byte) = self.rtf.get(self.at)
                        && !matches!(byte, b'{' | b'}' | b'\\' | b'\r' | b'\n')
                    {
                        self.at += 1;
                    }
                    return Some(Token::Text(&self.rtf[start..self.at]));
                }
            }
        }
    }

    /// The control word or symbol after a backslash.
    fn control(&mut self) -> Option<Token<'a>> {
        let first = *self.rtf.get(self.at)?;
        if !first.is_ascii_alphabetic() {
            self.at += 1;
            return Some(match first {
                b'\'' => match self.rtf.get(self.at..self.at + 2).and_then(hex) {
                    Some(byte) => {
                        self.at += 2;
                        Token::Hex(byte)
                    }
                    None => Token::Symbol(first),
                },
                // A backslash before a line end is a paragraph's end.
                b'\r' | b'\n' => Token::Word(b"par", None),
                _ => Token::Symbol(first),
            });
        }
        let start = self.at;
        while self.at - start < 32 && self.rtf.get(self.at).is_some_and(u8::is_ascii_alphabetic) {
            self.at += 1;
        }
        let name = &self.rtf[start..self.at];
        let digits = self.at;
        if self.rtf.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        while self.at - digits < 11 && self.rtf.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        let parameter = std::str::from_utf8(&self.rtf[digits..self.at])
            .ok()
            .and_then(|digits| digits.parse::<i64>().ok())
            .map(|value| value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
        if parameter.is_none() {
            // A lone hyphen is the text after the word.
            self.at = digits;
        }
        if self.rtf.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        if name == b"bin" {
            let length = usize::try_from(parameter.unwrap_or(0)).unwrap_or(0);
            self.at = self.at.saturating_add(length).min(self.rtf.len());
            return Some(Token::Binary);
        }
        Some(Token::Word(name, parameter))
    }
}

fn hex(pair: &[u8]) -> Option<u8> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    Some((digit(pair[0])? * 16 + digit(pair[1])?) as u8)
}

/// What a group holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Destination {
    /// Text, or HTML outside the original's markup.
    Body,
    /// The original's markup, in an \htmltag group.
    HtmlTag,
    /// The font table, which gives each font its code page.
    Fonts,
    /// Nothing that shows.
    Skipped,
}

/// The state a group starts with its outer group's, and gives back at its
/// end.
#[derive(Debug, Clone, Copy)]
struct Group {
    destination: Destination,
    /// Text \htmlrtf left out of the HTML.
    suppressed: bool,
    /// How many characters stand in for a Unicode character after \uN.
    unicode_skip: usize,
    /// The selected font's code page, when it names one.
    code_page: Option<&'static Encoding>,
}

/// Groups that show no text ([MSFT-RTF]), besides those starting with \*,
/// which a reader that doesn't know them skips.
const SKIPPED: &[&[u8]] = &[
    b"colortbl",
    b"stylesheet",
    b"info",
    b"pict",
    b"object",
    b"objdata",
    b"fldinst",
    b"header",
    b"headerl",
    b"headerr",
    b"headerf",
    b"footer",
    b"footerl",
    b"footerr",
    b"footerf",
    b"filetbl",
    b"listtable",
    b"listoverridetable",
    b"revtbl",
    b"rsidtbl",
    b"xmlnstbl",
    b"themedata",
    b"colorschememapping",
    b"datastore",
    b"latentstyles",
    b"mhtmltag",
    b"nonshppict",
];

/// The most groups inside each other that are read. Deeper ones are read as
/// the one they're in.
const MAX_GROUPS: usize = 1024;

fn read(rtf: &[u8], mode: Mode) -> String {
    let mut lexer = Lexer::new(rtf);
    let mut out = Output::default();
    let mut default_code_page = encoding_rs::WINDOWS_1252;
    let mut fonts: Vec<(i32, &'static Encoding)> = Vec::new();
    let mut font_entry: Option<i32> = None;
    let mut group = Group {
        destination: Destination::Body,
        suppressed: false,
        unicode_skip: 1,
        code_page: None,
    };
    let mut outer: Vec<Group> = Vec::new();
    // Groups past MAX_GROUPS deep, read as the one they're in.
    let mut deeper = 0_usize;
    // A group's first token, which can make it a destination.
    let mut opened = false;
    let mut ignorable = false;
    // Characters still to skip after a Unicode character.
    let mut skip = 0_usize;
    while let Some(token) = lexer.next() {
        let first = std::mem::take(&mut opened);
        let starred = std::mem::take(&mut ignorable);
        match token {
            Token::Open => {
                skip = 0;
                if outer.len() < MAX_GROUPS {
                    outer.push(group);
                    opened = true;
                } else {
                    deeper += 1;
                }
            }
            Token::Close => {
                skip = 0;
                if deeper > 0 {
                    deeper -= 1;
                } else if let Some(previous) = outer.pop() {
                    if group.destination == Destination::Fonts
                        && previous.destination != Destination::Fonts
                    {
                        font_entry = None;
                    }
                    group = previous;
                }
            }
            Token::Symbol(b'*') if first => {
                // `{\*\name`: the group is that destination's.
                opened = true;
                ignorable = true;
            }
            Token::Word(name, parameter) if first => {
                group.destination = match group.destination {
                    Destination::Skipped => Destination::Skipped,
                    _ if name == b"htmltag" && starred && mode == Mode::Html => {
                        Destination::HtmlTag
                    }
                    _ if starred || SKIPPED.contains(&name) => Destination::Skipped,
                    _ if name == b"fonttbl" => Destination::Fonts,
                    destination => destination,
                };
                if group.destination != Destination::Skipped {
                    word(
                        name,
                        parameter,
                        mode,
                        &mut group,
                        &mut out,
                        &mut skip,
                        &mut default_code_page,
                        &mut fonts,
                        &mut font_entry,
                    );
                }
            }
            _ if group.destination == Destination::Skipped => {}
            Token::Word(name, parameter) => word(
                name,
                parameter,
                mode,
                &mut group,
                &mut out,
                &mut skip,
                &mut default_code_page,
                &mut fonts,
                &mut font_entry,
            ),
            _ if group.destination == Destination::Fonts => {}
            _ if mode == Mode::Html
                && group.suppressed
                && group.destination == Destination::Body => {}
            Token::Binary => {}
            Token::Symbol(_) if skip > 0 => skip -= 1,
            Token::Symbol(symbol) => {
                let character = match (symbol, group.destination) {
                    (b'{' | b'}' | b'\\', _) => Some(char::from(symbol)),
                    (b'~', _) => Some('\u{A0}'),
                    // A soft hyphen in the original's markup, a hyphen
                    // that doesn't break elsewhere ([MS-OXRTFEX]
                    // 2.1.3.1.4.2, [MSFT-RTF]).
                    (b'_', Destination::HtmlTag) => Some('\u{AD}'),
                    (b'_', _) => Some('\u{2011}'),
                    _ => None,
                };
                if let Some(character) = character {
                    out.push(character);
                }
            }
            Token::Hex(byte) => {
                if skip > 0 {
                    skip -= 1;
                } else {
                    let code_page = text_code_page(&group, default_code_page);
                    out.push_bytes(&[byte], code_page);
                }
            }
            Token::Text(bytes) => {
                let skipped = skip.min(bytes.len());
                skip -= skipped;
                let code_page = text_code_page(&group, default_code_page);
                out.push_bytes(&bytes[skipped..], code_page);
            }
        }
    }
    out.finish()
}

/// The code page bytes of text in `group` are in: the selected font's, or
/// in the original's markup the document's ([MS-OXRTFEX] 2.2.3.2).
fn text_code_page(group: &Group, default: &'static Encoding) -> &'static Encoding {
    match group.destination {
        Destination::HtmlTag => default,
        _ => group.code_page.unwrap_or(default),
    }
}

/// Acts on control word `name`.
#[allow(clippy::too_many_arguments)]
fn word(
    name: &[u8],
    parameter: Option<i32>,
    mode: Mode,
    group: &mut Group,
    out: &mut Output,
    skip: &mut usize,
    default_code_page: &mut &'static Encoding,
    fonts: &mut Vec<(i32, &'static Encoding)>,
    font_entry: &mut Option<i32>,
) {
    // A Unicode character's stand-in ends at a control word, unless the
    // word is one for a character, which stands in for it.
    let skipping = std::mem::take(skip);
    match name {
        b"ansicpg" => {
            if let Some(encoding) = parameter
                .and_then(|page| u32::try_from(page).ok())
                .and_then(super::tnef::encoding_for)
            {
                *default_code_page = encoding;
            }
            return;
        }
        b"mac" => {
            *default_code_page = encoding_rs::MACINTOSH;
            return;
        }
        b"uc" => {
            group.unicode_skip = usize::try_from(parameter.unwrap_or(1)).unwrap_or(0).min(16);
            return;
        }
        b"f" => {
            let number = parameter.unwrap_or(0);
            if group.destination == Destination::Fonts {
                *font_entry = Some(number);
            } else {
                group.code_page = fonts
                    .iter()
                    .rev()
                    .find(|(font, _)| *font == number)
                    .map(|(_, code_page)| *code_page);
            }
            return;
        }
        b"fcharset" | b"cpg" if group.destination == Destination::Fonts => {
            let code_page = match (name, parameter) {
                (b"fcharset", Some(charset)) => charset_code_page(charset),
                (_, Some(page)) => u32::try_from(page).ok(),
                _ => None,
            };
            if let (Some(font), Some(encoding)) =
                (*font_entry, code_page.and_then(super::tnef::encoding_for))
            {
                fonts.retain(|(number, _)| *number != font);
                fonts.push((font, encoding));
            }
            return;
        }
        b"htmlrtf" => {
            group.suppressed = parameter != Some(0);
            return;
        }
        _ => {}
    }
    if group.destination == Destination::Fonts
        || (group.suppressed && group.destination == Destination::Body && mode == Mode::Html)
    {
        return;
    }
    let character = match name {
        b"lquote" => "\u{2018}",
        b"rquote" => "\u{2019}",
        b"ldblquote" => "\u{201C}",
        b"rdblquote" => "\u{201D}",
        b"bullet" => "\u{2022}",
        b"endash" => "\u{2013}",
        b"emdash" => "\u{2014}",
        b"emspace" => "\u{2003}",
        b"enspace" => "\u{2002}",
        b"qmspace" => "\u{2005}",
        b"zwj" => "\u{200D}",
        b"zwnj" => "\u{200C}",
        b"ltrmark" => "\u{200E}",
        b"rtlmark" => "\u{200F}",
        _ => "",
    };
    if !character.is_empty() {
        if skipping > 0 {
            *skip = skipping - 1;
        } else {
            out.push_str(character);
        }
        return;
    }
    let text = match name {
        b"par" | b"line" => "\r\n",
        b"row" | b"page" | b"sect" if mode == Mode::Text => "\r\n",
        b"tab" => "\t",
        b"cell" if mode == Mode::Text => "\t",
        b"u" => {
            if let Some(value) = parameter {
                // A negative value is a code unit above 0x7FFF.
                out.push_unit(value as u16);
                *skip = group.unicode_skip;
            }
            return;
        }
        _ => return,
    };
    out.push_str(text);
}

/// The code page of font charset `charset` ([MSFT-RTF] \fcharset). The ANSI,
/// default and symbol charsets mean the document's own.
fn charset_code_page(charset: i32) -> Option<u32> {
    Some(match charset {
        77 => 10000,
        78 | 128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        _ => return None,
    })
}

/// Text as it is read: bytes wait for those of the same character in a
/// multibyte code page, and a UTF-16 high surrogate for its low one.
#[derive(Default)]
struct Output {
    text: String,
    bytes: Vec<u8>,
    code_page: Option<&'static Encoding>,
    high_surrogate: Option<u16>,
}

impl Output {
    fn push_bytes(&mut self, bytes: &[u8], code_page: &'static Encoding) {
        if bytes.is_empty() {
            return;
        }
        if self.code_page != Some(code_page) {
            self.flush();
            self.code_page = Some(code_page);
        }
        self.bytes.extend_from_slice(bytes);
    }

    fn push(&mut self, character: char) {
        self.flush();
        self.text.push(character);
    }

    fn push_str(&mut self, text: &str) {
        self.flush();
        self.text.push_str(text);
    }

    fn push_unit(&mut self, unit: u16) {
        let high = self.high_surrogate.take();
        self.flush();
        if let Some(high) = high {
            if let Some(Ok(character)) = char::decode_utf16([high, unit]).next()
                && character.len_utf16() == 2
            {
                self.text.push(character);
                return;
            }
            self.text.push(char::REPLACEMENT_CHARACTER);
        }
        match unit {
            0xD800..=0xDBFF => self.high_surrogate = Some(unit),
            unit => self
                .text
                .push(char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER)),
        }
    }

    fn flush(&mut self) {
        if self.high_surrogate.take().is_some() {
            self.text.push(char::REPLACEMENT_CHARACTER);
        }
        if let Some(code_page) = self.code_page
            && !self.bytes.is_empty()
        {
            let (text, _) = code_page.decode_without_bom_handling(&self.bytes);
            self.text.push_str(&text);
            self.bytes.clear();
        }
    }

    fn finish(mut self) -> String {
        self.flush();
        self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    /// The examples of [MS-OXRTFCP] 3.1.1 and 3.1.2.
    #[test]
    fn the_specification_examples_decompress() {
        let simple = bytes(
            "2d0000002b0000004c5a4675f1c5c7a703000a007263706731323542320af32068656c\
             0900206277 05b06c647d0a800fa0"
                .replace(' ', "")
                .as_str(),
        );
        assert_eq!(
            decompress(&simple, 1 << 20).as_deref(),
            Some(&b"{\\rtf1\\ansi\\ansicpg1252\\pard hello world}\r\n"[..])
        );
        // A reference that reads bytes it writes as it goes.
        let repeated = bytes("1a0000001c0000004c5a4675e2d44b51410004205758595a0d6e7d010eb0");
        assert_eq!(
            decompress(&repeated, 1 << 20).as_deref(),
            Some(&b"{\\rtf1 WXYZWXYZWXYZWXYZWXYZ}"[..])
        );

        // A wrong checksum is damage, and so is a body longer than allowed.
        let mut damaged = simple.clone();
        damaged[20] ^= 1;
        assert_eq!(decompress(&damaged, 1 << 20), None);
        assert_eq!(decompress(&simple, 16), None);
        assert_eq!(decompress(&simple[..30], 1 << 20), None);
    }

    #[test]
    fn an_uncompressed_body_is_kept_as_it_is() {
        let mut body = 13_u32.to_le_bytes().to_vec();
        body.extend(7_u32.to_le_bytes());
        body.extend(UNCOMPRESSED.to_le_bytes());
        body.extend(0_u32.to_le_bytes());
        body.extend(b"{\\rtf1}");
        assert_eq!(
            decompress(&body, 1 << 20).as_deref(),
            Some(&b"{\\rtf1}"[..])
        );
    }

    #[test]
    fn the_first_tokens_say_what_a_body_was_written_as() {
        assert_eq!(
            origin(b"{\\rtf1\\ansi\\ansicpg1252\\fromhtml1 \\deff0{\\fonttbl"),
            Origin::Html
        );
        assert_eq!(origin(b"{\\rtf1\\ansi\\fromtext \\deff0"), Origin::Text);
        assert_eq!(
            origin(b"{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Arial;}}"),
            Origin::Rtf
        );
        // Text before it, or \fromhtml1 past the tenth token, is RTF.
        assert_eq!(origin(b"{\\rtf1 text\\fromhtml1"), Origin::Rtf);
        assert_eq!(
            origin(b"{\\rtf1\\a\\b\\c\\d\\e\\f\\g\\h\\i\\fromhtml1"),
            Origin::Rtf
        );
        assert_eq!(origin(b"{\\pict\\fromhtml1"), Origin::Rtf);
    }

    /// The example of [MS-OXRTFEX] 3.1, as Outlook encapsulates HTML.
    const ENCAPSULATED: &str = "{\\rtf1\\ansi\\ansicpg1251\\fromhtml1 \\deff0{\\fonttbl\r\n\
        {\\f0\\fswiss\\fcharset204 Arial;}\r\n\
        {\\f1\\fmodern Courier New;}\r\n\
        {\\f2\\fnil\\fcharset2 Symbol;}\r\n\
        {\\f3\\fmodern\\fcharset0 Courier New;}}\r\n\
        {\\colortbl\\red0\\green0\\blue0;\\red0\\green0\\blue255;}\r\n\
        \\uc1\\pard\\plain\\deftab360 \\f0\\fs24 \r\n\
        {\\*\\htmltag19 <html>}\r\n\
        {\\*\\htmltag34 <head>}\r\n\
        {\\*\\htmltag161 <style>}\r\n\
        {\\*\\htmltag241 p \\{ margin: 0 \\}}\r\n\
        {\\*\\htmltag169 </style>}\r\n\
        {\\*\\htmltag41 </head>}\r\n\
        {\\*\\htmltag50 <body>}\\htmlrtf \\lang1049 \\htmlrtf0 \r\n\
        {\\*\\htmltag64 <p>}\\htmlrtf {\\htmlrtf0 \r\n\
        \\'cf\\'f0\\'e8\\'e2\\'e5\\'f2 \\u8212?\\htmlrtf\\'97\\htmlrtf0  caf\\u233\\'e9 &amp; \
        {\\*\\htmltag84 <b>}\\htmlrtf {\\b \\htmlrtf0 bold\\htmlrtf }\\htmlrtf0 \
        {\\*\\htmltag92 </b>}\\tab\\lquote x\\rquote \r\n\
        {\\*\\htmltag244 <o:p>}{\\*\\htmltag252 </o:p>}\\htmlrtf\\par}\\htmlrtf0 \r\n\
        {\\*\\htmltag72 </p>}\r\n\
        {\\*\\htmltag58 </body>}\r\n\
        {\\*\\htmltag27 </html>}}";

    #[test]
    fn encapsulated_html_comes_back() {
        assert_eq!(origin(ENCAPSULATED.as_bytes()), Origin::Html);
        assert_eq!(
            html(ENCAPSULATED.as_bytes()),
            "<html><head><style>p { margin: 0 }</style></head><body>\
             <p>Привет \u{2014} café &amp; <b>bold</b>\t\u{2018}x\u{2019}<o:p></o:p></p>\
             </body></html>"
        );
    }

    #[test]
    fn rtf_gives_its_text() {
        let rtf = b"{\\rtf1\\ansi\\ansicpg1252\\deff0{\\fonttbl{\\f0\\fswiss Arial;}\
            {\\f1\\fnil\\fcharset128 MS Gothic;}}{\\colortbl;\\red255\\green0\\blue0;}\
            {\\*\\generator Riched20}{\\info{\\title Hidden}}\\pard\\f0 Caf\\'e9 \\b bold\\b0\\par\r\n\
            \\f1 \\'82\\'a0\\f0  \\uc0\\u8364 x\\uc1\\u8364?\\tab end\\line {\\field{\\*\\fldinst HYPERLINK \"x\"}\
            {\\fldrslt link}}\\bin3 {}}\\par}";
        assert_eq!(
            text(rtf),
            "Café bold\r\n\u{3042} \u{20AC}x\u{20AC}\tend\r\nlink\r\n"
        );
        // Unicode characters outside the BMP come in two halves.
        assert_eq!(text(b"{\\rtf1 \\u-10179?\\u-8704?}"), "\u{1F600}");
        assert_eq!(text(b"{\\rtf1 \\u-10179?x}"), "\u{FFFD}x");
    }
}
