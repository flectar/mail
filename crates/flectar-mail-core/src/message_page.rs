//! A message's page as the reader holds it, with the pictures of its
//! attachments left in their files.
//!
//! In the page a short address stands for each of them. Whoever needs the page
//! with its pictures in it asks [`Core::whole_page`], which reads the files.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use base64::Engine;

use crate::error::{CoreError, Result};
use crate::pictures::{Arrival, Arrived};
use crate::{Core, MAX_INLINE_CID_BYTES_PER_IMAGE};

const START: &str = "data:image/";
/// No short address is longer than this, in bytes.
const LONGEST: usize = 128;

/// Makes the short addresses. A sender doesn't know it, so no message can hold
/// one. An address stays the same as long as the app runs, by which the reader
/// tells that a message that loads again is the same.
static KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// A picture that a page has a short address for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureFile {
    pub attachment_id: i64,
    /// The Content-ID that the message itself names it by.
    pub content_id: String,
    /// A plain `image/` type.
    pub mime_type: String,
    /// How many bytes the file has. One with another length isn't it any more.
    pub len: usize,
    /// Empty for one that is still coming, and for one that couldn't be had.
    pub path: PathBuf,
    /// For one that isn't here yet, which has no path, and the length and the
    /// type that its message gives it.
    pub coming: Option<Arrival>,
}

impl PictureFile {
    /// Whether it couldn't be had. The page keeps its place, where the reader
    /// says so, and has another address for it than while it was coming.
    pub(crate) fn is_lost(&self) -> bool {
        self.coming.is_none() && self.path.as_os_str().is_empty()
    }

    /// How long the address is that holds the picture itself.
    pub fn whole_len(&self) -> usize {
        let encoded = base64::encoded_len(self.len, true).unwrap_or(usize::MAX);
        encoded.saturating_add("data:;base64,".len() + self.mime_type.len())
    }

    /// The address for it in a page. It is another one for another file, so that
    /// the reader takes the page with a file that was fetched again for a new one.
    pub(crate) fn short_address(&self) -> String {
        let file = (&self.path, self.len, &self.mime_type);
        let number = KEY.hash_one((self.attachment_id, file, self.is_lost()));
        format!(
            "data:{};picture={number:016x}-{:x},",
            self.mime_type, self.len
        )
    }
}

/// Writes the address that holds the picture `bytes` itself.
fn write_whole(page: &mut String, mime_type: &str, bytes: &[u8]) {
    page.push_str("data:");
    page.push_str(mime_type);
    page.push_str(";base64,");
    base64::engine::general_purpose::STANDARD.encode_string(bytes, page);
}

/// Writes how the message itself names a picture.
fn write_name(page: &mut String, file: &PictureFile) {
    page.push_str("cid:");
    page.push_str(&file.content_id);
}

/// The files of a page's pictures, by the short addresses in it. Only the core
/// makes one, so a page can't name a file.
pub type PictureFiles = Arc<HashMap<String, PictureFile>>;

/// See the top of this file. One without files is just its HTML.
#[derive(Debug, Clone)]
pub struct MessagePage {
    short: Arc<str>,
    files: PictureFiles,
    whole_len: usize,
}

impl MessagePage {
    pub fn new(short: Arc<str>, files: PictureFiles) -> Self {
        let (names, pictures) =
            places(&short, &files).fold((0, 0_usize), |(names, pictures), (place, file)| {
                (
                    names + place.len(),
                    pictures.saturating_add(file.whole_len()),
                )
            });
        // A tiny picture's own address can be shorter than its short one.
        let whole_len = (short.len() - names).saturating_add(pictures);
        Self {
            short,
            files,
            whole_len,
        }
    }

    /// The page with its short addresses: to lay out, or to take its text.
    pub fn short(&self) -> &Arc<str> {
        &self.short
    }

    pub fn files(&self) -> &PictureFiles {
        &self.files
    }

    /// How many bytes [`Core::whole_page`] has, by what the message says of the
    /// pictures that were still coming.
    pub fn whole_len(&self) -> usize {
        self.whole_len
    }

    /// The page as it names its pictures in the message, for when they can't be
    /// had.
    pub fn without_pictures(&self) -> String {
        let mut page = String::with_capacity(self.short.len());
        self.write(&mut page, |page, _, file| write_name(page, file));
        page
    }

    /// The page with its pictures in it, each a type and bytes in `pictures` by
    /// its address. One that isn't there is named as in the message.
    fn filled(&self, pictures: &HashMap<String, (String, Vec<u8>)>) -> String {
        let mut page = String::with_capacity(self.whole_len);
        self.write(&mut page, |page, address, file| {
            match pictures.get(address) {
                Some((mime_type, bytes)) => write_whole(page, mime_type, bytes),
                None => write_name(page, file),
            }
        });
        page
    }

