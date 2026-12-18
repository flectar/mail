//! Outlook's winmail.dat (#257): a TNEF stream ([MS-OXTNEF]) that Outlook
//! and Exchange send in place of a message's files when the sender writes in
//! Rich Text. Other mail apps can't open the file it arrives as, so the files
//! inside it show in its place.
//!
//! A stream is a signature, a key and a run of attributes, each a level, an
//! id, a length, its data and a checksum (section 2.1.3.2). An attachment's
//! attributes follow the one that starts it, attAttachRendData, and the MAPI
//! properties of attAttachment name it (section 2.1.3.4). An Outlook item
//! attached to the message is a stream of its own inside one of those
//! properties, and its files show with the others, as Evolution and Claws
//! Mail show them, as do those of a winmail.dat sent as a file.

use std::ops::Range;

/// The first four bytes of a stream, little-endian.
const SIGNATURE: u32 = 0x223E_9F78;

/// Attribute tags, the low half of an attribute id, whose high half repeats
/// the type of its data. Writers disagree on the type half, and no tag means
/// two things, so the tag alone says which attribute a record is, as tnef,
/// ktnef and JTNEF read them.
const ATT_ATTACH_RENDDATA: u16 = 0x9002;
const ATT_ATTACH_TITLE: u16 = 0x8010;
const ATT_ATTACH_DATA: u16 = 0x800F;
const ATT_ATTACHMENT: u16 = 0x9005;
const ATT_MSG_PROPS: u16 = 0x9003;
const ATT_OEM_CODEPAGE: u16 = 0x9007;

/// MAPI property ids ([MS-OXPROPS]).
const PID_ATTACH_DATA: u16 = 0x3701;
const PID_ATTACH_FILENAME: u16 = 0x3704;
const PID_ATTACH_METHOD: u16 = 0x3705;
const PID_ATTACH_LONG_FILENAME: u16 = 0x3707;
const PID_ATTACH_MIME_TAG: u16 = 0x370E;
const PID_ATTACH_CONTENT_ID: u16 = 0x3712;
const PID_DISPLAY_NAME: u16 = 0x3001;
const PID_INTERNET_CODEPAGE: u16 = 0x3FDE;

/// MAPI property types.
const PT_SHORT: u16 = 0x0002;
const PT_LONG: u16 = 0x0003;
const PT_FLOAT: u16 = 0x0004;
const PT_DOUBLE: u16 = 0x0005;
const PT_CURRENCY: u16 = 0x0006;
const PT_APPTIME: u16 = 0x0007;
const PT_ERROR: u16 = 0x000A;
const PT_BOOLEAN: u16 = 0x000B;
const PT_OBJECT: u16 = 0x000D;
const PT_I8: u16 = 0x0014;
const PT_STRING8: u16 = 0x001E;
const PT_UNICODE: u16 = 0x001F;
const PT_SYSTIME: u16 = 0x0040;
const PT_CLSID: u16 = 0x0048;
const PT_BINARY: u16 = 0x0102;
const MV_FLAG: u16 = 0x1000;

/// PidTagAttachMethod ([MS-OXCMSG] 2.2.2.9) of an attached Outlook item,
/// whose data is a stream of its own, and of an OLE object, whose data only
/// the app that made it reads. Their data is never in attAttachData
/// ([MS-OXTNEF] 2.3.3.7).
const AF_EMBEDDED_MESSAGE: u32 = 5;
const AF_STORAGE: u32 = 6;

/// IID_IMessage, which the data of an attached Outlook item starts with.
const IID_IMESSAGE: [u8; 16] = [
    0x07, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// The most files a winmail.dat gives. Outlook attaches a few; past this a
/// stream only fills the attachment list.
const MAX_FILES: usize = 500;

/// How deep attached Outlook items inside each other are read, as Claws Mail
/// reads them.
const MAX_DEPTH: usize = 8;

/// Whether an attachment of type `media_type` named `filename` is a
/// winmail.dat: of application/ms-tnef, the type Outlook and Exchange send it
/// as, application/vnd.ms-tnef, or application/ms-tnefx, which JTNEF met, or
/// named winmail.dat with a type that says nothing, as FairEmail tells one.
/// Its signature decides when it's read.
pub fn is_tnef(media_type: Option<&str>, filename: Option<&str>) -> bool {
    let media_type = media_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if [
        "application/ms-tnef",
        "application/vnd.ms-tnef",
        "application/ms-tnefx",
    ]
    .iter()
    .any(|tnef| media_type.eq_ignore_ascii_case(tnef))
    {
        return true;
    }
    (media_type.is_empty() || media_type.eq_ignore_ascii_case("application/octet-stream"))
        && filename.is_some_and(|name| name.trim().eq_ignore_ascii_case("winmail.dat"))
}

/// A file inside a winmail.dat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TnefFile {
    /// The name its sender gave it, without any folders.
    pub name: Option<String>,
    /// Its media type, lowercase, when the sender gave one.
    pub mime_type: Option<String>,
    pub content_id: Option<String>,
    /// Where its bytes are in the winmail.dat.
    pub data: Range<usize>,
}

/// The files inside the winmail.dat `bytes`, in their order there, or None
/// when `bytes` isn't one. A damaged stream gives the files before the
/// damage.
pub fn files(bytes: &[u8]) -> Option<Vec<TnefFile>> {
    let mut found = Vec::new();
    read_stream(bytes, 0..bytes.len(), None, 0, &mut found)?;
    Some(found)
}

