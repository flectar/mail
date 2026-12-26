//! Outlook's .msg files (#257): a message Outlook saved whole, its MAPI
//! properties laid out in a compound file ([MS-CFB]) as [MS-OXMSG]
//! describes. One becomes the Internet message it stands for, mapped as
//! [MS-OXCMAIL] maps a message's properties to MIME, so it reads, lists its
//! files, saves and imports as a .eml file does.
//!
//! The headers a mail server sent with it, which Outlook keeps, come first.
//! The properties give what they lack, and everything when there are none,
//! as for mail written in Outlook. The body is the best one Outlook kept
//! ([MS-OXBBODY]), HTML when the message was written in HTML, even when
//! Outlook kept that only inside its RTF ([MS-OXRTFEX]). Files come as
//! files, pictures the HTML shows as its parts, and an Outlook item attached
//! to it as a message of its own. Each byte of the result comes from the
//! file, so the same file always gives the same message.

use super::rtf;
use encoding_rs::Encoding;
use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::raw::Raw;
use mail_builder::mime::{BodyPart, MimePart};
use std::io::{Cursor, Read};

/// The first bytes of a compound file ([MS-CFB] 2.2).
const SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// How deep Outlook items attached to each other are read. Deeper ones are
/// left out.
const MAX_DEPTH: usize = 8;

/// The most recipients and files a message gives. Past these a file only
/// fills lists.
const MAX_RECIPIENTS: usize = 2048;
const MAX_ATTACHMENTS: usize = 2048;

/// The longest RTF a compressed body gives.
const MAX_RTF_BYTES: usize = 64 << 20;

/// The most headers kept from named properties.
const MAX_NAMED_HEADERS: usize = 256;

/// MAPI property types ([MS-OXCDATA] 2.11.1).
const PT_LONG: u16 = 0x0003;
const PT_BOOLEAN: u16 = 0x000B;
const PT_SYSTIME: u16 = 0x0040;
const PT_STRING8: u16 = 0x001E;
const PT_UNICODE: u16 = 0x001F;
const PT_BINARY: u16 = 0x0102;

/// Message properties ([MS-OXPROPS]).
const PID_IMPORTANCE: u16 = 0x0017;
const PID_MESSAGE_CLASS: u16 = 0x001A;
const PID_SENSITIVITY: u16 = 0x0036;
const PID_SUBJECT: u16 = 0x0037;
const PID_CLIENT_SUBMIT_TIME: u16 = 0x0039;
const PID_SENT_REPRESENTING_ENTRY_ID: u16 = 0x0041;
const PID_SENT_REPRESENTING_NAME: u16 = 0x0042;
const PID_REPLY_RECIPIENT_ENTRIES: u16 = 0x004F;
const PID_REPLY_RECIPIENT_NAMES: u16 = 0x0050;
const PID_SENT_REPRESENTING_ADDRESS_TYPE: u16 = 0x0064;
const PID_SENT_REPRESENTING_EMAIL_ADDRESS: u16 = 0x0065;
const PID_CONVERSATION_TOPIC: u16 = 0x0070;
const PID_CONVERSATION_INDEX: u16 = 0x0071;
const PID_TRANSPORT_MESSAGE_HEADERS: u16 = 0x007D;
const PID_RECIPIENT_TYPE: u16 = 0x0C15;
const PID_SENDER_ENTRY_ID: u16 = 0x0C19;
const PID_SENDER_NAME: u16 = 0x0C1A;
const PID_SENDER_ADDRESS_TYPE: u16 = 0x0C1E;
const PID_SENDER_EMAIL_ADDRESS: u16 = 0x0C1F;
const PID_MESSAGE_DELIVERY_TIME: u16 = 0x0E06;
const PID_ENTRY_ID: u16 = 0x0FFF;
const PID_BODY: u16 = 0x1000;
const PID_RTF_COMPRESSED: u16 = 0x1009;
const PID_HTML: u16 = 0x1013;
const PID_NATIVE_BODY: u16 = 0x1016;
const PID_INTERNET_MESSAGE_ID: u16 = 0x1035;
const PID_INTERNET_REFERENCES: u16 = 0x1039;
const PID_IN_REPLY_TO_ID: u16 = 0x1042;
const PID_RTF_IN_SYNC: u16 = 0x0E1F;
const PID_DISPLAY_NAME: u16 = 0x3001;
const PID_ADDRESS_TYPE: u16 = 0x3002;
const PID_EMAIL_ADDRESS: u16 = 0x3003;
const PID_CREATION_TIME: u16 = 0x3007;
const PID_LAST_MODIFICATION_TIME: u16 = 0x3008;
const PID_ATTACH_DATA: u16 = 0x3701;
const PID_ATTACH_FILENAME: u16 = 0x3704;
const PID_ATTACH_METHOD: u16 = 0x3705;
const PID_ATTACH_LONG_FILENAME: u16 = 0x3707;
const PID_ATTACH_MIME_TAG: u16 = 0x370E;
const PID_ATTACH_CONTENT_ID: u16 = 0x3712;
const PID_ATTACH_CONTENT_LOCATION: u16 = 0x3713;
const PID_SMTP_ADDRESS: u16 = 0x39FE;
const PID_INTERNET_CODEPAGE: u16 = 0x3FDE;
const PID_MESSAGE_LOCALE_ID: u16 = 0x3FF1;
const PID_MESSAGE_CODEPAGE: u16 = 0x3FFD;
const PID_SENDER_SMTP_ADDRESS: u16 = 0x5D01;
const PID_SENT_REPRESENTING_SMTP_ADDRESS: u16 = 0x5D02;
const PID_RECIPIENT_DISPLAY_NAME: u16 = 0x5FF6;

/// PidTagAttachMethod ([MS-OXCMSG] 2.2.2.9): a file kept in the message, an
/// Outlook item, and an OLE object only the app that made it reads. The
/// others point at files elsewhere, which a message never opens.
const AF_BY_VALUE: u32 = 1;
const AF_EMBEDDED_MESSAGE: u32 = 5;

/// PidTagRecipientType ([MS-OXOMSG] 2.2.3.1): the kind, then flags, of which
/// MAPI_P1 marks a recipient only a resend goes to.
const MAPI_TO: u32 = 1;
const MAPI_CC: u32 = 2;
const MAPI_BCC: u32 = 3;
const MAPI_P1: u32 = 0x1000_0000;

/// The property set of headers an Internet message brought without
/// properties of their own ([MS-OXPROPS] 1.3.2), as it is stored.
const PS_INTERNET_HEADERS: [u8; 16] = [
    0x86, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// The address book UID of a one-off entry ID, an address written as it is
/// ([MS-OXCDATA] 2.2.5.1).
const MUIDOOP: [u8; 16] = [
    0x81, 0x2B, 0x1F, 0xA4, 0xBE, 0xA3, 0x10, 0x19, 0x9D, 0x6E, 0x00, 0xDD, 0x01, 0x0F, 0x54, 0x02,
];

/// What Exchange writes before the headers it keeps for a message.
const HEADERS_PREFIX: &str = "Microsoft Mail Internet Headers Version 2.0";

/// Whether an attachment of type `media_type` named `filename` may be an
/// Outlook message: of application/vnd.ms-outlook, the type Outlook sends
/// one as, or named .msg. Its contents decide when it's read, since other
/// files are named .msg too.
pub fn is_msg(media_type: Option<&str>, filename: Option<&str>) -> bool {
    let media_type = media_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    media_type.eq_ignore_ascii_case("application/vnd.ms-outlook")
        || filename.is_some_and(|name| {
            let name = name.trim();
            name.len() > 4
                && name
                    .get(name.len() - 4..)
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(".msg"))
        })
}

/// Whether `bytes` start as a compound file does, as a .msg file does.
pub fn is_compound_file(bytes: &[u8]) -> bool {
    bytes.starts_with(&SIGNATURE)
}

/// Whether compound file `file` holds a message's properties as a .msg
/// file does, which other compound files, such as Word 97 documents, don't.
/// Only its directory is read.
pub fn holds_message<F: std::io::Read + std::io::Seek>(file: F) -> bool {
    cfb::CompoundFile::open(file).is_ok_and(|file| file.is_stream("/__properties_version1.0"))
}

/// The Internet message ([RFC 5322], [RFC 2045]) Outlook message `bytes`
/// stands for, or None when `bytes` isn't one.
pub fn to_eml(bytes: &[u8]) -> Option<Vec<u8>> {
    if !is_compound_file(bytes) {
        return None;
    }
    let file = cfb::CompoundFile::open(Cursor::new(bytes)).ok()?;
    let mut msg = Msg {
        file,
        // Streams don't share the file's sectors, so all of them together
        // are smaller than it. Reading more than twice that is a file made
        // to look larger than it is.
        budget: (bytes.len() as u64)
            .saturating_mul(2)
            .saturating_add(1 << 20),
        seed: fnv1a(bytes),
        boundaries: 0,
        named_headers: Vec::new(),
    };
    if !msg.file.is_stream("/__properties_version1.0") {
        return None;
    }
    msg.named_headers = msg.named_headers();
    let message = msg.message("", None, 0)?;
    Some(message)
}

struct Msg<'a> {
    file: cfb::CompoundFile<Cursor<&'a [u8]>>,
    /// How many more bytes of streams may be read.
    budget: u64,
    /// What each multipart's boundary starts from.
    seed: u64,
    boundaries: u32,
    /// The ids of named properties that are headers, and their names.
    named_headers: Vec<(u16, String)>,
}

/// The properties of one storage: the fixed ones from its properties
/// stream, and its own streams, which hold the others.
struct Properties {
    storage: String,
    fixed: Vec<(u32, [u8; 8])>,
    /// The code page of its byte strings.
    code_page: &'static Encoding,
}

impl Properties {
    fn value(&self, id: u16, kind: u16) -> Option<[u8; 8]> {
        let tag = u32::from(id) << 16 | u32::from(kind);
        self.fixed
            .iter()
            .find(|(fixed, _)| *fixed == tag)
            .map(|(_, value)| *value)
    }

    fn long(&self, id: u16) -> Option<u32> {
        let value = self.value(id, PT_LONG)?;
        Some(u32::from_le_bytes(value[..4].try_into().ok()?))
    }

    fn boolean(&self, id: u16) -> Option<bool> {
        Some(self.value(id, PT_BOOLEAN)?[0] != 0)
    }

