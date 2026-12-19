//! What a file is, by its media type and otherwise its name. A kind picks a
//! file's icon.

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
}
