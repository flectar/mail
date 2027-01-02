//! Every look shows the whole label of a button, a question's answers and a
//! choice, a card's whole description, and a destination's whole name where
//! the look writes it in the rail, however long a translation makes them and in
//! letters that run from right to left. tests/text_fit.rs measures the whole
//! window, in the default look.
use i_slint_core::item_rendering::RenderText;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip, ComplexText, SimpleText, TextWrap};
use i_slint_core::layout::{LayoutInfo, Orientation};
use i_slint_core::window::WindowInner;
use slint::fontique_012::fontique::{Blob, FallbackKey, Script};
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{ops::ControlFlow, rc::Rc};

/// The controls as one look has them.
macro_rules! look {
    // A `literal` would reach Slint's macro as a group, which it can't read.
    ($look:ident, $folder:tt) => {
        mod $look {
            slint::slint! {
                #[edition = "1.19"]
                #[library_path(look) = $folder]
                import { Button } from "../ui/components/button.slint";
                import { ConfirmationDialog } from "../ui/components/confirmation-dialog.slint";
                import { SettingsCard, SettingsSelectRow } from "../ui/components/settings-components.slint";
                import { RailMetrics } from "../ui/design-system.slint";
                import { RailButton } from "../ui/look-parts.slint";

                export component Labels inherits Window {
                    in property <string> confirm;
                    in property <string> cancel;
                    in property <[string]> choices;
                    in property <string> description;
                    in property <bool> asking;
                    preferred-width: 760px;
                    preferred-height: 600px;

                    VerticalLayout {
                        x: 0px;
                        y: 0px;
                        width: root.width;
                        alignment: start;
                        spacing: 8px;
                        HorizontalLayout {
                            alignment: start;
                            spacing: 8px;
                            Button { text: root.confirm; primary: true; }
                            Button { text: root.cancel; }
                        }
                        // More of the row than there is, next to a text that
                        // gives way.
                        HorizontalLayout {
                            spacing: 8px;
                            Rectangle { horizontal-stretch: 1; preferred-width: 2000px; }
                            Button { text: root.confirm; }
                        }
                        SettingsSelectRow {
                            title: root.confirm;
                            description: root.description;
                            choices: root.choices;
                        }
                        SettingsCard {
                            width: root.width / 2;
                            height: self.content-y + 16px;
                            title: root.cancel;
                            description: root.description;
                        }
                        // In the rail, as in workspace-navigation.slint.
                        HorizontalLayout {
                            alignment: start;
                            for active in [false, true] : RailButton {
                                width: RailMetrics.button-width;
                                height: RailMetrics.button-height + self.second-line;
                                label: root.cancel;
                                active: active;
                            }
                        }
                    }
                    if root.asking : ConfirmationDialog {
                        open: true;
                        title: root.confirm;
                        description: root.description;
                        confirm-label: root.confirm;
                        cancel-label: root.cancel;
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

/// The rail of the Material look, which writes the destinations' names.
mod rail {
    slint::slint! {
        #[edition = "1.19"]
        #[library_path(look) = "ui/looks/material"]
        import { ProductRail } from "../ui/components/workspace-navigation.slint";

        export component Rail inherits Window {
            in property <string> view;
            out property <length> rail-width: rail.width;
            preferred-width: 980px;
            preferred-height: 800px;

            rail := ProductRail {
                x: 0px;
                height: root.height;
                active-view: root.view;
            }
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn install_arabic() {
    let mut fonts = slint::fontique_012::shared_collection();
    let data = include_bytes!("../resources/test-fonts/NotoSansArabic-joining.ttf");
    let families = fonts.register_fonts(Blob::from(data.to_vec()), None);
    let key = FallbackKey::new(Script::from_bytes(*b"Arab"), None);
    assert!(fonts.set_fallbacks(key, families.iter().map(|(family, _)| *family)));
}

fn hidden(item: &ItemRc) -> bool {
    let mut current = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(ancestor) = current {
        if ancestor.downcast::<Clip>().is_some_and(|clip| {
            let clip = clip.as_pin_ref();
            clip.is_visibility_clip() && clip.clip()
        }) {
            return true;
        }
        current = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    false
}

/// Whether the item, a button's label, reaches past the button's sides.
fn sticks_out(item: &ItemRc) -> bool {
    let sides = |item: &ItemRc| {
        let left = item.map_to_window(item.geometry().origin).x;
        (left, left + item.geometry().width())
    };
    let mut current = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(ancestor) = current {
        if ancestor.accessible_role() == AccessibleRole::Button {
            let ((left, right), (start, end)) = (sides(item), sides(&ancestor));
            return left + 0.5 < start || right > end + 0.5;
        }
        current = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    false
}

/// Hands on each text that is shown.
fn shown_texts(window: &slint::Window, mut look_at: impl FnMut(&ItemRc, String, TextWrap)) {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    root.visit_descendants(|item| {
        let (text, wrap) = if let Some(text) = item.downcast::<SimpleText>() {
            let text = text.as_pin_ref();
            (text.text().to_string(), RenderText::wrap(text))
        } else if let Some(text) = item.downcast::<ComplexText>() {
            let text = text.as_pin_ref();
            (text.text().to_string(), RenderText::wrap(text))
        } else {
            return ControlFlow::<()>::Continue(());
        };
        if !text.is_empty() && !hidden(item) {
            look_at(item, text, wrap);
        }
        ControlFlow::Continue(())
    });
}

/// What a text needs along `orientation`, with this much room `across`.
fn needs(
    item: &ItemRc,
    window: &slint::Window,
    orientation: Orientation,
    across: f32,
) -> LayoutInfo {
    let adapter = WindowInner::from_pub(window).window_adapter();
    item.borrow()
        .as_ref()
        .layout_info(orientation, across, &adapter, item)
}

/// How many texts are shown, and which of them their box or button cuts.
fn cut_texts(window: &slint::Window) -> (usize, Vec<String>) {
    let (mut shown, mut cut) = (0, Vec::new());
    shown_texts(window, |item, text, wrap| {
        shown += 1;
        let size = item.geometry().size;
        let needs = |orientation, across| needs(item, window, orientation, across).preferred;
        let (has, needed) = match wrap {
            TextWrap::NoWrap => (size.width, needs(Orientation::Horizontal, -1.0)),
            _ => (size.height, needs(Orientation::Vertical, size.width)),
        };
        if has + 0.5 < needed {
            cut.push(format!("{text:?} has {has:.1}px of {needed:.1}px"));
        } else if sticks_out(item) {
            cut.push(format!("{text:?} sticks out of its button"));
        }
    });
    (shown, cut)
}

/// What confirms, what cancels, a card's description and a choice's values.
const LABELS: [(&str, &str, &str, [&str; 2]); 4] = [
    (
        "Delete",
        "Cancel",
        "Applies to every account.",
        ["Always", "Never"],
    ),
    (
        "Änderungen endgültig verwerfen",
        "Weiter bearbeiten",
        "Legt fest, ob Bilder aus dem Internet geladen werden, wenn eine Nachricht geöffnet wird.",
        ["Nur wenn ich es ausdrücklich erlaube", "Immer"],
    ),
    (
        "Abandonner les modifications",
        "Continuer la modification",
        "Choisit ce qui se passe quand un message arrive pendant que l’application est fermée.",
        ["Demander à chaque fois", "Ne jamais les télécharger"],
    ),
    (
        "سلام سلام سلام سلام سلام",
        "سلام سلام سلام",
        "سلام سلام سلام سلام سلام سلام سلام سلام سلام سلام سلام سلام سلام سلام سلام سلام",
        ["سلام سلام سلام سلام سلام سلام", "سلام"],
    ),
];

macro_rules! shows_whole_labels {
    ($look:ident) => {{
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window))).unwrap();
        install_arabic();
        let ui = $look::Labels::new().unwrap();
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(760, 600));
        for size in [12.0, 16.0] {
            WindowInner::from_pub(ui.window())
                .context()
                .set_platform_default_font_size(Some(i_slint_core::lengths::LogicalLength::new(
                    size,
                )));
            for (confirm, cancel, description, choices) in LABELS {
                ui.set_confirm(confirm.into());
                ui.set_cancel(cancel.into());
                ui.set_description(description.into());
                let choices = choices.map(Into::into).to_vec();
                ui.set_choices(ModelRc::new(VecModel::from(choices)));
                for asking in [false, true] {
                    ui.set_asking(asking);
                    slint::platform::update_timers_and_animations();
                    let (shown, cut) = cut_texts(ui.window());
                    assert!(shown >= 8, "only {shown} texts show");
                    assert!(cut.is_empty(), "at {size}px, asking {asking}: {cut:#?}");
                }
            }
        }
    }};
}

#[test]
fn default_look_shows_whole_labels() {
    shows_whole_labels!(flectar);
}

#[test]
fn windows_look_shows_whole_labels() {
    shows_whole_labels!(windows);
}

#[test]
fn apple_look_shows_whole_labels() {
    shows_whole_labels!(apple);
}

#[test]
fn material_look_shows_whole_labels() {
    shows_whole_labels!(material);
}

#[test]
fn material_look_keeps_the_words_in_its_rail_whole() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window))).unwrap();
    let ui = rail::Rail::new().unwrap();
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(980, 800));
    // At the usual text size, and at one where a word is wider than the rail.
    for (size, wider) in [(12.0, false), (28.0, true)] {
        WindowInner::from_pub(ui.window())
            .context()
            .set_platform_default_font_size(Some(i_slint_core::lengths::LogicalLength::new(size)));
        let mut before = Vec::new();
        for view in ["mail", "calendar", "files", "contacts", "settings"] {
            ui.set_view(view.into());
            slint::platform::update_timers_and_animations();
            assert_eq!(ui.get_rail_width() > 96.0, wider, "{view} at {size}px");
            let mut names = Vec::new();
            shown_texts(ui.window(), |item, text, _| {
                let (at, size) = (item.geometry().origin, item.geometry().size);
                let word = needs(item, ui.window(), Orientation::Horizontal, -1.0).min;
                assert!(word <= size.width + 0.5, "{text:?} breaks inside a word");
                names.push((text, item.map_to_window(at), size));
            });
            assert_eq!(names.len(), 5);
            // Opening one of them moves nothing.
            if !before.is_empty() {
                assert_eq!(names, before, "{view} at {size}px");
            }
            before = names;
        }
    }
}