    /// Writes the page, and `picture` what it has for each short address.
    fn write(&self, page: &mut String, picture: impl Fn(&mut String, &str, &PictureFile)) {
        let mut copied = 0;
        for (place, file) in places(&self.short, &self.files) {
            page.push_str(&self.short[copied..place.start]);
            picture(page, &self.short[place.clone()], file);
            copied = place.end;
        }
        page.push_str(&self.short[copied..]);
    }
}

impl From<Arc<str>> for MessagePage {
    fn from(html: Arc<str>) -> Self {
        Self::new(html, PictureFiles::default())
    }
}

impl From<String> for MessagePage {
    fn from(html: String) -> Self {
        Self::from(Arc::<str>::from(html))
    }
}

impl From<&str> for MessagePage {
    fn from(html: &str) -> Self {
        Self::from(Arc::<str>::from(html))
    }
}

/// Where `page` has the addresses of `files`, and which file each stands for.
fn places<'a>(
    page: &'a str,
    files: &'a HashMap<String, PictureFile>,
) -> impl Iterator<Item = (Range<usize>, &'a PictureFile)> {
    let page = if files.is_empty() { "" } else { page };
    page.match_indices(START).filter_map(|(start, _)| {
        let address = &page.as_bytes()[start..];
        let address = &address[..address.len().min(LONGEST)];
        let end = start + address.iter().position(|&byte| byte == b',')? + 1;
        Some((start..end, files.get(&page[start..end])?))
    })
}

/// The length of the file at `path`, and the type to show it with as an image,
/// which a part of the generic type `mime_type` has in its first bytes. None for
/// one that is no image.
pub(crate) async fn look(
    path: &str,
    mime_type: Option<String>,
) -> io::Result<(usize, Option<String>)> {
    let path = PathBuf::from(path);
    let look = move || {
        let file = File::open(path)?;
        let len = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
        let mut start = Vec::with_capacity(16);
        file.take(16).read_to_end(&mut start)?;
        let shown = crate::mime::shown_image_type(mime_type.as_deref(), &start);
        Ok((len, shown))
    };
    tokio::task::spawn_blocking(look).await?
}

/// `html` with short addresses for `files`, the attachments that its addresses
/// stand for and the files by those. One that pages have an address for already
/// comes with that. With `mark`, each image names its attachment.
pub(crate) async fn with_files(
    html: String,
    files: Vec<(PictureFile, Option<String>)>,
    mark: bool,
) -> (String, HashSet<i64>, PictureFiles) {
    let html = Arc::new(html);
    let read = Arc::clone(&html);
    let made = tokio::task::spawn_blocking(move || {
        // Of files that share a Content-ID the last one is shown.
        let mut by_id = HashMap::new();
        for (file, address) in files {
            by_id.insert(file.content_id.clone(), (file, address));
        }
        let mut files: Vec<_> = by_id.into_values().collect();
        files.sort_by_key(|(file, _)| file.attachment_id);
        let mut addresses = HashMap::with_capacity(files.len());
        let mut by_address: HashMap<String, PictureFile> = HashMap::with_capacity(files.len());
        for (file, address) in files {
            // A long conversation has the same logo many times, which the
            // reader then decodes and holds once.
            let same = || {
                let same = by_address.iter().find(|(_, other)| {
                    (other.len, &other.mime_type) == (file.len, &file.mime_type)
                        && same_bytes(&other.path, &file.path).unwrap_or(false)
                });
                same.map(|(address, _)| address.clone())
            };
            let address = address
                .or_else(same)
                .unwrap_or_else(|| file.short_address());
            let named = (address.clone(), file.attachment_id);
            addresses.insert(file.content_id.clone(), named);
            by_address.entry(address).or_insert(file);
        }
        let (html, mut shown) =
            crate::mime::rewrite_cid_src_with_addresses(&read, &addresses, mark);
        // Those are still listed as files.
        for file in by_address.values().filter(|file| file.is_lost()) {
            shown.remove(&file.attachment_id);
        }
        (html, shown, Arc::new(by_address))
    });
    made.await.unwrap_or_else(|_| {
        let html = Arc::try_unwrap(html).unwrap_or_else(|html| (*html).clone());
        (html, HashSet::new(), PictureFiles::default())
    })
}

/// Whether two files hold the same.
fn same_bytes(one: &Path, other: &Path) -> io::Result<bool> {
    let (mut one, mut other) = (
        BufReader::new(File::open(one)?),
        BufReader::new(File::open(other)?),
    );
    loop {
        let (left, right) = (one.fill_buf()?, other.fill_buf()?);
        let length = left.len().min(right.len());
        if length == 0 {
            return Ok(left.len() == right.len());
        }
        if left[..length] != right[..length] {
            return Ok(false);
        }
        one.consume(length);
        other.consume(length);
    }
}

