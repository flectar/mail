//! Whether the app is in front of the user, for work that must not run while
//! the system only woke the app for a moment: a check for new mail in the
//! background, or a button on a notification (#677).

use std::sync::LazyLock;
use tokio::sync::watch;

/// One for the process, as the system tells of the app and not of a mail
/// store, and can do so before a store opens. Where the system wakes the app
/// in the background, the app is in front only after its host says so.
/// Everywhere else it always counts as in front.
static IN_FRONT: LazyLock<watch::Sender<bool>> =
    LazyLock::new(|| watch::channel(cfg!(not(background_checks))).0);

/// The app came to the front, or left it.
pub fn set_in_front(in_front: bool) {
    IN_FRONT.send_if_modified(|current| std::mem::replace(current, in_front) != in_front);
}

/// Follows whether the app is in front.
pub(crate) fn watch() -> watch::Receiver<bool> {
    IN_FRONT.subscribe()
}
