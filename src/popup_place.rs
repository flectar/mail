//! Where the popup is that a menu opens from. What is in a popup only knows its place there,
//! while the system's menus, and the ones with a second menu beside them, go by the window.

use i_slint_core::window::{PopupWindowLocation, WindowInner, WindowKind};
use slint::{ComponentHandle, LogicalPosition};

/// Answers with the place of the popup on top, which has all of the input while it is open, or
/// with the window's corner without one.
pub(crate) fn on_top<W: ComponentHandle + 'static>(
    window: &W,
) -> impl Fn() -> LogicalPosition + use<W> {
    let window = window.as_weak();
    move || {
        window
            .upgrade()
            .and_then(|window| {
                let popups = WindowInner::from_pub(window.window()).active_popups();
                let mut popups = popups.iter().rev();
                match popups
                    .find(|popup| !matches!(popup.window_kind, WindowKind::ToolTip))?
                    .location
                {
                    PopupWindowLocation::ChildWindow(place) => {
                        Some(LogicalPosition::new(place.x, place.y))
                    }
                    PopupWindowLocation::TopLevel(_) => None,
                }
            })
            .unwrap_or_default()
    }
}
