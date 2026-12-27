//! An attachment as it comes from its server, on its way into the cache.

use crate::error::Result;
use std::path::Path;
use tempfile::TempPath;

/// The content of an attachment.
#[derive(Debug)]
pub(crate) enum FetchedAttachment {
    Bytes(Vec<u8>),
    /// All of it, in a temporary file of the attachment's cache directory.
    /// The file goes when this is dropped, unless it became the attachment.
    File(TempPath),
}

impl From<Vec<u8>> for FetchedAttachment {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl FetchedAttachment {
    /// Decodes an attachment's MIME section out of the server's answer, which
    /// holds it once already: straight into a file in `dir` where the section
    /// allows it, and otherwise in memory.
    pub(super) fn decode(dir: &Path, mime_header: &[u8], encoded_body: &[u8]) -> Result<Self> {
        match Self::to_file(dir, mime_header, encoded_body) {
            Ok(Some(file)) => return Ok(Self::File(file)),
            Ok(None) => {}
            Err(error) => tracing::debug!(%error, "attachment not decoded into a file"),
        }
        crate::mime::decode_attachment_section(mime_header, encoded_body).map(Self::Bytes)
    }

    fn to_file(
        dir: &Path,
        mime_header: &[u8],
        encoded_body: &[u8],
    ) -> std::io::Result<Option<TempPath>> {
        let Some(section) = crate::mime::PlainSection::of(mime_header, encoded_body) else {
            return Ok(None);
        };
        std::fs::create_dir_all(dir)?;
        let mut file = crate::file_io::partial_file(dir)?;
        Ok(section
            .write_to(file.as_file_mut())?
            .then(|| file.into_temp_path()))
    }

    /// Makes this the file at `path`, in one step.
    pub(crate) async fn store(self, path: &Path) -> Result<()> {
        const CONTEXT: &str = "attachment cache";
        match self {
            Self::Bytes(bytes) => crate::file_io::write_atomic(path, &bytes, CONTEXT).await,
            Self::File(file) => crate::file_io::publish(file, path, CONTEXT).await,
        }
    }

    #[cfg(test)]
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::File(file) => std::fs::read(file).unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PDF: &[u8] = b"Content-Type: application/pdf\r\n\
        Content-Transfer-Encoding: base64\r\n\r\n";

    fn names(dir: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        entries
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect()
    }

    /// Until it's stored, the file has the name of an unfinished one, and it
    /// goes when nobody takes it.
    #[tokio::test]
    async fn only_a_stored_file_has_the_attachments_name() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("7");
        let path = dir.join("plan.pdf");

        let fetched = FetchedAttachment::decode(&dir, PDF, b"cGxh\r\nbg==\r\n").unwrap();
        assert!(matches!(fetched, FetchedAttachment::File(_)));
        let waiting = names(&dir);
        assert_eq!(waiting.len(), 1, "{waiting:?}");
        assert!(waiting[0].starts_with('.') && waiting[0].ends_with(".partial"));
        drop(fetched);
        assert!(names(&dir).is_empty());

        for content in [&b"cGxhbg=="[..], b"UGxhbg=="] {
            let fetched = FetchedAttachment::decode(&dir, PDF, content).unwrap();
            fetched.store(&path).await.unwrap();
            assert_eq!(names(&dir), ["plan.pdf"]);
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"Plan");
    }

    /// Content that turns out broken after the first pieces leaves no file,
    /// and comes as the parser reads it.
    #[test]
    fn a_broken_section_leaves_no_file() {
        let root = tempfile::tempdir().unwrap();
        let mut body = b"QUJD".repeat(100_000);
        body.extend_from_slice(b"*QUJD");
        let fetched = FetchedAttachment::decode(root.path(), PDF, &body).unwrap();
        assert!(matches!(fetched, FetchedAttachment::Bytes(_)));
        assert!(names(root.path()).is_empty());
        assert_eq!(fetched.into_bytes(), body);
    }

    /// Without a place for the file, the attachment still comes.
    #[test]
    fn a_directory_that_cant_be_made_leaves_the_bytes() {
        let root = tempfile::tempdir().unwrap();
        let taken = root.path().join("taken");
        std::fs::write(&taken, b"x").unwrap();
        let fetched = FetchedAttachment::decode(&taken, PDF, b"cGxhbg==").unwrap();
        assert_eq!(fetched.into_bytes(), b"plan");
    }
}
