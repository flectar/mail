//! Tracking taken out of the links in mail (#257): the parameters senders
//! add to track clicks go before a link shows, copies or opens, unless
//! Settings keeps them.

use std::borrow::Cow;
use std::cell::Cell;

thread_local! {
    /// Settings → General → Remove tracking from links, which starts on.
    static ENABLED: Cell<bool> = const { Cell::new(true) };
}

/// Take tracking out of links, or keep it, as Settings says.
pub(crate) fn set_enabled(enabled: bool) {
    ENABLED.set(enabled);
}

/// `url` as the reader shows, copies and opens it.
pub(crate) fn shown(url: &str) -> Cow<'_, str> {
    if ENABLED.get() {
        flectar_mail_core::message_links::without_tracking(url)
    } else {
        Cow::Borrowed(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_lose_tracking_unless_settings_keeps_it() {
        let link = "https://example.com/?utm_source=news&id=7";
        assert_eq!(shown(link), "https://example.com/?id=7");
        set_enabled(false);
        assert_eq!(shown(link), link);
        set_enabled(true);
        assert_eq!(shown(link), "https://example.com/?id=7");
    }
}
