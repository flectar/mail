//! Settings rows with a select, a picker, a text field and a switch leave the
//! same room below their descriptions, in every look, however long the
//! description is and however large the text.

use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::LogicalLength;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model};
use std::{ops::ControlFlow, rc::Rc};

/// The window of `settings_row_room.slint` in one look.
macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                export { Rows } from "settings_row_room.slint";
            }
        }
    };
}

look!(flectar, "ui/looks/flectar");
look!(windows, "ui/looks/windows");
look!(apple, "ui/looks/apple");
look!(material, "ui/looks/material");

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Where the texts that show `label` start and end, from the top down.
fn texts(window: &slint::Window, label: &str) -> Vec<(f32, f32)> {
    let mut found = Vec::new();
    ItemRc::new_root(WindowInner::from_pub(window).component()).visit_descendants(|item| {
        let named = item.accessible_string_property(AccessibleStringProperty::Label);
        if item.accessible_role() == AccessibleRole::Text
            && item.is_visible()
            && named.as_deref() == Some(label)
        {
            let geometry = item.geometry();
            let top = item.map_to_window(geometry.origin).y;
            found.push((top, top + geometry.height()));
        }
        ControlFlow::<()>::Continue(())
    });
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found
}

/// Descriptions of one line, and of more the longer they are.
const DESCRIPTIONS: [&str; 3] = [
    "Applies to every account.",
    "Legt fest, ob Bilder aus dem Internet geladen werden, wenn eine Nachricht geöffnet wird.",
    "Nachrichten, Antworten, Weiterleitungen und Entwürfe öffnen sich in einem eigenen Fenster, \
     damit deine E-Mails sichtbar bleiben, auch wenn du gerade an mehreren Nachrichten schreibst \
     und zwischendurch etwas nachlesen möchtest.",
];

/// The rows of `settings_row_room.slint`, from the top down.
const ROWS: [&str; 4] = ["select", "picker", "text", "switch"];

macro_rules! leaves_the_same_room {
    ($look:ident) => {{
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        let ui = $look::Rows::new().unwrap();
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(440, 1600));
        let mut smaller = 0.0;
        for size in [12.0, 16.0] {
            WindowInner::from_pub(ui.window())
                .context()
                .set_platform_default_font_size(Some(LogicalLength::new(size)));
            let mut heights = Vec::new();
            for description in DESCRIPTIONS {
                ui.set_description(description.into());
                slint::platform::update_timers_and_animations();
                let shown = texts(ui.window(), description);
                let ends: Vec<f32> = ui.get_ends().iter().collect();
                assert_eq!(shown.len(), ROWS.len(), "one in each row: {shown:?}");
                let below: Vec<f32> = shown.iter().zip(&ends).map(|(s, end)| end - s.1).collect();
                assert!(
                    below[0] > 0.0 && below.iter().all(|room| (room - below[0]).abs() < 0.5),
                    "at {size}px, {below:?}px below the texts of {ROWS:?}: {description}"
                );
                heights.push(shown[0].1 - shown[0].0);
            }
            assert!(
                heights.is_sorted_by(|a, b| a < b),
                "each description takes more lines than the one before: {heights:?}"
            );
            assert!(heights[0] > smaller, "the text is larger at {size}px");
            smaller = heights[0];
        }
    }};
}

#[test]
fn default_look_leaves_the_same_room_below_every_row() {
    leaves_the_same_room!(flectar);
}

#[test]
fn windows_look_leaves_the_same_room_below_every_row() {
    leaves_the_same_room!(windows);
}

#[test]
fn apple_look_leaves_the_same_room_below_every_row() {
    leaves_the_same_room!(apple);
}

#[test]
fn material_look_leaves_the_same_room_below_every_row() {
    leaves_the_same_room!(material);
}