    /// A time, as seconds since 1970.
    fn time(&self, id: u16) -> Option<i64> {
        let ticks = u64::from_le_bytes(self.value(id, PT_SYSTIME)?);
        // A FILETIME counts 100 ns since 1601.
        let seconds = i64::try_from(ticks / 10_000_000).ok()? - 11_644_473_600;
        (seconds > 0).then_some(seconds)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Mailbox {
    name: Option<String>,
    address: Option<String>,
}

/// The properties a mailbox's name and address are in.
struct MailboxProperties {
    name: u16,
    address_type: u16,
    address: u16,
    smtp_address: u16,
    entry_id: u16,
}

const SENT_REPRESENTING: MailboxProperties = MailboxProperties {
    name: PID_SENT_REPRESENTING_NAME,
    address_type: PID_SENT_REPRESENTING_ADDRESS_TYPE,
    address: PID_SENT_REPRESENTING_EMAIL_ADDRESS,
    smtp_address: PID_SENT_REPRESENTING_SMTP_ADDRESS,
    entry_id: PID_SENT_REPRESENTING_ENTRY_ID,
};

const SENDER: MailboxProperties = MailboxProperties {
    name: PID_SENDER_NAME,
    address_type: PID_SENDER_ADDRESS_TYPE,
    address: PID_SENDER_EMAIL_ADDRESS,
    smtp_address: PID_SENDER_SMTP_ADDRESS,
    entry_id: PID_SENDER_ENTRY_ID,
};

const RECIPIENT: MailboxProperties = MailboxProperties {
    name: PID_DISPLAY_NAME,
    address_type: PID_ADDRESS_TYPE,
    address: PID_EMAIL_ADDRESS,
    smtp_address: PID_SMTP_ADDRESS,
    entry_id: PID_ENTRY_ID,
};

/// A file of the message.
struct Attachment {
    name: Option<String>,
    media_type: String,
    content_id: Option<String>,
    location: Option<String>,
    data: Vec<u8>,
    /// The data is a message, written as it is.
    message: bool,
}

/// What the best body is ([MS-OXBBODY] 2.1.3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyFormat {
    Plain,
    Rtf,
    Html,
}

impl Msg<'_> {
    /// The bytes of the stream at `path`, when it is one and the budget
    /// allows it.
    fn stream(&mut self, path: &str) -> Option<Vec<u8>> {
        if !self.file.is_stream(path) {
            return None;
        }
        let mut stream = self.file.open_stream(path).ok()?;
        let length = stream.len();
        if length > self.budget {
            self.budget = 0;
            return None;
        }
        self.budget -= length;
        let mut bytes = Vec::with_capacity(usize::try_from(length).ok()?);
        stream.by_ref().take(length).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }

    /// The names of the storages in `storage` that start with `prefix`, in
    /// their order.
    fn storages(&self, storage: &str, prefix: &str, max: usize) -> Vec<String> {
        let path = if storage.is_empty() { "/" } else { storage };
        let Ok(entries) = self.file.read_storage(path) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter(|entry| entry.is_storage())
            .map(|entry| entry.name().to_owned())
            .filter(|name| {
                name.get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            })
            .collect();
        names.sort_by_key(|name| name.to_ascii_uppercase());
        names.truncate(max);
        names
            .into_iter()
            .map(|name| format!("{storage}/{name}"))
            .collect()
    }

    /// The properties of `storage`, whose properties stream starts with a
    /// header of `header` bytes ([MS-OXMSG] 2.4).
    fn properties(
        &mut self,
        storage: &str,
        header: usize,
        code_page: &'static Encoding,
    ) -> Option<Properties> {
        let stream = self.stream(&format!("{storage}/__properties_version1.0"))?;
        let fixed = stream
            .get(header..)
            .unwrap_or_default()
            .as_chunks::<16>()
            .0
            .iter()
            .map(|entry| {
                let tag = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
                let mut value = [0; 8];
                value.copy_from_slice(&entry[8..]);
                (tag, value)
            })
            .collect();
        Some(Properties {
            storage: storage.to_owned(),
            fixed,
            code_page,
        })
    }

    fn property_stream(&mut self, properties: &Properties, id: u16, kind: u16) -> Option<Vec<u8>> {
        self.stream(&format!(
            "{}/__substg1.0_{id:04X}{kind:04X}",
            properties.storage
        ))
    }

    /// A string property, UTF-16 or in the code page of `properties`, up to
    /// its first NUL.
    fn string(&mut self, properties: &Properties, id: u16) -> Option<String> {
        if let Some(bytes) = self.property_stream(properties, id, PT_UNICODE) {
            return Some(utf16(&bytes));
        }
        let bytes = self.property_stream(properties, id, PT_STRING8)?;
        let bytes = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
        Some(
            properties
                .code_page
                .decode_without_bom_handling(bytes)
                .0
                .into_owned(),
        )
    }

    /// A string property with something in it besides spaces.
    fn text(&mut self, properties: &Properties, id: u16) -> Option<String> {
        self.string(properties, id)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    }

    fn binary(&mut self, properties: &Properties, id: u16) -> Option<Vec<u8>> {
        self.property_stream(properties, id, PT_BINARY)
    }

    /// The names of the named properties that are headers an Internet
    /// message brought ([MS-OXMSG] 2.2.3), by property id.
    fn named_headers(&mut self) -> Vec<(u16, String)> {
        const STORAGE: &str = "/__nameid_version1.0";
        let (Some(guids), Some(entries), Some(strings)) = (
            self.stream(&format!("{STORAGE}/__substg1.0_00020102")),
            self.stream(&format!("{STORAGE}/__substg1.0_00030102")),
            self.stream(&format!("{STORAGE}/__substg1.0_00040102")),
        ) else {
            return Vec::new();
        };
        let mut headers = Vec::new();
        for entry in entries.as_chunks::<8>().0 {
            let offset = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
            let index_and_kind = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
            // Named by a string, in a property set of the GUID stream.
            let guid_index = (index_and_kind & 0xFFFF) >> 1;
            if index_and_kind & 1 == 0 || guid_index < 3 {
                continue;
            }
            let at = (guid_index as usize - 3) * 16;
            if guids.get(at..at + 16) != Some(&PS_INTERNET_HEADERS[..]) {
                continue;
            }
            let Ok(id) = u16::try_from(0x8000 + (index_and_kind >> 16)) else {
                continue;
            };
            let offset = offset as usize;
            let Some(length) = strings
                .get(offset..offset + 4)
                .map(|length| u32::from_le_bytes([length[0], length[1], length[2], length[3]]))
            else {
                continue;
            };
            let Some(name) = strings.get(offset + 4..offset + 4 + length as usize) else {
                continue;
            };
            let name = utf16(name);
            if is_field_name(&name) && headers.len() < MAX_NAMED_HEADERS {
                headers.push((id, name));
            }
        }
        headers
    }

    /// The message whose properties are in `storage` ("" for the file's
    /// own), whose byte strings are in `outer_code_page` when it names none,
    /// as an Internet message.
    fn message(
        &mut self,
        storage: &str,
        outer_code_page: Option<&'static Encoding>,
        depth: usize,
    ) -> Option<Vec<u8>> {
        // The file's own message has a longer header than an attached one.
        let header = if storage.is_empty() { 32 } else { 24 };
        let mut properties = self.properties(storage, header, encoding_rs::WINDOWS_1252)?;
        // Byte strings are in the message's code page, else in its
        // locale's. The Internet code page is its HTML's, and only says
        // something of them when nothing else does.
        properties.code_page = properties
            .long(PID_MESSAGE_CODEPAGE)
            .and_then(code_page_encoding)
            .or(outer_code_page)
            .or_else(|| {
                properties
                    .long(PID_MESSAGE_LOCALE_ID)
                    .filter(|lcid| *lcid != 0)
                    .map(locale_code_page)
                    .and_then(code_page_encoding)
            })
            .or_else(|| {
                properties
                    .long(PID_INTERNET_CODEPAGE)
                    .filter(|page| *page != 65001)
                    .and_then(code_page_encoding)
            })
            .unwrap_or(encoding_rs::WINDOWS_1252);
        let class = self
            .text(&properties, PID_MESSAGE_CLASS)
            .unwrap_or_default();

        let mut out = Vec::new();
        self.headers(&properties, &mut out);
        out.extend_from_slice(b"MIME-Version: 1.0\r\n");

        let attachments = self.attachments(&properties, depth);
        if class.eq_ignore_ascii_case("IPM.Note.SMIME.MultipartSigned") {
            // The signed message is the file's one attachment, whole
            // ([MS-OXOSMIME] 2.1.3.1).
            if let Some(signed) = attachments.iter().find(|file| !file.message)
                && let Some(entity) = signed_entity(&signed.data)
            {
                out.extend_from_slice(&entity);
                return Some(out);
            }
        } else if class.eq_ignore_ascii_case("IPM.Note.SMIME")
            && let Some(sealed) = attachments.iter().find(|file| !file.message)
        {
            // A message signed or encrypted whole is its one attachment's
            // data ([MS-OXOSMIME] 2.1.3.2).
            let mut part = MimePart::new(
                ContentType::new("application/pkcs7-mime")
                    .attribute("smime-type", smime_type(&sealed.data))
                    .attribute("name", "smime.p7m"),
                BodyPart::Binary(sealed.data.clone().into()),
            );
            part = part.header(
                "Content-Disposition",
                ContentType::new("attachment").attribute("filename", "smime.p7m"),
            );
            part.write_part(&mut out).ok()?;
            return Some(out);
        }

        let (text, html) = self.body(&properties);
        let root = self.parts(text, html, attachments);
        root.write_part(&mut out).ok()?;
        Some(out)
    }

