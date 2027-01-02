//! What the buttons at the top of a window show and say.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, ComplexText, SimpleText};
use i_slint_core::layout::Orientation;
use i_slint_core::window::WindowInner;
use std::ops::ControlFlow;

/// `LayoutMetrics.desktop-icon-button-size` in the default look.
pub const ICON: f32 = 36.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    /// What a screen reader hears.
    pub spoken: String,
    /// What it hears after that, or nothing.
    pub description: String,
    /// The name beside the icon.
    pub name: String,
    pub start: f32,
    pub end: f32,
}

impl Button {
    /// The words the button has with its icon alone. Delete says them after
    /// its name where that shows.
    pub fn full_words(&self) -> &str {
        if self.description.is_empty() {
            &self.spoken
        } else {
            &self.description
        }
    }
}

/// The buttons in the window's first 60 px, in the order a screen reader and
/// Tab meet them. Each shows its name whole, and the name isn't
/// spoken a second time.
pub fn at_the_top(window: &slint::Window) -> Vec<Button> {
    let inner = WindowInner::from_pub(window);
    let adapter = inner.window_adapter();
    let root = ItemRc::new_root(inner.component());
    let mut found = Vec::<(ItemRc, Button)>::new();
    let mut names = Vec::new();
    root.visit_descendants(|item| {
        if !item.is_visible() || item.map_to_window(item.geometry().origin).y > 60.0 {
            return ControlFlow::<()>::Continue(());
        }
        let text = item
            .downcast::<SimpleText>()
            .map(|text| text.as_pin_ref().text())
            .or_else(|| Some(item.downcast::<ComplexText>()?.as_pin_ref().text()));
        if let Some(text) = text.filter(|text| !text.is_empty()) {
            names.push((item.clone(), text.to_string()));
        }
        if item.accessible_role() == AccessibleRole::Button
            && let Some(label) = item.accessible_string_property(AccessibleStringProperty::Label)
        {
            let start = item.map_to_window(item.geometry().origin).x;
            let button = Button {
                spoken: label.to_string(),
                description: item
                    .accessible_string_property(AccessibleStringProperty::Description)
                    .unwrap_or_default()
                    .to_string(),
                name: String::new(),
                start,
                end: start + item.geometry().width(),
            };
            found.push((item.clone(), button));
        }
        ControlFlow::Continue(())
    });
    for (text, name) in names {
        let mut parent = text.parent_item(ParentItemTraversalMode::StopAtPopups);
        while let Some(item) = parent {
            if let Some((_, button)) = found.iter_mut().find(|(button, _)| *button == item) {
                assert_eq!(text.accessible_role(), AccessibleRole::None, "{name}");
                let start = text.map_to_window(text.geometry().origin).x;
                let width = text
                    .borrow()
                    .as_ref()
                    .layout_info(Orientation::Horizontal, -1.0, &adapter, &text)
                    .preferred;
                assert!(
                    start >= button.start + ICON / 2.0 && start + width <= button.end - 7.5,
                    "{name} is cut, {start} and {width} wide in {button:?}"
                );
                button.name = name;
                break;
            }
            parent = item.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
    }
    found.into_iter().map(|(_, button)| button).collect()
}
