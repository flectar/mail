//! What a file is, by its media type and otherwise its name. Mail's
//! attachments and the Files view sort files into the same kinds: a kind picks
//! a file's icon, and a file list names the file by it.

/// A media type without its parameters, in lower case: "text/plain" for
/// "Text/Plain; charset=utf-8".
pub(crate) fn media_essence(media: &str) -> String {
    media
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// A name and its extension, such as "Report" and ".pdf". Only a short
/// final suffix counts, so "version 1.2 final" has none.
pub(crate) fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot)
            if dot > 0
                && (2..=6).contains(&(name.len() - dot))
                && name[dot + 1..].chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            name.split_at(dot)
        }
        _ => (name, ""),
    }
}

/// A name's extension in lower case and without its dot, such as "pdf".
fn extension(name: &str) -> String {
    split_extension(name)
        .1
        .trim_start_matches('.')
        .to_ascii_lowercase()
}

/// What a file is, by its type and otherwise its name: pdf, document,
/// spreadsheet, presentation, image, video, audio, archive, code, calendar,
/// message or file. It picks the file's icon.
pub(crate) fn file_kind(name: &str, media: &str) -> &'static str {
    let extension = extension(name);
    let is = |types: &[&str], extensions: &[&str], families: &[&str]| {
        types.contains(&media)
            || families.iter().any(|family| media.starts_with(family))
            || extensions.contains(&extension.as_str())
    };
    if is(&["application/pdf"], &["pdf"], &[]) {
        "pdf"
    } else if is(
        &[
            "message/rfc822",
            "message/global",
            "application/vnd.ms-outlook",
        ],
        &["eml", "msg"],
        &[],
    ) {
        "message"
    } else if is(
        &[],
        &[
            "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff", "svg",
            "avif",
        ],
        &["image/"],
    ) {
        "image"
    } else if is(
        &[],
        &[
            "mp4", "mov", "m4v", "avi", "mkv", "webm", "wmv", "mpg", "mpeg", "3gp",
        ],
        &["video/"],
    ) {
        "video"
    } else if is(
        &[],
        &[
            "mp3", "wav", "m4a", "aac", "flac", "ogg", "oga", "opus", "wma", "aif", "aiff", "amr",
        ],
        &["audio/"],
    ) {
        "audio"
    } else if is(
        &["text/calendar", "application/ics"],
        &["ics", "ical", "vcs"],
        &[],
    ) {
        "calendar"
    } else if is(
        &[
            "text/csv",
            "text/tab-separated-values",
            "application/vnd.ms-excel",
            "application/vnd.oasis.opendocument.spreadsheet",
            "application/vnd.apple.numbers",
        ],
        &[
            "xls", "xlsx", "xlsm", "xlsb", "ods", "csv", "tsv", "numbers",
        ],
        &["application/vnd.openxmlformats-officedocument.spreadsheetml"],
    ) {
        "spreadsheet"
    } else if is(
        &[
            "application/vnd.ms-powerpoint",
            "application/vnd.oasis.opendocument.presentation",
            "application/vnd.apple.keynote",
        ],
        &["ppt", "pptx", "pps", "ppsx", "odp", "key"],
        &["application/vnd.openxmlformats-officedocument.presentationml"],
    ) {
        "presentation"
    } else if is(
        &[
            "application/msword",
            "application/rtf",
            "text/rtf",
            "text/plain",
            "text/markdown",
            "application/vnd.oasis.opendocument.text",
            "application/vnd.apple.pages",
            "application/epub+zip",
        ],
        &["doc", "docx", "odt", "rtf", "txt", "md", "pages", "epub"],
        &["application/vnd.openxmlformats-officedocument.wordprocessingml"],
    ) {
        "document"
    } else if is(
        &[
            "application/zip",
            "application/x-zip-compressed",
            "application/vnd.rar",
            "application/x-rar-compressed",
            "application/x-7z-compressed",
            "application/x-tar",
            "application/gzip",
            "application/x-gzip",
            "application/x-bzip2",
            "application/x-xz",
            "application/zstd",
        ],
        &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst"],
        &[],
    ) {
        "archive"
    } else if is(
        &[
            "application/json",
            "application/xml",
            "text/xml",
            "text/html",
            "text/css",
            "text/javascript",
            "application/javascript",
            "application/x-sh",
        ],
        &[
            "json", "xml", "html", "htm", "css", "js", "ts", "py", "rs", "go", "java", "c", "cpp",
            "h", "sh", "yml", "yaml", "toml", "sql",
        ],
        &[],
    ) {
        "code"
    } else {
        "file"
    }
}

