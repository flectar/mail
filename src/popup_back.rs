//! Back closes a menu or another popup first, as a tap outside it does
//! (#1055).
//!
//! Android's back reaches the app as a close request once the open menu has
//! let its key pass, and a mouse's back button is caught before the window
//! sees the press. Both went straight to the app's step back, which knows
//! nothing of popups, so the menu stayed open over the screen it stepped
//! back from.

use i_slint_core::items::PopupClosePolicy;
use i_slint_core::window::{WindowInner, WindowKind};

/// Closes the popup on top of the window, as a tap outside it does, and says
/// whether there was one. The focus goes back to where it was before the
/// popup opened. A menu closes from any of its pages, as Android's menus
/// close from a submenu. Tooltips, which take no input, and popups that only
/// the app closes stay.
pub(crate) fn close_top_popup(window: &slint::Window) -> bool {
    let inner = WindowInner::from_pub(window);
    let popup_id = {
        let popups = inner.active_popups();
        let Some(popup) = popups
            .iter()
            .rev()
            .find(|popup| !matches!(popup.window_kind, WindowKind::ToolTip))
        else {
            return false;
        };
        if matches!(popup.close_policy, PopupClosePolicy::NoAutoClose) {
            return false;
        }
        popup.popup_id
    };
    inner.close_popup(popup_id);
    true
}

/// Whether a menu or another popup is open over the window. Tooltips don't
/// count.
pub(crate) fn popup_open(window: &slint::Window) -> bool {
    WindowInner::from_pub(window)
        .active_popups()
        .iter()
        .any(|popup| !matches!(popup.window_kind, WindowKind::ToolTip))
}
