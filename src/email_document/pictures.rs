//! The pictures that a message's page holds itself, as `data:` addresses.
//!
//! One of a few megabytes would be in the reader's document several times: as
//! the attribute or the style that names it, and as the key that the engine
//! finds the decoded picture by. So the document gets a short address for each
//! long one, and the picture is read from the page once it is asked for.
use blitz_traits::net::Bytes;
use foldhash::{SharedSeed, quality::SeedableRandomState};
use std::{
    collections::{HashMap, hash_map::Entry},
    hash::{BuildHasher, RandomState},
    ops::Range,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, LazyLock},
};

const START: &str = "data:image/";
/// Longer addresses than this are replaced, in bytes.
const LONG: usize = 1024;

/// Makes the short addresses. A sender doesn't know it, so no message can hold
/// one that this app would give a picture. The same picture has the same
/// address in every message, by which two of them compare. The standard
/// library's own hasher takes several milliseconds for a photo.
static KEY: LazyLock<SeedableRandomState> = LazyLock::new(|| {
    static SHARED: LazyLock<SharedSeed> = LazyLock::new(|| SharedSeed::from_u64(random()));
    SeedableRandomState::with_seed(random(), &SHARED)
});

/// A number that nobody outside this process knows.
fn random() -> u64 {
    RandomState::new().hash_one(0)
}

/// Where a picture is once it's here, and how many bytes it has. None for one
/// that can't be had.
pub(crate) type Arrival = Pin<Box<dyn Future<Output = Option<(PathBuf, usize)>> + Send>>;

/// Waits for a picture that isn't here yet, any number of times.
pub(crate) type Coming = Arc<dyn Fn() -> Arrival + Send + Sync>;

/// A picture that a page has a short address for from the start.
#[derive(Clone)]
pub(crate) struct PictureFile {
    pub(crate) path: PathBuf,
    /// How many bytes the file has. One with another length isn't it any more.
    pub(crate) len: usize,
    /// How long the address is that holds the picture itself.
    pub(crate) address_len: usize,
    /// For one that isn't here yet, which has no path.
    pub(crate) coming: Option<Coming>,
}

/// Such pictures by their addresses in the page.
pub(crate) type PictureFiles = Arc<HashMap<String, PictureFile>>;

/// The long addresses of a page, by the short ones its document has for them.
pub(crate) struct EmbeddedPictures {
    page: Arc<str>,
    places: HashMap<String, Range<usize>>,
    files: PictureFiles,
}

/// An address within its page.
struct Part {
    page: Arc<str>,
    place: Range<usize>,
}

impl AsRef<[u8]> for Part {
    fn as_ref(&self) -> &[u8] {
        &self.page.as_bytes()[self.place.clone()]
    }
}

impl EmbeddedPictures {
    /// `page` with its long addresses replaced. None for one that has none.
    /// It has short ones for `files` already.
    pub(super) fn shorten(page: &Arc<str>, files: &PictureFiles) -> Option<(String, Self)> {
        let mut places: HashMap<String, Range<usize>> = HashMap::new();
        let mut short = String::new();
        let (mut copied, mut read) = (0, 0);
        while let Some(start) = page[read..].find(START).map(|start| read + start) {
            let rest = start + START.len();
            let end = rest + address_length(&page.as_bytes()[rest..]);
            read = end;
            if end - start <= LONG || !is_named(&page[..start], &page[end..]) {
                continue;
            }
            let long = &page[start..end];
            let Some(address) = short_address(long) else {
                continue;
            };
            match places.entry(address) {
                Entry::Occupied(place) if page[place.get().clone()] != *long => continue,
                Entry::Occupied(place) => {
                    short.push_str(&page[copied..start]);
                    short.push_str(place.key());
                }
                Entry::Vacant(place) => {
                    short.push_str(&page[copied..start]);
                    short.push_str(place.key());
                    place.insert(start..end);
                }
            }
            copied = end;
        }
        if places.is_empty() {
            return None;
        }
        short.push_str(&page[copied..]);
        let page = Arc::clone(page);
        let files = Arc::clone(files);
        Some((
            short,
            Self {
                page,
                places,
                files,
            },
        ))
    }

