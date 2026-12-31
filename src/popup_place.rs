//! Where the popup is that a menu opens from. What is in a popup only knows its place there,
//! while the system's menus, and the ones with a second menu beside them, go by the window.

use i_slint_core::item_tree::ItemRc;
use i_slint_core::mirroring::is_right_to_left;
use i_slint_core::window::{PopupWindowLocation, WindowInner, WindowKind};
use slint::{ComponentHandle, LogicalPosition};

/// Answers with the place of the popup on top, which has all of the input while it is open, or
/// with the window's corner without one. It counts from the side the interface starts at.
pub(crate) fn on_top<W: ComponentHandle + 'static>(
    window: &W,
) -> impl Fn() -> LogicalPosition + use<W> {
    let window = window.as_weak();
    move || {
        window
            .upgrade()
            .and_then(|window| {
                let window = window.window();
                let popups = WindowInner::from_pub(window).active_popups();
                let popup = popups
                    .iter()
                    .rev()
                    .find(|popup| !matches!(popup.window_kind, WindowKind::ToolTip))?;
                match popup.location {
                    PopupWindowLocation::ChildWindow(place) => {
                        let x = if is_right_to_left() {
                            let popup = ItemRc::new_root(popup.component.clone());
                            let window = window.size().to_logical(window.scale_factor());
                            window.width - place.x - popup.geometry().width()
                        } else {
                            place.x
                        };
                        Some(LogicalPosition::new(x, place.y))
                    }
                    PopupWindowLocation::TopLevel(_) => None,
                }
            })
            .unwrap_or_default()
    }
}