/// The documents [`file_kind`] knows by an extension that have a name of
/// their own. Any other document a server calls plain text is named as that.
const NAMED_DOCUMENTS: [&str; 7] = ["doc", "docx", "odt", "rtf", "md", "pages", "epub"];

/// How a file list names what a file is: a kind `FileWords.kind` has words
/// for in ui/file-words.slint, and the format's own name where those words
/// leave room for one, as "PNG" in "PNG image". The kinds are [`file_kind`]'s,
/// and "text" for plain text, which is named whole as a PDF, a message and a
/// calendar are.
pub(crate) fn named_kind(name: &str, media: &str) -> (&'static str, String) {
    let extension = extension(name);
    match file_kind(name, media) {
        kind @ ("pdf" | "message" | "calendar") => (kind, String::new()),
        "document"
            if extension == "txt"
                || (media == "text/plain" && !NAMED_DOCUMENTS.contains(&extension.as_str())) =>
        {
            ("text", String::new())
        }
        kind => (kind, format_name(&extension, media)),
    }
}

/// A format's own name: the one it goes by where that isn't its extension,
/// and otherwise the extension in capitals, as file managers name the formats
/// they have no name for. A file without an extension gets the name its media
/// type gives the format. Empty when neither names one.
fn format_name(extension: &str, media: &str) -> String {
    let format = if extension.is_empty() {
        media_format(media)
    } else {
        extension
    };
    match format {
        "doc" | "docx" | "msword" => "Word".into(),
        "xls" | "xlsx" | "xlsm" | "xlsb" => "Excel".into(),
        "ppt" | "pptx" | "pps" | "ppsx" => "PowerPoint".into(),
        "md" | "markdown" => "Markdown".into(),
        "htm" => "HTML".into(),
        "jpg" => "JPEG".into(),
        "tif" => "TIFF".into(),
        // A number alone, as after the dot of "version 1.2", names no
        // format, and neither do a media type's longer words.
        _ if format.len() > 5 || !format.bytes().any(|byte| byte.is_ascii_alphabetic()) => {
            String::new()
        }
        _ => format.to_ascii_uppercase(),
    }
}

