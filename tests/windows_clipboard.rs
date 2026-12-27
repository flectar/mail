//! Text on the Windows clipboard has CRLF line ends, and Slint's text has LF.

#[path = "../crates/i-slint-backend-winit/windows_clipboard.rs"]
mod windows_clipboard;

use windows_clipboard::{copied_text, pasted_text};

#[test]
fn pasted_text_ends_its_lines_with_lf() {
    assert_eq!(
        pasted_text("one\r\ntwo\r\n\r\nthree\rfour\r".to_owned()),
        "one\ntwo\n\nthree\nfour\n"
    );
    assert_eq!(pasted_text("one\ntwo".to_owned()), "one\ntwo");
}

#[test]
fn copied_text_ends_its_lines_with_crlf() {
    assert_eq!(
        copied_text("one\ntwo\n\nthree\n".to_owned()),
        "one\r\ntwo\r\n\r\nthree\r\n"
    );
    // A line end that already has its CR gets no second one.
    assert_eq!(
        copied_text("one\r\ntwo\rthree".to_owned()),
        "one\r\ntwo\r\nthree"
    );
    assert_eq!(copied_text("one line".to_owned()), "one line");
}