    /// The message's header fields: those its server sent, then those its
    /// properties give that they lack.
    fn headers(&mut self, properties: &Properties, out: &mut Vec<u8>) {
        let transport = self
            .string(properties, PID_TRANSPORT_MESSAGE_HEADERS)
            .map(|block| transport_fields(&block))
            .filter(|fields| {
                fields.iter().any(|(name, _)| {
                    name.eq_ignore_ascii_case("From") || name.eq_ignore_ascii_case("Date")
                })
            });
        let has = |name: &str| {
            transport.as_ref().is_some_and(|fields| {
                fields
                    .iter()
                    .any(|(field, _)| field.eq_ignore_ascii_case(name))
            })
        };
        let mut fields: Vec<(String, String)> = Vec::new();
        let add = |fields: &mut Vec<(String, String)>, name: &str, value: Option<String>| {
            if let Some(value) = value.filter(|value| !value.is_empty())
                && !has(name)
            {
                fields.push((name.to_owned(), value));
            }
        };

        let date = [
            PID_CLIENT_SUBMIT_TIME,
            PID_MESSAGE_DELIVERY_TIME,
            PID_LAST_MODIFICATION_TIME,
            PID_CREATION_TIME,
        ]
        .into_iter()
        .find_map(|id| properties.time(id))
        .and_then(rfc5322_date);
        add(&mut fields, "Date", date);

        let representing = self.mailbox(properties, &SENT_REPRESENTING);
        let sender = self.mailbox(properties, &SENDER);
        let from = representing.clone().or_else(|| sender.clone());
        add(
            &mut fields,
            "From",
            from.as_ref()
                .map(|from| mailboxes(std::slice::from_ref(from), 6)),
        );
        // Sender only when someone sent it for the one it's from.
        if let (Some(sender), Some(from)) = (&sender, &from)
            && sender.address.is_some()
            && !sender
                .address
                .as_deref()
                .zip(from.address.as_deref())
                .is_some_and(|(one, other)| one.eq_ignore_ascii_case(other))
        {
            add(
                &mut fields,
                "Sender",
                Some(mailboxes(std::slice::from_ref(sender), 8)),
            );
        }
        let reply_to = self.reply_to(properties);
        if !reply_to.is_empty() {
            add(&mut fields, "Reply-To", Some(mailboxes(&reply_to, 10)));
        }
        let subject = self.string(properties, PID_SUBJECT);
        add(
            &mut fields,
            "Subject",
            subject.as_deref().map(|subject| unstructured(subject, 9)),
        );
        let recipients = self.recipients(properties);
        for (kind, name) in [(MAPI_TO, "To"), (MAPI_CC, "Cc"), (MAPI_BCC, "Bcc")] {
            let list: Vec<Mailbox> = recipients
                .iter()
                .filter(|(of, _)| *of == kind)
                .map(|(_, mailbox)| mailbox.clone())
                .collect();
            if !list.is_empty() {
                add(&mut fields, name, Some(mailboxes(&list, name.len() + 2)));
            }
        }
        let message_id = self
            .text(properties, PID_INTERNET_MESSAGE_ID)
            .and_then(|id| message_ids(&id).into_iter().next());
        add(&mut fields, "Message-ID", message_id);

        let Some(transport) = &transport else {
            // A message written in Outlook: all it has is properties.
            let in_reply_to = self
                .text(properties, PID_IN_REPLY_TO_ID)
                .map(|ids| message_ids(&ids))
                .filter(|ids| !ids.is_empty());
            add(
                &mut fields,
                "In-Reply-To",
                in_reply_to.map(|ids| folded_ids(&ids, 13)),
            );
            let references = self
                .text(properties, PID_INTERNET_REFERENCES)
                .map(|ids| message_ids(&ids))
                .filter(|ids| !ids.is_empty());
            add(
                &mut fields,
                "References",
                references.map(|ids| folded_ids(&ids, 12)),
            );
            let topic = self.text(properties, PID_CONVERSATION_TOPIC);
            add(
                &mut fields,
                "Thread-Topic",
                topic.as_deref().map(|topic| unstructured(topic, 14)),
            );
            let index = self.binary(properties, PID_CONVERSATION_INDEX);
            add(
                &mut fields,
                "Thread-Index",
                index.filter(|index| !index.is_empty()).map(|index| {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD.encode(index)
                }),
            );
            let importance = match properties.long(PID_IMPORTANCE) {
                Some(0) => Some("Low"),
                Some(2) => Some("High"),
                _ => None,
            };
            add(&mut fields, "Importance", importance.map(str::to_owned));
            let sensitivity = match properties.long(PID_SENSITIVITY) {
                Some(1) => Some("Personal"),
                Some(2) => Some("Private"),
                Some(3) => Some("Company-Confidential"),
                _ => None,
            };
            add(&mut fields, "Sensitivity", sensitivity.map(str::to_owned));
            for (id, name) in self.named_headers.clone() {
                if is_generated(&name)
                    || fields
                        .iter()
                        .any(|(field, _)| field.eq_ignore_ascii_case(&name))
                {
                    continue;
                }
                let value = self.text(properties, id);
                add(
                    &mut fields,
                    &name,
                    value
                        .as_deref()
                        .map(|value| unstructured(value, name.len() + 2)),
                );
            }
            write_fields(out, &fields);
            return;
        };
        let mut all = transport.clone();
        all.extend(fields);
        write_fields(out, &all);
    }

    /// The mailbox whose name and address `of` names.
    fn mailbox(&mut self, properties: &Properties, of: &MailboxProperties) -> Option<Mailbox> {
        let name = self.text(properties, of.name);
        let address_type = self.text(properties, of.address_type);
        let address = self.text(properties, of.address);
        let smtp_address = self.text(properties, of.smtp_address);
        let entry_id = self.binary(properties, of.entry_id);
        let address = smtp(address_type.as_deref(), address.as_deref())
            .or_else(|| smtp_address.filter(|address| is_address(address)))
            .or_else(|| entry_id.as_deref().and_then(one_off_address))
            .or_else(|| address.as_deref().and_then(encapsulated_address));
        let name = name
            .map(|name| clean(&name))
            .filter(|name| !name.is_empty())
            .filter(|name| {
                !address
                    .as_deref()
                    .is_some_and(|address| address.eq_ignore_ascii_case(name))
            });
        (name.is_some() || address.is_some()).then_some(Mailbox { name, address })
    }

    /// Who the message went to, To, Cc and Bcc, in their order.
    fn recipients(&mut self, properties: &Properties) -> Vec<(u32, Mailbox)> {
        let mut recipients = Vec::new();
        for storage in self.storages(&properties.storage, "__recip_version1.0_#", MAX_RECIPIENTS) {
            let Some(recipient) = self.properties(&storage, 8, properties.code_page) else {
                continue;
            };
            let kind = recipient.long(PID_RECIPIENT_TYPE).unwrap_or(MAPI_TO);
            if kind & MAPI_P1 != 0 || !matches!(kind & 0xF, MAPI_TO | MAPI_CC | MAPI_BCC) {
                continue;
            }
            let mut mailbox = self.mailbox(&recipient, &RECIPIENT);
            if mailbox
                .as_ref()
                .is_some_and(|mailbox| mailbox.name.is_none())
                && let Some(name) = self.text(&recipient, PID_RECIPIENT_DISPLAY_NAME)
            {
                let address = mailbox.as_ref().and_then(|mailbox| mailbox.address.clone());
                mailbox = Some(Mailbox {
                    name: Some(clean(&name)).filter(|name| {
                        !name.is_empty()
                            && !address
                                .as_deref()
                                .is_some_and(|address| address.eq_ignore_ascii_case(name))
                    }),
                    address,
                });
            }
            if let Some(mailbox) = mailbox {
                recipients.push((kind & 0xF, mailbox));
            }
        }
        recipients
    }

    /// Where replies go: the one-off entries of PidTagReplyRecipientEntries
    /// ([MS-OXCDATA] 2.3.3), named by PidTagReplyRecipientNames.
    fn reply_to(&mut self, properties: &Properties) -> Vec<Mailbox> {
        let Some(entries) = self.binary(properties, PID_REPLY_RECIPIENT_ENTRIES) else {
            return Vec::new();
        };
        let names = self
            .string(properties, PID_REPLY_RECIPIENT_NAMES)
            .unwrap_or_default();
        let mut names = names.split(';').map(clean);
        let count = entries
            .get(..4)
            .map(|count| u32::from_le_bytes([count[0], count[1], count[2], count[3]]))
            .unwrap_or(0);
        let mut at = 8;
        let mut list = Vec::new();
        for _ in 0..count.min(MAX_RECIPIENTS as u32) {
            let Some(size) = entries
                .get(at..at + 4)
                .map(|size| u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize)
            else {
                break;
            };
            let Some(entry) = entries.get(at + 4..at + 4 + size) else {
                break;
            };
            at += 4 + size.next_multiple_of(4);
            let name = names.next().filter(|name| !name.is_empty());
            if let Some(address) = one_off_address(entry) {
                list.push(Mailbox {
                    name: name.filter(|name| !name.eq_ignore_ascii_case(&address)),
                    address: Some(address),
                });
            }
        }
        list
    }

    /// The message's text and HTML: the best body, and the plain text that
    /// goes with HTML ([MS-OXBBODY]).
    fn body(&mut self, properties: &Properties) -> (Option<String>, Option<String>) {
        let plain = self
            .string(properties, PID_BODY)
            .filter(|text| !text.trim().is_empty());
        let html = self.html(properties).filter(|html| !html.trim().is_empty());
        let rtf = self
            .binary(properties, PID_RTF_COMPRESSED)
            .and_then(|rtf| rtf::decompress(&rtf, MAX_RTF_BYTES));
        let in_sync = properties.boolean(PID_RTF_IN_SYNC).unwrap_or(false);
        let format = match properties.long(PID_NATIVE_BODY) {
            Some(1) => BodyFormat::Plain,
            Some(2) => BodyFormat::Rtf,
            Some(3) => BodyFormat::Html,
            _ => match (plain.is_some(), rtf.is_some(), html.is_some(), in_sync) {
                (_, true, true, true) | (true, true, false, true) | (false, true, false, _) => {
                    BodyFormat::Rtf
                }
                (_, true, true, false) | (false, false, true, _) => BodyFormat::Html,
                // Outlook keeps text with HTML it received, which is the
                // message as written; [MS-OXBBODY] would take the text.
                (true, false, true, _) => BodyFormat::Html,
                _ => BodyFormat::Plain,
            },
        };
        let origin = rtf.as_deref().map(|rtf| (rtf::origin(rtf), rtf));
        match (format, origin) {
            (BodyFormat::Html, _) if html.is_some() => (plain, html),
            (BodyFormat::Html | BodyFormat::Rtf, Some((rtf::Origin::Html, rtf))) => {
                (plain, Some(rtf::html(rtf)))
            }
            (BodyFormat::Html, _) => (plain, None),
            (BodyFormat::Rtf, Some((rtf::Origin::Text, rtf))) => {
                (plain.or_else(|| Some(rtf::text(rtf))), None)
            }
            // RTF written as RTF: its text, and the HTML Outlook or
            // Exchange made from it, which reads better.
            (BodyFormat::Rtf, Some((rtf::Origin::Rtf, rtf))) => (
                plain.or_else(|| Some(rtf::text(rtf)).filter(|text| !text.trim().is_empty())),
                html,
            ),
            (BodyFormat::Rtf, None) => (plain, html),
            (BodyFormat::Plain, _) => (
                plain.or_else(|| {
                    rtf.as_deref()
                        .map(rtf::text)
                        .filter(|text| !text.trim().is_empty())
                }),
                None,
            ),
        }
    }

    /// The HTML body, which Outlook keeps in bytes of the message's Internet
    /// code page whatever the property's type says, unless it is UTF-16.
    fn html(&mut self, properties: &Properties) -> Option<String> {
        if let Some(bytes) = self
            .binary(properties, PID_HTML)
            .or_else(|| self.property_stream(properties, PID_HTML, PT_STRING8))
        {
            let bytes = match bytes.iter().position(|byte| *byte == 0) {
                Some(end) => &bytes[..end],
                None => &bytes[..],
            };
            let encoding = properties
                .long(PID_INTERNET_CODEPAGE)
                .and_then(code_page_encoding)
                .unwrap_or(properties.code_page);
            return Some(encoding.decode(bytes).0.into_owned());
        }
        self.property_stream(properties, PID_HTML, PT_UNICODE)
            .map(|bytes| utf16(&bytes))
    }