/// Text a stream holds: UTF-16, or bytes in the stream's code page.
#[derive(Debug, Clone)]
enum Text {
    Unicode(Range<usize>),
    Ansi(Range<usize>),
}

#[derive(Debug, Default)]
struct Attachment {
    title: Option<Range<usize>>,
    data: Option<Range<usize>>,
    long_name: Option<Text>,
    short_name: Option<Text>,
    display_name: Option<Text>,
    mime_type: Option<Text>,
    content_id: Option<Text>,
    method: Option<u32>,
    binary: Option<Range<usize>>,
    object: Option<Range<usize>>,
}

/// Adds the files of the stream at `range` of `bytes`, `depth` items deep,
/// to `found`, or gives None when no stream starts there. Text the stream
/// names no code page for is in `outer_code_page`, its message's.
fn read_stream(
    bytes: &[u8],
    range: Range<usize>,
    outer_code_page: Option<u32>,
    depth: usize,
    found: &mut Vec<TnefFile>,
) -> Option<()> {
    let mut reader = Reader::within(bytes, range);
    if reader.u32()? != SIGNATURE {
        return None;
    }
    reader.u16()?;
    let mut oem_code_page = None;
    let mut internet_code_page = None;
    let mut attachments: Vec<Attachment> = Vec::new();
    while let Some((tag, data)) = reader.attribute() {
        match tag {
            ATT_OEM_CODEPAGE => {
                oem_code_page = Reader::within(bytes, data).u32().filter(|page| *page != 0);
            }
            ATT_MSG_PROPS => read_properties(bytes, data, |id, value| {
                if let (PID_INTERNET_CODEPAGE, Value::Long(page)) = (id, value) {
                    internet_code_page = Some(page).filter(|page| *page != 0);
                }
            }),
            ATT_ATTACH_RENDDATA => attachments.push(Attachment::default()),
            ATT_ATTACH_TITLE | ATT_ATTACH_DATA | ATT_ATTACHMENT => {
                if attachments.is_empty() {
                    attachments.push(Attachment::default());
                }
                let attachment = attachments.last_mut()?;
                match tag {
                    ATT_ATTACH_TITLE => attachment.title = Some(data),
                    ATT_ATTACH_DATA => attachment.data = Some(data),
                    _ => read_properties(bytes, data, |id, value| attachment.set(id, value)),
                }
            }
            _ => {}
        }
        if attachments.len() > MAX_FILES {
            break;
        }
    }
    // The stream's own code page, else its message's ([MS-OXTNEF] 2.3.3.2).
    let code_page = oem_code_page.or(internet_code_page).or(outer_code_page);
    for attachment in attachments {
        if found.len() >= MAX_FILES {
            break;
        }
        match attachment.method {
            Some(AF_EMBEDDED_MESSAGE) => {
                if depth < MAX_DEPTH
                    && let Some(item) = attachment.object
                    && bytes[item.clone()].starts_with(&IID_IMESSAGE)
                {
                    read_stream(
                        bytes,
                        item.start + IID_IMESSAGE.len()..item.end,
                        code_page,
                        depth + 1,
                        found,
                    );
                }
            }
            Some(AF_STORAGE) => {}
            _ => {
                let Some(file) = attachment.file(bytes, code_page) else {
                    continue;
                };
                // A winmail.dat sent as a file gives the files inside it, as
                // ytnef and Evolution give them, unless it holds none.
                let before = found.len();
                if depth < MAX_DEPTH
                    && bytes[file.data.clone()].starts_with(&SIGNATURE.to_le_bytes())
                {
                    read_stream(bytes, file.data.clone(), code_page, depth + 1, found);
                }
                if found.len() == before {
                    found.push(file);
                }
            }
        }
    }
    Some(())
}

impl Attachment {
    fn set(&mut self, id: u16, value: Value) {
        match (id, value) {
            (PID_ATTACH_LONG_FILENAME, Value::Text(text)) => self.long_name = Some(text),
            (PID_ATTACH_FILENAME, Value::Text(text)) => self.short_name = Some(text),
            (PID_DISPLAY_NAME, Value::Text(text)) => self.display_name = Some(text),
            (PID_ATTACH_MIME_TAG, Value::Text(text)) => self.mime_type = Some(text),
            (PID_ATTACH_CONTENT_ID, Value::Text(text)) => self.content_id = Some(text),
            (PID_ATTACH_METHOD, Value::Long(method)) => self.method = Some(method),
            (PID_ATTACH_DATA, Value::Binary(data)) => self.binary = Some(data),
            (PID_ATTACH_DATA, Value::Object(data)) => self.object = Some(data),
            _ => {}
        }
    }

