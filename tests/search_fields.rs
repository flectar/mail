//! Search boxes and multi-line fields show their current value: a query or
//! text reset or filled in after the user typed reaches the field, and a
//! search's clear button empties it and tells the list.

use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Clip;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    import { WorkspaceSearchToolbar } from "../ui/components/workspace-layout.slint";
    import { TextEdit } from "../ui/components/controls.slint";

    export component SearchFieldsHarness inherits Window {
        preferred-width: 900px;
        preferred-height: 400px;
        in-out property <string> query;
        in-out property <string> searched;
        in-out property <string> notes;
        out property <bool> search-focused: toolbar.search-focused;

        VerticalLayout {
            toolbar := WorkspaceSearchToolbar {
                height: 56px;
                text <=> root.query;
                placeholder-text: "Search mail";
                filter-tooltip: "Filter mail";
                filter-accessible-id: "harness-filter-button";
                clear-accessible-id: "harness-clear-search-button";
                edited(value) => { root.searched = value; }
            }
            TextEdit {
                height: 120px;
                text <=> root.notes;
                placeholder-text: "Notes about this contact";
            }
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// The shown text input whose placeholder reads `placeholder`. The
/// placeholder is its own element, just ahead of the input in the tree.
fn field(ui: &SearchFieldsHarness, placeholder: &str) -> ItemRc {
    let inner = WindowInner::from_pub(ui.window());
    let mut after_placeholder = false;
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            if label.as_deref() == Some(placeholder) {
                after_placeholder = true;
            } else if after_placeholder
                && item
                    .accessible_string_property(AccessibleStringProperty::Value)
                    .is_some()
            {
                if item.is_visible() {
                    return ControlFlow::Break(item.clone());
                }
                after_placeholder = false;
            }
            ControlFlow::Continue(())
        })
        .unwrap_or_else(|| panic!("no shown field with placeholder {placeholder:?}"))
}

/// Replaces the field's text the way typing does.
fn type_into(ui: &SearchFieldsHarness, placeholder: &str, text: &str) {
    field(ui, placeholder).accessible_action(&AccessibilityAction::SetValue(text.into()));
}

fn shows(ui: &SearchFieldsHarness, placeholder: &str) -> String {
    field(ui, placeholder)
        .accessible_string_property(AccessibleStringProperty::Value)
        .unwrap_or_default()
        .to_string()
}

/// Where `item` starts and ends across the window.
fn horizontal_bounds(item: &ItemRc) -> (f32, f32) {
    let geometry = item.geometry();
    let left = item.map_to_window(geometry.origin).x;
    (left, left + geometry.width())
}

#[test]
fn fields_follow_values_set_after_typing() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SearchFieldsHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 400));
    ui.show().unwrap();

    type_into(&ui, "Search mail", "invoice");
    assert_eq!(ui.get_query(), "invoice");
    assert_eq!(ui.get_searched(), "invoice");
    // Switching folder or account clears the query, and a saved search
    // fills it in.
    ui.set_query("".into());
    assert_eq!(shows(&ui, "Search mail"), "");
    ui.set_query("from:alice".into());
    assert_eq!(shows(&ui, "Search mail"), "from:alice");

    type_into(&ui, "Notes about this contact", "Met at the conference");
    assert_eq!(ui.get_notes(), "Met at the conference");
    // Opening another contact shows its notes.
    ui.set_notes("Prefers email".into());
    assert_eq!(shows(&ui, "Notes about this contact"), "Prefers email");
}

/// The shown element with this accessible id.
fn with_id(ui: &SearchFieldsHarness, id: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible()
            && item
                .accessible_string_property(AccessibleStringProperty::Id)
                .as_deref()
                == Some(id)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Whether no `visible: false` clip hides `item`, so assistive technology
/// and the pointer can reach it.
fn reachable(item: &ItemRc) -> bool {
    let mut current = Some(item.clone());
    while let Some(ancestor) = current {
        if let Some(clip) = ancestor.downcast::<Clip>() {
            let clip = clip.as_pin_ref();
            if clip.is_visibility_clip() && clip.clip() {
                return false;
            }
        }
        current = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    true
}

/// The button with this accessible id, reachable or not.
fn button(ui: &SearchFieldsHarness, id: &str) -> Option<ItemRc> {
    with_id(ui, id).filter(|item| {
        item.supported_accessibility_actions()
            .contains(SupportedAccessibilityAction::Default)
    })
}

#[test]
fn the_search_field_clears_with_its_button_once_it_has_text() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SearchFieldsHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(900, 400));
    ui.show().unwrap();

    // An empty field has nothing to clear.
    assert!(button(&ui, "harness-clear-search-button").is_none());

    // Text set from elsewhere, as a saved search fills it in, offers it too.
    ui.set_query("from:alice".into());
    assert!(button(&ui, "harness-clear-search-button").is_some());
    ui.set_query("".into());
    assert!(button(&ui, "harness-clear-search-button").is_none());

    type_into(&ui, "Search mail", "invoice");
    let clear =
        button(&ui, "harness-clear-search-button").expect("the field offers a clear button");
    assert!(
        reachable(&clear),
        "the clear button is reachable while the field has text"
    );
    assert_eq!(
        clear
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref(),
        Some("Clear search"),
        "screen readers hear what the button does"
    );

    // It sits inside the field, before the filter button, without covering it,
    // and the text stops before it.
    let filter = button(&ui, "harness-filter-button").expect("the toolbar has a filter button");
    let (_, clear_right) = horizontal_bounds(&clear);
    let (filter_left, _) = horizontal_bounds(&filter);
    assert!(
        clear_right <= filter_left,
        "the clear button ends at {clear_right}px, past the filter button's {filter_left}px"
    );
    assert_eq!(
        clear.geometry().width(),
        filter.geometry().width(),
        "both buttons are the same size"
    );
    let (_, editor_right) = horizontal_bounds(&field(&ui, "Search mail"));
    let (clear_left, _) = horizontal_bounds(&clear);
    assert!(
        editor_right <= clear_left,
        "the text ends at {editor_right}px, under the clear button at {clear_left}px"
    );

    // Assistive technology activating it empties the field and reaches the
    // callback the list searches on.
    clear.accessible_action(&AccessibilityAction::Default);
    assert_eq!(ui.get_query(), "");
    assert_eq!(ui.get_searched(), "");
    assert_eq!(shows(&ui, "Search mail"), "");
    // The button goes away with the text, so the field keeps the focus for
    // the next search.
    assert!(ui.get_search_focused(), "the field keeps the focus");
    // With the field empty again, the button goes away.
    assert!(button(&ui, "harness-clear-search-button").is_none());
}