    /// The message's files, in their order, `depth` messages deep.
    fn attachments(&mut self, properties: &Properties, depth: usize) -> Vec<Attachment> {
        let mut files = Vec::new();
        for storage in self.storages(
            &properties.storage,
            "__attach_version1.0_#",
            MAX_ATTACHMENTS,
        ) {
            let Some(attachment) = self.properties(&storage, 8, properties.code_page) else {
                continue;
            };
            let method = attachment.long(PID_ATTACH_METHOD).unwrap_or(AF_BY_VALUE);
            let name = [
                PID_ATTACH_LONG_FILENAME,
                PID_ATTACH_FILENAME,
                PID_DISPLAY_NAME,
            ]
            .into_iter()
            .find_map(|id| {
                self.text(&attachment, id)
                    .map(|name| clean(super::tnef::without_folders(&name)))
                    .filter(|name| !name.is_empty())
            });
            let content_id = self
                .text(&attachment, PID_ATTACH_CONTENT_ID)
                .map(|id| id.trim_matches(['<', '>']).trim().to_owned())
                .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_graphic()));
            let location = self
                .text(&attachment, PID_ATTACH_CONTENT_LOCATION)
                .filter(|location| is_uri(location));
            match method {
                AF_EMBEDDED_MESSAGE => {
                    let inner = format!("{storage}/__substg1.0_{PID_ATTACH_DATA:04X}000D");
                    if depth + 1 >= MAX_DEPTH || !self.file.is_storage(&inner) {
                        continue;
                    }
                    let Some(message) = self.message(&inner, Some(properties.code_page), depth + 1)
                    else {
                        continue;
                    };
                    files.push(Attachment {
                        name: name.map(|name| message_name(&name)),
                        media_type: "message/rfc822".to_owned(),
                        content_id,
                        location,
                        data: message,
                        message: true,
                    });
                }
                AF_BY_VALUE => {
                    let Some(data) = self.binary(&attachment, PID_ATTACH_DATA) else {
                        continue;
                    };
                    let declared = self
                        .text(&attachment, PID_ATTACH_MIME_TAG)
                        .and_then(|value| super::tnef::media_type(&value))
                        .filter(|media| {
                            !media.starts_with("multipart/")
                                && !matches!(
                                    media.as_str(),
                                    "application/octet-stream"
                                        | "application/applefile"
                                        | "application/mac-binhex40"
                                )
                        });
                    let mut media_type = declared.unwrap_or_else(|| {
                        name.as_deref()
                            .filter(|name| name.contains('.'))
                            .map(crate::queue::mime_guess_from_name)
                            .unwrap_or_else(|| "application/octet-stream".to_owned())
                    });
                    // A message is written as it is, which takes one with
                    // no NUL in it.
                    let message = super::is_message_type(&media_type);
                    if message && data.contains(&0) {
                        media_type = "application/octet-stream".to_owned();
                    }
                    files.push(Attachment {
                        name,
                        message: message && !data.contains(&0),
                        media_type,
                        content_id,
                        location,
                        data,
                    });
                }
                // OLE objects, and files the message only points at.
                _ => {}
            }
        }
        files
    }

    /// The body's MIME structure: its text and HTML as alternatives, the
    /// pictures the HTML shows with it, then the files.
    fn parts(
        &mut self,
        text: Option<String>,
        html: Option<String>,
        attachments: Vec<Attachment>,
    ) -> MimePart<'static> {
        let (inline, files): (Vec<Attachment>, Vec<Attachment>) = match html.as_deref() {
            Some(html) => {
                let html = html.to_ascii_lowercase();
                attachments.into_iter().partition(|file| {
                    !file.message
                        && (file.content_id.as_deref().is_some_and(|id| {
                            html.contains(&format!("cid:{}", id.to_ascii_lowercase()))
                        }) || file
                            .location
                            .as_deref()
                            .is_some_and(|location| html.contains(&location.to_ascii_lowercase())))
                })
            }
            None => (Vec::new(), attachments),
        };
        let text_part = text.map(|text| {
            MimePart::new(
                ContentType::new("text/plain").attribute("charset", "utf-8"),
                BodyPart::Text(normalize_newlines(&text).into()),
            )
        });
        let html_part = html.map(|html| {
            MimePart::new(
                ContentType::new("text/html").attribute("charset", "utf-8"),
                BodyPart::Text(html.into()),
            )
        });
        let mut body = match (text_part, html_part) {
            (Some(text), Some(html)) => Some(self.multipart("alternative", vec![text, html])),
            (text, html) => text.or(html),
        };
        if !inline.is_empty() {
            let mut related = Vec::with_capacity(inline.len() + 1);
            related.extend(body.take());
            related.extend(inline.into_iter().map(|file| file_part(file, true)));
            body = Some(self.multipart("related", related));
        }
        if files.is_empty() {
            return body.unwrap_or_else(|| {
                MimePart::new(
                    ContentType::new("text/plain").attribute("charset", "utf-8"),
                    BodyPart::Text("".into()),
                )
            });
        }
        let mut mixed = Vec::with_capacity(files.len() + 1);
        mixed.extend(body);
        mixed.extend(files.into_iter().map(|file| file_part(file, false)));
        self.multipart("mixed", mixed)
    }

    /// A multipart of `subtype`, with a boundary nothing in the message can
    /// hold: "=_" can't start a line of quoted-printable or base64, and the
    /// rest comes from the file.
    fn multipart(&mut self, subtype: &str, parts: Vec<MimePart<'static>>) -> MimePart<'static> {
        self.boundaries += 1;
        let boundary = format!("=_{:016x}.{}", self.seed, self.boundaries);
        MimePart::new(
            ContentType::new(format!("multipart/{subtype}")).attribute("boundary", boundary),
            BodyPart::Multipart(parts),
        )
    }
}

/// `file` as a MIME part: shown in the HTML when `inline`, or a file.
fn file_part(file: Attachment, inline: bool) -> MimePart<'static> {
    let Attachment {
        name,
        media_type,
        content_id,
        location,
        data,
        message,
    } = file;
    let mut content_type = ContentType::new(media_type);
    if let Some(name) = name.clone().filter(|_| !message) {
        content_type = content_type.attribute("name", name);
    }
    let mut disposition = ContentType::new(if inline { "inline" } else { "attachment" });
    if let Some(name) = name {
        disposition = disposition.attribute("filename", name);
    }
    let data = if message {
        normalized_crlf(&data)
    } else {
        data
    };
    let eight_bit = !data.is_ascii();
    let mut part = MimePart::new(content_type, BodyPart::Binary(data.into()))
        .header("Content-Disposition", disposition);
    if let Some(id) = content_id {
        part = part.cid(id);
    }
    if let Some(location) = location {
        part = part.header("Content-Location", Raw::new(location));
    }
    if message {
        // A message's own encoding is that of its content (RFC 2046
        // section 5.2.1).
        part = part.transfer_encoding(if eight_bit { "8bit" } else { "7bit" });
    }
    part
}

/// The MIME entity of a clear-signed message, the data Outlook keeps for
/// it: its header fields, of which only the content's go in, then its body.
fn signed_entity(data: &[u8]) -> Option<Vec<u8>> {
    let data = normalized_crlf(data);
    let end = find(&data, b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&data[..end + 2]);
    let mut fields: Vec<(String, String)> = Vec::new();
    for (name, value) in unfolded_fields(&head) {
        if !name.to_ascii_lowercase().starts_with("content-") {
            continue;
        }
        // One Content-Type, the last, as readers take it.
        if name.eq_ignore_ascii_case("Content-Type") {
            fields.retain(|(field, _)| !field.eq_ignore_ascii_case("Content-Type"));
        }
        fields.push((name, value));
    }
    if !fields
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("Content-Type"))
    {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    write_fields(&mut out, &fields);
    out.extend_from_slice(&data[end + 2..]);
    Some(out)
}

/// The smime-type of a message signed or encrypted whole (RFC 8551
/// section 3.2.2), from the content type its CMS data starts with: the OID
/// of id-signedData, or else enveloped data.
pub(super) fn smime_type(data: &[u8]) -> &'static str {
    const SIGNED_DATA: [u8; 11] = [
        0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02,
    ];
    if data
        .get(..32)
        .unwrap_or(data)
        .windows(SIGNED_DATA.len())
        .any(|window| window == SIGNED_DATA)
    {
        "signed-data"
    } else {
        "enveloped-data"
    }
}

/// `bytes` with every line ending CRLF.
fn normalized_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 32);
    let mut previous = 0;
    for &byte in bytes {
        if byte == b'\n' && previous != b'\r' {
            out.push(b'\r');
        }
        out.push(byte);
        previous = byte;
    }
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// `text` with LF line ends, which the body's encoding writes as CRLF.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The fields of the headers block Outlook kept from the mail server
/// (PidTagTransportMessageHeaders), without those of the content, which the
/// message gives anew, and those that only meant something to Exchange.
fn transport_fields(block: &str) -> Vec<(String, String)> {
    let block = block.trim_start();
    let block = match block.get(..HEADERS_PREFIX.len()) {
        Some(prefix) if prefix.eq_ignore_ascii_case(HEADERS_PREFIX) => {
            &block[HEADERS_PREFIX.len()..]
        }
        _ => block,
    };
    unfolded_fields(block.trim_start_matches(['\r', '\n']))
        .into_iter()
        .filter(|(name, _)| !is_generated(name))
        .filter(|(name, _)| {
            !name.eq_ignore_ascii_case("X-MS-Has-Attach")
                && !name.eq_ignore_ascii_case("X-MS-TNEF-Correlator")
        })
        .collect()
}

/// Whether the message writes header `name` itself, from its content.
fn is_generated(name: &str) -> bool {
    name.eq_ignore_ascii_case("MIME-Version")
        || name
            .get(..8)
            .is_some_and(|start| start.eq_ignore_ascii_case("Content-"))
}

/// The fields of header block `block`, up to its end, each a name and its
/// value with the line breaks that fold it, as written.
fn unfolded_fields(block: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in block.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = fields.last_mut() {
                value.push_str("\r\n");
                value.push_str(line);
            }
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if is_field_name(name) {
            fields.push((name.to_owned(), value.trim_start().to_owned()));
        }
    }
    fields
}

/// Whether `name` can name a header field (RFC 5322 section 3.6.8).
fn is_field_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 76
        && name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b':')
}

/// Writes `fields`, each a name and its value, already in header form.
fn write_fields(out: &mut Vec<u8>, fields: &[(String, String)]) {
    for (name, value) in fields {
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
}

/// `text` on one line, without the characters that would break a header
/// line, and without spaces around it.
fn clean(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// `text` as unstructured header text after a name of `used` characters
/// (RFC 5322 section 3.2.5): as it is when it is ASCII, folded at spaces,
/// else in encoded-words (RFC 2047).
fn unstructured(text: &str, used: usize) -> String {
    let text = clean(text);
    if text.is_ascii() && !text.contains("=?") && text.split(' ').all(|word| word.len() < 900) {
        return folded(text.split(' ').map(str::to_owned), used);
    }
    folded(encoded_words(&text), used)
}

/// A display name as a phrase (RFC 5322 section 3.2.5): its words when they
/// need no quotes, quoted when they do, in encoded-words when not ASCII.
fn phrase(name: &str) -> Vec<String> {
    const SPECIALS: &[u8] = b"()<>[]:;@\\,.\"";
    if !name.is_ascii() || name.contains("=?") {
        return encoded_words(name);
    }
    if name.bytes().all(|byte| !SPECIALS.contains(&byte)) {
        return name.split(' ').map(str::to_owned).collect();
    }
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push('"');
    for character in name.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    vec![quoted]
}

/// `text` in encoded-words of UTF-8 in base64 (RFC 2047), each 75
/// characters at most, split between characters.
fn encoded_words(text: &str) -> Vec<String> {
    use base64::Engine as _;
    let mut words = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + 45).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = text[start..]
                .chars()
                .next()
                .map_or(text.len(), |character| start + character.len_utf8());
        }
        words.push(format!(
            "=?utf-8?B?{}?=",
            base64::engine::general_purpose::STANDARD.encode(&text.as_bytes()[start..end])
        ));
        start = end;
    }
    words
}

