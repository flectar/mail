//! Exercise the real composer document, clipboard, and mail codecs without
//! compiling the Slint application. Run with `--features compose-document`.
//! Set `FLECTAR_RTL_EML_DIR` to an empty directory to inspect the synthetic
//! messages in another mail client. No account or mail transport is involved.
#![allow(dead_code)]

#[path = "../../../src/compose_paste.rs"]
mod compose_paste;
#[path = "../../../src/compose_quote.rs"]
mod compose_quote;
#[path = "../../../src/email_document.rs"]
mod email_document;
#[path = "../../../src/rich_compose.rs"]
mod rich_compose;
#[path = "../../../src/text_search.rs"]
mod text_search;
#[path = "../../../src/word_diff.rs"]
mod word_diff;