    /// The file this attachment is, when its data is in the stream.
    fn file(self, bytes: &[u8], code_page: Option<u32>) -> Option<TnefFile> {
        let data = self.data.or(self.binary)?;
        let text = |text: &Text| decode(bytes, text, code_page);
        // PidTagAttachLongFilename, then attAttachTitle, which a writer fills
        // from it ([MS-OXTNEF] 2.2.3.9), then the name Outlook shows, then the
        // short one.
        let name = self
            .long_name
            .iter()
            .map(text)
            .chain(
                self.title
                    .map(|title| decode(bytes, &Text::Ansi(title), code_page)),
            )
            .chain(
                [&self.display_name, &self.short_name]
                    .into_iter()
                    .flatten()
                    .map(text),
            )
            .map(|name| without_folders(&name).to_owned())
            .find(|name| !name.is_empty());
        Some(TnefFile {
            name,
            mime_type: self
                .mime_type
                .as_ref()
                .map(text)
                .and_then(|value| media_type(&value)),
            content_id: self
                .content_id
                .as_ref()
                .map(|value| text(value).trim().to_owned())
                .filter(|value| !value.is_empty()),
            data,
        })
    }
}

/// A name without the folders a sender's path put before it.
pub(super) fn without_folders(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name).trim()
}

/// `value` as a media type, lowercase and without parameters, when it's one
/// ([RFC 6838] 4.2).
pub(super) fn media_type(value: &str) -> Option<String> {
    let value = value.split(';').next()?.trim().to_ascii_lowercase();
    let (kind, subtype) = value.split_once('/')?;
    let name = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&byte))
    };
    (name(kind) && name(subtype)).then_some(value)
}

/// Reads the MAPI properties at `range` of `bytes` ([MS-OXTNEF] 2.1.3.4),
/// giving `each` the id and first value of each one, up to the first it
/// can't read.
fn read_properties(bytes: &[u8], range: Range<usize>, mut each: impl FnMut(u16, Value)) {
    let mut reader = Reader::within(bytes, range);
    let Some(count) = reader.u32() else {
        return;
    };
    for _ in 0..count {
        let Some((id, value)) = reader.property() else {
            return;
        };
        if let Some(value) = value {
            each(id, value);
        }
    }
}

/// A property's value, as far as files need one.
enum Value {
    Long(u32),
    Text(Text),
    Binary(Range<usize>),
    Object(Range<usize>),
    Other,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// A reader of `range` of `bytes`.
    fn within(bytes: &'a [u8], range: Range<usize>) -> Self {
        Self {
            bytes: &bytes[..range.end],
            at: range.start,
        }
    }

    fn take(&mut self, length: usize) -> Option<Range<usize>> {
        let end = self.at.checked_add(length)?;
        if end > self.bytes.len() {
            return None;
        }
        let range = self.at..end;
        self.at = end;
        Some(range)
    }