/// `words` on header lines of 78 characters where they fit, the first after
/// a name of `used` characters.
fn folded(words: impl IntoIterator<Item = String>, used: usize) -> String {
    let mut out = String::new();
    let mut line = used;
    for word in words {
        if !out.is_empty() {
            if line + 1 + word.len() > 78 {
                out.push_str("\r\n ");
                line = 1;
            } else {
                out.push(' ');
                line += 1;
            }
        }
        line += word.len();
        out.push_str(&word);
    }
    out
}

/// `list` as an address list (RFC 5322 section 3.4), after a name of `used`
/// characters. A mailbox with a name but no address is a group with no
/// members, so the name still shows.
fn mailboxes(list: &[Mailbox], used: usize) -> String {
    let mut words: Vec<String> = Vec::new();
    for (index, mailbox) in list.iter().enumerate() {
        let last = index + 1 == list.len();
        let mut item: Vec<String> = match (&mailbox.name, &mailbox.address) {
            (Some(name), Some(address)) => {
                let mut item = phrase(name);
                item.push(format!("<{address}>"));
                item
            }
            (None, Some(address)) => vec![address.clone()],
            (Some(name), None) => {
                let mut item = phrase(name);
                if let Some(word) = item.last_mut() {
                    word.push_str(":;");
                }
                item
            }
            (None, None) => continue,
        };
        if !last && let Some(word) = item.last_mut() {
            word.push(',');
        }
        words.extend(item);
    }
    folded(words, used)
}

/// Message-IDs in `value`, each in angle brackets: those it has in them, or
/// itself when it is one without.
fn message_ids(value: &str) -> Vec<String> {
    let is_id = |id: &str| {
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'<' | b'>'))
    };
    let mut ids: Vec<String> = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find('<') {
        let Some(length) = rest[start + 1..].find('>') else {
            break;
        };
        let id = rest[start + 1..start + 1 + length].trim();
        if is_id(id) {
            ids.push(format!("<{id}>"));
        }
        rest = &rest[start + 2 + length..];
    }
    if ids.is_empty() && !value.contains('<') {
        let id = value.trim();
        if is_id(id) {
            ids.push(format!("<{id}>"));
        }
    }
    ids
}

fn folded_ids(ids: &[String], used: usize) -> String {
    folded(ids.iter().cloned(), used)
}

/// `seconds` since 1970 as an RFC 5322 date. Outlook keeps times in UTC,
/// without the zone they were written in, which -0000 says (RFC 5322
/// section 3.3).
fn rfc5322_date(seconds: i64) -> Option<String> {
    let date = chrono::DateTime::from_timestamp(seconds, 0)?;
    Some(date.format("%a, %d %b %Y %H:%M:%S -0000").to_string())
}

/// The address of a mailbox of address type `kind`, when that is SMTP's.
fn smtp(kind: Option<&str>, address: Option<&str>) -> Option<String> {
    let address = address?.trim();
    (kind?.eq_ignore_ascii_case("SMTP") && is_address(address)).then(|| address.to_owned())
}

/// Whether `address` can be an email address: something at a domain, with
/// nothing in it that ends an address in a header.
fn is_address(address: &str) -> bool {
    let Some((local, domain)) = address.rsplit_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && address.chars().all(|character| {
            !character.is_whitespace()
                && !character.is_control()
                && !matches!(
                    character,
                    '<' | '>' | ',' | ';' | '"' | '(' | ')' | '[' | ']' | '\\'
                )
        })
}

/// The SMTP address of a one-off entry ID ([MS-OXCDATA] 2.2.5.1): flags, the
/// one-off UID, a version, flags of its own, then its display name, address
/// type and address, NUL-terminated, in UTF-16 when flag 0x8000 is set.
fn one_off_address(entry: &[u8]) -> Option<String> {
    if entry.get(4..20)? != MUIDOOP {
        return None;
    }
    let flags = u16::from_le_bytes(entry.get(22..24)?.try_into().ok()?);
    let rest = entry.get(24..)?;
    let fields: Vec<String> = if flags & 0x8000 != 0 {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        units
            .split(|unit| *unit == 0)
            .take(3)
            .map(String::from_utf16_lossy)
            .collect()
    } else {
        rest.split(|byte| *byte == 0)
            .take(3)
            .map(|field| {
                encoding_rs::WINDOWS_1252
                    .decode_without_bom_handling(field)
                    .0
                    .into_owned()
            })
            .collect()
    };
    let [_, kind, address] = fields.as_slice() else {
        return None;
    };
    smtp(Some(kind), Some(address))
}

/// The SMTP address an IMCEA address carries ([MS-OXCMAIL] 2.1.3.1.2.2):
/// `IMCEASMTP-` and the address with characters outside it as `+XX`, then
/// `@` and the domain it went through.
fn encapsulated_address(address: &str) -> Option<String> {
    let rest = address
        .get(..10)?
        .eq_ignore_ascii_case("IMCEASMTP-")
        .then(|| &address[10..])?;
    let (encoded, _) = rest.rsplit_once('@')?;
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'+'
            && let Some(byte) = bytes
                .get(at + 1..at + 3)
                .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok())
        {
            decoded.push(byte);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    let decoded = String::from_utf8(decoded).ok()?;
    is_address(&decoded).then_some(decoded)
}

/// Whether `location` is an absolute URI, as Content-Location takes (RFC
/// 2557 section 4.2).
fn is_uri(location: &str) -> bool {
    let Some((scheme, rest)) = location.split_once(':') else {
        return false;
    };
    !rest.is_empty()
        && scheme.len() > 1
        && scheme.starts_with(|character: char| character.is_ascii_alphabetic())
        && scheme.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '-' | '.')
        })
        && location.bytes().all(|byte| byte.is_ascii_graphic())
}

/// The name an Outlook item or message file named `name` takes as a .eml
/// file.
pub(crate) fn message_name(name: &str) -> String {
    let stem = match name.len().checked_sub(4).and_then(|at| name.get(at..)) {
        Some(extension)
            if extension.eq_ignore_ascii_case(".msg") || extension.eq_ignore_ascii_case(".eml") =>
        {
            &name[..name.len() - 4]
        }
        _ => name,
    };
    format!("{}.eml", stem.trim())
}

/// UTF-16LE text up to its first NUL.
fn utf16(bytes: &[u8]) -> String {
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0);
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// The encoding of byte strings in code page `code_page`. UTF-16's code
/// pages and none mean nothing for bytes.
fn code_page_encoding(code_page: u32) -> Option<&'static Encoding> {
    match code_page {
        0 | 1200 | 1201 => None,
        code_page => super::tnef::encoding_for(code_page),
    }
}

/// The ANSI code page Windows uses for locale `lcid`, by its language
/// ([MS-LCID]): Windows-1252 for those of Western Europe and the Americas,
/// and for those Windows writes only in Unicode.
fn locale_code_page(lcid: u32) -> u32 {
    match lcid & 0x3FF {
        0x11 => 932,
        0x12 => 949,
        0x04 => match lcid {
            0x0804 | 0x1004 => 936,
            _ => 950,
        },
        0x02 | 0x19 | 0x22 | 0x23 | 0x2F | 0x3F | 0x40 | 0x44 | 0x45 => 1251,
        0x05 | 0x0E | 0x15 | 0x18 | 0x1B | 0x1C | 0x24 => 1250,
        0x1A => match lcid {
            // Serbian and Bosnian in Cyrillic.
            0x0C1A | 0x1C1A | 0x201A | 0x281A | 0x301A => 1251,
            _ => 1250,
        },
        0x08 => 1253,
        0x1F | 0x2C | 0x43 => 1254,
        0x0D => 1255,
        0x01 | 0x20 | 0x29 => 1256,
        0x25..=0x27 => 1257,
        0x2A => 1258,
        0x1E => 874,
        _ => 1252,
    }
}

/// FNV-1a over `bytes`, which the boundaries of a file's message come
/// from.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01B3)
    })
}

/// Outlook message files for tests, laid out as Outlook writes them
/// ([MS-OXMSG] 2.2 and 2.4).
#[cfg(test)]
pub(crate) mod fixture {
    use std::io::{Cursor, Read, Seek, Write};

    /// The properties of a message, a recipient or an attachment, and the
    /// recipients, attachments and attached message it has.
    #[derive(Debug, Clone, Default)]
    pub(crate) struct Object {
        fixed: Vec<(u32, [u8; 8])>,
        streams: Vec<(u32, Vec<u8>)>,
        recipients: Vec<Object>,
        attachments: Vec<Object>,
        message: Option<Box<Object>>,
    }

    impl Object {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        /// A string property in UTF-16.
        pub(crate) fn string(mut self, id: u16, value: &str) -> Self {
            let mut bytes: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
            bytes.extend([0, 0]);
            self.streams.push((tag(id, super::PT_UNICODE), bytes));
            self
        }

        /// A string property of bytes in the message's code page.
        pub(crate) fn string8(mut self, id: u16, value: &[u8]) -> Self {
            let mut bytes = value.to_vec();
            bytes.push(0);
            self.streams.push((tag(id, super::PT_STRING8), bytes));
            self
        }

        pub(crate) fn binary(mut self, id: u16, value: &[u8]) -> Self {
            self.streams
                .push((tag(id, super::PT_BINARY), value.to_vec()));
            self
        }

        pub(crate) fn long(mut self, id: u16, value: u32) -> Self {
            let mut bytes = [0; 8];
            bytes[..4].copy_from_slice(&value.to_le_bytes());
            self.fixed.push((tag(id, super::PT_LONG), bytes));
            self
        }

        pub(crate) fn boolean(mut self, id: u16, value: bool) -> Self {
            let mut bytes = [0; 8];
            bytes[0] = u8::from(value);
            self.fixed.push((tag(id, super::PT_BOOLEAN), bytes));
            self
        }

        /// A time property, `seconds` since 1970.
        pub(crate) fn time(mut self, id: u16, seconds: i64) -> Self {
            let ticks = u64::try_from(seconds + 11_644_473_600).unwrap() * 10_000_000;
            self.fixed
                .push((tag(id, super::PT_SYSTIME), ticks.to_le_bytes()));
            self
        }

        pub(crate) fn recipient(mut self, recipient: Object) -> Self {
            self.recipients.push(recipient);
            self
        }

        pub(crate) fn attachment(mut self, attachment: Object) -> Self {
            self.attachments.push(attachment);
            self
        }

        /// The Outlook item an attachment is.
        pub(crate) fn item(mut self, message: Object) -> Self {
            self.message = Some(Box::new(message));
            self
        }
    }

    fn tag(id: u16, kind: u16) -> u32 {
        u32::from(id) << 16 | u32::from(kind)
    }

    /// The .msg file of `message`. `headers` name its named properties in
    /// PS_INTERNET_HEADERS, from 0x8000 on.
    pub(crate) fn msg(message: &Object, headers: &[&str]) -> Vec<u8> {
        let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        write(&mut file, "", message, Kind::File);
        file.create_storage("/__nameid_version1.0").unwrap();
        let mut entries = Vec::new();
        let mut strings = Vec::new();
        for (index, name) in headers.iter().enumerate() {
            entries.extend(u32::try_from(strings.len()).unwrap().to_le_bytes());
            // The first property set of the GUID stream, named by a string.
            entries.extend((u32::try_from(index).unwrap() << 16 | 3 << 1 | 1).to_le_bytes());
            let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
            strings.extend(u32::try_from(name.len()).unwrap().to_le_bytes());
            strings.extend(name);
            strings.resize(strings.len().next_multiple_of(4), 0);
        }
        let names = "/__nameid_version1.0/__substg1.0_000";
        stream(
            &mut file,
            &format!("{names}20102"),
            &super::PS_INTERNET_HEADERS,
        );
        stream(&mut file, &format!("{names}30102"), &entries);
        stream(&mut file, &format!("{names}40102"), &strings);
        file.flush().unwrap();
        file.into_inner().into_inner()
    }

