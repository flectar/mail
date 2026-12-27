//! Text on the Windows clipboard ends its lines with CRLF, as the system's
//! standard clipboard formats have it, and Slint's text ends them with LF.
//! Pasted text otherwise kept a CR at the end of each line, and copied text
//! came without the CRs that Windows apps expect.

/// `text` from the clipboard with LF line ends: one for each CRLF, and one for
/// each CR on its own.
pub(crate) fn pasted_text(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

/// `text` for the clipboard with CRLF line ends.
pub(crate) fn copied_text(text: String) -> String {
    if text.contains(['\r', '\n']) {
        pasted_text(text).replace('\n', "\r\n")
    } else {
        text
    }
}