    fn u16(&mut self) -> Option<u16> {
        let range = self.take(2)?;
        Some(u16::from_le_bytes(self.bytes[range].try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        let range = self.take(4)?;
        Some(u32::from_le_bytes(self.bytes[range].try_into().ok()?))
    }

    /// The next attribute's tag and data, or None at the end of the stream
    /// or where it stops short. The checksum isn't checked: Outlook writes
    /// wrong ones, and ktnef, Roundcube and Horde never check it either.
    fn attribute(&mut self) -> Option<(u16, Range<usize>)> {
        self.take(1)?;
        let id = self.u32()?;
        let length = self.u32()?;
        let data = self.take(usize::try_from(length).ok()?)?;
        self.take(2)?;
        Some(((id & 0xFFFF) as u16, data))
    }

    /// The next property's id and first value.
    fn property(&mut self) -> Option<(u16, Option<Value>)> {
        let kind = self.u16()?;
        let id = self.u16()?;
        if id >= 0x8000 {
            // A named property: its set's GUID, then a number or a name.
            self.take(16)?;
            match self.u32()? {
                0 => {
                    self.u32()?;
                }
                1 => {
                    let length = self.u32()?;
                    self.take(padded(length)?)?;
                }
                _ => return None,
            }
        }
        let base = kind & !MV_FLAG;
        let count = if kind & MV_FLAG != 0 || is_variable(base) {
            self.u32()?
        } else {
            1
        };
        // Each value takes 4 bytes at least, which bounds a count a damaged
        // stream claims.
        if usize::try_from(count).ok()? > (self.bytes.len() - self.at) / 4 {
            return None;
        }
        let mut first = None;
        for _ in 0..count {
            let value = self.value(base)?;
            if first.is_none() {
                first = Some(value);
            }
        }
        Some((id, first))
    }

    fn value(&mut self, kind: u16) -> Option<Value> {
        let fixed = match kind {
            PT_SHORT | PT_BOOLEAN => 2,
            PT_LONG | PT_FLOAT | PT_ERROR => 4,
            PT_DOUBLE | PT_CURRENCY | PT_APPTIME | PT_I8 | PT_SYSTIME => 8,
            PT_CLSID => 16,
            PT_STRING8 | PT_UNICODE | PT_BINARY | PT_OBJECT => 0,
            _ => return None,
        };
        if fixed > 0 {
            let range = self.take(padded(fixed)?)?;
            return Some(if kind == PT_LONG {
                Value::Long(Reader::within(self.bytes, range).u32()?)
            } else {
                Value::Other
            });
        }
        let length = self.u32()?;
        let range = self.take(padded(length)?)?;
        let data = range.start..range.start + usize::try_from(length).ok()?;
        Some(match kind {
            PT_STRING8 => Value::Text(Text::Ansi(data)),
            PT_UNICODE => Value::Text(Text::Unicode(data)),
            PT_BINARY => Value::Binary(data),
            _ => Value::Object(data),
        })
    }
}

fn is_variable(kind: u16) -> bool {
    matches!(kind, PT_STRING8 | PT_UNICODE | PT_BINARY | PT_OBJECT)
}

/// `length` rounded up to a multiple of 4, as property values are.
fn padded(length: u32) -> Option<usize> {
    usize::try_from(length.checked_add(3)? & !3).ok()
}

/// The text at `text`, up to its first NUL. Byte text is in the stream's
/// code page, or Windows-1252 when it names none this can read.
fn decode(bytes: &[u8], text: &Text, code_page: Option<u32>) -> String {
    match text {
        Text::Unicode(range) => {
            let units = bytes[range.clone()]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .take_while(|unit| *unit != 0);
            char::decode_utf16(units)
                .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        }
        Text::Ansi(range) => {
            let bytes = &bytes[range.clone()];
            let bytes = bytes.split(|byte| *byte == 0).next().unwrap_or(bytes);
            let encoding = code_page
                .and_then(encoding_for)
                .unwrap_or(encoding_rs::WINDOWS_1252);
            encoding.decode_without_bom_handling(bytes).0.into_owned()
        }
    }
}

/// The encoding of Windows code page `code_page`, if it has one.
pub(super) fn encoding_for(code_page: u32) -> Option<&'static encoding_rs::Encoding> {
    let label = match code_page {
        65001 => "utf-8",
        874 => "windows-874",
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        1250..=1258 => {
            return encoding_rs::Encoding::for_label(format!("windows-{code_page}").as_bytes());
        }
        20866 => "koi8-r",
        21866 => "koi8-u",
        28591 => "iso-8859-1",
        28592..=28606 => {
            return encoding_rs::Encoding::for_label(
                format!("iso-8859-{}", code_page - 28590).as_bytes(),
            );
        }
        51932 => "euc-jp",
        50220..=50222 => "iso-2022-jp",
        54936 => "gb18030",
        10000 => "macintosh",
        _ => return None,
    };
    encoding_rs::Encoding::for_label(label.as_bytes())
}

/// A stream of `attributes`, each a level, an id and its data, with right
/// checksums.
#[cfg(test)]
fn stream(attributes: &[(u8, u32, Vec<u8>)]) -> Vec<u8> {
    let mut bytes = SIGNATURE.to_le_bytes().to_vec();
    bytes.extend(0x0001_u16.to_le_bytes());
    for (level, id, data) in attributes {
        bytes.push(*level);
        bytes.extend(id.to_le_bytes());
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        let sum = data.iter().map(|byte| u32::from(*byte)).sum::<u32>();
        bytes.extend((sum as u16).to_le_bytes());
    }
    bytes
}

/// A winmail.dat holding `files`, each a name and its bytes, named by
/// attAttachTitle alone, as the oldest writers name them.
#[cfg(test)]
pub(crate) fn winmail(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut attributes = Vec::new();
    for (name, data) in files {
        attributes.push((
            2,
            0x0006_9002,
            vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        ));
        attributes.push((2, 0x0001_8010, format!("{name}\0").into_bytes()));
        attributes.push((2, 0x0006_800F, data.to_vec()));
    }
    stream(&attributes)
}

#[cfg(test)]
mod tests {
    use super::*;