    /// What a properties stream belongs to, which says how long its header
    /// is ([MS-OXMSG] 2.4.1).
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        File,
        Item,
        Part,
    }

    fn write<F: Read + Write + Seek>(
        file: &mut cfb::CompoundFile<F>,
        storage: &str,
        object: &Object,
        kind: Kind,
    ) {
        let mut properties = vec![0; 8];
        if kind != Kind::Part {
            let recipients = u32::try_from(object.recipients.len()).unwrap();
            let attachments = u32::try_from(object.attachments.len()).unwrap();
            for count in [recipients, attachments, recipients, attachments] {
                properties.extend(count.to_le_bytes());
            }
        }
        if kind == Kind::File {
            properties.extend([0; 8]);
        }
        // Readable and writable.
        let flags = 6_u32.to_le_bytes();
        for (tag, value) in &object.fixed {
            properties.extend(tag.to_le_bytes());
            properties.extend(flags);
            properties.extend(value);
        }
        for (tag, bytes) in &object.streams {
            properties.extend(tag.to_le_bytes());
            properties.extend(flags);
            properties.extend(u32::try_from(bytes.len()).unwrap().to_le_bytes());
            properties.extend([0; 4]);
            stream(file, &format!("{storage}/__substg1.0_{tag:08X}"), bytes);
        }
        stream(
            file,
            &format!("{storage}/__properties_version1.0"),
            &properties,
        );
        for (index, recipient) in object.recipients.iter().enumerate() {
            let path = format!("{storage}/__recip_version1.0_#{index:08X}");
            file.create_storage(&path).unwrap();
            write(file, &path, recipient, Kind::Part);
        }
        for (index, attachment) in object.attachments.iter().enumerate() {
            let path = format!("{storage}/__attach_version1.0_#{index:08X}");
            file.create_storage(&path).unwrap();
            write(file, &path, attachment, Kind::Part);
            if let Some(message) = &attachment.message {
                let item = format!("{path}/__substg1.0_3701000D");
                file.create_storage(&item).unwrap();
                write(file, &item, message, Kind::Item);
            }
        }
    }

    fn stream<F: Read + Write + Seek>(file: &mut cfb::CompoundFile<F>, path: &str, bytes: &[u8]) {
        file.create_stream(path).unwrap().write_all(bytes).unwrap();
    }

    /// RTF as Outlook keeps it uncompressed ([MS-OXRTFCP] 2.1.3.1).
    pub(crate) fn uncompressed_rtf(rtf: &str) -> Vec<u8> {
        let size = u32::try_from(rtf.len()).unwrap();
        let mut bytes = Vec::with_capacity(rtf.len() + 16);
        bytes.extend((size + 12).to_le_bytes());
        bytes.extend(size.to_le_bytes());
        bytes.extend(b"MELA");
        bytes.extend([0; 4]);
        bytes.extend(rtf.as_bytes());
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{Object, msg, uncompressed_rtf};
    use super::*;
    use mail_parser::{Address, HeaderValue, MessageParser, MimeHeaders, PartType};

    /// 2026-12-01 10:00:00 UTC.
    const SENT: i64 = 1_796_119_200;

    fn parse(eml: &[u8]) -> mail_parser::Message<'_> {
        MessageParser::default().parse(eml).expect("a message")
    }

    fn header<'a>(message: &'a mail_parser::Message<'_>, name: &'static str) -> Option<&'a str> {
        message.header_raw(name).map(str::trim)
    }

    fn mailbox(name: &str, address: &str) -> (Option<String>, Option<String>) {
        (Some(name.to_owned()), Some(address.to_owned()))
    }

    fn addresses(address: Option<&Address<'_>>) -> Vec<(Option<String>, Option<String>)> {
        address
            .map(|address| {
                address
                    .iter()
                    .map(|addr| {
                        (
                            addr.name().map(str::to_owned),
                            addr.address().map(str::to_owned),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The type of each part in order, nested ones indented.
    fn tree(message: &mail_parser::Message<'_>) -> Vec<String> {
        fn walk(
            message: &mail_parser::Message<'_>,
            id: usize,
            depth: usize,
            out: &mut Vec<String>,
        ) {
            let part = &message.parts[id];
            let media = part
                .content_type()
                .map(|ct| format!("{}/{}", ct.ctype(), ct.subtype().unwrap_or_default()))
                .unwrap_or_default();
            out.push(format!("{}{media}", "  ".repeat(depth)));
            if let PartType::Multipart(children) = &part.body {
                for child in children {
                    walk(message, *child as usize, depth + 1, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(message, 0, 0, &mut out);
        out
    }

    /// A one-off entry ID ([MS-OXCDATA] 2.2.5.1) for `name` at `address`.
    fn one_off(name: &str, address: &str, unicode: bool) -> Vec<u8> {
        let mut entry = vec![0; 4];
        entry.extend(MUIDOOP);
        entry.extend([0, 0]);
        entry.extend(if unicode { 0x8000_u16 } else { 0 }.to_le_bytes());
        for field in [name, "SMTP", address] {
            if unicode {
                entry.extend(field.encode_utf16().flat_map(u16::to_le_bytes));
                entry.extend([0, 0]);
            } else {
                entry.extend(field.as_bytes());
                entry.push(0);
            }
        }
        entry
    }

    fn smtp_recipient(kind: u32, name: &str, address: &str) -> Object {
        Object::new()
            .long(PID_RECIPIENT_TYPE, kind)
            .string(PID_DISPLAY_NAME, name)
            .string(PID_ADDRESS_TYPE, "SMTP")
            .string(PID_EMAIL_ADDRESS, address)
    }

    fn written_in_outlook() -> Object {
        let earlier = Object::new()
            .string(PID_MESSAGE_CLASS, "IPM.Note")
            .string(PID_SUBJECT, "Earlier note")
            .string(PID_SENT_REPRESENTING_NAME, "Bo Chen")
            .string(PID_SENT_REPRESENTING_ADDRESS_TYPE, "SMTP")
            .string(PID_SENT_REPRESENTING_EMAIL_ADDRESS, "bo@example.com")
            .time(PID_CLIENT_SUBMIT_TIME, SENT - 86_400)
            .string(PID_BODY, "Inner text");
        Object::new()
            .string(PID_MESSAGE_CLASS, "IPM.Note")
            .string(PID_SUBJECT, "Résumé review")
            .string(PID_SENT_REPRESENTING_NAME, "Ana Pérez")
            .string(PID_SENT_REPRESENTING_ADDRESS_TYPE, "SMTP")
            .string(PID_SENT_REPRESENTING_EMAIL_ADDRESS, "ana@example.com")
            // Sent for Ana by her assistant, whose address is Exchange's.
            .string(PID_SENDER_NAME, "Assistant")
            .string(PID_SENDER_ADDRESS_TYPE, "EX")
            .string(
                PID_SENDER_EMAIL_ADDRESS,
                "/O=EXAMPLE/OU=FIRST/CN=RECIPIENTS/CN=ASSISTANT",
            )
            .string(PID_SENDER_SMTP_ADDRESS, "assistant@example.com")
            .time(PID_CLIENT_SUBMIT_TIME, SENT)
            .time(PID_CREATION_TIME, SENT - 60)
            .string(PID_INTERNET_MESSAGE_ID, "<review@example.com>")
            .string(PID_IN_REPLY_TO_ID, "<earlier@example.com>")
            .string(
                PID_INTERNET_REFERENCES,
                "<first@example.com> <earlier@example.com>",
            )
            .string(PID_CONVERSATION_TOPIC, "Résumé review")
            .binary(PID_CONVERSATION_INDEX, &[1, 2, 3])
            .long(PID_IMPORTANCE, 2)
            .string(0x8000, "Atlas")
            .string(PID_BODY, "Hi\r\nSee the logo.")
            .binary(
                PID_HTML,
                "<html><body><p>Hi ¡</p><img src=\"cid:logo@example.com\"></body></html>"
                    .as_bytes(),
            )
            .long(PID_INTERNET_CODEPAGE, 65001)
            .long(PID_NATIVE_BODY, 3)
            .recipient(smtp_recipient(MAPI_TO, "Bo Chen", "bo@example.com"))
            .recipient(
                Object::new()
                    .long(PID_RECIPIENT_TYPE, MAPI_TO)
                    .string(PID_DISPLAY_NAME, "Cy")
                    .string(PID_ADDRESS_TYPE, "EX")
                    .string(PID_EMAIL_ADDRESS, "/O=EXAMPLE/OU=FIRST/CN=RECIPIENTS/CN=CY")
                    .string(PID_SMTP_ADDRESS, "cy@example.com"),
            )
            .recipient(
                Object::new()
                    .long(PID_RECIPIENT_TYPE, MAPI_CC)
                    .string(PID_DISPLAY_NAME, "Dee")
                    .binary(PID_ENTRY_ID, &one_off("Dee", "dee@example.com", true)),
            )
            .recipient(
                Object::new()
                    .long(PID_RECIPIENT_TYPE, MAPI_CC)
                    .string(PID_ADDRESS_TYPE, "EX")
                    .string(
                        PID_EMAIL_ADDRESS,
                        "IMCEASMTP-eve+2Elyn+40example+2Eorg@example.com",
                    )
                    .string(PID_RECIPIENT_DISPLAY_NAME, "Eve Lyn"),
            )
            .recipient(
                Object::new()
                    .long(PID_RECIPIENT_TYPE, MAPI_BCC)
                    .string(PID_DISPLAY_NAME, "Team"),
            )
            // The original sender, which Outlook lists among the recipients
            // of a message it delivered.
            .recipient(smtp_recipient(
                MAPI_P1 | MAPI_TO,
                "Origin",
                "origin@example.com",
            ))
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_LONG_FILENAME, "logo.png")
                    .string(PID_ATTACH_MIME_TAG, "image/png")
                    .string(PID_ATTACH_CONTENT_ID, "<logo@example.com>")
                    .binary(PID_ATTACH_DATA, b"\x89PNG\r\n\x1a\n"),
            )
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_FILENAME, "REPORT~1.PDF")
                    .string(
                        PID_ATTACH_LONG_FILENAME,
                        "C:\\Users\\ana\\Quarterly report.pdf",
                    )
                    .string(PID_ATTACH_MIME_TAG, "application/octet-stream")
                    .binary(PID_ATTACH_DATA, b"%PDF-1.7"),
            )
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_EMBEDDED_MESSAGE)
                    .string(PID_DISPLAY_NAME, "Earlier note")
                    .item(earlier),
            )
    }

    #[test]
    fn a_message_written_in_outlook_reads_as_the_mail_it_was() {
        let eml = to_eml(&msg(&written_in_outlook(), &["X-Project"])).unwrap();
        let message = parse(&eml);
        assert_eq!(message.subject(), Some("Résumé review"));
        assert_eq!(
            addresses(message.from()),
            [mailbox("Ana Pérez", "ana@example.com")]
        );
        assert_eq!(
            addresses(message.sender()),
            [mailbox("Assistant", "assistant@example.com")]
        );
        assert_eq!(
            addresses(message.to()),
            [
                mailbox("Bo Chen", "bo@example.com"),
                mailbox("Cy", "cy@example.com")
            ]
        );
        assert_eq!(
            addresses(message.cc()),
            [
                mailbox("Dee", "dee@example.com"),
                mailbox("Eve Lyn", "eve.lyn@example.org")
            ]
        );
        // Someone without an address still shows by name.
        assert_eq!(header(&message, "Bcc"), Some("Team:;"));
        assert_eq!(message.date().map(|date| date.to_timestamp()), Some(SENT));
        assert_eq!(
            header(&message, "Date"),
            Some("Tue, 01 Dec 2026 10:00:00 -0000")
        );
        assert_eq!(message.message_id(), Some("review@example.com"));
        assert_eq!(
            header(&message, "In-Reply-To"),
            Some("<earlier@example.com>")
        );
        assert_eq!(
            header(&message, "References"),
            Some("<first@example.com> <earlier@example.com>")
        );
        // Written in encoded-words (RFC 2047), which a parser that reads it
        // as text decodes.
        let topic = MessageParser::default()
            .header_text(mail_parser::HeaderName::Other("Thread-Topic".into()))
            .parse(&eml)
            .and_then(|message| {
                message
                    .header("Thread-Topic")
                    .and_then(HeaderValue::as_text)
                    .map(str::to_owned)
            });
        assert_eq!(topic.as_deref(), Some("Résumé review"));
        assert_eq!(header(&message, "Thread-Index"), Some("AQID"));
        assert_eq!(header(&message, "Importance"), Some("High"));
        assert_eq!(header(&message, "X-Project"), Some("Atlas"));
        assert_eq!(
            tree(&message),
            [
                "multipart/mixed",
                "  multipart/related",
                "    multipart/alternative",
                "      text/plain",
                "      text/html",
                "    image/png",
                "  application/pdf",
                "  message/rfc822",
            ]
        );
        assert_eq!(message.body_text(0).as_deref(), Some("Hi\r\nSee the logo."));
        assert!(message.body_html(0).unwrap().contains("<p>Hi ¡</p>"));
        let files: Vec<_> = message.attachments().collect();
        assert_eq!(files[0].content_id(), Some("logo@example.com"));
        assert_eq!(
            files[0]
                .content_disposition()
                .map(|disposition| disposition.ctype()),
            Some("inline")
        );
        assert_eq!(files[1].attachment_name(), Some("Quarterly report.pdf"));
        assert_eq!(files[1].contents(), b"%PDF-1.7");
        assert_eq!(files[2].attachment_name(), Some("Earlier note.eml"));
        let earlier = files[2].message().unwrap();
        assert_eq!(earlier.subject(), Some("Earlier note"));
        assert_eq!(
            addresses(earlier.from()),
            [mailbox("Bo Chen", "bo@example.com")]
        );
        assert_eq!(earlier.body_text(0).as_deref(), Some("Inner text"));
        assert_eq!(
            earlier.date().map(|date| date.to_timestamp()),
            Some(SENT - 86_400)
        );
    }

    #[test]
    fn a_received_message_keeps_the_headers_its_server_sent() {
        let headers = "Microsoft Mail Internet Headers Version 2.0\r\n\
            Received: from mx.example.com by mail.example.org;\r\n \
            Mon, 30 Nov 2026 09:00:00 +0100\r\n\
            From: \"Ana\" <ana@example.com>\r\n\
            To: bo@example.org\r\n\
            Subject: =?utf-8?Q?Caf=C3=A9?=\r\n\
            Date: Mon, 30 Nov 2026 09:00:00 +0100\r\n\
            Message-ID: <server@example.com>\r\n\
            MIME-Version: 1.0\r\n\
            Content-Type: multipart/alternative; boundary=\"old\"\r\n\
            X-MS-Has-Attach: yes\r\n\
            X-MS-TNEF-Correlator:\r\n\
            \r\n";
        let file = Object::new()
            .string(PID_MESSAGE_CLASS, "IPM.Note")
            .string(PID_TRANSPORT_MESSAGE_HEADERS, headers)
            .string(PID_SUBJECT, "Café")
            .string(PID_IN_REPLY_TO_ID, "<earlier@example.com>")
            .string(PID_SENT_REPRESENTING_NAME, "Ana")
            .string(PID_SENT_REPRESENTING_ADDRESS_TYPE, "SMTP")
            .string(PID_SENT_REPRESENTING_EMAIL_ADDRESS, "ana@example.com")
            .time(PID_MESSAGE_DELIVERY_TIME, SENT)
            .string(PID_BODY, "Body")
            .recipient(smtp_recipient(MAPI_TO, "Bo", "bo@example.org"))
            .recipient(smtp_recipient(MAPI_CC, "Cy", "cy@example.org"));
        let eml = to_eml(&msg(&file, &[])).unwrap();
        let text = String::from_utf8_lossy(&eml);
        assert!(
            text.starts_with(
                "Received: from mx.example.com by mail.example.org;\r\n \
                 Mon, 30 Nov 2026 09:00:00 +0100\r\nFrom: \"Ana\" <ana@example.com>\r\n"
            ),
            "{text}"
        );
        let message = parse(&eml);
        assert_eq!(message.subject(), Some("Café"));
        assert_eq!(
            header(&message, "Date"),
            Some("Mon, 30 Nov 2026 09:00:00 +0100")
        );
        assert_eq!(message.message_id(), Some("server@example.com"));
        assert_eq!(
            addresses(message.to()),
            [(None, Some("bo@example.org".to_owned()))]
        );
        // What the server's headers lack comes from the properties, but not
        // the fields only a message written in Outlook gives that way.
        assert_eq!(addresses(message.cc()), [mailbox("Cy", "cy@example.org")]);
        assert_eq!(header(&message, "In-Reply-To"), None);
        for gone in ["X-MS-Has-Attach", "X-MS-TNEF-Correlator"] {
            assert_eq!(header(&message, gone), None, "{gone}");
        }
        assert_eq!(text.matches("MIME-Version").count(), 1);
        assert_eq!(text.matches("Content-Type").count(), 1);
        assert_eq!(tree(&message), ["text/plain"]);
        assert_eq!(message.body_text(0).as_deref(), Some("Body"));
    }

    #[test]
    fn html_kept_only_in_rtf_comes_out_as_html() {
        let rtf = "{\\rtf1\\ansi\\ansicpg1252\\fromhtml1 \\deff0{\\fonttbl{\\f0\\fswiss Arial;}}\
                   {\\*\\htmltag19 <html>}{\\*\\htmltag50 <body>}\\htmlrtf {\\htmlrtf0 \
                   {\\*\\htmltag64 <p>}caf\\'e9\\htmlrtf\\par\\htmlrtf0{\\*\\htmltag72 </p>}}\
                   \\htmlrtf }\\htmlrtf0 {\\*\\htmltag58 </body>}{\\*\\htmltag27 </html>}}";
        let file = Object::new()
            .string(PID_MESSAGE_CLASS, "IPM.Note")
            .string(PID_SUBJECT, "Rich")
            .string(PID_BODY, "café")
            .binary(PID_RTF_COMPRESSED, &uncompressed_rtf(rtf))
            .boolean(PID_RTF_IN_SYNC, true);
        let message_bytes = to_eml(&msg(&file, &[])).unwrap();
        let message = parse(&message_bytes);
        assert_eq!(
            tree(&message),
            ["multipart/alternative", "  text/plain", "  text/html"]
        );
        assert_eq!(
            message.body_html(0).as_deref(),
            Some("<html><body><p>café</p></body></html>")
        );
        assert_eq!(message.body_text(0).as_deref(), Some("café"));

        // RTF written as text is that text.
        let file = Object::new().string(PID_SUBJECT, "Plain").binary(
            PID_RTF_COMPRESSED,
            &uncompressed_rtf("{\\rtf1\\ansi\\fromtext Line one\\par Line two}"),
        );
        let message_bytes = to_eml(&msg(&file, &[])).unwrap();
        let message = parse(&message_bytes);
        assert_eq!(tree(&message), ["text/plain"]);
        // Text in a message breaks its lines with CRLF.
        assert_eq!(
            message.body_text(0).as_deref(),
            Some("Line one\r\nLine two")
        );
    }

    #[test]
    fn byte_strings_read_in_the_code_page_the_message_names() {
        let privet = encoding_rs::WINDOWS_1251.encode("Привет").0.into_owned();
        // Named by the message.
        let file = Object::new()
            .long(PID_MESSAGE_CODEPAGE, 1251)
            .string8(PID_SUBJECT, &privet);
        let eml = to_eml(&msg(&file, &[])).unwrap();
        assert_eq!(parse(&eml).subject(), Some("Привет"));
        // Its locale's.
        let file = Object::new()
            .long(PID_MESSAGE_LOCALE_ID, 0x0419)
            .string8(PID_SUBJECT, &privet);
        let eml = to_eml(&msg(&file, &[])).unwrap();
        assert_eq!(parse(&eml).subject(), Some("Привет"));
        // An attached item says nothing of its own and takes its message's.
        let file = Object::new()
            .long(PID_MESSAGE_CODEPAGE, 1251)
            .string8(PID_SUBJECT, &privet)
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_EMBEDDED_MESSAGE)
                    .item(Object::new().string8(PID_SUBJECT, &privet)),
            );
        let eml = to_eml(&msg(&file, &[])).unwrap();
        let message = parse(&eml);
        let inner = message.attachments().next().unwrap().message().unwrap();
        assert_eq!(inner.subject(), Some("Привет"));
        // The HTML's code page is the HTML's only: Windows-1252 for the rest.
        let file = Object::new()
            .long(PID_INTERNET_CODEPAGE, 65001)
            .string8(PID_SUBJECT, b"caf\xe9")
            .string8(PID_HTML, "<p>café</p>".as_bytes());
        let eml = to_eml(&msg(&file, &[])).unwrap();
        let message = parse(&eml);
        assert_eq!(message.subject(), Some("café"));
        assert_eq!(message.body_html(0).as_deref(), Some("<p>café</p>"));
    }

    #[test]
    fn a_signed_message_keeps_its_signature() {
        let entity = "Content-Type: text/plain\r\n\
            Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\";\r\n \
            micalg=sha-256; boundary=\"sig\"\r\n\
            X-Dropped: yes\r\n\
            \r\n\
            --sig\r\n\
            Content-Type: text/plain\r\n\
            \r\n\
            Signed text\r\n\
            --sig\r\n\
            Content-Type: application/pkcs7-signature; name=smime.p7s\r\n\
            Content-Transfer-Encoding: base64\r\n\
            \r\n\
            AAAA\r\n\
            --sig--\r\n";
        let file = Object::new()
            .string(PID_MESSAGE_CLASS, "IPM.Note.SMIME.MultipartSigned")
            .string(PID_SUBJECT, "Signed")
            .string(PID_SENT_REPRESENTING_ADDRESS_TYPE, "SMTP")
            .string(PID_SENT_REPRESENTING_EMAIL_ADDRESS, "ana@example.com")
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_LONG_FILENAME, "smime.p7m")
                    .string(PID_ATTACH_MIME_TAG, "multipart/signed")
                    .binary(PID_ATTACH_DATA, entity.as_bytes()),
            );
        let eml = to_eml(&msg(&file, &[])).unwrap();
        let text = String::from_utf8_lossy(&eml);
        assert!(
            text.ends_with(&entity[entity.find("\r\n\r\n").unwrap() + 2..]),
            "{text}"
        );
        let message = parse(&eml);
        assert_eq!(message.subject(), Some("Signed"));
        assert_eq!(header(&message, "X-Dropped"), None);
        let content_type = message.content_type().unwrap();
        assert_eq!(content_type.subtype(), Some("signed"));
        assert_eq!(
            content_type.attribute("protocol"),
            Some("application/pkcs7-signature")
        );
        assert_eq!(message.body_text(0).as_deref(), Some("Signed text"));
    }

    #[test]
    fn a_message_signed_or_encrypted_whole_is_its_cms_data() {
        let signed = [
            0x30, 0x80, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02, 0xA0,
        ];
        let enveloped = [
            0x30, 0x80, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x03, 0xA0,
        ];
        for (data, kind) in [(&signed, "signed-data"), (&enveloped, "enveloped-data")] {
            let file = Object::new()
                .string(PID_MESSAGE_CLASS, "IPM.Note.SMIME")
                .string(PID_SUBJECT, "Sealed")
                .attachment(
                    Object::new()
                        .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                        .string(PID_ATTACH_LONG_FILENAME, "smime.p7m")
                        .binary(PID_ATTACH_DATA, data),
                );
            let eml = to_eml(&msg(&file, &[])).unwrap();
            let message = parse(&eml);
            let content_type = message.content_type().unwrap();
            assert_eq!(
                (content_type.ctype(), content_type.subtype()),
                ("application", Some("pkcs7-mime"))
            );
            assert_eq!(content_type.attribute("smime-type"), Some(kind));
            assert_eq!(message.parts[0].contents(), data);
        }
    }

    #[test]
    fn a_message_file_attached_by_value_stays_a_message() {
        let file = Object::new()
            .string(PID_SUBJECT, "Forward")
            .string(PID_BODY, "See below")
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_LONG_FILENAME, "note.eml")
                    .string(PID_ATTACH_MIME_TAG, "message/rfc822")
                    .binary(
                        PID_ATTACH_DATA,
                        b"Subject: Inner\nFrom: bo@example.com\n\nInner body\n",
                    ),
            )
            // One with a NUL in it can't be written as it is.
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_LONG_FILENAME, "broken.eml")
                    .string(PID_ATTACH_MIME_TAG, "message/rfc822")
                    .binary(PID_ATTACH_DATA, b"Subject: Broken\n\n\0"),
            );
        let eml = to_eml(&msg(&file, &[])).unwrap();
        let message = parse(&eml);
        assert_eq!(
            tree(&message),
            [
                "multipart/mixed",
                "  text/plain",
                "  message/rfc822",
                "  application/octet-stream"
            ]
        );
        let files: Vec<_> = message.attachments().collect();
        let inner = files[0].message().unwrap();
        assert_eq!(inner.subject(), Some("Inner"));
        // A message in a message breaks its lines with CRLF (RFC 5322
        // section 2.1), whatever the file had.
        assert_eq!(inner.body_text(0).as_deref(), Some("Inner body\r\n"));
        assert_eq!(files[1].contents(), b"Subject: Broken\n\n\0");
    }

    #[test]
    fn pictures_the_html_shows_by_location_go_with_it() {
        let file = Object::new()
            .string(PID_HTML, "<img src=\"http://example.com/a.png\">")
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_LONG_FILENAME, "a.png")
                    .string(PID_ATTACH_CONTENT_LOCATION, "http://example.com/a.png")
                    .binary(PID_ATTACH_DATA, b"\x89PNG"),
            )
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_LONG_FILENAME, "b.png")
                    // Not a URI: a file the HTML doesn't show.
                    .string(PID_ATTACH_CONTENT_LOCATION, "b.png")
                    .binary(PID_ATTACH_DATA, b"\x89PNG"),
            );
        let eml = to_eml(&msg(&file, &[])).unwrap();
        let message = parse(&eml);
        assert_eq!(
            tree(&message),
            [
                "multipart/mixed",
                "  multipart/related",
                "    text/html",
                "    image/png",
                "  image/png"
            ]
        );
        let files: Vec<_> = message.attachments().collect();
        assert_eq!(
            files[0].content_location(),
            Some("http://example.com/a.png")
        );
        assert_eq!(files[1].content_location(), None);
    }

    #[test]
    fn names_and_subjects_add_no_header_fields() {
        let file = Object::new()
            .string(PID_SUBJECT, "Hi\r\nBcc: mallory@example.com")
            .string(PID_SENT_REPRESENTING_NAME, "Eve\r\nX-Injected: 1")
            .string(PID_SENT_REPRESENTING_ADDRESS_TYPE, "SMTP")
            .string(
                PID_SENT_REPRESENTING_EMAIL_ADDRESS,
                "eve@example.com>\r\nX-Injected: 2",
            )
            .string(PID_INTERNET_MESSAGE_ID, "<id@example.com>\r\nX-Injected: 3")
            .recipient(smtp_recipient(MAPI_TO, "\"Bo\" <x>, \\", "bo@example.com"))
            .attachment(
                Object::new()
                    .long(PID_ATTACH_METHOD, AF_BY_VALUE)
                    .string(PID_ATTACH_LONG_FILENAME, "a\r\nX-Injected: 4.txt")
                    .string(PID_ATTACH_CONTENT_ID, "<x@y>\r\nX-Injected: 5")
                    .binary(PID_ATTACH_DATA, b"data"),
            );
        let eml = to_eml(&msg(&file, &[])).unwrap();
        let message = parse(&eml);
        assert!(!String::from_utf8_lossy(&eml).contains("\nX-Injected"));
        assert_eq!(message.subject(), Some("Hi  Bcc: mallory@example.com"));
        assert_eq!(header(&message, "Bcc"), None);
        // An address it can't write is no address: the name stays, as a
        // group without members (RFC 6854).
        assert_eq!(header(&message, "From"), Some("\"Eve  X-Injected: 1\":;"));
        assert!(addresses(message.from()).is_empty());
        assert_eq!(message.message_id(), Some("id@example.com"));
        assert_eq!(
            addresses(message.to()),
            [mailbox("\"Bo\" <x>, \\", "bo@example.com")]
        );
        let files: Vec<_> = message.attachments().collect();
        assert_eq!(files[0].attachment_name(), Some("a  X-Injected: 4.txt"));
        assert_eq!(files[0].content_id(), None);
    }

    #[test]
    fn items_inside_items_stop_at_the_depth_limit() {
        let mut item = Object::new().string(PID_SUBJECT, "Deepest");
        for level in 0..MAX_DEPTH + 2 {
            item = Object::new()
                .string(PID_SUBJECT, &format!("Level {level}"))
                .attachment(
                    Object::new()
                        .long(PID_ATTACH_METHOD, AF_EMBEDDED_MESSAGE)
                        .item(item),
                );
        }
        let eml = to_eml(&msg(&item, &[])).unwrap();
        let mut message = parse(&eml);
        let mut depth = 0;
        loop {
            let Some(inner) = message.attachments().next().and_then(|part| part.message()) else {
                break;
            };
            let inner = inner.clone().into_owned();
            message = inner;
            depth += 1;
        }
        assert_eq!(depth, MAX_DEPTH - 1);
    }

    #[test]
    fn only_outlook_messages_convert() {
        assert_eq!(to_eml(b""), None);
        assert_eq!(to_eml(b"Subject: hi\r\n\r\nbody"), None);
        // A compound file that isn't a message, as a Word 97 file is.
        let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        file.create_stream("/WordDocument").unwrap();
        file.flush().unwrap();
        assert_eq!(to_eml(&file.into_inner().into_inner()), None);
        // A message cut short.
        let whole = msg(&written_in_outlook(), &[]);
        for length in [8, 512, whole.len() / 2] {
            assert_eq!(to_eml(&whole[..length]), None, "{length}");
        }
    }

    #[test]
    fn the_same_file_always_gives_the_same_message() {
        let file = msg(&written_in_outlook(), &["X-Project"]);
        let eml = to_eml(&file).unwrap();
        assert_eq!(to_eml(&file).unwrap(), eml);
        let other = msg(&written_in_outlook().string(PID_SUBJECT, "Other"), &[]);
        let boundary = |eml: &[u8]| {
            parse(eml)
                .content_type()
                .and_then(|content_type| content_type.attribute("boundary"))
                .map(str::to_owned)
        };
        assert_ne!(boundary(&to_eml(&other).unwrap()), boundary(&eml));
    }

    #[test]
    fn attached_names_and_types() {
        assert!(is_msg(Some("application/vnd.ms-outlook"), None));
        assert!(is_msg(Some("application/octet-stream"), Some("Note.MSG")));
        assert!(!is_msg(Some("message/rfc822"), Some("note.eml")));
        assert!(!is_msg(None, Some(".msg")));
        assert_eq!(message_name("Note.msg"), "Note.eml");
        assert_eq!(message_name("Note"), "Note.eml");
        assert_eq!(message_name("Re: plans.EML"), "Re: plans.eml");
    }

    #[test]
    fn addresses_from_entry_ids_and_exchange() {
        assert_eq!(
            one_off_address(&one_off("Ana", "ana@example.com", false)).as_deref(),
            Some("ana@example.com")
        );
        assert_eq!(
            one_off_address(&one_off("Ána", "ana@example.com", true)).as_deref(),
            Some("ana@example.com")
        );
        assert_eq!(one_off_address(&[0; 24]), None);
        assert_eq!(
            encapsulated_address("IMCEASMTP-a+2Bb+40example+2Ecom@corp.example").as_deref(),
            Some("a+b@example.com")
        );
        assert_eq!(
            encapsulated_address("IMCEAEX-_O=EX_OU=FIRST@corp.example"),
            None
        );
        assert_eq!(
            mailboxes(
                &[
                    Mailbox {
                        name: Some("Ana, Sales".to_owned()),
                        address: Some("ana@example.com".to_owned()),
                    },
                    Mailbox {
                        name: Some("Team".to_owned()),
                        address: None,
                    },
                    Mailbox {
                        name: None,
                        address: Some("bo@example.com".to_owned()),
                    },
                ],
                4
            ),
            "\"Ana, Sales\" <ana@example.com>, Team:;, bo@example.com"
        );
        assert_eq!(
            message_ids("<a@b> junk <c@d>"),
            ["<a@b>".to_owned(), "<c@d>".to_owned()]
        );
        assert_eq!(message_ids("a@b"), ["<a@b>".to_owned()]);
        assert_eq!(locale_code_page(0x0411), 932);
        assert_eq!(locale_code_page(0x0404), 950);
        assert_eq!(locale_code_page(0x0804), 936);
        assert_eq!(locale_code_page(0x0C1A), 1251);
        assert_eq!(locale_code_page(0x041A), 1250);
        assert_eq!(locale_code_page(0x0409), 1252);
    }
}