    /// The pictures of `page` that are in `files`, if there are any.
    pub(super) fn in_files(page: &Arc<str>, files: PictureFiles) -> Option<Self> {
        (!files.is_empty()).then(|| Self {
            page: Arc::clone(page),
            places: HashMap::new(),
            files,
        })
    }

    /// The file of the picture whose address is `short`.
    pub(crate) fn file(&self, short: &str) -> Option<&PictureFile> {
        self.files.get(short)
    }

    /// The address that the page has where its document has `short`.
    pub(crate) fn address(&self, short: &str) -> Option<Bytes> {
        let place = self.places.get(short)?.clone();
        let page = Arc::clone(&self.page);
        Some(Bytes::from_owner(Part { page, place }))
    }

    /// How many bytes longer `text` is in the page, by the addresses in it.
    pub(super) fn left_out(&self, text: &str) -> usize {
        text.match_indices(START)
            .filter_map(|(start, _)| {
                let address = &text[start..];
                let address = &address[..=address.find(',')?];
                let place = self.places.get(address).map(Range::len);
                let long = place.or_else(|| Some(self.files.get(address)?.address_len))?;
                Some(long.saturating_sub(address.len()))
            })
            .sum()
    }
}

/// What the address of a picture has in it where no HTML, CSS or URL parser
/// reads it as anything else. Without a branch, so that the compiler can ask
/// for many bytes at once.
fn in_address(byte: u8) -> bool {
    let letter = (byte | 0x20).wrapping_sub(b'a') < 26;
    // One range has the digits and + , - . / in it.
    let digit = byte.wrapping_sub(b'+') <= b'9' - b'+';
    letter | digit | (byte == b';') | (byte == b'=') | (byte == b'%') | (byte == b'_')
}

/// How many bytes `text` starts with that are [`in_address`].
fn address_length(text: &[u8]) -> usize {
    let (blocks, _) = text.as_chunks::<64>();
    let whole = blocks
        .iter()
        .take_while(|block| block.iter().fold(true, |all, &byte| all & in_address(byte)))
        .count()
        * 64;
    let rest = &text[whole..];
    let length = rest.iter().position(|&byte| !in_address(byte));
    whole + length.unwrap_or(rest.len())
}

/// Whether the address between `before` and `after` is all of an attribute that
/// names a picture, or of a `url()`. This reads no HTML: whether it isn't text
/// that only looks like that is for the caller to find out.
fn is_named(before: &str, after: &str) -> bool {
    let ends_with = |text: &str, end: &str| {
        text.len()
            .checked_sub(end.len())
            .and_then(|start| text.as_bytes().get(start..))
            .is_some_and(|found| found.eq_ignore_ascii_case(end.as_bytes()))
    };
    let quoted = ["\"", "'", "&quot;"]
        .into_iter()
        .find_map(|quote| Some((before.strip_suffix(quote)?, after.strip_prefix(quote)?)));
    if let Some(name) = quoted.and_then(|(before, _)| before.trim_ascii_end().strip_suffix('=')) {
        let name = name.trim_ascii_end();
        return ["src", "background"].into_iter().any(|attribute| {
            ends_with(name, attribute)
                && name[..name.len() - attribute.len()].ends_with(|c: char| c.is_ascii_whitespace())
        });
    }
    let (before, after) = quoted.unwrap_or((before, after));
    ends_with(before.trim_ascii_end(), "url(") && after.trim_ascii_start().starts_with(')')
}