    enum Prop<'a> {
        Unicode(u16, &'a str),
        Ansi(u16, &'a [u8]),
        Long(u16, u32),
        Binary(u16, &'a [u8]),
        Object(u16, Vec<u8>),
        /// A named property of type PT_BOOLEAN, numbered, as Outlook writes
        /// some.
        NamedBoolean(u16),
        /// A named property of type PT_UNICODE, by name.
        NamedText(u16, &'a str, &'a str),
    }

    fn pad(bytes: &mut Vec<u8>) {
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
    }

    fn variable(bytes: &mut Vec<u8>, value: &[u8]) {
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend((value.len() as u32).to_le_bytes());
        bytes.extend(value);
        pad(bytes);
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    /// A property list ([MS-OXTNEF] 2.1.3.4).
    fn props(list: &[Prop]) -> Vec<u8> {
        let mut bytes = (list.len() as u32).to_le_bytes().to_vec();
        for prop in list {
            match prop {
                Prop::Unicode(id, text) => {
                    bytes.extend(PT_UNICODE.to_le_bytes());
                    bytes.extend(id.to_le_bytes());
                    variable(&mut bytes, &utf16(text));
                }
                Prop::Ansi(id, text) => {
                    bytes.extend(PT_STRING8.to_le_bytes());
                    bytes.extend(id.to_le_bytes());
                    let mut value = text.to_vec();
                    value.push(0);
                    variable(&mut bytes, &value);
                }
                Prop::Long(id, value) => {
                    bytes.extend(PT_LONG.to_le_bytes());
                    bytes.extend(id.to_le_bytes());
                    bytes.extend(value.to_le_bytes());
                }
                Prop::Binary(id, value) => {
                    bytes.extend(PT_BINARY.to_le_bytes());
                    bytes.extend(id.to_le_bytes());
                    variable(&mut bytes, value);
                }
                Prop::Object(id, value) => {
                    bytes.extend(PT_OBJECT.to_le_bytes());
                    bytes.extend(id.to_le_bytes());
                    variable(&mut bytes, value);
                }
                Prop::NamedBoolean(id) => {
                    bytes.extend(PT_BOOLEAN.to_le_bytes());
                    bytes.extend(id.to_le_bytes());
                    bytes.extend([
                        0x08, 0x20, 0x06, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46,
                    ]);
                    bytes.extend(0_u32.to_le_bytes());
                    bytes.extend(0x850E_u32.to_le_bytes());
                    bytes.extend([1, 0, 0, 0]);
                }
                Prop::NamedText(id, name, value) => {
                    bytes.extend(PT_UNICODE.to_le_bytes());
                    bytes.extend(id.to_le_bytes());
                    bytes.extend([
                        0x29, 0x03, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46,
                    ]);
                    bytes.extend(1_u32.to_le_bytes());
                    let name = utf16(name);
                    bytes.extend((name.len() as u32).to_le_bytes());
                    bytes.extend(&name);
                    pad(&mut bytes);
                    variable(&mut bytes, &utf16(value));
                }
            }
        }
        bytes
    }

    const RENDDATA: u32 = 0x0006_9002;
    const TITLE: u32 = 0x0001_8010;
    const DATA: u32 = 0x0006_800F;
    const ATTACHMENT: u32 = 0x0006_9005;
    const MSG_PROPS: u32 = 0x0006_9003;
    const OEM_CODEPAGE: u32 = 0x0006_9007;
    const VERSION: u32 = 0x0008_9006;
    const MESSAGE_CLASS: u32 = 0x0007_8008;

    fn renddata() -> (u8, u32, Vec<u8>) {
        (
            2,
            RENDDATA,
            [
                1, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0,
            ]
            .to_vec(),
        )
    }

    fn message_head() -> Vec<(u8, u32, Vec<u8>)> {
        vec![
            (1, VERSION, 0x0001_0000_u32.to_le_bytes().to_vec()),
            (1, OEM_CODEPAGE, [0xE4, 0x04, 0, 0, 0, 0, 0, 0].to_vec()),
            (1, MESSAGE_CLASS, b"IPM.Microsoft Mail.Note\0".to_vec()),
        ]
    }

    /// The file `name` holding `data`, as Outlook writes one.
    fn file(name: &str, data: &[u8]) -> Vec<(u8, u32, Vec<u8>)> {
        vec![
            renddata(),
            (2, TITLE, format!("{name}\0").into_bytes()),
            (2, DATA, data.to_vec()),
            (
                2,
                ATTACHMENT,
                props(&[
                    Prop::NamedBoolean(0x8187),
                    Prop::Long(PID_ATTACH_METHOD, 1),
                    Prop::Unicode(PID_ATTACH_LONG_FILENAME, name),
                    Prop::Unicode(PID_DISPLAY_NAME, name),
                    Prop::NamedText(0x8188, "x-flags", "1"),
                ]),
            ),
        ]
    }

    fn listed(bytes: &[u8]) -> Vec<(Option<String>, Vec<u8>)> {
        files(bytes)
            .unwrap()
            .into_iter()
            .map(|file| (file.name, bytes[file.data].to_vec()))
            .collect()
    }

    fn named(name: &str, data: &[u8]) -> (Option<String>, Vec<u8>) {
        (Some(name.to_owned()), data.to_vec())
    }

    #[test]
    fn a_winmail_dat_is_known_by_its_type_or_its_name() {
        for (media_type, name) in [
            (Some("application/ms-tnef"), None),
            (Some("Application/MS-TNEF; name=\"winmail.dat\""), Some("x")),
            (Some("application/vnd.ms-tnef"), Some("winmail.dat")),
            (Some("application/ms-tnefx"), None),
            (Some("application/octet-stream"), Some("WINMAIL.DAT")),
            (None, Some(" winmail.dat ")),
        ] {
            assert!(is_tnef(media_type, name), "{media_type:?} {name:?}");
        }
        for (media_type, name) in [
            (Some("application/pdf"), Some("winmail.dat")),
            (Some("application/octet-stream"), Some("winmail.dat.exe")),
            (None, Some("mail.dat")),
            (None, None),
        ] {
            assert!(!is_tnef(media_type, name), "{media_type:?} {name:?}");
        }
    }

    #[test]
    fn the_files_inside_come_out_in_their_order() {
        let mut attributes = message_head();
        attributes.extend(file("Quarterly report.pdf", b"%PDF-1.7 report"));
        attributes.extend(file("photo.jpg", b"\xFF\xD8\xFF jpeg"));
        let bytes = stream(&attributes);
        assert_eq!(
            listed(&bytes),
            [
                named("Quarterly report.pdf", b"%PDF-1.7 report"),
                named("photo.jpg", b"\xFF\xD8\xFF jpeg"),
            ]
        );
    }

    #[test]
    fn not_a_stream_holds_nothing() {
        assert_eq!(files(b""), None);
        assert_eq!(files(b"%PDF-1.7"), None);
        assert_eq!(files(&0x223E_9F79_u32.to_le_bytes()), None);
        // A stream without attachments holds no files.
        assert_eq!(files(&stream(&[])), Some(Vec::new()));
        assert_eq!(files(&stream(&message_head())), Some(Vec::new()));
    }

    #[test]
    fn names_follow_the_long_name_then_the_title_then_the_others() {
        let attachment = |props_list: &[Prop], title: Option<&str>| {
            let mut attributes = vec![renddata()];
            if let Some(title) = title {
                attributes.push((2, TITLE, format!("{title}\0").into_bytes()));
            }
            attributes.push((2, DATA, b"data".to_vec()));
            attributes.push((2, ATTACHMENT, props(props_list)));
            listed(&stream(&attributes))[0].0.clone()
        };
        assert_eq!(
            attachment(
                &[
                    Prop::Unicode(PID_ATTACH_FILENAME, "BUDGET~1.XLS"),
                    Prop::Unicode(PID_DISPLAY_NAME, "Budget"),
                    Prop::Unicode(PID_ATTACH_LONG_FILENAME, "Budget 2027.xlsx"),
                ],
                Some("BUDGET~1.XLS"),
            )
            .as_deref(),
            Some("Budget 2027.xlsx")
        );
        assert_eq!(
            attachment(
                &[
                    Prop::Unicode(PID_ATTACH_FILENAME, "BUDGET~1.XLS"),
                    Prop::Unicode(PID_DISPLAY_NAME, "Budget"),
                ],
                Some("Budget 2027.xlsx"),
            )
            .as_deref(),
            Some("Budget 2027.xlsx")
        );
        assert_eq!(
            attachment(
                &[
                    Prop::Unicode(PID_ATTACH_FILENAME, "BUDGET~1.XLS"),
                    Prop::Unicode(PID_DISPLAY_NAME, "Budget.xlsx"),
                ],
                None,
            )
            .as_deref(),
            Some("Budget.xlsx")
        );
        assert_eq!(
            attachment(&[Prop::Ansi(PID_ATTACH_FILENAME, b"BUDGET~1.XLS")], None).as_deref(),
            Some("BUDGET~1.XLS")
        );
        // An empty name counts as none.
        assert_eq!(
            attachment(
                &[Prop::Unicode(PID_ATTACH_LONG_FILENAME, "")],
                Some("notes.txt")
            )
            .as_deref(),
            Some("notes.txt")
        );
        // A file without a name still comes out.
        assert_eq!(attachment(&[], None), None);
    }

    #[test]
    fn names_lose_the_folders_a_sender_put_before_them() {
        for (written, shown) in [
            ("C:\\Users\\ana\\Desktop\\plan.docx", "plan.docx"),
            ("../../.bashrc", ".bashrc"),
            ("/etc/passwd", "passwd"),
            ("folder/", "folder/"),
        ] {
            let mut attributes = vec![renddata(), (2, DATA, b"x".to_vec())];
            attributes.push((
                2,
                ATTACHMENT,
                props(&[Prop::Unicode(PID_ATTACH_LONG_FILENAME, written)]),
            ));
            let name = listed(&stream(&attributes))[0].0.clone();
            if shown.ends_with('/') {
                // Nothing after the last folder: no name of its own.
                assert_eq!(name, None, "{written}");
            } else {
                assert_eq!(name.as_deref(), Some(shown), "{written}");
            }
        }
    }

    #[test]
    fn byte_names_read_in_the_code_page_the_stream_names() {
        // "Отчёт.txt" in Windows-1251.
        let cyrillic = b"\xCE\xF2\xF7\xB8\xF2.txt";
        let with = |head: Vec<(u8, u32, Vec<u8>)>| {
            let mut attributes = head;
            attributes.extend([
                renddata(),
                (2, TITLE, [cyrillic.as_slice(), b"\0"].concat()),
                (2, DATA, b"x".to_vec()),
            ]);
            listed(&stream(&attributes))[0].0.clone().unwrap()
        };
        assert_eq!(
            with(vec![(
                1,
                OEM_CODEPAGE,
                [0xE3, 0x04, 0, 0, 0, 0, 0, 0].to_vec()
            )]),
            "Отчёт.txt"
        );
        // No code page of its own: the message's.
        assert_eq!(
            with(vec![
                (1, OEM_CODEPAGE, [0, 0, 0, 0, 0, 0, 0, 0].to_vec()),
                (
                    1,
                    MSG_PROPS,
                    props(&[Prop::Long(PID_INTERNET_CODEPAGE, 1251)])
                ),
            ]),
            "Отчёт.txt"
        );
        // None at all: Windows-1252.
        assert_eq!(with(Vec::new()), "Îò÷¸ò.txt");
        // Unicode names need none.
        let mut attributes = vec![renddata(), (2, DATA, b"x".to_vec())];
        attributes.push((
            2,
            ATTACHMENT,
            props(&[Prop::Unicode(PID_ATTACH_LONG_FILENAME, "報告書 🗂.xlsx")]),
        ));
        assert_eq!(
            listed(&stream(&attributes))[0].0.as_deref(),
            Some("報告書 🗂.xlsx")
        );
    }

    #[test]
    fn data_comes_from_the_attach_data_property_without_attach_data() {
        let attributes = [
            renddata(),
            (
                2,
                ATTACHMENT,
                props(&[
                    Prop::Unicode(PID_ATTACH_LONG_FILENAME, "a.bin"),
                    Prop::Binary(PID_ATTACH_DATA, b"seven b"),
                    Prop::Long(PID_ATTACH_METHOD, 1),
                ]),
            ),
            renddata(),
            (
                2,
                ATTACHMENT,
                props(&[Prop::Unicode(PID_ATTACH_LONG_FILENAME, "empty.txt")]),
            ),
        ];
        // The second has no data and doesn't come out.
        assert_eq!(listed(&stream(&attributes)), [named("a.bin", b"seven b")]);
    }

    #[test]
    fn an_empty_file_comes_out() {
        let attributes = [
            renddata(),
            (2, TITLE, b"empty.txt\0".to_vec()),
            (2, DATA, Vec::new()),
        ];
        assert_eq!(listed(&stream(&attributes)), [named("empty.txt", b"")]);
    }

    #[test]
    fn types_and_content_ids_come_out_when_given() {
        let attributes = [
            renddata(),
            (2, DATA, b"png".to_vec()),
            (
                2,
                ATTACHMENT,
                props(&[
                    Prop::Unicode(PID_ATTACH_LONG_FILENAME, "image001.png"),
                    Prop::Unicode(PID_ATTACH_MIME_TAG, "Image/PNG; name=image001.png"),
                    Prop::Ansi(PID_ATTACH_CONTENT_ID, b" image001.png@01DB4F2A.9C3E1D40 "),
                ]),
            ),
            renddata(),
            (2, DATA, b"x".to_vec()),
            (
                2,
                ATTACHMENT,
                props(&[
                    Prop::Unicode(PID_ATTACH_LONG_FILENAME, "x"),
                    Prop::Unicode(PID_ATTACH_MIME_TAG, "not a type"),
                    Prop::Unicode(PID_ATTACH_CONTENT_ID, ""),
                ]),
            ),
        ];
        let found = files(&stream(&attributes)).unwrap();
        assert_eq!(found[0].mime_type.as_deref(), Some("image/png"));
        assert_eq!(
            found[0].content_id.as_deref(),
            Some("image001.png@01DB4F2A.9C3E1D40")
        );
        assert_eq!(found[1].mime_type, None);
        assert_eq!(found[1].content_id, None);
    }

    #[test]
    fn attached_outlook_items_give_their_files() {
        let inner = |files_inside: &[(&str, &[u8])]| {
            let mut attributes = message_head();
            for (name, data) in files_inside {
                attributes.extend(file(name, data));
            }
            stream(&attributes)
        };
        let item = |nested: Vec<u8>| {
            let mut object = IID_IMESSAGE.to_vec();
            object.extend(nested);
            vec![
                renddata(),
                (2, TITLE, b"Fwd: Contract\0".to_vec()),
                // attAttachData doesn't count for an item.
                (2, DATA, b"ignored".to_vec()),
                (
                    2,
                    ATTACHMENT,
                    props(&[
                        Prop::Unicode(PID_DISPLAY_NAME, "Fwd: Contract"),
                        Prop::Long(PID_ATTACH_METHOD, AF_EMBEDDED_MESSAGE),
                        Prop::Object(PID_ATTACH_DATA, object),
                    ]),
                ),
            ]
        };
        let mut attributes = message_head();
        attributes.extend(file("before.txt", b"1"));
        attributes.extend(item(inner(&[
            ("contract.pdf", b"%PDF"),
            ("terms.txt", b"2"),
        ])));
        attributes.extend(file("after.txt", b"3"));
        assert_eq!(
            listed(&stream(&attributes)),
            [
                named("before.txt", b"1"),
                named("contract.pdf", b"%PDF"),
                named("terms.txt", b"2"),
                named("after.txt", b"3"),
            ]
        );

        // Items inside items, as deep as they're read.
        let mut nested = inner(&[("deepest.txt", b"d")]);
        for _ in 0..MAX_DEPTH {
            nested = stream(&item(nested));
        }
        assert_eq!(listed(&nested), [named("deepest.txt", b"d")]);
        let too_deep = stream(&item(nested));
        assert!(listed(&too_deep).is_empty());

        // An object that isn't an Outlook item gives nothing.
        let mut attributes = vec![renddata()];
        attributes.push((
            2,
            ATTACHMENT,
            props(&[
                Prop::Long(PID_ATTACH_METHOD, AF_EMBEDDED_MESSAGE),
                Prop::Object(
                    PID_ATTACH_DATA,
                    [[0xAA; 16].as_slice(), &inner(&[("x", b"x")])].concat(),
                ),
            ]),
        ));
        assert!(listed(&stream(&attributes)).is_empty());
    }

    #[test]
    fn a_winmail_dat_sent_as_a_file_gives_its_files() {
        let mut inner = message_head();
        inner.extend(file("inside.txt", b"in"));
        let mut attributes = message_head();
        attributes.extend(file("winmail.dat", &stream(&inner)));
        attributes.extend(file("next.txt", b"n"));
        assert_eq!(
            listed(&stream(&attributes)),
            [named("inside.txt", b"in"), named("next.txt", b"n")]
        );
        // One holding no files stays a file.
        let empty = stream(&message_head());
        let attributes = file("winmail.dat", &empty);
        assert_eq!(listed(&stream(&attributes)), [named("winmail.dat", &empty)]);
    }

    #[test]
    fn ole_objects_give_nothing() {
        let attributes = [
            (
                2,
                RENDDATA,
                [2, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0x20, 0, 0x20, 0, 0, 0, 0, 0].to_vec(),
            ),
            (2, TITLE, b"Picture (Device Independent Bitmap)\0".to_vec()),
            (2, DATA, b"legacy".to_vec()),
            (
                2,
                ATTACHMENT,
                props(&[
                    Prop::Long(PID_ATTACH_METHOD, AF_STORAGE),
                    Prop::Object(PID_ATTACH_DATA, [0x0B; 40].to_vec()),
                ]),
            ),
        ];
        assert!(listed(&stream(&attributes)).is_empty());
    }

    #[test]
    fn the_tag_alone_names_an_attribute_and_checksums_dont_count() {
        // Ids with other type bits, from damaged streams tnef keeps in its
        // tests, and a wrong checksum.
        let mut bytes = stream(&[
            (2, 0x0000_9002, vec![0; 14]),
            (2, TITLE, b"one.txt\0".to_vec()),
            (2, DATA, b"1".to_vec()),
            (2, 0x0008_9002, vec![0; 14]),
            (2, TITLE, b"two.txt\0".to_vec()),
            (2, DATA, b"2".to_vec()),
        ]);
        let checksum = bytes.len() - 2;
        bytes[checksum] ^= 0xFF;
        assert_eq!(
            listed(&bytes),
            [named("one.txt", b"1"), named("two.txt", b"2")]
        );
    }

    #[test]
    fn attributes_before_the_first_attachment_start_one() {
        let attributes = [
            (2, TITLE, b"early.txt\0".to_vec()),
            (2, DATA, b"e".to_vec()),
            renddata(),
            (2, TITLE, b"late.txt\0".to_vec()),
            (2, DATA, b"l".to_vec()),
        ];
        assert_eq!(
            listed(&stream(&attributes)),
            [named("early.txt", b"e"), named("late.txt", b"l")]
        );
    }

    #[test]
    fn a_cut_stream_gives_the_files_before_the_cut() {
        let mut attributes = message_head();
        attributes.extend(file("first.txt", b"first"));
        attributes.extend(file("second.txt", b"second"));
        let whole = stream(&attributes);
        let second = whole
            .windows(b"second".len())
            .position(|window| window == b"second")
            .unwrap();
        assert_eq!(listed(&whole[..second]), [named("first.txt", b"first")]);
        // Trailing bytes after the last attribute don't count.
        let mut longer = whole.clone();
        longer.extend(b"\0\0\0garbage");
        assert_eq!(listed(&longer).len(), 2);
        // Every cut and every changed byte reads without a panic.
        for end in 0..whole.len() {
            files(&whole[..end]);
        }
        for at in 0..whole.len() {
            for flip in [0x01, 0x80, 0xFF] {
                let mut changed = whole.clone();
                changed[at] ^= flip;
                files(&changed);
            }
        }
    }

    #[test]
    fn damaged_property_lists_stop_where_they_break() {
        // A count no stream holds, a value longer than its list, and a name
        // kind that isn't one: each stops its list, keeping what came first.
        let mut huge_count = props(&[Prop::Unicode(PID_ATTACH_LONG_FILENAME, "kept.txt")]);
        huge_count.extend(PT_LONG.to_le_bytes());
        huge_count.extend(PID_ATTACH_METHOD.to_le_bytes());
        huge_count[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut long_value = props(&[Prop::Unicode(PID_ATTACH_LONG_FILENAME, "kept.txt")]);
        long_value[..4].copy_from_slice(&2_u32.to_le_bytes());
        long_value.extend(PT_BINARY.to_le_bytes());
        long_value.extend(PID_ATTACH_DATA.to_le_bytes());
        long_value.extend(1_u32.to_le_bytes());
        long_value.extend(u32::MAX.to_le_bytes());
        let mut many_values = props(&[Prop::Unicode(PID_ATTACH_LONG_FILENAME, "kept.txt")]);
        many_values[..4].copy_from_slice(&2_u32.to_le_bytes());
        many_values.extend((PT_LONG | MV_FLAG).to_le_bytes());
        many_values.extend(0x1234_u16.to_le_bytes());
        many_values.extend(u32::MAX.to_le_bytes());
        let mut bad_kind = props(&[Prop::Unicode(PID_ATTACH_LONG_FILENAME, "kept.txt")]);
        bad_kind[..4].copy_from_slice(&2_u32.to_le_bytes());
        bad_kind.extend(PT_LONG.to_le_bytes());
        bad_kind.extend(0x8001_u16.to_le_bytes());
        bad_kind.extend([0; 16]);
        bad_kind.extend(7_u32.to_le_bytes());
        for list in [huge_count, long_value, many_values, bad_kind] {
            let attributes = [renddata(), (2, DATA, b"x".to_vec()), (2, ATTACHMENT, list)];
            assert_eq!(listed(&stream(&attributes)), [named("kept.txt", b"x")]);
        }
    }

    #[test]
    fn a_stream_gives_at_most_so_many_files() {
        let mut attributes = Vec::new();
        for index in 0..MAX_FILES + 10 {
            attributes.push(renddata());
            attributes.push((2, TITLE, format!("{index}.txt\0").into_bytes()));
            attributes.push((2, DATA, b"x".to_vec()));
        }
        let found = files(&stream(&attributes)).unwrap();
        assert_eq!(found.len(), MAX_FILES);
        assert_eq!(found[0].name.as_deref(), Some("0.txt"));
    }
}