/// What a media type calls its format: "png" in "image/png", "tar" in
/// "application/x-tar" and "svg" in "image/svg+xml". Nothing for a type that
/// names no format, such as "application/octet-stream" or a vendor's.
fn media_format(media: &str) -> &str {
    let subtype = media.split_once('/').map_or("", |(_, subtype)| subtype);
    let format = subtype
        .strip_prefix("x-")
        .unwrap_or(subtype)
        .split('+')
        .next()
        .unwrap_or("");
    if format.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        format
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_kinds_follow_the_type_then_the_name() {
        for (name, media, kind) in [
            ("Joel-Solano-CV.pdf", "application/octet-stream", "pdf"),
            ("scan", "application/pdf", "pdf"),
            ("photo.HEIC", "", "image"),
            (
                "budget.xlsx",
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "spreadsheet",
            ),
            ("totals.csv", "text/csv", "spreadsheet"),
            ("deck.key", "", "presentation"),
            ("letter.docx", "", "document"),
            ("notes.txt", "text/plain", "document"),
            ("book.epub", "application/epub+zip", "document"),
            ("site.zip", "application/zip", "archive"),
            ("invite.ics", "text/calendar", "calendar"),
            ("Original message.eml", "message/rfc822", "message"),
            ("thread.EML", "application/octet-stream", "message"),
            ("Forwarded message.eml", "message/global", "message"),
            (
                "Quarterly numbers.msg",
                "application/vnd.ms-outlook",
                "message",
            ),
            ("note.MSG", "application/octet-stream", "message"),
            ("clip.mov", "video/quicktime", "video"),
            ("memo.m4a", "", "audio"),
            ("config.json", "application/json", "code"),
            ("data.bin", "application/octet-stream", "file"),
        ] {
            assert_eq!(file_kind(name, media), kind, "{name} ({media})");
        }
    }

    #[test]
    fn media_types_lose_their_parameters_and_case() {
        assert_eq!(media_essence("Text/Plain; charset=utf-8"), "text/plain");
        assert_eq!(media_essence(" application/pdf "), "application/pdf");
        assert_eq!(media_essence(""), "");
    }

    #[test]
    fn file_lists_name_a_kind_and_its_format() {
        for (name, media, kind, format) in [
            // Named whole.
            ("Launch plan.pdf", "application/pdf", "pdf", ""),
            ("scan", "application/pdf", "pdf", ""),
            ("Original message.eml", "message/rfc822", "message", ""),
            ("invite.ics", "text/calendar", "calendar", ""),
            ("Project brief.txt", "text/plain", "text", ""),
            ("notes.txt", "application/octet-stream", "text", ""),
            ("README", "text/plain", "text", ""),
            ("build.log", "text/plain", "text", ""),
            // By the name the format goes by.
            ("Release notes.md", "text/markdown", "document", "Markdown"),
            ("Release notes.md", "text/plain", "document", "Markdown"),
            ("notes.markdown", "text/markdown", "document", "Markdown"),
            ("letter.docx", "", "document", "Word"),
            ("letter", "application/msword", "document", "Word"),
            (
                "budget.xlsx",
                "application/octet-stream",
                "spreadsheet",
                "Excel",
            ),
            ("deck.pptx", "", "presentation", "PowerPoint"),
            ("photo.JPG", "image/jpeg", "image", "JPEG"),
            ("scan.tif", "image/tiff", "image", "TIFF"),
            ("index.htm", "text/html", "code", "HTML"),
            // By the extension, in capitals.
            ("Inbox concepts.png", "image/png", "image", "PNG"),
            ("photo.heic", "", "image", "HEIC"),
            (
                "letter.odt",
                "application/vnd.oasis.opendocument.text",
                "document",
                "ODT",
            ),
            ("totals.csv", "text/csv", "spreadsheet", "CSV"),
            ("site.zip", "application/zip", "archive", "ZIP"),
            ("backup.tar.gz", "application/gzip", "archive", "GZ"),
            ("clip.mov", "video/quicktime", "video", "MOV"),
            ("memo.m4a", "", "audio", "M4A"),
            ("config.json", "application/json", "code", "JSON"),
            ("data.bin", "application/octet-stream", "file", "BIN"),
            // By the media type, for a name without an extension.
            ("photo", "image/png", "image", "PNG"),
            ("drawing", "image/svg+xml", "image", "SVG"),
            ("backup", "application/x-tar", "archive", "TAR"),
            ("clip", "video/quicktime", "video", ""),
            ("sheet", "application/vnd.ms-excel", "spreadsheet", ""),
            // Neither says.
            ("data", "application/octet-stream", "file", ""),
            ("Makefile", "", "file", ""),
            (".bashrc", "", "file", ""),
            ("version 1.2", "", "file", ""),
        ] {
            assert_eq!(
                named_kind(name, media),
                (kind, format.to_owned()),
                "{name} ({media})"
            );
        }
    }
}
