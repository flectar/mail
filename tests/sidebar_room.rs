//! The sidebar shows from the start where a list and a message keep the room they need beside
//! it. In a look with larger parts that is only so in a window a little wider than the
//! narrowest with panes side by side (ui/components/sidebar-pane.slint).

use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::rc::Rc;

macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                import { SidebarPane, SidebarRoom } from "../ui/components/sidebar-pane.slint";
                import { LayoutMetrics, RailMetrics } from "../ui/design-system.slint";

                export component Panes inherits Window {
                    out property <bool> fits: SidebarPane.fits;
                    // What the rail leaves, as in ui/app.slint.
                    SidebarRoom {
                        room: root.width - (RailMetrics.in-switcher ? 0px : LayoutMetrics.product-rail-width);
                    }
                }
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows");
look!(apple, "ui/looks/apple");
look!(material, "ui/looks/material");

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// The narrowest window with panes side by side in which it fits.
macro_rules! fits_from {
    ($look:ident) => {{
        let ui = $look::Panes::new().unwrap();
        ui.show().unwrap();
        (980..1200).find(|width| {
            ui.window().set_size(slint::PhysicalSize::new(*width, 700));
            ui.get_fits()
        })
    }};
}

#[test]
fn the_sidebar_needs_room_for_a_message_beside_it() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    assert_eq!(fits_from!(flectar), Some(980));
    assert_eq!(fits_from!(windows), Some(980));
    assert_eq!(fits_from!(apple), Some(980));
    assert_eq!(fits_from!(material), Some(1065));
}