/// The short address for `long`, with the same type.
fn short_address(long: &str) -> Option<String> {
    let kind = &long[..long.find([';', ','])?];
    let number = KEY.hash_one(long);
    (kind.len() <= 64).then(|| format!("{kind};picture={number:016x}-{:x},", long.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email_document::ScannedHtml;
    use blitz_traits::net::Url;

    fn picture(letter: &str) -> String {
        format!("data:image/png;base64,{}", letter.repeat(2 * LONG))
    }

    /// The page that is laid out, and the addresses in it that stand for others.
    fn short(page: &str) -> (String, Vec<String>) {
        let scanned = ScannedHtml::new(page);
        let (html, notice) = scanned.bounded();
        assert_eq!(notice, None);
        let addresses = scanned.pictures().map_or_else(Vec::new, |pictures| {
            let mut found: Vec<_> = pictures.places.keys().cloned().collect();
            found.sort_by_key(|address| html.find(address.as_str()));
            found
        });
        (html.into_owned(), addresses)
    }

    #[test]
    fn a_long_address_is_short_wherever_a_page_names_a_picture() {
        let a = picture("A");
        for page in [
            format!(r#"<p>Hi</p><img src="{a}" alt="Logo"><p>Bye</p>"#),
            format!("<img alt='Logo'\n SRC = '{a}'>"),
            format!(r#"<table><tr><td background="{a}">x</td></tr></table>"#),
            format!(r#"<p style="color:red;background:url({a}) top">x</p>"#),
            format!(r#"<p style="background:url(&quot;{a}&quot;)">x</p>"#),
            format!(r#"<p style="background:URL( '{a}' )">x</p>"#),
            format!("<style>p{{background:url( '{a}' )}}i{{background:url({a})}}</style><p>x</p>"),
        ] {
            let scanned = ScannedHtml::new(&page);
            let (html, addresses) = short(&page);
            let [address] = addresses.as_slice() else {
                panic!("{html}");
            };
            assert!(address.len() < 80 && address.starts_with("data:image/png;"));
            assert_eq!(html.replace(address.as_str(), &a), page);
            // The engine asks for it by what the URL parser makes of it.
            assert_eq!(Url::parse(address).unwrap().as_str(), address);
            let long = scanned.pictures().unwrap().address(address).unwrap();
            assert_eq!(long, a.as_bytes());
        }
    }

    #[test]
    fn an_address_ends_at_the_first_byte_that_is_not_in_one() {
        for byte in 0..=u8::MAX {
            let known = byte.is_ascii_alphanumeric() || b"+/=;,.%-_".contains(&byte);
            assert_eq!(in_address(byte), known, "{byte}");
            for blocks in [1, 2, 3] {
                for place in [0, 31, 63, 64] {
                    let place = 64 * (blocks - 1) + place;
                    let mut text = vec![b'A'; 64 * blocks + 40];
                    text[place] = byte;
                    let length = if known { text.len() } else { place };
                    assert_eq!(address_length(&text), length, "{byte} at {place}");
                    // The text ends with the byte, too.
                    text.truncate(place + 1);
                    let length = if known { text.len() } else { place };
                    assert_eq!(address_length(&text), length, "{byte} at {place}");
                }
            }
        }
        assert_eq!(address_length(b""), 0);
    }

    #[test]
    fn a_picture_has_one_address_and_each_its_own() {
        let (a, b) = (picture("A"), picture("B"));
        let page = format!(r#"<img src="{a}"><img src="{b}"><img src="{a}">"#);
        let (html, addresses) = short(&page);
        let [first, second] = addresses.as_slice() else {
            panic!("{html}");
        };
        assert_eq!(html.matches(first.as_str()).count(), 2);
        assert_eq!(html.matches(second.as_str()).count(), 1);
        assert_eq!(short(&format!("<img src='{b}'>")).1, [second.as_str()]);
    }

    #[test]
    fn a_page_around_a_text_reads_its_pictures_from_the_text() {
        let a = picture("A");
        for (part, shortened) in [
            (format!(r#"<div><img src="{a}">Hello</div>"#), true),
            (format!("<p>I wrote {a} there</p>"), false),
            ("<p>Hello</p>".to_owned(), false),
        ] {
            let part: Arc<str> = part.into();
            let (before, after) = ("<body style=\"margin:8px 0\">", "</body>");
            let around = ScannedHtml::between(before, &part, after);
            let whole = ScannedHtml::new(&format!("{before}{part}{after}"));
            assert_eq!(around.bounded(), whole.bounded());
            assert_eq!(around.text(), whole.text());
            let pictures = around.pictures();
            assert_eq!(pictures.is_some(), shortened);
            assert!(pictures.is_none_or(|pictures| Arc::ptr_eq(&pictures.page, &part)));
        }
    }

    #[test]
    fn a_text_keeps_the_address_in_it() {
        let a = picture("A");
        for page in [
            format!(r#"<p>I wrote &lt;img src="{a}"&gt; there</p>"#),
            format!(r#"<pre>p {{ background: url({a}) }}</pre>"#),
            format!(r#"<p title=' src="{a}"'>x</p>"#),
            format!(r#"<img alt=" url({a})">"#),
            format!(r#"<textarea><img src="{a}"></textarea>"#),
            format!(r#"<a href="{a}">x</a>"#),
            format!(r#"<img src="{a}#part">"#),
            format!("<img src=\"{a}\r\n AAAA\">"),
            format!(r#"<img src="{}">"#, &a[..LONG]),
        ] {
            assert_eq!(short(&page), (page, Vec::new()));
        }
    }

    /// What is in a file counts as if it was in the page, too.
    #[test]
    fn a_page_reads_its_pictures_from_files_and_from_itself() {
        let (own, file) = (picture("A"), "data:image/png;picture=1-2,");
        let files = |address_len| {
            let picture = PictureFile {
                path: "picture".into(),
                len: 9,
                address_len,
                coming: None,
            };
            Arc::new(HashMap::from([(file.to_owned(), picture)]))
        };
        for own in ["", own.as_str()] {
            let page = format!(r#"<img src="{file}"><img src="{own}"><p>Hello</p>"#);
            let scanned = ScannedHtml::with_files(page.as_str().into(), page.len(), files(99));
            let (html, notice) = scanned.bounded();
            assert_eq!(notice, None);
            assert!(html.contains(file) && html.len() < 200);
            let pictures = scanned.pictures().unwrap();
            assert_eq!(pictures.file(file).unwrap().len, 9);
            assert!(pictures.file("data:image/png;picture=1-3,").is_none());
            assert!(pictures.address(file).is_none());
            assert_eq!(pictures.places.len(), usize::from(!own.is_empty()));
        }

        let page: Arc<str> = format!("<style>p{{background:url({file})}}</style><p>x</p>").into();
        let notice = |len, address_len| {
            let scanned = ScannedHtml::with_files(Arc::clone(&page), len, files(address_len));
            scanned.bounded().1
        };
        assert_eq!(notice(400_000, 400_000), None);
        assert!(notice(1_200_000, 1_200_000).is_some());
        let most = crate::email_document::MAX_HTML_BYTES;
        assert_eq!(notice(most, 99), None);
        assert!(notice(most + 1, 99).is_some());
    }

    #[test]
    fn a_style_sheet_counts_with_its_pictures() {
        let long = format!("data:image/png;base64,{}", "A".repeat(300 * 1024));
        let sheet = |pictures: usize| {
            let rule = format!("p{{background:url({long})}}");
            format!("<style>{}</style><p>Hello</p>", rule.repeat(pictures))
        };
        assert_eq!(ScannedHtml::new(&sheet(1)).bounded().1, None);
        let two = sheet(2);
        let two = ScannedHtml::new(&two);
        assert!(two.bounded().1.is_some());
        assert!(two.pictures().is_none());
    }
}