impl Core {
    /// `page` with its pictures in it, byte for byte as [`Core::get_body`] gives
    /// it, once those that are still coming are here. A file that is gone, or is
    /// another one by now, is fetched again. An error when that fails, as nothing would tell that a picture is missing.
    /// One that the page shows as lost is left out.
    pub async fn whole_page(&self, page: &MessagePage) -> Result<Arc<str>> {
        if page.files.is_empty() {
            return Ok(Arc::clone(&page.short));
        }
        let mut pictures = HashMap::with_capacity(page.files.len());
        for (address, file) in page.files.iter().filter(|(_, file)| !file.is_lost()) {
            pictures.insert(address.clone(), self.whole_picture(file).await?);
        }
        let page = page.clone();
        // Encoding large pictures takes the processor for a while.
        tokio::task::spawn_blocking(move || page.filled(&pictures).into())
            .await
            .map_err(|error| CoreError::Other(error.to_string()))
    }

    /// The type of a page's picture, and its bytes.
    async fn whole_picture(&self, file: &PictureFile) -> Result<(String, Vec<u8>)> {
        let missing = || CoreError::NotFound("a picture of the message".into());
        let Arrived {
            path,
            len,
            mime_type,
        } = match &file.coming {
            Some(coming) => coming.clone().wait().await.ok_or_else(missing)?,
            None => Arrived {
                path: file.path.clone(),
                len: file.len,
                mime_type: file.mime_type.clone(),
            },
        };
        let read = async |path: &Path| {
            let bytes =
                crate::file_io::read(path, MAX_INLINE_CID_BYTES_PER_IMAGE, "inline image").await;
            bytes.ok().filter(|bytes| bytes.len() == len)
        };
        if let Some(bytes) = read(&path).await {
            return Ok((mime_type, bytes));
        }
        let path = PathBuf::from(self.get_attachment(file.attachment_id).await?);
        let bytes = read(&path).await.ok_or_else(missing)?;
        Ok((mime_type, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;

    fn file(dir: &Path, id: i64, bytes: &[u8]) -> PictureFile {
        let path = dir.join(id.to_string());
        std::fs::write(&path, bytes).unwrap();
        PictureFile {
            attachment_id: id,
            content_id: format!("{id}@x"),
            mime_type: "image/png".into(),
            len: bytes.len(),
            path,
            coming: None,
        }
    }

    fn address(number: usize) -> String {
        format!("data:image/png;picture={number:016x}-3,")
    }

    async fn core(dir: &Path) -> Core {
        Core::start_mail_ui(Paths::for_tests(dir)).await.unwrap()
    }

    #[tokio::test]
    async fn a_whole_page_has_its_pictures_wherever_it_names_them() {
        let temp = tempfile::tempdir().unwrap();
        let core = core(temp.path()).await;
        let files = HashMap::from([
            (address(1), file(temp.path(), 1, b"one")),
            (address(2), file(temp.path(), 2, b"other")),
        ]);
        let text = |one: &str, two: &str, unknown: &str| {
            format!(
                "<img src=\"{one}\" data-attachment=\"1\"><p style=\"background:url({two})\">é\
                 data:image/ data:image/png;base64,AA {unknown}</p><img src='{one}'>data:image/"
            )
        };
        let short = text(&address(1), &address(2), &address(3));
        let page = MessagePage::new(short.as_str().into(), Arc::new(files));
        let whole = text(
            "data:image/png;base64,b25l",
            "data:image/png;base64,b3RoZXI=",
            &address(3),
        );
        assert_eq!(&*core.whole_page(&page).await.unwrap(), whole);
        assert_eq!(page.whole_len(), whole.len());
        assert_eq!(&**page.short(), short);
        assert_eq!(
            page.without_pictures(),
            text("cid:1@x", "cid:2@x", &address(3))
        );
    }

    #[tokio::test]
    async fn a_page_without_files_is_its_html() {
        let temp = tempfile::tempdir().unwrap();
        let core = core(temp.path()).await;
        let html: Arc<str> = format!("<img src=\"{}\">", address(1)).into();
        let page = MessagePage::from(Arc::clone(&html));
        assert_eq!(page.whole_len(), html.len());
        assert!(Arc::ptr_eq(&core.whole_page(&page).await.unwrap(), &html));
    }

    #[tokio::test]
    async fn a_picture_that_can_not_be_had_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let core = core(temp.path()).await;
        for (id, change) in [(1, None), (2, Some(&b"longer"[..])), (3, Some(b""))] {
            let picture = file(temp.path(), id, b"one");
            match change {
                Some(bytes) => std::fs::write(&picture.path, bytes).unwrap(),
                None => std::fs::remove_file(&picture.path).unwrap(),
            }
            let files = HashMap::from([(address(1), picture)]);
            let page = MessagePage::new(address(1).into(), Arc::new(files));
            assert!(core.whole_page(&page).await.is_err(), "{id}");
        }
    }
}
