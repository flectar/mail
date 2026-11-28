//! The HTML half of the system clipboard, cached for the application thread.
//!
//! Reading the system pasteboard can stall on a cross-device clipboard, so the
//! host reads it on its own UI thread and hands the HTML here. Slint only
//! reads this cache.

use std::sync::Mutex;
#[cfg(target_env = "ohos")]
use std::sync::OnceLock;

/// Clipboard HTML larger than this pastes as plain text; it matches
/// `compose_paste::MAX_HTML_BYTES`.
const MAX_HTML_BYTES: usize = 4 << 20;

/// Thread-safe cache of the clipboard's HTML.
#[derive(Default)]
struct ClipboardHtml {
    html: Mutex<Option<String>>,
}

impl ClipboardHtml {
    fn set(&self, html: Option<String>) {
        let html = html.filter(|html| !html.is_empty() && html.len() <= MAX_HTML_BYTES);
        if let Ok(mut cached) = self.html.lock() {
            *cached = html;
        }
    }

    fn get(&self) -> Option<String> {
        self.html.lock().ok().and_then(|cached| cached.clone())
    }
}

#[cfg(target_env = "ohos")]
static CACHE: OnceLock<ClipboardHtml> = OnceLock::new();

#[cfg(target_env = "ohos")]
fn cache() -> &'static ClipboardHtml {
    CACHE.get_or_init(ClipboardHtml::default)
}

/// Replace the cached HTML. Empty or oversized HTML clears it.
#[cfg(target_env = "ohos")]
pub fn set_clipboard_html(html: Option<String>) {
    cache().set(html);
}

/// The cached HTML, or `None` when the clipboard holds none.
#[cfg(target_env = "ohos")]
pub(crate) fn clipboard_html() -> Option<String> {
    cache().get()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_round_trips_and_clears() {
        let cache = ClipboardHtml::default();
        cache.set(Some("<b>hello</b>".to_owned()));
        assert_eq!(cache.get().as_deref(), Some("<b>hello</b>"));

        cache.set(Some(String::new()));
        assert_eq!(cache.get(), None);

        cache.set(None);
        assert_eq!(cache.get(), None);
    }

    #[test]
    fn oversized_html_is_dropped() {
        let cache = ClipboardHtml::default();
        cache.set(Some("<b>small</b>".to_owned()));
        assert_eq!(cache.get().as_deref(), Some("<b>small</b>"));

        cache.set(Some("x".repeat(MAX_HTML_BYTES + 1)));
        assert_eq!(cache.get(), None);
    }
}
